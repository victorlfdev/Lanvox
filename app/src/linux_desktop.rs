//! Linux desktop integration: a second launch (a clicked `lanvox://` link, or opening the app
//! again) hands its request to the running desktop over a private Unix socket, and a
//! StatusNotifierItem tray shows the voice state with its quick actions.
//!
//! Closing the window still quits on Linux (`desktop_shell::HAS_TRAY`): not every desktop
//! shows tray icons, and a hidden window with no icon could not be brought back.

use crate::desktop_shell::ShellState;
use crate::notifications::DesktopAction;
use std::sync::mpsc::Sender;
use std::sync::OnceLock;

static ACTIONS: OnceLock<(Sender<DesktopAction>, egui::Context)> = OnceLock::new();

/// Starts the integration for the desktop that holds the instance lock.
pub fn start(tx: Sender<DesktopAction>, ctx: egui::Context) {
    if ACTIONS.set((tx, ctx)).is_err() {
        return;
    }
    ipc::listen();
    tray::start();
}

fn send(action: DesktopAction) {
    if let Some((tx, ctx)) = ACTIONS.get() {
        let _ = tx.send(action);
        ctx.request_repaint();
    }
}

/// Hands an invitation to the running desktop; `false` if none answered.
pub fn forward_invite(invite: &str) -> bool {
    crate::invites::parse(invite).is_ok() && ipc::forward(&format!("invite {invite}"))
}

/// Brings the running desktop to the front; `false` if none answered.
pub fn forward_open() -> bool {
    ipc::forward("open")
}

/// A message alert whose click opens the message, as on Windows. `notify-send --wait`
/// reports the click; a few alerts at most wait at once, the rest are shown without it.
pub fn notify_message(title: &str, body: &str, host: &str, channel: u32, message: u64) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static WAITING: AtomicUsize = AtomicUsize::new(0);
    if WAITING.fetch_add(1, Ordering::SeqCst) >= 8 {
        WAITING.fetch_sub(1, Ordering::SeqCst);
        crate::notifications::notify(title, body);
        return;
    }
    let (title, body, host) = (title.to_owned(), body.to_owned(), host.to_owned());
    let spawned = std::thread::Builder::new()
        .name("lanvox-notify".into())
        .spawn(move || {
            let output = std::process::Command::new("notify-send")
                .args([
                    "--app-name=Lanvox",
                    "--action=default=Abrir",
                    "--wait",
                    "--",
                ])
                .args([&title, &body])
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output();
            if output.is_ok_and(|output| output.stdout.trim_ascii() == b"default") {
                send(DesktopAction::OpenMessage {
                    host,
                    channel,
                    message,
                });
            }
            WAITING.fetch_sub(1, Ordering::SeqCst);
        });
    if spawned.is_err() {
        WAITING.fetch_sub(1, Ordering::SeqCst);
    }
}

pub use shortcuts::{hotkey_status, push_to_talk_down, set_hotkeys};

pub fn show_tray(state: &ShellState) {
    tray::show(*state);
}

pub fn shutdown() {
    ipc::stop();
}

mod ipc {
    use std::io::{Read, Write};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use std::time::Duration;

    const MAX_REQUEST: u64 = 4096;
    const TIMEOUT: Duration = Duration::from_secs(2);

    static OWNED: OnceLock<PathBuf> = OnceLock::new();

    fn own_uid() -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    /// The socket lives only in a runtime folder that is this user's alone; there is no
    /// fallback to a shared folder such as /tmp.
    fn socket_path() -> Option<PathBuf> {
        let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
        let metadata = std::fs::symlink_metadata(&runtime).ok()?;
        if !metadata.is_dir() || metadata.uid() != own_uid() || metadata.mode() & 0o077 != 0 {
            return None;
        }
        // One desktop per configuration folder, like the Windows instance mutex.
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        dirs::config_dir().hash(&mut hash);
        Some(runtime.join(format!("lanvox-desktop-{:x}.sock", hash.finish())))
    }

    /// The user id at the other end of `stream`, from the kernel.
    fn peer_uid(stream: &UnixStream) -> Option<u32> {
        let mut credentials = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: the buffer and its length describe a valid `ucred` for SO_PEERCRED.
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut length,
            )
        };
        (result == 0 && length as usize == std::mem::size_of::<libc::ucred>())
            .then_some(credentials.uid)
    }

    pub fn forward(request: &str) -> bool {
        let Some(path) = socket_path() else {
            return false;
        };
        let Ok(mut stream) = UnixStream::connect(&path) else {
            return false;
        };
        if peer_uid(&stream) != Some(own_uid()) {
            return false;
        }
        let _ = stream.set_read_timeout(Some(TIMEOUT));
        let _ = stream.set_write_timeout(Some(TIMEOUT));
        if stream.write_all(format!("{request}\n").as_bytes()).is_err()
            || stream.shutdown(std::net::Shutdown::Write).is_err()
        {
            return false;
        }
        let mut answer = String::new();
        let _ = (&stream).take(16).read_to_string(&mut answer);
        answer == "ok\n"
    }

    pub fn listen() {
        let Some(path) = socket_path() else {
            eprintln!("Lanvox: XDG_RUNTIME_DIR privado indisponível; links não serão repassados à janela aberta.");
            return;
        };
        // The caller holds the desktop instance lock, so a socket here is a stale leftover.
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("Lanvox: não foi possível abrir {}: {error}", path.display());
                return;
            }
        };
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        let _ = OWNED.set(path);
        let spawned = std::thread::Builder::new()
            .name("lanvox-ipc".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    handle(stream);
                }
            });
        if let Err(error) = spawned {
            eprintln!("Lanvox: {error}");
        }
    }

    fn handle(mut stream: UnixStream) {
        if peer_uid(&stream) != Some(own_uid()) {
            return;
        }
        let _ = stream.set_read_timeout(Some(TIMEOUT));
        let _ = stream.set_write_timeout(Some(TIMEOUT));
        let mut request = String::new();
        if (&stream)
            .take(MAX_REQUEST + 1)
            .read_to_string(&mut request)
            .is_err()
            || request.len() as u64 > MAX_REQUEST
        {
            return;
        }
        let accepted = match parse(&request) {
            Some(action) => {
                super::send(action);
                true
            }
            None => false,
        };
        let _ = stream.write_all(if accepted { b"ok\n" } else { b"no\n" });
    }

    fn parse(request: &str) -> Option<super::DesktopAction> {
        use super::DesktopAction;
        let line = request.strip_suffix('\n')?;
        if line == "open" {
            return Some(DesktopAction::Open);
        }
        let invite = line.strip_prefix("invite ")?;
        // Only a well-formed invitation reaches the app; it is shown, never joined on its own.
        crate::invites::parse(invite).ok()?;
        Some(DesktopAction::OpenInvite(invite.to_owned()))
    }

    pub fn stop() {
        if let Some(path) = OWNED.get() {
            let _ = std::fs::remove_file(path);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_open_and_valid_invites_are_accepted() {
            assert!(matches!(
                parse("open\n"),
                Some(super::super::DesktopAction::Open)
            ));
            assert!(parse("open").is_none());
            assert!(parse("open\nextra\n").is_none());
            assert!(parse("invite https://example.com\n").is_none());
            assert!(parse("exit\n").is_none());
        }

        #[test]
        fn peer_credentials_report_this_user() {
            let (a, _b) = UnixStream::pair().unwrap();
            assert_eq!(peer_uid(&a), Some(own_uid()));
        }
    }
}

/// System-wide shortcuts through the GlobalShortcuts portal: the desktop asks the person to
/// confirm each one and owns the actual keys (no reading of other apps' input). The app's
/// own combinations are only offered as the preferred triggers.
mod shortcuts {
    use super::{send, DesktopAction};
    use crate::settings::Hotkey;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Once;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
    const MUTE: &str = "mute";
    const DEAFEN: &str = "deafen";
    const PUSH_TO_TALK: &str = "push-to-talk";

    /// Whether each shortcut is wanted in the app's settings (off while one is being recorded).
    static MUTE_WANTED: AtomicBool = AtomicBool::new(false);
    static DEAFEN_WANTED: AtomicBool = AtomicBool::new(false);
    /// Whether the desktop has a key assigned to each shortcut.
    static MUTE_BOUND: AtomicBool = AtomicBool::new(false);
    static DEAFEN_BOUND: AtomicBool = AtomicBool::new(false);
    static PTT_DOWN: AtomicBool = AtomicBool::new(false);
    static STARTED: Once = Once::new();

    pub fn set_hotkeys(mute: Hotkey, deafen: Hotkey) {
        MUTE_WANTED.store(mute.is_set(), Ordering::Relaxed);
        DEAFEN_WANTED.store(deafen.is_set(), Ordering::Relaxed);
        if !(mute.is_set() || deafen.is_set()) {
            return;
        }
        STARTED.call_once(|| {
            let spawned = std::thread::Builder::new()
                .name("lanvox-shortcuts".into())
                .spawn(move || {
                    if let Err(error) = run(mute, deafen) {
                        eprintln!("Lanvox: atalhos globais indisponíveis: {error}");
                    }
                });
            if let Err(error) = spawned {
                eprintln!("Lanvox: {error}");
            }
        });
    }

    /// (mute, deafen) handled system-wide; the window handles the rest while focused.
    pub fn hotkey_status() -> (bool, bool) {
        (
            MUTE_WANTED.load(Ordering::Relaxed) && MUTE_BOUND.load(Ordering::Relaxed),
            DEAFEN_WANTED.load(Ordering::Relaxed) && DEAFEN_BOUND.load(Ordering::Relaxed),
        )
    }

    pub fn push_to_talk_down() -> bool {
        PTT_DOWN.load(Ordering::Relaxed)
    }

    /// The XDG shortcut text for `hotkey` ("CTRL+SHIFT+m"), if it has a key name.
    pub(super) fn trigger(hotkey: Hotkey) -> Option<String> {
        let key = match hotkey.vk {
            0x30..=0x39 => (hotkey.vk as u8 as char).to_string(),
            0x41..=0x5A => (hotkey.vk as u8 as char).to_ascii_lowercase().to_string(),
            0x70..=0x87 => format!("F{}", hotkey.vk - 0x6F),
            0xC0 => "grave".into(),
            0x14 => "Caps_Lock".into(),
            0xA0 => "Shift_L".into(),
            0xA1 => "Shift_R".into(),
            0xA2 => "Control_L".into(),
            0xA3 => "Control_R".into(),
            0xA4 => "Alt_L".into(),
            0xA5 => "Alt_R".into(),
            _ => return None,
        };
        let mut parts = Vec::new();
        if hotkey.ctrl {
            parts.push("CTRL".to_string());
        }
        if hotkey.alt {
            parts.push("ALT".to_string());
        }
        if hotkey.shift {
            parts.push("SHIFT".to_string());
        }
        parts.push(key);
        Some(parts.join("+"))
    }

    fn failed(context: &'static str) -> impl Fn(zbus::Error) -> String {
        move |error| format!("{context}: {error}")
    }

    /// Calls a portal method that answers through a Request object, and waits for it.
    fn request(
        connection: &Connection,
        portal: &Proxy<'_>,
        method: &'static str,
        body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
        token: &str,
    ) -> Result<HashMap<String, OwnedValue>, String> {
        let sender = connection
            .unique_name()
            .ok_or("sem nome no barramento")?
            .trim_start_matches(':')
            .replace('.', "_");
        let path = format!("{PORTAL_PATH}/request/{sender}/{token}");
        let request = Proxy::new(connection, PORTAL, path, "org.freedesktop.portal.Request")
            .map_err(failed(method))?;
        let mut responses = request.receive_signal("Response").map_err(failed(method))?;
        portal.call_method(method, body).map_err(failed(method))?;
        let message = responses.next().ok_or("o portal não respondeu")?;
        let (code, results): (u32, HashMap<String, OwnedValue>) =
            message.body().deserialize().map_err(|e| e.to_string())?;
        match code {
            0 => Ok(results),
            1 => Err(format!("{method}: recusado pelo usuário")),
            _ => Err(format!("{method}: falhou ({code})")),
        }
    }

    type Shortcuts = Vec<(String, HashMap<String, OwnedValue>)>;

    /// Records which shortcuts have a key assigned by the desktop.
    fn note_bound(shortcuts: &Shortcuts) {
        let assigned = |id: &str| {
            shortcuts.iter().any(|(name, properties)| {
                name == id
                    && properties
                        .get("trigger_description")
                        .and_then(|value| <&str>::try_from(value).ok())
                        .is_some_and(|text| !text.trim().is_empty())
            })
        };
        MUTE_BOUND.store(assigned(MUTE), Ordering::Relaxed);
        DEAFEN_BOUND.store(assigned(DEAFEN), Ordering::Relaxed);
    }

    fn run(mute: Hotkey, deafen: Hotkey) -> Result<(), String> {
        // A connection of our own: registering the app id applies to the whole connection.
        let connection = Connection::session().map_err(failed("barramento de sessão"))?;
        let registry = Proxy::new(
            &connection,
            PORTAL,
            PORTAL_PATH,
            "org.freedesktop.host.portal.Registry",
        )
        .map_err(failed("portal"))?;
        // Older portals have no registry; they identify the app on their own.
        let _ = registry.call_method(
            "Register",
            &(crate::branding::LINUX_APP_ID, HashMap::<&str, Value>::new()),
        );
        let portal = Proxy::new(
            &connection,
            PORTAL,
            PORTAL_PATH,
            "org.freedesktop.portal.GlobalShortcuts",
        )
        .map_err(failed("portal"))?;
        let token = format!("lanvox{}", std::process::id());
        let created = request(
            &connection,
            &portal,
            "CreateSession",
            &(HashMap::from([
                ("handle_token", Value::from(format!("{token}a"))),
                ("session_handle_token", Value::from(token.clone())),
            ]),),
            &format!("{token}a"),
        )?;
        let session: OwnedObjectPath = created
            .get("session_handle")
            .and_then(|value| <&str>::try_from(value).ok())
            .and_then(|path| OwnedObjectPath::try_from(path.to_owned()).ok())
            .ok_or("sessão de atalhos inválida")?;

        let describe = |description: &'static str, preferred: Option<String>| {
            let mut properties = HashMap::from([("description", Value::from(description))]);
            if let Some(preferred) = preferred {
                properties.insert("preferred_trigger", Value::from(preferred));
            }
            properties
        };
        let shortcuts = vec![
            (
                MUTE,
                describe("Ativar ou desativar o microfone", trigger(mute)),
            ),
            (
                DEAFEN,
                describe("Ativar ou desativar o áudio", trigger(deafen)),
            ),
            (
                PUSH_TO_TALK,
                describe("Falar enquanto pressionado (aperte para falar)", None),
            ),
        ];
        let bound = request(
            &connection,
            &portal,
            "BindShortcuts",
            &(
                session.clone(),
                shortcuts,
                "",
                HashMap::from([("handle_token", Value::from(format!("{token}b")))]),
            ),
            &format!("{token}b"),
        )?;
        if let Some(list) = bound
            .get("shortcuts")
            .and_then(|value| Shortcuts::try_from(value.try_clone().ok()?).ok())
        {
            note_bound(&list);
        }

        let changed = portal
            .receive_signal("ShortcutsChanged")
            .map_err(failed("portal"))?;
        let ours = session.clone();
        std::thread::Builder::new()
            .name("lanvox-shortcuts-changed".into())
            .spawn(move || {
                for message in changed {
                    if let Ok((path, list)) =
                        message.body().deserialize::<(OwnedObjectPath, Shortcuts)>()
                    {
                        if path == ours {
                            note_bound(&list);
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let released = portal
            .receive_signal("Deactivated")
            .map_err(failed("portal"))?;
        let ours = session.clone();
        std::thread::Builder::new()
            .name("lanvox-shortcuts-up".into())
            .spawn(move || {
                for message in released {
                    if let Ok((path, id, _, _)) = message.body().deserialize::<(
                        OwnedObjectPath,
                        String,
                        u64,
                        HashMap<String, OwnedValue>,
                    )>() {
                        if path == ours && id == PUSH_TO_TALK {
                            PTT_DOWN.store(false, Ordering::Relaxed);
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let pressed = portal
            .receive_signal("Activated")
            .map_err(failed("portal"))?;
        for message in pressed {
            let Ok((path, id, _, _)) =
                message
                    .body()
                    .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
            else {
                continue;
            };
            if path != session {
                continue;
            }
            match id.as_str() {
                MUTE if MUTE_WANTED.load(Ordering::Relaxed) => send(DesktopAction::ToggleMute),
                DEAFEN if DEAFEN_WANTED.load(Ordering::Relaxed) => {
                    send(DesktopAction::ToggleDeafen)
                }
                PUSH_TO_TALK => PTT_DOWN.store(true, Ordering::Relaxed),
                _ => {}
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn triggers_follow_the_xdg_shortcut_format() {
            assert_eq!(
                trigger(Hotkey::new(true, true, false, 0x4D)).as_deref(),
                Some("CTRL+SHIFT+m")
            );
            assert_eq!(
                trigger(Hotkey::new(false, false, true, 0x74)).as_deref(),
                Some("ALT+F5")
            );
            assert_eq!(
                trigger(Hotkey::new(false, false, false, 0xA3)).as_deref(),
                Some("Control_R")
            );
            assert_eq!(trigger(Hotkey::none()), None);
        }
    }
}

mod tray {
    use super::send;
    use crate::desktop_shell::{ShellState, TrayMood};
    use crate::notifications::DesktopAction;
    use ksni::blocking::{Handle, TrayMethods};
    use ksni::menu::{CheckmarkItem, StandardItem};
    use ksni::{Icon, MenuItem, ToolTip, Tray};
    use std::sync::OnceLock;

    static HANDLE: OnceLock<Handle<LanvoxTray>> = OnceLock::new();
    const SIZES: [i32; 3] = [22, 32, 64];

    struct LanvoxTray {
        state: ShellState,
        icons: Vec<Icon>,
    }

    fn icons(mood: TrayMood) -> Vec<Icon> {
        SIZES
            .iter()
            .map(|&size| Icon {
                width: size,
                height: size,
                // RGBA rows to the ARGB32 big-endian pixels the specification asks for.
                data: crate::desktop_shell::tray_picture(mood, size)
                    .into_iter()
                    .flat_map(|[r, g, b, a]| [a, r, g, b])
                    .collect(),
            })
            .collect()
    }

    fn item(label: &str, action: DesktopAction) -> MenuItem<LanvoxTray> {
        StandardItem {
            label: label.into(),
            activate: Box::new(move |_| send(action.clone())),
            ..Default::default()
        }
        .into()
    }

    impl Tray for LanvoxTray {
        fn id(&self) -> String {
            "lanvox".into()
        }

        fn title(&self) -> String {
            "Lanvox".into()
        }

        fn icon_pixmap(&self) -> Vec<Icon> {
            self.icons.clone()
        }

        fn tool_tip(&self) -> ToolTip {
            ToolTip {
                title: self.state.tooltip(),
                ..Default::default()
            }
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            send(DesktopAction::Open);
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            let mut menu = vec![item("Abrir o Lanvox", DesktopAction::Open)];
            if self.state.connected {
                menu.push(MenuItem::Separator);
                menu.push(
                    CheckmarkItem {
                        label: "Microfone desativado".into(),
                        checked: self.state.muted,
                        activate: Box::new(|_| send(DesktopAction::ToggleMute)),
                        ..Default::default()
                    }
                    .into(),
                );
                menu.push(
                    CheckmarkItem {
                        label: "Áudio desativado".into(),
                        checked: self.state.deafened,
                        activate: Box::new(|_| send(DesktopAction::ToggleDeafen)),
                        ..Default::default()
                    }
                    .into(),
                );
                menu.push(item("Sair da voz", DesktopAction::LeaveVoice));
            }
            menu.push(MenuItem::Separator);
            menu.push(item("Configurações", DesktopAction::Settings));
            menu.push(item("Sair do Lanvox", DesktopAction::Exit));
            menu
        }
    }

    pub fn start() {
        let tray = LanvoxTray {
            state: ShellState::default(),
            icons: icons(TrayMood::Idle),
        };
        match tray.spawn() {
            Ok(handle) => {
                let _ = HANDLE.set(handle);
            }
            // No StatusNotifierItem host (e.g. GNOME without the extension): no tray.
            Err(error) => eprintln!("Lanvox: bandeja indisponível: {error}"),
        }
    }

    pub fn show(state: ShellState) {
        let Some(handle) = HANDLE.get() else {
            return;
        };
        handle.update(|tray| {
            if tray.state.mood() != state.mood() {
                tray.icons = icons(state.mood());
            }
            tray.state = state;
        });
    }
}
