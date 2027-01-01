//! Public, bounded add-on discovery. Store metadata never grants a license.
use crate::core::invalid;
use crate::core_entitlements::{market_code, product_id, LibraryProof};
use crate::core_package_plan::content_id;
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_OWNED_PRODUCTS: usize = 10_000;
const MAX_RELATED_PRODUCTS: usize = 256;
const MAX_RELATED_DEPTH: usize = 6;
const MAX_PRODUCTS: usize = MAX_OWNED_PRODUCTS + MAX_RELATED_PRODUCTS;
const BODY: u64 = 8 * 1024 * 1024;
#[derive(Clone)]
struct Package {
    content: String,
    family: String,
    parent_family: Option<String>,
    download: Option<u64>,
    installed: Option<u64>,
}
#[derive(Clone)]
struct Product {
    id: String,
    title: String,
    kind: String,
    parents: Vec<String>,
    children: Vec<String>,
    bundles: Vec<String>,
    packages: Vec<Package>,
    license_only: bool,
}
type Cache = BTreeMap<(String, String, bool), (Instant, Option<Product>)>;
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn family(s: &str) -> bool {
    s.len() <= 200
        && s.split_once('_').is_some_and(|(a, b)| {
            !a.is_empty()
                && !b.is_empty()
                && a.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
                && b.bytes().all(|c| c.is_ascii_alphanumeric())
        })
}
fn size(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n > 0 && *n < (1u64 << 53))
}
fn parse(v: &Value) -> io::Result<Product> {
    parse_scoped(v, false)
}
fn parse_scoped(v: &Value, include_base_bundles: bool) -> io::Result<Product> {
    let id = v["ProductId"]
        .as_str()
        .filter(|s| product_id(s))
        .ok_or_else(|| invalid("Invalid Store content identity"))?
        .to_owned();
    let title = list(v, "LocalizedProperties")
        .first()
        .and_then(|r| r["ProductTitle"].as_str())
        .unwrap_or(&id)
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect();
    let kind = match v["ProductType"].as_str() {
        Some("Game") => "Game",
        Some("GameAddOn") => "GameAddOn",
        Some("Durable") => "Durable",
        _ => "Other",
    }
    .to_owned();
    let mut parents = BTreeSet::new();
    let mut children = BTreeSet::new();
    let mut bundles = BTreeSet::new();
    let mut packages: BTreeMap<String, Package> = BTreeMap::new();
    for market in list(v, "MarketProperties") {
        for r in list(market, "RelatedProducts") {
            if include_base_bundles && r["RelationshipType"] == "Bundle" {
                if let Some(id) = r["RelatedProductId"].as_str().filter(|id| product_id(id)) {
                    bundles.insert(id.to_owned());
                }
            }
            if r["RelationshipType"].as_str().is_some_and(|kind| kind.eq_ignore_ascii_case("AddOnParent")) {
                if let Some(p) = r["RelatedProductId"].as_str().filter(|s| product_id(s)) {
                    parents.insert(p.to_owned());
                }
            }
        }
    }
    let mut declared = false;
    let mut package_metadata_complete = true;
    let mut downloadable = false;
    for sku in list(v, "DisplaySkuAvailabilities") {
        let props = &sku["Sku"]["Properties"];
        if props["IsTrial"] != false
            || !["IsDemo", "IsPreOrder"]
                .iter()
                .all(|key| props.get(*key).is_none_or(|v| v.as_bool() == Some(false)))
        {
            continue;
        }
        if props["Packages"].is_array() || props.get("Packages").is_some_and(Value::is_null) {
            declared = true;
        } else {
            package_metadata_complete = false;
        }
        for child in list(props, "BundledSkus") {
            if let Some(p) = child["BigId"].as_str().filter(|s| product_id(s)) {
                children.insert(p.to_owned());
            }
        }
        for pkg in list(props, "Packages") {
            downloadable = true;
            if pkg["PackageFormat"] != "MSIXVC"
                || !list(pkg, "Architectures").iter().any(|a| a == "x64")
                || !list(pkg, "PlatformDependencies")
                    .iter()
                    .any(|d| d["PlatformName"] == "Windows.Desktop")
            {
                continue;
            }
            let Some(cid) = pkg["ContentId"]
                .as_str()
                .map(str::to_ascii_lowercase)
                .filter(|s| content_id(s))
            else {
                continue;
            };
            let Some(pfn) = pkg["PackageFamilyName"].as_str().filter(|s| family(s)) else {
                continue;
            };
            let parent = pkg["MainPackageFamilyNameForDlc"]
                .as_str()
                .filter(|s| family(s))
                .map(str::to_owned);
            let mut p = Package {
                content: cid.clone(),
                family: pfn.into(),
                parent_family: parent,
                download: size(&pkg["MaxDownloadSizeInBytes"]),
                installed: size(&pkg["MaxInstallSizeInBytes"]),
            };
            if let Some(old) = packages.get(&cid) {
                if old.family != p.family || old.parent_family != p.parent_family {
                    return Err(invalid("Ambiguous Store content package"));
                }
                p.download = p.download.max(old.download);
                p.installed = p.installed.max(old.installed);
            }
            packages.insert(cid, p);
        }
    }
    if packages.len() > 128 || parents.len() > 128 || children.len() > 128 || bundles.len() > 256 {
        return Err(io::Error::new(io::ErrorKind::InvalidData,format!("Store content scope too large ({id}: packages={}, parents={}, children={}, bundles={})",packages.len(),parents.len(),children.len(),bundles.len())));
    }
    Ok(Product {
        id,
        title,
        kind,
        parents: parents.into_iter().collect(),
        children: children.into_iter().collect(),
        bundles: bundles.into_iter().collect(),
        packages: packages.into_values().collect(),
        license_only: declared && package_metadata_complete && !downloadable,
    })
}
struct Catalog {
    market: String,
    products: BTreeMap<String, Product>,
    seen: BTreeSet<String>,
    bytes: AtomicU64,
    start: Instant,
    agent: ureq::Agent,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    bundle_base: Option<String>,
}

/// Never refresh credentials during launch. Keep the existing bundle path
/// independent of both the read-only library and the optional public index.
pub(crate) fn launch_license_hints(profile: &std::path::Path, account: &str, base: &str, market: &str,
    cancel: &std::sync::atomic::AtomicBool) -> Vec<String> {
    if cfg!(test) || !product_id(base) || !market_code(market) || cancel.load(Ordering::Acquire) { return Vec::new(); }
    let deadline = Instant::now() + Duration::from_secs(2);
    std::thread::scope(|scope| {
        let bundle = scope.spawn(|| bundle_hints(base, market, deadline, cancel));
        let library = scope.spawn(|| crate::core_entitlements::display_proof(profile, market, false,
            || cancel.load(Ordering::Acquire) || Instant::now() >= deadline));
        let mut catalog = Catalog::new(market);
        let index = lookup_ids(base, market, &catalog, deadline, false).unwrap_or_default();
        let mut ids = index.clone();
        // A delisted product may be absent from SellableBy but already known
        // from Manage content. This cache holds public metadata, never rights.
        if let Some(cache) = CACHE.get().and_then(|cache| cache.lock().ok()) {
            for ((region, id, _), (until, product)) in cache.iter() {
                if region == market && *until > Instant::now() && product.as_ref().is_some_and(|p| launch_durable(p, base)) {
                    ids.insert(id.clone());
                }
            }
        }
        let mut load = |batch: &[String]| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || cancel.load(Ordering::Acquire) { return Err(invalid("Content hint lookup timed out")); }
            catalog.agent = ureq::Agent::config_builder().https_only(true).max_redirects(0)
                .timeout_global(Some(remaining)).build().into();
            catalog.load(batch.iter().cloned())?;
            Ok(batch.iter().filter_map(|id| catalog.products.get(id).cloned()).collect())
        };
        // A slow or incomplete account feed must not suppress publicly verified
        // candidates. As with bundle children, a hint still requires a signed
        // receipt for the active account and the exact product and SKU in XGR.
        let public = durable_hints(base, &index.into_iter().collect::<Vec<_>>(), &mut load);
        let mut hints = Vec::new();
        if let Ok(Ok((proof, _))) = library.join() {
            hints = library_hints(base, account, market, &proof, ids, load);
        }
        for id in public.into_iter().chain(bundle.join().unwrap_or_default()) {
            if !hints.contains(&id) { hints.push(id); }
        }
        hints
    })
}

fn launch_durable(row: &Product, base: &str) -> bool {
    row.id != base && row.kind == "Durable" && row.license_only && row.parents.iter().any(|id| id == base)
}

fn library_hints(base: &str, account: &str, market: &str, proof: &LibraryProof, ids: BTreeSet<String>,
    mut load: impl FnMut(&[String]) -> io::Result<Vec<Product>>) -> Vec<String> {
    if proof.account != account || proof.market != market || proof.expiry <= Utc::now() { return Vec::new(); }
    // SellableBy is a priority index, not an admission rule. On a cold cache
    // even the unfiltered index may omit a delisted, owned add-on. As in
    // Manage content, look up public metadata by active library ID. Bound the
    // extra work to one wave, after the title-specific matches, on the same
    // deadline. Never send account data or the library list to the game.
    let active = |id: &String| id != base && licensed(proof, id);
    let preferred = ids.iter().filter(|id| active(id)).cloned().collect::<Vec<_>>();
    let mut fallback = proof.entries.keys().filter(|id| !ids.contains(*id) && active(id))
        .cloned().collect::<Vec<_>>();
    fallback.sort_unstable();
    fallback.truncate(80);
    let mut hints = durable_hints(base, &preferred, &mut load);
    hints.extend(durable_hints(base, &fallback, load));
    hints.into_iter().filter(|id| licensed(proof, id)).collect()
}

fn durable_hints(base: &str, ids: &[String], mut load: impl FnMut(&[String]) -> io::Result<Vec<Product>>) -> BTreeSet<String> {
    let mut hints = BTreeSet::new();
    // At most four 20-product requests per wave. Keep earlier valid pages if
    // a later batch fails, and never forward unrelated account entries.
    for batch in ids.chunks(80) {
        let Ok(rows) = load(batch) else { continue };
        for row in rows {
            if batch.contains(&row.id) && launch_durable(&row, base) { hints.insert(row.id); }
        }
    }
    hints
}

fn bundle_hints(base: &str, market: &str, deadline: Instant, cancel: &std::sync::atomic::AtomicBool) -> Vec<String> {
    let mut catalog = Catalog::new(market);
    catalog.bundle_base = Some(base.into());
    related_license_hints(base, |ids| {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || cancel.load(Ordering::Acquire) { return Err(invalid("Content hint lookup timed out")); }
        catalog.agent = ureq::Agent::config_builder().https_only(true).max_redirects(0)
            .timeout_global(Some(remaining)).build().into();
        catalog.load(ids.iter().cloned())?;
        Ok(ids.iter().filter_map(|id| catalog.products.get(id).cloned()).collect())
    }).unwrap_or_default()
}

fn related_license_hints(base: &str, mut load: impl FnMut(&[String]) -> io::Result<Vec<Product>>) -> io::Result<Vec<String>> {
    let Some(game) = load(&[base.into()])?.into_iter().find(|row| row.id == base && row.kind == "Game") else {
        return Ok(Vec::new());
    };
    // Editions can include passes which themselves contain package-free DLC.
    // Visit each ID once, prioritizing direct children over deeper hints.
    let mut seen = BTreeSet::from([game.id]);
    let mut frontier = BTreeSet::from_iter(game.bundles);
    let mut hints = Vec::new();
    for depth in 1..=MAX_RELATED_DEPTH {
        let ids = frontier.into_iter().filter(|id| !seen.contains(id))
            .take(MAX_RELATED_PRODUCTS - seen.len()).collect::<Vec<_>>();
        if ids.is_empty() { break; }
        seen.extend(ids.iter().cloned());
        frontier = BTreeSet::new();
        let mut level = BTreeSet::new();
        // One wave of four requests at most before checking the deadline again.
        for batch in ids.chunks(80) {
            let Ok(rows) = load(batch) else { continue };
            for row in rows {
                if !batch.contains(&row.id) { continue; }
                if depth == 1 {
                    if !row.children.iter().any(|id| id == base) { continue; }
                } else if launch_durable(&row, base) {
                    level.insert(row.id);
                }
                frontier.extend(row.children);
            }
        }
        hints.extend(level);
    }
    Ok(hints)
}

const SELLABLE_PAGE: usize = 25;
// StoreSDK also sends full product summaries (FH6: 71,502 bytes in one
// window). Bound each response and skip that payload during deserialization.
const SELLABLE_BODY: u64 = 256 * 1024;

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SellablePage {
    big_ids: Vec<String>,
    has_more_pages: bool,
}

fn sellable_page(mut body: ureq::Body) -> io::Result<SellablePage> {
    let raw = body.with_config().limit(SELLABLE_BODY).read_to_vec()
        .map_err(|_| invalid("Invalid related Store response"))?;
    // Serde also accepts positional arrays for structs; Store requires named fields.
    if !raw.trim_ascii_start().starts_with(b"{") { return Err(invalid("Invalid related Store JSON")); }
    let page: SellablePage = serde_json::from_slice(&raw).map_err(|_| invalid("Invalid related Store JSON"))?;
    if page.big_ids.len() > SELLABLE_PAGE || !page.big_ids.iter().all(|id| product_id(id)) {
        return Err(invalid("Invalid related Store products"));
    }
    Ok(page)
}

fn sellable_ids(mut fetch: impl FnMut(usize) -> io::Result<SellablePage>) -> io::Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    // BigIds is filtered after paging. Even an empty window consumes $top SKUs.
    for page in 0..64 {
        // Each page is validated atomically. A broken later window must not
        // erase earlier candidates, which still require full product checks.
        let window = match fetch(page * SELLABLE_PAGE) {
            Ok(window) => window,
            Err(e) if !ids.is_empty() && e.kind() != io::ErrorKind::Interrupted => return Ok(ids),
            Err(e) => return Err(e),
        };
        ids.extend(window.big_ids);
        if ids.len() > 128 { return Err(invalid("Too many related Store products")); }
        if !window.has_more_pages { return Ok(ids); }
    }
    Err(invalid("Related Store lookup exceeded its page limit"))
}

impl Catalog {
    fn new(market: &str) -> Self {
        Self {
            market: market.into(),
            bundle_base: None,
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            products: BTreeMap::new(),
            seen: BTreeSet::new(),
            bytes: AtomicU64::new(0),
            start: Instant::now(),
            agent: ureq::Agent::config_builder()
                .https_only(true)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(15)))
                .build()
                .into(),
        }
    }
    fn fetch_batch(&self, batch: &[String]) -> io::Result<Vec<Product>> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Content discovery cancelled",
            ));
        }
        if self.start.elapsed() > Duration::from_secs(90) {
            return Err(invalid("Content metadata lookup timed out"));
        }
        let mut url =
            url::Url::parse("https://displaycatalog.mp.microsoft.com/v7.0/products").unwrap();
        url.query_pairs_mut()
            .append_pair("bigIds", &batch.join(","))
            .append_pair("market", &self.market)
            .append_pair("languages", "en-us,neutral");
        let response = self
            .agent
            .get(url.as_str())
            .call()
            .map_err(|_| invalid("Store add-on metadata unavailable"))?;
        let mut reader = response.into_body().into_reader();
        let mut raw = Vec::new();
        let mut chunk = [0u8; 32 * 1024];
        loop {
            let count = reader.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            let total = self.bytes.fetch_add(count as u64, Ordering::Relaxed) + count as u64;
            if raw.len() + count > BODY as usize || total > 64 * 1024 * 1024 {
                return Err(invalid("Content metadata too large"));
            }
            if self.cancel.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Content discovery cancelled",
                ));
            }
            if self.start.elapsed() > Duration::from_secs(90) {
                return Err(invalid("Content metadata lookup timed out"));
            }
            raw.extend_from_slice(&chunk[..count]);
        }
        let value: Value =
            serde_json::from_slice(&raw).map_err(|_| invalid("Invalid Store content response"))?;
        let rows = value["Products"]
            .as_array()
            .filter(|rows| rows.len() <= batch.len())
            .ok_or_else(|| invalid("Invalid Store product response"))?;
        let mut seen = BTreeSet::new();
        let mut result = Vec::new();
        for row in rows {
            let product = parse_scoped(
                row,
                self.bundle_base.as_deref() == row["ProductId"].as_str(),
            )?;
            if !batch.contains(&product.id) || !seen.insert(product.id.clone()) {
                return Err(invalid("Unexpected Store content identity"));
            }
            result.push(product);
        }
        Ok(result)
    }
    fn load(&mut self, ids: impl IntoIterator<Item = String>) -> io::Result<()> {
        self.load_observed(ids, |_| {})
    }
    fn load_observed(&mut self, ids: impl IntoIterator<Item = String>, mut observe: impl FnMut(&[&Product])) -> io::Result<()> {
        let ids: BTreeSet<_> = ids.into_iter().collect();
        if ids.iter().any(|s| !product_id(s)) || self.seen.union(&ids).count() > MAX_PRODUCTS {
            return Err(invalid(
                "Too many owned products for bounded content discovery",
            ));
        }
        let cache = CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
        let mut needed = Vec::new();
        {
            let mut saved = cache
                .lock()
                .map_err(|_| invalid("Content cache unavailable"))?;
            saved.retain(|_, (until, _)| *until > Instant::now());
            for id in ids {
                if self.seen.contains(&id) {
                    continue;
                }
                if let Some((_, product)) = saved.get(&(
                    self.market.clone(),
                    id.clone(),
                    self.bundle_base.as_deref() == Some(id.as_str()),
                )) {
                    self.seen.insert(id.clone());
                    if let Some(p) = product {
                        self.products.insert(id, p.clone());
                    }
                } else {
                    needed.push(id);
                }
            }
        }
        if !needed.is_empty() && !self.products.is_empty() {
            observe(&self.products.values().collect::<Vec<_>>());
        }
        let batches: Vec<_> = needed.chunks(20).collect();
        for group in batches.chunks(4) {
            let catalog: &Catalog = self;
            let fetched: Vec<(Vec<String>, Vec<Product>)> = std::thread::scope(|scope| {
                let jobs: Vec<_> = group
                    .iter()
                    .map(|batch| {
                        scope.spawn(move || {
                            catalog
                                .fetch_batch(batch)
                                .map(|rows| (batch.to_vec(), rows))
                        })
                    })
                    .collect();
                jobs.into_iter()
                    .map(|job| {
                        job.join()
                            .map_err(|_| invalid("Store content request failed"))?
                    })
                    .collect::<io::Result<Vec<_>>>()
            })?;
            observe(&fetched.iter().flat_map(|(_, products)| products).collect::<Vec<_>>());
            for (batch, products) in fetched {
                for product in products {
                    self.products.insert(product.id.clone(), product);
                }
                let mut saved = cache
                    .lock()
                    .map_err(|_| invalid("Content cache unavailable"))?;
                for id in &batch {
                    self.seen.insert(id.clone());
                    let p = self.products.get(id).cloned();
                    let until =
                        Instant::now() + Duration::from_secs(if p.is_some() { 300 } else { 30 });
                    saved.insert(
                        (
                            self.market.clone(),
                            id.clone(),
                            self.bundle_base.as_deref() == Some(id.as_str()),
                        ),
                        (until, p),
                    );
                }
                while saved.len() > 512 {
                    if let Some(key) = saved.keys().next().cloned() {
                        saved.remove(&key);
                    } else {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}
/// A package identity, never an entitlement. Ask only for the selected base,
/// not its bundle or the parent-family hint attached to DLC.
pub(crate) fn base_package_family(market: &str, base: &str, content: &str) -> io::Result<String> {
    if !market_code(market) || !product_id(base) || !content_id(content) {
        return Err(invalid("Invalid base package selection"));
    }
    let rows = Catalog::new(market).fetch_batch(&[base.to_owned()])?;
    selected_family(&rows, base, content)
}

fn selected_family(rows: &[Product], base: &str, content: &str) -> io::Result<String> {
    // parse_scoped rejects conflicting families for a given content ID.
    if let [game] = rows {
        if game.id == base && game.kind == "Game" && game.parents.is_empty() {
            if let Some(pkg) = game.packages.iter().find(|p| p.content == content && p.parent_family.is_none()) {
                return Ok(pkg.family.clone());
            }
        }
    }
    Err(invalid("The selected base package family is unavailable"))
}

fn licensed(proof: &LibraryProof, id: &str) -> bool {
    let now = Utc::now();
    proof.expiry > now
        && proof
            .entries
            .get(id)
            .is_some_and(|(kind, until)| matches!(*kind, "owned" | "gamepass") && *until > now)
}
fn offers(
    products: &BTreeMap<String, Product>,
    base: &str,
    content: &str,
    proof: &LibraryProof,
) -> io::Result<Vec<Value>> {
    let base = products
        .get(base)
        .ok_or_else(|| invalid("Base game metadata unavailable"))?;
    let families: BTreeSet<_> = base
        .packages
        .iter()
        .filter(|p| p.content == content)
        .map(|p| p.family.as_str())
        .collect();
    if families.is_empty() {
        return Err(invalid("The selected base package family is unavailable"));
    }
    let mut result = Vec::new();
    for p in products.values().filter(|p| {
        p.id != base.id
            && matches!(p.kind.as_str(), "Durable" | "GameAddOn")
            && licensed(proof, &p.id)
    }) {
        let related = p.parents.iter().any(|id| *id == base.id);
        let candidates: Vec<_> = p
            .packages
            .iter()
            .filter(|pkg| {
                pkg.parent_family
                    .as_deref()
                    .is_some_and(|f| families.contains(f))
            })
            .collect();
        if candidates.len() == 1 && (related || p.parents.is_empty()) {
            let pkg = candidates[0];
            result.push(json!({"productId":p.id,"contentId":pkg.content,"title":p.title,"parentProductId":base.id,"mainPackageFamilyName":pkg.parent_family,"packageFamilyName":pkg.family,"downloadBytes":pkg.download,"installBytes":pkg.installed,"installable":true}));
        } else if related && p.license_only {
            result.push(json!({"productId":p.id,"title":p.title,"parentProductId":base.id,"installable":false,"licenseOnly":true}));
        }
    }
    if result.len() > 128 {
        return Err(invalid("Too many related add-ons"));
    }
    Ok(result)
}
pub(crate) fn populate(plan: &mut Value, proof: &LibraryProof) -> io::Result<()> {
    if !market_code(&proof.market) || plan["market"] != proof.market {
        return Err(invalid("Content market changed"));
    }
    if proof.entries.len() > MAX_OWNED_PRODUCTS {
        return Err(invalid("Too many owned products for content discovery"));
    }
    let choices = plan["choices"]
        .as_array()
        .ok_or_else(|| invalid("Missing base choices"))?;
    let ids = proof
        .entries
        .keys()
        .cloned()
        .chain(
            choices
                .iter()
                .filter_map(|r| r["productId"].as_str().map(str::to_owned)),
        )
        .chain(plan["rootProductId"].as_str().map(str::to_owned));
    let mut catalog = Catalog::new(&proof.market);
    catalog.load(ids)?;
    // Limit the related graph, not the account's entire licensed library.
    // Bundle membership discovers candidates, never grants an entitlement.
    let bases: BTreeSet<_> = choices
        .iter()
        .filter_map(|r| r["productId"].as_str().map(str::to_owned))
        .collect();
    let families: BTreeSet<_> = choices
        .iter()
        .flat_map(|choice| {
            catalog
                .products
                .get(choice["productId"].as_str().unwrap_or(""))
                .into_iter()
                .flat_map(|p| p.packages.iter())
                .filter(move |p| Some(p.content.as_str()) == choice["contentId"].as_str())
                .map(|p| p.family.clone())
        })
        .collect();
    let mut frontier: BTreeSet<_> = bases
        .iter()
        .cloned()
        .chain(plan["rootProductId"].as_str().map(str::to_owned))
        .chain(
            catalog
                .products
                .values()
                .filter(|p| {
                    (matches!(p.kind.as_str(), "Durable" | "GameAddOn")
                        && (p.parents.iter().any(|id| bases.contains(id))
                            || p.packages.iter().any(|pkg| {
                                pkg.parent_family
                                    .as_ref()
                                    .is_some_and(|id| families.contains(id))
                            })))
                        || (licensed(proof, &p.id)
                            && p.children.iter().any(|id| bases.contains(id)))
                })
                .map(|p| p.id.clone()),
        )
        .collect();
    let mut graph = BTreeSet::new();
    let mut depth = 0;
    while !frontier.is_empty() {
        if depth > MAX_RELATED_DEPTH || graph.len() + frontier.len() > MAX_RELATED_PRODUCTS {
            return Err(invalid("Related content graph is too large or deep"));
        }
        graph.extend(frontier.iter().cloned());
        let children: BTreeSet<_> = frontier
            .iter()
            .filter_map(|id| catalog.products.get(id))
            .flat_map(|p| p.children.iter().cloned())
            .filter(|id| !graph.contains(id))
            .collect();
        catalog.load(children.iter().cloned())?;
        frontier = children;
        depth += 1;
    }
    for row in plan["choices"].as_array_mut().unwrap() {
        let base = row["productId"]
            .as_str()
            .ok_or_else(|| invalid("Invalid base choice"))?;
        let content = row["contentId"]
            .as_str()
            .ok_or_else(|| invalid("Invalid package choice"))?;
        row["addons"] = offers(&catalog.products, base, content, proof)?.into();
    }
    Ok(())
}
/// Fresh package binding against a real current proof obtained by the caller.
pub(crate) fn selected(
    base: &str,
    base_content: &str,
    addon: &str,
    content: &str,
    proof: &LibraryProof,
) -> io::Result<Value> {
    if ![base, addon].into_iter().all(product_id)
        || !content_id(base_content)
        || !content_id(content)
        || !market_code(&proof.market)
        || !licensed(proof, base)
        || !licensed(proof, addon)
    {
        return Err(invalid("The add-on needs current access to both products"));
    }
    let mut catalog = Catalog::new(&proof.market);
    catalog.load([base.into(), addon.into()])?;
    offers(&catalog.products, base, base_content, proof)?
        .into_iter()
        .find(|r| r["installable"] == true && r["productId"] == addon && r["contentId"] == content)
        .ok_or_else(|| invalid("The selected add-on package changed"))
}

/// Sealed public discovery result. It contains no entitlement grant; projection
/// requires a fresh proof for the same account and market.
pub(crate) struct ContentDiscovery {
    products: BTreeMap<String, Product>,
    related: BTreeSet<String>,
    graph: BTreeSet<String>,
    account: String,
    market: String,
    base: String,
    name: String,
}
fn scoped(
    product: &Product,
    base: &str,
    declared: &BTreeSet<String>,
    families: &BTreeSet<String>,
) -> bool {
    matches!(product.kind.as_str(), "Durable" | "GameAddOn")
        && (declared.contains(&product.id)
            || product.parents.iter().any(|p| p == base)
            || product.packages.iter().any(|p| {
                p.parent_family
                    .as_ref()
                    .is_some_and(|f| families.contains(f))
            }))
}
pub(crate) fn discover_content(
    base: &Value,
    offer: Option<&str>,
    installed: &[String],
    proof: &LibraryProof,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> io::Result<ContentDiscovery> {
    discover_with_titles(base, offer, installed, proof, cancel, |_| {})
}
pub(crate) fn discover_with_titles(
    base: &Value,
    offer: Option<&str>,
    installed: &[String],
    proof: &LibraryProof,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    preview: impl FnOnce(Vec<Value>),
) -> io::Result<ContentDiscovery> {
    let id = base["storeId"]
        .as_str()
        .filter(|s| product_id(s))
        .ok_or_else(|| invalid("Invalid installed base Store ID"))?;
    let name = base["name"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 200)
        .ok_or_else(|| invalid("Missing base package name"))?;
    let declared = base["related"]
        .as_array()
        .filter(|r| r.len() <= 128)
        .ok_or_else(|| invalid("Invalid base related-products scope"))?
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| product_id(s))
                .map(str::to_owned)
                .ok_or_else(|| invalid("Invalid related product"))
        })
        .collect::<io::Result<BTreeSet<_>>>()?;
    if proof.entries.len() > MAX_OWNED_PRODUCTS
        || !market_code(&proof.market)
        || proof.expiry <= Utc::now()
        || installed.len() > 128
        || installed.iter().any(|s| !product_id(s))
    {
        return Err(invalid("Invalid account-bound content discovery scope"));
    }
    let mut catalog = Catalog::new(&proof.market);
    catalog.cancel = cancel;
    catalog.bundle_base = Some(id.to_owned());
    let offer = offer.filter(|s| product_id(s));
    // Only direct links are conclusive before the graph is complete. A single
    // partial preview must not authorize anything or initiate extra requests.
    let mut preview = Some(preview);
    catalog.load_observed(
        std::iter::once(id.to_owned())
            .chain(declared.iter().cloned())
            .chain(installed.iter().cloned())
            .chain(offer.map(str::to_owned))
            .chain(proof.entries.keys().cloned()),
        |products| {
            if preview.is_none() { return; }
            let titles: Vec<_> = products.iter().filter(|p| p.id != id && (declared.contains(&p.id)
                || installed.contains(&p.id) || (matches!(p.kind.as_str(), "Durable" | "GameAddOn")
                    && p.parents.iter().any(|parent| parent == id))))
                .take(128).map(|p| json!({"productId":p.id,"title":p.title})).collect();
            if !titles.is_empty() {
                if let Some(send) = preview.take() { send(titles); }
            }
        },
    )?;
    let families = catalog
        .products
        .get(id)
        .into_iter()
        .flat_map(|p| p.packages.iter())
        .filter(|p| p.family.starts_with(&format!("{name}_")))
        .map(|p| p.family.clone())
        .collect::<BTreeSet<_>>();
    let mut related = declared.clone();
    related.extend(installed.iter().cloned());
    let mut frontier = BTreeSet::from([id.to_owned()]);
    frontier.extend(declared.iter().cloned());
    frontier.extend(offer.map(str::to_owned));
    frontier.extend(
        catalog
            .products
            .values()
            .filter(|p| {
                scoped(p, id, &declared, &families)
                    || (proof.entries.contains_key(&p.id) && p.children.iter().any(|c| c == id))
            })
            .map(|p| p.id.clone()),
    );
    let mut graph = BTreeSet::new();
    let mut depth = 0;
    while !frontier.is_empty() {
        if catalog.cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Content discovery cancelled",
            ));
        }
        if depth > MAX_RELATED_DEPTH || graph.len() + frontier.len() > MAX_RELATED_PRODUCTS {
            return Err(invalid("Related content graph exceeds its bounds"));
        }
        let mut next = BTreeSet::new();
        for key in frontier {
            if !graph.insert(key.clone()) {
                continue;
            }
            if let Some(p) = catalog.products.get(&key) {
                if scoped(p, id, &declared, &families) {
                    related.insert(key.clone());
                }
                next.extend(p.children.iter().cloned());
                if key == id {
                    next.extend(p.bundles.iter().cloned());
                }
            }
        }
        next.retain(|key| !graph.contains(key));
        if graph.len() + next.len() > MAX_RELATED_PRODUCTS {
            return Err(invalid("Related content graph exceeds its bounds"));
        }
        catalog.load(next.iter().cloned())?;
        frontier = next;
        depth += 1;
    }
    related.remove(id);
    if related.len() > 128 {
        return Err(invalid("Too many related content products"));
    }
    Ok(ContentDiscovery {
        products: catalog.products,
        related,
        graph,
        account: proof.account.clone(),
        market: proof.market.clone(),
        base: id.into(),
        name: name.into(),
    })
}
// Only the public ID lookup is independent of the catalog graph. Defer
// metadata until after the graph so overlapping IDs are never fetched twice.
pub(crate) fn download_ids(base: &str, market: &str, cancel: std::sync::Arc<std::sync::atomic::AtomicBool>) -> io::Result<BTreeSet<String>> {
        let mut catalog = Catalog::new(market);
        catalog.cancel = cancel;
        let deadline = Instant::now() + Duration::from_secs(8);
        lookup_ids(base, market, &catalog, deadline, true)
}
fn lookup_ids(base: &str, market: &str, catalog: &Catalog, deadline: Instant, purchase: bool) -> io::Result<BTreeSet<String>> {
        sellable_ids(|skip| {
            if catalog.cancel.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Content discovery cancelled"));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { return Err(invalid("Related Store lookup timed out")); }
            let mut url = url::Url::parse("https://displaycatalog.mp.microsoft.com/v7/products/lookup").unwrap();
            url.query_pairs_mut().append_pair("value", base).append_pair("market", market)
                .append_pair("languages", "en-US").append_pair("$top", &SELLABLE_PAGE.to_string())
                .append_pair("$skip", &skip.to_string()).append_pair("fieldsTemplate", "StoreSDK")
                .append_pair("alternateId", "SellableBy");
            if purchase { url.query_pairs_mut().append_pair("actionFilter", "Purchase"); }
            let reply = catalog.agent.get(url.as_str()).config().timeout_global(Some(remaining)).build()
                .call().map_err(|_| invalid("Related Store lookup unavailable"))?;
            sellable_page(reply.into_body())
        })
}
impl ContentDiscovery {
    // Never project licenses, package identities or install actions before revalidation.
    pub(crate) fn titles(&self) -> Vec<Value> {
        self.related.iter().filter_map(|id| self.products.get(id))
            .map(|p| json!({"productId":p.id,"title":p.title})).collect()
    }
    pub(crate) fn include_downloads(&mut self, ids: BTreeSet<String>, cancel: std::sync::Arc<std::sync::atomic::AtomicBool>) -> io::Result<()> {
        let mut catalog = Catalog::new(&self.market);
        catalog.cancel = cancel;
        catalog.load(ids.into_iter().filter(|id| id != &self.base && !self.products.contains_key(id)))?;
        self.include_sellable(catalog.products.into_values().collect());
        Ok(())
    }

    fn include_sellable(&mut self, mut products: Vec<Product>) {
        // Keep existing downloads first. Fill remaining slots with directly
        // related durables even when a pass or edition omitted their IDs.
        products.sort_by_key(|product| product.packages.is_empty());
        for product in products {
            if self.related.len() >= 128 { break; }
            if launch_durable(&product, &self.base) || (matches!(product.kind.as_str(), "Durable" | "GameAddOn")
                && product.parents.contains(&self.base) && !product.packages.is_empty()) {
                self.related.insert(product.id.clone());
                self.products.insert(product.id.clone(), product);
            }
        }
    }

    pub(crate) fn download_checks<'a>(&'a self, proof: &LibraryProof) -> Vec<&'a str> {
        // The caller splits the bounded discovery result into 32-target requests.
        std::iter::once(self.base.as_str()).chain(self.related.iter()
            .filter(|id| !proof.entries.contains_key(*id))
            .filter_map(|id| self.products.get(id))
            .filter(|p| !p.packages.is_empty() && p.children.is_empty())
            .map(|p| p.id.as_str())).collect()
    }

    pub(crate) fn selected_package(&self,proof:&LibraryProof,product:&str)->io::Result<Value>{
        let mut selected=self.items(proof,&[])?.into_iter().find(|row|row["productId"]==product&&row["status"]=="available"&&matches!(row["access"].as_str(),Some("owned"|"gamepass"))).ok_or_else(||invalid("A unique related PC package and current add-on license are required"))?;
        selected["parentProductId"]=json!(self.base);selected["installable"]=json!(true);Ok(selected)
    }

    pub(crate) fn items(
        &self,
        proof: &LibraryProof,
        installed: &[String],
    ) -> io::Result<Vec<Value>> {
        if proof.account != self.account
            || proof.market != self.market
            || proof.expiry <= Utc::now()
        {
            return Err(invalid(
                "The account or Store license context changed. Refresh content.",
            ));
        }
        let mut verify = BTreeSet::new();
        for root in &self.graph {
            if !licensed(proof, root) {
                continue;
            }
            let mut visited = BTreeSet::from([root.clone()]);
            let mut pending = self
                .products
                .get(root)
                .map(|p| p.children.clone())
                .unwrap_or_default();
            while let Some(id) = pending.pop() {
                if !visited.insert(id.clone()) {
                    continue;
                }
                if visited.len() > MAX_RELATED_PRODUCTS {
                    return Err(invalid("Related license-check graph exceeds its bound"));
                }
                if self.related.contains(&id) {
                    verify.insert(id.clone());
                }
                if let Some(p) = self.products.get(&id) {
                    pending.extend(p.children.iter().cloned());
                }
            }
        }
        let families = self
            .products
            .get(&self.base)
            .into_iter()
            .flat_map(|p| p.packages.iter())
            .filter(|p| p.family.starts_with(&format!("{}_", self.name)))
            .map(|p| p.family.as_str())
            .collect::<BTreeSet<_>>();
        let mut items = Vec::new();
        for id in &self.related {
            let product = self.products.get(id);
            let title = product.map(|p| p.title.as_str()).unwrap_or(id);
            let access = proof
                .entries
                .get(id)
                .filter(|_| licensed(proof, id))
                .map(|(kind, _)| *kind);
            let bundle = product.is_some_and(|p| p.kind == "Durable" && !p.children.is_empty());
            let license_only = product.is_some_and(|p| p.kind == "Durable" && p.license_only);
            let packages = product
                .filter(|p| matches!(p.kind.as_str(), "Durable" | "GameAddOn"))
                .map(|p| {
                    p.packages
                        .iter()
                        .filter(|pkg| {
                            pkg.parent_family
                                .as_deref()
                                .is_some_and(|f| families.contains(f))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let package = (packages.len() == 1).then(|| packages[0]);
            let (mut status,mut note)=match (access,verify.contains(id),bundle,license_only,package.is_some()){
    (None,true,true,_,_)=>("bundle","Included in an active offer. Its related add-ons are listed separately; bundle metadata is not an ownership grant."),
    (None,true,_,true,_)=>("license-only","Included in an active offer. No download is needed, but the game must verify this license through the runtime."),
    (None,true,_,_,true)=>("verify","Included in an active offer. The add-on license must be verified before downloading."),
    (None,_,_,_,_)=>("unlicensed","No active account license was verified."),
    (Some(_),_,true,_,_)=>("bundle","Content bundle. Its related add-ons are listed separately."),
    (Some(_),_,_,true,_)=>("license-only","No download required. The game must verify this license through the runtime."),
    (Some(_),_,_,_,true)=>("available","The PC package and license for this add-on were verified. Installation also requires a verified base game and content location."),
    _=>("unsupported","No unambiguous related PC MSIXVC content package was verified."),
   };
            if installed.iter().any(|p| p == id) {
                if status == "verify" {
                    note="Installed files retained. A fresh add-on license check is required before repair.";
                } else {
                    status = "installed";
                    note = if access.is_some() {
                        "Installed. The runtime verifies its license when requested."
                    } else {
                        "Installed files retained, but no active account license was verified."
                    };
                }
            }
            let mut row = json!({"productId":id,"title":title,"status":status,"note":note,"installable":false});
            if let Some(access) = access {
                row["access"] = json!(access);
            }
            if let Some(package) = package {
                row["contentId"] = json!(package.content);
                row["packageFamilyName"] = json!(package.family);
                row["downloadBytes"] = json!(package.download);
                row["installBytes"] = json!(package.installed);
            }
            items.push(row);
        }
        Ok(items)
    }
}

#[cfg(test)]
fn fixture_page(value: Value) -> io::Result<SellablePage> {
    sellable_page(ureq::Body::builder().data(value.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_store_id_requires_exact_retail_base_package() {
        let base = "AAA000000001";
        let cid = "12345678-1234-abcd-9876-123456789abc";
        let pkg = json!({"ContentId":cid,"PackageFamilyName":"Example.Game_publisher",
            "PackageFormat":"MSIXVC","Architectures":["x64"],
            "PlatformDependencies":[{"PlatformName":"Windows.Desktop"}]});
        let product = json!({"ProductId":base,"ProductType":"Game","DisplaySkuAvailabilities":[
            {"Sku":{"Properties":{"IsTrial":false,"IsPreOrder":false,"Packages":[pkg]}}}]});
        let rows = [parse(&product).unwrap()];
        assert_eq!(selected_family(&rows, base, cid).unwrap(), "Example.Game_publisher");
        assert!(selected_family(&rows, "AAA000000002", cid).is_err());
        assert!(selected_family(&rows, base, "12345678-1234-abcd-9876-123456789aba").is_err());
        assert!(selected_family(&[], base, cid).is_err());
        for variant in ["trial", "dlc", "parent", "unavailable", "console", "conflict"] {
            let mut raw = product.clone();
            let sku = &mut raw["DisplaySkuAvailabilities"][0]["Sku"]["Properties"];
            match variant {
                "trial" => sku["IsTrial"] = true.into(),
                "dlc" => raw["ProductType"] = "GameAddOn".into(),
                "parent" => sku["Packages"][0]["MainPackageFamilyNameForDlc"] = "Other.Game_pub".into(),
                "unavailable" => sku["Packages"][0]["PackageFamilyName"] = Value::Null,
                "console" => sku["Packages"][0]["PackageFormat"] = "XVC".into(),
                _ => {
                    let mut rival = pkg.clone();
                    rival["PackageFamilyName"] = "Other.Game_pub".into();
                    sku["Packages"] = json!([pkg,rival]);
                }
            }
            assert!(parse(&raw).and_then(|p| selected_family(&[p], base, cid)).is_err(), "{variant}");
        }
    }

    #[test]
    fn sellable_windows_advance_over_empty_pages_and_reject_invalid_data() {
        let mut offsets = Vec::new();
        let ids = sellable_ids(|skip| {
            offsets.push(skip);
            fixture_page(json!({"BigIds": if skip == 0 { vec![] } else { vec!["AAA000000001"] }, "HasMorePages":skip<50}))
        }).unwrap();
        assert_eq!(offsets, [0,25,50]);
        assert_eq!(ids, BTreeSet::from(["AAA000000001".to_owned()]));
        assert!(sellable_ids(|_| fixture_page(json!({"BigIds":["bad"],"HasMorePages":false}))).is_err());
        assert!(sellable_ids(|_| fixture_page(json!({"BigIds":[],"HasMorePages":true}))).is_err());
    }

    #[test]
    fn sellable_windows_bound_bytes_and_keep_only_complete_pages() {
        let large = |size| {
            let mut raw = br#"{"BigIds":["9N455JB6GV10"],"HasMorePages":false,"Products":[{"title":""#.to_vec();
            raw.resize(size - 4, b'x');
            raw.extend_from_slice(br#""}]}"#);
            sellable_page(ureq::Body::builder().data(raw))
        };
        let ids = sellable_ids(|skip| match skip {
            0 => fixture_page(json!({"BigIds":["9MZ15R3NHPSK"],"HasMorePages":true})),
            25 => fixture_page(json!({"BigIds":[],"HasMorePages":true})),
            50 => large(71_502),
            _ => panic!(),
        }).unwrap();
        assert_eq!(ids, BTreeSet::from(["9MZ15R3NHPSK".into(), "9N455JB6GV10".into()]));
        assert!(large(SELLABLE_BODY as usize + 1).is_err());
        assert!(sellable_page(ureq::Body::builder().data(b"{".to_vec())).is_err());
        for bad in [json!([["9N455JB6GV10"],false]), json!({"BigIds":[]}), json!({"BigIds":[],"HasMorePages":"false"}),
            json!({"BigIds":["9N455JB6GV10","bad"],"HasMorePages":false}),
            json!({"BigIds":vec!["9N455JB6GV10";26],"HasMorePages":false})] {
            assert!(fixture_page(bad.clone()).is_err());
            let partial = sellable_ids(|skip| if skip == 0 {
                fixture_page(json!({"BigIds":["9MZ15R3NHPSK"],"HasMorePages":true}))
            } else { fixture_page(bad.clone()) }).unwrap();
            assert_eq!(partial, BTreeSet::from(["9MZ15R3NHPSK".into()]));
        }
        assert!(sellable_ids(|skip| fixture_page(json!({
            "BigIds": (skip..skip+25).map(|id|format!("A{id:011}")).collect::<Vec<_>>(),
            "HasMorePages":true
        }))).is_err());
        let cancelled = sellable_ids(|skip| if skip == 0 {
            fixture_page(json!({"BigIds":["9MZ15R3NHPSK"],"HasMorePages":true}))
        } else { Err(io::ErrorKind::Interrupted.into()) });
        assert_eq!(cancelled.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
    #[test]
    fn content_feature_requires_rights_and_an_unambiguous_parent_family() {
        let mut raw = json!({"ProductId":"AAA000000003","ProductType":"Durable","DisplaySkuAvailabilities":[{"Sku":{"Properties":{"IsTrial":false,"Packages":null}}}]});
        // Match original contentOffers: an explicit null declares no payload.
        // Missing metadata and unsupported platform packages remain unknown.
        assert!(parse(&raw).unwrap().license_only);
        raw["DisplaySkuAvailabilities"][0]["Sku"]["Properties"]["Packages"] = json!([]);
        assert!(parse(&raw).unwrap().license_only);
        let base = "AAA000000001";
        let addon = "AAA000000002";
        let cid = "12345678-1234-abcd-9876-123456789abc";
        let package = |id: &str, family: &str, parent: Option<&str>| Package {
            content: id.into(),
            family: family.into(),
            parent_family: parent.map(str::to_owned),
            download: Some(10),
            installed: Some(20),
        };
        let mut products = BTreeMap::new();
        products.insert(
            base.into(),
            Product {
                id: base.into(),
                title: "Base".into(),
                kind: "Game".into(),
                parents: vec![],
                children: vec![],
                bundles: vec![],
                packages: vec![package(cid, "Fixture.Base_publisher", None)],
                license_only: false,
            },
        );
        products.insert(
            addon.into(),
            Product {
                id: addon.into(),
                title: "Add-on".into(),
                kind: "Durable".into(),
                parents: vec![base.into()],
                children: vec![],
                bundles: vec![],
                packages: vec![package(
                    "22345678-1234-abcd-9876-123456789abc",
                    "Fixture.Addon_publisher",
                    Some("Fixture.Base_publisher"),
                )],
                license_only: false,
            },
        );
        let later = Utc::now() + chrono::Duration::minutes(5);
        let mut proof = LibraryProof {
            purchased_roots: Default::default(),
            account: "fixture".into(),
            market: "CZ".into(),
            checked_at: String::new(),
            expiry: later,
            entries: [
                (base.into(), ("owned", later)),
                (addon.into(), ("owned", later)),
            ]
            .into(),
        };
        assert_eq!(offers(&products, base, cid, &proof).unwrap().len(), 1);
        proof.entries.remove(addon);
        assert!(offers(&products, base, cid, &proof).unwrap().is_empty());
        proof.entries.insert(addon.into(), ("owned", later));
        products.get_mut(addon).unwrap().packages[0].parent_family =
            Some("Other.Base_publisher".into());
        assert!(offers(&products, base, cid, &proof).unwrap().is_empty());
        let product = products.get_mut(addon).unwrap();
        product.packages.clear();
        product.license_only = true;
        let only = offers(&products, base, cid, &proof).unwrap();
        assert_eq!(only.len(), 1);
        assert_eq!(only[0]["licenseOnly"], true);
        assert_eq!(only[0]["installable"], false);
        proof.expiry = Utc::now() - chrono::Duration::seconds(1);
        assert!(offers(&products, base, cid, &proof).unwrap().is_empty());
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    fn product(id: &str, kind: &str) -> Product {
        Product {
            id: id.into(),
            title: id.into(),
            kind: kind.into(),
            parents: vec![],
            children: vec![],
            bundles: vec![],
            packages: vec![],
            license_only: false,
        }
    }

    #[test]
    fn active_library_hints_are_parent_bound_not_a_purchase_list() {
        const BASE: &str = "9PC1ZMD65L0T";
        const DREDGE: &str = "9PJFVMDM1QLT";
        const GODZILLA: &str = "9NTH8ZLDHJ4M";
        let (_, mut proof) = fixture();
        let ids = sellable_ids(|skip| fixture_page(match skip {
            0 => json!({"BigIds":[DREDGE],"HasMorePages":true}),
            25 => json!({"BigIds":[],"HasMorePages":true}),
            50 => json!({"BigIds":[DREDGE,GODZILLA],"HasMorePages":false}),
            _ => panic!(),
        })).unwrap();
        let durable = |id, parent, packages: Value| parse(&json!({"ProductId":id,"ProductType":"Durable",
            "MarketProperties":[{"RelatedProducts":[{"RelationshipType":"AddOnParent","RelatedProductId":parent}]}],
            "DisplaySkuAvailabilities":[{"Sku":{"Properties":{"IsTrial":false,"Packages":packages}}}]})).unwrap();
        let rows = [durable(DREDGE, BASE, json!([])), durable(GODZILLA, BASE, json!([]))];
        let public = durable_hints(BASE, &[GODZILLA.into()], |_| Ok(rows.to_vec()));
        assert_eq!(public, BTreeSet::from([GODZILLA.to_owned()]));
        let hints = |proof: &LibraryProof, rows: &[Product]| library_hints(BASE, "fixture", "CZ", proof, ids.clone(), |_| Ok(rows.to_vec()));
        proof.entries.insert(DREDGE.into(), ("owned", proof.expiry));
        assert_eq!(hints(&proof, &rows), [DREDGE]);
        proof.entries.insert(GODZILLA.into(), ("gamepass", proof.expiry));
        assert_eq!(hints(&proof, &rows), [GODZILLA, DREDGE]);
        assert_eq!(library_hints(BASE, "fixture", "CZ", &proof, BTreeSet::new(), |batch| {
            assert!(batch.iter().all(|id| proof.entries.contains_key(id)));
            Ok(rows.to_vec())
        }), [GODZILLA, DREDGE]);
        assert!(hints(&proof, &[durable(DREDGE, "AAA000000001", json!([])), durable(GODZILLA, BASE, json!([{}]))]).is_empty());
        proof.entries.get_mut(DREDGE).unwrap().1 = Utc::now();
        assert_eq!(hints(&proof, &rows), [GODZILLA]);
        proof.market = "GB".into();
        assert!(hints(&proof, &rows).is_empty());
        proof.market = "CZ".into();
        proof.account = "other".into();
        assert!(hints(&proof, &rows).is_empty());
        proof.account = "fixture".into();
        proof.expiry = Utc::now();
        assert!(hints(&proof, &rows).is_empty());
    }

    #[test]
    fn launch_hints_find_everspace_entitlement_only_dlc_without_carrying_over_other_products() {
        const BASE: &str = "9PFX7F33KVG8";
        const BUNDLE: &str = "9NWM072LFBN3";
        const TITANS: &str = "9PLC3RPFTZ1W";
        const SUPPORTER: &str = "9PL466DV4PNM";
        const OTHER: &str = "9NRLNQFGDSW6";
        let mut game = product(BASE, "Game");
        game.bundles.push(BUNDLE.into());
        let mut bundle = product(BUNDLE, "Game");
        bundle.children = [BASE, TITANS, SUPPORTER, OTHER].map(str::to_owned).into();
        let add_on = |id, parent| {
            parse(&json!({"ProductId":id,"ProductType":"Durable",
                "MarketProperties":[{"RelatedProducts":[{"RelationshipType":"addOnParent","RelatedProductId":parent}]}],
                "DisplaySkuAvailabilities":[{"Sku":{"Properties":{"IsTrial":false,"Packages":[]}}}]})).unwrap()
        };
        let rows = [game, bundle, add_on(TITANS, BASE), add_on(SUPPORTER, BASE), add_on(OTHER, "9NBLGGH4SF90")];
        let load = |ids: &[String]| Ok(rows.iter().filter(|row| ids.contains(&row.id)).cloned().collect());
        assert_eq!(related_license_hints(BASE, load).unwrap(), [SUPPORTER, TITANS]);
        assert!(related_license_hints(BASE, |_| Err(invalid("fixture outage"))).is_err());
    }

    #[test]
    fn fh6_electric_buzz_is_a_nested_hint_and_never_a_catalog_grant() {
        const BASE: &str = "9NR1R1XWLCNB";
        const EDITION: &str = "9NQ1H88ZH2D7";
        const PASS: &str = "9NTBFBZMB84T";
        const BUZZ: &str = "9MZ15R3NHPSK";
        let mut game = product(BASE, "Game");
        game.bundles.push(EDITION.into());
        let mut edition = product(EDITION, "Game");
        edition.children = vec![BASE.into(), PASS.into()];
        let mut pass = product(PASS, "Durable");
        pass.parents.push(BASE.into());
        pass.license_only = true;
        // The real pass has 30 cars. Include duplicate and back edges as well.
        pass.children = (0..29).map(|i| format!("A{i:011}")).collect();
        pass.children.extend([BUZZ, BUZZ, EDITION, PASS].map(str::to_owned));
        let car = parse(&json!({"ProductId":BUZZ,"ProductType":"Durable",
            "MarketProperties":[{"RelatedProducts":[{"RelationshipType":"addOnParent","RelatedProductId":BASE}]}],
            "DisplaySkuAvailabilities":[{"Sku":{"SkuId":"0010","Properties":{"IsTrial":false,"Packages":[]}},
                "Availabilities":[{"Conditions":{"ClientConditions":{"AllowedPlatforms":[{"PlatformName":"Windows.Desktop"}]}}}]}]})).unwrap();
        let products = [game, edition, pass, car.clone()].map(|p| (p.id.clone(), p));
        let products = BTreeMap::from(products);
        let mut seen = BTreeSet::new();
        let hints = related_license_hints(BASE, |ids| {
            assert!(ids.iter().all(|id| seen.insert(id.clone())));
            Ok(ids.iter().filter_map(|id| products.get(id).cloned()).collect())
        }).unwrap();
        assert_eq!(seen.len(), 33);
        assert_eq!(hints, [PASS, BUZZ]);

        let (_, mut proof) = fixture();
        proof.entries = [(BASE.into(), ("gamepass", proof.expiry))].into();
        let mut d = ContentDiscovery {
            graph: products.keys().cloned().collect(), products, related: BTreeSet::from([BUZZ.into()]),
            account: proof.account.clone(), market: proof.market.clone(), base: BASE.into(), name: "FH6".into(),
        };
        let row = |d: &ContentDiscovery, p: &LibraryProof| d.items(p, &[]).unwrap().remove(0);
        assert_eq!(row(&d, &proof)["status"], "unlicensed");
        proof.entries.insert(PASS.into(), ("owned", proof.expiry));
        assert_eq!(row(&d, &proof)["status"], "license-only");
        assert!(row(&d, &proof).get("access").is_none());

        // Without the pass edge, the Purchase index can supply the missing row,
        // but the pass alone no longer even provides an inclusion hint.
        d.products.get_mut(PASS).unwrap().children.clear();
        d.products.remove(BUZZ);
        d.graph.remove(BUZZ);
        d.related.clear();
        let mut foreign = car.clone();
        foreign.id = "AAA000000001".into();
        foreign.parents = vec![EDITION.into()];
        d.include_sellable(vec![foreign, car]);
        assert_eq!(d.related, BTreeSet::from([BUZZ.into()]));
        assert_eq!(row(&d, &proof)["status"], "unlicensed");
        assert!(row(&d, &proof).get("access").is_none());
        assert_eq!(d.download_checks(&proof), [BASE]);
        proof.entries.insert(BUZZ.into(), ("owned", proof.expiry));
        assert_eq!(row(&d, &proof)["access"], "owned");
        assert_eq!(row(&d, &proof)["installable"], false);
        assert!(d.selected_package(&proof, BUZZ).is_err());
        proof.account = "separate-player".into();
        assert!(d.items(&proof, &[]).is_err());
    }

    #[test]
    fn nested_hints_bound_depth_and_width_and_keep_earlier_matches() {
        let base = "AAA000000001";
        let edition = "AAA000000002";
        for width in [1, 128] {
            let mut count = 0;
            let mut depth = 0;
            let hints = related_license_hints(base, |ids| {
                count += ids.len();
                assert!(ids.len() <= 80 && count <= MAX_RELATED_PRODUCTS);
                let mut rows = Vec::new();
                for id in ids {
                    let mut row = product(id, "Durable");
                    if id == base {
                        row.kind = "Game".into();
                        row.bundles.push(edition.into());
                    } else {
                        row.parents.push(base.into());
                        row.license_only = true;
                        let level = if id == edition { 1 } else { id[1..3].parse().unwrap() };
                        depth = depth.max(level);
                        row.children = (0..width).map(|i| format!("B{:02}{i:09}",level+1)).collect();
                        if id == edition { row.children.push(base.into()); }
                    }
                    rows.push(row);
                }
                Ok(rows)
            }).unwrap();
            assert_eq!(count, if width == 1 { MAX_RELATED_DEPTH + 1 } else { MAX_RELATED_PRODUCTS });
            assert!(depth <= MAX_RELATED_DEPTH);
            assert_eq!(hints.len(), count - 2);
        }
    }

    fn fixture() -> (ContentDiscovery, LibraryProof) {
        let base = "AAA000000001";
        let addon = "BBB000000002";
        let bundle = "CCC000000003";
        let mut b = product(base, "Game");
        b.packages.push(Package {
            content: "12345678-1234-abcd-9876-123456789abc".into(),
            family: "Fixture.Base_pub".into(),
            parent_family: None,
            download: None,
            installed: None,
        });
        let mut a = product(addon, "Durable");
        a.parents.push(base.into());
        a.license_only = true;
        let mut pack = product(bundle, "Durable");
        pack.children.push(addon.into());
        let discovery = ContentDiscovery {
            products: [(base.into(), b), (addon.into(), a), (bundle.into(), pack)].into(),
            related: BTreeSet::from([addon.into()]),
            graph: BTreeSet::from([base.into(), bundle.into(), addon.into()]),
            account: "fixture".into(),
            market: "CZ".into(),
            base: base.into(),
            name: "Fixture.Base".into(),
        };
        let until = Utc::now() + chrono::Duration::seconds(50);
        let proof = LibraryProof {
            purchased_roots: Default::default(),
            account: "fixture".into(),
            market: "CZ".into(),
            checked_at: String::new(),
            expiry: until,
            entries: [(bundle.into(), ("owned", until))].into(),
        };
        (discovery, proof)
    }
    #[test]
    fn missing_download_requires_a_fresh_direct_check() {
        let (mut d, mut proof) = fixture();
        let addon = "BBB000000002";
        let row = d.products.get_mut(addon).unwrap();
        row.license_only = false;
        row.packages.push(Package {
            content: "12345678-1234-abcd-9876-123456789abc".into(),
            family: "Fixture.Addon_pub".into(), parent_family: Some("Fixture.Base_pub".into()),
            download: None, installed: None,
        });
        assert_eq!(d.download_checks(&proof), ["AAA000000001", addon]);
        assert_eq!(d.titles(), [json!({"productId":addon,"title":addon})]);
        let template = d.products[addon].clone();
        for i in 0..31 {
            let mut product = template.clone();
            product.id = format!("A{i:011}");
            d.related.insert(product.id.clone());
            d.products.insert(product.id.clone(), product);
        }
        assert_eq!(d.download_checks(&proof).get(32), Some(&addon));
        assert!(d.selected_package(&proof, addon).is_err());
        proof.entries.insert(addon.into(), ("gamepass", proof.expiry));
        assert!(d.selected_package(&proof, addon).is_ok());
        proof.account = "other".into();
        assert!(d.selected_package(&proof, addon).is_err());
    }
    #[test]
    fn unrelated_bundle_edges_do_not_abort_discovery_and_base_edges_keep_graph_budget() {
        let edges = (0..131)
            .map(|i| json!({"RelationshipType":"Bundle","RelatedProductId":format!("B{i:011}")}))
            .collect::<Vec<_>>();
        let raw = json!({"ProductId":"AAA000000001","ProductType":"Game","MarketProperties":[{"RelatedProducts":edges}]});
        assert!(parse_scoped(&raw, false).unwrap().bundles.is_empty());
        assert_eq!(parse_scoped(&raw, true).unwrap().bundles.len(), 131);
        let mut too_many = raw.clone();
        too_many["MarketProperties"][0]["RelatedProducts"] = (0..257)
            .map(|i| json!({"RelationshipType":"Bundle","RelatedProductId":format!("B{i:011}")}))
            .collect::<Vec<_>>()
            .into();
        assert!(parse_scoped(&too_many, true).is_err());
        assert!(parse_scoped(&too_many, false).is_ok());
    }

    #[test]
    fn explicit_null_packages_are_license_only_but_missing_or_other_platform_packages_are_not() {
        let value = json!({"ProductId":"BBB000000002","ProductType":"Durable","LocalizedProperties":[{"ProductTitle":"Actual metadata"}],"DisplaySkuAvailabilities":[{"Sku":{"Properties":{"IsTrial":false,"Packages":null}}}]});
        assert!(parse(&value).unwrap().license_only);
        let mut missing = value.clone();
        missing["DisplaySkuAvailabilities"][0]["Sku"]["Properties"]
            .as_object_mut()
            .unwrap()
            .remove("Packages");
        assert!(!parse(&missing).unwrap().license_only);
        let mut xbox = value.clone();
        xbox["DisplaySkuAvailabilities"][0]["Sku"]["Properties"]["Packages"] = json!([{"PackageFormat":"MSIXVC","Architectures":["x64"],"PlatformDependencies":[{"PlatformName":"Windows.Xbox"}]}]);
        assert!(!parse(&xbox).unwrap().license_only);
    }
    #[test]
    fn bundle_membership_and_installed_files_never_grant_ownership_and_fresh_account_is_required() {
        let (d, mut proof) = fixture();
        let item = d.items(&proof, &[]).unwrap().remove(0);
        assert_eq!(item["status"], "license-only");
        assert!(item.get("access").is_none());
        assert_eq!(item["installable"], false);
        proof.entries.clear();
        let item = d.items(&proof, &["BBB000000002".into()]).unwrap().remove(0);
        assert_eq!(item["status"], "installed");
        assert!(item.get("access").is_none());
        let until = proof.expiry;
        proof
            .entries
            .insert("BBB000000002".into(), ("owned", until));
        assert_eq!(d.items(&proof, &[]).unwrap()[0]["access"], "owned");
        proof.account = "different".into();
        assert!(d.items(&proof, &[]).is_err());
        proof.account = "fixture".into();
        proof.expiry = Utc::now() - chrono::Duration::seconds(1);
        assert!(d.items(&proof, &[]).is_err());
    }
    #[test]
    fn ambiguous_or_wrong_parent_package_is_not_offered_and_install_is_never_faked() {
        let (mut d, mut proof) = fixture();
        proof
            .entries
            .insert("BBB000000002".into(), ("owned", proof.expiry));
        let addon = d.products.get_mut("BBB000000002").unwrap();
        addon.license_only = false;
        addon.packages.push(Package {
            content: "22345678-1234-abcd-9876-123456789abc".into(),
            family: "Fixture.Addon_pub".into(),
            parent_family: Some("Other.Base_pub".into()),
            download: Some(10),
            installed: Some(20),
        });
        assert_eq!(d.items(&proof, &[]).unwrap()[0]["status"], "unsupported");
        d.products.get_mut("BBB000000002").unwrap().packages[0].parent_family =
            Some("Fixture.Base_pub".into());
        let item = d.items(&proof, &[]).unwrap().remove(0);
        assert_eq!(item["status"], "available");
        assert_eq!(item["installable"], false);
        let mut second = d.products["BBB000000002"].packages[0].clone();
        second.content = "32345678-1234-abcd-9876-123456789abc".into();
        d.products
            .get_mut("BBB000000002")
            .unwrap()
            .packages
            .push(second);
        assert_eq!(d.items(&proof, &[]).unwrap()[0]["status"], "unsupported");
    }
}
