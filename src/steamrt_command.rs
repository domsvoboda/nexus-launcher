//! Host wrappers remain on the host. The game overlay, Proton and every Wine
//! helper run after the same SteamRT boundary. No launcher-selected direct path.
use super::{bad, hash_file, owned, store, VERSION};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

// A fixed script, not a command line built from paths, arguments or secrets.
// Keep the graphics driver paths pressure-vessel added to LD_LIBRARY_PATH.
const ENTER: &str = r#"
read -r manager < /run/host/container-manager
[ "$manager" = pressure-vessel ] || exit 125
. /etc/os-release
[ "$ID" = steamrt ] && [ "$BUILD_ID" = "$1" ] || exit 125
shift
"#;
const ADMIT: &str = r#"
if [ "$1" = writer ]; then
    /usr/bin/python3 -I -S -B -c 'import os,socket,sys
s=socket.socket(socket.AF_UNIX)
s.settimeout(10)
s.connect(b"\0"+os.environb[b"NEXUS_RUST_ENTER"])
sys.exit(0 if s.recv(1)==b"G" else 125)' || exit 125
    printf '[Nexus] Steam Linux Runtime 4: pressure-vessel, BUILD_ID=%s, writer admitted\n' "${BUILD_ID-fixture}" >&2
fi
shift
unset NEXUS_RUST_ENTER
"#;
const EXEC: &str = r#"
export PATH="$NEXUS_RUST_INNER_PATH"
export LD_LIBRARY_PATH="$NEXUS_RUST_INNER_LIBS${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
if [ "${NEXUS_RUST_INNER_PRELOAD+x}" ]; then
    export LD_PRELOAD="${LD_PRELOAD:+$LD_PRELOAD:}$NEXUS_RUST_INNER_PRELOAD"
fi
unset NEXUS_RUST_INNER_PATH NEXUS_RUST_INNER_LIBS NEXUS_RUST_INNER_PRELOAD
exec "$@"
"#;

fn entry() -> io::Result<PathBuf> {
    let base = store()?;
    owned(&base, true)?;
    owned(&base.join("var"), true)?;
    let root = base.join(VERSION);
    let owner = owned(&root, false)?.metadata()?.uid();
    owned(&root.join("pressure-vessel"), false)?;
    owned(&root.join("pressure-vessel/bin"), false)?;
    for (name, pin) in [
        (
            "run",
            "a7848dff3db7254928860190ece21a2ada9c328fdde68aa3a7c6211d8eaff145",
        ),
        (
            "pressure-vessel/bin/pressure-vessel-unruntime",
            "ef58e1e009e636f84f8cd9808fa762210ea6b471f4ede3cc7579fa6ed433ab7e",
        ),
        (
            "pressure-vessel/bin/pressure-vessel-wrap",
            "b9c22c4c4eb0e3d0683840d609dd736a890a4757c48152ec8b739ed0c014092d",
        ),
    ] {
        let mut limit = 1024 * 1024;
        let (exec, digest) =
            hash_file(&root.join(name), owner, &mut limit, &AtomicBool::new(false))?;
        if !exec
            || digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
                != pin
        {
            return Err(bad());
        }
    }
    Ok(root.join("run"))
}

// The SDK execs this private runner with the launch image and workspace locks
// inheritable. Keep precisely the descriptors that a normal exec would retain;
// never clear CLOEXEC on files opened by the runner, or forward them to Stop.
fn inherited() -> io::Result<Vec<i32>> {
    use nix::fcntl::{fcntl, FcntlArg};
    let mut fds = Vec::new();
    for row in fs::read_dir("/proc/self/fd")? {
        let Some(fd) = row?
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<i32>().ok())
        else {
            continue;
        };
        if fd >= 3 && fcntl(fd, FcntlArg::F_GETFD)? & nix::libc::FD_CLOEXEC == 0 {
            fds.push(fd);
        }
    }
    Ok(fds)
}
// pressure-vessel's original and final environment dumps can include XSTS
// headers and bridge credentials. Also scrub after custom host launch tools.
const DEBUG_KEYS: &[&str] = &[
    "DEBUG_INVOCATION",
    "G_MESSAGES_DEBUG",
    "SRT_LOG",
    "SRT_LOGGER_USE_JOURNAL",
    "SRT_LOG_TO_JOURNAL",
    "SRT_LOG_LEVEL_PREFIX",
    "PRESSURE_VESSEL_DEVEL",
    "STEAM_LINUX_RUNTIME_LOG",
    "STEAM_LINUX_RUNTIME_VERBOSE",
    "PRESSURE_VESSEL_VERBOSE",
    "PRESSURE_VESSEL_LOG_INFO",
    "PRESSURE_VESSEL_LOG_WITH_TIMESTAMP",
    "PRESSURE_VESSEL_PREFIX",
    "PRESSURE_VESSEL_SHELL",
    "PRESSURE_VESSEL_TERMINAL",
    "PRESSURE_VESSEL_LAUNCHER_SERVICE",
];

// Valve wrap.1: --filesystem escapes ':' and '\\' rather than splitting them.
fn mount(path: &Path) -> OsString {
    let mut arg = b"--filesystem=".to_vec();
    for &byte in path.as_os_str().as_bytes() {
        if matches!(byte, b':' | b'\\') {
            arg.push(b'\\');
        }
        arg.push(byte);
    }
    OsString::from_vec(arg)
}
fn content_mount(root: &[u8]) -> io::Result<PathBuf> {
    // Pressure-vessel needs Unix paths, not the Z: paths consumed by XGR.
    let text = std::str::from_utf8(root).map_err(|_| bad())?;
    let path = match text.strip_prefix("Z:").or_else(|| text.strip_prefix("z:")) {
        Some(unix) => PathBuf::from(unix.replace('\\', "/")),
        None => PathBuf::from(text),
    };
    crate::core_install_state::ContentRootBudget::default().encode(&path)?;
    if !path.is_dir() || path.canonicalize()?.as_os_str() != path.as_os_str() {
        return Err(bad());
    }
    Ok(path)
}

#[test]
fn content_mount_decodes_only_real_absolute_roots() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().canonicalize().unwrap();
    let windows = format!("Z:{}", path.to_str().unwrap().replace('/', "\\"));
    assert_eq!(content_mount(windows.as_bytes()).unwrap(), path);
    assert_eq!(content_mount(path.as_os_str().as_bytes()).unwrap(), path);
    assert!(content_mount(b"Z:relative").is_err());
    assert!(content_mount(b"Z:\\").is_err());
    assert!(content_mount(format!("{windows}\\..").as_bytes()).is_err());
    for units in [211, 212] {
        let leaf = format!("🦀{}", "a".repeat(units - windows.encode_utf16().count() - 3));
        fs::create_dir(path.join(&leaf)).unwrap();
        assert_eq!(content_mount(format!("{windows}\\{leaf}").as_bytes()).is_ok(), units == 211);
    }
}

fn game_mounts() -> io::Result<Vec<PathBuf>> {
    let mut mounts = vec![std::env::current_dir()?];
    // The short /proc/<core>/fd alias stays in XODUS_SOCKET. Bind only the
    // real backing directory. XODUS_MOUNT_ROOT is a Windows Z: path, not Unix.
    if let Some(socket) = std::env::var_os("XODUS_SOCKET").map(PathBuf::from) {
        mounts.push(socket.parent().ok_or_else(bad)?.canonicalize()?);
    }
    if let Some(roots) = std::env::var_os("XODUS_CONTENT_ROOTS") {
        for (i, root) in roots.as_bytes().split(|b| *b == b';').enumerate() {
            // The individual bound of 211 also keeps 128 roots + separators
            // and terminator below the 32768 UTF-16 environment budget.
            if i >= 128 { return Err(bad()); }
            mounts.push(content_mount(root)?);
        }
    }
    mounts.retain(|p| p.is_absolute() && p.parent().is_some());
    Ok(mounts)
}
pub(super) fn boundary(run: &Path, fds: &[i32], mounts: &[PathBuf], writer: bool) -> Vec<OsString> {
    // Wine identifies its server by prefix inode and a shared Unix socket.
    // Keep /proc/<launcher>/fd, /tmp and the desktop home visible across
    // separate invocations, including a Stop from outside the game group.
    let mut args = vec![OsString::from("/usr/bin/env")];
    for &key in DEBUG_KEYS {
        args.extend([OsString::from("-u"), OsString::from(key)]);
    }
    args.extend([
        run.as_os_str().to_owned(),
        "--share-pid".into(),
        "--share-home".into(),
        "--filesystem=/tmp".into(),
    ]);
    args.extend(mounts.iter().map(|p| mount(p)));
    args.extend(
        fds.iter()
            .map(|fd| OsString::from(format!("--pass-fd={fd}"))),
    );
    let script = [ENTER, ADMIT, EXEC].concat();
    args.extend(["--", "/bin/sh", "-ec", &script, "nexus-steamrt", VERSION].map(OsString::from));
    args.push(if writer { "writer" } else { "control" }.into());
    args
}
fn wrapper(game: bool, writer: bool) -> io::Result<Vec<OsString>> {
    if cfg!(test) {
        // Synthetic executables in the existing unit fixtures, not a real depot.
        return Ok(vec![
            "/bin/sh".into(),
            "-ec".into(),
            [ADMIT, "exec \"$@\""].concat().into(),
            "fixture-steamrt".into(),
            if writer { "writer" } else { "control" }.into(),
        ]);
    }
    let fds = if game { inherited()? } else { Vec::new() };
    let mounts = if game { game_mounts()? } else { Vec::new() };
    Ok(boundary(&entry()?, &fds, &mounts, writer))
}
pub(crate) fn helper(program: impl AsRef<OsStr>) -> io::Result<Command> {
    let words = wrapper(
        false,
        Path::new(program.as_ref()).file_name() == Some(OsStr::new("proton")),
    )?;
    let mut command = Command::new(&words[0]);
    command.args(&words[1..]).arg(program);
    Ok(command)
}
// Recheck the staged image in the admitted writer's namespace before Proton.
pub(crate) fn vc_helper(proton: &Path, sha: &str) -> io::Result<Command> {
    let words = wrapper(false, true)?;
    let mut command = Command::new(&words[0]);
    command.args(&words[1..]).args(["/usr/bin/python3", "-I", "-S", "-B", "-c", r#"
import hashlib, os, stat, sys
expected, proton, verb, exe = sys.argv[1:5]
try:
    with open(exe, 'rb', opener=lambda p, flags: os.open(p, flags | os.O_NONBLOCK | os.O_NOFOLLOW)) as src:
        info = os.fstat(src.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_size > 67108864:
            sys.exit(125)
        digest = hashlib.sha256()
        remaining = info.st_size
        while remaining:
            block = src.read(min(remaining, 131072))
            if not block:
                sys.exit(125)
            digest.update(block)
            remaining -= len(block)
        if src.read(1) or digest.hexdigest() != expected:
            sys.exit(125)
except OSError:
    sys.exit(125)
os.execv(proton, sys.argv[2:])
"#, sha]).arg(proton);
    Ok(command)
}
// Cleanup after replacement: the inner shell opens the same server through its own
// descriptor, without relying on access to the Core's /proc/<pid>/fd tree.
// Never pass a game descriptor or a writable prefix handle to this command.
pub(crate) fn pinned_wait(server: &std::fs::File) -> io::Result<Command> {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    let fd = server.as_raw_fd();
    if fd < 3 {
        return Err(bad());
    }
    let words = if cfg!(test) {
        wrapper(false, false)?
    } else {
        boundary(&entry()?, &[fd], &[], false)
    };
    let mut command = Command::new(&words[0]);
    command
        .args(&words[1..])
        .arg(format!("/proc/self/fd/{fd}"))
        .arg("-w");
    unsafe {
        command.pre_exec(move || {
            if nix::libc::fcntl(fd, nix::libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(command)
}
// Match the existing NoCode dispatch, not a title string or a global wrapper.
// This never authorizes a game: Proton and XGR still verify the complete input.
fn nocode(args: &[OsString]) -> bool {
    use sha2::{Digest, Sha256};
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    if std::env::var_os("XODUS_SAVE_SYNC").as_deref() != Some(OsStr::new("auto"))
        || std::env::var_os("XODUS_SOCKET").is_none() { return false; }
    let Some(exe) = args.get(1).and_then(|s| s.to_str()) else { return false; };
    let normalized = exe.replace('\\', "/");
    let path = normalized.strip_prefix("Z:").unwrap_or(&normalized);
    if !path.starts_with('/') || !path.to_ascii_lowercase().ends_with("/binaries/wingdk/xgame.exe") { return false; }
    let Some(root) = Path::new(path).ancestors().nth(3) else { return false; };
    let Ok(file) = fs::OpenOptions::new().read(true).custom_flags(nix::libc::O_NONBLOCK)
        .open(root.join("MicrosoftGame.config")) else { return false; };
    let mut bytes = Vec::new();
    file.metadata().is_ok_and(|m| m.is_file() && m.len() <= 2399)
        && file.take(2400).read_to_end(&mut bytes).is_ok()
        && format!("{:x}", Sha256::digest(&bytes)) == "7c57a88543bc67d53cb828dfba31fdd9222595c3c88e1543c6f1569b8e09713a"
}
// Put exactly one missing alias in a process-local, read-only view. Stock
// SteamRT, the pilot, the game files and the managed runtime remain untouched.
const NOCODE_ALIAS: &str = r#"
import hashlib, os, sys
helper = '/usr/libexec/steam-runtime-tools-0/srt-bwrap'
alias = sys.argv[1]
if os.path.lexists('/usr/bin/bwrap') or os.listdir(alias) != ['bwrap'] or os.readlink(alias + '/bwrap') != helper:
    sys.exit(125)
with open(helper, 'rb') as src:
    if hashlib.sha256(src.read(4194304)).hexdigest() != '13896a8426f573c73135cff5e5e5ca0758840ececd0877a455b3c89f23ba5995':
        sys.exit(125)
print('[Nexus] NoCode: verified SteamRT helper, private alias', file=sys.stderr, flush=True)
os.execv(helper, [helper, '--die-with-parent', '--dev-bind', '/', '/', '--overlay-src', '/usr/bin', '--overlay-src', alias, '--ro-overlay', '/usr/bin', '--'] + sys.argv[2:])
"#;
pub(crate) fn game(
    proton: &Path,
    args: Vec<OsString>,
    tools: Option<&crate::game_tools::Captured>,
    overlay: &[PathBuf],
) -> io::Result<(Command, Option<tempfile::TempDir>)> {
    let mut words = wrapper(true, true)?;
    let alias = if nocode(&args) {
        let dir = tempfile::Builder::new().prefix(".nexus-nocode-").tempdir_in("/tmp")?;
        fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        std::os::unix::fs::symlink("/usr/libexec/steam-runtime-tools-0/srt-bwrap",dir.path().join("bwrap"))?;
        words.extend(["/usr/bin/python3", "-I", "-S", "-B", "-c", NOCODE_ALIAS].map(OsString::from));
        words.push(dir.path().as_os_str().to_owned());
        Some(dir)
    } else { None };
    if let Some(tools) = tools {
        return Ok((tools.wrapped(&words, proton, args, overlay),alias));
    }
    let mut command = Command::new(&words[0]);
    command.args(&words[1..]).arg(proton).args(args);
    Ok((command,alias))
}

fn move_inside(command: &mut Command, key: &str, inner: &str) {
    let value = command
        .get_envs()
        .find(|(k, _)| *k == OsStr::new(key))
        .and_then(|(_, v)| v.map(OsStr::to_owned));
    command.env_remove(key).env_remove(inner);
    if let Some(value) = value {
        command.env(inner, value);
    }
}
// Last writer, after env_clear, captured settings, locale and game tools.
pub(crate) fn environment(
    command: &mut Command,
    root: &Path,
    compat: &Path,
    game: bool,
) -> io::Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    configure(command, root, compat, game, &store()?)
}
pub(super) fn configure(
    command: &mut Command,
    root: &Path,
    compat: &Path,
    game: bool,
    base: &Path,
) -> io::Result<()> {
    move_inside(command, "PATH", "NEXUS_RUST_INNER_PATH");
    move_inside(command, "LD_LIBRARY_PATH", "NEXUS_RUST_INNER_LIBS");
    move_inside(command, "LD_PRELOAD", "NEXUS_RUST_INNER_PRELOAD");
    for key in DEBUG_KEYS {
        command.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"PRESSURE_VESSEL_")
            || key.as_encoded_bytes().starts_with(b"STEAM_LINUX_RUNTIME_")
        {
            command.env_remove(key);
        }
    }
    command
        .env("PATH", "/usr/bin:/bin")
        .env_remove("LD_AUDIT")
        .env_remove("STEAM_RUNTIME")
        .env("PRESSURE_VESSEL_VARIABLE_DIR", base.join("var"));
    // Outside HOME, pressure-vessel exports the release but not its sibling
    // alias. Rebased Wine links (including umu.exe) need both spellings.
    let alias = crate::core_runtime_import::prefix_files_alias(root);
    if let Ok(tools) = std::env::join_paths(std::iter::once(root).chain(alias.as_deref())) {
        command.env("STEAM_COMPAT_TOOL_PATHS", tools);
    } else {
        // Valve also accepts the corresponding non-list form.
        command
            .env_remove("STEAM_COMPAT_TOOL_PATHS")
            .env("STEAM_COMPAT_TOOL_PATH", root);
    }
    // STEAM_COMPAT_DATA_PATH and INSTALL_PATH are single paths (not lists),
    // so colons in the prefix and game directory are preserved verbatim.
    command.env("STEAM_COMPAT_DATA_PATH", compat);
    if game {
        command.env("STEAM_COMPAT_INSTALL_PATH", std::env::current_dir()?);
    }
    Ok(())
}
