//! A receipt can lend one regular file, never a directory tree. Each attempt
//! builds its own tree from the live source. No old state is merged or deleted.
use super::*;
use nix::libc;
use std::io::{BufRead, BufReader, Seek};

type Digest32 = [u8; 32];

// The selector generation and both directory identities scope the receipts.
// Even after a rollback a formerly active copy is never a cache.
fn prefix(s: &Store, target: &Target, source: &Value) -> io::Result<String> {
    let root = verify(source, s.uid)?;
    let scope = json!([
        Target::prior(s)?,
        source,
        identity(&root)?,
        identity(&target.parent)?,
        target.root
    ]);
    Ok(format!("resume-{:x}-", Sha256::digest(serde_json::to_vec(&scope)?)))
}

// No filenames from the receipt are ever walked. Resolve only the components
// enumerated in the current source, relative to a pinned, private stage.
fn key(rel: &Path, m: &Metadata) -> Digest32 {
    let mut sha = Sha256::new();
    sha.update(rel.as_os_str().as_encoded_bytes());
    sha.update([0]);
    // linkat / renameat2 changes ctime. The data digest is checked separately.
    for field in &stamp(m)[..6] {
        sha.update(field.to_le_bytes());
    }
    sha.finalize().into()
}

pub(super) struct Journal(File);
impl Journal {
    pub(super) fn begin(s: &Store, target: &Target, source: &Value, stage: &File) -> io::Result<Self> {
        let path = fs::read_link(beneath(stage))?;
        let leaf = path.file_name().and_then(|n| n.to_str()).ok_or_else(changed)?;
        if path.parent() != Some(target.home()) || !leaf.starts_with(".nexus-copy-") {
            return Err(changed());
        }
        let mut file = tempfile::NamedTempFile::new_in(beneath(&s.control))?;
        let scope = prefix(s, target, source)?;
        writeln!(file, "{}", json!([leaf, identity(stage)?, scope]))?;
        file.as_file().sync_all()?;
        target.parent.sync_all()?;
        let name = format!("{}{}", scope, nonce()?);
        let file = file.persist_noclobber(beneath(&s.control).join(name))?;
        s.control.sync_all()?;
        Ok(Self(file))
    }
    // Fixed-size records; a torn final entry cannot attest a file. Flush
    // before installing the file, so a kill never strands a large rename.
    fn seal(&self, rel: &Path, file: &File, digest: Digest32) -> io::Result<()> {
        let mut row = [0; 64];
        row[..32].copy_from_slice(&key(rel, &file.metadata()?));
        row[32..].copy_from_slice(&digest);
        (&self.0).write_all(&row)?;
        self.0.sync_data()
    }
}

struct Attempt {
    leaf: String,
    name: OsString,
    root: File,
    receipts: HashMap<Digest32, Digest32>,
    published: bool,
    proof: File,
    version: [u64; 8],
}
#[derive(Default)]
pub(super) struct Cache(Vec<Attempt>);
impl Cache {
    pub(super) fn load(s: &Store, target: &Target, root: &File, layout: ProfileLayout) -> io::Result<Self> {
        let mut cache = Self::default();
        let dir = layout.open(root.try_clone()?, s.uid, false)?;
        // Preview is read only; a never-moved profile has no storage ID yet.
        let id = match read_private(&dir, ID, s.uid) {
            Ok(data) => String::from_utf8(data).map_err(|_| changed())?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(cache),
            Err(e) => return Err(e),
        };
        let home = fs::read_link(beneath(root))?.parent().ok_or_else(changed)?.to_owned();
        let source = json!({"home":home,"layout":layout.tag(),"root":root.metadata()?.ino(),"profile":dir.metadata()?.ino(),"id":id});
        let prefix = prefix(s, target, &source)?;
        for item in fs::read_dir(beneath(&s.control))? {
            let item = item?;
            if !item.file_name().as_encoded_bytes().starts_with(prefix.as_bytes()) {
                continue;
            }
            let proof = reader(&item.path())?;
            let meta = proof.metadata()?;
            if !meta.is_file() || meta.uid() != s.uid || meta.nlink() != 1 || meta.mode() & 0o077 != 0 {
                return Err(changed());
            }
            let mut rows = BufReader::new(&proof);
            let mut header = String::new();
            (&mut rows).take(512).read_line(&mut header)?;
            let (leaf, id, scope): (String, (u64, u64), String) = serde_json::from_str(&header)?;
            if scope != prefix || !leaf.starts_with(".nexus-copy-") || leaf.contains('/') || !header.ends_with('\n')
            {
                return Err(changed());
            }
            let published = target.interrupted.as_ref().is_some_and(|v| v["target"]["root"] == id.1);
            let stage = match private_dir(
                &target.parent,
                if published { "nexus" } else { &leaf }.as_ref(),
                s.uid,
                false,
            ) {
                Ok(file) => file,
                Err(e) if !published && e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if identity(&stage)? != id || mount_id(&stage)? != mount_id(&target.parent)? {
                return Err(changed());
            }
            let mut receipts = HashMap::new();
            let mut row = [0; 64];
            for _ in 0..(meta.len().saturating_sub(header.len() as u64) / 64) {
                rows.read_exact(&mut row)?;
                receipts.insert(row[..32].try_into().unwrap(), row[32..].try_into().unwrap());
            }
            check_open(&proof, &meta, mount_id(&s.control)?)?;
            cache.0.push(Attempt {
                leaf,
                name: item.file_name(),
                root: stage,
                receipts,
                published,
                proof,
                version: stamp(&meta),
            });
        }
        Ok(cache)
    }
    pub(super) fn present(&self) -> bool {
        !self.0.is_empty()
    }
    // Drop a whole loan source once it becomes live. Never add candidates
    // after confirmation; a different, unrelated stage can still be reused.
    pub(super) fn exclude_live(
        &mut self,
        home: &Path,
        in_use: impl Fn(&Path) -> io::Result<bool>,
    ) -> io::Result<()> {
        for attempt in std::mem::take(&mut self.0) {
            if !in_use(&home.join(&attempt.leaf))? {
                self.0.push(attempt);
            }
        }
        Ok(())
    }
    pub(super) fn detach(&self, target: &mut Target, s: &Store, original: &Value) -> io::Result<Option<File>> {
        let scope = prefix(s, target, original)?;
        for old in &self.0 {
            if !old.name.as_encoded_bytes().starts_with(scope.as_bytes())
                || stamp(&old.proof.metadata()?) != old.version
                || stamp(&fs::symlink_metadata(beneath(&s.control).join(&old.name))?) != old.version
            {
                return Err(changed());
            }
        }
        let name = self.0.iter().find(|a| a.published).map(|a| a.leaf.as_str());
        let lock = target.detach(s, original, name)?;
        target.interrupted = None;
        for old in &self.0 {
            let file = private_dir(&target.parent, old.leaf.as_ref(), s.uid, false)?;
            if identity(&file)? != identity(&old.root)? {
                return Err(changed());
            }
        }
        Ok(lock)
    }
    // Never share an inode with an inactive tree. Existing hard-link groups
    // are reconstructed from the source instead, as are all links and proofs.
    pub(super) fn matching(&self, rel: &Path, src: &Path, m: &Metadata, mount: u64) -> io::Result<Option<Loan>> {
        if m.len() == 0 || m.nlink() != 1 {
            return Ok(None);
        }
        for old in &self.0 {
            let mut parent = old.root.try_clone()?;
            let disk = mount_id(&parent)?;
            let mut parts = rel.components();
            let Some(Component::Normal(name)) = parts.next_back() else {
                return Err(changed());
            };
            let candidate = (|| -> io::Result<File> {
                for part in parts {
                    let Component::Normal(name) = part else {
                        return Err(changed());
                    };
                    parent = directory(&beneath(&parent).join(name))?;
                    let meta = parent.metadata()?;
                    if meta.uid() != m.uid() || meta.mode() & 0o002 != 0 || mount_id(&parent)? != disk {
                        return Err(changed());
                    }
                }
                reader(&beneath(&parent).join(name))
            })();
            let Ok(file) = candidate else { continue };
            let meta = file.metadata()?;
            if !meta.is_file()
                || meta.uid() != m.uid()
                || meta.nlink() != 1
                || stamp(&meta)[2..6] != stamp(m)[2..6]
                || mount_id(&file)? != disk
            {
                continue;
            }
            let Some(&digest) = old.receipts.get(&key(rel, &meta)) else {
                continue;
            };
            let source = reader(src)?;
            check_open(&source, m, mount)?;
            if hash(&source, m.len())? != digest {
                continue;
            }
            check_open(&source, m, mount)?;
            if hash(&file, m.len())? != digest {
                return Err(changed());
            }
            check_open(&file, &meta, disk)?;
            return Ok(Some(Loan {
                parent,
                file,
                meta,
                digest,
            }));
        }
        Ok(None)
    }
}

fn reader(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}
fn hash(mut file: &File, len: u64) -> io::Result<Digest32> {
    let mut sha = Sha256::new();
    if io::copy(&mut file, &mut sha)? != len {
        return Err(changed());
    }
    Ok(sha.finalize().into())
}

pub(super) struct Loan {
    parent: File,
    file: File,
    meta: Metadata,
    digest: Digest32,
}
impl Loan {
    pub(super) fn install(self, rel: &Path, out: &Path, journal: &Journal) -> io::Result<()> {
        let name = rel.file_name().ok_or_else(changed)?;
        let from = beneath(&self.parent).join(name);
        journal.seal(rel, &self.file, self.digest)?;
        if stamp(&fs::symlink_metadata(&from)?) != stamp(&self.meta) || self.file.metadata()?.nlink() != 1 {
            return Err(changed());
        }
        let src = std::ffi::CString::new(from.as_os_str().as_encoded_bytes())?;
        let dst = std::ffi::CString::new(out.as_os_str().as_encoded_bytes())?;
        if unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                src.as_ptr(),
                libc::AT_FDCWD,
                dst.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        let moved = reader(out)?;
        if identity(&moved)? != identity(&self.file)?
            || moved.metadata()?.nlink() != 1
            || hash(&moved, self.meta.len())? != self.digest
        {
            return Err(changed());
        }
        self.parent.sync_all()
    }
}

// Linux frees an unfinished unnamed file on process death, even for one huge
// payload. On filesystems without O_TMPFILE retain the create-new fallback.
pub(super) fn output(out: &Path) -> io::Result<(File, bool)> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).mode(0o600);
    match options
        .custom_flags(libc::O_TMPFILE)
        .open(out.parent().ok_or_else(changed)?)
    {
        Ok(f) => Ok((f, true)),
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EOPNOTSUPP | libc::EINVAL | libc::EISDIR | libc::ENOENT)
            ) =>
        {
            Ok((options.custom_flags(0).create_new(true).open(out)?, false))
        }
        Err(e) => Err(e),
    }
}
pub(super) fn finish(
    mut file: File,
    unnamed: bool,
    m: &Metadata,
    digest: Digest32,
    rel: &Path,
    out: &Path,
    journal: &Journal,
) -> io::Result<()> {
    finish_file(&file, m)?;
    file.rewind()?;
    if hash(&file, m.len())? != digest {
        return Err(changed());
    }
    journal.seal(rel, &file, digest)?;
    if unnamed {
        let src = std::ffi::CString::new(beneath(&file).as_os_str().as_encoded_bytes())?;
        let dst = std::ffi::CString::new(out.as_os_str().as_encoded_bytes())?;
        if unsafe {
            libc::linkat(
                libc::AT_FDCWD,
                src.as_ptr(),
                libc::AT_FDCWD,
                dst.as_ptr(),
                libc::AT_SYMLINK_FOLLOW,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    if identity(&reader(out)?)? != identity(&file)? {
        return Err(changed());
    }
    Ok(())
}
