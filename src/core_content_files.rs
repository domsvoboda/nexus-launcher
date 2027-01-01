//! Validate downloaded add-ons against their installed parent before publication.
use crate::core::{beneath, descend_game_data, invalid, owned_game_data};
use nix::fcntl::OFlag;
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

fn text(dir: &File, name: &str, owner: u32) -> io::Result<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(beneath(dir).join(name))?;
    let m = file.metadata()?;
    if !m.is_file()
        || !owned_game_data(&m, owner)
        || m.nlink() != 1
        || m.len() > 1024 * 1024
    {
        return Err(invalid("Unsafe content manifest"));
    }
    let mut value = String::new();
    file.take(1024 * 1024 + 1).read_to_string(&mut value)?;
    if value.len() > 1024 * 1024 {
        return Err(invalid("Content manifest too large"));
    }
    Ok(value)
}
fn named(dir: &File, name: &str, owner: u32) -> io::Result<String> {
    let names: Vec<_> = fs::read_dir(beneath(dir))?
        .take(4097)
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        })
        .collect();
    if names.len() != 1 {
        return Err(invalid("Missing or ambiguous package manifest"));
    }
    text(
        dir,
        names[0]
            .file_name()
            .to_str()
            .ok_or_else(|| invalid("Invalid content filename"))?,
        owner,
    )
}
#[derive(Clone)]
struct Manifest {
    store: String,
    name: String,
    publisher: String,
    version: String,
    allowed: Vec<String>,
    related:Vec<String>,
    dependency: Option<String>,
    non_dlc: bool,
}
pub(crate) fn base_metadata(dir:&File,owner:u32,expected:&str)->io::Result<Value>{let base=manifest(&named(dir,"MicrosoftGame.config",owner)?)?;if base.store!=expected{return Err(invalid("The installed base Store identity changed"));}Ok(json!({"storeId":base.store,"name":base.name,"related":base.related}))}
fn manifest(xml: &str) -> io::Result<Manifest> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|_| invalid("Invalid content manifest XML"))?;
    let root = doc.root_element();
    if root.tag_name().name() != "Game" {
        return Err(invalid("Expected Microsoft Game manifest"));
    }
    let one = |name: &str| {
        let mut nodes = root.children().filter(|n| n.has_tag_name(name));
        let first = nodes
            .next()
            .ok_or_else(|| invalid("Missing game identity"))?;
        if nodes.next().is_some() {
            return Err(invalid("Ambiguous game identity"));
        }
        Ok(first)
    };
    let identity = one("Identity")?;
    let field = |name: &str| {
        identity
            .attribute(name)
            .filter(|s| !s.is_empty() && s.len() <= 200 && !s.chars().any(char::is_control))
            .map(str::to_owned)
            .ok_or_else(|| invalid("Invalid package identity"))
    };
    let name = field("Name")?;
    if !name
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
    {
        return Err(invalid("Invalid package name"));
    }
    let publisher = field("Publisher")?;
    let version = field("Version")?;
    let parts: Vec<_> = version.split('.').collect();
    if parts.len() != 4
        || parts.iter().any(|s| {
            s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || s.parse::<u16>().is_err()
        })
    {
        return Err(invalid("Invalid package version"));
    }
    let store = one("StoreId")?.text().unwrap_or("").trim().to_owned();
    if !crate::core_entitlements::product_id(&store) {
        return Err(invalid("Invalid content Store ID"));
    }
    let mut allowed = Vec::new();
    let mut related=Vec::new();let sections:Vec<_>=root.children().filter(|n|n.has_tag_name("RelatedProducts")).collect();if sections.len()>1{return Err(invalid("Ambiguous related products"));}
    for section in sections{for node in section.children().filter(|n|n.has_tag_name("RelatedProduct")){let id=node.text().unwrap_or("").trim();if !crate::core_entitlements::product_id(id)||related.len()>=128{return Err(invalid("Invalid related product identity"));}if !related.iter().any(|v|v==id){related.push(id.to_owned());}}}
    let mut dependency = None;
    let sections: Vec<_> = root
        .children()
        .filter(|n| n.has_tag_name("AllowedProducts"))
        .collect();
    if sections.len() > 1 {
        return Err(invalid("Ambiguous allowed products"));
    }
    for section in sections {
        for node in section
            .children()
            .filter(|n| n.has_tag_name("AllowedProduct"))
        {
            let id = node.text().unwrap_or("").trim();
            if !crate::core_entitlements::product_id(id) || allowed.len() >= 128 {
                return Err(invalid("Invalid content relationships"));
            }
            allowed.push(id.to_owned());
        }
    }
    let registrations: Vec<_> = root
        .children()
        .filter(|n| n.has_tag_name("DesktopRegistration"))
        .collect();
    if registrations.len() > 1 {
        return Err(invalid("Ambiguous desktop registration"));
    }
    for registration in registrations {
        for node in registration
            .children()
            .filter(|n| n.has_tag_name("MainPackageDependency"))
        {
            if dependency.is_some() {
                return Err(invalid("Ambiguous content dependency"));
            }
            dependency = Some(
                node.attribute("Name")
                    .ok_or_else(|| invalid("Missing content dependency"))?
                    .to_owned(),
            );
        }
    }
    Ok(Manifest {
        store,
        name,
        publisher,
        version,
        allowed,
        related,
        dependency,
        non_dlc: root.children().any(|n| n.has_tag_name("Executables") || n.has_tag_name("ExecutableList")
            || n.has_tag_name("PublisherContentBaseProduct")),
    })
}
fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<_> = pattern.to_lowercase().chars().collect();
    let n: Vec<_> = name.to_lowercase().chars().collect();
    if p.len() > 260 || n.len() > 260 {
        return false;
    }
    let mut previous = vec![false; n.len() + 1];
    previous[0] = true;
    for c in p {
        let mut next = vec![false; n.len() + 1];
        if c == '*' {
            next[0] = previous[0];
        }
        for j in 1..=n.len() {
            next[j] = if c == '*' {
                previous[j] || next[j - 1]
            } else {
                previous[j - 1] && (c == '?' || c == n[j - 1])
            };
        }
        previous = next;
    }
    previous[n.len()]
}
fn entry(dir: &File, wanted: &str) -> io::Result<Option<String>> {
    let mut found = None;
    for (i, row) in fs::read_dir(beneath(dir))?.enumerate() {
        if i >= 4096 {
            return Err(invalid("Content directory too large"));
        }
        let row = row?;
        let name = row.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.eq_ignore_ascii_case(wanted) {
            if found.is_some() {
                return Err(invalid("Ambiguous content filename"));
            }
            found = Some(name.to_owned());
        }
    }
    Ok(found)
}
fn configuration(dir:&File,owner:u32,allow_source_only:bool)->io::Result<(String,Vec<String>)>{
 let root=entry(dir,"MicrosoftGame.config")?.map(|name|text(dir,&name,owner).map(|xml|(xml,vec![name]))).transpose()?;let mut source=None;
 if let Some(src)=entry(dir,"SRC")?{let folder=descend_game_data(dir.try_clone()?,Path::new(&src),owner)?;if let Some(config)=entry(&folder,"MicrosoftGame.config")?{source=Some((text(&folder,&config,owner)?,vec![src,config]));}}
 match (root,source){(Some((a,_)),Some((b,physical)))=>{if a!=b{return Err(invalid("Root and SRC content metadata disagree"));}Ok((b,physical))},(Some(root),None)=>Ok(root),(None,Some(source))if allow_source_only=>Ok(source),_=>Err(invalid("Missing or ambiguous package manifest"))}
}

struct Group {
    source: Option<Vec<String>>,
    destination: Vec<String>,
    prefix: Vec<String>,
    pattern: String,
    exclude: Option<Vec<String>>,
    optional_windows_registration:bool,
    flat_delocalized_esm: bool,
    optional_launch_xvd: bool,
}
fn parts(value: &str, optional: bool) -> io::Result<Vec<String>> {
    if (!optional && value.is_empty())
        || value.starts_with("//")
        || value.starts_with("\\\\")
        || value.chars().any(|c| c == ':' || c.is_control())
    {
        return Err(invalid("Unsupported content layout path"));
    }
    let parts: Vec<_> = value
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .map(str::to_owned)
        .collect();
    if parts.iter().any(|p| p == "..") {
        return Err(invalid("Content layout escapes the package"));
    }
    Ok(parts)
}
fn same(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.eq_ignore_ascii_case(b))
}
fn excluded(group: &Group, relative: &[String]) -> bool {
    group.exclude.as_ref().is_some_and(|exclude| {
        exclude.len() == relative.len() && exclude.iter().zip(relative).all(|(p, n)| glob(p, n))
    })
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum PayloadCoordinate {
    Source,
    Destination,
    Extracted,
}

fn payload(dir: &File, owner: u32, groups: &[Group], coordinate: PayloadCoordinate) -> io::Result<()> {
    let extracted = coordinate == PayloadCoordinate::Extracted;
    'groups: for group in groups {
        let optional_launch_xvd = extracted && group.optional_launch_xvd;
        let leading = if coordinate == PayloadCoordinate::Source {
            group
                .source
                .as_ref()
                .ok_or_else(|| invalid("Host build source is not a package directory"))?
        } else {
            &group.destination
        };
        let mut folder = dir.try_clone()?;
        for (index, part) in leading.iter().chain(&group.prefix).enumerate() {
            let name = match entry(&folder, part)? {
                Some(name) => name,
                None if group.optional_windows_registration => continue 'groups,
                // The declared parent is still required. Only the exact, single
                // DelocalizedESM directory may be absent from an installed tree.
                None if extracted && group.flat_delocalized_esm && index == leading.len() => break,
                None => return Err(invalid("A declared content directory is missing")),
            };
            folder = descend_game_data(folder, Path::new(&name), owner)?;
        }
        let mut found = false;
        for (i, row) in fs::read_dir(beneath(&folder))?.enumerate() {
            if i >= 4096 {
                return Err(invalid("Content directory too large"));
            }
            let row = row?;
            let name = row.file_name();
            let Some(name) = name.to_str() else { continue };
            let mut relative = group.prefix.clone();
            relative.push(name.into());
            if !glob(&group.pattern, name) || excluded(group, &relative) {
                continue;
            }
            let m = fs::symlink_metadata(row.path())?;
            let safe = m.is_file() && owned_game_data(&m, owner);
            if !safe && (group.optional_windows_registration || optional_launch_xvd) {
                return Err(invalid("Unsafe Windows package resource"));
            }
            if safe {
                found = true;
            }
        }
        if !found && !group.optional_windows_registration && !optional_launch_xvd {
            return Err(invalid("A declared content file group is missing"));
        }
    }
    Ok(())
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Compatibility {
    pub non_dlc: bool,
    pub bare_parent: bool,
    pub long_exclude: bool,
}

fn layout(dir: &File, owner: u32, physical: &[String]) -> io::Result<Compatibility> {
    let mut compatibility = Compatibility::default();
    let mut names = Vec::new();
    for (i, row) in fs::read_dir(beneath(dir))?.enumerate() {
        if i >= 4096 {
            return Err(invalid("Content directory too large"));
        }
        let row = row?;
        if let Some(name) = row.file_name().to_str() {
            let lower = name.to_ascii_lowercase();
            if lower
                .strip_prefix("layout_")
                .and_then(|n| n.strip_suffix(".xml"))
                .is_some_and(crate::core_package_plan::content_id)
            {
                names.push(name.to_owned());
            }
        }
    }
    if names.len() != 1 {
        return Err(invalid("Missing or ambiguous content layout"));
    }
    let xml = text(dir, &names[0], owner)?;
    let doc = roxmltree::Document::parse(&xml).map_err(|_| invalid("Invalid content layout"))?;
    if doc.root_element().tag_name().name() != "Package" {
        return Err(invalid("Unsupported content layout"));
    }
    let mut groups = Vec::new();
    for node in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "FileGroup")
    {
        if groups.len() >= 256 || node.ancestors().count() > 18 {
            return Err(invalid("Content layout limit exceeded"));
        }
        let source = node
            .attribute("SourcePath")
            .ok_or_else(|| invalid("Missing content source path"))?;
        if source.is_empty() || source.contains(['*', '?']) || source.chars().any(char::is_control)
        {
            return Err(invalid("Unsupported content source path"));
        }
        let host = source.starts_with("//")
            || source.starts_with("\\\\")
            || (source
                .as_bytes()
                .get(0)
                .is_some_and(u8::is_ascii_alphabetic)
                && source.as_bytes().get(1) == Some(&b':')
                && source
                    .as_bytes()
                    .get(2)
                    .is_some_and(|c| matches!(c, b'/' | b'\\')));
        // A parent-relative build path (including a bare "..") is declaration-only,
        // just like an absolute build path. Never use either as an on-disk coordinate.
        let mut suffix = source;
        while let Some(rest) = suffix.strip_prefix("../").or_else(|| suffix.strip_prefix("..\\")) {
            suffix = rest;
        }
        let prefixed_parent = suffix != source;
        if prefixed_parent && (suffix.starts_with(['/', '\\']) || parts(suffix, false)?.is_empty()) {
            return Err(invalid("Unsupported content source path"));
        }
        let parent_relative = source == ".." || prefixed_parent;
        compatibility.bare_parent |= source == "..";
        let destination = node.attribute("DestinationPath");
        if (host || parent_relative) && destination.is_none_or(str::is_empty) {
            return Err(invalid("Build source requires an explicit destination"));
        }
        let source = if host || parent_relative {
            None
        } else {
            Some(parts(source, false)?)
        };
        let explicit_destination = destination.is_some_and(|path| !path.is_empty());
        let destination = parts(destination.unwrap_or(""), true)?;
        let mut include = parts(
            node.attribute("Include")
                .ok_or_else(|| invalid("Missing content include"))?,
            false,
        )?;
        let pattern = include
            .pop()
            .ok_or_else(|| invalid("Missing content filename"))?;
        if destination
            .iter()
            .chain(&include)
            .any(|p| p.contains(['*', '?']))
        {
            return Err(invalid("Unsupported content directory wildcard"));
        }
        // R2 reads this attribute into a MAX_PATH byte buffer. This is a
        // reader limitation, not a package validity or Windows rule.
        compatibility.long_exclude |= node.attribute("Exclude").is_some_and(|s| s.len() >= 260);
        let exclude = node
            .attribute("Exclude")
            .filter(|s| !s.is_empty())
            .map(|s| parts(s, false))
            .transpose()?;
        // The pinned Linux streaming SDK can omit Windows PRI/localized shell
        // registration resources. Never exempt Game chunks, config, arbitrary
        // destinations, host paths or any payload group from validation.
        let registration=node.ancestors().any(|n|n.has_tag_name("Chunk")&&n.attribute("Id")==Some("Registration"));
        let optional_windows_registration=registration&&include.is_empty()&&source.as_ref().is_some_and(|s|same(s,&destination))&&((destination.is_empty()&&pattern.eq_ignore_ascii_case("resources.pri"))||(same(&destination,&["resources".into()])&&pattern=="*.*"));
        // Some extracted desktop DLC layouts describe build folders and an XVD
        // container, neither of which is part of their deployed loose payload.
        // Match only the observed declarations, not game names or store IDs.
        let root_source = source.as_ref().is_some_and(Vec::is_empty);
        let simple_group = explicit_destination && root_source
            && node.attribute("Exclude").is_none() && !node.has_children();
        let flat_delocalized_esm = simple_group
            && matches!(destination.as_slice(), [name] if name.eq_ignore_ascii_case("Data"))
            && matches!(include.as_slice(), [name] if name.eq_ignore_ascii_case("DelocalizedESM"))
            && pattern.to_ascii_lowercase().ends_with(".esm");
        let optional_launch_xvd = simple_group && destination.is_empty() && include.is_empty()
            && pattern.eq_ignore_ascii_case("*.xvd")
            && node.parent().is_some_and(|chunk| {
                chunk.has_tag_name("Chunk") && chunk.attribute("Marker") == Some("Launch")
            });
        groups.push(Group {
            optional_windows_registration,
            flat_delocalized_esm,
            optional_launch_xvd,
            source,
            destination,
            prefix: include,
            pattern,
            exclude,
        });
    }
    if groups.is_empty() {
        return Err(invalid("Content layout has no file groups"));
    }
    let config = vec!["MicrosoftGame.config".to_owned()];
    let mut declarations = Vec::new();
    for group in &groups {
        if !glob(&group.pattern, &config[0]) {
            continue;
        }
        let mut relative = group.prefix.clone();
        relative.extend(config.clone());
        if excluded(group, &relative) {
            continue;
        }
        let source = group
            .source
            .as_ref()
            .map(|source| source.iter().chain(&relative).cloned().collect::<Vec<_>>());
        let destination = group
            .destination
            .iter()
            .chain(&relative)
            .cloned()
            .collect::<Vec<_>>();
        if source.as_ref().is_some_and(|source| same(source, physical))
            || same(&destination, physical)
        {
            declarations.push((source, destination));
        }
    }
    if declarations.len() != 1 {
        return Err(invalid(
            "Content metadata must have exactly one layout mapping",
        ));
    }
    let (source, destination) = &declarations[0];
    let source_coordinate =
        source.as_ref().is_some_and(|source| same(source, physical)) && same(destination, &config);
    let destination_coordinate = same(destination, physical);
    let strict = match (source_coordinate, destination_coordinate) {
        (true, true) => {
            if groups
                .iter()
                .all(|g| g.source.as_ref().is_some_and(|s| same(s, &g.destination)))
            {
                payload(dir, owner, &groups, PayloadCoordinate::Source)
            } else {
                let source = payload(dir, owner, &groups, PayloadCoordinate::Source);
                let destination = payload(dir, owner, &groups, PayloadCoordinate::Destination);
                match (source, destination) {
                    (Ok(()), Ok(())) => {
                        return Err(invalid("Content layout has two distinct valid coordinates"));
                    }
                    (Ok(()), Err(_)) | (Err(_), Ok(())) => Ok(()),
                    (Err(e), Err(_)) => Err(e),
                }
            }
        }
        (true, false) => payload(dir, owner, &groups, PayloadCoordinate::Source),
        (false, true) => payload(dir, owner, &groups, PayloadCoordinate::Destination),
        _ => Err(invalid(
            "Content metadata is not at a declared layout location",
        )),
    };
    // A real declared coordinate outranks the extracted compatibility view.
    if strict.is_err() && destination_coordinate
        && groups.iter().any(|g| g.flat_delocalized_esm || g.optional_launch_xvd)
    {
        payload(dir, owner, &groups, PayloadCoordinate::Extracted)
    } else {
        strict
    }?;
    Ok(compatibility)
}
// Completed receipts may predate the PC-only DLC policy. Return compatibility
// separately, and only after all ownership, identity and payload checks pass.
pub(crate) fn inspect(
    base: &File,
    addon: &File,
    owner: u32,
    base_id: &str,
    addon_id: &str,
    family: Option<&str>,
    allow_source_only:bool,
) -> io::Result<(Value, Compatibility)> {
    let base = manifest(&named(base, "MicrosoftGame.config", owner)?)?;
    let (configuration, physical) = configuration(addon, owner,allow_source_only)?;
    let content = manifest(&configuration)?;
    let xml = named(addon, "appxmanifest.xml", owner)?;
    let doc = roxmltree::Document::parse(&xml).map_err(|_| invalid("Invalid appx manifest"))?;
    let root = doc.root_element();
    let identities: Vec<_> = root
        .children()
        .filter(|n| n.has_tag_name("Identity"))
        .collect();
    let dependencies: Vec<_> = root
        .children()
        .filter(|n| n.has_tag_name("Dependencies"))
        .flat_map(|n| {
            n.children()
                .filter(|c| c.has_tag_name("MainPackageDependency"))
        })
        .collect();
    if root.tag_name().name() != "Package"
        || identities.len() != 1
        || dependencies.len() != 1
        || base.store != base_id
        || content.store != addon_id
        || content.publisher != base.publisher
        || content.dependency.as_deref() != Some(&base.name)
        || !content.allowed.iter().any(|p| p == base_id)
        // The Store catalog and the package manifest can spell the same name
        // with different ASCII casing. Still require the whole name before '_'.
        || family.is_some_and(|family| {
            family
                .split_once('_')
                .is_none_or(|(name, _)| !name.eq_ignore_ascii_case(&content.name))
        })
    {
        return Err(invalid(
            "Downloaded content does not belong to this base game",
        ));
    }
    let identity = identities[0];
    if identity.attribute("Name") != Some(&content.name)
        || identity.attribute("Publisher") != Some(&content.publisher)
        || identity.attribute("Version") != Some(&content.version)
        || dependencies[0].attribute("Name") != Some(&base.name)
    {
        return Err(invalid("Content package identities disagree"));
    }
    let mut compatibility = layout(addon, owner, &physical)?;
    compatibility.non_dlc = content.non_dlc || root.children().any(|n| n.has_tag_name("Applications"));
    Ok((
        json!({"name":content.name,"version":content.version,"productId":content.store,"parent":base.store}),
        compatibility,
    ))
}

fn verify_inner(base: &File, addon: &File, owner: u32, base_id: &str, addon_id: &str,
                family: &str, staged: bool) -> io::Result<Value> {
    let (proof, compatibility) = inspect(base, addon, owner, base_id, addon_id, Some(family), staged)?;
    if compatibility.non_dlc { return Err(invalid("Unsupported PC add-on manifest")); }
    Ok(proof)
}

/// Only call after full payload validation in an owned, stopped transfer stage.
/// Preserve the exact source XML bytes, never invent or rewrite package identity.
pub(crate) fn materialize_configuration(addon:&File,owner:u32)->io::Result<()>{
    let (configuration, _) = configuration(addon, owner, true)?;
    if entry(addon, "MicrosoftGame.config")?.is_some() { return Ok(()); }
    publish_root_configuration(addon, |file| file.write_all(configuration.as_bytes()))
}

fn publish_root_configuration(addon: &File, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    use nix::fcntl::{renameat2, RenameFlags};
    let folder = beneath(addon);
    // A failed or interrupted copy must leave SRC-only stages retryable.
    let mut file = tempfile::Builder::new().prefix(".nexus-content-config-").tempfile_in(&folder)?;
    write(file.as_file_mut())?;
    file.as_file().sync_all()?;
    renameat2(None, file.path(), None, folder.join("MicrosoftGame.config").as_path(), RenameFlags::RENAME_NOREPLACE)?;
    addon.sync_all()
}

/// Private incoming stages may have only the layout-declared SRC metadata.
/// Completed legacy/native discovery retains its existing root requirement.
pub(crate) fn verify_staged(base:&File,addon:&File,owner:u32,base_id:&str,addon_id:&str,family:&str)->io::Result<Value>{verify_inner(base,addon,owner,base_id,addon_id,family,true)}
/// Native receipts retain package-family admission.
pub(crate) fn verify(
    base: &File,
    addon: &File,
    owner: u32,
    base_id: &str,
    addon_id: &str,
    family: &str,
) -> io::Result<Value> {
    verify_inner(base, addon, owner, base_id, addon_id, family,false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_root_configuration_write_keeps_src_only_stage_retryable() {
        let stage = tempfile::tempdir().unwrap();
        let src = stage.path().join("SRC");
        fs::create_dir(&src).unwrap();
        let xml = b"<Game>verified fixture</Game>";
        fs::write(src.join("MicrosoftGame.config"), xml).unwrap();
        let addon = File::open(stage.path()).unwrap();
        let owner = addon.metadata().unwrap().uid();
        let root = stage.path().join("MicrosoftGame.config");
        let error = publish_root_configuration(&addon, |file| {
            file.write_all(&xml[..6])?;
            Err(io::Error::from_raw_os_error(nix::libc::ENOSPC))
        }).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(nix::libc::ENOSPC));
        assert!(!root.exists());
        materialize_configuration(&addon, owner).unwrap();
        assert_eq!(fs::read(&root).unwrap(), xml);
        let error = publish_root_configuration(&addon, |file| file.write_all(b"unexpected replacement")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(root).unwrap(), xml);
    }

    const DLC_LAYOUT: &str = r#"<Package>
      <Chunk Id="1001" Tags="OmitFromDisc">
        MASTER_GROUPS
        <FileGroup SourcePath=".\" DestinationPath=".\Data" Include="TITLE - Main*.ba2"/>
        <FileGroup SourcePath=".\" DestinationPath=".\Data" Include="TITLE - Textures*.ba2"/>
      </Chunk>
      <Chunk Id="1030" Languages="fr-CA;fr-FR;fr-BE;fr-CH" Tags="OmitFromDisc">
        <FileGroup SourcePath=".\" DestinationPath=".\Data" Include="TITLE - Voices_fr*.ba2"/>
      </Chunk>
      <Chunk Id="1002" Marker="Launch">
        <FileGroup SourcePath="." DestinationPath="." Include="*.Config"/>
        <FileGroup SourcePath=".\Config\Images\" DestinationPath=".\Config\Images\" Include="*.png"/>
        <FileGroup SourcePath="." DestinationPath="." Include="*.xvd"/>
      </Chunk>
    </Package>"#;

    fn extracted_dlc(title: &str, masters: &[&str]) -> (tempfile::TempDir, String) {
        // Reduced file groups and empty stand-ins for the published #517 package trees.
        let stage = tempfile::tempdir().unwrap();
        let root = stage.path();
        fs::create_dir(root.join("Data")).unwrap();
        fs::create_dir_all(root.join("Config/Images")).unwrap();
        let mut groups = String::new();
        for master in masters {
            groups.push_str(&format!(
                r#"<FileGroup SourcePath=".\" DestinationPath=".\Data" Include="DelocalizedESM\{master}*.esm"/>"#
            ));
            fs::write(root.join(format!("Data/{master}.esm")), []).unwrap();
        }
        for suffix in ["Main01", "Textures", "Voices_fr"] {
            fs::write(root.join(format!("Data/{title} - {suffix}.ba2")), []).unwrap();
        }
        fs::write(root.join("Config/Images/Logo.png"), []).unwrap();
        fs::write(root.join("MicrosoftGame.config"), []).unwrap();
        (stage, DLC_LAYOUT.replace("MASTER_GROUPS", &groups).replace("TITLE", title))
    }

    fn check_dlc(root: &Path, xml: &str) -> io::Result<()> {
        fs::write(root.join("layout_00000042-1111-2222-3333-444444444444.xml"), xml)?;
        let dir = crate::core::directory(root)?;
        layout(&dir, dir.metadata()?.uid(), &["MicrosoftGame.config".into()]).map(|_| ())
    }

    #[test]
    fn catalog_family_package_name_ignores_ascii_case_only() {
        const BASE: &str = "BTC0L0BW6LWC";
        const ADDON: &str = "9MV44LWL6P4Q";
        let stage = tempfile::tempdir().unwrap();
        let base = stage.path().join("base");
        let addon = stage.path().join("addon");
        fs::create_dir(&base).unwrap();
        fs::create_dir(&addon).unwrap();
        fs::write(base.join("MicrosoftGame.config"), format!(r#"<Game><Identity Name="Fixture.Base" Publisher="CN=Fixture" Version="1.0.0.0"/><StoreId>{BASE}</StoreId></Game>"#)).unwrap();
        let config = format!(r#"<Game><Identity Name="Fixture.Robocop" Publisher="CN=Fixture" Version="1.0.0.0"/><StoreId>{ADDON}</StoreId><AllowedProducts><AllowedProduct>{BASE}</AllowedProduct></AllowedProducts><DesktopRegistration><MainPackageDependency Name="Fixture.Base"/></DesktopRegistration></Game>"#);
        fs::write(addon.join("MicrosoftGame.config"), &config).unwrap();
        let appx = r#"<Package><Identity Name="Fixture.Robocop" Publisher="CN=Fixture" Version="1.0.0.0"/><Dependencies><MainPackageDependency Name="Fixture.Base"/></Dependencies></Package>"#;
        fs::write(addon.join("appxmanifest.xml"), appx).unwrap();
        check_dlc(&addon, r#"<Package><FileGroup SourcePath="." DestinationPath="\" Include="MicrosoftGame.config"/></Package>"#).unwrap();
        let base = crate::core::directory(&base).unwrap();
        let dir = crate::core::directory(&addon).unwrap();
        let owner = dir.metadata().unwrap().uid();

        for verify in [verify_staged, verify] {
            for family in ["Fixture.Robocop_pub", "Fixture.RoboCop_pub"] {
                assert_eq!(verify(&base, &dir, owner, BASE, ADDON, family).unwrap()["name"], "Fixture.Robocop");
            }
            for family in ["Fixture.RoboCopExtra_pub", "Fixture.RoboCop", "Fixture.Spawn_pub"] {
                assert!(verify(&base, &dir, owner, BASE, ADDON, family).is_err(), "{family}");
            }
        }

        fs::write(addon.join("MicrosoftGame.config"), config.replace("Fixture.Base", "Fixture.Other")).unwrap();
        assert!(verify_staged(&base, &dir, owner, BASE, ADDON, "Fixture.RoboCop_pub").is_err());
        for tag in ["<ExecutableList><Executable Name=\"other.exe\"/></ExecutableList>", "<ExecutableList/>",
                    "<Executables/>", "<PublisherContentBaseProduct/>"] {
            fs::write(addon.join("MicrosoftGame.config"), config.replace("</Game>", &format!("{tag}</Game>"))).unwrap();
            assert!(verify_staged(&base, &dir, owner, BASE, ADDON, "Fixture.RoboCop_pub").is_err());
            assert!(inspect(&base, &dir, owner, BASE, ADDON, Some("Fixture.RoboCop_pub"),false).unwrap().1.non_dlc);
        }
        fs::write(addon.join("MicrosoftGame.config"), config).unwrap();
        for bad in [appx.replace(r#"<MainPackageDependency Name="Fixture.Base"/>"#, ""),
                    appx.replace("</Dependencies>", r#"<MainPackageDependency Name="Fixture.Base"/></Dependencies>"#),
                    appx.replace("</Package>", "<Applications><Application/></Applications></Package>")] {
            fs::write(addon.join("appxmanifest.xml"), bad).unwrap();
            for verify in [verify_staged, verify] {
                assert!(verify(&base, &dir, owner, BASE, ADDON, "Fixture.RoboCop_pub").is_err());
            }
        }
        fs::write(addon.join("appxmanifest.xml"), appx.replace("CN=Fixture", "CN=Other")).unwrap();
        assert!(verify_staged(&base, &dir, owner, BASE, ADDON, "Fixture.RoboCop_pub").is_err());
    }

    #[test]
    fn parent_build_source_requires_payload_at_the_package_destination() {
        // Reduced layout from the Classic Obi-Wan DLC in #722.
        let stage = tempfile::tempdir().unwrap();
        let root = stage.path().join("DLC");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("MicrosoftGame.config"), []).unwrap();
        let payload = "CP_1STPARTYPURCHASE.DAT";
        let deployed = root.join(payload);
        fs::write(&deployed, b"deployed payload").unwrap();
        let xml = r#"<Package>
          <Chunk Id="Registration">
            <FileGroup SourcePath="." DestinationPath="\" Include="MicrosoftGame.config"/>
          </Chunk>
          <Chunk Id="1000">
            <FileGroup SourcePath=".." DestinationPath="\" Include="CP_1STPARTYPURCHASE.DAT"/>
          </Chunk>
        </Package>"#;
        check_dlc(&root, xml).unwrap();

        for bad_group in [
            r#"SourcePath="..""#,
            r#"SourcePath=".." DestinationPath="""#,
            r#"SourcePath=".." DestinationPath="..""#,
            r#"SourcePath="Safe\.." DestinationPath="\""#,
        ] {
            let bad_xml = xml.replace(r#"SourcePath=".." DestinationPath="\""#, bad_group);
            assert!(check_dlc(&root, &bad_xml).is_err(), "{bad_group}");
        }

        fs::rename(&deployed, stage.path().join(payload)).unwrap();
        assert!(check_dlc(&root, xml).is_err());
        std::os::unix::fs::symlink(Path::new("..").join(payload), &deployed).unwrap();
        assert!(check_dlc(&root, xml).is_err());
    }

    #[test]
    fn deployed_dlc_uses_flat_masters_and_absent_launch_container() {
        for (title, masters) in [
            ("ShatteredSpace", &["ShatteredSpace"][..]),
            ("SFBGS050", &["SFBGS050", "BlueprintShips-SFBGS050"][..]),
        ] {
            let (stage, xml) = extracted_dlc(title, masters);
            let root = stage.path();
            check_dlc(root, &xml).unwrap();
            let file = root.join(format!("Data/{}.esm", masters.last().unwrap()));
            fs::remove_file(&file).unwrap();
            assert!(check_dlc(root, &xml).is_err());
            fs::write(file, []).unwrap();
            fs::remove_file(root.join(format!("Data/{title} - Textures.ba2"))).unwrap();
            assert!(check_dlc(root, &xml).is_err());
        }
    }

    #[test]
    fn deployed_dlc_fallback_does_not_hide_bad_paths_or_other_groups() {
        let (stage, xml) = extracted_dlc("ShatteredSpace", &["ShatteredSpace"]);
        let root = stage.path();
        assert!(check_dlc(root, &xml.replace("DelocalizedESM", "OtherDirectory")).is_err());
        assert!(check_dlc(root, &xml.replace("Marker=\"Launch\"", "Marker=\"Other\"")).is_err());
        assert!(check_dlc(root, &xml.replace("Include=\"*.xvd\"", "Include=\"Missing.xvd\"")).is_err());
        fs::write(root.join("package.xvd"), []).unwrap();
        check_dlc(root, &xml).unwrap();
        fs::remove_file(root.join("package.xvd")).unwrap();
        std::os::unix::fs::symlink("missing", root.join("package.xvd")).unwrap();
        assert!(check_dlc(root, &xml).is_err());
        fs::remove_file(root.join("package.xvd")).unwrap();
        let nested = root.join("Data/DelocalizedESM");
        fs::create_dir(&nested).unwrap();
        assert!(check_dlc(root, &xml).is_err());
        fs::write(nested.join("ShatteredSpace.esm"), []).unwrap();
        check_dlc(root, &xml).unwrap();
        fs::remove_file(nested.join("ShatteredSpace.esm")).unwrap();
        fs::remove_dir(&nested).unwrap();
        std::os::unix::fs::symlink(".", nested).unwrap();
        assert!(check_dlc(root, &xml).is_err());
    }

    #[test]
    fn deployed_dlc_compatibility_does_not_override_a_valid_declared_source() {
        let (stage, xml) = extracted_dlc("ShatteredSpace", &["ShatteredSpace"]);
        let root = stage.path();
        fs::create_dir(root.join("DelocalizedESM")).unwrap();
        fs::write(root.join("DelocalizedESM/ShatteredSpace.esm"), []).unwrap();
        for suffix in ["Main01", "Textures", "Voices_fr"] {
            fs::write(root.join(format!("ShatteredSpace - {suffix}.ba2")), []).unwrap();
        }
        fs::write(root.join("package.xvd"), []).unwrap();
        check_dlc(root, &xml).unwrap();
        fs::rename(root.join("Data"), root.join("Data-not-deployed")).unwrap();
        check_dlc(root, &xml).unwrap();
    }
}
