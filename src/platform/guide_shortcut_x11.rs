//! Passive X11 overlay shortcut. The grab belongs to one private connection and
//! only the exact configured key chord is captured; no global key listener.
use super::{Mail, Status};
use nix::poll::{poll, PollFd, PollFlags};
use std::{
    os::fd::AsFd,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{ConnectionExt as _, GrabMode, ModMask},
        Event,
    },
    rust_connection::RustConnection,
};

type Error = Box<dyn std::error::Error>;
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Parsed {
    mask: ModMask,
    keysym: u32,
}

fn parse_binding(binding: &str) -> Option<Parsed> {
    if !crate::domain::util::overlay_shortcut_valid(binding) {
        return None;
    }
    let mut parts: Vec<_> = binding.split('+').map(str::trim).collect();
    let key = parts.pop()?;
    let mut mask = ModMask::from(0u16);
    for modifier in parts {
        mask |= match modifier {
            "Super" => ModMask::M4,
            "Control" => ModMask::CONTROL,
            "Alt" => ModMask::M1,
            "Shift" => ModMask::SHIFT,
            _ => return None,
        };
    }
    let keysym = match key {
        "Tab" => 0xff09,
        "Space" => 0x20,
        "Home" => 0xff50,
        "End" => 0xff57,
        "Insert" => 0xff63,
        "Delete" => 0xffff,
        "PageUp" => 0xff55,
        "PageDown" => 0xff56,
        "Up" => 0xff52,
        "Down" => 0xff54,
        "Left" => 0xff51,
        "Right" => 0xff53,
        _ if key.len() == 1 => {
            let ch = key.chars().next()?;
            if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
                ch.to_ascii_lowercase() as u32
            } else {
                return None;
            }
        }
        _ if key.starts_with('F') => {
            let number: u8 = key[1..].parse().ok()?;
            if (1..=24).contains(&number) {
                u32::from(number) + 0xffbd
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(Parsed { mask, keysym })
}

fn keycodes(connection: &RustConnection, keysym: u32) -> Result<Vec<u8>> {
    let setup = connection.setup();
    let first = setup.min_keycode;
    let count = setup.max_keycode - first + 1;
    let reply = connection.get_keyboard_mapping(first, count)?.reply()?;
    let stride = usize::from(reply.keysyms_per_keycode);
    if stride == 0 || stride > 32 || reply.keysyms.len() != usize::from(count) * stride {
        return Err("Unexpected X11 keyboard mapping".into());
    }
    let mut codes = Vec::new();
    for (index, row) in reply.keysyms.chunks_exact(stride).enumerate() {
        if row.contains(&keysym) {
            codes.push(first + index as u8);
        }
    }
    if codes.is_empty() {
        return Err("The X11 keyboard layout has no key for the overlay shortcut".into());
    }
    Ok(codes)
}

fn lock_masks() -> [ModMask; 4] {
    [
        ModMask::from(0u16),
        ModMask::LOCK,
        ModMask::M2,
        ModMask::LOCK | ModMask::M2,
    ]
}

#[derive(Clone)]
pub(super) struct Grab {
    root: u32,
    base: ModMask,
    keys: Vec<u8>,
}
impl Grab {
    fn install(connection: &RustConnection, root: u32, parsed: Parsed) -> Result<Self> {
        let keys = keycodes(connection, parsed.keysym)?;
        for &key in &keys {
            for lock in lock_masks() {
                connection
                    .grab_key(
                        false,
                        root,
                        parsed.mask | lock,
                        key,
                        GrabMode::ASYNC,
                        GrabMode::ASYNC,
                    )?
                    .check()?;
            }
        }
        connection.flush()?;
        Ok(Self {
            root,
            base: parsed.mask,
            keys,
        })
    }
    fn release(&self, connection: &RustConnection) {
        for &key in &self.keys {
            for lock in lock_masks() {
                let _ = connection.ungrab_key(key, self.root, self.base | lock);
            }
        }
        let _ = connection.flush();
    }
    fn contains(&self, key: u8) -> bool {
        self.keys.contains(&key)
    }
    pub(super) fn matches(&self, key: u8, state: u16) -> bool {
        self.contains(key) && lock_masks().iter().any(|lock| u16::from(self.base | *lock) == state & 0xff)
    }
}

pub(super) fn run(
    display: &str,
    binding: &str,
    mail: &Mutex<Mail>,
    stopped: &AtomicBool,
) -> Result<()> {
    let parsed = parse_binding(binding).ok_or("Invalid X11 overlay shortcut")?;
    let (connection, index) = x11rb::connect(Some(display))?;
    let root = connection.setup().roots[index].root;
    let modal = crate::deck_guide::desktop()
        && crate::deck_guide::keyboard::detectable_repeat(&connection).is_ok();
    let mut grab = Grab::install(&connection, root, parsed)?;
    if stopped.load(Ordering::Relaxed) {
        grab.release(&connection);
        return Ok(());
    }
    {
        let mut mailbox = mail.lock().unwrap_or_else(|poison| poison.into_inner());
        mailbox.update = Some(Status::Active(binding.to_owned()));
        mailbox.editor = Some(false);
        mailbox.pressed = false;
        mailbox.held = false;
        mailbox.passive = modal.then(|| grab.clone());
    }
    let mut down = false;
    let mut last_release = None;
    loop {
        if stopped.load(Ordering::Relaxed) {
            grab.release(&connection);
            return Ok(());
        }
        let mut fds = [PollFd::new(connection.stream().as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, 100u16) {
            Ok(_) | Err(nix::errno::Errno::EINTR) => (),
            Err(error) => return Err(error.into()),
        }
        for _ in 0..64 {
            let Some(event) = connection.poll_for_event()? else {
                break;
            };
            match event {
                Event::KeyPress(event)
                    if event.event == root
                        && event.response_type & 0x80 == 0
                        && grab.contains(event.detail) =>
                {
                    if down {
                        continue;
                    }
                    down = true;
                    if !modal && last_release == Some((event.detail, event.time)) {
                        // Classic X11 auto-repeat sends Release and Press with
                        // the same timestamp; only the first press toggles.
                        last_release = None;
                        continue;
                    }
                    last_release = None;
                    let mut state = mail.lock().unwrap_or_else(|p| p.into_inner());
                    state.held = modal;
                    state.pressed ^= true;
                }
                Event::KeyRelease(event)
                    if event.event == root
                        && event.response_type & 0x80 == 0
                        && grab.contains(event.detail) =>
                {
                    if down {
                        down = false;
                        last_release = Some((event.detail, event.time));
                        mail.lock().unwrap_or_else(|p| p.into_inner()).held = false;
                    }
                }
                Event::MappingNotify(_) => {
                    mail.lock().unwrap_or_else(|p| p.into_inner()).passive = None;
                    grab.release(&connection);
                    grab = Grab::install(&connection, root, parsed)?;
                    if modal && !stopped.load(Ordering::Relaxed) {
                        mail.lock().unwrap_or_else(|p| p.into_inner()).passive = Some(grab.clone());
                    }
                }
                _ => (),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_hotkey_parses_supported_x11_bindings() {
        assert_eq!(
            parse_binding("Super+G"),
            Some(Parsed {
                mask: ModMask::M4,
                keysym: u32::from(b'g'),
            })
        );
        assert_eq!(
            parse_binding("Alt+Control+F24"),
            Some(Parsed {
                mask: ModMask::M1 | ModMask::CONTROL,
                keysym: u32::from(24u8) + 0xffbd,
            })
        );
        assert_eq!(
            parse_binding("Shift+PageUp"),
            Some(Parsed {
                mask: ModMask::SHIFT,
                keysym: 0xff55,
            })
        );
        assert_eq!(
            parse_binding("F9"),
            Some(Parsed {
                mask: ModMask::from(0u16),
                keysym: u32::from(9u8) + 0xffbd,
            })
        );
        assert_eq!(
            parse_binding("Control+Space"),
            Some(Parsed {
                mask: ModMask::CONTROL,
                keysym: 0x20,
            })
        );
        for invalid in ["", "G", "Super+Unknown", "Meta+G", "Super+F25", "Super+g"] {
            assert_eq!(parse_binding(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn modal_shortcut_is_exact_and_tracks_the_installed_grab_only() {
        let grab = Grab { root: 1, base: ModMask::CONTROL | ModMask::SHIFT, keys: vec![74, 120] };
        let mail = std::sync::Arc::new(Mutex::new(Mail::default()));
        let shortcut = super::super::ModalShortcut(std::sync::Arc::downgrade(&mail));
        let state = u16::from(grab.base);
        assert!(!shortcut.matches(74, state));
        mail.lock().unwrap().passive = Some(grab);
        for lock in lock_masks() {
            assert!(shortcut.matches(74, state | u16::from(lock)));
            assert!(shortcut.matches(120, state | u16::from(lock) | 0x2100));
        }
        assert!(!shortcut.matches(75, state));
        assert!(!shortcut.matches(74, state | u16::from(ModMask::M1)));
        assert!(!shortcut.matches(74, u16::from(ModMask::CONTROL)));
        drop(mail);
        assert!(!shortcut.matches(74, state));
    }

    #[test]
    fn overlay_hotkey_grabs_lock_modifier_combinations() {
        let masks = lock_masks();
        assert_eq!(masks.len(), 4);
        assert_eq!(u16::from(masks[0]), 0);
        assert_eq!(u16::from(ModMask::LOCK | ModMask::M2), 0x12);
    }
}
