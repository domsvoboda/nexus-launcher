//! Steam Deck Guide ownership. Only the local evdev sample provides input.
//! Winebus can attest to capture or disconnect; it cannot send UI actions.
use crate::input::PadFrame;
use std::{
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener, UnixStream},
    },
    time::{Duration, Instant},
};

pub(crate) const SESSION: &str = "NEXUS_GUIDE_SESSION";
pub(crate) const DESKTOP_SESSION: &str = "NEXUS_DESKTOP_GUIDE_SESSION";
#[path = "desktop_overlay_keyboard.rs"]
pub(crate) mod keyboard;
// Compositor and pad ownership are independent. In particular Steam on KDE
// has a virtual pad but no Gamescope input-owner property.
pub(crate) fn kde_wayland() -> bool {
    let eq=|name:&str,value:&str|std::env::var_os(name).as_deref()==Some(std::ffi::OsStr::new(value));
    let display=|name:&str,prefix:&str|std::env::var(name).is_ok_and(|v| {
        let value=if prefix==":" {v.strip_suffix(".0").unwrap_or(&v)}else{&v};
        value.strip_prefix(prefix).is_some_and(|s|!s.is_empty() && s.len()<=5 && s.bytes().all(|b|b.is_ascii_digit()))
    });
    eq("XDG_SESSION_TYPE","wayland") && eq("XDG_CURRENT_DESKTOP","KDE")
        && std::env::var_os("XDG_SESSION_DESKTOP").is_none_or(|v|v.to_str().is_some_and(|s|matches!(s.to_ascii_lowercase().as_str(),"kde"|"plasma"|"plasmawayland")))
        && display("WAYLAND_DISPLAY","wayland-") && display("DISPLAY",":")
        && ["GAMESCOPE_WAYLAND_DISPLAY","GAMESCOPE_MULTIPLE_XWAYLANDS","NEXUS_RUST_GAMESCOPE_GUIDE"]
            .iter().all(|key|std::env::var_os(key).is_none())
}
pub(crate) fn kde_steam() -> bool {
    kde_wayland() && crate::steam_context::Steam::current().is_ok_and(|s| s.is_some())
}
pub(crate) fn desktop() -> bool {
    kde_wayland() && ["SteamAppId","SteamGameId","SteamOverlayGameId","STEAM_COMPAT_APP_ID","STEAM_COMPAT_DATA_PATH",
            "STEAM_COMPAT_CLIENT_INSTALL_PATH","STEAM_RUNTIME","SteamClientLaunch","SteamVirtualGamepadInfo",
            "SteamVirtualGamepadInfo_Proton","NEXUS_RUST_STEAM_CONTEXT_INVALID","NEXUS_STEAM_OVERLAY_FILTERED",
            "XODUS_NEXUS_STEAM_OVERLAY_FILTERED"].iter().all(|key|std::env::var_os(key).is_none())
}
pub(crate) fn session_key(steam: bool) -> &'static str {
    if steam {
        SESSION
    } else {
        DESKTOP_SESSION
    }
}
// Device enumeration can change after prefix bootstrap. Offer the same
// operation token to the applicable Wine backends, but arm only the selected
// node's socket. SDL excludes Steam virtual pads; udev only filters those.
pub(crate) fn session_keys(steam: bool, tools: &crate::game_tools::Captured) -> &'static [&'static str] {
    if steam && tools.environment.get("PROTON_NO_STEAMINPUT").map(String::as_str) != Some("1") {
        &[SESSION, DESKTOP_SESSION]
    } else {
        &[DESKTOP_SESSION]
    }
}

/// A shortcut's SteamGameId has its app id in the high word. Gamescope
/// publishes the current input app separately from the rendered base app.
/// Never query X11 synchronously on the event loop or capture an X11 key.
#[derive(Default)]
pub(crate) struct Foreground {
    state: Option<std::sync::Arc<std::sync::Mutex<Option<Sample>>>>,
    desktop: Option<(String, std::sync::Arc<DesktopState>)>,
    keyboard_since: Option<Instant>,
}
#[derive(Clone, Copy)]
struct Sample {
    at: Instant,
    input: u32,
    keyboard_base: Option<u32>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Owner {
    Game,
    Keyboard,
}
fn owner(
    sample: Sample,
    app: u32,
    composing: bool,
    since: &mut Option<Instant>,
    now: Instant,
) -> Option<Owner> {
    if now.saturating_duration_since(sample.at) >= Duration::from_millis(300) {
        return None;
    }
    if sample.input == app {
        *since = None;
        return Some(Owner::Game);
    }
    if composing
        && sample.input == 769
        && sample.keyboard_base == Some(app)
        && now.saturating_duration_since(*since.get_or_insert(now)) < Duration::from_secs(120)
    {
        return Some(Owner::Keyboard);
    }
    None
}
type X = x11rb::rust_connection::RustConnection;
fn atom(c: &X, name: &[u8]) -> Option<u32> {
    use x11rb::protocol::xproto::ConnectionExt;
    let id = c.intern_atom(true, name).ok()?.reply().ok()?.atom;
    (id != 0).then_some(id)
}
fn cardinal(c: &X, root: u32, key: u32) -> Option<u32> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
    let reply = c
        .get_property(false, root, key, AtomEnum::CARDINAL, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    if reply.type_ != u32::from(AtomEnum::CARDINAL) || reply.bytes_after != 0 {
        return None;
    }
    let value = reply.value32()?.next();
    value
}
fn xclient(c: &X, xid: u32) -> Option<u32> {
    use x11rb::protocol::res::{self, ConnectionExt};
    let clients = c.res_query_clients().ok()?.reply().ok()?.clients;
    if clients.len() > 4096 {
        return None;
    }
    let base = clients
        .iter()
        .find(|r| r.resource_base != 0 && xid & !r.resource_mask == r.resource_base)?
        .resource_base;
    let spec = res::ClientIdSpec {
        client: base,
        mask: res::ClientIdMask::LOCAL_CLIENT_PID,
    };
    let reply = c.res_query_client_ids(&[spec]).ok()?.reply().ok()?;
    let [id] = reply.ids.as_slice() else {
        return None;
    };
    let [pid] = *id.value.as_slice() else {
        return None;
    };
    (id.spec.client == base && id.spec.mask == spec.mask && pid > 1).then_some(pid)
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct DesktopWindow {
    xid: u32,
    pid: u32,
    start: u64,
}
#[derive(Default)]
struct DesktopState {
    current: std::sync::Mutex<Option<(Instant, DesktopWindow)>>,
    changed: std::sync::Condvar,
}
#[derive(Clone)]
pub(crate) struct Permit {
    state: std::sync::Weak<DesktopState>,
    window: DesktopWindow,
}
impl Permit {
    // The non-activating panel may stay up only over the original foreground
    // XWayland window. Never follow a different window of the same process.
    pub(crate) fn current(&self) -> bool {
        self.state.upgrade().is_some_and(|state| {
            state.current.lock().is_ok_and(|sample| {
                sample.is_some_and(|(at, w)| w == self.window && at.elapsed() < Duration::from_millis(80))
            })
        })
    }
    // Ask for another fresh sample after rendering, immediately before the
    // first visible commit. Never block the launcher or call X on its thread.
    pub(crate) fn verify(&self) -> bool {
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        let now = Instant::now();
        let Ok(initial) = state.current.lock() else {
            return false;
        };
        let Ok((sample, _)) =
            state
                .changed
                .wait_timeout_while(initial, Duration::from_millis(100), |v| {
                    v.is_some_and(|(t, w)| w == self.window && t < now)
                })
        else {
            return false;
        };
        sample.is_some_and(|(t, w)| {
            t >= now && w == self.window && t.elapsed() < Duration::from_millis(60)
        })
    }
}
// KWin's XWayland bridge must agree on both the active toplevel and real
// keyboard focus. Wine supplies getpid() in _NET_WM_PID. Never match by title,
// class, compositor label or the presence of a running game alone.
fn desktop_window(c: &X, root: u32, session: &str) -> Option<DesktopWindow> {
    focused_window(c, root, &format!("{DESKTOP_SESSION}={session}"))
}
fn has_marker(environment: &[u8], marker: &str) -> bool {
    environment.split_inclusive(|&b| b == 0)
        .any(|s| s.strip_suffix(&[0]) == Some(marker.as_bytes()))
}
fn focused_window(c: &X, root: u32, marker: &str) -> Option<DesktopWindow> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, MapState};
    let active = c
        .get_property(
            false,
            root,
            atom(c, b"_NET_ACTIVE_WINDOW")?,
            AtomEnum::WINDOW,
            0,
            1,
        )
        .ok()?
        .reply()
        .ok()?;
    if active.type_ != u32::from(AtomEnum::WINDOW) || active.bytes_after != 0 {
        return None;
    }
    let window = active.value32()?.next()?;
    if window <= 1
        || c.get_window_attributes(window)
            .ok()?
            .reply()
            .ok()?
            .map_state
            != MapState::VIEWABLE
    {
        return None;
    }
    let focus = c.get_input_focus().ok()?.reply().ok()?.focus;
    let mut node = focus;
    for _ in 0..8 {
        if node == window {
            break;
        }
        if node <= 1 || node == root {
            return None;
        }
        node = c.query_tree(node).ok()?.reply().ok()?.parent;
    }
    if node != window {
        return None;
    }
    let pid = cardinal(c, window, atom(c, b"_NET_WM_PID")?)?;
    if pid <= 1 {
        return None;
    }
    let host = xclient(c, window)?;
    if focus != window && xclient(c, focus)? != host {
        return None;
    }
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let end = stat.iter().rposition(|b| *b == b')')?;
    let start = std::str::from_utf8(&stat[end + 1..])
        .ok()?
        .split_ascii_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    // SteamRT shares the desktop PID namespace. Never accept a translated or foreign PID.
    if host != pid {return None;}
    let mut environment = Vec::new();
    std::fs::File::open(format!("/proc/{pid}/environ"))
        .ok()?
        .take(262144)
        .read_to_end(&mut environment)
        .ok()?;
    if !has_marker(&environment, marker) {
        return None;
    }
    (c.get_input_focus().ok()?.reply().ok()?.focus == focus && xclient(c, window)? == host)
        .then_some(DesktopWindow {
            xid: window,
            pid: host,
            start,
        })
}
impl Foreground {
    pub(crate) fn permit(&self) -> Option<Permit> {
        let state = &self.desktop.as_ref()?.1;
        let (at, window) = (*state.current.lock().ok()?)?;
        (at.elapsed() < Duration::from_millis(80)).then(|| Permit {
            state: std::sync::Arc::downgrade(state),
            window,
        })
    }
    pub(crate) fn desktop_game(&mut self, session: &str, steam: bool) -> Option<Owner> {
        use x11rb::connection::Connection;
        let marker = format!("{}={session}", session_key(steam));
        if self.desktop.as_ref().is_none_or(|(id, _)| id != &marker) {
            let display = crate::native_overlay::x11_display_name()?;
            let state = std::sync::Arc::new(DesktopState::default());
            let weak = std::sync::Arc::downgrade(&state);
            let name = marker.clone();
            std::thread::Builder::new()
                .name("nexus-desktop-focus".into())
                .spawn(move || {
                    let mut source = None;
                    while weak.strong_count() > 0 {
                        if source.is_none() {
                            source = x11rb::connect(Some(&display)).ok();
                        }
                        let at = Instant::now();
                        let valid = source.as_ref().and_then(|(c, i)| {
                            focused_window(c, c.setup().roots.get(*i)?.root, &name)
                        });
                        let Some(shared) = weak.upgrade() else {
                            break;
                        };
                        if let Ok(mut lock) = shared.current.lock() {
                            *lock = valid.map(|w| (at, w));
                            shared.changed.notify_all();
                        }
                        drop(shared);
                        if source.as_ref().is_some_and(|(c, _)| c.flush().is_err()) {
                            source = None;
                        }
                        std::thread::sleep(Duration::from_millis(if source.is_some() {
                            25
                        } else {
                            500
                        }));
                    }
                })
                .ok()?;
            self.desktop = Some((marker, state));
        }
        self.permit().map(|_| Owner::Game)
    }
}
fn server(name: &str) -> Option<(X, u32, u32, u32)> {
    use x11rb::connection::Connection;
    let (c, i) = x11rb::connect(Some(name)).ok()?;
    let root = c.setup().roots.get(i)?.root;
    let pid = cardinal(&c, root, atom(&c, b"GAMESCOPE_PID")?)?;
    let id = cardinal(&c, root, atom(&c, b"GAMESCOPE_XWAYLAND_SERVER_ID")?)?;
    (pid != 0).then_some((c, root, pid, id))
}
fn focus_source() -> Option<(X, u32, u32)> {
    let display = crate::native_overlay::x11_display_name()?;
    let (mut c, mut root, pid, id) = server(&display)?;
    if id != 0 {
        // A game can inherit server N while only server zero publishes focus.
        // Consecutive display numbers are only a hint, never a proof. Do not
        // scan displays. Require the same Gamescope PID and explicit ID zero.
        let number = display
            .trim_start_matches("unix")
            .strip_prefix(':')?
            .split('.')
            .next()?
            .parse::<u32>()
            .ok()?;
        let (base, window, owner, index) = server(&format!(":{}", number.checked_sub(id)?))?;
        if owner != pid || index != 0 {
            return None;
        }
        c = base;
        root = window;
    }
    let key = atom(&c, b"GAMESCOPE_FOCUSED_APP")?;
    Some((c, root, key))
}
// Gamescope keeps the exclusive layer's keyboard focus under Steam's mode-2
// OSK, but publishes Steam as the pointer owner. Never accept a mode-1 menu.
fn keyboard_base(c: &X, root: u32) -> Option<u32> {
    use x11rb::protocol::xproto::{ConnectionExt, MapState};
    let app = cardinal(c, root, atom(c, b"GAMESCOPE_FOCUSED_APP_GFX")?)?;
    let overlay = atom(c, b"STEAM_OVERLAY")?;
    let mode = atom(c, b"STEAM_INPUT_FOCUS")?;
    let mut found = false;
    for window in c
        .query_tree(root)
        .ok()?
        .reply()
        .ok()?
        .children
        .into_iter()
        .rev()
        .take(128)
    {
        if cardinal(c, window, overlay).unwrap_or_default() == 0 {
            continue;
        }
        let value = cardinal(c, window, mode).unwrap_or_default();
        if value == 0
            || c.get_window_attributes(window)
                .ok()?
                .reply()
                .ok()?
                .map_state
                != MapState::VIEWABLE
        {
            continue;
        }
        if value != 2 {
            return None;
        }
        found = true;
    }
    found.then_some(app)
}
impl Foreground {
    pub fn owner(&mut self, game: &str, composing: bool) -> Option<Owner> {
        let Ok(game) = game.parse::<u64>() else {
            return None;
        };
        let app = if game > u32::MAX as u64 {
            (game >> 32) as u32
        } else {
            game as u32
        };
        if app == 0 {
            return None;
        }
        let state = self.state.get_or_insert_with(|| {
            let state = std::sync::Arc::new(std::sync::Mutex::new(None));
            let weak = std::sync::Arc::downgrade(&state);
            let _ = std::thread::Builder::new()
                .name("nexus-guide-focus".into())
                .spawn(move || {
                    let mut source = None;
                    while let Some(shared) = weak.upgrade() {
                        let now = Instant::now();
                        if source.is_none() {
                            source = focus_source();
                        }
                        let current = source.as_ref().and_then(|(c, root, key)| {
                            let input = cardinal(c, *root, *key)?;
                            Some(Sample {
                                at: now,
                                input,
                                keyboard_base: if input == 769 {
                                    keyboard_base(c, *root)
                                } else {
                                    None
                                },
                            })
                        });
                        if current.is_none() {
                            source = None;
                        }
                        if let Ok(mut lock) = shared.lock() {
                            *lock = current;
                        }
                        drop(shared);
                        std::thread::sleep(Duration::from_millis(if source.is_some() {
                            80
                        } else {
                            800
                        }));
                    }
                });
            state
        });
        let sample = (*state.lock().ok()?)?;
        owner(
            sample,
            app,
            composing,
            &mut self.keyboard_since,
            Instant::now(),
        )
    }
}
pub(crate) fn gamescope() -> bool {
    ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP"]
        .iter()
        .any(|k| {
            std::env::var(k)
                .is_ok_and(|v| v.split(':').any(|s| s.eq_ignore_ascii_case("gamescope")))
        })
}
pub(crate) fn session() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}
fn addr(name: &str, device: &str) -> io::Result<SocketAddr> {
    if name.len() != 32
        || !name
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    SocketAddr::from_abstract_name(format!("nexus-guide-{name}{device}"))
}
fn same_user(stream: &UnixStream) -> bool {
    use nix::libc;
    let mut peer = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the kernel initializes exactly one ucred on success; verify length before reading.
    unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            peer.as_mut_ptr().cast(),
            &mut size,
        ) == 0
            && size as usize == std::mem::size_of::<libc::ucred>()
            && peer.assume_init().uid == libc::geteuid()
    }
}
#[derive(Default)]
pub(crate) struct Link {
    session: String,
    device: String,
    listener: Option<UnixListener>,
    peer: Option<UnixStream>,
    heard: Option<Instant>,
    ping: Option<Instant>,
    chord: Option<Instant>,
    opened: Option<Instant>,
    focused: bool,
    picker: bool,
    stopping: Option<Instant>,
}
impl Link {
    pub fn captured(&self) -> bool {
        self.opened.is_some()
    }
    pub fn request_picker(&mut self, pending: bool) {
        self.picker = pending;
    }
    pub fn closing(&mut self) -> bool {
        self.stopping.get_or_insert_with(Instant::now).elapsed() < Duration::from_millis(350)
    }
    pub fn focused(&mut self, ready: bool) -> bool {
        if ready {
            self.focused = true;
            return true;
        }
        !self.focused
            && self.opened.is_some_and(|t| {
                t.elapsed()
                    < if kde_wayland() {
                        Duration::from_millis(600)
                    } else {
                        Duration::from_secs(3)
                    }
            })
    }
    pub fn poll(&mut self, name: &str, device: &str, pad: &PadFrame) -> io::Result<bool> {
        let now = Instant::now();
        if self.session != name || self.device != device {
            if self.captured() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            *self = Self::default();
            let listener = UnixListener::bind_addr(&addr(name, device)?)?;
            listener.set_nonblocking(true)?;
            self.session = name.into();
            self.device = device.into();
            self.listener = Some(listener);
        }
        if pad.buttons[8] && pad.buttons[9] && !pad.buttons[16] {
            self.chord = Some(now);
        }
        if self.peer.is_none() {
            match self.listener.as_ref().unwrap().accept() {
                Ok((s, _)) if same_user(&s) => {
                    s.set_nonblocking(true)?;
                    self.peer = Some(s);
                    self.heard = Some(now);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                _ => return Err(io::ErrorKind::PermissionDenied.into()),
            }
        }
        if self
            .heard
            .is_none_or(|t| now.duration_since(t) > Duration::from_millis(400))
        {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let stream = self.peer.as_mut().unwrap();
        let mut buf = [0; 16];
        let mut open = false;
        match stream.read(&mut buf) {
            Ok(0) => return Err(io::ErrorKind::BrokenPipe.into()),
            Ok(n) => {
                self.heard = Some(now);
                for b in &buf[..n] {
                    match b {
                        b'I' if self.opened.is_none() => (),
                        b'O' if self.opened.is_some() => (),
                        b'O' if self.picker
                            || self.chord.is_some_and(|t| {
                                now.duration_since(t) < Duration::from_millis(250)
                            }) =>
                        {
                            self.opened = Some(now);
                            self.ping = None;
                            open = true;
                        }
                        _ => return Err(io::ErrorKind::InvalidData.into()),
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
            Err(e) => return Err(e),
        }
        if self
            .ping
            .is_none_or(|t| now.duration_since(t) > Duration::from_millis(80))
        {
            stream.write_all(if self.opened.is_some() {
                b"K"
            } else if self.picker {
                b"P"
            } else {
                b"A"
            })?;
            self.ping = Some(now);
        }
        Ok(open)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kde_steam_requires_exact_session_and_original_focused_window() {
        let session = session().unwrap();
        let marker = format!("{}={session}", session_key(true));
        assert!(has_marker(format!("X=1\0{SESSION}={session}\0").as_bytes(), &marker));
        for invalid in [format!("{DESKTOP_SESSION}={session}\0"), format!("{SESSION}=other\0"),
                        format!("X={marker}\0"), format!("{marker}0\0"), marker.clone()] {
            assert!(!has_marker(invalid.as_bytes(), &marker));
        }
        let state = std::sync::Arc::new(DesktopState::default());
        let window = DesktopWindow { xid: 2, pid: 3, start: 4 };
        let permit = Permit { state: std::sync::Arc::downgrade(&state), window };
        let set = |sample| *state.current.lock().unwrap() = sample;
        set(Some((Instant::now(), window)));
        assert!(permit.current());
        for other in [DesktopWindow { xid: 5, ..window }, DesktopWindow { pid: 6, ..window },
                      DesktopWindow { start: 7, ..window }] {
            set(Some((Instant::now(), other)));
            assert!(!permit.current());
        }
        set(Some((Instant::now() - Duration::from_millis(100), window)));
        assert!(!permit.current());
        set(None);
        assert!(!permit.current());
    }
    #[test]
    fn steam_keyboard_requires_live_composer_same_game_and_fresh_mode_two() {
        let at = Instant::now();
        let app = 3000000001;
        let mut since = None;
        let game = Sample {
            at,
            input: app,
            keyboard_base: None,
        };
        let osk = Sample {
            at,
            input: 769,
            keyboard_base: Some(app),
        };
        assert_eq!(owner(game, app, false, &mut since, at), Some(Owner::Game));
        assert_eq!(owner(osk, app, true, &mut since, at), Some(Owner::Keyboard));
        assert_eq!(owner(osk, app, false, &mut since, at), None);
        for invalid in [
            Sample { input: 770, ..osk },
            Sample {
                keyboard_base: None,
                ..osk
            },
            Sample {
                keyboard_base: Some(42),
                ..osk
            },
        ] {
            assert_eq!(owner(invalid, app, true, &mut since, at), None);
        }
        assert_eq!(
            owner(osk, app, true, &mut since, at + Duration::from_millis(301)),
            None
        );
        let later = at + Duration::from_secs(121);
        assert_eq!(
            owner(Sample { at: later, ..osk }, app, true, &mut since, later),
            None
        );
        assert_eq!(
            owner(Sample { at: later, ..game }, app, true, &mut since, later),
            Some(Owner::Game)
        );
        assert!(since.is_none());
    }
    #[test]
    fn lease_is_not_an_input_channel() {
        let name = session().unwrap();
        let mut link = Link::default();
        let mut pad = PadFrame::default();
        assert!(!link.poll(&name, "one", &pad).unwrap());
        assert!(UnixStream::connect_addr(&addr(&name, "two").unwrap()).is_err());
        let mut bus = UnixStream::connect_addr(&addr(&name, "one").unwrap()).unwrap();
        bus.write_all(b"O").unwrap();
        assert!(link.poll(&name, "one", &pad).is_err());
        pad.buttons[8] = true;
        pad.buttons[9] = true;
        bus.write_all(b"O").unwrap();
        assert!(link.poll(&name, "one", &pad).unwrap());
        assert!(link.focused(true));
        assert!(!link.focused(false));
        assert!(link.poll(&name, "two", &pad).is_err());
        drop(bus);
        assert!(link.poll(&name, "one", &pad).is_err());
    }
}
