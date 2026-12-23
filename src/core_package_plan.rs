//! Public package resolution is not an account license or install admission.
use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::core::{beneath, invalid};
use crate::core_account::{cli, read_bounded_until_cancelled};
use crate::core_entitlements::{market_code, product_id};

const LIMIT: usize = 256_000;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const PREVIEW_TTL: Duration = Duration::from_secs(60);
const PREVIEW_LIMIT: usize = 8;

fn bad_plan() -> io::Error { invalid("Invalid Store package plan") }

pub(crate) fn content_id(s: &str) -> bool {
    s.len() == 36 && s.bytes().enumerate().all(|(i, c)| {
        if matches!(i, 8 | 13 | 18 | 23) { c == b'-' }
        else { c.is_ascii_digit() || (b'a'..=b'f').contains(&c) }
    })
}

fn label(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty() && s.len() <= 500 && !s.chars().any(char::is_control))
}

fn family(s: &str) -> bool {
    s.len() <= 200 && s.split_once('_').is_some_and(|(name, publisher)| {
        !name.is_empty() && !publisher.is_empty()
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
            && publisher.bytes().all(|c| c.is_ascii_alphanumeric())
    })
}

fn optional_string(value: &Value, predicate: fn(&str) -> bool) -> io::Result<Option<&str>> {
    if value.is_null() { Ok(None) }
    else { value.as_str().filter(|s| predicate(s)).map(Some).ok_or_else(bad_plan) }
}

fn optional_size(value: &Value) -> io::Result<Option<u64>> {
    if value.is_null() { Ok(None) }
    else { value.as_u64().filter(|value| (1..=MAX_SAFE_INTEGER).contains(value)).map(Some).ok_or_else(bad_plan) }
}

fn parse(raw: &[u8], root: &str, market: &str) -> io::Result<Value> {
    if raw.len() > LIMIT || !product_id(root) || !market_code(market) { return Err(bad_plan()); }
    let result: Value = serde_json::from_slice(raw).map_err(|_| bad_plan())?;
    if result["schema"].as_u64() != Some(1) || result["rootProductId"].as_str() != Some(root)
        || result["market"].as_str() != Some(market) { return Err(bad_plan()); }
    let rows = result["choices"].as_array().filter(|rows| rows.len() <= 128).ok_or_else(bad_plan)?;
    let mut content_ids = HashSet::new();
    let mut supported_count = 0;
    let mut supported_game_count = 0;
    let mut projected = Vec::new();
    for item in rows {
        let product = item["productId"].as_str().filter(|id| product_id(id)).ok_or_else(bad_plan)?;
        let cid = item["contentId"].as_str().filter(|id| content_id(id)).ok_or_else(bad_plan)?;
        if !content_ids.insert(cid) { return Err(bad_plan()); }
        let title = label(&item["title"]).ok_or_else(bad_plan)?;
        let platform = label(&item["platform"]).ok_or_else(bad_plan)?;
        let format = label(&item["packageFormat"]).ok_or_else(bad_plan)?;
        let kind = label(&item["kind"]).ok_or_else(bad_plan)?;
        let supported = item["supported"].as_bool().ok_or_else(bad_plan)?;
        let parent = optional_string(&item["parentProductId"], product_id)?;
        optional_string(&item["mainPackageFamilyName"], family)?;
        let download = optional_size(&item["downloadBytes"])?;
        let install = optional_size(&item["installBytes"])?;
        if !supported { continue; }
        // The public resolver is invoked WITHOUT --include-dlc. It must not
        // mark Durable content as selectable, even if the row has a parent.
        if platform != "Windows.Desktop" || format != "MSIXVC" || !matches!(kind, "Game" | "GameAddOn") {
            return Err(bad_plan());
        }
        supported_count += 1;
        if kind != "Game" { continue; }
        supported_game_count += 1;
        if parent.is_some() { continue; }
        let mut choice = json!({"productId":product,"contentId":cid,"title":title});
        if let Some(value) = download { choice["downloadBytes"] = value.into(); }
        if let Some(value) = install { choice["installBytes"] = value.into(); }
        projected.push(choice);
    }
    let status = match (supported_count, supported_game_count) {
        (0, _) => "unavailable",
        (1, 1) => "ready",
        _ => "choice",
    };
    if result["status"] != status { return Err(bad_plan()); }
    Ok(json!({"rootProductId":root,"market":market,"choices":projected}))
}

pub(crate) fn resolve(root: &str, market: &str) -> io::Result<Value> {
    if !product_id(root) || !market_code(market) { return Err(bad_plan()); }
    let binary = cli(std::fs::metadata("/proc/self")?.uid())?;
    resolve_pinned(root, market, &binary)
}

pub(crate) fn resolve_pinned(root: &str, market: &str, binary: &std::fs::File) -> io::Result<Value> {
    resolve_pinned_until_cancelled(root, market, binary, || false)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PreviewKey {
    root: String,
    market: String,
    binary: (u64, u64, u64, i64, i64, i64, i64),
}

impl PreviewKey {
    fn new(root: &str, market: &str, binary: &File) -> io::Result<Self> {
        if !product_id(root) || !market_code(market) { return Err(bad_plan()); }
        let m = binary.metadata()?;
        Ok(Self { root: root.into(), market: market.into(),
            binary: (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()) })
    }
}

#[derive(Default)]
struct PublicPreviews(VecDeque<(PreviewKey, Instant, Value)>);

impl PublicPreviews {
    fn lookup(&mut self, key: &PreviewKey, now: Instant) -> Option<Value> {
        self.0.retain(|(_, at, _)| now.saturating_duration_since(*at) < PREVIEW_TTL);
        self.0.iter().find(|(k, _, _)| k == key).map(|(_, _, v)| v.clone())
    }

    fn insert(&mut self, key: PreviewKey, now: Instant, plan: &Value) {
        if plan["choices"].as_array().is_none_or(Vec::is_empty) { return; }
        self.0.retain(|(existing, _, _)| existing != &key);
        if self.0.len() >= PREVIEW_LIMIT { self.0.pop_front(); }
        self.0.push_back((key, now, plan.clone()));
    }
}

// Only the public, base-only catalog projection is shared. The language and
// resolver flags are fixed by this command. Admission and streaming deliberately
// keep the uncached resolver and all of their independent gates.
pub(crate) fn resolve_preview_pinned(root: &str, market: &str, binary: &File, cancelled: impl Fn() -> bool) -> io::Result<Value> {
    static CACHE: OnceLock<Mutex<PublicPreviews>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(PublicPreviews::default()));
    preview_with(cache, root, market, binary, &cancelled,
        || resolve_pinned_until_cancelled(root, market, binary, &cancelled))
}

fn preview_with(cache: &Mutex<PublicPreviews>, root: &str, market: &str, binary: &File, cancelled: impl Fn() -> bool,
    fetch: impl FnOnce() -> io::Result<Value>,
) -> io::Result<Value> {
    let check = || if cancelled() { Err(io::Error::new(io::ErrorKind::Interrupted, "Store package preview cancelled")) } else { Ok(()) };
    check()?;
    let key = PreviewKey::new(root, market, binary)?;
    if let Some(plan) = cache.lock().ok().and_then(|mut cache| cache.lookup(&key, Instant::now())) {
        check()?;
        return Ok(plan);
    }
    let plan = fetch()?;
    check()?;
    if key != PreviewKey::new(root, market, binary)? { return Err(bad_plan()); }
    if let Ok(mut cache) = cache.lock() { cache.insert(key, Instant::now(), &plan); }
    Ok(plan)
}

pub(crate) fn resolve_pinned_until_cancelled(
    root: &str, market: &str, binary: &std::fs::File, cancelled: impl Fn() -> bool,
) -> io::Result<Value> {
    if !product_id(root) || !market_code(market) { return Err(bad_plan()); }
    // Public preflight precedes provider selection in the pinned CLI. Don't
    // even supply a profile path, account selector, ambient HOME or keyring.
    let mut command = Command::new(beneath(&binary));
    command.env_clear().current_dir("/").args(["resolve-package", root, "--json", "--market", market])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let raw = read_bounded_until_cancelled(&mut command, LIMIT, Duration::from_secs(40), cancelled)?;
    parse(&raw, root, market)
}

#[cfg(test)]
mod tests {
    use super::*;
    const ROOT: &str = "AAA000000001";
    const CHILD: &str = "AAA000000002";
    const CID: &str = "12345678-1234-abcd-9876-123456789abc";
    fn row() -> Value { json!({"productId":CHILD,"contentId":CID,"title":"Fixture","platform":"Windows.Desktop",
        "packageFormat":"MSIXVC","kind":"Game","supported":true,"installBytes":1234,"downloadBytes":null}) }
    fn raw(status: &str, choices: Vec<Value>) -> Vec<u8> {
        serde_json::to_vec(&json!({"schema":1,"rootProductId":ROOT,"market":"CZ","status":status,"choices":choices})).unwrap()
    }

    #[test]
    fn public_preview_cache_only_reuses_exact_successful_resolution() {
        let cache=Mutex::new(PublicPreviews::default());
        let binary=File::open("/dev/null").unwrap();
        let other=File::open("/dev/zero").unwrap();
        let count=std::cell::Cell::new(0);
        let fetch=||{ count.set(count.get()+1); parse(&raw("ready",vec![row()]),ROOT,"CZ") };
        let result=preview_with(&cache,ROOT,"CZ",&binary,||false,fetch).unwrap();
        assert_eq!(preview_with(&cache,ROOT,"CZ",&binary,||false,||panic!("second catalog call")).unwrap(),result);
        assert_eq!(count.get(),1);
        for (root,market,file) in [(ROOT,"US",&binary),(CHILD,"CZ",&binary),(ROOT,"CZ",&other)] {
            assert!(preview_with(&cache,root,market,file,||false,||Err(bad_plan())).is_err());
        }
        assert!(preview_with(&cache,ROOT,"CZ",&binary,||true,||panic!("cancelled catalog call")).is_err());
        cache.lock().unwrap().0.front_mut().unwrap().1=Instant::now()-PREVIEW_TTL;
        assert_eq!(preview_with(&cache,ROOT,"CZ",&binary,||false,fetch).unwrap(),result);
        assert_eq!(count.get(),2);
        let empty=||parse(&raw("unavailable",vec![]),ROOT,"CZ");
        assert!(preview_with(&cache,ROOT,"CZ",&other,||false,empty).unwrap()["choices"].as_array().unwrap().is_empty());
        assert!(preview_with(&cache,ROOT,"CZ",&other,||false,||Err(bad_plan())).is_err());
    }

    #[test]
    fn offers_only_parentless_pc_base_choices_and_does_not_return_raw_fields() {
        let mut addon = row(); addon["kind"] = "GameAddOn".into();
        addon["contentId"] = "22345678-1234-abcd-9876-123456789abc".into();
        let mut parented = row(); parented["parentProductId"] = ROOT.into();
        parented["contentId"] = "32345678-1234-abcd-9876-123456789abc".into();
        let result = parse(&raw("choice",vec![row(),addon,parented]),ROOT,"CZ").unwrap();
        assert_eq!(result["choices"],json!([{"productId":CHILD,"contentId":CID,"title":"Fixture","installBytes":1234}]));
    }

    #[test]
    fn rejects_spoofed_scope_duplicate_content_and_inconsistent_status() {
        let bytes = raw("ready",vec![row()]);
        assert!(parse(&bytes,ROOT,"US").is_err());
        assert!(parse(&bytes,CHILD,"CZ").is_err());
        assert!(parse(&raw("ready",vec![row(),row()]),ROOT,"CZ").is_err());
        assert!(parse(&raw("choice",vec![row()]),ROOT,"CZ").is_err());
        let mut console = row(); console["platform"] = "Windows.Xbox".into();
        assert!(parse(&raw("ready",vec![console]),ROOT,"CZ").is_err());
        let mut invalid_size = row(); invalid_size["installBytes"] = (MAX_SAFE_INTEGER + 1).into();
        assert!(parse(&raw("ready",vec![invalid_size]),ROOT,"CZ").is_err());
    }
}
