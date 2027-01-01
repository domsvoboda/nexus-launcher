use super::*;
use crate::game_tools::Options;
use serde_json::json;
use std::{ffi::OsStr, os::unix::fs::symlink, process::Command};

fn fixture() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("steam rt ")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}
fn no_network() -> io::Result<File> {
    panic!("unexpected network request")
}

#[test]
fn exact_size_hash_and_cancel_precede_extraction() {
    let folder = fixture();
    let bytes = b"verified asset";
    let digest = format!("{:x}", Sha256::digest(bytes));
    for (delta, pin, stop, ok) in [
        (0, digest.as_str(), false, true),
        (1, &digest, false, false),
        (-1, &digest, false, false),
        (0, ARCHIVE, false, false),
        (0, &digest, true, false),
    ] {
        let mut file = tempfile::tempfile_in(folder.path()).unwrap();
        let result = download(
            &bytes[..],
            &mut file,
            (bytes.len() as i32 + delta) as u64,
            pin,
            &AtomicBool::new(stop),
        );
        assert_eq!(result.is_ok(), ok);
        if stop {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        }
    }
}

#[test]
fn inventory_covers_modes_links_and_contents_without_following_external_links() {
    let folder = fixture();
    let root = folder.path();
    let path = root.join("run");
    let cancel = AtomicBool::new(false);
    fs::write(&path, b"first").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let first = identity(root, &cancel).unwrap();
    fs::write(&path, b"other").unwrap();
    assert_ne!(first, identity(root, &cancel).unwrap());
    fs::write(&path, b"first").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_ne!(first, identity(root, &cancel).unwrap());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o775)).unwrap();
    assert!(identity(root, &cancel).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(first, identity(root, &cancel).unwrap());
    symlink("../missing", root.join("link")).unwrap();
    assert_ne!(first, identity(root, &cancel).unwrap());
    assert!(verify(root, &cancel).is_err());
}

#[test]
fn offline_cancellation_and_damaged_depot_do_not_change_user_files() {
    let folder = fixture();
    let base = folder.path().join("steamrt4");
    let cancel = AtomicBool::new(false);
    assert!(acquire_in(base.clone(), &cancel, true, None, no_network).is_err());
    let target = base.join(VERSION);
    assert!(!target.exists());
    child(&base, VERSION).unwrap();
    fs::write(target.join("save"), b"kept").unwrap();
    let lock = directory(&base).unwrap();
    lock.try_lock_shared().unwrap();
    assert!(acquire_in(base.clone(), &cancel, false, None, no_network).is_err());
    drop(lock);
    assert!(acquire_in(base.clone(), &cancel, false, None, || Ok(io::empty())).is_err());
    assert_eq!(fs::read(target.join("save")).unwrap(), b"kept");
    assert_eq!(fs::read_dir(&base).unwrap().count(), 1);
    assert_eq!(
        acquire_in(base, &AtomicBool::new(true), false, None, no_network)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
    let other = fixture();
    let link = other.path().join("steamrt4");
    symlink(folder.path(), &link).unwrap();
    assert!(acquire_in(link, &cancel, false, None, no_network).is_err());
}

#[test]
fn game_only_descriptors_host_tools_and_inside_overlay_are_ordered() {
    let root = Path::new("/custom library/Proton");
    let entry = Path::new("/runtime path/run");
    let prefix = command::boundary(entry, &[7, 42], &[r"/games/český: profil\d".into()], true);
    assert!(prefix
        .iter()
        .any(|a| a == r"--filesystem=/games/český\: profil\\d"));
    let captured = Options::parse(
        &json!({"launchOptions":"/usr/bin/env TOOL=1 %command% '--literal=$(ignored)'"}),
    )
    .unwrap()
    .capture(&std::env::current_dir().unwrap(), true)
    .unwrap();
    let cmd = captured.wrapped(
        &prefix,
        &root.join("proton"),
        vec!["run".into(), "game path.exe".into()],
        &["/overlay.so".into()],
    );
    assert_eq!(cmd.get_program(), OsStr::new("/usr/bin/env"));
    let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
    let at = |s: &str| args.iter().position(|v| *v == s).unwrap();
    assert!(at("/runtime path/run") < at("--pass-fd=7") && at("--pass-fd=42") < at("--"));
    assert!(
        at("--") < at("/overlay.so") && at("/overlay.so") < at("/custom library/Proton/proton")
    );
    assert_eq!(
        &args[args.len() - 3..],
        &["run", "game path.exe", "--literal=$(ignored)"]
    );
    assert!(!command::boundary(entry, &[], &[], false)
        .iter()
        .any(|a| a.to_string_lossy().starts_with("--pass-fd=")));
    for key in [
        "PRESSURE_VESSEL_PREFIX",
        "STEAM_LINUX_RUNTIME_LOG",
        "NEXUS_RUST_INNER_LIBS",
    ] {
        assert!(
            Options::parse(&json!({"launchOptions":format!("{key}=other %command%")})).is_err()
        );
    }
}

#[test]
fn managed_prefix_alias_is_exported_only_for_the_captured_release() {
    let folder = fixture();
    let build = "a".repeat(64);
    let other = "b".repeat(64);
    for family in ["nexus", "nexus-cachyos"] {
        let dir = folder.path().join("variants").join(family);
        let release = dir.join("releases").join(&build);
        let alias = dir.join(".nexus-active-files");
        fs::create_dir_all(release.join("files")).unwrap();
        for path in [dir.clone(), release.join("files")] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::create_dir_all(dir.join("releases").join(&other).join("files")).unwrap();
        let paths = |game| {
            let mut cmd = Command::new("/runtime/run");
            command::configure(&mut cmd, &release, folder.path(), game, folder.path()).unwrap();
            let tools = cmd.get_envs().find(|(k, _)| *k == OsStr::new("STEAM_COMPAT_TOOL_PATHS"))
                .unwrap().1.unwrap();
            std::env::split_paths(tools).collect::<Vec<_>>()
        };
        assert_eq!(paths(false), [release.clone()]);
        assert!(!alias.is_symlink());
        let current = format!("releases/{build}/files");
        for target in [format!("releases/{other}/files"), format!("./{current}"), "../..".into()] {
            symlink(&target, &alias).unwrap();
            assert_eq!(paths(false), [release.clone()]);
            assert_eq!(fs::read_link(&alias).unwrap(), Path::new(&target));
            fs::remove_file(&alias).unwrap();
        }
        symlink(current, &alias).unwrap();
        for game in [false, true] {
            assert_eq!(paths(game), [release.clone(), alias.clone()]);
        }
    }
}

#[test]
fn host_loader_is_clean_and_bridge_is_not_an_argument() {
    let mut cmd = Command::new("/runtime/run");
    cmd.env_clear()
        .env("PATH", "/custom/bin")
        .env("LD_LIBRARY_PATH", "/wine/lib")
        .env("LD_PRELOAD", "/overlay.so")
        .env("SRT_LOG", "debug")
        .env("DEBUG_INVOCATION", "1")
        .env("G_MESSAGES_DEBUG", "all")
        .env("SRT_LOG_TO_JOURNAL", "1")
        .env("XODUS_BRIDGE_KEY", "synthetic");
    command::configure(
        &mut cmd,
        Path::new("/games/Proton"),
        Path::new("/custom: pfx"),
        false,
        Path::new("/runtime"),
    )
    .unwrap();
    let env = |name| {
        cmd.get_envs()
            .find(|(k, _)| *k == OsStr::new(name))
            .and_then(|(_, v)| v)
            .and_then(OsStr::to_str)
    };
    assert_eq!(env("LD_LIBRARY_PATH"), None);
    assert_eq!(env("STEAM_COMPAT_DATA_PATH"), Some("/custom: pfx"));
    for key in [
        "SRT_LOG",
        "DEBUG_INVOCATION",
        "G_MESSAGES_DEBUG",
        "SRT_LOG_TO_JOURNAL",
    ] {
        assert_eq!(env(key), None);
    }
    assert_eq!(env("LD_PRELOAD"), None);
    assert_eq!(env("PATH"), Some("/usr/bin:/bin"));
    assert_eq!(env("NEXUS_RUST_INNER_LIBS"), Some("/wine/lib"));
    assert_eq!(env("NEXUS_RUST_INNER_PRELOAD"), Some("/overlay.so"));
    assert_eq!(env("XODUS_BRIDGE_KEY"), Some("synthetic"));
    assert!(!cmd.get_args().any(|arg| arg == "synthetic"));
}

#[test]
fn cancelled_entry_is_revoked_before_any_late_writer_and_no_direct_retry() {
    let slot = fixture();
    let marker = slot.path().join("should not exist");
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env_clear()
        .args([
            "-I",
            "-S",
            "-B",
            "-c",
            r#"
import os,socket,sys
s=socket.socket(socket.AF_UNIX)
s.connect(b'\0'+os.environb[b'NEXUS_RUST_ENTER'])
assert s.recv(1)==b'G'
open(sys.argv[1],'x').close()
"#,
        ])
        .arg(&marker);
    let (listener, old) = scope::gate().unwrap();
    drop(listener);
    cmd.env("NEXUS_RUST_ENTER", old);
    assert!(!cmd.status().unwrap().success());
    assert!(!marker.exists());
    let mut child = Scope::spawn(
        &cmd,
        std::process::Stdio::null(),
        std::process::Stdio::null(),
        None,
    )
    .unwrap();
    assert!(child.wait().unwrap().success());
    assert!(child.entered() && marker.exists());
}

#[test]
fn failed_exchange_does_not_remove_the_current_identity() {
    let slot = fixture();
    let target = slot.path().join(VERSION);
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), b"kept").unwrap();
    assert!(crate::core_runtime_import::exchange(&slot.path().join("missing"), &target).is_err());
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"kept");
    let original = io::Error::other("synthetic failure");
    let translated = install_error(original);
    assert!(translated.to_string().contains("Steam Linux Runtime 4"));
    assert_eq!(
        translated.get_ref().unwrap().source().unwrap().to_string(),
        "synthetic failure"
    );
}

#[test]
#[ignore = "requires an explicitly supplied pinned Valve archive; no network"]
fn real_depot_install_offline_reuse_tamper_and_repair() {
    let archive = std::env::var_os("NEXUS_TEST_STEAMRT_ARCHIVE").unwrap();
    let folder = fixture();
    let base = folder.path().join("steamrt4");
    let cancel = AtomicBool::new(false);
    let install =
        || acquire_in(base.clone(), &cancel, false, None, || File::open(&archive)).unwrap();
    let lease = install();
    let run = base.join(VERSION).join("run");
    let before = run.metadata().unwrap().ino();
    drop(acquire_in(base.clone(), &cancel, true, None, no_network).unwrap());
    assert_eq!(run.metadata().unwrap().ino(), before);
    fs::write(&run, b"changed").unwrap();
    assert!(acquire_in(base.clone(), &cancel, true, None, no_network).is_err());
    assert!(acquire_in(base.clone(), &cancel, false, None, no_network).is_err());
    drop(lease);
    drop(install());
    assert_ne!(run.metadata().unwrap().ino(), before);
    verify(&base.join(VERSION), &cancel).unwrap();
}

#[test]
#[ignore = "requires a supplied pinned Valve archive, user namespaces and loopback; no game or account"]
fn separate_valve_invocations_preserve_exact_fds_rights_and_stop_order() {
    let archive = std::env::var_os("NEXUS_TEST_STEAMRT_ARCHIVE").unwrap();
    let folder = fixture();
    let base = folder.path().join("steamrt4");
    let _lease = acquire_in(base.clone(), &AtomicBool::new(false), false, None, || {
        File::open(archive)
    })
    .unwrap();
    let run = base.join(VERSION).join("run");
    let compat = folder.path().join("hra: žluťoučký");
    fs::create_dir(&compat).unwrap();
    let mounts = [compat.clone()];
    let mut host = Command::new("/usr/bin/python3");
    host.env_clear()
        .current_dir(&compat)
        .env("HOME", folder.path())
        .env("PATH", "/usr/bin:/bin")
        .env("LD_LIBRARY_PATH", "/usr/lib")
        .env("XODUS_BRIDGE_KEY", "inert-canary")
        .args(["-I", "-S", "-B", "-c", include_str!("steamrt_fixture.py")])
        .args(command::boundary(&run, &[83, 84], &mounts, true))
        .arg("::control::")
        .args(command::boundary(&run, &[], &mounts, false));
    command::configure(&mut host, folder.path(), &compat, false, &base).unwrap();
    let log = folder.path().join("fixture.log");
    let mut child = Scope::spawn(
        &host,
        std::process::Stdio::null(),
        File::create(&log).unwrap().into(),
        None,
    )
    .unwrap();
    let result = child.wait().unwrap();
    let stderr = fs::read(&log).unwrap();
    assert!(!String::from_utf8_lossy(&stderr).contains("inert-canary"));
    assert!(
        result.success() && child.entered(),
        "{}",
        String::from_utf8_lossy(&stderr)
    );
}
