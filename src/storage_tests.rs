use super::*;
use crate::core_install_queue::installed_update;
use std::os::unix::fs::{symlink, PermissionsExt};

fn make(p: &Path) {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(p).unwrap();
}
fn start(anchor: &Path) -> (Store, AppPaths) {
    let uid = fs::metadata("/proc/self").unwrap().uid();
    let mut paths = desktop_data_layout(Some(anchor.into()), None, uid).unwrap();
    let store = Store::open(&mut paths, uid, false, None).unwrap();
    (store, paths)
}
fn fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let anchor = dir.path().join("domov/x dg");
    make(&anchor);
    (dir, anchor)
}
fn pick(s: &Store, paths: &AppPaths, home: &Path) -> Target {
    make(home);
    Target::new(home, s, &paths.data_home.join("nexus")).unwrap()
}
fn review(s: &Store, paths: &AppPaths, home: &Path) -> copy::Review {
    copy::Review::new(s, paths, pick(s, paths, home)).unwrap()
}
fn read(p: &Path) -> Value {
    serde_json::from_slice(&fs::read(p).unwrap()).unwrap()
}

#[test]
fn first_custom_setup_keeps_external_library_and_fails_closed_on_missing_disk() {
    let (dir, anchor) = fixture();
    let dest = dir.path().join("disk žluťoučký");
    let games = dir.path().join("Hry s mezerami");
    make(&games);
    fs::set_permissions(&games, fs::Permissions::from_mode(0o775)).unwrap();
    fs::write(games.join("save"), b"leave this").unwrap();
    let (s, p) = start(&anchor);
    assert_eq!(s.boot, Boot::First);
    let target = pick(&s, &p, &dest);
    assert!(!dest.join("nexus").exists());
    assert!(!anchor.join("nexus/profile").exists());
    let folder =
        crate::core_game_libraries::check_setup_folder(&dest.join("nexus/profile"), games.to_str().unwrap(), s.uid)
            .unwrap();
    let removed = dir.path().join("removed");
    fs::rename(&games, &removed).unwrap();
    make(&games);
    assert!(first(&s, Some(&target), games.to_str().unwrap(), Some(&folder)).is_err());
    assert!(!dest.join("nexus").exists() && !games.join(".nexus-library-id-v1").exists());
    fs::rename(&games, dir.path().join("changed-library")).unwrap();
    fs::rename(&removed, &games).unwrap();
    first(&s, Some(&target), games.to_str().unwrap(), Some(&folder)).unwrap();
    drop(s);
    let (s, p) = start(&anchor);
    assert_eq!(s.boot, Boot::Normal);
    assert_eq!(p.data_home, dest);
    let profile = dest.join("nexus/profile");
    assert_eq!(profile.metadata().unwrap().mode() & 0o077, 0);
    let data = read(&profile.join(".nexus-game-libraries-v1.json"));
    assert_eq!(data["libraries"][0]["path"], json!(games));
    assert_eq!(data["setupCompleted"], true);
    assert_eq!(fs::read(games.join("save")).unwrap(), b"leave this");
    drop(s);
    let absent = dir.path().join("unplugged");
    fs::rename(&dest, &absent).unwrap();
    assert_eq!(start(&anchor).0.boot, Boot::Missing);
    assert!(!dest.exists());
    assert!(!anchor.join("nexus/profile").exists());
    make(&dest.join("nexus/profile"));
    assert_eq!(start(&anchor).0.boot, Boot::Missing);
    fs::rename(&dest, dir.path().join("other")).unwrap();
    fs::rename(&absent, &dest).unwrap();
    assert_eq!(start(&anchor).0.boot, Boot::Normal);
}

#[test]
fn failed_library_enrollment_does_not_create_a_default_profile() {
    let (dir, anchor) = fixture();
    let games = dir.path().join("linked games");
    make(&games);
    symlink("/", games.join(".nexus-library-id-v1")).unwrap();
    let (s, _) = start(&anchor);
    assert!(first(&s, None, games.to_str().unwrap(), None).is_err());
    let profile = anchor.join("nexus/profile");
    assert!(!profile.exists());
    first(&s, None, profile.join("Games").to_str().unwrap(), None).unwrap();
    drop(s);
    assert_eq!(start(&anchor).0.boot, Boot::Normal);
    assert_eq!(
        read(&profile.join(".nexus-game-libraries-v1.json"))["default"],
        "default"
    );
}

#[test]
fn pending_prefix_keeps_its_verified_binding_and_rejects_a_modified_original() {
    let (dir, anchor) = fixture();
    let root = anchor.join("nexus");
    make(&root.join("profile"));
    let slot = root.join("compatdata/Save Game");
    make(&slot);
    let pending = crate::core_save_import::cleanup_pending_fixture(&slot, &dir.path().join("former-runtime"));
    let (s, p) = start(&anchor);
    let home = dir.path().join("moved");
    review(&s, &p, &home).apply(&s, &p).unwrap();
    drop(s);
    let (s, p) = start(&anchor);
    let moved = p.data_home.join("nexus/compatdata/Save Game");
    let copy = crate::core_prefix::inspect_named_pending(&directory(&moved).unwrap(), "Save Game", s.uid)
        .unwrap()
        .unwrap();
    assert_ne!(
        identity(&copy).unwrap(),
        identity(&directory(&pending).unwrap()).unwrap()
    );
    fs::write(beneath(&copy).join("drive_c/changed"), b"unexpected").unwrap();
    let next = dir.path().join("new");
    assert!(review(&s, &p, &next).apply(&s, &p).is_err());
    assert!(!next.join("nexus").exists());
    assert_eq!(start(&anchor).1.data_home, home);
    assert!(!pending.join("drive_c/changed").exists());
}

#[test]
fn verified_copy_rebinds_games_and_prefixes_preserves_links_and_supports_rollback() {
    let (dir, anchor) = fixture();
    let root = anchor.join("nexus");
    let profile = root.join("profile");
    let builtin = profile.join("Games");
    let game = builtin.join("My-Game");
    let external = dir.path().join("My-Games");
    let wine = root.join("compatdata/Game/drive_c");
    let links = wine.parent().unwrap().join("dosdevices");
    for p in [
        &game,
        &external,
        &wine,
        &links,
        &root.join("runtimes/bin"),
        &root.join("instances"),
    ] {
        make(p);
    }
    fs::set_permissions(&game, fs::Permissions::from_mode(0o775)).unwrap();
    fs::write(wine.join("Sávě.bin"), b"progress").unwrap();
    fs::write(game.join("My.exe"), b"payload").unwrap();
    fs::write(external.join("save"), b"outside").unwrap();
    fs::write(root.join("instances/session.lock"), b"local").unwrap();
    let exe = root.join("runtimes/bin/wine");
    fs::write(&exe, b"inert").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    fs::hard_link(&exe, root.join("runtimes/bin/wine64")).unwrap();
    symlink("../drive_c", links.join("c:")).unwrap();
    symlink("/", links.join("z:")).unwrap();
    symlink(&wine, links.join("w:")).unwrap();
    symlink(&external, links.join("d:")).unwrap();
    make(&anchor.join("External"));
    fs::write(anchor.join("External/save"), b"outside the disk").unwrap();
    symlink("../../../../External", links.join("e:")).unwrap();
    symlink("../../../runtimes/bin/wine", links.join("r:")).unwrap();
    let settings = json!({"settings":{"runtimeRoot":root.join("runtimes"),"winePath":exe},"games":[{"id":"other","path":external,"importedRuntimeContext":{"dataRoot":external}}],
        "gamePreferences":{"item":{"runtimePrefixDataRoot":root,"runtimePrefixIdentity":{"layout":"named","name":"Game"}}},"description":root});
    fs::write(profile.join("launcher-state.json"), settings.to_string()).unwrap();
    let binding = |p: &Path| {
        let m = p.metadata().unwrap();
        json!({"device":m.dev(),"inode":m.ino(),"path":p,"id":"default"})
    };
    let mut receipt = binding(&game);
    receipt.as_object_mut().unwrap().remove("path");
    receipt["schema"] = 5.into();
    receipt["state"] = "complete".into();
    receipt["directoryName"] = "My-Game".into();
    receipt["library"] = binding(&builtin);
    fs::write(profile.join("rust-install-item.json"), receipt.to_string()).unwrap();
    let foreign = json!({"schema":3,"state":"complete","library":{"id":"custom","path":external}});
    fs::write(profile.join("rust-install-other.json"), foreign.to_string()).unwrap();
    let (s, paths) = start(&anchor);
    let dest = dir.path().join("druhý disk");
    make(&dest.join("External"));
    fs::write(dest.join("External/save"), b"wrong disk").unwrap();
    let next = dest.join("nexus");
    let plan = review(&s, &paths, &dest);
    assert_eq!(plan.games, 7);
    assert!(!next.exists());
    plan.apply(&s, &paths).unwrap();
    drop(s);
    let (s, p) = start(&anchor);
    assert_eq!(s.boot, Boot::Normal);
    assert_eq!(p.data_home, dest);
    assert_eq!(s.record["aliases"][0], json!(profile));
    assert!(!next.join("instances").exists() && !next.join(CONTROL).exists());
    let migrated = read(&next.join("profile/launcher-state.json"));
    assert_eq!(migrated["settings"]["runtimeRoot"], json!(next.join("runtimes")));
    assert_eq!(migrated["games"], settings["games"]);
    assert_eq!(migrated["description"], json!(root));
    assert_eq!(
        migrated["gamePreferences"]["item"]["runtimePrefixDataRoot"],
        json!(next)
    );
    assert_eq!(read(&profile.join("launcher-state.json")), settings);
    assert_eq!(read(&next.join("profile/rust-install-other.json")), foreign);
    let copied = read(&next.join("profile/rust-install-item.json"));
    assert_eq!(copied["library"], binding(&next.join("profile/Games")));
    assert_eq!(
        copied["inode"],
        next.join("profile/Games/My-Game").metadata().unwrap().ino()
    );
    assert_eq!(fs::read(next.join("profile/Games/My-Game/My.exe")).unwrap(), b"payload");
    let new_links = next.join("compatdata/Game/dosdevices");
    assert_eq!(fs::read(new_links.join("e:/save")).unwrap(), b"outside the disk");
    assert_eq!(
        new_links.join("e:").canonicalize().unwrap(),
        links.join("e:").canonicalize().unwrap()
    );
    assert_eq!(
        new_links.join("r:").canonicalize().unwrap(),
        next.join("runtimes/bin/wine")
    );
    assert_eq!(
        new_links.join("c:").canonicalize().unwrap(),
        next.join("compatdata/Game/drive_c")
    );
    for (name, target) in [
        ("c:", PathBuf::from("../drive_c")),
        ("d:", external.clone()),
        ("z:", PathBuf::from("/")),
        ("w:", next.join("compatdata/Game/drive_c")),
    ] {
        assert_eq!(fs::read_link(new_links.join(name)).unwrap(), target);
    }
    assert_eq!(
        fs::read(next.join("compatdata/Game/drive_c/Sávě.bin")).unwrap(),
        b"progress"
    );
    assert_eq!(fs::read(external.join("save")).unwrap(), b"outside");
    let bin = next.join("runtimes/bin/wine").metadata().unwrap();
    assert_eq!(bin.mode() & 0o777, 0o755);
    assert_eq!(bin.nlink(), 2);
    s.rollback().unwrap();
    drop(s);
    let (s, p) = start(&anchor);
    assert_eq!(p.data_home, anchor);
    assert_eq!(s.boot, Boot::Normal);
    assert_eq!(fs::read(wine.join("Sávě.bin")).unwrap(), b"progress");
    assert!(next.exists());
}

#[test]
fn refuses_busy_changed_occupied_and_unsafe_targets_without_overwriting() {
    let (dir, anchor) = fixture();
    let root = anchor.join("nexus");
    make(&root.join("profile"));
    let (s, paths) = start(&anchor);
    let out = dir.path().join("alternate");
    let a = pick(&s, &paths, &out);
    assert!(a.check(s.uid, u64::MAX).is_err());
    let held = start(&anchor);
    assert_eq!(
        review(&s, &paths, &out).apply(&s, &paths).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(held);
    let file = directory(&root.join("profile")).unwrap();
    file.try_lock().unwrap();
    assert!(review(&s, &paths, &out).apply(&s, &paths).is_err());
    drop(file);
    let plan = review(&s, &paths, &out);
    fs::rename(&out, dir.path().join("replaced")).unwrap();
    make(&out);
    assert!(plan.apply(&s, &paths).is_err());
    assert!(!out.join("nexus").exists());
    let plan = review(&s, &paths, &out);
    make(&out.join("nexus"));
    fs::write(out.join("nexus/other"), b"mine").unwrap();
    assert!(plan.apply(&s, &paths).is_err());
    assert_eq!(fs::read(out.join("nexus/other")).unwrap(), b"mine");
    let bad = dir.path().join("unsafe");
    make(&bad);
    fs::set_permissions(&bad, fs::Permissions::from_mode(0o777)).unwrap();
    let alias = dir.path().join("alias");
    symlink(&out, &alias).unwrap();
    for p in [bad, alias, root.clone()] {
        assert!(Target::new(&p, &s, &root).is_err());
    }
    assert!(load(&s.control, s.uid).unwrap().is_null());
}

#[test]
fn interrupted_staging_and_invalid_receipts_never_switch_the_profile() {
    let (dir, anchor) = fixture();
    let root = anchor.join("nexus");
    make(&root.join("profile/Games/item"));
    let (s, p) = start(&anchor);
    let out = dir.path().join("external");
    let t = pick(&s, &p, &out);
    let partial = t.stage().unwrap();
    fs::write(beneath(&partial).join("incomplete"), b"x").unwrap();
    drop(partial);
    drop(s);
    let (s, p2) = start(&anchor);
    assert_eq!(p.data_home, p2.data_home);
    assert_eq!(s.boot, Boot::Normal);
    fs::write(
        root.join("profile/rust-install-item.json"),
        br#"{"schema":2,"state":"complete","inode":1,"device":1}"#,
    )
    .unwrap();
    assert!(review(&s, &p, &out).apply(&s, &p).is_err());
    assert!(!out.join("nexus").exists());
    assert!(load(&s.control, s.uid).unwrap().is_null());
    assert!(root.join("profile/Games/item").exists());
}

#[test]
fn published_without_selector_retries_same_target_only_for_the_unchanged_attempt() {
    for tamper in [false, true] {
        let (dir, anchor) = fixture();
        let root = anchor.join("nexus");
        make(&root.join("profile"));
        let save = root.join("profile/slot.sav");
        fs::write(&save, b"first").unwrap();
        let home = dir.path().join("target");
        let moved = home.join("nexus/profile/slot.sav");
        let (s, p) = start(&anchor);
        let error = review(&s, &p, &home)
            .apply_with(&s, &p, || {
                assert_eq!(fs::read(&moved).unwrap(), b"first");
                assert!(load(&s.control, s.uid).unwrap().is_null());
                Err(io::Error::other("injected after publication"))
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "injected after publication");
        drop(s);
        let (s, p) = start(&anchor);
        assert_eq!(s.boot, Boot::Normal);
        assert_eq!(p.data_home, anchor);
        let old_copy = directory(&home.join("nexus")).unwrap();
        let retry = review(&s, &p, &home);
        fs::write(&save, b"newer").unwrap();
        if tamper {
            fs::write(&moved, b"other").unwrap();
            assert!(retry.apply(&s, &p).is_err());
            assert!(Target::new(&home, &s, &root).is_err());
            assert_eq!(fs::read(&moved).unwrap(), b"other");
            assert_eq!(start(&anchor).1.data_home, anchor);
        } else {
            retry.apply(&s, &p).unwrap();
            assert_eq!(fs::read(beneath(&old_copy).join("profile/slot.sav")).unwrap(), b"first");
            assert_eq!(fs::read(&moved).unwrap(), b"newer");
            drop(s);
            let (s, p) = start(&anchor);
            assert_eq!(p.data_home, home);
            s.rollback().unwrap();
            drop(s);
            let (s, _) = start(&anchor);
            assert!(
                Target::new(&home, &s, &root).is_err(),
                "never recycle the rollback copy"
            );
        }
        assert_eq!(fs::read(&save).unwrap(), b"newer");
    }
}

#[test]
fn custom_first_setup_retries_after_publish_failure_and_rejects_noexec() {
    let (dir, anchor) = fixture();
    let home = dir.path().join("portable");
    let (s, p) = start(&anchor);
    let t = pick(&s, &p, &home);
    let flags = fstatvfs(&t.parent).unwrap().flags();
    require_exec(flags).unwrap();
    assert_eq!(
        notice(&require_exec(flags | FsFlags::ST_NOEXEC).unwrap_err()),
        Some("storage.noexec")
    );
    let stage = t.stage().unwrap();
    ProfileLayout::Standard
        .open(stage.try_clone().unwrap(), s.uid, true)
        .unwrap();
    let active = identify(&home, &stage, ProfileLayout::Standard, s.uid).unwrap();
    s.exclusive(|| t.publish(&stage, &s, &active, &Value::Null)).unwrap();
    drop(s);
    let (s, p) = start(&anchor);
    assert_eq!(s.boot, Boot::First);
    first(
        &s,
        Some(&pick(&s, &p, &home)),
        home.join("nexus/profile/Games").to_str().unwrap(),
        None,
    )
    .unwrap();
    assert_eq!(start(&anchor).1.data_home, home);
    assert!(!anchor.join("nexus/profile").exists());
}

const MIB: u64 = 1024 * 1024;
fn limited(s: &Store, p: &AppPaths, home: &Path, mib: u64) -> io::Result<copy::Review> {
    let mut t = pick(s, p, home);
    t.limit = Some(mib * MIB);
    copy::Review::new(s, p, t)
}

// Invoke only in a child test process, using the parent's disposable fixture.
// No unwinding, destructor, or graceful release of the profile/selector lease.
#[test]
#[ignore = "subprocess fixture killed by the parent recovery tests"]
fn transfer_kill_fixture() {
    let Some(test) = std::env::var_os("NEXUS_TEST_TRANSFER_CHILD") else {
        return;
    };
    let base = PathBuf::from(test);
    assert!(base.starts_with(std::env::temp_dir()) && base.join("test-only").is_file());
    let (s, p) = start(&base.join("domov/x dg"));
    let mut plan = limited(&s, &p, &base.join("drive"), 115).unwrap();
    if std::env::var_os("NEXUS_TEST_PARTIAL").is_some() {
        plan.target.after_file = Some(|path| {
            if path == Path::new("profile/Games/payload") {
                unsafe {
                    nix::libc::raise(nix::libc::SIGKILL);
                }
            }
        });
    }
    plan.apply_with(&s, &p, || {
        assert!(std::env::var_os("NEXUS_TEST_PARTIAL").is_none());
        unsafe {
            nix::libc::raise(nix::libc::SIGKILL);
        }
        unreachable!()
    })
    .unwrap();
    unreachable!()
}

fn kill_transfer(base: &Path, partial: bool) {
    use std::os::unix::process::ExitStatusExt;
    fs::write(base.join("test-only"), b"scratch").unwrap();
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "--ignored",
        "app_paths::storage::tests::transfer_kill_fixture",
        "--nocapture",
    ])
    .env("NEXUS_TEST_TRANSFER_CHILD", base)
    .env_remove("NEXUS_TEST_PARTIAL");
    if partial {
        cmd.env("NEXUS_TEST_PARTIAL", "1");
    }
    assert_eq!(cmd.status().unwrap().signal(), Some(nix::libc::SIGKILL));
}

#[test]
fn same_drive_after_sigkill_reuses_only_verified_bytes_and_keeps_newer_saves() {
    for partial in [true, false] {
        let (temp, anchor) = fixture();
        let source = anchor.join("nexus");
        let dest = temp.path().join("drive");
        let game = Path::new("profile/Games/payload");
        let save = Path::new("compatdata/Game/drive_c/slot");
        make(&source.join(game.parent().unwrap()));
        make(&source.join(save.parent().unwrap()));
        make(&dest);
        fs::write(source.join(save), b"early").unwrap();
        fs::write(source.join(game), vec![42; 90 * MIB as usize]).unwrap();
        fs::write(source.join("runtimes.bin"), vec![9; 10 * MIB as usize]).unwrap();
        fs::write(dest.join("neighbour"), b"unrelated").unwrap();
        let prefs = source.join("profile/launcher-state.json");
        let state = json!({"settings":{"runtimeRoot":source.join("runtimes")}});
        private_json(&prefs, &state);
        symlink(source.join("compatdata/Game/drive_c"), source.join("wine-link")).unwrap();
        kill_transfer(temp.path(), partial);
        let moved = dest.join("nexus");
        assert_eq!(moved.exists(), !partial);
        let stale = if partial {
            fs::read_dir(&dest)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .find(|p| p.is_dir())
                .unwrap()
        } else {
            moved.clone()
        };
        let payload = stale.join(game).metadata().unwrap().ino();
        if partial {
            assert!(!stale.join("runtimes.bin").exists());
            fs::write(stale.join("unknown"), b"not part of any receipt").unwrap();
        }
        let (s, p) = start(&anchor);
        assert_eq!(p.data_home, anchor);
        let free = if partial { 25 } else { 15 };
        let preview = limited(&s, &p, &dest, free).unwrap();
        assert!(preview.resuming && preview.reusable >= 90 * MIB);
        assert!(preview.bytes > 100 * MIB);
        drop(preview);
        assert_eq!(stale.join(game).metadata().unwrap().ino(), payload);
        // Same length and restored mtime: the source digest, not a timestamp,
        // has to invalidate the stale save, including after a cancelled preview.
        let mtime = source.join(save).metadata().unwrap().modified().unwrap();
        fs::write(source.join(save), b"later").unwrap();
        File::open(source.join(save)).unwrap().set_modified(mtime).unwrap();
        fs::write(source.join("new.settings"), b"new").unwrap();
        assert_eq!(
            limited(&s, &p, &dest, 1).err().unwrap().kind(),
            io::ErrorKind::StorageFull
        );
        let retry = limited(&s, &p, &dest, free).unwrap();
        assert!(retry.reusable >= 90 * MIB);
        println!(
            "SIGKILL partial={partial} 100/115 MiB: free={free} MiB, verified={} B, still needed={} B",
            retry.reusable,
            retry.bytes - retry.reusable
        );
        retry.apply(&s, &p).unwrap();
        assert_eq!(moved.join(game).metadata().unwrap().ino(), payload);
        assert_eq!(fs::read(moved.join(save)).unwrap(), b"later");
        assert_eq!(fs::read(source.join(save)).unwrap(), b"later");
        assert_eq!(fs::read(moved.join("new.settings")).unwrap(), b"new");
        assert_eq!(
            read(&moved.join("profile/launcher-state.json"))["settings"]["runtimeRoot"],
            json!(moved.join("runtimes"))
        );
        assert_eq!(
            fs::read_link(moved.join("wine-link")).unwrap(),
            moved.join("compatdata/Game/drive_c")
        );
        assert_eq!(fs::read(dest.join("neighbour")).unwrap(), b"unrelated");
        if partial {
            assert_eq!(fs::read(stale.join("unknown")).unwrap(), b"not part of any receipt");
        }
        assert!(!moved.join("unknown").exists());
        drop(s);
        let (s, p) = start(&anchor);
        assert_eq!(p.data_home, dest);
        s.rollback().unwrap();
        drop(s);
        assert_eq!(start(&anchor).1.data_home, anchor);
    }
}

#[test]
fn changed_private_payload_or_replaced_stage_cannot_be_reused() {
    let (temp, anchor) = fixture();
    let dir = anchor.join("nexus/profile/Games");
    make(&dir);
    fs::write(dir.join("payload"), b"live").unwrap();
    let home = temp.path().join("drive");
    kill_transfer(temp.path(), true);
    let stage = fs::read_dir(&home).unwrap().next().unwrap().unwrap().path();
    let copied = stage.join("profile/Games/payload");
    let (s, p) = start(&anchor);
    let plan = review(&s, &p, &home);
    let mt = copied.metadata().unwrap().modified().unwrap();
    fs::write(&copied, b"fake").unwrap();
    File::open(&copied).unwrap().set_modified(mt).unwrap();
    assert!(plan.apply(&s, &p).is_err());
    assert!(copy::Review::new(&s, &p, pick(&s, &p, &home)).is_err());
    assert_eq!(fs::read(&copied).unwrap(), b"fake");
    fs::rename(&stage, home.join("saved")).unwrap();
    make(&stage);
    assert!(copy::Review::new(&s, &p, pick(&s, &p, &home)).is_err());
    assert!(!home.join("nexus").exists());
    assert_eq!(fs::read(dir.join("payload")).unwrap(), b"live");
}

#[test]
fn repeated_crashes_preserve_unmoved_and_already_reused_files_and_reissue_pending_binding() {
    let (temp, anchor) = fixture();
    let source = anchor.join("nexus");
    let dest = temp.path().join("drive");
    let moved = dest.join("nexus");
    let game = "profile/Games/payload";
    let rest = "runtimes.bin";
    make(&source.join("profile/Games"));
    fs::write(source.join(game), b"first").unwrap();
    fs::write(source.join(rest), b"last").unwrap();
    let slot = source.join("compatdata/Save Game");
    make(&slot);
    crate::core_save_import::cleanup_pending_fixture(&slot, &temp.path().join("former-runtime"));
    kill_transfer(temp.path(), false);
    let ids = [game, rest].map(|path| moved.join(path).metadata().unwrap().ino());
    kill_transfer(temp.path(), true);
    assert!(!moved.exists());
    let (s, p) = start(&anchor);
    assert_eq!(p.data_home, anchor);
    let plan = review(&s, &p, &dest);
    assert!(plan.resuming && plan.reusable >= 9);
    plan.apply(&s, &p).unwrap();
    assert_eq!(ids, [game, rest].map(|path| moved.join(path).metadata().unwrap().ino()));
    let folder = directory(&moved.join("compatdata/Save Game")).unwrap();
    assert!(crate::core_prefix::inspect_named_pending(&folder, "Save Game", s.uid)
        .unwrap()
        .is_some());
}

#[test]
fn live_private_stage_is_excluded_before_review_and_after_new_enrollment() {
    for kind in [
        "library",
        "import",
        "prefix",
        "runtime",
        "dataRoot",
        "home",
        "winePath",
        "unrelated",
    ] {
        let (temp, anchor) = fixture();
        let source = anchor.join("nexus/profile");
        let home = temp.path().join("drive");
        let moved = home.join("nexus");
        inert_game(&source.join("Games/Game"));
        fs::write(source.join("Games/payload"), b"payload").unwrap();
        fs::write(anchor.join("nexus/runtimes.bin"), b"unrelated old stage").unwrap();
        kill_transfer(temp.path(), false);
        let rest = moved.join("runtimes.bin").metadata().unwrap().ino();
        kill_transfer(temp.path(), true);
        let games = fs::read_dir(&home)
            .unwrap()
            .flatten()
            .map(|e| e.path().join("profile/Games"))
            .find(|path| path.join("payload").exists())
            .unwrap();
        let exe = games.join("Game/Game.exe");
        let inode = exe.metadata().unwrap().ino();
        let (s, p) = start(&anchor);
        let before = review(&s, &p, &home);
        let credit = before.reusable;
        let profile = directory(&source).unwrap();
        let external = temp.path().join("separate");
        inert_game(&external);
        match kind {
            "library" | "unrelated" => {
                let path = if kind == "library" { &games } else { &external };
                let folder =
                    crate::core_game_libraries::check_setup_folder(&source, path.to_str().unwrap(), s.uid).unwrap();
                crate::core_game_libraries::finish_setup(&source, &profile, s.uid, folder).unwrap();
                let view = crate::core_game_libraries::projection(&source, Some(&profile), s.uid).unwrap();
                assert_eq!(crate::core_game_libraries::default_path(&view), path.to_str());
            }
            "prefix" => crate::core_import::save(
                &profile,
                &json!({"gamePreferences":{"item":{"runtimePrefixDataRoot":games}}}),
            )
            .unwrap(),
            _ => {
                let mut row = crate::core_import::inspect(if kind == "import" {
                    exe.parent().unwrap()
                } else {
                    &external
                })
                .unwrap();
                assert_eq!(row["installState"], "ready");
                if kind != "import" {
                    let key = if kind == "runtime" { "runtimeRoot" } else { kind };
                    row["importedRuntimeContext"] = json!({(key):if kind=="winePath"{&exe}else{&games}});
                }
                crate::core_import::save(&profile, &json!({"games":[row]})).unwrap();
            }
        }
        let current = review(&s, &p, &home);
        if kind == "unrelated" {
            assert_eq!(credit, current.reusable);
        } else {
            assert_eq!(current.reusable, b"unrelated old stage".len() as u64);
            assert!(credit > current.reusable);
        }
        drop(current);
        // Confirm the earlier preview, not the one aware of the new binding.
        before.apply(&s, &p).unwrap();
        assert_eq!(moved.join("runtimes.bin").metadata().unwrap().ino(), rest);
        let active = moved.join("profile/Games/Game/Game.exe");
        assert_eq!(fs::read(&active).unwrap(), b"MZ inert fixture");
        if kind == "unrelated" {
            assert_eq!(active.metadata().unwrap().ino(), inode);
            assert_eq!(fs::read(external.join("Game.exe")).unwrap(), b"MZ inert fixture");
        } else {
            assert_ne!(active.metadata().unwrap().ino(), inode);
            assert_eq!(exe.metadata().unwrap().ino(), inode);
            assert_eq!(fs::read(&exe).unwrap(), b"MZ inert fixture");
            assert_eq!(fs::read(games.join("payload")).unwrap(), b"payload");
        }
    }
}

#[test]
fn published_attempt_enrolled_as_an_import_stays_in_place() {
    let (_temp, anchor, profile) = service_fixture();
    let drive = tempfile::tempdir().unwrap();
    let home = drive.path();
    inert_game(&profile.join("Games/Game"));
    let (s, p) = start(&anchor);
    review(&s, &p, home)
        .apply_with(&s, &p, || Err(io::Error::other("published")))
        .unwrap_err();
    let game = home.join("nexus/profile/Games/Game");
    let old = game.metadata().unwrap().ino();
    let before = review(&s, &p, home);
    let import = crate::core_import::register(&profile, &game, None).unwrap();
    assert_eq!(import["installState"], "ready");
    assert!(copy::Review::new(&s, &p, pick(&s, &p, home)).is_err());
    assert!(before.apply(&s, &p).is_err());
    assert_eq!(game.metadata().unwrap().ino(), old);
    assert_eq!(crate::core_import::project(&import).unwrap()["installState"], "ready");
    assert_eq!(start(&anchor).1.data_home, anchor);
}

#[test]
fn changed_source_marker_or_local_receipt_after_confirmation_never_consumes_the_stage() {
    for change_marker in [false, true] {
        let (temp, anchor) = fixture();
        let source = anchor.join("nexus");
        let home = temp.path().join("drive");
        make(&source.join("profile/Games"));
        fs::write(source.join("profile/Games/payload"), b"mine").unwrap();
        kill_transfer(temp.path(), true);
        let leaf = fs::read_dir(&home).unwrap().next().unwrap().unwrap().path();
        let (s, p) = start(&anchor);
        let plan = review(&s, &p, &home);
        assert_eq!(plan.reusable, 4);
        if change_marker {
            fs::write(source.join("profile").join(ID), nonce().unwrap()).unwrap();
        } else {
            let file = fs::read_dir(beneath(&s.control))
                .unwrap()
                .flatten()
                .find(|e| e.file_name().as_encoded_bytes().starts_with(b"resume-"))
                .unwrap();
            fs::write(file.path(), b"replacement").unwrap();
        }
        assert!(plan.apply(&s, &p).is_err());
        assert_eq!(fs::read(leaf.join("profile/Games/payload")).unwrap(), b"mine");
        assert!(!home.join("nexus").exists());
        assert_eq!(start(&anchor).1.data_home, anchor);
    }
}

#[test]
fn changes_in_the_last_publication_window_do_not_activate_an_obsolete_or_edited_copy() {
    for change_source in [false, true] {
        let (temp, anchor) = fixture();
        let home = temp.path().join("drive");
        let source = anchor.join("nexus/profile");
        let dest = home.join("nexus/profile");
        make(&source.join("Games"));
        fs::write(source.join("Games/payload"), b"data").unwrap();
        fs::write(source.join("save"), b"before").unwrap();
        kill_transfer(temp.path(), false);
        let (s, p) = start(&anchor);
        let res = review(&s, &p, &home).apply_with(&s, &p, || {
            fs::write(if change_source { &source } else { &dest }.join("save"), b"changed")
        });
        assert!(res.is_err());
        assert_eq!(start(&anchor).1.data_home, anchor);
        if change_source {
            review(&s, &p, &home).apply(&s, &p).unwrap();
            assert_eq!(fs::read(dest.join("save")).unwrap(), b"changed");
        } else {
            assert!(Target::new(&home, &s, &anchor.join("nexus")).is_err());
            assert_eq!(fs::read(dest.join("save")).unwrap(), b"changed");
            assert_eq!(fs::read(source.join("save")).unwrap(), b"before");
        }
    }
}

fn service_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let anchor = dir.path().join("local");
    let profile = anchor.join("nexus/profile");
    make(&profile.join("Games"));
    (dir, anchor, profile)
}
fn private_json(path: &Path, row: &Value) {
    let mut file = OpenOptions::new()
        .write(true)
        .truncate(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(&serde_json::to_vec(row).unwrap()).unwrap();
}
#[test]
fn discarded_download_tombstone_survives_move_but_a_replaced_live_stage_blocks_it() {
    for discard in [true, false] {
        let (dir, anchor, profile) = service_fixture();
        let game = profile.join("Games/new-install");
        make(&game);
        let (s, p) = start(&anchor);
        let fd = directory(&profile).unwrap();
        drop(
            crate::core_install_state::Receipt::begin(
                &fd,
                s.uid,
                "new-install",
                "AAA000000001",
                "AAA000000001",
                "12345678-1234-abcd-9876-123456789abc",
                "CZ",
                "Fixture",
            )
            .unwrap(),
        );
        fs::write(game.join("partial.bin"), b"incomplete").unwrap();
        let home = dir.path().join("target");
        if discard {
            let (_, token) = crate::core::game_removal::download_delete_options(&profile, "new-install").unwrap();
            crate::core::game_removal::delete_download(&profile, "new-install", &token).unwrap();
            let row = profile.join("rust-install-new-install.json");
            assert_eq!(read(&row)["state"], "discarded");
            assert!(!game.exists());
            review(&s, &p, &home).apply(&s, &p).unwrap();
            assert_eq!(
                fs::read(&row).unwrap(),
                fs::read(home.join("nexus/profile/rust-install-new-install.json")).unwrap()
            );
            assert!(!home.join("nexus/profile/Games/new-install").exists());
        } else {
            fs::rename(&game, dir.path().join("original")).unwrap();
            make(&game);
            assert!(review(&s, &p, &home).apply(&s, &p).is_err());
            assert!(!home.join("nexus").exists());
        }
    }
}

fn inert_game(path: &Path) {
    make(path);
    fs::write(path.join("Game.exe"), b"MZ inert fixture").unwrap();
    fs::write(path.join("MicrosoftGame.config"),br#"<Game><Identity Name="Fixture.Package" Version="1.0.0.0"/><StoreId>9NJDD0JGPP2Q</StoreId><ExecutableList><Executable Name="Game.exe" TargetDeviceFamily="PC"/></ExecutableList></Game>"#).unwrap();
    fs::write(path.join(".xodus-streaming.msixvc"), b"inert container").unwrap();
    fs::write(path.join("appxmanifest.xml"), b"<Package/>").unwrap();
}
#[test]
fn recovered_update_opens_only_the_verified_new_folder_and_external_update_is_unchanged() {
    for case in ["internal", "external", "changed", "completed"] {
        let (dir, anchor, profile) = service_fixture();
        let home = dir.path().join("target");
        let external = case == "external";
        let path = if external {
            dir.path().join("outside")
        } else {
            profile.join("Games/native-fixture")
        };
        inert_game(&path);
        let m = fs::metadata(&path).unwrap();
        let base = "9NJDD0JGPP2Q";
        if external {
            let game = crate::core_import::inspect(&path).unwrap();
            private_json(&profile.join("launcher-state.json"), &json!({"games":[game]}));
        } else {
            private_json(
                &profile.join("rust-install-native-fixture.json"),
                &json!({"schema":1,"offer":base,"base":base,"title":"Native fixture","device":m.dev(),"inode":m.ino(),"state":"complete","bytes":100}),
            );
        }
        let game = crate::core::snapshot(&profile).unwrap()["games"][0].clone();
        let id = "update-1234567890abcdef1234567890abcdef";
        let name = format!("rust-game-update-{id}.json");
        let mut row = json!({"schema":1,"id":id,"gameId":game["id"],"baseProductId":base,"productId":base,"title":game["title"],"destination":path,"device":m.dev().to_string(),"inode":m.ino().to_string(),"packageName":"Fixture.Package","status":"pending","market":"US","contentId":"74191251-9159-496a-a091-474de4b86c27","accountKey":"a".repeat(64)});
        if case == "changed" {
            row["inode"] = "0".into();
        }
        if case == "completed" {
            row["status"] = "completed".into();
        }
        private_json(&profile.join(&name), &row);
        let (s, p) = start(&anchor);
        let result = review(&s, &p, &home).apply(&s, &p);
        if case == "changed" {
            assert!(result.is_err() && !home.join("nexus").exists());
            continue;
        }
        result.unwrap();
        drop(s);
        let (s, p) = start(&anchor);
        let next = p.data_home.join("nexus/profile");
        let expected = if external {
            path.clone()
        } else {
            next.join("Games/native-fixture")
        };
        let copied = read(&next.join(&name));
        let entries = installed_update::projection(&directory(&next).unwrap(), s.uid).unwrap();
        assert_eq!(
            entries[0]["status"],
            if case == "completed" { "completed" } else { "paused" }
        );
        // folder uses the exact same checked_game admission as recover_update.
        let folder = installed_update::folder(&next, id).unwrap();
        assert_eq!(folder["folder"], json!(expected));
        assert_eq!(folder["inode"], copied["inode"]);
        assert_eq!(folder["device"], copied["device"]);
        assert_eq!(read(&profile.join(&name)), row);
        if external {
            assert_eq!(
                fs::read(next.join(&name)).unwrap(),
                fs::read(profile.join(&name)).unwrap()
            );
        } else {
            assert_ne!(copied["inode"], row["inode"]);
        }
        for key in ["accountKey", "market", "id", "gameId", "contentId", "packageName"] {
            assert_eq!(copied[key], row[key]);
        }
    }
}

#[test]
fn completed_uninstall_allows_migration_but_missing_or_replaced_games_do_not() {
    use crate::{core::game_removal, core_install_state as installs};
    for mode in ["uninstalled", "missing", "replaced", "live"] {
        let (local, anchor, profile) = service_fixture();
        let dest = local.path().join("drive");
        let game = profile.join("Games/example");
        let receipt = profile.join("rust-install-example.json");
        inert_game(&game);
        fs::write(game.join(".nexus-streaming.lock"), b"").unwrap();
        let (s, p) = start(&anchor);
        let fd = directory(&profile).unwrap();
        let record = installs::Receipt::begin(
            &fd, s.uid, "example", "9NJDD0JGPP2Q", "9NJDD0JGPP2Q", "12345678-1234-abcd-9876-123456789abc",
            "CZ", "Fixture",
        ).unwrap();
        let pending = installs::receipt_version(&fd, s.uid, "example").unwrap();
        assert!(installs::mark_uninstalled(&fd, s.uid, "example", &pending).is_err());
        record.finish(br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":10,"totalBytes":10}"#).unwrap();
        assert!(installs::mark_uninstalled(&fd, s.uid, "example", &pending).is_err());
        assert_eq!(read(&receipt)["state"], "complete");
        let plan = review(&s, &p, &dest);
        if mode == "uninstalled" {
            let token = game_removal::preview(&profile, "example").unwrap();
            game_removal::delete_files(&profile, "example", token["deleteReview"].as_str().unwrap()).unwrap();
            assert!(!game.exists());
            assert_eq!(read(&receipt)["state"], "discarded");
        } else if mode != "live" {
            fs::rename(&game, local.path().join("original")).unwrap();
            if mode == "replaced" { inert_game(&game); }
            if mode == "missing" {
                let error = copy::Review::new(&s, &p, pick(&s, &p, &dest)).err().unwrap();
                assert_eq!(notice(&error), Some("storage.failed"));
            }
            assert!(plan.apply(&s, &p).is_err());
            if mode == "missing" { assert_eq!(fs::read_dir(&dest).unwrap().count(), 0); }
            assert_eq!(read(&receipt)["state"], "complete");
            assert_eq!(start(&anchor).1.data_home, anchor);
            assert!(!dest.join("nexus").exists());
            continue;
        }
        review(&s, &p, &dest).apply(&s, &p).unwrap();
        let next = dest.join("nexus/profile");
        let games = installs::projection(&next, &directory(&next).unwrap(), s.uid).unwrap().0;
        if mode == "live" {
            assert_eq!(games[0]["path"], json!(next.join("Games/example")));
        } else {
            assert!(games.is_empty());
            assert_eq!(read(&next.join("rust-install-example.json")), read(&receipt));
        }
    }
}

#[test]
fn unlisted_library_remains_bound_until_its_install_is_discarded() {
    use crate::{core_game_libraries as libraries, core_install_state as installs};
    for discarded in [false, true] {
        let (local, anchor, profile) = service_fixture();
        let external = tempfile::tempdir().unwrap();
        let library = external.path().join("Library");
        let game = library.join("example");
        inert_game(&game);
        let (s, p) = start(&anchor);
        let before = review(&s, &p, &library);
        let fd = directory(&profile).unwrap();
        // The source-mode Settings API requires a slot ending in /service.
        let setup = local.path().join("service");
        let config = libraries::change(&setup, "add-game-library", library.to_str().unwrap()).unwrap();
        let key = config["locations"][1]["id"].as_str().unwrap();
        let location = libraries::selected(&setup, &directory(&setup).unwrap(), s.uid, key, false).unwrap();
        let record = installs::Receipt::begin_in(
            &fd, s.uid, "example", "9NJDD0JGPP2Q", "9NJDD0JGPP2Q", "12345678-1234-abcd-9876-123456789abc",
            "CZ", "Fixture", location.binding().unwrap(),
        ).unwrap();
        libraries::change(&setup, "remove-game-library", key).unwrap();
        let config = ".nexus-game-libraries-v1.json";
        fs::copy(setup.join(config), profile.join(config)).unwrap();
        if discarded {
            drop(record);
            let (_, token) = crate::core::game_removal::download_delete_options(&profile, "example").unwrap();
            crate::core::game_removal::delete_download(&profile, "example", &token).unwrap();
            assert!(!game.exists());
            review(&s, &p, &library).apply(&s, &p).unwrap();
            assert_eq!(start(&anchor).1.data_home, library);
        } else {
            record.finish(br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":10,"totalBytes":10}"#).unwrap();
            assert_eq!(installs::projection(&profile, &fd, s.uid).unwrap().0.len(), 1);
            assert!(copy::Review::new(&s, &p, pick(&s, &p, &library)).is_err());
            assert!(before.apply(&s, &p).is_err());
            assert!(!library.join("nexus").exists());
            review(&s, &p, external.path()).apply(&s, &p).unwrap();
            let next = external.path().join("nexus/profile");
            let games = installs::projection(&next, &directory(&next).unwrap(), s.uid).unwrap().0;
            assert_eq!(games[0]["path"], json!(game));
            assert_eq!(fs::read(game.join("Game.exe")).unwrap(), b"MZ inert fixture");
        }
    }
}

#[test]
fn imported_game_cannot_own_a_fresh_target_even_after_preview() {
    let (_local, anchor, profile) = service_fixture();
    let external = tempfile::tempdir().unwrap();
    let game = external.path().join("Imported");
    inert_game(&game);
    let (s, p) = start(&anchor);
    let before = review(&s, &p, &game);
    crate::core_import::register(&profile, &game, None).unwrap();
    assert!(copy::Review::new(&s, &p, pick(&s, &p, &game)).is_err());
    assert!(before.apply(&s, &p).is_err());
    assert!(!game.join("nexus").exists());
    assert_eq!(fs::read(game.join("Game.exe")).unwrap(), b"MZ inert fixture");
    // Sharing a parent with an imported game is fine.
    review(&s, &p, external.path()).apply(&s, &p).unwrap();
    assert_eq!(start(&anchor).1.data_home, external.path());
}

#[test]
fn imported_uninstall_keeps_rollback_and_older_copies_but_allows_siblings() {
    // Each restarted Core has a process-wide, immutable storage selector.
    for mode in ["previous", "older"] {
        assert!(Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "app_paths::storage::tests::retained_copy_fixture"])
            .env("NEXUS_TEST_RETAINED_COPY", mode)
            .status().unwrap().success());
    }
}

#[test]
#[ignore = "isolates the process-wide selector in the parent uninstall test"]
fn retained_copy_fixture() {
    use crate::core::game_removal::{delete_files, folder_identity, preview};
    let mode = std::env::var("NEXUS_TEST_RETAINED_COPY").unwrap();
    let (local, anchor, original) = service_fixture();
    let external = tempfile::tempdir().unwrap();
    let game = external.path().join("Imported");
    let sibling = external.path().join("Imported-two");
    inert_game(&game);
    inert_game(&sibling);
    let slot = Path::new("compatdata/Game/drive_c/slot.sav");
    let old = anchor.join("nexus").join(slot);
    make(old.parent().unwrap());
    fs::write(&old, b"original").unwrap();
    let (s, p) = start(&anchor);
    review(&s, &p, &game).apply(&s, &p).unwrap();
    drop(s);
    let (s, p) = start(&anchor);
    assert_eq!(p.data_home, game);
    let retained = game.join("nexus").join(slot);
    fs::write(&retained, b"newer").unwrap();
    s.rollback().unwrap();
    drop(s);
    if mode == "older" {
        let (s, p) = start(&anchor);
        review(&s, &p, &local.path().join("third")).apply(&s, &p).unwrap();
    }
    let (s, p) = start(&anchor);
    let profile = p.data_home.join("nexus/profile");
    assert_eq!(profile == original, mode == "previous");
    let row = crate::core_import::inspect(&game).unwrap();
    let stale = folder_identity(&game, &directory(&game).unwrap(), Some(&row)).unwrap();
    assert!(STORE.set(s).is_ok() && APP_PATHS.set(p).is_ok());
    assert_eq!(previous() == Some(game.join("nexus")), mode == "previous");
    let import = crate::core_import::register(&profile, &game, None).unwrap();
    let id = import["id"].as_str().unwrap();
    assert!(crate::core_import::project(&import).unwrap()["removalIdentity"].is_null());
    assert_eq!(preview(&profile, id).unwrap()["kind"], "library-only");
    assert!(delete_files(&profile, id, &stale).is_err());
    let other = crate::core_import::register(&profile, &sibling, None).unwrap();
    let id = other["id"].as_str().unwrap();
    let review = preview(&profile, id).unwrap();
    delete_files(&profile, id, review["deleteReview"].as_str().unwrap()).unwrap();
    assert!(!sibling.exists() && game.join("Game.exe").exists());
    assert_eq!(fs::read(old).unwrap(), b"original");
    assert_eq!(fs::read(retained).unwrap(), b"newer");
}

#[test]
fn path_bound_import_or_dlc_stops_before_copy_but_external_imports_remain_usable() {
    for case in ["internal", "internal-dlc", "external", "external-dlc"] {
        let (dir, anchor, profile) = service_fixture();
        let home = dir.path().join("target");
        let game_path = if case.starts_with("internal") {
            profile.join("Games/import")
        } else {
            dir.path().join("external")
        };
        inert_game(&game_path);
        let mut game = crate::core_import::inspect(&game_path).unwrap();
        let data = if case == "external-dlc" {
            anchor.join("nexus")
        } else {
            dir.path().join("separate")
        };
        make(&data);
        game["importedRuntimeContext"] = json!({"dataRoot":data});
        private_json(&profile.join("launcher-state.json"), &json!({"games":[game]}));
        let id = "ADDON0000001-0123456789abcdef";
        let file = format!("rust-import-content-{id}.json");
        if case != "internal" {
            let addon = "ADDON0000001";
            private_json(
                &profile.join(&file),
                &json!({"schema":1,"kind":"imported-content","id":id,"game":game,"dataRoot":data,"productId":addon,"metadata":{"productId":addon,"contentId":"74191251-9159-496a-a091-474de4b86c27"},"market":"CZ","state":"complete"}),
            );
        }
        let (s, p) = start(&anchor);
        let plan = copy::Review::new(&s, &p, pick(&s, &p, &home));
        if case == "external" {
            plan.unwrap().apply(&s, &p).unwrap();
            let next = home.join("nexus/profile");
            assert_eq!(
                fs::read(next.join(&file)).unwrap(),
                fs::read(profile.join(&file)).unwrap()
            );
            let saved = read(&next.join("launcher-state.json"))["games"][0].clone();
            assert_eq!(saved, game);
            assert_eq!(crate::core_import::project(&saved).unwrap()["installState"], "ready");
        } else {
            assert_eq!(notice(&plan.err().unwrap()), Some("storage.bound_import"));
            assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
        }
    }
}
