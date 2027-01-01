//! Own one explicitly configured, isolated Rust game session.
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::unix::{
    fs::{symlink, DirBuilderExt, MetadataExt},
    process::CommandExt,
};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use crate::steamrt::Scope;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{
    core::{invalid, profile_directory},
    core_account::{cli, portable_command, status},
    core_entitlements::effective_market,
    core_game_invite::{Bridge as InviteBridge, Outcome as InviteOutcome, Owner as InviteOwner},
    play_runner,
};

const RUNTIME_KEY: &str = "NEXUS_RUST_PROTON_ROOT";
// Ordinary shared Play must include pre-launch cloud checks and post-game
// finalization. Runtime readiness alone is not a safe user-save lifecycle.
const SHARED_FINALIZATION_READY: bool = true;
const KEYS: [&str; 6] = [
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "LIBGL_ALWAYS_SOFTWARE",
];

pub(crate) fn forward_configuration(command: &mut Command) {
    if crate::deck_guide::desktop() || crate::deck_guide::kde_steam() {
        command.env("XDG_SESSION_TYPE", "wayland").env("XDG_CURRENT_DESKTOP", "KDE");
    } else if crate::deck_guide::gamescope() {
        command.env("NEXUS_RUST_GAMESCOPE_GUIDE", "1");
    }
    crate::steam_context::forward(command);
    crate::game_tools::forward(command);
    crate::game_locale::forward(command);
    if play_runner::verbose_override() {
        command.env(play_runner::VERBOSE_ENV, "1");
    }
    // The desktop can opt in to the isolated runtime. Never copy its full
    // environment, pick a different runtime, or activate an implicit fallback.
    if let Some(runtime) =
        std::env::var_os(RUNTIME_KEY).filter(|value| !value.is_empty() && value.len() <= 4096)
    {
        command.env(RUNTIME_KEY, runtime);
        for key in KEYS {
            if let Some(value) =
                std::env::var_os(key).filter(|value| !value.is_empty() && value.len() <= 4096)
            {
                command.env(key, value);
            }
        }
    }
}
const PROTON: &str = "fe162c70376f9cb78a9f53754eaec4eacb644179f3b92f1b036311b3595d0fea";
const WINESERVER: &str = "aa501c85e88beeeade14b7106ff9203a4a0bf60163d5243b15adca843cb85238";

fn controller_guide_session(
    profile: &Path,
    runtime: &crate::core_runtime::Resolved,
    steam: bool,
    nested_gamescope: bool,
    tools: &crate::game_tools::Captured,
) -> Option<(String, &'static [&'static str])> {
    if runtime.legacy || !matches!(runtime.family.as_str(), "nexus" | "nexus-cachyos") {
        return None;
    }
    let gaming = std::env::var_os("NEXUS_RUST_GAMESCOPE_GUIDE").is_some();
    // For the per-game Gamescope tool, KWin sees the outer compositor,
    // not the Wine window. Leave Steam's renderer and input path alone.
    let kde_steam = steam && !nested_gamescope && crate::deck_guide::kde_steam();
    let eligible = if steam {
        gaming || kde_steam
    } else {
        crate::deck_guide::desktop()
    };
    if !eligible || !crate::platform::guide_shortcut::overlay_preference(profile, gaming, steam && !kde_steam).0 {
        return None;
    }
    // Old Wine builds do not reply to the handshake and keep normal input.
    Some((crate::deck_guide::session().ok()?, crate::deck_guide::session_keys(steam, tools)))
}

fn unavailable() -> io::Error {
    invalid("The isolated game session is unavailable")
}

/// The desktop's own current value. Never inherited into the game: Play sets
/// this one explicitly, so a stale or foreign value cannot decide cloud policy.
const SAVE_SYNC_ENV: &str = "XODUS_SAVE_SYNC";

/// Whether the captured runtime can really stop cloud saves for every save
/// provider it ships. `XODUS_SAVE_SYNC=none` removes cloud from the
/// XGameSaveFiles provider in all current runtimes, but only runtimes that
/// declare `cloud-save-disable-v1` also gate the legacy XGameSave provider.
/// Without it, "disabled" would silently keep uploading, so the launch fails
/// closed instead of offering an unsupported toggle.
pub(crate) fn cloud_save_policy(game: &Value, runtime: &crate::core_runtime::Resolved) -> io::Result<bool> {
    if !crate::core_game_settings::cloud_saves_disabled(game) {
        return Ok(false);
    }
    if !runtime.supports_cloud_save_disable() {
        return Err(invalid(
            "Cloud saves cannot be disabled safely by this runtime. Turn the setting off for this game, or update the runtime to a build that supports disabling cloud saves.",
        ));
    }
    Ok(true)
}

#[derive(Clone)]
pub(crate) struct Runtime {
    path: PathBuf,
    display: Vec<(&'static str, OsString)>,
    shared: Option<(crate::play_context::Shared, PathBuf)>,
}

impl Runtime {
    pub(crate) fn configured() -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("NEXUS_RUST_PROTON_ROOT")?);
        if !path.starts_with(crate::app_paths::source_private_root())
            || path.canonicalize().ok()? != path
        {
            return None;
        }
        let display: Vec<_> = KEYS
            .into_iter()
            .filter_map(|key| {
                let value = std::env::var_os(key)?;
                (!value.is_empty() && value.len() <= 4096).then_some((key, value))
            })
            .collect();
        if !display
            .iter()
            .any(|(key, _)| matches!(*key, "DISPLAY" | "WAYLAND_DISPLAY"))
        {
            return None;
        }
        let runtime = Self {
            path,
            display,
            shared: None,
        };
        runtime.verify().ok()?;
        Some(runtime)
    }

    pub(crate) fn ready_for(&self, profile: &Path, game: &Value, configured_market: &str) -> bool {
        game["origin"] != "import"
            && !crate::core_game_settings::cloud_saves_disabled(game)
            && self.verify().is_ok()
            && effective_market(configured_market).is_some()
            && game_path(profile, game).is_ok()
            && game["executable"].as_str().is_some()
            && fs::metadata("/proc/self").is_ok_and(|info| {
                profile_directory(profile, info.uid())
                    .and_then(|dir| sdk_scratch(&dir, info.uid(), Scratch::Observe))
                    .is_ok()
            })
            && status(profile).is_ok_and(|status| status["stored"] == true)
    }

    fn verify(&self) -> io::Result<()> {
        if let Some((plan, _)) = &self.shared {
            return plan.verify();
        }
        let uid = fs::metadata("/proc/self")?.uid();
        let runtime = fs::symlink_metadata(&self.path)?;
        if !runtime.is_dir()
            || runtime.uid() != uid
            || runtime.mode() & 0o022 != 0
            || self.path.canonicalize()? != self.path
        {
            return Err(unavailable());
        }
        for (name, pin) in [("proton", PROTON), ("files/bin/wineserver", WINESERVER)] {
            let path = self.path.join(name);
            let meta = fs::symlink_metadata(&path)?;
            if !meta.is_file()
                || path.canonicalize()? != path
                || meta.uid() != uid
                || meta.mode() & 0o022 != 0
                || meta.mode() & 0o111 == 0
                || meta.len() > 1024 * 1024
                || format!("{:x}", Sha256::digest(fs::read(&path)?)) != pin
            {
                return Err(unavailable());
            }
        }
        Ok(())
    }
}

fn preferences_ready(game: &Value) -> io::Result<()> {
    if !game["locale"].is_null() && !game["locale"].is_string() {
        return Err(invalid("Invalid saved game language."));
    }
    crate::game_locale::Captured::capture(game["locale"].as_str().unwrap_or(""))?;
    crate::game_tools::Options::parse(&game["launchTools"])?;
    Ok(())
}
pub(crate) fn shared_readiness(profile: &Path, game: &Value, snapshot: &Value,
    captured: &mut Option<io::Result<crate::core_runtime::Context>>) -> Result<(), &'static str> {
    let settings = &snapshot["settings"];
    if !SHARED_FINALIZATION_READY {
        return Err("Game launch is not available in this launcher build.");
    }
    preferences_ready(game).map_err(|_| "Review the saved game language and launch options.")?;
    let (_, game_root) = game_path(profile, game).map_err(|_| "The game installation folder could not be verified.")?;
    crate::game_tools::Options::parse(&game["launchTools"]).map_err(|_| "Review the saved game language and launch options.")?.capture_with_controller_defaults(&game_root, false, settings).map_err(|_| "A selected launch tool is not ready. Review this game’s launch tools.")?;
    if effective_market(settings["market"].as_str().unwrap_or("neutral")).is_none() {
        return Err("Choose a Store market in Settings.");
    }
    if status(profile).map_err(|_| "The Store account could not be verified. Refresh its status in Settings.")?["stored"] != true {
        // A persisted binding with an existing vault can be checked on
        // explicit Play. Readiness itself must not open the writable SDK.
        let owner=fs::metadata("/proc/self").map_err(|_| "The local account owner could not be verified.")?.uid();
        if crate::core_saved_accounts::license_account(&game["licenseAccount"]).is_none()
            || crate::core_account::existing_store(profile,owner).map_err(|_| "The Store account could not be verified. Refresh its status in Settings.")?.is_none() {
            return Err("Sign in to the Store account in Settings before playing.");
        }
    }
    let root = crate::core_runtime::root_for_game(snapshot,game).map_err(|_| "Choose the runtime folder in Settings.")?;
    let data = crate::core_game_settings::prefix_root(game, &root).map_err(|_| "The game’s saved Proton prefix folder could not be verified.")?;
    let context = captured.insert(crate::core_runtime::capture_installed(&root, Some(&data), game)).as_ref().map_err(|e| {
        if e.to_string()=="Install Standard in Settings. CachyOS is not the default runtime." {
            "Install Standard in Settings. CachyOS is not the default runtime."
        } else {
            "The selected runtime or its Proton prefix could not be verified. Check Game runtimes and the game’s runtime selection."
        }
    })?;
    crate::core_vc_runtime::automatic_prerequisite(&game_root, context, false).map_err(|_| "The game’s Microsoft VC++ prerequisite could not be verified. Review the game’s launch settings.")?;
    let home = game["importedRuntimeContext"]["home"]
        .as_str()
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .ok_or("The desktop home folder is unavailable.")?;
    crate::play_context::validate_home(&home).map_err(|_| "The desktop home folder could not be verified.")?;
    if !KEYS
        .into_iter()
        .filter(|k| matches!(*k, "DISPLAY" | "WAYLAND_DISPLAY"))
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
    {
        return Err("The desktop display is unavailable.");
    }
    Ok(())
}
#[cfg(test)]
#[test]
fn controller_guide_session_follows_the_overlay_switch_without_a_keyboard() {
    use crate::platform::guide_shortcut::{Shortcut, Status};
    // Keep display and portal fixtures out of other tests and off the real desktop.
    if std::env::var_os("NEXUS_TEST_GUIDE").is_none() {
        let home = tempfile::tempdir().unwrap();
        for (desktop, steam) in [("gamescope", true), ("KDE", false), ("KDE", true)] {
            let mut child = Command::new("/proc/self/exe");
            child.env_clear().env("HOME", home.path()).env("TMPDIR", home.path())
                .env("NEXUS_TEST_GUIDE", "1").env("XDG_CURRENT_DESKTOP", desktop)
                .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/nexus-test-bus")
                .args(["--exact", std::thread::current().name().unwrap()]);
            if steam { child.env("SteamGameId", "1234567890123456789"); }
            if desktop == "gamescope" {
                child.env("NEXUS_RUST_GAMESCOPE_GUIDE", "1");
            } else {
                child.env("XDG_SESSION_TYPE", "wayland").env("WAYLAND_DISPLAY", "wayland-1").env("DISPLAY", ":1");
            }
            assert!(child.status().unwrap().success());
        }
        return;
    }
    let temp = tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
    let profile = temp.path().join("service");
    fs::create_dir(&profile).unwrap();
    let gaming = crate::deck_guide::gamescope();
    let steam = crate::steam_context::Steam::current().unwrap().is_some();
    if steam && !gaming {
        assert!(crate::deck_guide::kde_steam());
        assert!(!crate::deck_guide::desktop());
        let mut core = Command::new("inert");
        forward_configuration(core.env_clear());
        let vars = core.get_envs().collect::<std::collections::HashMap<_,_>>();
        assert_eq!(vars[std::ffi::OsStr::new("XDG_CURRENT_DESKTOP")], Some("KDE".as_ref()));
        assert_eq!(vars[std::ffi::OsStr::new("SteamGameId")], Some("1234567890123456789".as_ref()));
        assert!(!vars.contains_key(std::ffi::OsStr::new("NEXUS_RUST_GAMESCOPE_GUIDE")));
    }
    let mut shortcut = Shortcut::default();
    shortcut.set_primary_profile(&profile, steam);
    let mut runtime = crate::core_runtime::Resolved {
        family: "nexus".into(), legacy: false, root: temp.path().into(), wine: temp.path().join("inert"),
        source_commit: String::new(), manifest_sha256: String::new(), build_id: None, prefix_schema: None,
    };
    let tools = crate::game_tools::Options::parse(&json!({})).unwrap().capture(&profile, false).unwrap();
    let session = |runtime: &crate::core_runtime::Resolved, steam, tools: &crate::game_tools::Captured| {
        controller_guide_session(&profile, runtime, steam, false, tools)
    };
    assert_eq!(shortcut.enabled(), !gaming);
    assert_eq!(session(&runtime, steam, &tools).is_some(), !gaming);
    if steam {
        if !gaming {
            shortcut.toggle(String::new());
            assert!(session(&runtime, true, &tools).is_none());
        }
        shortcut.toggle(String::new());
        assert!(session(&runtime, true, &tools).is_some());
        let deadline = Instant::now() + Duration::from_secs(5);
        while shortcut.status == Status::Waiting && Instant::now() < deadline {
            shortcut.poll(true, false, String::new);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(shortcut.status, Status::Failed);
        assert!(shortcut.enabled());
        assert_eq!(shortcut.deck_enabled(), gaming);
        let disabled = crate::game_tools::Options::parse(&json!({"launchOptions":"PROTON_NO_STEAMINPUT=1 %command%"}))
            .unwrap().capture(&profile, false).unwrap();
        let (_, physical_only) = session(&runtime, true, &disabled).unwrap();
        assert_eq!(physical_only, &[crate::deck_guide::DESKTOP_SESSION]);
        assert!(!physical_only.contains(&crate::deck_guide::SESSION));
    }
    assert!(session(&runtime, !steam, &tools).is_none());
    let (_, keys) = session(&runtime, steam, &tools).unwrap();
    assert_eq!(keys.contains(&crate::deck_guide::SESSION), steam);
    assert!(keys.contains(&crate::deck_guide::DESKTOP_SESSION));
    let nested = crate::game_tools::Options::parse(&json!({"gamescope":true})).unwrap();
    assert!(nested.nested_gamescope());
    assert_eq!(controller_guide_session(&profile, &runtime, steam, nested.nested_gamescope(), &tools).is_some(),
               !steam || gaming);
    runtime.family = "nexus-cachyos".into();
    assert!(session(&runtime, steam, &tools).is_some());
    runtime.legacy = true;
    assert!(session(&runtime, steam, &tools).is_none());
    runtime.legacy = false;
    shortcut.toggle(String::new());
    assert!(!shortcut.enabled());
    assert!(session(&runtime, steam, &tools).is_none());
    let mut restored = Shortcut::default();
    restored.set_primary_profile(&profile, steam);
    assert!(!restored.enabled());
}

#[cfg(test)]
#[test]
fn readiness_explains_bad_preferences_and_missing_game_without_starting() {
    let profile = tempfile::tempdir().unwrap();
    assert_eq!(shared_readiness(profile.path(), &json!({"locale":false}), &Value::Null, &mut None), Err("Review the saved game language and launch options."));
    assert_eq!(shared_readiness(profile.path(), &json!({"id":"missing-game"}), &Value::Null, &mut None), Err("The game installation folder could not be verified."));
}
#[cfg(test)]
#[test]
fn readiness_reasons_translate_at_display_time() {
    let en = crate::i18n::Lang::new("en");
    let pl = crate::i18n::Lang::new("pl-PL");
    for (reason, expected) in [
        ("Review the saved game language and launch options.", "Sprawdź zapisane ustawienia języka gry i opcje uruchamiania."),
        ("The game installation folder could not be verified.", "Nie udało się zweryfikować folderu instalacyjnego gry."),
        ("A selected launch tool is not ready. Review this game’s launch tools.", "Jedno z wybranych narzędzi do uruchamiania gry nie jest gotowe. Sprawdź narzędzia uruchamiania tej gry."),
        ("Choose a Store market in Settings.", "Wybierz region Sklepu w ustawieniach."),
        ("The Store account could not be verified. Refresh its status in Settings.", "Nie udało się zweryfikować konta Sklepu. Odśwież jego status w ustawieniach."),
        ("The local account owner could not be verified.", "Nie udało się zweryfikować właściciela lokalnego konta."),
        ("Sign in to the Store account in Settings before playing.", "Przed rozpoczęciem gry zaloguj się na konto Sklepu w ustawieniach."),
        ("The launcher could not read the saved game configuration.", "Launcher nie mógł odczytać zapisanej konfiguracji gry."),
        ("Choose the runtime folder in Settings.", "Wybierz folder środowiska uruchomieniowego w ustawieniach."),
        ("The game’s saved Proton prefix folder could not be verified.", "Nie udało się zweryfikować zapisanego folderu prefiksu Proton tej gry."),
        ("Install Standard in Settings. CachyOS is not the default runtime.", "Zainstaluj Standard w ustawieniach. CachyOS nie jest domyślnym środowiskiem uruchomieniowym."),
        ("The selected runtime or its Proton prefix could not be verified. Check Game runtimes and the game’s runtime selection.", "Nie udało się zweryfikować wybranego środowiska uruchomieniowego lub jego prefiksu Proton. Sprawdź sekcję „Środowisko uruchomieniowe Nexus” w ustawieniach oraz środowisko uruchomieniowe wybrane dla tej gry."),
        ("The game’s Microsoft VC++ prerequisite could not be verified. Review the game’s launch settings.", "Nie udało się zweryfikować wymaganego przez grę składnika Microsoft VC++. Sprawdź ustawienia uruchamiania gry."),
        ("The desktop home folder is unavailable.", "Katalog domowy użytkownika sesji graficznej jest niedostępny."),
        ("The desktop home folder could not be verified.", "Nie udało się zweryfikować katalogu domowego użytkownika sesji graficznej."),
        ("The desktop display is unavailable.", "Wyświetlacz sesji graficznej jest niedostępny."),
    ] {
        assert_eq!(en.text(reason), reason);
        assert_eq!(pl.text(reason), expected, "{reason}");
    }
    assert!(pl.t("message.the_selected_runtime_or_its_proton_prefix_could_not_be_verif_ba1020ef75").contains(&pl.t("ui.nexus_runtime_9578a00")));
}

#[cfg(test)]
#[test]
fn cloud_save_policy_fails_closed_on_a_runtime_without_the_disable_capability() {
    use sha2::{Digest, Sha256};
    // The policy reads only the runtime's exact captured manifest and patch
    // metadata; no game, account, prefix, service or network is involved.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = [
        "files/lib/wine/x86_64-windows/xgameruntime.dll", "files/lib/wine/i386-windows/xgameruntime.dll",
        "files/lib/wine/x86_64-unix/ntdll.so", "files/lib/wine/i386-unix/ntdll.so",
    ];
    let patch = "XODUS_NEXUS_PATCH.json";
    let runtime = |features: &[&str]| {
        let body = serde_json::to_vec(&json!({"features":features})).unwrap();
        fs::write(root.join(patch), &body).unwrap();
        let mut files = serde_json::Map::new();
        files.insert(patch.into(), json!(format!("{:x}", Sha256::digest(&body))));
        for path in paths {
            let name = root.join(path);
            fs::create_dir_all(name.parent().unwrap()).unwrap();
            fs::write(name, b"inert runtime DLL").unwrap();
            files.insert(path.into(), json!(format!("{:x}", Sha256::digest(b"inert runtime DLL"))));
        }
        let manifest = serde_json::to_vec(&json!({"files":files})).unwrap();
        fs::write(root.join("nexus-family.json"), &manifest).unwrap();
        crate::core_runtime::Resolved {
            family: "nexus".into(), root: root.clone(), wine: root.join("inert"),
            source_commit: "fixture".into(), build_id: Some("fixture".into()),
            manifest_sha256: format!("{:x}", Sha256::digest(manifest)),
            prefix_schema: Some(1), legacy: false,
        }
    };
    let enabled = json!({"id":"one"});
    let disabled = json!({"id":"one","cloudSavesDisabled":true});
    let old = runtime(&["cloud-saves-pr28", "xodus-tcp-bridge-v1", "xgame-invitations-v1"]);
    // Default stays enabled, so a game without the preference launches unchanged.
    assert!(!cloud_save_policy(&enabled, &old).unwrap());
    // An explicit disable on a runtime that cannot honour it is refused, never
    // silently ignored while cloud keeps syncing.
    let refused = cloud_save_policy(&disabled, &old).unwrap_err();
    assert_eq!(refused.to_string(), "Cloud saves cannot be disabled safely by this runtime. Turn the setting off for this game, or update the runtime to a build that supports disabling cloud saves.");
    assert_ne!(refused.kind(), io::ErrorKind::Interrupted);
    // Only a declared capability, verified against the exact DLLs, enables it.
    let capable = runtime(&["cloud-saves-pr28", "xodus-tcp-bridge-v1", "cloud-save-disable-v1"]);
    assert!(cloud_save_policy(&disabled, &capable).unwrap());
    assert!(!cloud_save_policy(&enabled, &capable).unwrap());
    // Replacing the bytes without re-signing the manifest must degrade the
    // claimed capability instead of trusting the stale hashes.
    fs::write(root.join(paths[0]), b"replaced dll").unwrap();
    assert!(cloud_save_policy(&disabled, &capable).is_err());
    // Exact bytes restored, so the recorded hashes match again.
    fs::write(root.join(paths[0]), b"inert runtime DLL").unwrap();
    assert!(cloud_save_policy(&disabled, &capable).unwrap());
}

enum ExitProbe {
    Waiting { job: std::thread::JoinHandle<io::Result<bool>>, drain: std::sync::Arc<std::sync::atomic::AtomicBool> },
    Failed,
}
impl ExitProbe {
    fn is_finished(&self) -> bool {
        match self { Self::Waiting { job, .. } => job.is_finished(), Self::Failed => true }
    }
    fn drain(self) {
        if let Self::Waiting { job, drain } = self {
            drain.store(true, std::sync::atomic::Ordering::Release);
            let _ = job.join();
        }
    }
}

pub(crate) struct Session {
    pub id: String,
    child: Scope,
    stop_writer: Option<Scope>,
    guide_process: Option<crate::guide_process::GuideProcess>,
    runtime: Runtime,
    compat: PathBuf,
    runner_exe: File,
    _runner_dir: tempfile::TempDir,
    _lease: File,
    transfer_scope: Option<(String,crate::core_install::PlayPaths)>,
    _prefix: Option<crate::core_proton::Prepared>,
    _runtime_lease: Option<File>,
    _steamrt: Option<File>,
    next_exit_check: Instant,
    exit_probe: Option<ExitProbe>,
    settled: bool,
    cloud: Option<crate::core_game_service::GameService>,
    cloud_session: bool,
    display_inhibit: Option<crate::platform::inhibit::GameDisplay>,
    diagnostics: crate::core_cloud_diagnostics::Log,
    finalizing: bool,
    last_log_scan: Instant,
    pub request_id: Option<String>,
    language_warnings: Vec<&'static str>,
    invitation: Option<(InviteOwner, InviteBridge)>,
    achievements: Option<(u32, InviteOwner)>,
    invite_unavailable: &'static str,
    offline:bool,
}

pub(crate) enum InviteOutcomeState {
    Waiting,
    Finished(InviteOutcome),
    Closed,
}

pub(crate) fn matches_launch_row(lease: &File, owner: u32, game: &Value, row: &Value) -> bool {
    if row == game {
        return true;
    }
    // A single-game projection does not enumerate separate content, so it
    // cannot offer removal. Check the original receipt epoch independently
    // without adding deletion authority to that projection.
    if row["id"] != game["id"] || game["origin"] == "import" || row.get("removalIdentity").is_some() {
        return false;
    }
    let (Some(id), Some(epoch)) = (game["id"].as_str(), game["removalIdentity"].as_str()) else {
        return false;
    };
    let mut expected = game.clone();
    expected.as_object_mut().unwrap().remove("removalIdentity");
    row == &expected && crate::core_install_state::receipt_version(lease, owner, id).is_ok_and(|v| v == epoch)
}

impl Session {
    pub(crate) fn start(
        runtime: &Runtime,
        profile: &Path,
        game: &Value,
        configured_market: &str,
    ) -> io::Result<Self> {
        Self::prepare(
            profile,
            game,
            &json!({"market":configured_market}),
            Some(runtime),
            None,
            crate::core_connectivity::LaunchNetwork::Unknown,
            &std::sync::atomic::AtomicBool::new(false),
            None,
            None,
            false,
            &Default::default(),
            Default::default(),
        )
    }
    pub(crate) fn prepare(
        profile: &Path,
        game: &Value,
        settings: &Value,
        override_runtime: Option<&Runtime>,
        steam_override: Option<crate::steam_context::Steam>,
        network:crate::core_connectivity::LaunchNetwork,
        cancel: &std::sync::atomic::AtomicBool,
        account_switch:Option<&crate::core_launch::AccountSwitch>,
        download:Option<crate::core_install::DownloadPlay>,
        confirm_battleye_install: bool,
        prerequisite_progress:&crate::core_vc_runtime::Progress,
        recent_invites: crate::core_game_invite::RecentAccepts,
    ) -> io::Result<Self> {
        let check = || {
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Game launch cancelled",
                ))
            } else {
                Ok(())
            }
        };
        check()?;
        preferences_ready(game)?;
        if override_runtime.is_none() && !SHARED_FINALIZATION_READY {
            return Err(invalid("Cloud synchronization and post-game finalization are not connected yet. Shared Play remains unavailable to protect existing saves."));
        }
        if override_runtime.is_some() && steam_override.is_some() {
            return Err(invalid(
                "The isolated runner does not accept a Steam handoff.",
            ));
        }
        if override_runtime.is_some() && game["locale"].as_str().is_some_and(|s| !s.is_empty()) {
            return Err(invalid(
                "The isolated runner does not accept per-game language overrides.",
            ));
        }
        if override_runtime.is_some()
            && (game["xboxControllerCompatibility"] == true
                || crate::game_tools::Options::parse(&game["launchTools"])?.nondefault())
        {
            return Err(invalid(
                "The isolated runner does not accept per-game launch tools.",
            ));
        }
        if override_runtime.is_some() && game["origin"] == "import" {
            return Err(invalid(
                "The isolated runtime cannot replace an imported game's original prefix",
            ));
        }
        let owner = fs::metadata("/proc/self")?.uid();
        let lease = if let Some(transfer)=download.as_ref() {
            if override_runtime.is_some() || network==crate::core_connectivity::LaunchNetwork::Offline
                || crate::core_entitlements::lease_owner(profile,&transfer.lease).ok()!=Some(owner) {
                return Err(invalid("Wait for the current download before starting this game"));
            }
            transfer.lease.try_clone()?
        } else {
            let lease=profile_directory(profile, owner)?;
            lease.try_lock().map_err(|_| invalid("Another operation owns this launcher profile"))?;
            lease
        };
        if lease.metadata()?.mode() & 0o077 != 0 {
            return Err(unavailable());
        }
        let fresh = crate::core::launch_view(profile,game["id"].as_str().ok_or_else(unavailable)?)?;
        if !fresh["games"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|g| matches_launch_row(&lease, owner, game, g)))
        {
            return Err(invalid(
                "The game changed before launch. Open its detail again.",
            ));
        }
        let verbose_logs = fresh["settings"]["verboseLogs"] == true || play_runner::verbose_override();
        let shader_limit = crate::shader_cache::Limit::parse(&fresh["settings"][crate::shader_cache::KEY]).unwrap_or_default();
        let offline=network==crate::core_connectivity::LaunchNetwork::Offline;
        let (id, path) = game_path(profile, game)?;
        let executable = game["executable"].as_str().ok_or_else(unavailable)?;
        let mut auth = status(profile)?;
        if download.as_ref().is_some_and(|transfer|!transfer.permits_account(&auth,game)) {
            return Err(invalid("This game uses a different Store account. Finish the download before switching accounts."));
        }
        if let Some(switch)=account_switch.filter(|_|override_runtime.is_none()&&download.is_none()) {
            if let Some(mut update)=crate::core_saved_accounts::select_for_launch(profile,&lease,game,&auth,||switch.authorize(check),check)? {
                let issue=update.issue.take();
                if let Some(observed)=&update.auth {auth=observed.clone();}
                switch.observed(update);
                if let Some(issue)=issue {return Err(issue);}
            }
        }
        if offline && !crate::core_offline_cache::Cache::under_lease(profile,&lease)?.has_generation()? {
            return Err(crate::core_offline_launch::missing_lease());
        }
        if override_runtime.is_none() && download.is_none() {
            let store=crate::core_offline_status::owner(&auth);
            if store.is_some() || auth["stored"]==false {
                crate::core_offline_cache::Cache::under_lease(profile,&lease)?.observe_account(store)?;
            }
        }
        if auth["stored"] != true {
            return Err(invalid("Sign in through Settings before playing"));
        }
        let market = effective_market(settings["market"].as_str().unwrap_or("neutral"))
            .ok_or_else(|| invalid("Choose a Store market before playing"))?;
        let backend = cli(owner)?;
        check()?;
        let runner_dir;
        let access;
        let mut language_warnings = Vec::new();
        let mut battleye_notice = None;
        let mut invite_title = None;
        let mut achievement_title = None;
        let mut invite_unavailable = if offline {"offline"} else {"unsupported-runtime"};
        let runtime_lease;
        let mut transfer_paths=Vec::new();
        let mut transfer_possible=!offline && override_runtime.is_none();
        let mut imported_content=None;
        let mut native_content=None;
        let mut extended_content = false;
        // Resolved once from the preference and the captured runtime. The
        // account service is independent of the runtime's save provider mode.
        let mut cloud_saves_disabled = false;
        crate::core_vc_runtime::phase(prerequisite_progress, crate::steamrt::PHASE);
        let steamrt = crate::steamrt::acquire(cancel, offline, None)?;
        crate::core_vc_runtime::phase(prerequisite_progress, "");
        let (runtime, compat, prepared) = if let Some(runtime) = override_runtime {
            runtime.verify()?;
            // The isolated runner starts no cloud service at all, so the
            // preference is already honoured; a dishonest toggle is refused.
            if crate::core_game_settings::cloud_saves_disabled(game) {
                return Err(invalid(
                    "Cloud saves cannot be disabled safely for the isolated runner session. Turn the setting off for this game.",
                ));
            }
            access=crate::core_offline_launch::Access::default();
            runner_dir=crate::play_context::create_runner_directory(profile)?;
            let compat = profile.join(format!("play-{id}"));
            ensure_private(&compat, owner)?;
            ensure_private(&compat.join("home"), owner)?;
            let isolated=crate::core::directory(&compat)?;
            isolated.try_lock().map_err(|_|invalid("This game prefix is already in use by another launcher session"))?;
            if compat.join("pfx").try_exists()? {
                let mut probe=Command::new("/proc/self/exe");
                probe.arg0(play_runner::ENTRY).env_clear().arg("--nexus-wait-prefix")
                    .envs(runtime.display.iter().map(|(k,v)|(*k,v))).process_group(0)
                    .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                bind(&mut probe,runtime,&compat);
                if !matches!(Self::run_server_command(probe,true,Instant::now()+crate::steamrt::probe_timeout(true),None),Ok(true)) {
                    return Err(invalid(crate::steamrt::START_FAILED));
                }
            }
            runtime_lease=Some(isolated);
            (runtime.clone(), compat, None)
        } else {
            let root = crate::core_runtime::root_for_game(&fresh,game)?;
            runtime_lease=crate::core_runtime_import::hold_runtime(&root)?;
            let data_root = crate::core_game_settings::prefix_root(game, &root)?;
            let original = crate::core_runtime::capture_installed(&root, Some(&data_root), game)?;
            let title_prefix = crate::core_proton::launch_title_prefix(profile,&original,game,&fresh)?;
            let context = title_prefix.as_ref().unwrap_or(&original);
            // Fail before any prefix preparation: an unavailable disable must
            // never change the prefix or start a half-configured session.
            cloud_saves_disabled = cloud_save_policy(game, &context.runtime)?;
            extended_content = context.runtime.supports_content_roots_v2();
            transfer_paths.extend([path.clone(),context.paths.compatibility.clone(),context.paths.legacy_wine.clone(),root.clone()]);
            if let Some(transfer)=download.as_ref() {
                if title_prefix.is_some() {
                    transfer.check_paths(&[&data_root.join("compatdata"), &profile.join("launcher-state.json")])?;
                }
                if game["origin"]=="import" {
                    // Capture once. If optional discovery failed (or found
                    // nothing), Play will not consume the DLC location.
                    let content=crate::core_legacy_content::plan(game, extended_content);
                    transfer_paths.extend(content.as_ref().ok().and_then(|content|content.protected_bucket.clone()));
                    imported_content=Some(content);
                } else {
                    native_content=Some(native_launch_content(profile, &lease, owner, id, extended_content,
                        &mut transfer_paths, &mut language_warnings)?);
                }
                transfer.check_paths(&transfer_paths.iter().map(PathBuf::as_path).collect::<Vec<_>>())?;
            }
            check()?;
            let vc_required=crate::core_vc_runtime::automatic_prerequisite(&path,&original,download.is_some())?;
            let elytra=crate::core_elytra::for_play(&path,context,download.is_some())?;
            access=if download.is_some() {crate::core_offline_launch::Access::default()}else{
                let identity=network!=crate::core_connectivity::LaunchNetwork::Unknown && context.runtime.supports_offline_identity();
                crate::core_offline_launch::Access::prepare(network,identity,&auth,profile,&lease,&backend,cancel)?
            };
            check()?;
            runner_dir=crate::play_context::create_runner_directory(profile)?;
            let home = game["importedRuntimeContext"]["home"]
                .as_str()
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                .ok_or_else(|| invalid("The desktop HOME directory is unavailable"))?;
            crate::play_context::validate_home(&home)?;
            let display: Vec<_> = KEYS
                .into_iter()
                .filter_map(|key| {
                    std::env::var_os(key)
                        .filter(|v| !v.is_empty() && v.len() <= 4096)
                        .map(|v| (key, v))
                })
                .collect();
            if !display
                .iter()
                .any(|(k, _)| matches!(*k, "DISPLAY" | "WAYLAND_DISPLAY"))
            {
                return Err(invalid("The desktop display is unavailable"));
            }
            let mut steam = match steam_override {
                Some(steam) => Some(steam),
                None => crate::steam_context::Steam::current()?,
            };
            let overlay = steam
                .as_ref()
                .is_some_and(|s| !s.overlay_libraries(&home).is_empty());
            let mut options = crate::game_tools::Options::parse(&game["launchTools"])?;
            let nested_gamescope = options.nested_gamescope();
            language_warnings.extend(options.apply_xbox_compatibility(game, || context.runtime.supports_xinput_steam_xbox()));
            let mut tools = options.capture_with_controller_defaults(&path, overlay, settings)?;
            battleye_notice = crate::core_battleye::configure(
                &mut tools, &path, executable, owner,
                crate::core_battleye::Install {
                    confirmed: confirm_battleye_install, offline, borrowed_download: download.is_some(),
                    cancel, progress: prerequisite_progress,
                },
                crate::app_paths::instance_data_directory,
                &[&context.paths.compatibility, &context.paths.legacy_wine, &context.runtime.root],
            )?;
            check()?;
            let locale =
                crate::game_locale::Captured::capture(game["locale"].as_str().unwrap_or(""))?;
            // The first prefix helper can create the persistent Wine service.
            // Use one operation identity from bootstrap through the actual game.
            let mut helper_display=display.clone();
            let mut guide_session = controller_guide_session(profile, &context.runtime, steam.is_some(), nested_gamescope, &tools);
            if guide_session.is_some() && crate::deck_guide::kde_steam() {
                if let Some(context) = steam.as_mut() {
                    if !context.reserve_kde_guide(&mut tools) { guide_session = None; }
                }
            }
            if let Some((id, keys)) = &guide_session {
                helper_display.extend(keys.iter().map(|&key| (key, OsString::from(id))));
            }
            let mut prefix_display = helper_display.clone();
            prefix_display.extend(
                locale
                    .inherited_environment()
                    .into_iter()
                    .map(|(key, value)| (key, OsString::from(value))),
            );
            // Keep Proton's real failure in the per-game diagnostics, not a
            // distribution-specific prescription in the launch error.
            use std::os::unix::fs::OpenOptionsExt;
            let bootstrap_path = runner_dir.path().join("prefix-bootstrap.log");
            let bootstrap_log = fs::OpenOptions::new().write(true).create_new(true)
                .mode(0o600).open(&bootstrap_path)?;
            if let Some(proposed) = title_prefix.as_ref() {
                check()?;
                crate::core_proton::reserve_title_prefix(profile, &lease, game, &original, proposed)?;
            }
            let retain_prefix = |error: &io::Error| {
                if error.kind() != io::ErrorKind::Interrupted
                    && crate::core_game_diagnostic_history::keep(&lease, id, &bootstrap_path).is_err() {
                    eprintln!("[nexus] The Proton prefix diagnostic log could not be retained");
                }
            };
            let prepared = crate::core_proton::prepare(context, &home, &prefix_display, cancel, Some(bootstrap_log.try_clone()?))
                .inspect_err(retain_prefix).map_err(|error|crate::core_diagnostics::failure::Stage::Prefix.wrap(error))?;
            check()?;
            let mut plan = crate::play_context::Shared::capture(
                &context.runtime.root,
                &context.paths.compatibility,
                &home,
                prepared.host_libraries,
                prepared.wine_overrides.clone(),
            )?;
            plan.writer_lease=Some(prepared._prefix_lease.clone());
            plan.prefix_log=Some(std::sync::Arc::new(bootstrap_log));
            crate::core_vc_runtime::automatic_after_prepare(vc_required,context,&plan,&helper_display,offline,download.is_some(),cancel,prerequisite_progress).inspect_err(retain_prefix)?;
            check()?;
            crate::core_elytra::after_prepare(elytra,&plan,runner_dir.path(),&helper_display,download.is_some(),cancel,prerequisite_progress).inspect_err(retain_prefix)?;
            check()?;
            plan.guide_session = guide_session.map(|(id, _)| id);
            plan.steam = steam;
            plan.tools = Some(tools);
            language_warnings.extend(crate::game_locale::sync_prefix(
                &plan, &locale, &helper_display, cancel,
            ).inspect_err(retain_prefix)?);
            plan.prefix_log=None;
            check()?;
            let title = match crate::game_locale::title_id(&path) {
                Ok(title) => title,
                Err(_) => {
                    language_warnings.push("The installed title identity could not be read; no Unreal language pin was changed.");
                    None
                }
            };
            let xbox_title=title.as_deref().and_then(|s|u32::from_str_radix(s,16).ok()).filter(|id|*id!=0);
            if access.online_services() && !offline {achievement_title=xbox_title;}
            if access.online_services() && context.runtime.supports_game_invites() {
                invite_unavailable="missing-title";
                invite_title=xbox_title;
            }
            language_warnings.extend(crate::game_locale::sync_unreal(
                &plan.compat.join("pfx"),
                &path,
                title.as_deref(),
                locale.requested.as_deref(),
                Some(cancel),
            ));
            check()?;
            plan.locale = Some(locale);
            plan.verbose_logs = verbose_logs;
            plan.shader_limit = shader_limit;
            let file = runner_dir.path().join("session.json");
            plan.write(&file)?;
            (
                Runtime {
                    path: context.runtime.root.clone(),
                    display,
                    shared: Some((plan, file)),
                },
                context.paths.compatibility.clone(),
                Some(prepared),
            )
        };
        check()?;
        sdk_scratch(&lease, owner, Scratch::Prepare)?;
        let runner_exe = File::open("/proc/self/exe")?;
        let runner = runner_dir.path().join(play_runner::ENTRY);
        use std::os::fd::AsRawFd;
        symlink(
            format!("/proc/{}/fd/{}", std::process::id(), runner_exe.as_raw_fd()),
            &runner,
        )?;
        use std::os::unix::fs::OpenOptionsExt;
        let log = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(runner_dir.path().join("sdk.log"))?;
        {
            use std::io::Write;
            let mut output = &log;
            writeln!(output, "[Nexus] Verbose game logs: {}", if verbose_logs { "on" } else { "off" })?;
            if let Some(notice) = battleye_notice {
                writeln!(output, "[Nexus] {notice}")?;
            }
            for warning in &language_warnings {
                writeln!(output, "[Nexus] {warning}")?;
            }
        }
        // Keep the bridge for sign-in and other online services. Opting out
        // only changes the save providers in the captured runtime.
        let cloud = if access.online_services()
            && prepared.as_ref().is_some_and(|p| p.cloud_enabled)
        {
            Some(crate::core_game_service::GameService::start(
                profile,
                runner_dir.path(),
                cancel,
                &log,
            ).map_err(|e|crate::core_diagnostics::failure::Stage::ServiceStart.wrap(e))?)
        } else {
            None
        };
        let mut diagnostics =
            crate::core_cloud_diagnostics::Log::new(File::open(runner_dir.path().join("sdk.log"))?);
        if cloud_saves_disabled || offline {diagnostics.diagnostics.disable();}
        if access.online_services() && runtime.shared.is_some() && cloud.is_none() && !cloud_saves_disabled
        {
            diagnostics.diagnostics.unavailable();
        }
        let mut command = portable_command(profile, &backend);
        command
            .envs(runtime.display.iter().map(|(key, value)| (*key, value)))
            .env("PATH", "/dev/null")
            .current_dir(&path)
            .stdout(Stdio::from(log.try_clone()?));
        bind(&mut command, &runtime, &compat);
        if runtime.shared.is_none() {
            if verbose_logs { command.env(play_runner::ISOLATED_VERBOSE_ENV, "1"); }
            command.env(crate::shader_cache::ISOLATED_ENV, shader_limit.gib().to_string());
        }
        if let Some(cloud) = &cloud {
            cloud.environment(&mut command)?;
        }

        // Content roots describe validated files. Product hints also include
        // catalog-related license-only DLC, which has no directory to enumerate.
        // Neither the files nor public metadata grant a license.
        let (roots, mut related_products) = if game["origin"] == "import" {
            match imported_content.unwrap_or_else(||crate::core_legacy_content::plan(game, extended_content)) {
                Ok(content)=>content.launch(&mut transfer_paths, &mut language_warnings),
                Err(_)=>{
                    transfer_possible=false;
                    language_warnings.push("Original managed DLC discovery is unavailable. The base game can continue, but some installed content may not appear.");
                    (Vec::new(),Vec::new())
                },
            }
        } else {
            match native_content {
                Some(content)=>content,
                None=>native_launch_content(profile, &lease, owner, id, extended_content, &mut transfer_paths, &mut language_warnings)?,
            }
        };
        if !roots.is_empty() {
            let value = roots.join(";");
            // Legacy helpers truncate at 64 or decline long UTF-8 lists. The
            // SDK can still mount via licensed private copies; never truncate
            // the game's roots just because projection is optional.
            if (roots.len() > 64 || value.len() > 32768) && !extended_projection(&backend) {
                language_warnings.push("This backend may need extra disk space for private copies of add-ons.");
            }
            command.env("XODUS_CONTENT_ROOTS", value);
        }
        command.env("NEXUS_STORE_MARKET", &market);
        if !offline {
            if let Some(base) = game["storeId"].as_str() {
                let account = auth["username"].as_str().unwrap_or_default();
                let hints = crate::core_content_catalog::launch_license_hints(profile, account, base, &market, cancel);
                if !hints.is_empty() {
                    let metadata = crate::core::directory(&path).and_then(|dir|
                        crate::core_content_files::base_metadata(&dir, owner, base)).ok();
                    merge_license_hints(&mut related_products, hints, metadata.as_ref());
                }
            }
        }
        if !related_products.is_empty() {
            command.env("NEXUS_RELATED_PRODUCT_IDS", related_products.join(","));
        }
        command.arg("run").arg(&path).arg(&runner).args([
            "--exe",
            executable,
            "--materialize-chain",
            "--market",
            &market,
        ]);
        check()?;
        game_path(profile, game)?;
        transfer_paths.extend([compat.clone(),runtime.path.clone(),runner_dir.path().to_path_buf()]);
        if let Some(transfer)=download.as_ref() {
            if !transfer.permits_account(&status(profile)?,game) {return Err(invalid("The Store account changed before launch"));}
            transfer.check_paths(&transfer_paths.iter().map(PathBuf::as_path).collect::<Vec<_>>())?;
        }
        access.recheck(profile,&lease)?;
        access.apply(&mut command);
        if cloud_saves_disabled {
            // Last write wins over any inherited or service-provided value.
            // The runtime's save provider reads it in-process, so it reaches
            // both the legacy and the files provider through the runner.
            command.env(SAVE_SYNC_ENV, "none");
        }
        let invitation = invite_title.and_then(|title| {
            let Some(owner) = InviteOwner::from_auth(&auth) else {
                invite_unavailable = "account-changed";
                return None;
            };
            invite_unavailable = "bridge-unavailable";
            let bridge = InviteBridge::start_with_recent(title, log.try_clone().ok(), recent_invites).ok()?;
            bridge.environment(&mut command);
            Some((owner, bridge))
        });
        {
            use std::io::Write;
            let mut output = &log;
            if let Some(title) = invite_title.filter(|_| invitation.is_some()) {
                let _ = writeln!(output, "[nexus-presence] Waiting for signed proof for title {title}.");
            } else {
                let _ = writeln!(output, "[nexus-presence] Unavailable: {invite_unavailable}.");
            }
        }
        check()?;
        // A missing/unverifiable footprint must not prevent ordinary Play,
        // but must disable lending this session to a new payload writer.
        let transfer_scope=auth["username"].as_str().filter(|_|transfer_possible).and_then(|account| {
            transfer_paths.sort();transfer_paths.dedup();
            crate::core_install::PlayPaths::capture(transfer_paths).ok().map(|paths|(account.to_owned(),paths))
        });
        let child = Scope::spawn(&command,Stdio::from(log.try_clone()?),Stdio::from(log),None)
            .map_err(|e|crate::core_diagnostics::failure::Stage::RunnerSpawn.wrap(e))?;
        let guide_process = child.main_pid.and_then(crate::guide_process::GuideProcess::capture);
        Ok(Self {
            id: id.into(),
            child, stop_writer:None,
            guide_process,
            runtime,
            compat,
            runner_exe,
            _runner_dir: runner_dir,
            _lease: lease,
            transfer_scope,
            _prefix: prepared,
            _runtime_lease: runtime_lease,
            _steamrt: Some(steamrt),
            next_exit_check: Instant::now(),
            exit_probe: None,
            settled: false,
            cloud_session: cloud.is_some() && !cloud_saves_disabled,
            cloud,
            display_inhibit:None,
            diagnostics,
            finalizing: false,
            last_log_scan: Instant::now(),
            request_id: None,
            language_warnings,
            invitation,
            achievements: achievement_title.zip(InviteOwner::from_auth(&auth)),
            invite_unavailable,
            offline,
        })
    }

    pub(crate) fn inhibit_display(&mut self) {
        self.inhibit_display_with(crate::platform::inhibit::GameDisplay::start);
    }
    fn inhibit_display_with(&mut self,start:impl FnOnce()->Option<crate::platform::inhibit::GameDisplay>) {
        // Setup, failed launch, cancelled admission and an already exited SDK
        // child can never acquire a display lease.
        if self.display_inhibit.is_none() && !self.finalizing && !self.settled && matches!(self.child.try_wait(),Ok(None)) {
            self.display_inhibit=start();
        }
    }
    pub(crate) fn record_played(&self) -> io::Result<String> {
        crate::core_game_settings::record_played(&self._lease, &self.id)
    }
    pub(crate) fn language_warning(&self) -> Option<&'static str> {
        self.language_warnings.first().copied()
    }
    pub(crate) fn warning(&self) -> Option<&'static str> {
        self.diagnostics.diagnostics.message()
    }
    pub(crate) fn operation_id(&self) -> Option<&str> {
        self._runner_dir.path().file_name().and_then(|s| s.to_str())
    }
    /// Bind achievement lookups to the title and player captured by Play,
    /// never to a catalog search, client-supplied title, or stopped session.
    pub(crate) fn achievement_title(&mut self,operation:&str,game:&str,auth:&Value)->Option<u32> {
        if self.operation_id()!=Some(operation) || self.id!=game || !self.can_show_achievements()
            || !matches!(self.child.try_wait(),Ok(None)) {return None;}
        self.achievements.as_ref().filter(|(_,owner)|owner.current(auth)).map(|(title,_)|*title)
    }
    fn can_show_achievements(&self)->bool {
        !self.finalizing && !self.settled && !self.offline && self.guide_process.is_some() && self.achievements.is_some()
    }
    fn invite_state(&self) -> &'static str {
        self.invitation
            .as_ref()
            .map_or(self.invite_unavailable, |(_, bridge)| bridge.view())
    }
    pub(crate) fn check_invite_owner(&mut self, auth: &Value) {
        if self
            .invitation
            .as_ref()
            .is_some_and(|(owner, _)| !owner.current(auth))
        {
            self.invite_unavailable = "account-changed";
            self.invitation.take();
        }
    }
    pub(crate) fn invite_identity_query(&self) -> Option<(&str, &str)> {
        let operation = self.operation_id()?;
        let (owner, bridge) = self.invitation.as_ref()?;
        bridge
            .query_identity()
            .then_some((operation, owner.player.as_str()))
    }
    pub(crate) fn invite_inbox_query(&self) -> Option<(&str, &str)> {
        if self.finalizing || self.settled { return None; }
        let operation = self.operation_id()?;
        let (owner, bridge) = self.invitation.as_ref()?;
        bridge.query_inbox().then_some((operation, owner.player.as_str()))
    }
    pub(crate) fn apply_invite_inbox(&self, operation: &str, player: &str, raw: Option<&Value>, auth: &Value) {
        if self.operation_id() != Some(operation) || self.finalizing || self.settled { return; }
        if let Some((_, bridge)) = self.invitation.as_ref().filter(|(owner, _)| owner.player == player && owner.current(auth)) {
            bridge.apply_inbox(raw, player);
        }
    }
    pub(crate) fn apply_invite_identity(
        &self,
        operation: &str,
        player: &str,
        xuid: Option<&str>,
        auth: &Value,
    ) {
        if self.operation_id() != Some(operation) {
            return;
        }
        if let Some((owner, bridge)) = self
            .invitation
            .as_ref()
            .filter(|(owner, _)| owner.player == player && owner.current(auth))
        {
            bridge.identity(xuid);
        }
    }
    pub(crate) fn transfer_lease(&self,auth:&Value)->Option<crate::core_install::PlayTransfer> {
        let (account,protected)=self.transfer_scope.as_ref()?;
        if self.finalizing || self.settled || auth["running"]==true || auth["stored"]!=true
            || auth["username"].as_str()!=Some(account.as_str()) {return None;}
        Some(crate::core_install::PlayTransfer{lease:self._lease.try_clone().ok()?,account:account.clone(),
            protected:protected.clone()})
    }
    pub(crate) fn send_game_invite(&mut self, operation: &str, player: &str, peer: &str, auth: &Value) -> io::Result<()> {
        self.owned_invitation(operation, player, auth)?.queue(peer)
    }
    pub(crate) fn accept_game_invite(&mut self, operation: &str, player: &str, invitation: &str, auth: &Value) -> io::Result<()> {
        self.owned_invitation(operation, player, auth)?.accept(invitation)
    }
    pub(crate) fn finish_players(&mut self, operation:&str, player:&str, id:&str, selection:Option<&str>, auth:&Value)->io::Result<()> {
        self.owned_invitation(operation,player,auth)?.finish_players(id,selection)
    }
    pub(crate) fn game_invite_picker_action(&mut self, operation:&str, player:&str, invitation:&str, recipient:Option<&str>, auth:&Value)->io::Result<()> {
        self.owned_invitation(operation,player,auth)?.picker_action(invitation,recipient)
    }
    fn owned_invitation(&mut self, operation: &str, player: &str, auth: &Value) -> io::Result<&InviteBridge> {
        self.check_invite_owner(auth);
        if self.operation_id() != Some(operation)
            || self.finalizing
            || self.child.try_wait()?.is_some()
        {
            return Err(invalid("This game session is no longer running."));
        }
        self.invitation
            .as_ref()
            .filter(|(owner, _)| owner.player == player)
            .map(|(_, bridge)| bridge)
            .ok_or_else(|| invalid("The active game is not ready for an invitation."))
    }
    pub(crate) fn game_invite_outcome(&self) -> InviteOutcomeState {
        self.invitation
            .as_ref()
            .map_or(InviteOutcomeState::Closed, |(_, bridge)| {
                bridge
                    .outcome()
                    .map_or(InviteOutcomeState::Waiting, InviteOutcomeState::Finished)
            })
    }
    fn close_invitations(&mut self) {
        self.invite_unavailable = "closed";
        self.invitation.take();
    }
    pub(crate) fn projection(&self) -> Value {
        let (live, previews) = self.invitation.as_ref().map(|(_, bridge)| bridge.invite_views()).unwrap_or_default();
        let deck = self.runtime.shared.as_ref().and_then(|(plan,_)| plan.guide_session.as_deref());
        let guide_steam_input = deck.is_some() && self.runtime.shared.as_ref().is_some_and(|(plan,_)| {
            plan.tools.as_ref().is_some_and(|tools| crate::deck_guide::session_keys(plan.steam.is_some(), tools)
                .contains(&crate::deck_guide::SESSION))
        });
        json!({"guideSteamInput":guide_steam_input,"guideSession":deck,"id":self.operation_id(),"requestId":self.request_id,"steamGameId":self.runtime.shared.as_ref().and_then(|(plan,_)|plan.steam.as_ref().map(|steam|steam.game_id())),"gameId":self.id,"kind":"launch","guideProcess":self.guide_process.filter(|_|!self.finalizing&&!self.settled).map(crate::guide_process::GuideProcess::value),"status":if self.finalizing{"finalizing"}else{"running"},"phase":if self.finalizing {if self.offline {"Finishing the offline game session..."} else {"Finishing the game session and cloud service..."}}
            else if self.evidence_lost() {crate::steamrt::LOST}
            else if matches!(self.exit_probe, Some(ExitProbe::Failed)) {crate::steamrt::WAIT_FAILED}
            else if self.offline {"Running with offline license checks."} else {"Game session is active."},"offline":self.offline,"achievementNotices":self.can_show_achievements(),"runtimeRoot":self.runtime.path,"compatibilityDataPath":self.compat,"cloudSaveWarning":self.warning(),"cloudSaveWarningKind":self.diagnostics.diagnostics.status(),"cloudSaveReason":self.diagnostics.diagnostics.reason(),"cloudSaveErrorCode":self.diagnostics.diagnostics.error_code(),"cloudSession":self.cloud_session,"languageWarning":self.language_warning(),"inviteState":self.invite_state(),"inviteInboxTitle":self.invitation.as_ref().and_then(|(_,bridge)|bridge.inbox_title()),"incomingInvites":live,"invitePreviews":previews,"invitePickerRequests":self.invitation.as_ref().map_or_else(Vec::new,|(_,bridge)|bridge.picker_requests())})
    }
    pub(crate) fn terminal_projection(&self, exit: ExitStatus) -> Value {
        let mut terminal = self.projection();
        terminal["status"] = if exit.success() { "complete" } else { "failed" }.into();
        let warning = self.warning().is_some();
        if exit.success() {
            terminal["phase"] = if warning { "Cloud saves need attention." } else { "The game session has finished." }.into();
        } else {
            let guidance = if let Some(failure) = self.diagnostics.license.failure() {
                failure.to_string()
            } else if self.diagnostics.diagnostics.preparation_failed {
                "Cloud save preparation failed before the game started. Local files were kept.".to_owned()
            } else if warning {
                "Cloud saves need attention.".to_owned()
            } else {
                "The game session ended with an error.".to_owned()
            };
            terminal["phase"] = guidance.clone().into();
            terminal["error"] = guidance.into();
        }
        terminal["diagnosticsPath"] = if exit.success() && self.warning().is_none() { Value::Null } else { json!(self.log_path()) };
        terminal
    }
    pub(crate) fn log_path(&self) -> PathBuf {
        self._runner_dir.path().join("sdk.log")
    }
    fn server_command(&self, wait: bool) -> io::Result<Command> {
        let mut command = if let Some((plan, _)) = &self.runtime.shared {
            let mut command = crate::steamrt::helper(plan.root.join("files/bin/wineserver"))?;
            command.env_clear().envs(self.runtime.display.iter().map(|(k, v)| (*k, v)))
                .arg(if wait { "-w" } else { "-k" });
            plan.environment(&mut command)?;
            crate::steamrt::environment(&mut command, &plan.root, &plan.compat, false)?;
            command
        } else {
            let mut command = Command::new(crate::core::beneath(&self.runner_exe));
            command.arg0(play_runner::ENTRY).env_clear().arg(if wait {
                "--nexus-wait-prefix"
            } else {
                "--nexus-stop-prefix"
            });
            bind(&mut command, &self.runtime, &self.compat);
            command.envs(self.runtime.display.iter().map(|(k, v)| (*k, v)));
            command
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        Ok(command)
    }
    fn stop_drained(&mut self) -> io::Result<bool> {
        if let Some(writer)=self.stop_writer.as_mut() {
            if writer.try_wait()?.is_none() { return Ok(false); }
            self.stop_writer=None;
        }
        Ok(true)
    }
    fn evidence_lost(&self)->bool {
        self.child.unconfirmed() || self.stop_writer.as_ref().is_some_and(Scope::unconfirmed)
    }
    fn idle_until(&self, deadline: Instant) -> io::Result<bool> {
        if !self.compat.join("pfx").try_exists()? {return Ok(!self.child.entered());}
        Self::run_server_command(self.server_command(true)?, true, deadline, None)
    }
    fn run_server_command(mut command: Command, wait: bool, deadline: Instant, drain: Option<&std::sync::atomic::AtomicBool>) -> io::Result<bool> {
        let mut end = deadline.min(Instant::now() + crate::steamrt::probe_timeout(wait));
        if Instant::now() >= end { return Ok(false); }
        let mut helper = command.spawn()?;
        loop {
            if let Some(status) = helper.try_wait()? {
                // -k can find an already idle prefix. Only a successful -w
                // proves idle; a failed invocation is not a busy server.
                if wait && !status.success() {
                    return Err(io::Error::other(format!("SteamRT prefix waiter exited with {status}")));
                }
                return Ok(status.success());
            }
            if drain.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
                end = end.min(Instant::now() + Duration::from_millis(250));
            }
            if Instant::now() >= end {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(helper.id() as i32),
                    nix::sys::signal::Signal::SIGTERM,
                );
                let _ = helper.kill();
                let _ = helper.wait();
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    // The session keeps the exact runner descriptors, prefix and cloud service
    // alive. Never detach this job or let a subsequent session consume it.
    fn prefix_exited(&mut self) -> io::Result<bool> {
        if let Some(job) = &self.exit_probe {
            if !job.is_finished() { return Ok(false); }
            if matches!(job, ExitProbe::Failed) { return Ok(false); }
            if let Some(ExitProbe::Waiting { job, .. }) = self.exit_probe.take() {
                return job.join().map_err(|_| unavailable())?;
            }
        }
        if Instant::now() < self.next_exit_check { return Ok(false); }
        self.next_exit_check = Instant::now() + Duration::from_millis(750);
        if !self.compat.join("pfx").try_exists()? {
            return if self.child.entered(){Err(invalid(crate::steamrt::WAIT_FAILED))}else{Ok(true)};
        }
        let command = self.server_command(true)?;
        let drain = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = drain.clone();
        let deadline = Instant::now() + crate::steamrt::probe_timeout(true);
        let job = std::thread::Builder::new().name("prefix-exit".into())
            .spawn(move || Self::run_server_command(command, true, deadline, Some(&flag)))?;
        self.exit_probe = Some(ExitProbe::Waiting { job, drain });
        Ok(false)
    }
    fn failed_wait(&mut self, error: io::Error) -> io::Error {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        self.exit_probe = Some(ExitProbe::Failed);
        self._runner_dir.disable_cleanup(true);
        if let Ok(mut log) = fs::OpenOptions::new().append(true).custom_flags(nix::libc::O_NOFOLLOW).open(self.log_path()) {
            let _ = writeln!(log, "[nexus] SteamRT prefix exit not confirmed: {error}");
        }
        invalid(if self.evidence_lost(){crate::steamrt::LOST}else{crate::steamrt::WAIT_FAILED})
    }
    fn begin_finalization(&mut self) {
        if self.finalizing {
            return;
        }
        self.finalizing = true;
        if let Some(display)=self.display_inhibit.as_mut() {display.release();}
        self.close_invitations();
        if self
            .cloud
            .as_mut()
            .is_some_and(|cloud| cloud.begin_finish().is_err())
        {
            self.diagnostics.diagnostics.cleanup_failed();
            self.cloud.take();
        }
    }
    pub(crate) fn poll(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.last_log_scan.elapsed() >= Duration::from_millis(250) {
            self.last_log_scan = Instant::now();
            if self.diagnostics.scan(false).is_err() {
                self.diagnostics.diagnostics.cleanup_failed();
            }
        }
        if matches!(self.exit_probe,Some(ExitProbe::Failed)) {return Ok(None);}
        match self.stop_drained() {
            Ok(false)=>return Ok(None), Err(e)=>{self.failed_wait(e);return Ok(None);}, _=>()
        }
        let status=match self.child.try_wait(){
            Ok(Some(s))=>s,Ok(None)=>return Ok(None),Err(e)=>{self.failed_wait(e);return Ok(None);}
        };
        if self.invitation.is_some() {
            self.close_invitations();
        }
        if !self.finalizing {
            match self.prefix_exited() {
                Ok(true) => (),
                Ok(false) => return Ok(None),
                Err(error) => { self.failed_wait(error); return Ok(None); }
            }
            self.begin_finalization();
            return Ok(None);
        }
        if let Some(cloud) = self.cloud.as_mut() {
            match cloud.poll_finish() {
                Ok(Some(clean)) => {
                    if !clean {
                        self.diagnostics.diagnostics.cleanup_failed();
                    }
                    self.cloud.take();
                }
                Ok(None) => return Ok(None),
                Err(_) => {
                    self.diagnostics.diagnostics.cleanup_failed();
                    self.cloud.take();
                }
            }
        }
        if self.diagnostics.finish().is_err() {
            self.diagnostics.license.clear();
            self.diagnostics.diagnostics.cleanup_failed();
        }
        if !self.settled {
            if crate::core_game_diagnostic_history::keep(&self._lease, &self.id, &self.log_path()).is_err() {
                eprintln!("[nexus] The latest game diagnostic log could not be retained");
            }
        }
        self.settled = true;
        if !status.success() || self.warning().is_some() {
            self._runner_dir.disable_cleanup(true);
        }
        Ok(Some(status))
    }
    fn await_finalization(&mut self) -> io::Result<ExitStatus> {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.poll()? {
                return Ok(status);
            }
            if Instant::now() >= end {
                return Err(invalid(
                    "Game cloud finalization is still finishing. Keep the launcher open.",
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    pub(crate) fn stop(&mut self) -> io::Result<ExitStatus> {
        // Explicit Stop, shutdown and Drop share this path. Drain the bounded
        // passive waiter before any -k, then verify and stop afresh as before.
        let deadline = Instant::now() + Duration::from_secs(7);
        if let Some(job) = self.exit_probe.take() { job.drain(); }
        if self.settled {
            return self.child.try_wait()?.ok_or_else(unavailable);
        }
        if self.finalizing {
            return self.await_finalization();
        }
        self.runtime.verify()?;
        self.close_invitations();
        if self.evidence_lost() {return Err(self.failed_wait(unavailable()));}
        if self.child.try_wait().map_err(|e|self.failed_wait(e))?.is_none() {
            if self.cloud_session {self.diagnostics.diagnostics.forced_stop();}
            self.child.stop();
        }
        // A delayed -k is itself a writer. Never let it reach the next session.
        if self.stop_writer.is_none() && self.compat.join("pfx").try_exists()? {
            let cmd=self.server_command(false).map_err(|e|self.failed_wait(e))?;
            let arg0=self.runtime.shared.is_none().then_some(play_runner::ENTRY);
            self.stop_writer=Some(Scope::spawn(&cmd,Stdio::null(),Stdio::null(),arg0).map_err(|e|self.failed_wait(e))?);
        }
        loop {
            if self.stop_drained().map_err(|e| self.failed_wait(e))?
                && self.child.try_wait().map_err(|e|self.failed_wait(e))?.is_some()
                && self.idle_until(deadline).map_err(|e|self.failed_wait(e))? {
                self.begin_finalization();
                return self.await_finalization();
            }
            if Instant::now() >= deadline {break;}
            std::thread::sleep(Duration::from_millis(40));
        }
        if let Some(writer)=&mut self.stop_writer {writer.stop();}
        Err(self.failed_wait(unavailable()))
    }

    // No GUI remains to retry Stop. Keep the existing safety invariant: never
    // drop the prefix lease or sync while Wine could still be writing. Retry
    // only the passive, bounded check, with backoff on infrastructure errors.
    pub(crate) fn drain_after_disconnect(&mut self) {
        while !self.settled {
            if self.evidence_lost() {
                if let Some(service)=self.cloud.take(){service.abort_without_sync();}
                self._runner_dir.disable_cleanup(true);
                break;
            }
            if matches!(self.exit_probe, Some(ExitProbe::Failed)) {
                std::thread::sleep(Duration::from_secs(5));
                self.exit_probe = None;
            }
            if !matches!(self.poll(), Ok(None)) { break; }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close_invitations();
        if !self.settled && self.stop().is_err() {
            // This owned path must remain in place if the game did not settle.
            self._runner_dir.disable_cleanup(true);
            // Losing the GUI/control pipe must not take an authenticated cloud
            // service away from a still-live owned Wine session.
            self.drain_after_disconnect();
        }
        if let Some(job) = self.exit_probe.take() { job.drain(); }
    }
}

fn extended_projection(backend: &File) -> bool {
    let mut probe = Command::new(crate::core::beneath(backend));
    probe.env_clear().current_dir("/").arg("--dlc-view-capability")
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    crate::core_account::read_bounded(&mut probe, 128, std::time::Duration::from_secs(2))
        .is_ok_and(|bytes| bytes == b"xpackage-content-roots-v2\n")
}

pub(crate) fn native_launch_content(profile: &Path, lease: &File, owner: u32, id: &str, extended: bool,
    protected: &mut Vec<PathBuf>, warnings: &mut Vec<&'static str>) -> io::Result<(Vec<String>, Vec<String>)> {
    Ok(crate::core_install_state::content_plan(profile, lease, owner, id, extended)?.launch(protected, warnings))
}

// XGR atomically merges 256 unique manifest + hint IDs, independently of
// physical root count. Reserve 128 manifest slots if metadata is unavailable.
fn merge_license_hints(products: &mut Vec<String>, hints: Vec<String>, metadata: Option<&Value>) {
    let declared = metadata.and_then(|m| m["related"].as_array());
    let mut seen = declared.into_iter().flatten().filter_map(Value::as_str)
        .map(str::to_owned).collect::<std::collections::BTreeSet<_>>();
    let limit = if declared.is_some() { 256 } else { 128 };
    let mut installed = std::collections::BTreeSet::new();
    products.retain(|id| installed.insert(id.clone()));
    seen.extend(installed);
    for id in hints {
        if seen.len() >= limit { break; }
        if seen.insert(id.clone()) { products.push(id); }
    }
}

#[test]
fn content_hints_use_the_manifest_budget_not_the_root_count() {
    let installed = (0..128).map(|i| format!("D{i:011}")).collect::<Vec<_>>();
    let hints = (0..129).map(|i| format!("H{i:011}")).collect::<Vec<_>>();
    let mut products = installed.clone();
    merge_license_hints(&mut products, hints.clone(), Some(&json!({"related":[]})));
    assert_eq!(products.len(), 256);
    assert_eq!(&products[128..], &hints[..128]);
    let mut products = installed.clone();
    merge_license_hints(&mut products, hints.clone(), Some(&json!({"related":installed})));
    assert_eq!(&products[..128], &installed);
    assert_eq!(&products[128..], &hints[..128]);
    let mut products = installed.clone();
    merge_license_hints(&mut products, hints, None);
    assert_eq!(products, installed);
}

pub(crate) fn game_path<'a>(profile: &Path, game: &'a Value) -> io::Result<(&'a str, PathBuf)> {
    let id = game["id"]
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 64
                && id
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
        })
        .ok_or_else(unavailable)?;
    if game["origin"] == "import" {
        let path = PathBuf::from(game["path"].as_str().ok_or_else(unavailable)?);
        let actual = crate::core_import::inspect(&path)?;
        if actual["installState"] != "ready" || !crate::core_import::same_launch_identity(game,&actual)
        {
            return Err(invalid("The imported game identity or executable changed. Reimport its directory before playing."));
        }
        return Ok((id, path));
    }
    // The stable game ID still keys the receipt and the Proton prefix. The
    // receipt binds it to the installed payload, whose basename can differ.
    let (path, stage) = crate::core_install_state::complete_folder(profile, id)?;
    match fs::symlink_metadata(crate::core::beneath(&stage).join(".nexus-update-incomplete-v1")) {
        Ok(_) => return Err(invalid("An update was interrupted. Resume it from Downloads before playing.")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let a = stage.metadata()?;
    let b = fs::metadata(&path)?;
    if (a.dev(), a.ino()) != (b.dev(), b.ino())
        || game["installState"] != "ready"
        || game["path"].as_str() != path.to_str()
    {
        return Err(unavailable());
    }
    Ok((id, path))
}

#[cfg(test)]
pub(crate) mod session_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    pub(crate) fn fixture_license_terminal(status:u8,lines:&str)->Value {
        let slot=tempfile::Builder::new().prefix("license-terminal-").tempdir_in(crate::core::profiles_root()).unwrap();
        let runner=tempfile::tempdir_in(slot.path()).unwrap();
        let log_path=runner.path().join("sdk.log");let log=File::create(&log_path).unwrap();
        let child=Command::new("/bin/sh").env_clear().stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(log))
            .args(["-c",r#"printf '%s' "$1" >&2; exit "$2""#,"inert-license-fixture",lines,&status.to_string()]).spawn().unwrap();
        let mut session=Session {
            id:"fixture".into(), child:child.into(),stop_writer:None, guide_process:None, runtime:Runtime{path:slot.path().join("no-runtime"),display:vec![],shared:None},
            compat:slot.path().join("no-prefix"),runner_exe:File::open("/proc/self/exe").unwrap(),
            _runner_dir:runner,_lease:File::open(slot.path()).unwrap(),transfer_scope:None,_prefix:None,_runtime_lease:None,_steamrt:None,next_exit_check:Instant::now(),
            settled:false,cloud:None,cloud_session:false,display_inhibit:None,diagnostics:crate::core_cloud_diagnostics::Log::new(File::open(&log_path).unwrap()),
            exit_probe:None,finalizing:false,last_log_scan:Instant::now(),request_id:Some("fixture-request".into()),language_warnings:vec![],
            invitation:None,achievements:None,invite_unavailable:"unsupported-runtime",offline:false,
        };
        let deadline=Instant::now()+Duration::from_secs(5);
        let exit=loop {
            if let Some(exit)=session.poll().unwrap(){break exit;}
            assert!(Instant::now()<deadline);
            std::thread::yield_now();
        };
        assert!(!session.compat.exists());
        session.terminal_projection(exit)
    }

    #[test]
    fn achievement_scope_only_accepts_the_owned_running_game_and_player() {
        let slot=tempfile::Builder::new().prefix("achievement-session-").tempdir_in(crate::core::profiles_root()).unwrap();
        let runner=tempfile::tempdir_in(slot.path()).unwrap();
        let log=File::create(runner.path().join("sdk.log")).unwrap();
        let child=Command::new("/bin/sh").env_clear().process_group(0).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
            .args(["-c","read line; exit 0"]).spawn().unwrap();
        let auth=json!({"stored":true,"username":"store-fixture","player":"player-fixture"});
        let guide_process=crate::guide_process::GuideProcess::capture(child.id());
        assert!(guide_process.is_some());
        let mut session=Session {
            id:"fixture".into(), child:child.into(),stop_writer:None, guide_process, runtime:Runtime{path:slot.path().join("no-runtime"),display:vec![],shared:None},
            compat:slot.path().join("no-prefix"),runner_exe:File::open("/proc/self/exe").unwrap(),
            _runner_dir:runner,_lease:File::open(slot.path()).unwrap(),transfer_scope:None,_prefix:None,_runtime_lease:None,_steamrt:None,next_exit_check:Instant::now(),
            settled:false,cloud:None,cloud_session:false,display_inhibit:None,diagnostics:crate::core_cloud_diagnostics::Log::new(log),
            exit_probe:None,finalizing:false,last_log_scan:Instant::now(),request_id:None,language_warnings:vec![],
            invitation:None,achievements:Some((42,InviteOwner::from_auth(&auth).unwrap())),invite_unavailable:"unsupported-runtime",offline:false,
        };
        let id=session.operation_id().unwrap().to_owned();
        assert_eq!(session.projection()["achievementNotices"],true);
        assert_eq!(session.achievement_title(&id,"fixture",&auth),Some(42));
        assert_eq!(session.achievement_title("stale","fixture",&auth),None);
        assert_eq!(session.achievement_title(&id,"other",&auth),None);
        let mut switched=auth.clone();switched["player"]="other-player".into();
        assert_eq!(session.achievement_title(&id,"fixture",&switched),None);
        switched=auth.clone();switched["username"]="other-store".into();
        assert_eq!(session.achievement_title(&id,"fixture",&switched),None);
        session.offline=true;
        assert_eq!(session.achievement_title(&id,"fixture",&auth),None);
        session.offline=false;
        session.child.close_fixture_input();session.child.wait().unwrap();
        assert_eq!(session.achievement_title(&id,"fixture",&auth),None);
        session.settled=true;
    }

    #[test]
    fn game_display_is_owned_only_until_game_exit_before_cloud_finalization() {
        use crate::platform::inhibit::{GameDisplay,tests::{Portal,Reply}};
        let slot=tempfile::Builder::new().prefix("display-session-").tempdir_in(crate::core::profiles_root()).unwrap();
        let runner=tempfile::tempdir_in(slot.path()).unwrap();
        let log_path=runner.path().join("sdk.log");let log=File::create(&log_path).unwrap();
        let child=Command::new("/bin/sh").env_clear().stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::from(log))
            .args(["-c","read line; exit 0"]).spawn().unwrap();
        let mut session=Session {
            id:"fixture".into(), child:child.into(),stop_writer:None, guide_process:None,runtime:Runtime{path:slot.path().join("no-runtime"),display:vec![],shared:None},
            compat:slot.path().join("no-prefix"),runner_exe:File::open("/proc/self/exe").unwrap(),
            _runner_dir:runner,_lease:File::open(slot.path()).unwrap(),transfer_scope:None,_prefix:None,_runtime_lease:None,_steamrt:None,next_exit_check:Instant::now(),
            settled:false,cloud:None,cloud_session:false,display_inhibit:None,diagnostics:crate::core_cloud_diagnostics::Log::new(File::open(&log_path).unwrap()),
            exit_probe:None,finalizing:false,last_log_scan:Instant::now(),request_id:None,language_warnings:vec![],
            invitation:None,achievements:None,invite_unavailable:"unsupported-runtime",offline:false,
        };
        assert!(session.display_inhibit.is_none());
        let portal=Portal::start(Reply::Direct);
        session.inhibit_display_with(||Some(GameDisplay::fixture(&portal.address)));
        portal.acquired();
        session.inhibit_display_with(||panic!("Do not acquire twice for a running game"));
        session.child.close_fixture_input();
        let deadline=Instant::now()+Duration::from_secs(4);
        while !session.finalizing {
            assert!(session.poll().unwrap().is_none());
            assert!(Instant::now()<deadline);
            std::thread::yield_now();
        }
        // Close must reach the portal while the session is still retained;
        // cloud/provider drain and dropping the game are not prerequisites.
        portal.finish();
        assert_eq!(session.projection()["status"],"finalizing");
        assert!(session.poll().unwrap().unwrap().success());
        session.inhibit_display_with(||panic!("Never reacquire after game exit"));
    }

    #[test]
    fn content_license_game_failure_projects_only_last_relevant_guidance() {
        let limit="NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-device-limit 200\n";
        let terminal=fixture_license_terminal(1,&format!("{limit}private@example.invalid t=DO_NOT_EXPOSE\n"));
        assert_eq!(terminal["status"],"failed");
        assert_eq!(terminal["phase"],terminal["error"]);
        assert!(terminal["error"].as_str().unwrap().contains("https://account.microsoft.com/devices/content"));
        assert!(!terminal.to_string().contains("DO_NOT_EXPOSE"));
        let server=fixture_license_terminal(1,&format!("{limit}NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-http 501\n"));
        assert!(server["error"].as_str().unwrap().contains("server error (HTTP 501)"));
        let later = fixture_license_terminal(1,&format!("{limit}NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-parsed 200\nLater failure\n"));
        assert_eq!(later["error"], "The game session ended with an error.");
        assert_eq!(later["phase"], later["error"]);
        assert!(!later.to_string().contains("account.microsoft.com/devices/content"));
        assert!(fixture_license_terminal(0,limit)["error"].is_null());
    }

    fn prefix_fixture(root: &Path, server: &str, script: &str) -> Session {
        let runtime = root.join("runtime");
        let compat = root.join("compat");
        let home = root.join("desktop-home");
        for path in [&runtime.join("files/bin"), &compat.join("pfx"), &home] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)
                .unwrap();
        }
        for name in ["proton", "files/bin/wineserver"] {
            let path = runtime.join(name);
            fs::write(&path, if name == "proton" { "#!/bin/sh\nexit 0\n" } else { server }).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let plan =
            crate::play_context::Shared::capture(&runtime, &compat, &home, false, "dxgi=n".into())
                .unwrap();
        let marker = root.join("must-not-launch");
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                script,
                "owned-sdk-fixture",
            ])
            .arg(&marker)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = Scope::spawn(&command,Stdio::null(),Stdio::null(),None).unwrap();
        let runner_dir = tempfile::Builder::new()
            .prefix("runner-")
            .tempdir_in(root)
            .unwrap();
        let fixture_log = runner_dir.path().join("sdk.log");
        fs::write(&fixture_log, b"").unwrap();
        Session {
            id: "fixture".into(),
            child, stop_writer:None,
            guide_process: None,
            runtime: Runtime {
                path: runtime,
                display: vec![],
                shared: Some((plan, runner_dir.path().join("unused.json"))),
            },
            compat,
            runner_exe: File::open("/proc/self/exe").unwrap(),
            _runner_dir: runner_dir,
            _lease: File::open(root).unwrap(),
            transfer_scope: None,
            _prefix: None,
            _runtime_lease: None,
            _steamrt: None,
            next_exit_check: Instant::now(),
            exit_probe: None,
            settled: false,
            cloud: None,
            cloud_session: false,
            display_inhibit:None,
            diagnostics: crate::core_cloud_diagnostics::Log::new(File::open(fixture_log).unwrap()),
            finalizing: false,
            last_log_scan: Instant::now(),
            request_id: None,
            language_warnings: Vec::new(),
            invitation: None,
            achievements: None,
            invite_unavailable: "unsupported-runtime",
            offline:false,
        }
    }

    #[test]
    fn prefix_probe_owned_through_natural_exit_stop_and_drop() {
        let server = r#"#!/bin/sh
trace="${0%/*}/probe-trace"
echo "$1" >> "$trace"
if [ "$1" = -w ]; then /bin/sleep 0.12; echo done >> "$trace"; fi
exit 0
"#;
        for action in ["natural", "stop", "drop"] {
            let slot = tempfile::Builder::new().prefix("probe-").tempdir_in(crate::core::profiles_root()).unwrap();
            let mut session = prefix_fixture(slot.path(), server, "exit 0");
            let trace = slot.path().join("runtime/files/bin/probe-trace");
            session.cloud=Some(crate::core_game_service::GameService::fixture_finish(slot.path(), &trace));
            session.cloud_session=true;
            let lease=File::open(slot.path()).unwrap();
            lease.try_lock().unwrap();
            session._runtime_lease=Some(lease);
            let contender=File::open(slot.path()).unwrap();
            assert!(session.child.wait().unwrap().success());
            let start = Instant::now();
            assert!(session.poll().unwrap().is_none());
            assert!(!session.exit_probe.as_ref().unwrap().is_finished());
            assert!(!session.finalizing && !session.settled && session._runner_dir.path().exists());
            assert!(contender.try_lock().is_err() && session.cloud.is_some());
            eprintln!("prefix probe first poll {action}: {:?}", start.elapsed());
            if action == "natural" {
                assert!(session.await_finalization().unwrap().success());
                assert!(session.finalizing && session.settled && session.exit_probe.is_none());
                assert!(session.stop().unwrap().success());
                drop(session);
                assert_eq!(fs::read_to_string(trace).unwrap(), "-w\ndone\nsync\n");
            } else {
                if action == "stop" { assert!(session.stop().unwrap().success()); assert!(session.settled); }
                drop(session);
                assert_eq!(fs::read_to_string(trace).unwrap(), "-w\ndone\n-k\n-w\ndone\nsync\n");
            }
            contender.try_lock().unwrap();
        }
    }

    #[test]
    fn adopted_new_session_between_entry_and_exec_blocks_cloud_and_reuse() {
        // The SDK parent exits before its new-session child requests entry.
        // The child cannot create the synthetic payload until explicitly released.
        let script=r#"exec /usr/bin/python3 -I -S -B -c '
import os,socket,sys,time
if os.fork(): os._exit(0)
os.setsid()
s=socket.socket(socket.AF_UNIX)
s.connect(b"\0"+os.environb[b"NEXUS_RUST_ENTER"])
assert s.recv(1)==b"G"
path=sys.argv[1]
open(path+".ready","x").close()
end=time.monotonic()+12
while not os.path.exists(path+".release"):
    if time.monotonic()>end: os._exit(7)
    time.sleep(.01)
open(path,"x").close()
' "$1""#;
        for cancel in [false,true] {
            let slot=tempfile::Builder::new().prefix("adopt-").tempdir_in(crate::core::profiles_root()).unwrap();
            let trace=slot.path().join("runtime/files/bin/order");
            let mut session=prefix_fixture(slot.path(),"#!/bin/sh\necho \"$1\" >> \"${0%/*}/order\"\n",script);
            let lease=File::open(&session.compat).unwrap();lease.try_lock().unwrap();
            let contender=File::open(&session.compat).unwrap();session._runtime_lease=Some(lease);
            session.cloud=Some(crate::core_game_service::GameService::fixture_finish(slot.path(),&trace));
            let marker=slot.path().join("must-not-launch");
            let end=Instant::now()+Duration::from_secs(5);
            while !marker.with_extension("ready").exists() {
                assert!(Instant::now()<end);std::thread::sleep(Duration::from_millis(10));
            }
            assert!(session.poll().unwrap().is_none());
            assert!(contender.try_lock().is_err() && !session.finalizing && !trace.exists());
            if cancel {session.stop().unwrap();} else {
                fs::write(marker.with_extension("release"),b"go").unwrap();
                session.await_finalization().unwrap();
            }
            assert_eq!(marker.exists(),!cancel);
            assert!(session.child.entered());
            assert!(fs::read_to_string(trace).unwrap().ends_with("-w\nsync\n"));
            drop(session);contender.try_lock().unwrap();
        }
    }

    #[test]
    fn missing_done_is_not_idle_even_if_monitor_exited_successfully() {
        let slot=tempfile::Builder::new().prefix("missing-done-").tempdir_in(crate::core::profiles_root()).unwrap();
        let trace=slot.path().join("runtime/files/bin/order");
        let mut session=prefix_fixture(slot.path(),"#!/bin/sh\necho probe >> \"${0%/*}/order\"\n","exit 0");
        session.cloud=Some(crate::core_game_service::GameService::fixture_finish(slot.path(),&trace));
        session.child.discard_completion();
        assert!(session.poll().unwrap().is_none());
        assert_eq!(session.projection()["phase"],crate::steamrt::LOST);
        assert!(session.stop().is_err() && !session.finalizing && !trace.exists());
        drop(session);
        assert!(!trace.exists());
    }

    #[test]
    fn failed_container_probe_keeps_lease_and_cloud_until_explicit_retry() {
        let slot = tempfile::Builder::new().prefix("probe-error-").tempdir_in(crate::core::profiles_root()).unwrap();
        let server = "#!/bin/sh\nif [ ! -f \"$0.once\" ]; then : > \"$0.once\"; exit 125; fi\nexit 0\n";
        let mut session = prefix_fixture(slot.path(), server, "exit 0");
        let trace = slot.path().join("service-sync");
        session.cloud = Some(crate::core_game_service::GameService::fixture_finish(slot.path(), &trace));
        session.child.wait().unwrap();
        let end = Instant::now() + Duration::from_secs(3);
        while !matches!(session.exit_probe, Some(ExitProbe::Failed)) {
            assert!(session.poll().unwrap().is_none());
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(session.projection()["phase"], crate::steamrt::WAIT_FAILED);
        assert!(!session.finalizing && !session.settled && session.cloud.is_some());
        assert!(!trace.exists());
        assert!(session.stop().unwrap().success());
        assert_eq!(fs::read_to_string(trace).unwrap(), "sync\n");
    }

    #[test]
    fn prefix_probe_timeout_is_not_finalization() {
        let slot = tempfile::Builder::new().prefix("probe-timeout-").tempdir_in(crate::core::profiles_root()).unwrap();
        let mut session = prefix_fixture(slot.path(), "#!/bin/sh\nif [ ! -f \"$0.once\" ]; then : > \"$0.once\"; exec /bin/sleep 5; fi\nexit 0\n", "exit 0");
        session.child.wait().unwrap();
        assert!(session.poll().unwrap().is_none());
        let start=Instant::now();
        while session.exit_probe.is_some() {
            assert!(session.poll().unwrap().is_none());
            assert!(start.elapsed()<Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!session.finalizing && !session.settled && session._runner_dir.path().exists());
        assert!(session.await_finalization().unwrap().success());
    }

    #[test]
    fn stop_cancels_the_owned_sdk_group_before_it_can_launch_late() {
        let slot = tempfile::Builder::new().prefix("owned-sdk-check-").tempdir_in(crate::core::profiles_root()).unwrap();
        let marker = slot.path().join("must-not-launch");
        let mut session = prefix_fixture(slot.path(), "#!/bin/sh\nexit 0\n", "/bin/sleep 10; printf late > \"$1\"");
        let auth = json!({"stored":true,"username":"store-fixture","player":"xbox-fixture"});
        let bridge = InviteBridge::start(123, None).unwrap();
        let address = bridge.fixture_address();
        assert_eq!(
            bridge.fixture_exchange(&["hello-events", "42", "123"]).0,
            0x8000_000a
        );
        session.invitation = Some((InviteOwner::from_auth(&auth).unwrap(), bridge));
        let operation = session.operation_id().unwrap().to_owned();
        assert_eq!(
            session.invite_identity_query(),
            Some((operation.as_str(), "xbox-fixture"))
        );
        session.apply_invite_identity("other-operation", "xbox-fixture", Some("42"), &auth);
        assert_eq!(session.invite_state(), "verifying-player");
        session.apply_invite_identity(&operation, "xbox-fixture", Some("42"), &auth);
        assert_eq!(
            session
                .invitation
                .as_ref()
                .unwrap()
                .1
                .fixture_exchange(&["hello-events", "42", "123"])
                .0,
            0
        );
        let id="12345678-1234-1234-1234-123456789abc";
        let uri="ms-xbl-multiplayer://inviteAccept?invitedUser=42&sender=88&connectionString=session-fixture-private";
        let expires=(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()+10_000).to_string();
        assert_eq!(session.invitation.as_ref().unwrap().1.fixture_exchange(&["notify",id,uri,"Fixture player",&expires]).0,0);
        let projection=session.projection();
        assert_eq!(projection["incomingInvites"][0]["id"],id);
        assert!(!projection.to_string().contains("session-fixture-private"));
        assert!(session.accept_game_invite("old-operation","xbox-fixture",id,&auth).is_err());
        assert!(session.accept_game_invite(&operation,"wrong-player",id,&auth).is_err());
        session.accept_game_invite(&operation,"xbox-fixture",id,&auth).unwrap();
        assert_eq!(session.projection()["incomingInvites"],json!([]));
        let callback=session.invitation.as_ref().unwrap().1.fixture_exchange(&["events","0"]);
        assert_eq!(callback,(0,vec!["1".into(),"accepted".into(),uri.into()]));
        assert!(session.accept_game_invite(&operation,"xbox-fixture",id,&auth).is_err());
        assert!(session
            .send_game_invite("old-operation", "xbox-fixture", "88", &auth)
            .is_err());
        assert!(session
            .send_game_invite(&operation, "wrong-player", "88", &auth)
            .is_err());
        session
            .send_game_invite(&operation, "xbox-fixture", "88", &auth)
            .unwrap();
        assert_eq!(session.invite_state(), "sending");
        assert_eq!(session.invitation.as_ref().unwrap().1.fixture_exchange(&["present-activity",id]).0,0);
        assert_eq!(session.projection()["invitePickerRequests"],json!([{"id":id,"phase":"choosing"}]));
        assert!(session.game_invite_picker_action("old-operation","xbox-fixture",id,None,&auth).is_err());
        assert!(session.game_invite_picker_action(&operation,"other-player",id,Some("74"),&auth).is_err());
        session.game_invite_picker_action(&operation,"xbox-fixture",id,Some("74"),&auth).unwrap();
        assert_eq!(session.invitation.as_ref().unwrap().1.fixture_exchange(&["selection",id]),(0,vec!["74".into()]));
        let different_store =
            json!({"stored":true,"username":"another-store","player":"xbox-fixture"});
        assert!(session
            .send_game_invite(&operation, "xbox-fixture", "88", &different_store)
            .is_err());
        assert_eq!(session.invite_state(), "account-changed");
        assert!(std::net::TcpStream::connect(address).is_err());
        let bridge = InviteBridge::start(123, None).unwrap();
        let stopping_address = bridge.fixture_address();
        session.invitation = Some((InviteOwner::from_auth(&auth).unwrap(), bridge));
        session.stop().unwrap();
        assert!(session.settled);
        assert!(std::net::TcpStream::connect(stopping_address).is_err());
        assert!(session.child.try_wait().unwrap().is_some());
        assert!(!marker.exists());
    }
}
enum Scratch {
    Observe,
    Prepare,
}

fn sdk_scratch(profile: &File, owner: u32, intent: Scratch) -> io::Result<()> {
    use crate::core::{beneath, descend};
    use nix::unistd::{access, AccessFlags};
    if profile.metadata()?.mode() & 0o077 != 0 {
        return Err(unavailable());
    }
    let sdk = descend(
        profile.try_clone()?,
        Path::new("portable-sdk/sdk"),
        Some(owner),
    )?;
    let open_tmp = || descend(sdk.try_clone()?, Path::new("tmp"), Some(owner));
    let writable = |dir: &File| {
        access(&beneath(dir), AccessFlags::W_OK | AccessFlags::X_OK).map_err(io::Error::from)
    };
    let tmp = match open_tmp() {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => match intent {
            Scratch::Observe => return writable(&sdk),
            Scratch::Prepare => {
                // Explicit Play holds the profile lease. Create only this direct child;
                // a concurrently appearing entry must pass the same checks as an old one.
                match fs::DirBuilder::new()
                    .mode(0o700)
                    .create(beneath(&sdk).join("tmp"))
                {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(e) => return Err(e),
                }
                open_tmp()?
            }
        },
        Err(e) => return Err(e),
    };
    if tmp.metadata()?.mode() & 0o077 != 0 {
        return Err(unavailable());
    }
    writable(&tmp)
}

#[cfg(test)]
mod scratch_tests {
    use super::*;
    #[test]
    fn observe_and_prepare_never_repair_or_create_parent_directories() {
        let slot = tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .unwrap();
        let dir = File::open(slot.path()).unwrap();
        let owner = dir.metadata().unwrap().uid();
        for mode in [Scratch::Observe, Scratch::Prepare] {
            assert!(sdk_scratch(&dir, owner, mode).is_err());
        }
        assert_eq!(fs::read_dir(slot.path()).unwrap().count(), 0);
        let sdk = slot.path().join("portable-sdk/sdk");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&sdk)
            .unwrap();
        sdk_scratch(&dir, owner, Scratch::Observe).unwrap();
        assert!(!sdk.join("tmp").exists());
        sdk_scratch(&dir, owner, Scratch::Prepare).unwrap();
        let first = fs::metadata(sdk.join("tmp")).unwrap();
        assert_eq!(first.mode() & 0o777, 0o700);
        sdk_scratch(&dir, owner, Scratch::Prepare).unwrap();
        assert_eq!(first.ino(), fs::metadata(sdk.join("tmp")).unwrap().ino());
    }
}

fn ensure_private(path: &Path, owner: u32) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let info = fs::symlink_metadata(path)?;
    if !info.is_dir()
        || info.uid() != owner
        || info.mode() & 0o077 != 0
        || path.canonicalize()? != path
    {
        return Err(unavailable());
    }
    Ok(())
}

fn bind(command: &mut Command, runtime: &Runtime, compat: &Path) {
    crate::app_paths::forward_runner(command);
    if let Some((_, file)) = &runtime.shared {
        command.env("NEXUS_RUST_SESSION_CONTEXT", file);
        return;
    }
    command
        .env("NEXUS_RUST_PROTON_ROOT", &runtime.path)
        .env("NEXUS_RUST_COMPAT_ROOT", compat)
        .env("NEXUS_RUST_PLAY_HOME", compat.join("home"));
}
