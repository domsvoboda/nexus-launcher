//! Modal keyboard ownership for a desktop Guide over an active Wine fullscreen.
//! The XWayland focus stays on the game: Wine handles NotifyGrab by releasing
//! its pointer clip, and NotifyUngrab by restoring it, without deactivation.
use super::{atom, desktop_window, DesktopWindow, X};
use std::{
    net::Shutdown,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::mpsc::{sync_channel, SyncSender, TrySendError},
    time::Duration,
};
use x11rb::{
    connection::Connection,
    protocol::{
        xkb::{self, ConnectionExt as _},
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ConnectionExt, CreateWindowAux, EventMask,
            GrabMode, GrabStatus, NotifyMode, WindowClass,
        },
        Event,
    },
    CURRENT_TIME,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(crate) struct Modal {
    connection: X,
    root: u32,
    game: DesktopWindow,
    session: String,
    target: u32,
    escape_held: bool,
    close_key: Option<u8>,
    heartbeat: Option<SyncSender<()>>,
}

// XGrabKeyboard is server-wide. A stuck renderer or foreground check must
// not keep it alive. Shut down only our dedicated local socket on timeout.
fn watch(socket: UnixStream) -> std::io::Result<SyncSender<()>> {
    let (tx, rx) = sync_channel(1);
    std::thread::Builder::new()
        .name("nexus-guide-release".into())
        .spawn(move || {
            while rx.recv_timeout(Duration::from_millis(500)).is_ok() {}
            let _ = socket.shutdown(Shutdown::Both);
        })?;
    Ok(tx)
}

fn fullscreen(c: &X, window: u32) -> Option<bool> {
    let state = atom(c, b"_NET_WM_STATE")?;
    let fullscreen = atom(c, b"_NET_WM_STATE_FULLSCREEN")?;
    let reply = c
        .get_property(false, window, state, AtomEnum::ATOM, 0, 64)
        .ok()?
        .reply()
        .ok()?;
    if reply.type_ != u32::from(AtomEnum::ATOM) || reply.bytes_after != 0 {
        return None;
    }
    let found = reply.value32()?.any(|value| value == fullscreen);
    Some(found)
}

// Classic X11 repeats include a fake release. Both the passive shortcut and
// the modal keyboard must wait for the real one before handing input back.
pub(crate) fn detectable_repeat(c: &X) -> Result<()> {
    let repeat = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
    let none = xkb::BoolCtrl::default();
    if !c.xkb_use_extension(1, 0)?.reply()?.supported
        || !c.xkb_per_client_flags(xkb::ID::USE_CORE_KBD.into(), repeat, repeat, none, none, none)?
            .reply()?.value.contains(repeat)
    {
        return Err("The desktop cannot distinguish keyboard repeat".into());
    }
    Ok(())
}

impl Modal {
    // Called only on the layer worker, never on the UI or gamepad polling thread.
    pub(crate) fn for_game(session: Option<String>) -> Option<Self> {
        let session = session?;
        if !super::desktop()
            || session.len() != 32
            || !session
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return None;
        }
        let display = crate::native_overlay::x11_display_name()?;
        let (connection, i) = x11rb::connect(Some(&display)).ok()?;
        let root = connection.setup().roots.get(i)?.root;
        let game = desktop_window(&connection, root, &session)?;
        fullscreen(&connection, game.xid)?.then_some(Self {
            connection,
            root,
            game,
            session,
            target: 0,
            escape_held: false,
            close_key: None,
            heartbeat: None,
        })
    }

    fn current(&self) -> bool {
        desktop_window(&self.connection, self.root, &self.session) == Some(self.game)
            && fullscreen(&self.connection, self.game.xid) == Some(true)
    }

    // Keep our non-drawing input window independent of the game. A descendant
    // would make XWayland request a Wayland keyboard grab on the game's surface,
    // disabling KWin's global shortcuts, including the portal's close shortcut.
    // Watch the game for unmap/destroy; dropping our socket releases the grab.
    pub(crate) fn acquire(&mut self) -> Result<()> {
        let c = &self.connection;
        detectable_repeat(c)?;
        self.target = c.generate_id()?;
        c.change_window_attributes(
            self.game.xid,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::FOCUS_CHANGE | EventMask::STRUCTURE_NOTIFY),
        )?
        .check()?;
        c.create_window(
            0,
            self.target,
            self.root,
            -2,
            -2,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new()
                .override_redirect(1)
                .event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
        )?
        .check()?;
        c.map_window(self.target)?.check()?;
        self.heartbeat = Some(watch(c.stream().as_fd().try_clone_to_owned()?.into())?);
        if !self.current()
            || c.grab_keyboard(
                false,
                self.target,
                CURRENT_TIME,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )?
            .reply()?
            .status
                != GrabStatus::SUCCESS
            || !self.current()
        {
            return Err("The foreground game could not yield the keyboard".into());
        }
        Ok(())
    }

    pub(crate) fn dispatch(&mut self, shortcut: Option<&crate::platform::guide_shortcut::ModalShortcut>, mut key: impl FnMut(u32, u16, bool)) -> Result<bool> {
        if !self.current()
            || self
                .heartbeat
                .as_ref()
                .is_none_or(|tx| matches!(tx.try_send(()), Err(TrySendError::Disconnected(_))))
        {
            return Ok(false);
        }
        for _ in 0..64 {
            let Some(event) = self.connection.poll_for_event()? else {
                break;
            };
            match event {
                Event::UnmapNotify(_) | Event::DestroyNotify(_) => return Ok(false),
                Event::FocusOut(e) if e.mode != NotifyMode::GRAB => return Ok(false),
                Event::KeyPress(e) | Event::KeyRelease(e)
                    if e.event == self.target && e.response_type & 0x80 == 0 =>
                {
                    if !self.current() {
                        return Ok(false);
                    }
                    // XWayland uses the seat's evdev map with XKB's +8 offset.
                    if let Some(code) = e.detail.checked_sub(8) {
                        let pressed = matches!(event, Event::KeyPress(_));
                        if let Some(close) = self.close_key {
                            if !pressed && e.detail == close { return Ok(false); }
                            continue;
                        }
                        if pressed && shortcut.is_some_and(|s| s.matches(e.detail, e.state.into())) {
                            self.close_key = Some(e.detail);
                            continue;
                        }
                        // One physical Escape ends composition OR closes the Guide.
                        if code == 1 {
                            if pressed && self.escape_held {
                                continue;
                            }
                            self.escape_held = pressed;
                        }
                        key(code.into(), e.state.into(), pressed);
                    }
                }
                _ => (),
            }
        }
        Ok(true)
    }
}

#[test]
fn modal_disconnects_on_stall_and_normal_drop() {
    use std::io::Read;
    for stall in [false, true] {
        let (socket, mut server) = UnixStream::pair().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut heartbeat = Some(watch(socket.try_clone().unwrap()).unwrap());
        heartbeat.as_ref().unwrap().send(()).unwrap();
        if !stall {
            heartbeat.take();
        }
        assert_eq!(server.read(&mut [0]).unwrap(), 0);
        // The worker still owns its socket even in the stalled case.
        drop((socket, heartbeat));
    }
}
