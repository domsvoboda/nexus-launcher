//! Confirm the exact installation directory, not a snapshot of its contents.
//! Legacy checkpoint adoption still requires a separate read-only inventory.
use crate::{
    core::{beneath, descend, invalid, profile_directory},
    core_install_state::evidence::mount_id,
};
#[path = "core_game_trash.rs"]
mod trash;
pub(crate) use trash::forward as forward_trash_home;

use serde_json::{json, Value};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const PREVIEW: &str = "game-removal-preview";
pub(crate) const DELETE: &str = "delete-game-files";
const LOCK: &str = ".nexus-streaming.lock";
const LIMIT: u64 = 200_000;
const MAX_BYTES: u64 = 4 * 1024_u64.pow(4);
const PROTECTED_FOLDER:&str="The folder contains saved data or personal files; only library removal is available";

fn absolute(value: &Value) -> Option<&Path> {
    value
        .as_str()
        .filter(|s| s.len() <= 4096 && !s.chars().any(char::is_control))
        .map(Path::new)
        .filter(|path| path.is_absolute())
}
fn overlaps(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}
// Compare registered prefix locations, not folder names in the game payload.
fn covers_prefix(view: &Value, path: &Path) -> bool {
    use crate::core_prefix::Identity;
    view["games"].as_array().into_iter().flatten().any(|row| {
        let Some(id) = row["id"].as_str() else { return false; };
        let data = absolute(&row["runtimePrefixDataRoot"])
            .or_else(|| absolute(&row["importedRuntimeContext"]["dataRoot"]))
            .or_else(|| absolute(&row["importedRuntimeContext"]["runtimeRoot"]).and_then(Path::parent))
            .or_else(|| absolute(&view["settings"]["runtimeRoot"]).and_then(Path::parent));
        let Some(data) = data else { return false; };
        let identity = Identity::parse(&row["runtimePrefixIdentity"]).unwrap_or(Identity::Game);
        identity.paths(data, id).is_ok_and(|paths| {
            overlaps(path, &paths.compatibility) || overlaps(path, &paths.legacy_wine)
        })
    })
}
#[derive(Default, Debug, PartialEq, Eq)]
struct Totals {
    entries: u64,
    files: u64,
    bytes: u64,
}
#[derive(PartialEq, Eq)]
struct Stamp(u64, u64, u32, i64, i64, i64, i64);
impl Stamp {
    fn of(m: &Metadata) -> Self {
        Self(
            m.dev(),
            m.ino(),
            m.mode(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    }
}
struct Scan {
    owner: u32,
    dev: u64,
    mount: u64,
    until: Instant,
    totals: Totals,
    protect_user_data: bool,
    identities: Vec<String>,
}
pub(crate) fn verify_legacy_checkpoint_tree(root:&File,owner:u32)->io::Result<()> {
    Scan::review(root,owner,true).map(|_|())
}
impl Scan {
    fn inventory(dir: &File, owner: u32) -> io::Result<Totals> {Ok(Self::review(dir,owner,false)?.0)}
    fn review(dir: &File, owner: u32, protect_user_data: bool) -> io::Result<(Totals,u64)> {
        let mut scan = Self {
            owner,
            dev: dir.metadata()?.dev(),
            mount: mount_id(dir)?,
            until: Instant::now() + Duration::from_secs(5),
            totals: Totals::default(), protect_user_data, identities:Vec::new(),
        };
        scan.walk(dir, 0)?;
        scan.identities.sort_unstable();
        use std::hash::{Hash,Hasher};
        let mut proof=std::collections::hash_map::DefaultHasher::new();
        scan.identities.hash(&mut proof);
        Ok((scan.totals,proof.finish()))
    }
    fn walk(&mut self, dir: &File, depth: u32) -> io::Result<()> {
        if depth > 40 || Instant::now() >= self.until || mount_id(dir)? != self.mount {
            return Err(invalid(
                "The folder is too large to review or contains a mounted directory",
            ));
        }
        let before = Stamp::of(&dir.metadata()?);
        for item in fs::read_dir(beneath(dir))? {
            self.totals.entries += 1;
            if self.totals.entries > LIMIT || Instant::now() >= self.until {
                return Err(invalid(
                    "The installation folder inventory exceeded its review limit",
                ));
            }
            let name = item?.file_name();
            let info = fs::symlink_metadata(beneath(dir).join(&name))?;
            if self.protect_user_data {
                let label=name.to_str().filter(|s|!s.chars().any(char::is_control)).ok_or_else(||invalid("The folder contains an unsafe name"))?;
                if protected_name(label) {return Err(invalid(PROTECTED_FOLDER));}
                if info.is_file() {
                    let fd=OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW|nix::libc::O_NONBLOCK).open(beneath(dir).join(&name))?;
                    if mount_id(&fd)?!=self.mount || Stamp::of(&fd.metadata()?)!=Stamp::of(&info) {
                        return Err(invalid("The folder contains a mount or changed file"));
                    }
                }
                let parent=dir.metadata()?;
                self.identities.push(format!("{}:{label}:{}:{}:{}:{}:{}",parent.ino(),info.ino(),info.len(),info.mode(),info.mtime(),info.mtime_nsec()));
            }
            if info.uid() != self.owner || info.dev() != self.dev || info.mode() & 0o022 != 0 {
                return Err(invalid(
                    "The installation folder contains an unowned or shared entry",
                ));
            }
            if info.is_dir() {
                let child = descend(dir.try_clone()?, Path::new(&name), Some(self.owner))?;
                if Stamp::of(&child.metadata()?) != Stamp::of(&info) {
                    return Err(invalid("The installation folder changed during review"));
                }
                self.walk(&child, depth + 1)?;
            } else if info.is_file() && info.nlink() == 1 {
                self.totals.files += 1;
                self.totals.bytes = self
                    .totals
                    .bytes
                    .checked_add(info.len())
                    .filter(|n| *n <= MAX_BYTES)
                    .ok_or_else(|| invalid("The installation folder is too large to review"))?;
            } else {
                return Err(invalid(
                    "The installation folder contains a link or special file",
                ));
            }
        }
        if Stamp::of(&dir.metadata()?) != before {
            return Err(invalid("The installation folder changed during review"));
        }
        Ok(())
    }
}

struct Target {
    profile: File,
    owner: u32,
    folder: File,
    parent: crate::core_game_libraries::Location,
    game: Value,
    path: PathBuf,
}
fn target(profile: &Path, id: &str, view: &Value) -> io::Result<(Value, Option<Target>)> {
    if !crate::game_shortcuts::valid_id(id) {
        return Err(invalid("Choose a saved game"));
    }
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = profile_directory(profile, owner)?;
    let games = view["games"]
        .as_array()
        .ok_or_else(|| invalid("The saved library is unavailable"))?;
    let game = games
        .iter()
        .find(|row| row["id"] == id)
        .ok_or_else(|| invalid("The saved game is unavailable"))?;
    let path =
        absolute(&game["path"]).ok_or_else(|| invalid("The saved game folder is unavailable"))?;
    let result = json!({"id":id,"path":path,"kind":"library-only"});
    if game["origin"] == "import" || game.get("offerProductId").is_none() {
        return Ok((result, None));
    }
    if game["installState"] != "ready" {
        return Err(invalid(
            "Finish the interrupted installation update before reviewing this folder",
        ));
    }
    if covers_prefix(view, path) { return Err(invalid(PROTECTED_FOLDER)); }
    if games
        .iter()
        .filter(|row| row["id"] != id)
        .filter_map(|row| absolute(&row["path"]))
        .any(|other| overlaps(path, other))
    {
        return Err(invalid(
            "This installation folder overlaps another saved game",
        ));
    }
    if view["downloads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            matches!(
                row["status"].as_str(),
                Some("queued" | "running" | "paused")
            )
        })
        .any(|row| {
            row["id"] == id
                || row["gameId"] == id
                || absolute(&row["destination"]).is_some_and(|other| overlaps(path, other))
        })
    {
        return Err(invalid(
            "Finish or cancel the pending installation or add-on before reviewing this folder",
        ));
    }
    if !game["removalIdentity"].is_string() { return Ok((result, None)); }
    let (receipt, target) = crate::core_install_state::bound_parent(&dir, owner, id)?;
    if receipt["base"] != game["storeId"]
        || receipt["offer"] != game["offerProductId"]
        || receipt["library"] != game["library"]
        || fs::read_link(beneath(&target))? != PathBuf::from(path)
    {
        return Err(invalid("The installation directory changed"));
    }
    let owner_boundary =
        crate::core_game_libraries::recorded(profile, &dir, owner, &receipt["library"])?;
    if mount_id(&owner_boundary.dir)? != mount_id(&target)? {
        return Err(invalid(
            "The installation folder is mounted separately from its library",
        ));
    }
    let target = Target {
        profile: dir,
        owner,
        folder: target,
        parent: owner_boundary,
        game: game.clone(),
        path: path.to_owned(),
    };
    Ok((result, Some(target)))
}

pub(crate) fn preview(profile: &Path, id: &str) -> io::Result<Value> {
    let view = crate::core::snapshot_including_hidden(profile)?;
    if let Some(game)=imported_game(&view,id) {
        let mut result=json!({"id":id,"path":game["path"],"kind":"library-only"});
        if let Ok(folder) = imported_folder(profile, game, &view) {
            result["kind"] = "installation-folder".into();
            result["deleteReview"] = folder.token.into();
        }
        return Ok(result);
    }
    let (mut result, target) = target(profile, id, &view)?;
    if let Some(target) = target {
        if target.lock().is_ok() {
            result["kind"] = "installation-folder".into();
            result["deleteReview"] = target.review()?;
        }
    }
    Ok(result)
}

impl Target {
    fn review(&self) -> io::Result<Value> {
        let id = self.game["id"]
            .as_str()
            .ok_or_else(|| invalid("The saved game identifier is unavailable"))?;
        let current = crate::core_install_state::receipt_version(&self.profile, self.owner, id)?;
        if self.game["removalIdentity"] != current { return Err(invalid("The installation record changed")); }
        Ok(json!(current))
    }
    fn lock(&self) -> io::Result<File> {
        let lock = OpenOptions::new()
            .read(true)
            .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
            .open(beneath(&self.folder).join(LOCK))?;
        let m = lock.metadata()?;
        if !m.is_file()
            || m.len() != 0
            || m.nlink() != 1
            || m.uid() != self.owner
            || m.mode() & 0o022 != 0
            || mount_id(&lock)? != mount_id(&self.folder)?
        {
            return Err(invalid("The installation lock could not be verified"));
        }
        lock.try_lock().map_err(|_| {
            invalid("Close the game or finish its installation before deleting its files")
        })?;
        Ok(lock)
    }
}

fn protected_name(name:&str)->bool {
    let name=name.to_ascii_lowercase();
    matches!(name.as_str(),"save"|"saves"|"saved games"|"savedgames"|"userdata"|"compatdata"|"pfx"|"mods"|".git"|".ssh"|".config")
        || [".sav",".save",".savegame",".kdbx"].iter().any(|suffix|name.ends_with(suffix))
}
fn imported_game<'a>(view: &'a Value, id: &str) -> Option<&'a Value> {
    view["games"].as_array()?.iter().find(|row| row["id"] == id && row["origin"] == "import")
}

pub(crate) fn folder_identity(path: &Path, folder: &File, import: Option<&Value>) -> io::Result<String> {
    use std::hash::{Hash, Hasher};
    // Both the library projection and the locked confirmation use this path.
    if crate::app_paths::storage::contains_storage(path) { return Err(invalid(PROTECTED_FOLDER)); }
    let mut location = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut location);
    if let Some(game) = import {
        // Import IDs are path-derived. A different game can reuse this inode.
        game["storeId"].as_str().hash(&mut location);
        game["packageName"].as_str().hash(&mut location);
    }
    let meta = folder.metadata()?;
    Ok(format!("{}:{}:{}:{}", meta.dev(), meta.ino(), mount_id(folder)?, location.finish()))
}
struct FolderReview {path:PathBuf, parent:File, folder:File, leaf:String, token:String}
fn reviewed_folder(path:PathBuf,folder:File,owner:u32)->io::Result<FolderReview> {
    checked_folder(path, folder, owner, None)
}
fn checked_folder(path:PathBuf,folder:File,owner:u32,import:Option<&Value>)->io::Result<FolderReview> {
    let forbidden = if import.is_some() { crate::core::GAME_DATA_FORBIDDEN } else { 0o022 };
    let parent_path=path.parent().ok_or_else(||invalid("Choose a game folder, not a storage root"))?;
    let parent=descend(crate::core::directory(Path::new("/"))?,parent_path.strip_prefix("/").map_err(|_|invalid("Invalid game folder"))?,None)?;
    let leaf=path.file_name().and_then(|p|p.to_str()).filter(|s|(import.is_some() || s.len()<=100)&&!s.starts_with('.')&&!s.chars().any(char::is_control)).ok_or_else(||invalid("Unsafe installation folder name"))?.to_owned();
    let meta=folder.metadata()?;
    if meta.uid()!=owner || meta.mode()&forbidden!=0 || mount_id(&folder)?!=mount_id(&parent)?
        || fs::read_link(beneath(&folder))?!=path || fs::read_link(beneath(&parent))?!=parent_path {
        return Err(invalid("The game folder is shared, mounted separately, or changed during review"));
    }
    let token = folder_identity(&path, &folder, import)?;
    Ok(FolderReview{path,parent,folder,leaf,token})
}
fn imported_folder(profile:&Path,game:&Value,state:&Value)->io::Result<FolderReview> {
    let path=absolute(&game["path"]).ok_or_else(||invalid("The imported installation has no folder"))?.to_owned();
    // The fresh all-games view already checked the manifest and import identity.
    let expected = game["removalIdentity"].as_str().ok_or_else(||
        invalid("The imported game folder or manifest changed. Reimport it before deleting."))?;
    let homes=[std::env::var_os("HOME").map(PathBuf::from),absolute(&state["settings"]["runtimeRoot"]).map(Path::to_owned),
        absolute(&state["settings"]["dataRoot"]).map(Path::to_owned)];
    if covers_prefix(state, &path) { return Err(invalid(PROTECTED_FOLDER)); }
    if overlaps(&path,profile) || homes.iter().flatten().any(|p|p.starts_with(&path))
        || state["gameLibraries"]["locations"].as_array().into_iter().flatten().filter_map(|row|absolute(&row["path"])).any(|p|p.starts_with(&path))
        || state["games"].as_array().into_iter().flatten().any(|row|row["id"]!=game["id"]&&absolute(&row["path"]).is_some_and(|p|overlaps(p,&path)))
        || state["downloads"].as_array().into_iter().flatten().any(|row|absolute(&row["destination"]).is_some_and(|p|overlaps(p,&path))) {
        return Err(invalid("The imported game is not a separate installation folder"));
    }
    let owner=fs::metadata("/proc/self")?.uid();
    let folder=descend(crate::core::directory(Path::new("/"))?,path.strip_prefix("/").map_err(|_|invalid("Invalid folder"))?,None)?;
    // Completed game data may be group-writable. Download stages stay private.
    let target = checked_folder(path, folder, owner, Some(game))?;
    if target.token != expected { return Err(invalid("The imported game folder changed")); }
    Ok(target)
}
impl FolderReview {
    fn delete(&self)->io::Result<()> {
        delete_owned(&self.parent,&self.folder,&self.leaf,&self.path,||Ok(()))
    }
}
pub(crate) const DOWNLOAD_OPTIONS:&str="download-cancel-options";
#[cfg(test)]
pub(crate) const DOWNLOAD_PROTECTED:&str="This folder may contain saves or personal files. The files will be kept.";
pub(crate) fn download_options(profile:&Path,id:&str,path:&str,dismiss:bool,delete:bool)->Value {
    let mut options=json!({"id":id,"path":path});
    if dismiss {
        if let Ok(stamp)=crate::core_queue_history::interrupted_review(profile,id) {options["dismissReview"]=stamp.into();}
    }
    if delete {
        match download_delete_options(profile,id) {
            Ok((folder,stamp)) if folder==Path::new(path)=>options["review"]=stamp.into(),
            Ok(_)=>options["deleteBlocked"]="The download folder changed. Reopen the confirmation.".into(),
            Err(error)=>options["deleteBlocked"]=error.to_string().into(),
        }
    }else{
        options["deleteBlocked"]="Finish the active operation before deleting this download.".into();
    }
    options
}
pub(crate) fn download_delete_options(profile:&Path,id:&str)->io::Result<(PathBuf,String)> {
    let (review,receipt)=review_download_folder(profile,id)?;
    let token=format!("{receipt}:{}",review.token);
    Ok((review.path,token))
}
fn review_download_folder(profile:&Path,id:&str)->io::Result<(FolderReview,String)> {
    let owner=fs::metadata("/proc/self")?.uid();
    let (path,folder,stamp)=download_target(profile,id)?;
    let preview=reviewed_folder(path,folder,owner)?;
    Ok((preview,stamp))
}
fn download_target(profile:&Path,id:&str)->io::Result<(PathBuf,File,String)> {
    let owner=fs::metadata("/proc/self")?.uid();
    let lease=profile_directory(profile,owner)?;
    let (path,folder,stamp)=crate::core_install_state::discard_target(&lease,owner,id)?;
    let state=crate::core::snapshot_including_hidden(profile)?;
    if state["games"].as_array().into_iter().flatten().any(|row|absolute(&row["path"]).is_some_and(|p|overlaps(p,&path)))
        || state["downloads"].as_array().into_iter().flatten().filter(|row|row["id"]!=id)
            .any(|row|absolute(&row["destination"]).is_some_and(|p|overlaps(p,&path))) {
        return Err(invalid("The folder is shared with another game or download"));
    }
    Ok((path,folder,stamp))
}
pub(crate) fn delete_download(profile:&Path,id:&str,expected:&str)->io::Result<()> {
    let owner=fs::metadata("/proc/self")?.uid();
    let lease=profile_directory(profile,owner)?;
    lease.try_lock().map_err(|_|invalid("The download or another profile operation is still active"))?;
    let (folder,stamp)=review_download_folder(profile,id)?;
    let token=format!("{stamp}:{}",folder.token);
    if token!=expected {return Err(invalid("The incomplete installation changed. Review it again before deleting."));}
    folder.delete()?;
    crate::core_install_state::mark_discarded(&lease,owner,id,&stamp)
}

/// Revalidate the exact projected receipt and directory under the lease.
pub(crate) fn delete_confirmed_checkpoint(profile:&Path,id:&str,expected_path:&Path,epoch:&str)->io::Result<()> {
    let owner=fs::metadata("/proc/self")?.uid();
    let lease=profile_directory(profile,owner)?;
    lease.try_lock().map_err(|_|invalid("The download or another profile operation is still active"))?;
    let (path,folder,stamp)=download_target(profile,id)?;
    if path!=expected_path || stamp!=epoch {return Err(invalid("The incomplete installation changed. Reopen the confirmation."));}
    let target=reviewed_folder(path,folder,owner)?;
    let binding=|| {
        if crate::core_install_state::receipt_version(&lease,owner,id)?!=stamp {return Err(invalid("The installation record changed"));}
        Ok(())
    };
    delete_owned(&target.parent,&target.folder,&target.leaf,&target.path,binding)?;
    crate::core_install_state::mark_discarded(&lease,owner,id,&stamp)
}

// All paths below a pinned descriptor are single directory entries. unlink
// removes a link itself, never its target. Only descend through O_NOFOLLOW
// directory descriptors on the same mount (including same-device bind mounts).
fn erase_contents(dir: &File, mount: u64, depth: usize) -> io::Result<()> {
    if depth > 256 || mount_id(dir)? != mount {
        return Err(invalid("Cannot delete a mounted or excessively deep directory"));
    }
    let base = beneath(dir);
    for item in fs::read_dir(&base)? {
        let path = base.join(item?.file_name());
        match fs::remove_file(&path) {
            Ok(()) => continue,
            Err(e) if e.kind() == io::ErrorKind::IsADirectory => (),
            Err(e) => return Err(e),
        }
        let child = crate::core::directory(&path)?;
        erase_contents(&child, mount, depth + 1)?;
        let expected = child.metadata()?;
        let current = fs::symlink_metadata(&path)?;
        if (expected.dev(), expected.ino()) != (current.dev(), current.ino()) {
            return Err(invalid("A subdirectory changed during deletion"));
        }
        fs::remove_dir(&path)?;
    }
    Ok(())
}

/// Detach the exact inode to an owned, same-mount temporary directory; never
/// use the desktop Trash and never erase a replacement at the old name.
fn delete_owned(parent:&File,folder:&File,leaf:&str,path:&Path,recheck:impl Fn()->io::Result<()>)->io::Result<()> {
    if crate::app_paths::storage::contains_storage(path) { return Err(invalid(PROTECTED_FOLDER)); }
    let original=folder.metadata()?;
    let same=|name:&Path|crate::core::directory(name).and_then(|dir|dir.metadata())
        .is_ok_and(|m|(m.dev(),m.ino())==(original.dev(),original.ino()));
    let source=beneath(parent).join(leaf);
    if path.parent()!=Some(fs::read_link(beneath(parent))?.as_path()) || path.file_name()!=Some(std::ffi::OsStr::new(leaf))
        || !same(&source) || fs::read_link(beneath(folder))?!=path || mount_id(parent)?!=mount_id(folder)? {
        return Err(invalid("The installation changed before deletion. No files were erased."));
    }
    recheck()?;
    let quarantine=tempfile::Builder::new().prefix(".nexus-delete-").tempdir_in(beneath(parent))?.keep();
    let moved=quarantine.join("files");
    if let Err(error)=crate::core_runtime_import::rename_new(&source,&moved) {
        let _=fs::remove_dir(&quarantine);return Err(error);
    }
    let restore=||{
        if crate::core_runtime_import::rename_new(&moved,&source).is_ok(){let _=fs::remove_dir(&quarantine);true}else{false}
    };
    if !same(&moved) || recheck().is_err() {
        let restored=restore();
        return Err(invalid(if restored{"The folder changed and was restored. No files were erased."}else{"The folder changed. Its files remain in the .nexus-delete folder beside the installation."}));
    }
    let erase = || -> io::Result<()> {
        erase_contents(folder, mount_id(parent)?, 0)?;
        if !same(&moved) { return Err(invalid("The detached installation changed")); }
        fs::remove_dir(&moved)
    };
    if let Err(error)=erase() {
        let restored=restore();
        return Err(io::Error::other(format!("Deletion was incomplete. {} {error}",if restored{"Remaining files are in the original folder."}else{"Remaining files are in the .nexus-delete folder beside the installation."})));
    }
    fs::remove_dir(&quarantine)?;parent.sync_all()
}

pub(super) enum Removal {
    Game,
    Download,
    Checkpoint(PathBuf),
}

pub(super) struct Deletion {
    pub request: String,
    pub target: String,
    pub game: bool,
    worker: Option<std::thread::JoinHandle<io::Result<()>>>,
}

impl Deletion {
    pub fn start(profile: &Path, request: &str, target: &str, review: &str, kind: Removal) -> io::Result<Self> {
        let game = matches!(kind, Removal::Game);
        let (root, id, token) = (profile.to_owned(), target.to_owned(), review.to_owned());
        let worker = std::thread::Builder::new().name("nexus-delete".into()).spawn(move || match kind {
            Removal::Game => delete_files(&root, &id, &token),
            Removal::Download => delete_download(&root, &id, &token),
            Removal::Checkpoint(path) => delete_confirmed_checkpoint(&root, &id, &path, &token),
        })?;
        Ok(Self { request: request.into(), target: target.into(), game, worker: Some(worker) })
    }

    pub fn poll(&mut self) -> Option<io::Result<()>> {
        if !self.worker.as_ref()?.is_finished() { return None; }
        Some(self.worker.take()?.join().unwrap_or_else(|_| Err(invalid("Deletion did not finish"))))
    }
}

impl Drop for Deletion {
    fn drop(&mut self) {
        // Core shutdown or a closed IPC connection must not detach a live erase.
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

pub(crate) fn delete_files(profile:&Path,id:&str,expected:&str)->io::Result<()> {
    let owner=fs::metadata("/proc/self")?.uid();
    let lease=profile_directory(profile,owner)?;
    lease.try_lock().map_err(|_|invalid("Finish the current operation before deleting the game"))?;
    let view = crate::core::snapshot_including_hidden(profile)?;
    if let Some(game)=imported_game(&view,id) {
        let target=imported_folder(profile, game, &view)?;
        if target.token!=expected {return Err(invalid("The folder changed. Reopen the installation review."));}
        target.delete()?;
        return crate::core_game_visibility::hide_deleted_import(&lease,owner,game,id);
    }
    let (_,target)=target(profile,id,&view)?;
    let target=target.ok_or_else(||invalid("The game installation could not be verified"))?;
    if target.review()?!=expected {return Err(invalid("Reopen the installation review. Separate add-ons must be kept."));}
    let lock=target.lock()?;
    let stamp=Stamp::of(&lock.metadata()?);
    let leaf = Path::new(&target.path).file_name().and_then(|name| name.to_str())
        .ok_or_else(|| invalid("The installation folder name is unavailable"))?;
    delete_owned(&target.parent.dir,&target.folder,leaf,&target.path,||{
        if Stamp::of(&fs::symlink_metadata(beneath(&target.folder).join(LOCK))?)!=stamp {return Err(invalid("The installation lock changed"));}
        if target.review()? != expected { return Err(invalid("The installation record changed")); }
        Ok(())
    })?;
    // Deletion already succeeded. A bookkeeping error must not invite a second
    // delete; a remaining unmatched receipt will still fail closed on migration.
    if let Err(error) = crate::core_install_state::mark_uninstalled(&lease, owner, id, expected) {
        eprintln!("[nexus] Could not retire the uninstalled game's receipt: {:?}", error.kind());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn deletion_fixture(leaf: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::DirBuilderExt;
        let fixture = tempfile::Builder::new()
            .prefix("trash-install-fixture-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = fixture.path().join("service");
        let path = profile.join("Games").join(leaf);
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&path)
            .unwrap();
        let folder = crate::core::directory(&profile).unwrap();
        let owner = folder.metadata().unwrap().uid();
        let id = "owned-test";
        let product = "AAA000000001";
        let content = "12345678-1234-abcd-9876-123456789abc";
        let receipt = if leaf == id {
            crate::core_install_state::Receipt::begin(&folder, owner, id, product, product, content, "CZ", "Fixture only")
        } else {
            let library = crate::core_game_libraries::selected(&profile, &folder, owner, "default", false).unwrap();
            let stage = crate::core::directory(&path).unwrap();
            crate::core_install_state::Receipt::begin_named(&folder, owner, id, product, product, content, "CZ", "Fixture only",
                &library, leaf, &stage, "inert", &[])
        }.unwrap().with_fresh_evidence();
        let config=br#"<Game><StoreId>AAA000000001</StoreId><Identity Name="Fixture.Base"/><ExecutableList><Executable TargetDeviceFamily="PC" Name="Game.exe"/></ExecutableList></Game>"#;
        let mut journal = String::new();
        for (name, bytes) in [
            ("Game.exe", b"MZ inert".as_slice()),
            ("MicrosoftGame.config", config.as_slice()),
            ("appxmanifest.xml", b"<Package/>".as_slice()),
        ] {
            fs::write(path.join(name), bytes).unwrap();
            journal+=&json!({"schema":1,"identity":"a".repeat(64),"file":name,"checkpoint":{"offset":bytes.len(),"tailSha256":format!("{:x}",Sha256::digest(bytes))}}).to_string();
            journal.push('\n');
        }
        fs::write(path.join(".nexus-streaming-v1.jsonl"), journal).unwrap();
        fs::write(
            path.join(".xodus-streaming.msixvc"),
            b"inert fixture metadata",
        )
        .unwrap();
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path.join(LOCK))
            .unwrap();
        // The downloader inherits the desktop umask and can create a 0644 lock.
        fs::set_permissions(path.join(LOCK), fs::Permissions::from_mode(0o644)).unwrap();
        receipt.finish(br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":13}"#).unwrap();
        (fixture, profile, path)
    }

    #[test]
    fn managed_launch_checks_the_receipt_even_when_removal_is_not_projected() {
        let (root, profile, _) = deletion_fixture("owned-test");
        let settings = json!({"settings":{"runtimeRoot":root.path().join("runtime")}});
        fs::write(profile.join("launcher-state.json"), settings.to_string()).unwrap();
        let lease = crate::core::directory(&profile).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let game = crate::core::snapshot(&profile).unwrap()["games"][0].clone();
        let current = || crate::core::launch_view(&profile, "owned-test").unwrap()["games"][0].clone();
        let matches = |row: &Value| crate::core_play::matches_launch_row(&lease, owner, &game, row);
        let mut row = current();
        assert!(game["removalIdentity"].is_string());
        assert!(row.get("removalIdentity").is_none());
        assert_ne!(row, game);
        assert!(matches(&row));
        row["executable"] = "Other.exe".into();
        assert!(!matches(&row));

        let receipt = profile.join("rust-install-owned-test.json");
        let previous = profile.join("previous");
        fs::rename(&receipt, &previous).unwrap();
        fs::copy(previous, receipt).unwrap();
        assert!(!matches(&current()));
    }

    #[test]
    fn game_removal_deletes_only_reviewed_clean_fixture_and_preserves_saves() {
        let (root,profile,path)=deletion_fixture("owned-test");
        let sav=root.path().join("separate-prefix.save");fs::write(&sav,b"untouched").unwrap();
        let review=preview(&profile,"owned-test").unwrap();
        assert_eq!(review["kind"],"installation-folder");
        assert!(review.get("files").is_none());
        let token=review["deleteReview"].as_str().unwrap();
        assert_eq!(crate::core::snapshot(&profile).unwrap()["games"][0]["removalIdentity"], token);
        assert!(delete_files(&profile,"owned-test","1:2:3").is_err());assert!(path.exists());
        let lock=File::open(path.join(LOCK)).unwrap();lock.try_lock().unwrap();
        assert!(delete_files(&profile,"owned-test",token).is_err());drop(lock);
        delete_files(&profile,"owned-test",token).unwrap();
        assert!(!path.exists());assert_eq!(fs::read(&sav).unwrap(),b"untouched");
        assert!(crate::core::snapshot(&profile).unwrap()["games"].as_array().unwrap().is_empty());
        assert!(fs::read_dir(path.parent().unwrap()).unwrap().next().is_none());
    }

    #[test]
    fn game_removal_uses_reviewed_title_folder_not_task_id() {
        let (root, profile, path) = deletion_fixture("Fixture-only");
        let decoy = path.parent().unwrap().join("owned-test");
        fs::create_dir(&decoy).unwrap();
        fs::write(decoy.join("other.bin"), b"untouched sibling").unwrap();
        let save = root.path().join("prefix.save");
        fs::write(&save, b"untouched save").unwrap();
        let review = preview(&profile, "owned-test").unwrap();
        assert_eq!(review["path"], json!(path));
        let token = review["deleteReview"].as_str().unwrap();
        assert!(delete_files(&profile, "Fixture-only", token).is_err());
        delete_files(&profile, "owned-test", token).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(decoy.join("other.bin")).unwrap(), b"untouched sibling");
        assert_eq!(fs::read(save).unwrap(), b"untouched save");
    }

    #[test]
    fn game_removal_erases_confirmed_contents_without_following_links() {
        let (root,profile,path)=deletion_fixture("owned-test");
        let review=preview(&profile,"owned-test").unwrap()["deleteReview"].as_str().unwrap().to_owned();
        let outside=root.path().join("outside");fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"untouched").unwrap();
        fs::create_dir(path.join("mods")).unwrap();
        fs::write(path.join("mods/local.save"),b"fixture").unwrap();
        symlink(&outside,path.join("mods/link")).unwrap();
        fs::hard_link(outside.join("keep"),path.join("alias")).unwrap();
        assert_eq!(preview(&profile,"owned-test").unwrap()["deleteReview"],review);
        delete_files(&profile,"owned-test",&review).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(outside.join("keep")).unwrap(),b"untouched");
    }

    #[test]
    fn game_removal_rejects_replaced_root_and_mount_mismatch() {
        let (_root,profile,path)=deletion_fixture("owned-test");
        let review=preview(&profile,"owned-test").unwrap()["deleteReview"].as_str().unwrap().to_owned();
        let original=path.with_file_name("original");
        fs::rename(&path,&original).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("keep"),b"untouched").unwrap();
        assert!(delete_files(&profile,"owned-test",&review).is_err());
        let folder=crate::core::directory(&path).unwrap();
        assert!(erase_contents(&folder,mount_id(&folder).unwrap()+1,0).is_err());
        assert_eq!(fs::read(path.join("keep")).unwrap(),b"untouched");
        assert!(original.join("Game.exe").exists());
    }

    #[test]
    fn game_removal_deletes_the_original_imported_folder_without_trash() {
        let dir=tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=dir.path().join("service");let path=dir.path().join("Imported-Game");
        fs::create_dir(&profile).unwrap();fs::create_dir(&path).unwrap();
        fs::write(path.join("MicrosoftGame.config"),br#"<Game><StoreId>AAA000000001</StoreId><Identity Name="Fixture.Base"/><ExecutableList><Executable TargetDeviceFamily="PC" Name="Game.exe"/></ExecutableList></Game>"#).unwrap();
        fs::write(path.join("Game.exe"),b"MZ fixture").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o775)).unwrap();
        let game=crate::core_import::inspect(&path).unwrap();
        let id=game["id"].as_str().unwrap().to_owned();
        assert_eq!(game["installState"],"imported","A manifest-bearing import can be deleted even when it is not playable");
        fs::write(profile.join("launcher-state.json"),serde_json::to_vec(&json!({"games":[game]})).unwrap()).unwrap();
        let save=dir.path().join("prefix.save");fs::write(&save,b"unchanged").unwrap();
        fs::create_dir(path.join("mods")).unwrap();
        fs::write(path.join("mods/local.sav"),b"fixture").unwrap();
        let review=preview(&profile,&id).unwrap();assert_eq!(review["kind"],"installation-folder");
        let snapshot = crate::core::snapshot(&profile).unwrap();
        let token = snapshot["games"][0]["removalIdentity"].as_str().unwrap();
        assert_eq!(review["deleteReview"], token);
        assert!(delete_files(&profile,&id,"1:2:3:4").is_err());
        delete_files(&profile,&id,token).unwrap();
        assert!(!path.exists());assert_eq!(fs::read(save).unwrap(),b"unchanged");
        assert!(!crate::core::snapshot(&profile).unwrap()["games"].as_array().unwrap().iter().any(|row|row["id"]==id));
    }

    #[test]
    fn game_removal_rejects_changed_receipt_or_separate_content() {
        let (_root, profile, path) = deletion_fixture("owned-test");
        let old = crate::core::snapshot(&profile).unwrap()["games"][0]["removalIdentity"].clone();
        let receipt = profile.join("rust-install-owned-test.json");
        let saved = fs::read(&receipt).unwrap();
        fs::rename(&receipt, profile.join("previous")).unwrap();
        fs::write(&receipt, &saved).unwrap();
        let fresh = crate::core::snapshot(&profile).unwrap()["games"][0]["removalIdentity"].clone();
        assert_ne!(old, fresh);
        assert!(delete_files(&profile,"owned-test",old.as_str().unwrap()).is_err());
        let mut addon: Value = serde_json::from_slice(&saved).unwrap();
        addon["kind"] = "content".into();
        addon["schema"] = 4.into();
        addon["library"] = json!({"path":profile.join("Games")});
        addon["parentInstall"] = "owned-test".into();
        fs::write(profile.join("rust-install-addon.json"), addon.to_string()).unwrap();
        assert!(crate::core::snapshot(&profile).unwrap()["games"][0]["removalIdentity"].is_null());
        assert!(delete_files(&profile,"owned-test",fresh.as_str().unwrap()).is_err());
        assert!(path.join("Game.exe").exists());
    }

    #[test]
    fn game_removal_explicit_reimport_rebinds_only_the_verified_game() {
        for hidden in [false, true] {
            let root = tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
            let profile = root.path().join("service");
            let path = root.path().join("a".repeat(101));
            fs::create_dir(&profile).unwrap();
            fs::create_dir(&path).unwrap();
            let manifest = |package: &str| fs::write(path.join("MicrosoftGame.config"),
                format!(r#"<Game><StoreId>AAA000000001</StoreId><Identity Name="{package}"/></Game>"#)).unwrap();
            manifest("Fixture.Base");
            let mut first = crate::core_import::inspect(&path).unwrap();
            first["runtimePrefixIdentity"] = json!({"layout":"game"});
            first["lastPlayedAt"] = json!(12345);
            let id = first["id"].as_str().unwrap();
            fs::write(profile.join("launcher-state.json"), json!({"games":[first]}).to_string()).unwrap();
            let row = || crate::core::snapshot(&profile).unwrap()["games"][0].clone();
            let old = row();
            if hidden { assert!(crate::core_game_visibility::hide(&profile,&old,id).unwrap().is_empty()); }
            let sibling = root.path().join("previous");
            fs::rename(&path,&sibling).unwrap();
            fs::create_dir(&path).unwrap();
            manifest("Fixture.Base");
            assert!(crate::core::snapshot_including_hidden(&profile).unwrap()["games"][0]["removalIdentity"].is_null());
            assert!(delete_files(&profile,id,old["removalIdentity"].as_str().unwrap()).is_err());
            crate::core_import::register(&profile,&path,None).unwrap();
            let fresh = row();
            for key in ["importIdentity", "runtimePrefixIdentity", "lastPlayedAt"] { assert_eq!(fresh[key],first[key]); }
            assert_ne!(fresh["removalIdentity"],old["removalIdentity"]);
            assert!(delete_files(&profile,id,old["removalIdentity"].as_str().unwrap()).is_err());
            let token = fresh["removalIdentity"].as_str().unwrap();
            if hidden {
                delete_files(&profile,id,token).unwrap();
            } else {
                manifest("Fixture.Other");
                crate::core_import::register(&profile,&path,None).unwrap();
                let other = row();
                assert_eq!(other["packageName"],"Fixture.Other");
                assert!(delete_files(&profile,id,token).is_err());
                assert!(path.exists());
                delete_files(&profile,id,other["removalIdentity"].as_str().unwrap()).unwrap();
            }
            assert!(!path.exists() && sibling.join("MicrosoftGame.config").exists());
        }
    }

    #[test]
    fn game_removal_import_rejects_replacement_symlink_overlap_and_missing() {
        let root = tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = root.path().join("service");
        let path = root.path().join("AoE III DE");
        let sibling = root.path().join("sibling");
        let config = br#"<Game><StoreId>AAA000000001</StoreId><Identity Name="Fixture.Base"/></Game>"#;
        for dir in [&profile, &path, &sibling] { fs::create_dir(dir).unwrap(); }
        for dir in [&path, &sibling] { fs::write(dir.join("MicrosoftGame.config"), config).unwrap(); }
        let game = crate::core_import::inspect(&path).unwrap();
        let id = game["id"].as_str().unwrap();
        let save = |rows: Value| fs::write(profile.join("launcher-state.json"), json!({"games":rows}).to_string()).unwrap();
        save(json!([game]));
        let snapshot = crate::core::snapshot(&profile).unwrap();
        let token = snapshot["games"][0]["removalIdentity"].as_str().unwrap();
        let mut protected = game.clone();
        protected["runtimePrefixDataRoot"] = json!(path.join("saved-data"));
        save(json!([protected]));
        assert!(delete_files(&profile,id,token).is_err());
        let nested = path.join("second");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("MicrosoftGame.config"), config).unwrap();
        let child = crate::core_import::inspect(&nested).unwrap();
        save(json!([game,child]));
        assert!(delete_files(&profile,id,token).is_err());
        let child_token = crate::core::snapshot(&profile).unwrap()["games"][1]["removalIdentity"].as_str().unwrap().to_owned();
        assert!(delete_files(&profile,child["id"].as_str().unwrap(),&child_token).is_err());
        save(json!([game]));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(delete_files(&profile,id,token).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o775)).unwrap();
        let original = root.path().join("original");
        fs::rename(&path,&original).unwrap();
        let missing = crate::core::snapshot(&profile).unwrap();
        assert!(missing["games"][0]["removalIdentity"].is_null());
        assert!(delete_files(&profile,id,token).is_err());
        symlink(&sibling,&path).unwrap();
        assert!(delete_files(&profile,id,token).is_err());
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("MicrosoftGame.config"), config).unwrap();
        assert!(delete_files(&profile,id,token).is_err());
        assert!(crate::core::snapshot(&profile).unwrap()["games"][0]["removalIdentity"].is_null());
        assert!(crate::core_game_visibility::hide(&profile,&missing["games"][0],id).unwrap().is_empty());
        for dir in [&original,&sibling,&path] { assert_eq!(fs::read(dir.join("MicrosoftGame.config")).unwrap(),config); }
    }

    #[test]
    fn cancelled_standalone_download_deletes_only_its_owned_partial_folder() {
        use std::os::unix::fs::DirBuilderExt;
        let dir=tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=dir.path().join("service");let path=profile.join("Games/new-install");
        fs::DirBuilder::new().mode(0o700).recursive(true).create(&path).unwrap();let fd=crate::core::directory(&profile).unwrap();let uid=fd.metadata().unwrap().uid();
        let receipt=crate::core_install_state::Receipt::begin(&fd,uid,"new-install","AAA000000001","AAA000000001",
            "12345678-1234-abcd-9876-123456789abc","CZ","Fixture").unwrap();drop(receipt);
        let other=profile.join("Games/other-install");fs::create_dir(&other).unwrap();fs::write(other.join("other.bin"),b"untouched").unwrap();
        fs::write(path.join("partial.bin"),b"inert incomplete bytes").unwrap();
        let (got,review)=download_delete_options(&profile,"new-install").unwrap();assert_eq!(path,got);
        assert!(delete_download(&profile,"new-install","stale").is_err());
        fs::write(path.join("added.bin"),b"unreviewed late file").unwrap();
        fs::write(path.join("saved.sav"),b"fixture").unwrap();
        symlink(&other,path.join("redirect")).unwrap();
        assert_eq!(download_delete_options(&profile,"new-install").unwrap().1,review);
        delete_download(&profile,"new-install",&review).unwrap();
        assert!(!path.exists());assert_eq!(fs::read(other.join("other.bin")).unwrap(),b"untouched");
        assert!(crate::core::snapshot(&profile).unwrap()["downloads"].as_array().unwrap().is_empty());
    }

    #[test]
    fn prepared_checkpoint_offers_deletion_without_inventory_and_deletes_only_after_confirmation() {
        use std::os::unix::fs::DirBuilderExt;
        let slot=tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let fd=crate::core::directory(&profile).unwrap();let owner=fd.metadata().unwrap().uid();
        let library=crate::core_game_libraries::selected(&profile,&fd,owner,"default",true).unwrap();
        let path=library.path.join("Inert-Download");
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let stage=crate::core::directory(&path).unwrap();
        let id="inert-prepared-download";
        let product="AAA000000001";
        drop(crate::core_install_state::Receipt::begin_named(&fd,owner,id,product,product,"12345678-1234-abcd-9876-123456789abc",
            "US","Inert download",&library,"Inert-Download",&stage,"fixture@example.invalid",&[]).unwrap());
        fs::write(path.join(".nexus-streaming-v1.jsonl"),b"inert checkpoint marker").unwrap();
        fs::write(path.join("partial.bin"),b"fixture download").unwrap();
        let save=path.join("added.sav");fs::write(&save,b"fixture save").unwrap();
        let before=crate::core::snapshot(&profile).unwrap();
        let row=before["downloads"].as_array().unwrap().iter().find(|row|row["id"]==id).unwrap();
        let epoch=row["downloadDeleteReview"].as_str().unwrap().strip_prefix(crate::core_install_state::PREPARED_DELETE_PREFIX).unwrap();
        assert_eq!(download_delete_options(&profile,id).unwrap().0,path);
        assert_eq!(fs::read(&save).unwrap(),b"fixture save");
        let keep=slot.path().join("outside.sav");fs::write(&keep,b"fixture save").unwrap();
        assert!(delete_confirmed_checkpoint(&profile,id,&path,"stale").is_err());
        assert!(delete_confirmed_checkpoint(&profile,id,&library.path.join("Other"),epoch).is_err());
        assert_eq!(fs::read(path.join("partial.bin")).unwrap(),b"fixture download");
        let worker=Deletion::start(&profile,"fixture",id,epoch,Removal::Checkpoint(path.clone())).unwrap();
        drop(worker); // A shutdown waits for the worker rather than abandoning deletion.
        assert!(!path.exists());assert_eq!(fs::read(keep).unwrap(),b"fixture save");
        assert!(crate::core::snapshot(&profile).unwrap()["downloads"].as_array().unwrap().is_empty());
    }

    #[test]
    fn game_removal_inventory_counts_content_but_does_not_authorize_deletion() {
        let folder = tempfile::tempdir().unwrap();
        let base = folder.path();
        fs::create_dir(base.join("nested")).unwrap();
        fs::write(base.join("game.bin"), b"game").unwrap();
        fs::write(base.join("nested/inert.save"), b"save!").unwrap();
        let dir = crate::core::directory(base).unwrap();
        assert_eq!(
            Scan::inventory(&dir, dir.metadata().unwrap().uid()).unwrap(),
            Totals {
                entries: 3,
                files: 2,
                bytes: 9
            }
        );
        assert_eq!(fs::read(base.join("nested/inert.save")).unwrap(), b"save!");
    }

    #[test]
    fn game_removal_preview_uses_a_real_receipt_without_touching_installed_data() {
        use std::os::unix::fs::DirBuilderExt;
        let fixture = tempfile::Builder::new()
            .prefix("removal-preview-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = fixture.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let path = profile.join("Games").join("review-fixture");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&path)
            .unwrap();
        let lease = crate::core::directory(&profile).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let product = "AAA000000001";
        let receipt = crate::core_install_state::Receipt::begin(
            &lease,
            owner,
            "review-fixture",
            product,
            product,
            "12345678-1234-abcd-9876-123456789abc",
            "CZ",
            "Fixture only",
        )
        .unwrap();
        let config=br#"<Game><StoreId>AAA000000001</StoreId><Identity Name="Fixture.Base"/><ExecutableList><Executable TargetDeviceFamily="PC" Name="Game.exe"/></ExecutableList></Game>"#;
        fs::write(path.join("MicrosoftGame.config"), config).unwrap();
        fs::write(path.join("Game.exe"), b"MZ fixture").unwrap();
        fs::write(path.join("appxmanifest.xml"), b"<Package/>").unwrap();
        let saved = path.join("unrecognized.save");
        fs::write(&saved, b"keep me").unwrap();
        receipt.finish(br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":4}"#).unwrap();
        let stored = profile.join("rust-install-review-fixture.json");
        let proof = fs::read(&stored).unwrap();
        let review = preview(&profile, "review-fixture").unwrap();
        assert_eq!(review["path"],json!(path));
        assert!(review.get("files").is_none() && review.get("logicalBytes").is_none());
        assert_eq!(fs::read(&stored).unwrap(), proof);
        assert_eq!(fs::read(saved).unwrap(), b"keep me");
        assert!(preview(&profile, "../../outside").is_err());
    }

    #[test]
    fn game_removal_inventory_refuses_shared_or_linked_content() {
        let folder = tempfile::tempdir().unwrap();
        let base = folder.path();
        let outside = tempfile::NamedTempFile::new().unwrap();
        let dir = crate::core::directory(base).unwrap();
        let owner = dir.metadata().unwrap().uid();
        symlink(outside.path(), base.join("foreign")).unwrap();
        assert!(Scan::inventory(&dir, owner).is_err());
        // Use a second fresh folder instead of changing the rejected fixture.
        let next = tempfile::tempdir().unwrap();
        let dir = crate::core::directory(next.path()).unwrap();
        let file = next.path().join("shared");
        fs::write(&file, b"shared").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(Scan::inventory(&dir, owner).is_err());
        assert!(overlaps(
            Path::new("/tmp/example"),
            Path::new("/tmp/example/child")
        ));
        assert!(!overlaps(
            Path::new("/tmp/example"),
            Path::new("/tmp/example-other")
        ));
    }

    #[test]
    fn game_removal_preview_does_not_inventory_payload_permissions() {
        let (_root, profile, path) = deletion_fixture("owned-test");
        fs::set_permissions(path.join("Game.exe"), fs::Permissions::from_mode(0o664)).unwrap();
        let review = preview(&profile, "owned-test").unwrap();
        assert_eq!(review["kind"], "installation-folder");
        assert_eq!(review["path"], json!(path));
        assert!(review["deleteReview"].is_string());
        assert_eq!(fs::read(path.join("Game.exe")).unwrap(), b"MZ inert");
    }
}
