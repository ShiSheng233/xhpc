use std::{
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    time::{Duration, Instant},
};

use rfd::{AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};
use tao::{
    event::{Event, StartCause},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    platform::run_return::EventLoopExtRunReturn,
};
use tokio_util::sync::CancellationToken;
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

const REFRESH: Duration = Duration::from_secs(1);

enum Signal {
    Menu(MenuEvent),
    Wake,
}

// Wake Tao directly so cancellation also works while a confirmation is open.
struct WakeLoop(EventLoopProxy<Signal>);

impl Wake for WakeLoop {
    fn wake(self: Arc<Self>) {
        let _ = self.0.send_event(Signal::Wake);
    }
}

pub fn run(
    name: &str,
    url: String,
    state: Arc<dyn Fn() -> (bool, usize, usize) + Send + Sync>,
    mut transfers: tokio::sync::mpsc::Receiver<crate::service::TransferPrompt>,
    cancel: CancellationToken,
) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Ok(());
    }
    let mut events = EventLoopBuilder::<Signal>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        events.set_activation_policy(ActivationPolicy::Accessory);
        events.set_dock_visibility(false);
        events.set_activate_ignoring_other_apps(false);
    }

    let waker = Waker::from(Arc::new(WakeLoop(events.create_proxy())));
    let mut context = Context::from_waker(&waker);
    let mut cancelled = pin!(cancel.cancelled());
    if cancelled.as_mut().poll(&mut context).is_ready() {
        return Ok(());
    }
    let proxy = events.create_proxy();
    let previous = MenuEvent::set_event_handler(Some(Arc::new(move |event| {
        let _ = proxy.send_event(Signal::Menu(event));
    })));
    // The native menu handles clicks. Avoid queueing unconsumed mouse movements.
    TrayIconEvent::set_event_handler(Some(drop));

    let mut tray = None;
    let mut pending = None;
    let mut next_refresh = Instant::now();
    let mut result = Ok(());
    let code = events.run_return(|event, _, flow| {
        if cancel.is_cancelled() || result.is_err() {
            *flow = ControlFlow::Exit;
            return;
        }
        match event {
            // AppKit needs the main run loop to be running before creating a status item.
            Event::NewEvents(StartCause::Init) => {
                let (login, dtn, _) = state();
                match Tray::new(name, login, dtn) {
                    Ok(item) => tray = Some(item),
                    Err(error) => result = Err(error),
                }
                next_refresh = Instant::now() + REFRESH;
            }
            Event::UserEvent(Signal::Menu(event)) if pending.is_none() => {
                if let Some(item) = &tray {
                    let prompt = if event.id() == item.quit.id() {
                        let (_, _, active) = state();
                        if active == 0 {
                            cancel.cancel();
                            None
                        } else {
                            Some(confirm_quit(name, active))
                        }
                    } else if event.id() == item.dashboard.id() {
                        // Launcher errors may contain the dashboard access URL.
                        open::that_detached(&url).err().map(|_| {
                            AsyncMessageDialog::new()
                                .set_title(name)
                                .set_level(MessageLevel::Error)
                                .set_description("Could not open the dashboard. Check your default browser and try again.")
                        })
                    } else {
                        None
                    };
                    if let Some(prompt) = prompt {
                        item.enable_actions(false);
                        pending = Some(Box::pin(prompt.show()));
                    }
                }
            }
            Event::MainEventsCleared => {
                if let Some(item) = &mut tray {
                    if let Some(dialog) = &mut pending
                        && let Poll::Ready(answer) = dialog.as_mut().poll(&mut context)
                    {
                        pending = None;
                        if answer == MessageDialogResult::Yes {
                            cancel.cancel();
                        } else {
                            item.enable_actions(true);
                        }
                    }
                    if pending.is_none()
                        && let Poll::Ready(Some(prompt)) = transfers.poll_recv(&mut context)
                        && !prompt.reply.is_closed()
                    {
                        // AppKit's tray-only application has no parent window. Open
                        // both native dialogs here on the event loop's main thread.
                        item.enable_actions(false);
                        choose_file(prompt);
                        item.enable_actions(true);
                    }
                    if Instant::now() >= next_refresh {
                        let (login, dtn, _) = state();
                        item.refresh(login, dtn);
                        next_refresh = Instant::now() + REFRESH;
                    }
                }
            }
            _ => {}
        }
        *flow = if cancel.is_cancelled() || result.is_err() {
            ControlFlow::Exit
        } else {
            ControlFlow::WaitUntil(next_refresh)
        };
    });
    MenuEvent::set_event_handler(previous);
    drop(tray);
    result?;
    if code != 0 {
        return Err(format!("Tray event loop exited with code {code}"));
    }
    cancel.cancel();
    Ok(())
}

fn choose_file(prompt: crate::service::TransferPrompt) {
    let dialog = rfd::FileDialog::new();
    let selected = if let Some(name) = &prompt.save_as {
        let title = if prompt.chinese {
            "保存下载文件"
        } else {
            "Save downloaded file"
        };
        dialog.set_title(title).set_file_name(name).save_file()
    } else {
        let title = if prompt.chinese {
            "选择要上传的文件"
        } else {
            "Choose a file to upload"
        };
        dialog.set_title(title).pick_file()
    };
    let Some(path) = selected else {
        let _ = prompt.reply.send(None);
        return;
    };
    if prompt.reply.is_closed() {
        return;
    }
    let description = if prompt.save_as.is_some() {
        let warning = if prompt.chinese {
            "确认下载到下方位置？已有文件将被替换。"
        } else {
            "Download to this location? An existing file will be replaced."
        };
        format!("{warning}\n\n{}\n→ {}", prompt.remote, path.display())
    } else {
        let warning = if prompt.chinese {
            "确认上传到下方目录？同名文件可能被替换。"
        } else {
            "Upload to this directory? An existing file with the same name may be replaced."
        };
        format!("{warning}\n\n{}\n→ {}", path.display(), prompt.remote)
    };
    let confirmed = rfd::MessageDialog::new()
        .set_title("XJTLU HPC")
        .set_description(description)
        .set_buttons(MessageButtons::OkCancel)
        .show()
        == MessageDialogResult::Ok;
    let _ = prompt.reply.send(confirmed.then_some(path));
}

fn confirm_quit(name: &str, active: usize) -> AsyncMessageDialog {
    let noun = if active == 1 { "transfer" } else { "transfers" };
    AsyncMessageDialog::new()
        .set_title(format!("Quit {name}?"))
        .set_level(MessageLevel::Warning)
        .set_buttons(MessageButtons::YesNo)
        .set_description(format!(
            "Quitting will interrupt {active} active {noun}. You can resume later. Quit anyway?"
        ))
}

struct Tray {
    icon: TrayIcon,
    login: MenuItem,
    dtn: MenuItem,
    dashboard: MenuItem,
    quit: MenuItem,
    connected: bool,
    connections: usize,
}

impl Tray {
    fn new(name: &str, connected: bool, connections: usize) -> Result<Self, String> {
        let login = MenuItem::new(login_label(connected), false, None);
        let dtn = MenuItem::new(dtn_label(connections), false, None);
        let dashboard = MenuItem::new("Open Dashboard", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::with_items(&[
            &login,
            &dtn,
            &PredefinedMenuItem::separator(),
            &dashboard,
            &quit,
        ])
        .map_err(|e| format!("Could not create tray menu: {e}"))?;
        let image = rack_icon(connected, connections > 0)?;
        let builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(name);
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(image);
        #[cfg(windows)]
        let builder = builder.with_icon(image);
        let icon = builder
            .build()
            .map_err(|e| format!("Could not create tray icon: {e}"))?;
        Ok(Self {
            icon,
            login,
            dtn,
            dashboard,
            quit,
            connected,
            connections,
        })
    }

    fn enable_actions(&self, enabled: bool) {
        self.dashboard.set_enabled(enabled);
        self.quit.set_enabled(enabled);
    }

    fn refresh(&mut self, connected: bool, connections: usize) {
        if (self.connected != connected || (self.connections > 0) != (connections > 0))
            && let Err(error) = self.set_icon(connected, connections > 0)
        {
            eprintln!("Could not update tray icon: {error}");
        }
        if self.connected != connected {
            self.login.set_text(login_label(connected));
            self.connected = connected;
        }
        if self.connections != connections {
            self.dtn.set_text(dtn_label(connections));
            self.connections = connections;
        }
    }

    fn set_icon(&self, login: bool, dtn: bool) -> Result<(), String> {
        let image = rack_icon(login, dtn)?;
        #[cfg(target_os = "macos")]
        let update = self.icon.set_icon_templated(Some(image));
        #[cfg(windows)]
        let update = self.icon.set_icon(Some(image));
        update.map_err(|e| e.to_string())
    }
}

// Win32 aligns all text following a tab in the menu's trailing column.
fn login_label(connected: bool) -> &'static str {
    if connected {
        "Login\tConnected"
    } else {
        "Login\tDisconnected"
    }
}

fn dtn_label(connections: usize) -> String {
    match connections {
        0 => "DTN\tDisconnected".into(),
        1 => "DTN\t1 connection".into(),
        n => format!("DTN\t{n} connections"),
    }
}

// Two server bays, in menu order. Each lamp changes from a ring to a filled
// circle so the status survives macOS template tinting and monochrome displays.
fn rack_icon(login: bool, dtn: bool) -> Result<Icon, String> {
    let mut rgba = Vec::with_capacity(32 * 32 * 4);
    for online in [login, dtn] {
        let color = if cfg!(target_os = "macos") {
            [0, 0, 0]
        } else if online {
            [0, 158, 139]
        } else {
            [101, 120, 151]
        };
        for row in 0..16 {
            let y = (row as f32 - 7.5).abs();
            for column in 0..32 {
                let x = column as f32 + 0.5;
                let corner = ((x - 16.0).abs() - 12.0).max(0.0).hypot((y - 3.0).max(0.0));
                let vent = ((x - 10.0).abs() - 4.0).max(0.0).hypot(y);
                let lamp = (x - 24.0).hypot(y);
                let cutout = if online {
                    4.0 - lamp
                } else {
                    1.0 - (lamp - 3.0).abs()
                };
                let edge = (4.0 - corner).min(vent - 2.0).min(-cutout);
                let alpha = ((edge + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba.extend_from_slice(&[color[0], color[1], color[2], alpha]);
            }
        }
    }
    Icon::from_rgba_with_scale(rgba, 32, 32, 2.0).map_err(|e| format!("Invalid tray icon: {e}"))
}
