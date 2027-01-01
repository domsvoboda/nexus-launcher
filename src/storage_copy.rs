//! Copy only a stopped profile. Inventory and copying use the same no-follow
//! descriptor walk. No Wine link (in particular dosdevices/z:) is traversed.
use super::*;
#[path = "storage_resume.rs"]
mod resume;
use crate::core_install_state::evidence::mount_id;
use std::{
    collections::HashMap,
    fs::Metadata,
    os::unix::fs::{symlink, PermissionsExt},
};

pub(crate) struct Review {
    pub source: PathBuf,
    pub target: Target,
    pub bytes: u64,
    pub games: u64,
    pub reusable: u64,
    pub resuming: bool,
    cache: resume::Cache,
    root_id: (u64, u64),
    profile_id: (u64, u64),
}
impl Review {
    pub(super) fn new(s: &Store, paths: &AppPaths, target: Target) -> io::Result<Self> {
        if s.boot != Boot::Normal {
            return Err(changed());
        }
        let source = paths.data_home.join("nexus");
        let root = app_data(&paths.data_home, s.uid, false)?;
        let profile = paths.layout.open(root.try_clone()?, s.uid, false)?;
        let root_id = identity(&root)?;
        let profile_id = identity(&profile)?;
        let cache = resume::Cache::load(s, &target, &root, paths.layout)?;
        let mut review = Self {
            resuming: cache.present() || target.interrupted.is_some(),
            reusable: 0,
            cache,
            source,
            target,
            bytes: 0,
            games: 0,
            root_id,
            profile_id,
        };
        review.validate(s, paths, &root, &profile)?;
        let scan = Walk::run(&review, paths, s.uid, &root, None)?;
        review.bytes = scan.bytes;
        review.games = scan.games;
        review.reusable = scan.reused;
        review.target.check(s.uid, review.bytes - scan.reused)?;
        Ok(review)
    }
    fn validate(&mut self, s: &Store, paths: &AppPaths, root: &File, profile: &File) -> io::Result<()> {
        s.check()?;
        if !s.record.is_null() {
            verify(&s.record["active"], s.uid)?;
        }
        if !disjoint(&self.source, &self.target.root)
            || identity(root)? != self.root_id
            || identity(profile)? != self.profile_id
            || identity(&app_data(&paths.data_home, s.uid, false)?)? != self.root_id
            || existing_layout(&paths.data_home, s.uid)? != paths.layout
        {
            return Err(changed());
        }
        check_launchers(s, &paths.layout.path(&self.source))?;
        // Imported game IDs are hashes of their *absolute* paths. Changing
        // one would orphan its prefix and shortcuts even without DLC.
        let state = crate::core::read_state(profile, s.uid)?;
        if state["games"].as_array().into_iter().flatten().any(|game| {
            game["origin"] == "import"
                && game["path"]
                    .as_str()
                    .is_some_and(|p| Path::new(p).starts_with(&self.source))
        }) || crate::core_import_content::bound_to_storage(profile, &self.source)?
        {
            return Err(io::Error::other(Preflight("storage.bound_import")));
        }
        // A later uninstall owns the entire imported directory, including new
        // descendants. Reject this target, not a sibling on the same drive.
        if state["games"].as_array().into_iter().flatten().any(|game| {
            game["origin"] == "import" && game["path"].as_str().map(Path::new)
                .is_some_and(|p| p.is_absolute() && self.target.root.starts_with(p))
        }) {
            return Err(changed());
        }
        let current = paths.layout.path(&self.source);
        let libraries = crate::core_game_libraries::projection(&current, Some(profile), s.uid)?;
        // Removing a library in Settings leaves its install receipts live.
        // A data root overlapping that library would invalidate those bindings.
        let recorded = crate::core_install_state::recorded_destinations(&current, profile, s.uid)?;
        // Old receipts without a verified uninstall must not fail only after
        // copying the entire library. Check presence now; relocation still
        // verifies the exact original identity before rebinding anything.
        let builtin = current.join("Games");
        let mut local = recorded.iter().filter(|p| p.parent() == Some(&builtin)).peekable();
        if local.peek().is_some() {
            let unavailable = || io::Error::other(Preflight("storage.failed"));
            let games = crate::core_game_libraries::builtin_directory(profile, s.uid).map_err(|_| unavailable())?;
            for path in local {
                let name = path.file_name().ok_or_else(unavailable)?;
                fs::symlink_metadata(beneath(&games).join(name)).map_err(|_| unavailable())?;
            }
        }
        // A receipt proves ownership at copy time, not continued inactivity.
        // Re-read bindings both at preview and under the exclusive profile
        // lease, before crediting space or renaming even one old file.
        let library = |root: &Path| {
            libraries["locations"].as_array().into_iter().flatten().any(|item| {
                item["id"] != "default" && item["path"].as_str().is_some_and(|p| !disjoint(Path::new(p), root))
            }) || recorded.iter().filter_map(|p| p.parent()).any(|p| !disjoint(p, root))
        };
        let in_use = |root: &Path| -> io::Result<bool> {
            let overlaps = |v: &Value| {
                v.as_str()
                    .is_some_and(|p| Path::new(p).is_absolute() && !disjoint(Path::new(p), root))
            };
            let inside = |v: &Value| v.as_str().is_some_and(|p| Path::new(p).starts_with(root));
            let bound = |row: &Value| {
                let context = &row["importedRuntimeContext"];
                overlaps(&row["path"])
                    || inside(&row["executable"])
                    || overlaps(&row["runtimePrefixDataRoot"])
                    || overlaps(&context["dataRoot"])
                    || overlaps(&context["runtimeRoot"])
                    || inside(&context["winePath"])
                    || inside(&context["home"])
            };
            Ok(library(root)
                || state["games"].as_array().is_some_and(|rows| rows.iter().any(bound))
                || state["gamePreferences"]
                    .as_object()
                    .is_some_and(|rows| rows.values().any(bound))
                || ["runtimeRoot", "winePath", "installRoot"]
                    .iter()
                    .any(|key| inside(&state["settings"][*key]))
                || crate::core_import_content::bound_to_storage(profile, root)?)
        };
        if library(&self.target.root) || (self.target.interrupted.is_some() && in_use(&self.target.root)?) {
            return Err(changed());
        }
        self.cache.exclude_live(self.target.home(), in_use)?;
        Ok(())
    }
    pub(super) fn apply(self, s: &Store, paths: &AppPaths) -> io::Result<()> {
        self.apply_with(s, paths, || Ok(()))
    }
    pub(super) fn apply_with(
        mut self,
        s: &Store,
        paths: &AppPaths,
        after_publish: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        s.exclusive(|| {
            let root = app_data(&paths.data_home, s.uid, false)?;
            let profile = paths.layout.open(root.try_clone()?, s.uid, false)?;
            profile.try_lock().map_err(|_| busy())?;
            self.validate(s, paths, &root, &profile)?;
            let original = identify(&paths.data_home, &root, paths.layout, s.uid)?;
            let mut before = Walk::run(&self, paths, s.uid, &root, None)?;
            // Recompute after shutdown; a new game or a larger transfer needs
            // a new review. Small profile journals can settle during shutdown.
            if before.games != self.games || before.bytes > self.bytes.saturating_add(1024 * 1024) {
                return Err(changed());
            }
            self.target.check(s.uid, before.bytes - before.reused)?;
            let _lease = self.cache.detach(&mut self.target, s, &original)?;
            let stage = self.target.stage()?;
            let journal = resume::Journal::begin(s, &self.target, &original, &stage)?;
            let copied = Walk::run(&self, paths, s.uid, &root, Some((&stage, &journal)))?;
            if copied != before {
                return Err(changed());
            }
            // From here on revalidate the source independently of the files
            // just moved from the interrupted stage.
            self.cache = resume::Cache::default();
            before.reused = 0;
            let dest = paths.layout.open(stage.try_clone()?, s.uid, false)?;
            let next = paths.layout.path(&self.target.root);
            rebind_state(&profile, &dest, s.uid, &self.source, &self.target.root)?;
            crate::core_install_state::relocate_builtin(&profile, &dest, &next, s.uid)?;
            crate::core_install_queue::installed_update::relocate_builtin(&profile, &dest, &next, s.uid)?;
            let active = identify(self.target.home(), &stage, paths.layout, s.uid)?;
            dest.sync_all()?;
            stage.sync_all()?;
            self.validate(s, paths, &root, &profile)?;
            if Walk::run(&self, paths, s.uid, &root, None)? != before {
                return Err(changed());
            }
            let published = self.target.publish(&stage, s, &active, &original)?;
            after_publish()?;
            // A publication is not a commit. Reject edits on either side of
            // that window even if the directory markers are still valid.
            if fingerprint(&verify(&active, s.uid)?, s.uid)? != published
                || Walk::run(&self, paths, s.uid, &root, None)? != before
            {
                return Err(changed());
            }
            verify(&original, s.uid)?;
            check_launchers(s, &paths.layout.path(&self.source))?;
            s.commit(active, original)
        })
    }
}

fn rebase(old: &Path, new: &Path, p: &Path) -> PathBuf {
    match p.strip_prefix(old) {
        Ok(suffix) if suffix.components().all(|c| matches!(c, Component::Normal(_))) => {
            if suffix.as_os_str().is_empty() {
                new.into()
            } else {
                new.join(suffix)
            }
        }
        _ => p.into(),
    }
}
// Only collapse _leading_ parent components, which point into directories
// already opened without following links. Never simplify "foo/.." through
// a possible symlink. After crossing the root retain the original absolute
// base rather than accidentally redirecting a Wine drive to the new disk.
fn relocate_link(old: &Path, new: &Path, parent: &Path, link: &Path) -> io::Result<PathBuf> {
    if link.is_absolute() {
        if link.starts_with(old) && link.components().any(|c| c == Component::ParentDir) {
            return Err(changed());
        }
        return Ok(rebase(old, new, link));
    }
    let mut base = old.join(parent);
    let mut rest = link.components();
    while let Some(c) = rest.clone().next() {
        match c {
            Component::CurDir => (),
            Component::ParentDir => {
                base.pop();
            }
            _ => break,
        }
        rest.next();
    }
    if !base.starts_with(old) {
        let external = base.join(rest.as_path());
        if !external.starts_with(old) {
            return Ok(external);
        }
        return relocate_link(old, new, parent, &external);
    }
    if rest.any(|c| c == Component::ParentDir) {
        return Err(changed());
    }
    Ok(link.into())
}
fn rebind_state(source: &File, dest: &File, uid: u32, old: &Path, new: &Path) -> io::Result<()> {
    let mut state = crate::core::read_state(source, uid)?;
    let original = state.clone();
    let fields = |row: &mut Value, keys: &[&str]| {
        for key in keys {
            if let Some(value) = row.get_mut(*key) {
                if let Some(p) = value.as_str() {
                    *value = json!(rebase(old, new, Path::new(p)));
                }
            }
        }
    };
    if let Some(settings) = state.get_mut("settings") {
        fields(settings, &["runtimeRoot", "winePath", "installRoot"]);
    }
    let game = |row: &mut Value| -> io::Result<()> {
        if let Some(p) = row["path"].as_str().map(Path::new).filter(|p| p.starts_with(old)) {
            let rel = p.strip_prefix(old).map_err(|_| changed())?;
            if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
                return Err(changed());
            }
            if row["origin"] == "import" {
                return Err(io::Error::other(Preflight("storage.bound_import")));
            }
        }
        fields(row, &["runtimePrefixDataRoot", "path", "executable"]);
        if let Some(context) = row.get_mut("importedRuntimeContext") {
            fields(context, &["dataRoot", "runtimeRoot", "winePath", "home"]);
        }
        Ok(())
    };
    if let Some(games) = state.get_mut("games").and_then(Value::as_array_mut) {
        for row in games {
            game(row)?;
        }
    }
    if let Some(prefs) = state.get_mut("gamePreferences").and_then(Value::as_object_mut) {
        for row in prefs.values_mut() {
            game(row)?;
        }
    }
    if state != original {
        crate::core_import::save(dest, &state)?;
    }
    if crate::core::read_state(dest, uid)? != state {
        return Err(changed());
    }
    Ok(())
}

#[derive(Default, PartialEq, Eq)]
struct Inventory {
    bytes: u64,
    games: u64,
    reused: u64,
    digest: [u8; 32],
}
struct Walk<'a> {
    review: Option<&'a Review>,
    uid: u32,
    mount: u64,
    builtin: PathBuf,
    digest: Sha256,
    size: Inventory,
    links: HashMap<(u64, u64), PathBuf>,
    stage: Option<&'a File>,
    journal: Option<&'a resume::Journal>,
}
/// Include even the marker and IPC-like names when authenticating an
/// interrupted publication. A rename changes only the root's ctime.
pub(super) fn fingerprint(root: &File, uid: u32) -> io::Result<Value> {
    let mut walk = Walk {
        review: None,
        uid,
        mount: mount_id(root)?,
        builtin: PathBuf::new(),
        digest: Sha256::new(),
        size: Inventory::default(),
        links: HashMap::new(),
        stage: None,
        journal: None,
    };
    let m = root.metadata()?;
    walk.visit(root, None, Path::new(""))?;
    check_open(root, &m, walk.mount)?;
    Ok(json!({"root":&stamp(&m)[..6],"tree":format!("{:x}",walk.digest.finalize())}))
}
fn stamp(m: &Metadata) -> [u64; 8] {
    [
        m.dev(),
        m.ino(),
        m.mode() as u64,
        m.len(),
        m.mtime() as u64,
        m.mtime_nsec() as u64,
        m.ctime() as u64,
        m.ctime_nsec() as u64,
    ]
}
fn check_open(f: &File, m: &Metadata, mount: u64) -> io::Result<()> {
    if stamp(&f.metadata()?) != stamp(m) || mount_id(f)? != mount {
        return Err(changed());
    }
    Ok(())
}
fn finish_file(f: &File, m: &Metadata) -> io::Result<()> {
    f.set_modified(m.modified()?)?;
    f.set_permissions(fs::Permissions::from_mode(m.mode() & 0o777))?;
    f.sync_all()
}
fn transfer(input: &File, out: &Path, m: &Metadata, rel: &Path, journal: &resume::Journal) -> io::Result<()> {
    let (mut dst, unnamed) = resume::output(out)?;
    let mut buf = vec![0; 256 * 1024];
    let mut hasher = Sha256::new();
    let mut read = input.take(m.len());
    loop {
        let n = read.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        dst.write_all(&buf[..n])?;
    }
    if dst.metadata()?.len() != m.len() || stamp(&input.metadata()?) != stamp(m) {
        return Err(changed());
    }
    resume::finish(dst, unnamed, m, hasher.finalize().into(), rel, out, journal)
}
impl<'a> Walk<'a> {
    fn run(
        review: &'a Review,
        paths: &AppPaths,
        uid: u32,
        root: &File,
        output: Option<(&'a File, &'a resume::Journal)>,
    ) -> io::Result<Inventory> {
        let stage = output.map(|(stage, _)| stage);
        let mut walk = Self {
            review: Some(review),
            uid,
            mount: mount_id(root)?,
            builtin: paths.layout.path(Path::new("")).join("Games"),
            digest: Sha256::new(),
            size: Inventory::default(),
            links: HashMap::new(),
            stage,
            journal: output.map(|(_, journal)| journal),
        };
        walk.visit(root, stage, Path::new(""))?;
        walk.size.digest = walk.digest.finalize().into();
        Ok(walk.size)
    }
    fn visit(&mut self, src: &File, dst: Option<&File>, relative: &Path) -> io::Result<()> {
        if relative.components().count() > 256 {
            return Err(changed());
        }
        let mut names = fs::read_dir(beneath(src))?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        names.sort_unstable();
        for name in names {
            if self.review.is_some() && relative.as_os_str().is_empty() && (name == CONTROL || name == "instances")
            {
                continue;
            }
            let rel = relative.join(&name);
            if self.review.is_some() && name == ID && relative == self.builtin.parent().unwrap() {
                continue;
            }
            let path = beneath(src).join(&name);
            let out = dst.map(|d| beneath(d).join(&name));
            let m = fs::symlink_metadata(&path)?;
            if m.uid() != self.uid
                || m.dev() != src.metadata()?.dev()
                || (!m.is_symlink() && m.mode() & 0o6002 != 0)
            {
                return Err(changed());
            }
            self.digest.update(rel.as_os_str().as_encoded_bytes());
            self.digest.update([0]);
            for field in stamp(&m) {
                self.digest.update(field.to_le_bytes());
            }
            if m.is_symlink() {
                let link = fs::read_link(&path)?;
                self.digest.update(link.as_os_str().as_encoded_bytes());
                self.digest.update([0]);
                let Some(review) = self.review else { continue };
                let link = relocate_link(&review.source, &review.target.root, relative, &link)?;
                if let Some(out) = out {
                    symlink(&link, &out)?;
                    if fs::read_link(&out)? != link {
                        return Err(changed());
                    }
                }
            } else if m.is_dir() {
                let dir = directory(&path)?;
                check_open(&dir, &m, self.mount)?;
                let next = out
                    .map(|p| {
                        fs::DirBuilder::new().mode(0o700).create(&p)?;
                        directory(&p)
                    })
                    .transpose()?;
                self.visit(&dir, next.as_ref(), &rel)?;
                check_open(&dir, &m, self.mount)?;
                if let Some(next) = next {
                    if relative == Path::new("compatdata") {
                        crate::core_save_import::relocate_pending(&dir, &next, &name, self.uid)?;
                    }
                    finish_file(&next, &m)?;
                }
            } else if m.is_file() {
                let id = (m.dev(), m.ino());
                if m.nlink() > 1 {
                    if let Some(first) = self.links.get(&id) {
                        if let (Some(stage), Some(out)) = (self.stage, out.as_ref()) {
                            let original = beneath(stage).join(first);
                            fs::hard_link(&original, out)?;
                            if fs::symlink_metadata(original)?.ino() != fs::symlink_metadata(out)?.ino() {
                                return Err(changed());
                            }
                        }
                        continue;
                    }
                    self.links.insert(id, rel.clone());
                }
                self.size.bytes = self.size.bytes.checked_add(m.len()).ok_or_else(changed)?;
                if rel.starts_with(&self.builtin) {
                    self.size.games += m.len();
                }
                if let Some(review) = self.review {
                    if let Some(loan) = review.cache.matching(&rel, &path, &m, self.mount)? {
                        self.size.reused += m.len();
                        if let Some(out) = out {
                            loan.install(&rel, &out, self.journal.ok_or_else(changed)?)?;
                            #[cfg(test)]
                            if let Some(hook) = review.target.after_file {
                                hook(&rel);
                            }
                        }
                        continue;
                    }
                }
                if let Some(out) = out {
                    let input = OpenOptions::new()
                        .read(true)
                        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
                        .open(path)?;
                    check_open(&input, &m, self.mount)?;
                    transfer(&input, &out, &m, &rel, self.journal.ok_or_else(changed)?)?;
                    #[cfg(test)]
                    if let Some(hook) = self.review.and_then(|r| r.target.after_file) {
                        hook(&rel);
                    }
                }
            } else {
                return Err(changed());
            }
        }
        Ok(())
    }
}
