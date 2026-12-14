use std::{env, io, net::Ipv4Addr, process::Command, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use xhpc_config::{Config, Endpoint, Proxy, ProxyType};

const ROUTE: &str = "XHPC_PROXY_ROUTE";
#[cfg(unix)]
pub(crate) const DIAGNOSTICS: &str = "XHPC_PROXY_DIAGNOSTICS";

pub(crate) async fn connect(proxy: Option<&Proxy>, target: &Endpoint) -> io::Result<TcpStream> {
    let Some(proxy) = proxy else {
        let stream = TcpStream::connect((target.host.as_str(), target.port)).await?;
        stream.set_nodelay(true)?;
        return Ok(stream);
    };
    let mut stream = TcpStream::connect((proxy.host.as_str(), proxy.port))
        .await
        .map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("cannot connect to proxy {}:{}: {e}", proxy.host, proxy.port),
            )
        })?;
    stream.set_nodelay(true)?;
    match proxy.kind {
        ProxyType::Socks5 => socks5(&mut stream, target).await,
        ProxyType::Http => http(&mut stream, target).await,
    }
    .map_err(|e| io::Error::new(e.kind(), format!("{:?} proxy: {e}", proxy.kind)))?;
    Ok(stream)
}

async fn socks5(stream: &mut TcpStream, target: &Endpoint) -> io::Result<()> {
    stream.write_all(&[5, 1, 0]).await?;
    let mut reply = [0; 257];
    stream.read_exact(&mut reply[..2]).await?;
    if reply[..2] != [5, 0] {
        return Err(io::Error::other(
            "proxy did not accept unauthenticated SOCKS5",
        ));
    }
    let mut request = [0u8; 262];
    request[..3].copy_from_slice(&[5, 1, 0]);
    let end = if let Ok(ip) = target.host.parse::<Ipv4Addr>() {
        request[3] = 1;
        request[4..8].copy_from_slice(&ip.octets());
        8
    } else {
        // Resolve campus names on the proxy, even when local DNS cannot see them.
        request[3] = 3;
        request[4] = target
            .host
            .len()
            .try_into()
            .map_err(|_| io::Error::other("hostname too long"))?;
        let end = 5 + target.host.len();
        request[5..end].copy_from_slice(target.host.as_bytes());
        end
    };
    request[end..end + 2].copy_from_slice(&target.port.to_be_bytes());
    stream.write_all(&request[..end + 2]).await?;
    stream.read_exact(&mut reply[..4]).await?;
    if reply[0] != 5 || reply[2] != 0 {
        return Err(io::Error::other("invalid SOCKS5 reply"));
    }
    if reply[1] != 0 {
        return Err(io::Error::other(format!(
            "CONNECT rejected (code {})",
            reply[1]
        )));
    }
    let address_len = match reply[3] {
        1 => 4,
        3 => usize::from(stream.read_u8().await?),
        4 => 16,
        _ => return Err(io::Error::other("invalid SOCKS5 address type")),
    };
    stream.read_exact(&mut reply[..address_len + 2]).await?;
    Ok(())
}

async fn http(stream: &mut TcpStream, target: &Endpoint) -> io::Result<()> {
    let authority = format!("{}:{}", target.host, target.port);
    let request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
    // The SSH banner may arrive in the same packet. Leave it on the socket for OpenSSH.
    let mut header = [0; 16384];
    let mut used = 0usize;
    loop {
        if used == header.len() {
            return Err(io::Error::other("CONNECT response headers too large"));
        }
        let n = stream.peek(&mut header[used..]).await?;
        if n == 0 {
            return Err(io::Error::other("incomplete CONNECT response"));
        }
        let start = used.saturating_sub(3);
        let end = header[start..used + n]
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|i| start + i + 4);
        let next = end.unwrap_or(used + n);
        stream.read_exact(&mut header[used..next]).await?;
        used = next;
        if end.is_some() {
            break;
        }
    }
    let line = header[..used].split(|&b| b == b'\r').next().unwrap();
    let mut fields = line.split(|&b| b == b' ');
    let version = fields.next();
    let code = fields.next().unwrap_or_default();
    if !matches!(version, Some(b"HTTP/1.0" | b"HTTP/1.1"))
        || code.len() != 3
        || !code.iter().all(u8::is_ascii_digit)
    {
        return Err(io::Error::other("invalid CONNECT response"));
    }
    if code[0] != b'2' {
        return Err(io::Error::other(format!(
            "CONNECT rejected (HTTP {})",
            String::from_utf8_lossy(code)
        )));
    }
    Ok(())
}

pub(crate) fn configure(
    cmd: &mut Command,
    config: &Config,
    target: &Endpoint,
) -> Result<(), String> {
    let Some(proxy) = &config.proxy else {
        return Ok(());
    };
    // Neither address nor any authentication settings enter the shell command.
    cmd.env(
        ROUTE,
        serde_json::to_string(&(proxy, target)).map_err(|e| e.to_string())?,
    );
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    #[cfg(unix)]
    cmd.env_remove(DIAGNOSTICS)
        .env("SHELL", "/bin/sh")
        .env("XHPC_PROXY_EXE", exe)
        .args([
            "-o",
            "ProxyUseFdpass=yes",
            "-o",
            "ProxyCommand=\"$XHPC_PROXY_EXE\" --proxy-command",
        ]);
    #[cfg(windows)]
    {
        let path = exe
            .to_str()
            .ok_or("invalid executable path")?
            .replace('\\', "/")
            .replace('%', "%%");
        cmd.arg("-o")
            .arg(format!("ProxyCommand=\"{path}\" --proxy-command"));
    }
    Ok(())
}

/// OpenSSH helper, including rsync's remote shell. Do not load any user config here.
pub fn proxy_command() -> io::Result<()> {
    let route = env::var(ROUTE).map_err(|_| io::Error::other("missing proxy route"))?;
    let (proxy, target): (Proxy, Endpoint) = serde_json::from_str(&route)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let stream =
            tokio::time::timeout(Duration::from_secs(15), connect(Some(&proxy), &target)).await??;
        handoff(stream).await
    });
    runtime.shutdown_background();
    #[cfg(unix)]
    if let Err(error) = &result
        && let Some(dir) = env::var_os(DIAGNOSTICS)
        && let Ok(mut file) = std::fs::File::create_new(std::path::Path::new(&dir).join("error"))
    {
        use std::io::Write;
        let _ = write!(file, "{error}");
    }
    result
}

// Return the connected socket to OpenSSH and exit without relaying packets.
#[cfg(unix)]
async fn handoff(stream: TcpStream) -> io::Result<()> {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
    use std::{mem::MaybeUninit, os::fd::AsFd};
    let stream = stream.into_std()?;
    stream.set_nonblocking(false)?;
    let fds = [stream.as_fd()];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
        return Err(io::Error::other("cannot prepare SSH socket"));
    }
    sendmsg(
        io::stdout(),
        &[io::IoSlice::new(&[0])],
        &mut control,
        SendFlags::empty(),
    )?;
    Ok(())
}

#[cfg(windows)]
async fn handoff(mut stream: TcpStream) -> io::Result<()> {
    let (mut rx, mut tx) = stream.split();
    let (mut stdin, mut stdout) = (tokio::io::stdin(), tokio::io::stdout());
    tokio::select! {
        result = tokio::io::copy(&mut stdin, &mut tx) => { result?; },
        result = tokio::io::copy(&mut rx, &mut stdout) => { result?; },
    }
    Ok(())
}

#[cfg(test)]
mod tests;
