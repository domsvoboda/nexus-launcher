//! Small disposable UI cache. Not a source of entitlement or launch state.
use crate::core::{beneath, descend_game_data, profile_directory, GAME_DATA_FORBIDDEN};
use sha2::{Digest, Sha256};
use std::{fs::{self, File, OpenOptions}, io::{self, Read, Write}, os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt}, path::Path, time::{Duration,SystemTime}};

fn directory(profile:&Path, create:bool)->io::Result<File> {
    let uid=fs::metadata("/proc/self")?.uid();
    let root=profile_directory(profile,uid)?;
    if create {
        match fs::DirBuilder::new().mode(0o700).create(beneath(&root).join("surface-cache-v1")) {
            Ok(())=>(), Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>(), Err(e)=>return Err(e),
        }
    }
    descend_game_data(root,Path::new("surface-cache-v1"),uid)
}

// Fixed slots bound both the directory size and bytes on disk. The exact key
// stays bound in each record. A colliding key probes the next slots instead of
// overwriting an unrelated record, so two games whose keys share a first byte
// can both stay cached.
const PROBES: u8 = 8;

fn slot(digest:&[u8;32], slots:u8, probe:u8)->u8 {
    ((u16::from(digest[0]) + u16::from(probe)) % u16::from(slots.max(1))) as u8
}
fn record_name(kind:&str, slot:u8)->String {
    format!("{kind}-{slot:02x}")
}

pub(crate) fn read(profile:&Path, kind:&str,key:&str,slots:u8,max:usize,ttl:Duration)->Option<Vec<u8>> {
    let digest:[u8;32]=Sha256::digest(key.as_bytes()).into();
    let dir=directory(profile,false).ok()?;
    let uid=dir.metadata().ok()?.uid();
    for probe in 0..PROBES.min(slots.max(1)) {
        let name=record_name(kind,slot(&digest,slots,probe));
        let mut file=match OpenOptions::new().read(true)
            .custom_flags(nix::libc::O_NOFOLLOW|nix::libc::O_NONBLOCK)
            .open(beneath(&dir).join(name))
        {
            Ok(file)=>file,
            Err(_)=>continue,
        };
        let Ok(meta)=file.metadata() else {continue;};
        if !meta.is_file() || meta.nlink()!=1 || meta.uid()!=uid || meta.mode()&GAME_DATA_FORBIDDEN!=0
            || meta.len()<32 || meta.len()>32+max as u64 {continue;}
        let mut stamp=[0;32];
        if file.read_exact(&mut stamp).is_err() {continue;}
        if stamp!=digest {continue;}
        if SystemTime::now().duration_since(meta.modified().ok()?).ok()?>ttl {return None;}
        let mut bytes=Vec::new();file.take(max as u64+1).read_to_end(&mut bytes).ok()?;
        return (bytes.len()<=max && bytes.len() as u64+32==meta.len()).then_some(bytes);
    }
    None
}

pub(crate) fn write(profile:&Path,kind:&str,key:&str,slots:u8,bytes:&[u8])->io::Result<()> {
    let digest:[u8;32]=Sha256::digest(key.as_bytes()).into();
    let dir=directory(profile,true)?;
    let path=beneath(&dir);
    let mut chosen=None;
    let mut vacant=None;
    for probe in 0..PROBES.min(slots.max(1)) {
        let name=record_name(kind,slot(&digest,slots,probe));
        match OpenOptions::new().read(true)
            .custom_flags(nix::libc::O_NOFOLLOW|nix::libc::O_NONBLOCK)
            .open(path.join(&name))
        {
            Ok(mut file)=>{
                let mut stamp=[0;32];
                let same=file.metadata().is_ok_and(|meta|meta.is_file())
                    && file.read_exact(&mut stamp).is_ok() && stamp==digest;
                if same {chosen=Some(name);break;}
            }
            Err(error) if error.kind()==io::ErrorKind::NotFound=>{vacant.get_or_insert(name);}
            Err(_)=>(),
        }
    }
    let name=chosen.or(vacant).unwrap_or_else(||record_name(kind,slot(&digest,slots,0)));
    let mut tmp=tempfile::NamedTempFile::new_in(&path)?;
    tmp.write_all(&digest)?;tmp.write_all(bytes)?;
    // Same owned directory, fixed basename. Persist replaces a directory entry,
    // never follows an existing destination link or changes its target.
    tmp.persist(path.join(name)).map_err(|e|e.error)?;
    Ok(())
}

#[cfg(test)]
#[test]
fn fast_surface_cache_reopens_exact_scope_and_refuses_collisions() {
    let (_root,profile)=test_profile();
    write(&profile,"history","player-one",1,b"three recent cards").unwrap();
    let get=|key,max,ttl|read(&profile,"history",key,1,max,ttl);
    assert_eq!(get("player-one",100,Duration::from_secs(60)).as_deref(),Some(&b"three recent cards"[..]));
    assert!(get("player-two",100,Duration::from_secs(60)).is_none());
    assert!(get("player-one",4,Duration::from_secs(60)).is_none());
    assert!(get("player-one",100,Duration::ZERO).is_none());
    write(&profile,"history","player-two",1,b"other account").unwrap();
    assert!(get("player-one",100,Duration::from_secs(60)).is_none());
}

#[cfg(test)]
#[test]
fn ordinary_cache_modes_are_accepted_without_following_symlinks() {
    use std::os::unix::fs::PermissionsExt;
    let (_root, profile) = test_profile();
    write(&profile, "history", "key", 1, b"card").unwrap();
    let dir = profile.join("surface-cache-v1");
    let entry = dir.join("history-00");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o775)).unwrap();
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o664)).unwrap();
    let get = || read(&profile, "history", "key", 1, 100, Duration::from_secs(60));
    assert_eq!(get().as_deref(), Some(&b"card"[..]));
    fs::rename(&entry, dir.join("another")).unwrap();
    std::os::unix::fs::symlink(dir.join("another"), &entry).unwrap();
    assert!(get().is_none());
}

#[cfg(test)]
#[test]
fn colliding_keys_probe_a_free_slot_instead_of_overwriting_each_other() {
    let (_root,profile)=test_profile();
    let slots=8u8;
    let first: [u8;32]=Sha256::digest(b"probe-a").into();
    let mut a=String::new();
    let mut b=String::new();
    let mut c=String::new();
    for index in 0..10_000 {
        let key=format!("probe-key-{index}");
        let digest:[u8;32]=Sha256::digest(key.as_bytes()).into();
        if digest[0]%slots!=first[0]%slots {continue;}
        if a.is_empty(){a=key.clone();}
        else if b.is_empty(){b=key.clone();}
        else if c.is_empty(){c=key.clone();break;}
    }
    assert!(!a.is_empty()&&!b.is_empty()&&!c.is_empty());
    write(&profile,"achievements",&a,slots,b"list-a").unwrap();
    write(&profile,"achievements",&b,slots,b"list-b").unwrap();
    write(&profile,"achievements",&c,slots,b"list-c").unwrap();
    let get=|key|read(&profile,"achievements",key,slots,100,Duration::from_secs(60));
    assert_eq!(get(&a).as_deref(),Some(&b"list-a"[..]));
    assert_eq!(get(&b).as_deref(),Some(&b"list-b"[..]));
    assert_eq!(get(&c).as_deref(),Some(&b"list-c"[..]));
    let dir=directory(&profile,false).unwrap();
    let primary=beneath(&dir).join(record_name("achievements",first[0]%slots));
    fs::remove_file(primary).unwrap();
    // Revalidation must update the original record even if an earlier slot
    // became vacant, rather than leave a second copy that could resurface.
    write(&profile,"achievements",&b,slots,b"null").unwrap();
    assert_eq!(get(&b).as_deref(),Some(&b"null"[..]));
    assert_eq!(get(&c).as_deref(),Some(&b"list-c"[..]));
    assert!(!beneath(&dir).join(record_name("achievements",first[0]%slots)).exists());
}

#[cfg(test)]
pub(crate) fn test_profile()->(tempfile::TempDir,std::path::PathBuf) {
    let root=tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
    let profile=root.path().join("service");
    fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
    (root,profile)
}
