//! Only a managed base transfer can establish a missing StoreId binding.
//! An existing receipt can replay it offline, never mint one from local XML.
use super::{content_id, invalid, market_code, product_id, windows_package_entry, APPX_NS, NAMED_BASE_SCHEMA};
use roxmltree::Node;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read};

pub(super) const SEAL: &str = "catalogBindingSha256";
pub(super) type Lookup = fn(&str, &str, &str) -> io::Result<String>;

pub(super) enum Binding<'a> {
    Strict,
    Finish(&'a Value, Lookup, &'a mut Option<String>),
    Saved(&'a Value),
}

fn mismatch() -> io::Error {
    invalid("Installed Store ID does not match the selected base game")
}

fn one<'a, 'd>(parent: Node<'a, 'd>, tag: &str) -> io::Result<Node<'a, 'd>> {
    let mut nodes = parent.children().filter(|n| n.has_tag_name(tag));
    let node = nodes.next().ok_or_else(mismatch)?;
    if nodes.next().is_some() || node.tag_name().namespace() != parent.tag_name().namespace() {
        return Err(mismatch());
    }
    Ok(node)
}

// Windows PackageFamilyName, as in XGR GetPackageFamilyName: the first
// 64 bits of SHA-256 over UTF-16LE Publisher, followed by one padding bit.
fn family(name: &str, publisher: &str) -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghjkmnpqrstvwxyz";
    let bytes: Vec<_> = publisher.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let hash = Sha256::digest(bytes);
    let bits = u128::from(u64::from_be_bytes(hash[..8].try_into().unwrap())) << 1;
    let mut result = format!("{name}_");
    for pos in (0..13).rev() {
        result.push(ALPHABET[((bits >> (pos * 5)) & 31) as usize] as char);
    }
    result
}

impl Binding<'_> {
    pub(super) fn needs_family(&self, game: Node<'_, '_>, base: &str) -> io::Result<bool> {
        let mut ids = game.children().filter(|node| node.has_tag_name("StoreId"));
        if let Some(id) = ids.next() {
            if id.text().map(str::trim) != Some(base)
                || ids.next().is_some()
                || matches!(self, Self::Saved(row) | Self::Finish(row, ..) if row.get(SEAL).is_some())
            {
                return Err(mismatch());
            }
            return Ok(false);
        }
        if matches!(self, Self::Strict)
            || game.tag_name().namespace().is_some()
            || game.descendants().any(|n| {
                n.tag_name().name().eq_ignore_ascii_case("StoreId")
                    || n.attributes().any(|a| a.name().eq_ignore_ascii_case("StoreId"))
            })
        {
            return Err(mismatch());
        }
        Ok(true)
    }

    pub(super) fn verify<'a>(self, dir: &File, game: Node<'a, '_>, appx: &mut File) -> io::Result<&'a str> {
        let row = match self {
            Self::Strict => return Err(mismatch()),
            Self::Finish(row, ..) | Self::Saved(row) => row,
        };
        if !matches!(row["schema"].as_u64(), Some(2 | 3 | NAMED_BASE_SCHEMA))
            || !row["kind"].is_null()
            || !row["parentInstall"].is_null()
            || row["adoptedLegacy"] == true
            || crate::core_saved_accounts::license_account(&row["licenseAccount"]).is_none()
        {
            return Err(mismatch());
        }
        let base = row["base"].as_str().filter(|s| product_id(s)).ok_or_else(mismatch)?;
        let market = row["market"].as_str().filter(|s| market_code(s)).ok_or_else(mismatch)?;
        let content = row["content"].as_str().filter(|s| content_id(s)).ok_or_else(mismatch)?;
        for manifest in ["MicrosoftGame.config", "appxmanifest.xml"] {
            windows_package_entry(dir, manifest)?.ok_or_else(mismatch)?;
        }
        let mut xml = String::new();
        appx.take(1024 * 1024 + 1).read_to_string(&mut xml)?;
        if xml.len() > 1024 * 1024 {
            return Err(mismatch());
        }
        let doc = roxmltree::Document::parse(&xml).map_err(|_| mismatch())?;
        let pkg = doc.root_element();
        let identity = one(game, "Identity")?;
        let other = one(pkg, "Identity")?;
        let name = identity.attribute("Name").ok_or_else(mismatch)?;
        let publisher = identity.attribute("Publisher").filter(|s| !s.trim().is_empty()).ok_or_else(mismatch)?;
        let exe = one(one(game, "ExecutableList")?, "Executable")?;
        let path = exe.attribute("Name").ok_or_else(mismatch)?;
        let app = one(one(pkg, "Applications")?, "Application")?;
        if !pkg.has_tag_name((APPX_NS, "Package"))
            || other.attribute("ProcessorArchitecture") != Some("x64")
            || !one(pkg, "Dependencies")?.children().any(|n| {
                n.has_tag_name((APPX_NS, "TargetDeviceFamily")) && n.attribute("Name") == Some("Windows.Desktop")
            })
            || identity.attribute("Version").and_then(crate::core_game_updates::version).is_none()
            || ["Name", "Publisher", "Version"].iter().any(|&a| identity.attribute(a) != other.attribute(a))
            || exe.attribute("TargetDeviceFamily") != Some("PC")
            || !matches!(exe.attribute("IsDevOnly"), None | Some("false" | "0"))
            || exe.attribute("Id").is_none_or(|s| s.trim().is_empty() || Some(s) != app.attribute("Id"))
            || !app.attribute("Executable").is_some_and(|s| super::equivalent_package_path(s, path))
        {
            return Err(mismatch());
        }
        let expected = family(name, publisher);
        // The private receipt (not the writable game directory) pins the
        // exact selection and both original manifests across restarts.
        let binding = (
            "catalog-v1",
            &row["offer"],
            base,
            market,
            content,
            &row["licenseAccount"],
            &expected,
            game.document().input_text(),
            &xml,
        );
        let bytes = serde_json::to_vec(&binding).map_err(|_| mismatch())?;
        let seal = format!("{:x}", Sha256::digest(bytes));
        match self {
            Self::Finish(_, lookup, out) if row.get(SEAL).is_none() && lookup(market, base, content)? == expected => {
                *out = Some(seal);
            }
            Self::Saved(_) if row[SEAL] == seal => (),
            _ => return Err(mismatch()),
        }
        Ok(path)
    }
}

#[cfg(test)]
#[path = "core_install_identity_tests.rs"]
mod tests;
