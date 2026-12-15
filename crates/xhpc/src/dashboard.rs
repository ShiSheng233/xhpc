//! The browser receives a capability in a fragment and keeps it in memory.
//! Neither the shell nor its assets contain any service data.
mod panels;
#[cfg(native_tray)]
mod transfer;

const WEB_FILE_LIMIT: u64 = 32 * 1024 * 1024;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use xhpc_client::{
    api::Edit,
    transfer::{EDIT_LIMIT, EDIT_TOO_LARGE},
};

use crate::service::Service;

struct Dashboard {
    service: Arc<Service>,
    bearer: String,
    cancel: CancellationToken,
    #[cfg(native_tray)]
    picking: tokio::sync::Mutex<()>,
}

fn safe_text(path: &str) -> bool {
    !path.chars().any(|c| {
        c.is_control()
            || matches!(c, '\\' | '\u{fffd}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

fn valid_directory(path: &str) -> bool {
    (path.starts_with('/') || path == "~" || path.starts_with("~/"))
        && !path.split('/').any(|part| matches!(part, "." | ".."))
        && safe_text(path)
}

#[derive(Clone)]
struct Address {
    host: String,
    origin: String,
}

impl Address {
    fn allows(&self, headers: &HeaderMap, private: bool) -> bool {
        let single = |name: &str, expected: &str| {
            let mut values = headers.get_all(name).iter();
            values.next().is_some_and(|value| value == expected) && values.next().is_none()
        };
        if !single("host", &self.host) {
            return false;
        }
        let origin = single("origin", &self.origin);
        if headers.contains_key(header::ORIGIN) && !origin {
            return false;
        }
        // Browsers normally omit Origin on same-origin GET. Require independent
        // same-origin evidence for data requests even with a valid capability.
        let site = single("sec-fetch-site", "same-origin");
        if private {
            return site || (origin && !headers.contains_key("sec-fetch-site"));
        }
        site || !headers.contains_key("sec-fetch-site") || single("sec-fetch-site", "none")
    }
}

async fn protect(State(address): State<Arc<Address>>, request: Request, next: Next) -> Response {
    let uri = request.uri();
    let mut response = if uri.query().is_none()
        && address.allows(
            request.headers(),
            matches!(uri.path(), "/view" | "/transfer" | "/edit"),
        )
        && uri.authority().is_none_or(|a| a.as_str() == address.host)
    {
        next.run(request).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    };
    for (name, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-resource-policy", "same-origin"),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn index() -> Response {
    // CodeMirror installs its theme as a style element. Allow generated styles
    // for this document without relaxing the script policy.
    let nonce = Uuid::new_v4().simple();
    let html = include_str!(concat!(env!("OUT_DIR"), "/dashboard/index.html")).replacen(
        "<head>",
        &format!("<head><meta name=\"csp-nonce\" content=\"{nonce}\">"),
        1,
    );
    let policy = format!(
        "default-src 'none'; base-uri 'none'; frame-ancestors 'none'; \
         form-action 'none'; connect-src 'self'; script-src 'self'; \
         style-src 'self' 'nonce-{nonce}'; img-src 'self' data:"
    );
    ([(header::CONTENT_SECURITY_POLICY, policy)], Html(html)).into_response()
}

fn authorized(app: &Dashboard, headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    values.next().is_some_and(|v| v == app.bearer.as_str()) && values.next().is_none()
}

async fn view(State(app): State<Arc<Dashboard>>, headers: HeaderMap) -> Response {
    if !authorized(&app, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // A small ASCII JSON header keeps group names, log cursors and job IDs
    // out of URLs. The private view enum cannot deserialize a service Request.
    let Some(view) = headers
        .get("x-xhpc-view")
        .and_then(|header| serde_json::from_slice::<panels::View>(header.as_bytes()).ok())
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    tokio::select! {
        _ = app.cancel.cancelled() => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        result = view.load(&app.service) => match result {
            Ok(data) if data["too_large"] == true => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            Ok(data) => Json(data).into_response(),
            Err(message) => (StatusCode::BAD_GATEWAY, message).into_response(),
        },
    }
}

async fn edit(State(app): State<Arc<Dashboard>>, headers: HeaderMap, body: Request) -> Response {
    if !authorized(&app, &headers) || !app.service.can_edit() {
        return StatusCode::FORBIDDEN.into_response();
    }
    use axum::extract::FromRequest;
    let input = match Json::<Edit>::from_request(body, &()).await {
        Ok(Json(input)) => input,
        Err(error) => return error.into_response(),
    };
    match app
        .service
        .call(xhpc_client::api::Request::Edit(input))
        .await
    {
        Ok(data) => Json(data).into_response(),
        Err(error) if error.starts_with("edit conflict:") => StatusCode::CONFLICT.into_response(),
        Err(error) if error.starts_with("save_unknown:") => {
            StatusCode::GATEWAY_TIMEOUT.into_response()
        }
        Err(error) if error == EDIT_TOO_LARGE => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(error) => (StatusCode::BAD_GATEWAY, error).into_response(),
    }
}

fn serve(listener: TcpListener, address: Arc<Address>, state: Arc<Dashboard>) {
    let cancel = state.cancel.clone();
    macro_rules! asset {
        ($name:literal) => {
            include_str!(concat!(env!("OUT_DIR"), "/dashboard/", $name))
        };
    }
    let mut app = Router::new()
        .route("/", get(index))
        .route(
            "/edit",
            // A JSON-escaped byte may occupy six characters (e.g. \u0001).
            axum::routing::post(edit).layer(axum::extract::DefaultBodyLimit::max(
                6 * EDIT_LIMIT as usize + 32 * 1024,
            )),
        )
        .route("/view", get(view));
    #[cfg(native_tray)]
    {
        app = app.route(
            "/transfer",
            axum::routing::post(transfer::start).layer(axum::extract::DefaultBodyLimit::max(8192)),
        );
    }
    for (path, mime, asset) in [
        ("/app.js", "text/javascript", asset!("app.js")),
        ("/editor.js", "text/javascript", asset!("editor.js")),
        (
            "/dependencies.js",
            "text/javascript",
            asset!("dependencies.js"),
        ),
        ("/app.css", "text/css", asset!("app.css")),
        (
            "/licenses",
            "text/plain; charset=utf-8",
            asset!("licenses.md"),
        ),
    ] {
        app = app.route(
            path,
            get(move || async move { ([(header::CONTENT_TYPE, mime)], asset) }),
        );
    }
    let app = app
        .layer(middleware::from_fn_with_state(address, protect))
        .with_state(state);
    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app)
            .with_graceful_shutdown(cancel.cancelled_owned())
            .await
        {
            eprintln!("Dashboard server: {error}");
        }
    });
}

pub async fn start(service: Arc<Service>, cancel: CancellationToken) -> Result<String, String> {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|error| error.to_string())?;
    let host = listener
        .local_addr()
        .map_err(|error| error.to_string())?
        .to_string();
    let origin = format!("http://{host}");
    let capability = Uuid::new_v4().simple();
    let url = format!("{origin}/#{capability}");
    let state = Dashboard {
        service,
        bearer: format!("Bearer {capability}"),
        cancel,
        #[cfg(native_tray)]
        picking: tokio::sync::Mutex::new(()),
    };
    serve(
        listener,
        Arc::new(Address { host, origin }),
        Arc::new(state),
    );
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_requires_a_unique_loopback_host_and_matching_source() {
        let address = Address {
            host: "127.0.0.1:47165".into(),
            origin: "http://127.0.0.1:47165".into(),
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:47165"));
        assert!(address.allows(&headers, false));
        assert!(!address.allows(&headers, true));
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        assert!(address.allows(&headers, true));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:47166"),
        );
        assert!(!address.allows(&headers, true));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:47165"),
        );
        headers.remove("sec-fetch-site");
        assert!(address.allows(&headers, true));
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!address.allows(&headers, true));
        headers.remove("sec-fetch-site");
        headers.append(header::HOST, HeaderValue::from_static("other.invalid"));
        assert!(!address.allows(&headers, true));
    }
}
