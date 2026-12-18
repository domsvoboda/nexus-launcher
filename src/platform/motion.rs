//! Follows the desktop's reduced-motion preference through the XDG Settings
//! portal. A desktop without the portal or the key keeps animations on.

use futures_util::StreamExt;
use slint::{ComponentHandle, Weak};

use crate::generated::{App, Motion};

const NAMESPACE: &str = "org.freedesktop.appearance";
const KEY: &str = "reduced-motion";

pub fn follow(ui: Weak<App>) {
    let spawned = std::thread::Builder::new().name("nexus-motion".into()).spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        if let Err(error) = runtime.block_on(async {
            // A private connection: ashpd caches one on whichever runtime asks
            // first, and this thread must not own the other portals' connection.
            let bus = zbus::Connection::session().await?;
            watch(&bus, |reduced| {
                let _ = ui.upgrade_in_event_loop(move |ui| ui.global::<Motion>().set_reduced(reduced));
            })
            .await
        }) {
            eprintln!("[nexus] Desktop motion preference is unavailable: {error}");
        }
    });
    if let Err(error) = spawned {
        eprintln!("[nexus] Desktop motion preference is unavailable: {error}");
    }
}

async fn watch(bus: &zbus::Connection, apply: impl Fn(bool)) -> zbus::Result<()> {
    let portal = zbus::Proxy::new(
        bus,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Settings",
    )
    .await?;
    // Subscribe before reading so a change in between is not lost.
    let mut changes = portal.receive_signal_with_args("SettingChanged", &[(0, NAMESPACE), (1, KEY)]).await?;
    if let Ok(value) = portal.call::<_, _, zbus::zvariant::OwnedValue>("ReadOne", &(NAMESPACE, KEY)).await {
        apply(reduced(&value));
    }
    while let Some(change) = changes.next().await {
        let body = change.body();
        if let Ok((_, _, value)) = body.deserialize::<(&str, &str, zbus::zvariant::Value)>() {
            apply(reduced(&value));
        }
    }
    Ok(())
}

// 0 is no preference, 1 is reduced; the specification maps unknown values to 0.
fn reduced(value: &zbus::zvariant::Value) -> bool {
    value.downcast_ref::<u32>().is_ok_and(|value| value == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, io::BufRead, process::{Command, Stdio}, time::Duration};
    use zbus::{message::Type, zvariant::Value, MessageStream};

    struct Bus(std::process::Child);
    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn portal_preference_applies_at_start_and_when_it_changes() {
        let slot = tempfile::tempdir().unwrap();
        let mut daemon = Bus(Command::new("/usr/bin/dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .arg(format!("--address=unix:path={}/bus", slot.path().display()))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap());
        let mut address = String::new();
        std::io::BufReader::new(daemon.0.stdout.take().unwrap()).read_line(&mut address).unwrap();
        let seen = RefCell::new(Vec::new());
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let connect = || async { zbus::connection::Builder::address(address.trim()).unwrap().build().await.unwrap() };
            let (server, client) = (connect().await, connect().await);
            server.request_name("org.freedesktop.portal.Desktop").await.unwrap();
            let mut calls = MessageStream::from(&server);
            let portal = async {
                loop {
                    let call = calls.next().await.unwrap().unwrap();
                    if call.message_type() != Type::MethodCall || call.header().member().unwrap() != "ReadOne" { continue; }
                    assert_eq!(call.body().deserialize::<(&str, &str)>().unwrap(), (NAMESPACE, KEY));
                    server.reply(&call.header(), &Value::from(1u32)).await.unwrap();
                    break;
                }
                for (key, value) in [("color-scheme", 1u32), (KEY, 0), (KEY, 1)] {
                    server.emit_signal(None::<&str>, "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Settings",
                        "SettingChanged", &(NAMESPACE, key, Value::from(value))).await.unwrap();
                }
                while seen.borrow().len() < 3 { tokio::time::sleep(Duration::from_millis(5)).await; }
            };
            tokio::select! {
                result = watch(&client, |value| seen.borrow_mut().push(value)) => panic!("watch ended early: {result:?}"),
                done = tokio::time::timeout(Duration::from_secs(10), portal) => done.expect("preference was not followed"),
            }
        });
        assert_eq!(*seen.borrow(), [true, false, true]);
    }
}
