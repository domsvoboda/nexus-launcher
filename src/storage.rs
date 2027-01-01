//! A small local selector, shared by the UI, Core and the Wine runner. Moving
//! data never changes the desktop XDG environment or the IPC/shortcut anchor.
use super::*;
use nix::sys::statvfs::{fstatvfs, FsFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io::Write, os::fd::AsRawFd};
#[path = "storage_copy.rs"]
mod copy;
#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;

const CONTROL: &str = ".storage-v1";
const RECORD: &str = "selected.json";
const ID: &str = ".nexus-storage-id";
static STORE: OnceLock<Store> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Boot {
    Normal,
    First,
    Missing,
}
struct Store {
    anchor: PathBuf,
    installed: Option<PathBuf>,
    control: File,
    uid: u32,
    record: Value,
    boot: Boot,
}
fn changed() -> io::Error {
    invalid("Nexus storage changed or is not available")
}
fn busy() -> io::Error {
    io::Error::from(io::ErrorKind::WouldBlock)
}
#[derive(Debug)]
pub(crate) struct Preflight(pub &'static str);
impl std::fmt::Display for Preflight {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Preflight {}
pub(crate) fn notice(error: &io::Error) -> Option<&'static str> {
    error.get_ref()?.downcast_ref::<Preflight>().map(|reason| reason.0)
}
fn require_exec(flags: FsFlags) -> io::Result<()> {
    if flags.contains(FsFlags::ST_NOEXEC) {
        return Err(io::Error::other(Preflight("storage.noexec")));
    }
    Ok(())
}
fn nonce() -> io::Result<String> {
    let mut random = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    Ok(format!("{:032x}", u128::from_be_bytes(random)))
}
fn path(value: &Value) -> io::Result<PathBuf> {
    value.as_str().and_then(|s| absolute(s.into())).ok_or_else(changed)
}
fn open_parent(home: &Path, uid: u32) -> io::Result<File> {
    let relative = home.strip_prefix("/").map_err(|_| changed())?;
    data_parent(directory(Path::new("/"))?, relative, uid, false)
}
fn read_private(dir: &File, name: &str, uid: u32) -> io::Result<Vec<u8>> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(beneath(dir).join(name))?;
    let m = f.metadata()?;
    if !m.is_file() || m.uid() != uid || m.nlink() != 1 || m.mode() & 0o077 != 0 || m.len() > 65536 {
        return Err(changed());
    }
    let mut bytes = vec![];
    f.take(65537).read_to_end(&mut bytes)?;
    if bytes.len() > 65536 {
        return Err(changed());
    }
    Ok(bytes)
}
fn load(control: &File, uid: u32) -> io::Result<Value> {
    match read_private(control, RECORD, uid) {
        Ok(data) => {
            let v: Value = serde_json::from_slice(&data)?;
            if v["schema"] != 1 || !v["active"].is_object() {
                return Err(changed());
            }
            Ok(v)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Value::Null),
        Err(e) => Err(e),
    }
}
fn layout(row: &Value) -> io::Result<ProfileLayout> {
    match row["layout"].as_str() {
        Some("profile") => Ok(ProfileLayout::Standard),
        Some("initial-appimage") => Ok(ProfileLayout::InitialAppImage),
        _ => Err(changed()),
    }
}
fn profile(row: &Value) -> io::Result<PathBuf> {
    Ok(layout(row)?.path(&path(&row["home"])?.join("nexus")))
}
fn verify(row: &Value, uid: u32) -> io::Result<File> {
    let root = app_data(&path(&row["home"])?, uid, false)?;
    let expected = layout(row)?;
    let dir = expected.open(root.try_clone()?, uid, false)?;
    if data_layout(root.try_clone(), uid)? != expected
        || row["root"] != root.metadata()?.ino()
        || row["profile"] != dir.metadata()?.ino()
        || row["id"].as_str().map(str::as_bytes) != Some(read_private(&dir, ID, uid)?.as_slice())
    {
        return Err(changed());
    }
    Ok(root)
}
fn identify(home: &Path, root: &File, layout: ProfileLayout, uid: u32) -> io::Result<Value> {
    let dir = layout.open(root.try_clone()?, uid, false)?;
    let id = match read_private(&dir, ID, uid) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| changed())?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let id = nonce()?;
            let mut temp = tempfile::NamedTempFile::new_in(beneath(&dir))?;
            temp.write_all(id.as_bytes())?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(beneath(&dir).join(ID))?;
            dir.sync_all()?;
            id
        }
        Err(e) => return Err(e),
    };
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(changed());
    }
    Ok(
        json!({"home":home,"layout":layout.tag(),"root":root.metadata()?.ino(),"profile":dir.metadata()?.ino(),"id":id}),
    )
}
impl Store {
    fn open(paths: &mut AppPaths, uid: u32, runner: bool, installed: Option<PathBuf>) -> io::Result<Self> {
        let anchor = paths.data_home.clone();
        let local = app_data(&anchor, uid, true)?;
        let control = private_dir(&local, CONTROL.as_ref(), uid, true)?;
        control.try_lock_shared().map_err(|_| busy())?;
        let record = load(&control, uid)?;
        let boot = if !record.is_null() {
            let row = &record["active"];
            paths.data_home = path(&row["home"])?;
            let selected = layout(row)?;
            if runner && paths.layout != selected {
                return Err(changed());
            }
            paths.layout = selected;
            if verify(row, uid).is_err() {
                Boot::Missing
            } else {
                Boot::Normal
            }
        } else {
            match paths.layout.open(local, uid, false) {
                Ok(_) => Boot::Normal,
                Err(e) if e.kind() == io::ErrorKind::NotFound => Boot::First,
                Err(e) => return Err(e),
            }
        };
        if runner && boot != Boot::Normal {
            return Err(changed());
        }
        Ok(Self {
            anchor,
            installed,
            control,
            uid,
            record,
            boot,
        })
    }
    fn check(&self) -> io::Result<()> {
        let local = app_data(&self.anchor, self.uid, false)?;
        let dir = private_dir(&local, CONTROL.as_ref(), self.uid, false)?;
        if identity(&dir)? != identity(&self.control)? || load(&dir, self.uid)? != self.record {
            return Err(changed());
        }
        Ok(())
    }
    fn exclusive<T>(&self, work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        // flock upgrades are not atomic. Recheck the version *after* obtaining
        // exclusivity; restore our shared lease even on a failed upgrade.
        let result = self
            .control
            .try_lock()
            .map_err(|_| busy())
            .and_then(|_| self.check())
            .and_then(|_| work());
        self.control.lock_shared()?;
        result
    }
    fn commit(&self, active: Value, previous: Value) -> io::Result<()> {
        let mut aliases = self.record["aliases"].as_array().cloned().unwrap_or_default();
        if !previous.is_null() {
            let old = json!(profile(&previous)?);
            if !aliases.contains(&old) {
                aliases.push(old);
            }
        }
        // Even a rollback must invalidate outstanding publication intents.
        let value = json!({"schema":1,"active":active,"previous":previous,"aliases":aliases,"generation":nonce()?});
        let bytes = serde_json::to_vec(&value)?;
        if bytes.len() > 65536 {
            return Err(changed());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(beneath(&self.control))?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        self.check()?;
        require_exec(fstatvfs(&verify(&active, self.uid)?)?.flags())?;
        tmp.persist(beneath(&self.control).join(RECORD))?;
        self.control.sync_all()
    }
    fn rollback(&self) -> io::Result<()> {
        self.exclusive(|| {
            let previous = &self.record["previous"];
            let root = verify(previous, self.uid)?;
            let dir = layout(previous)?.open(root, self.uid, false)?;
            dir.try_lock().map_err(|_| busy())?;
            self.commit(previous.clone(), self.record["active"].clone())
        })
    }
}
pub(super) fn select(mut paths: AppPaths, runner: bool) -> io::Result<AppPaths> {
    let installed = std::env::var_os("HOME")
        .and_then(absolute)
        .map(|home| home.join(".local/opt/nexus-launcher/Nexus-x86_64.AppImage"));
    let store = Store::open(&mut paths, fs::metadata("/proc/self")?.uid(), runner, installed)?;
    STORE.set(store).map_err(|_| changed())?;
    Ok(paths)
}
fn store() -> io::Result<&'static Store> {
    STORE.get().ok_or_else(changed)
}
pub(crate) fn anchor() -> &'static Path {
    &STORE.get().expect("initialize storage first").anchor
}
pub(crate) fn boot() -> Boot {
    STORE.get().map_or(Boot::Normal, |s| s.boot)
}
pub(crate) fn available() -> bool {
    STORE.get().is_some()
}
// Match the old AppImage's canonical *local* profile key, including the
// original rust-profiles layout. Never key the running instance by a disk.
pub(crate) fn instance_identity(profile: &Path) -> PathBuf {
    if let Some(s) = STORE.get() {
        return app_paths().layout.path(&s.anchor.join("nexus"));
    }
    profile.canonicalize().unwrap_or_else(|_| profile.into())
}
pub(crate) fn previous() -> Option<PathBuf> {
    Some(path(&STORE.get()?.record["previous"]["home"]).ok()?.join("nexus"))
}
pub(crate) fn redirect(profile: &mut PathBuf) {
    if STORE.get().is_some_and(|s| {
        s.record["aliases"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v.as_str().map(Path::new) == Some(profile)))
    }) {
        *profile = default_profile();
    }
}
/// Keep shortcut IDs and their public entry points stable. Pre-selector
/// installations already have launchers below the retained local profile.
/// A custom first location must not put wrappers on the removable disk.
pub(crate) fn shortcut_origin(active: &Path) -> io::Result<(PathBuf, PathBuf)> {
    shortcut_paths(store()?, active)
}
fn shortcut_paths(s: &Store, active: &Path) -> io::Result<(PathBuf, PathBuf)> {
    s.check()?;
    let original = s.record["aliases"]
        .as_array()
        .and_then(|a| a.first())
        .map(path)
        .transpose()?
        .unwrap_or_else(|| active.into());
    let local = s.anchor.join("nexus");
    for layout in [ProfileLayout::Standard, ProfileLayout::InitialAppImage] {
        if original == layout.path(&local) {
            layout.open(app_data(&s.anchor, s.uid, false)?, s.uid, false)?;
            return Ok((original.clone(), original.join("shortcuts")));
        }
    }
    Ok((original, local.join(CONTROL).join("shortcuts")))
}
fn check_launchers(s: &Store, active: &Path) -> io::Result<()> {
    let (origin, root) = shortcut_paths(s, active)?;
    let aliases = s.record["aliases"]
        .as_array()
        .into_iter()
        .flatten()
        .map(path)
        .collect::<io::Result<Vec<_>>>()?;
    crate::game_shortcuts::verify_storage_entries(
        s.installed.as_deref(),
        &root,
        &origin,
        &s.anchor,
        active,
        &aliases,
        crate::core_launcher_release::current_image,
    )
    .map_err(|_| io::Error::other(Preflight("storage.launcher")))
}
pub(crate) fn open_data(uid: u32, create: bool) -> io::Result<(File, bool)> {
    let s = store()?;
    if !s.record.is_null() {
        return Ok((verify(&s.record["active"], uid)?, false));
    }
    Ok((app_data(selected_data_home(), uid, create)?, create))
}
fn identity(dir: &File) -> io::Result<(u64, u64)> {
    let m = dir.metadata()?;
    Ok((m.dev(), m.ino()))
}
fn disjoint(a: &Path, b: &Path) -> bool {
    !a.starts_with(b) && !b.starts_with(a)
}
// Even after a move the IPC/selector directory and the rollback copy remain
// launcher data. Never enlist them as game libraries or new move targets.
pub(crate) fn reserved(p: &Path) -> bool {
    STORE.get().is_some_and(|s| !disjoint(p, &s.anchor.join("nexus")))
        || previous().is_some_and(|root| !disjoint(p, &root))
}
// Only protect ancestors, not a removable game inside a legitimate library.
// Older retained copies outlive the one-step rollback record. Their original
// profile paths remain in aliases for existing desktop and Steam shortcuts.
pub(crate) fn contains_storage(folder: &Path) -> bool {
    STORE.get().is_some_and(|s| {
        s.anchor.join("nexus").starts_with(folder)
            || ["active", "previous"].iter().any(|key| {
                s.record[*key]["home"].as_str().is_some_and(|home| Path::new(home).join("nexus").starts_with(folder))
            })
            || s.record["aliases"].as_array().into_iter().flatten().filter_map(Value::as_str).any(|alias| {
                Path::new(alias).ancestors().find(|p| p.ends_with("nexus"))
                    .is_some_and(|root| root.starts_with(folder) && !matches!(root.try_exists(), Ok(false)))
            })
    })
}
#[derive(Debug)]
pub(crate) struct Target {
    pub root: PathBuf,
    parent: File,
    interrupted: Option<Value>,
    #[cfg(test)]
    limit: Option<u64>,
    #[cfg(test)]
    after_file: Option<fn(&Path)>,
}
impl Target {
    fn new(home: &Path, s: &Store, current: &Path) -> io::Result<Self> {
        let home = absolute(home.into()).ok_or_else(changed)?;
        let root = home.join("nexus");
        if reserved(&root) || !disjoint(&root, current) {
            return Err(changed());
        }
        let parent = open_parent(&home, s.uid)?;
        let mut target = Self {
            root,
            parent,
            interrupted: None,
            #[cfg(test)]
            limit: None,
            #[cfg(test)]
            after_file: None,
        };
        if fs::symlink_metadata(beneath(&target.parent).join("nexus")).is_ok() {
            let bytes = read_private(&s.control, &target.journal(), s.uid)?;
            let intent: Value = serde_json::from_slice(&bytes)?;
            if intent["prior"] != Self::prior(s)? || intent["target"]["home"] != json!(home) {
                return Err(changed());
            }
            if s.boot == Boot::First {
                if !intent["source"].is_null() {
                    return Err(changed());
                }
            } else if path(&intent["source"]["home"])?.join("nexus") != current
                || verify(&intent["source"], s.uid).is_err()
            {
                return Err(changed());
            }
            target.interrupted = Some(intent);
        }
        target.check(s.uid, 0)?;
        Ok(target)
    }
    fn journal(&self) -> String {
        format!(
            "publish-{:x}.json",
            Sha256::digest(self.root.as_os_str().as_encoded_bytes())
        )
    }
    fn prior(s: &Store) -> io::Result<String> {
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&s.record)?)))
    }
    fn home(&self) -> &Path {
        self.root.parent().unwrap()
    }
    fn check(&self, uid: u32, bytes: u64) -> io::Result<()> {
        if identity(&open_parent(self.home(), uid)?)? != identity(&self.parent)? {
            return Err(changed());
        }
        match (
            &self.interrupted,
            fs::symlink_metadata(beneath(&self.parent).join("nexus")),
        ) {
            (None, Err(e)) if e.kind() == io::ErrorKind::NotFound => (),
            (Some(intent), Ok(_)) => {
                let stale = verify(&intent["target"], uid)?;
                if copy::fingerprint(&stale, uid)? != intent["inventory"] {
                    return Err(changed());
                }
            }
            _ => return Err(io::ErrorKind::AlreadyExists.into()),
        }
        let stats = fstatvfs(&self.parent)?;
        require_exec(stats.flags())?;
        tempfile::NamedTempFile::new_in(beneath(&self.parent))?.close()?;
        let available = stats.blocks_available().saturating_mul(stats.fragment_size());
        #[cfg(test)]
        let available = self.limit.unwrap_or(available).min(available);
        if available < bytes.saturating_add(1024 * 1024) {
            return Err(io::ErrorKind::StorageFull.into());
        }
        Ok(())
    }
    fn stage(&self) -> io::Result<File> {
        Self::stage_in(&self.parent)
    }
    fn stage_in(parent: &File) -> io::Result<File> {
        // A retry builds a new tree, never adopting abandoned directory entries.
        let path = tempfile::Builder::new()
            .prefix(".nexus-copy-")
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir_in(beneath(parent))?
            .keep();
        directory(&path)
    }
    fn publish(&self, stage: &File, s: &Store, active: &Value, source: &Value) -> io::Result<Value> {
        // Persist an intent *before* publication. A crash between the two
        // renames must not make an unrelated directory eligible for reuse.
        // Never promote an interrupted snapshot: source saves may be newer.
        let inventory = copy::fingerprint(stage, s.uid)?;
        let intent = json!({"prior":Self::prior(s)?,"source":source,"target":active,"inventory":inventory});
        let mut file = tempfile::NamedTempFile::new_in(beneath(&s.control))?;
        file.write_all(&serde_json::to_vec(&intent)?)?;
        file.as_file().sync_all()?;
        s.check()?;
        self.check(s.uid, 0)?;
        let _lease = self.detach(s, source, None)?;
        file.persist(beneath(&s.control).join(self.journal()))?;
        s.control.sync_all()?;
        Self::publish_in(&self.parent, stage, self.home(), c"nexus")?;
        if identity(stage)? != identity(&app_data(self.home(), s.uid, false)?)? {
            return Err(changed());
        }
        Ok(inventory)
    }
    // Return only an authenticated, unselected publication to its original
    // private name. A crash here leaves its existing file receipts usable.
    fn detach(&self, s: &Store, source: &Value, name: Option<&str>) -> io::Result<Option<File>> {
        let Some(old) = &self.interrupted else { return Ok(None) };
        let saved: Value = serde_json::from_slice(&read_private(&s.control, &self.journal(), s.uid)?)?;
        if *old != saved || old["source"] != *source {
            return Err(changed());
        }
        let stale = verify(&old["target"], s.uid)?;
        let profile = layout(&old["target"])?.open(stale.try_clone()?, s.uid, false)?;
        profile.try_lock().map_err(|_| busy())?;
        let name = match name {
            Some(name) => name.to_owned(),
            None => format!(".nexus-copy-{}", nonce()?),
        };
        let leaf = std::ffi::CString::new(name.as_str())?;
        s.check()?;
        self.check(s.uid, 0)?;
        Self::publish_in(&self.parent, &stale, self.home(), &leaf)?;
        if identity(&stale)? != identity(&directory(&beneath(&self.parent).join(name))?)?
            || copy::fingerprint(&stale, s.uid)? != old["inventory"]
        {
            return Err(changed());
        }
        Ok(Some(profile))
    }
    fn publish_in(parent: &File, stage: &File, home: &Path, leaf: &std::ffi::CStr) -> io::Result<()> {
        let source = fs::read_link(beneath(stage))?;
        if source.parent() != Some(home) {
            return Err(changed());
        }
        let name = std::ffi::CString::new(source.file_name().ok_or_else(changed)?.as_encoded_bytes())?;
        let fd = parent.as_raw_fd();
        // Both components are relative to the captured directory. Never replace
        // even an empty directory racing the user's confirmation.
        if unsafe { nix::libc::renameat2(fd, name.as_ptr(), fd, leaf.as_ptr(), nix::libc::RENAME_NOREPLACE) } != 0 {
            return Err(io::Error::last_os_error());
        }
        parent.sync_all()
    }
}
pub(crate) fn target(home: &Path) -> io::Result<Target> {
    if !disjoint(&home.join("nexus"), &application_root()?) {
        return Err(changed());
    }
    Target::new(home, store()?, &instance_data_directory()?)
}
fn first(
    s: &Store,
    target: Option<&Target>,
    games: &str,
    choice: Option<&crate::core_game_libraries::SetupFolder>,
) -> io::Result<()> {
    if s.boot != Boot::First {
        return Err(changed());
    }
    s.exclusive(|| {
        let local = app_data(&s.anchor, s.uid, false)?;
        for layout in [ProfileLayout::Standard, ProfileLayout::InitialAppImage] {
            if !matches!(layout.open(local.try_clone()?,s.uid,false), Err(e) if e.kind()==io::ErrorKind::NotFound) {
                return Err(changed());
            }
        }
        let home = target.map_or(s.anchor.as_path(), Target::home);
        let data = home.join("nexus");
        let profile = data.join("profile");
        if target.is_some() {
            check_launchers(s, &profile)?;
        }
        let folder = crate::core_game_libraries::check_setup_folder(&profile, games, s.uid)?;
        if let Some(selected) = choice {
            selected.recheck(&folder)?;
        }
        if Path::new(games) != profile.join("Games") && !disjoint(&data, Path::new(games)) {
            return Err(changed());
        }
        let stage = if let Some(t) = target {
            t.check(s.uid, 0)?;
            t.stage()?
        } else {
            require_exec(fstatvfs(&local)?.flags())?;
            local
        };
        // A failed attempt must not turn a clean first run into an existing
        // profile, including when the user chose the default XDG location.
        let dir = if target.is_none() {
            Target::stage_in(&stage)?
        } else {
            ProfileLayout::Standard.open(stage.try_clone()?, s.uid, true)?
        };
        dir.try_lock().map_err(|_| busy())?;
        crate::core_game_libraries::finish_setup(&profile, &dir, s.uid, folder)?;
        if target.is_none() {
            dir.sync_all()?;
            Target::publish_in(&stage, &dir, &data, c"profile")?;
            if identity(&dir)? != identity(&ProfileLayout::Standard.open(stage.try_clone()?, s.uid, false)?)? {
                return Err(changed());
            }
        }
        let active = identify(home, &stage, ProfileLayout::Standard, s.uid)?;
        stage.sync_all()?;
        if let Some(t) = target {
            check_launchers(s, &profile)?;
            t.publish(&stage, s, &active, &Value::Null)?;
        }
        s.commit(active, Value::Null)
    })
}
pub(crate) fn setup(
    target: Option<&Target>,
    games: &str,
    choice: Option<&crate::core_game_libraries::SetupFolder>,
) -> io::Result<()> {
    first(store()?, target, games, choice)
}
pub(crate) enum Plan {
    Copy(copy::Review),
    Rollback,
}
impl Plan {
    pub(crate) fn preview(target: Target) -> io::Result<Self> {
        Ok(Self::Copy(copy::Review::new(store()?, app_paths(), target)?))
    }
    pub(crate) fn apply(self) -> io::Result<()> {
        match self {
            Self::Rollback => store()?.rollback(),
            Self::Copy(review) => review.apply(store()?, app_paths()),
        }
    }
}
