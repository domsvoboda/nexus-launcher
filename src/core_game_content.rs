//! Account-bound related-content browsing for a saved installation.
//! No download, license grant, registry write or content mutation is performed.
use crate::core::{directory, invalid, profile_directory, snapshot, StoreReadScope};
use serde_json::{json, Value};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
};
pub(crate) const METHODS: &[&str] = &["game-content"];
pub(crate) const TRANSFER_BUSY: &str = "GAME_CONTENT_TRANSFER_BUSY";
pub(crate) const INSTALL_ACTIVE: &str = "ownedInstallActive";
pub(crate) const PREVIEW: &str = "game-content-titles";
fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Content discovery cancelled",
        ))
    } else {
        Ok(())
    }
}
fn game(profile: &Path, id: &str) -> io::Result<Value> {
    let data = snapshot(profile)?;
    let rows = data["games"]
        .as_array()
        .ok_or_else(|| invalid("Game library is unavailable"))?;
    rows.iter()
        .find(|g| {
            g["id"] == id
                && g["installState"] == "ready"
                && g["storeId"]
                    .as_str()
                    .is_some_and(crate::core_entitlements::product_id)
        })
        .cloned()
        .ok_or_else(|| invalid("Choose a saved installed Store game"))
}
fn signature(game: &Value) -> Value {
    let mut result = json!({});
    for key in [
        "id",
        "path",
        "origin",
        "storeId",
        "importIdentity",
        "library",
        "installedVersion",
        "executable",
        "importedRuntimeContext",
    ] {
        result[key] = game[key].clone();
    }
    result
}

/// A transfer owns its target, not all other installed titles. Compare saved
/// identities first, then the live staging path for updates without a product.
pub(crate) fn overlaps_transfer(game: &Value, transfer: &Value) -> bool {
    let same = |left: &Value, right: &Value| left.as_str().is_some_and(|s| !s.is_empty() && right == s);
    if same(&game["id"], &transfer["gameId"]) || same(&game["id"], &transfer["id"])
        || ["storeId", "offerProductId"].iter().any(|key| same(&game[*key], &transfer["productId"])) { return true; }
    match (game["path"].as_str().map(Path::new), transfer["destination"].as_str().map(Path::new)) {
        (Some(game), Some(dest)) if game.is_absolute() && dest.is_absolute() => game.starts_with(dest) || dest.starts_with(game),
        _ => false,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Installed {
    products: Vec<String>,
    unavailable: std::collections::BTreeMap<String, &'static str>,
}
impl Installed {
    fn annotate(&self, items: &mut Vec<Value>) {
        // Retained files outside the bounded Store query still need a local
        // explanation. Do not synthesize package metadata or license grants.
        for (product, reason) in &self.unavailable {
            let item = match items.iter().position(|row| row["productId"] == *product) {
                Some(i) => &mut items[i],
                None => {
                    items.push(json!({"productId":product,"title":product}));
                    items.last_mut().unwrap()
                }
            };
            item["status"] = json!("unsupported");
            item["note"] = json!(reason);
            item["installable"] = json!(false);
        }
    }
}

fn installed_products(profile: &Path, saved: &Value, id: &str, owner: u32) -> io::Result<Installed> {
    let extended = crate::core_runtime::extended_content(&crate::core::launch_view(profile, id)?, saved);
    let plan = if saved["origin"] == "import" {
        crate::core_legacy_content::plan(saved, extended)?
    } else {
        let profile_dir = profile_directory(profile, owner)?;
        crate::core_install_state::content_plan(profile, &profile_dir, owner, id, extended)?
    };
    let mut products = plan.products;
    products.sort_unstable_by(|a,b| plan.unavailable.contains_key(a).cmp(&plan.unavailable.contains_key(b)).then(a.cmp(b)));
    products.dedup();
    Ok(Installed { products, unavailable: plan.unavailable })
}
/// The journal stores the sealed parent identity, never a UI-supplied path.
pub(crate) fn queued_target(profile:&Path,id:&str)->io::Result<(String,bool)> {
    let saved=game(profile,id)?;
    if saved["origin"]=="import" {
        return Ok((crate::core_import_content::queued_target(profile,id)?,true));
    }
    browse_target(profile, id, &saved)
}

fn browse_target(profile: &Path, id: &str, saved: &Value) -> io::Result<(String,bool)> {
    if saved["origin"] == "import" {
        return Ok((crate::core_import_content::browse_target(profile, saved)?, true));
    }
    use sha2::{Digest,Sha256};
    let owner=fs::metadata("/proc/self")?.uid();
    let lease=profile_directory(profile,owner)?;
    let (receipt,base)=crate::core_install_state::parent_game(&lease,owner,id)?;
    let (_,path)=crate::core_play::game_path(profile,saved)?;
    let location=crate::core_game_libraries::recorded(profile,&lease,owner,&receipt["library"])?;
    // A failure here disables new package downloads, not browsing or licenses.
    crate::core_install_state::content_location(&location.path, false)?;
    if !crate::core_package_plan::content_id(receipt["content"].as_str().unwrap_or("")) {
        return Err(invalid("This game's library or original package cannot bind a separate add-on"));
    }
    let m=base.metadata()?;
    let receipt_stamp=crate::core_install_state::receipt_version(&lease,owner,id)?;
    let binding=json!(["native-content-parent",id,path,m.dev(),m.ino(),receipt_stamp,signature(saved)]);
    Ok((format!("{:x}",Sha256::digest(binding.to_string().as_bytes())),false))
}

struct Preview {
    owner: String,
    configured: String,
    scope: Arc<StoreReadScope>,
    selection: Value,
    titles: Vec<Value>,
}

// Surface only known, localized causes. Never relay filesystem error details.
fn location_message(error: &io::Error) -> Option<&'static str> {
    match error.to_string().as_str() {
        "The imported game has no recorded content data root" => Some("The imported game has no recorded content data root"),
        "Choose a shorter library path without semicolons for managed add-ons." => Some("Choose a shorter library path without semicolons for managed add-ons."),
        "This game's library or original package cannot bind a separate add-on" => Some("The base game's package binding is unavailable"),
        _ => None,
    }
}

// Only an unbound installation can finish with the same request's display
// proof. Keep time for the final identity checks; never extend its expiry.
fn display_only(bound: bool, binding: Option<&str>, proof: &crate::core_entitlements::LibraryProof) -> bool {
    !bound && binding.is_some() && proof.expiry > chrono::Utc::now() + chrono::Duration::seconds(12)
}

fn read(
    profile: &Path,
    saved: &Value,
    configured: &str,
    account: &str,
    observe_only: bool,
    cancel: Arc<AtomicBool>,
    preview: std::sync::mpsc::Sender<Preview>,
) -> io::Result<VerifiedPlan> {
    check(&cancel)?;
    let owner = fs::metadata("/proc/self")?.uid();
    let id = saved["id"]
        .as_str()
        .ok_or_else(|| invalid("Missing game identity"))?;
    let scope = StoreReadScope::capture(profile).map(Arc::new);
    let target = browse_target(profile, id, saved);
    let location_error = target.as_ref().err().and_then(location_message);
    let target = target.ok();
    let (_, path) = crate::core_play::game_path(profile, saved)?;
    let dir = directory(&path)?;
    let before = dir.metadata()?;
    if !crate::core::owned_game_data(&before, owner) || path.canonicalize()? != path {
        return Err(invalid("The saved game directory is unsafe"));
    }
    let base =
        crate::core_content_files::base_metadata(&dir, owner, saved["storeId"].as_str().unwrap())?;
    let installed = installed_products(profile, saved, id, owner)?;
    let market = crate::core_entitlements::effective_market(configured)
        .ok_or_else(|| invalid("Choose a Store market before checking content"))?;
    let proof_for_browse = |ids: &[&str]| {
        use crate::core_entitlements::VerifyError;
        let (proof, binding) = crate::core_entitlements::store_display_proof(profile, configured, ids, !observe_only, || cancel.load(Ordering::Acquire))
            .map_err(|error| if error == VerifyError::ProfileBusy {
                io::Error::new(io::ErrorKind::WouldBlock, "Add-on licenses cannot be refreshed while the launcher profile is busy.")
            } else { invalid("Current add-on licenses could not be verified.") })?;
        if proof.account != account || !scope.as_ref().is_some_and(|scope| scope.market_current(profile, configured)) {
            return Err(invalid("The Store profile changed during add-on discovery"));
        }
        Ok((proof, binding))
    };
    let (proof, binding) = proof_for_browse(&[])?;
    check(&cancel)?;
    let managed = matches!(target, Some((_, false)));
    let discovery = std::thread::scope(|threads| -> io::Result<_> {
        let lookup = managed.then(|| threads.spawn(|| crate::core_content_catalog::download_ids(
            saved["storeId"].as_str().unwrap(), &market, cancel.clone())));
        let publish = |titles: Vec<Value>| {
            if let Some(scope) = &scope {
                let _ = preview.send(Preview {owner: account.into(), configured: configured.into(),
                    scope: scope.clone(), selection: signature(saved), titles});
            }
        };
        let mut shown = Vec::new();
        let mut discovery = crate::core_content_catalog::discover_with_titles(
            &base, saved["offerProductId"].as_str(), &installed.products[..installed.products.len().min(128)], &proof, cancel.clone(),
            |titles| { shown = titles.clone(); publish(titles); },
        )?;
        check(&cancel)?;
        let titles = discovery.titles();
        let empty = titles.is_empty();
        if !empty && titles != shown { publish(titles); }
        // Optional public lookup must never displace the normal feed on failure.
        if let Some(Ok(Ok(ids))) = lookup.map(|job| job.join()) {
            check(&cancel)?;
            let _ = discovery.include_downloads(ids, cancel.clone());
            if empty { publish(discovery.titles()); }
        }
        Ok(discovery)
    })?;
    check(&cancel)?;
    // Every installable target still needs post-discovery checks. Without a
    // target there are no direct checks, so avoid re-fetching the same feed
    // when it is fresh and the final Store binding can be checked locally.
    let ids = if target.is_some() { discovery.download_checks(&proof) } else { Vec::new() };
    let mut batches = ids.chunks(32);
    let mut current = if display_only(target.is_some(), binding.as_deref(), &proof) {
        proof
    } else {
        let (current, current_binding) = proof_for_browse(batches.next().unwrap_or_default())?;
        if binding != current_binding { return Err(invalid("The Store session changed during add-on discovery")); }
        current
    };
    for batch in batches {
        check(&cancel)?;
        let (extra, extra_binding) = proof_for_browse(batch)?;
        if binding != extra_binding || current.account != extra.account || current.market != extra.market {
            return Err(invalid("The Store session changed during add-on discovery"));
        }
        // Each response includes the feed. Keep only the requested direct checks,
        // never extending the lifetime of the earliest observation.
        current.expiry = current.expiry.min(extra.expiry);
        for &id in batch {
            if let Some(entry) = extra.entries.get(id) {
                current.entries.insert(id.to_owned(), *entry);
            }
        }
    }
    check(&cancel)?;
    let mut items = discovery.items(&current, &installed.products)?;
    installed.annotate(&mut items);
    let latest = game(profile, id)?;
    let target = target.filter(|key| browse_target(profile, id, &latest).as_ref().ok() == Some(key));
    let reason = location_error.or(apply_access(&mut items, target.is_some(), &current, saved["storeId"].as_str().unwrap()));
    let info = fs::symlink_metadata(&path)?;
    let current_market = crate::core_entitlements::effective_market(&crate::core_market::current(profile)?);
    if signature(&latest) != signature(saved)
        || installed_products(profile, &latest, id, owner)? != installed
        || !info.is_dir()
        || (info.dev(), info.ino()) != (before.dev(), before.ino())
        || path.canonicalize()? != path
        || crate::core_content_files::base_metadata(
            &dir,
            owner,
            saved["storeId"].as_str().unwrap(),
        )? != base
        || current_market.as_deref() != Some(market.as_str())
        || !crate::core_entitlements::display_account_current(profile, account, binding.as_deref(), || cancel.load(Ordering::Acquire))
    {
        return Err(invalid(
            "The game or Store context changed. Refresh content.",
        ));
    }
    check(&cancel)?;
    let plan = json!({"gameId":id,"checkedAt":current.checked_at,"expiresAtMs":current.expiry.timestamp_millis(),"runtimeSupported":reason.is_none(),"runtimeReason":reason,"items":items});
    Ok(VerifiedPlan{owner:current.account,market,plan,target:target.map(|(key,_)|key),scope})
}
fn apply_access(items: &mut [Value], bound: bool, proof: &crate::core_entitlements::LibraryProof, base: &str) -> Option<&'static str> {
    let now = chrono::Utc::now();
    let reason = if !bound {
        Some("Nexus could not verify where to install add-ons for this game. Check the game and content folders, then refresh. No files were changed.")
    } else if proof.expiry <= now || !proof.entries.get(base).is_some_and(|(kind, until)| matches!(*kind,"owned"|"gamepass") && *until > now) {
        Some("Nexus could not verify Store access to the base game. Check the game edition in your library, then refresh. Add-on licenses are checked separately.")
    } else { None };
    for item in items {
        if reason.is_none() && item["status"] == "available" && matches!(item["access"].as_str(), Some("owned"|"gamepass")) {
            item["installable"] = json!(true);
            item["note"] = json!("A unique related PC package and current account licenses were verified. Install-time licensing is checked again.");
        }
    }
    reason
}
pub(crate) struct VerifiedPlan {
    pub owner:String,
    market:String,
    pub plan:Value,
    target:Option<String>,
    scope: Option<Arc<StoreReadScope>>,
}
impl VerifiedPlan {
    pub(crate) fn visible_in(&self, profile: &Path, configured: &str) -> bool {
        self.scope.as_ref().is_some_and(|scope| scope.market_current(profile, configured))
    }

    fn current(&self,profile:&Path,id:&str,configured:&str,owner:&str)->bool {
        self.owner==owner && self.plan["gameId"]==id && self.visible_in(profile, configured)
            && crate::core_entitlements::effective_market(configured).as_deref()==Some(self.market.as_str())
            && self.plan["expiresAtMs"].as_i64().is_some_and(|until|until>chrono::Utc::now().timestamp_millis())
            && self.target.as_ref().is_some_and(|key|queued_target(profile,id).is_ok_and(|(current,_)|current==*key))
    }
    pub(crate) fn package(&self,product:&str)->Option<(&str,&str)> {
        if self.plan["runtimeSupported"]!=true {return None;}
        let item=self.plan["items"].as_array()?.iter().find(|item|item["productId"]==product)?;
        if item["installable"]!=true || item["status"]!="available" || !matches!(item["access"].as_str(),Some("owned"|"gamepass")) {return None;}
        Some((self.target.as_deref()?,item["contentId"].as_str().filter(|id|crate::core_package_plan::content_id(id))?))
    }
}
struct Job {
    id: String,
    preview: std::sync::mpsc::Receiver<Preview>,
    cancel: Arc<AtomicBool>,
    observe_only: bool,
    worker: Option<JoinHandle<io::Result<VerifiedPlan>>>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
#[derive(Default)]
pub(crate) struct Service {
    job: Option<Job>,
    cache: Option<VerifiedPlan>,
}
impl Service {
    pub fn remember(&mut self,plan:VerifiedPlan) {self.cache=Some(plan);}
    pub fn cached(&self,profile:&Path,id:&str,configured:&str,owner:&str)->Option<&VerifiedPlan> {
        self.cache.as_ref().filter(|plan|plan.current(profile,id,configured,owner))
    }
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub fn blocks_transfer_start(&self) -> bool {
        self.job.as_ref().is_some_and(|job| !job.observe_only)
    }
    pub fn invalidate_store(&mut self) {
        self.cache = None;
        self.cancel_owned();
    }
    pub fn cancel_owned(&self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Release);
        }
    }
    pub fn start(
        &mut self,
        profile: &Path,
        request: &str,
        selected: &Value,
        configured: &str,
        account: &str,
        observe_only: bool,
    ) -> io::Result<()> {
        if self.busy() {
            return Err(invalid("A related-content lookup is already running"));
        }
        let selected = signature(selected);
        let (sender, preview) = std::sync::mpsc::channel();
        let profile = PathBuf::from(profile);
        let market = configured.to_owned();
        let account = account.to_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let worker = std::thread::Builder::new()
            .name("nexus-game-content".into())
            .spawn(move || {
                let saved = game(&profile, selected["id"].as_str().unwrap_or_default())?;
                if signature(&saved) != selected { return Err(invalid("The game or Store context changed. Refresh content.")); }
                read(&profile, &saved, &market, &account, observe_only, signal, sender)
            })?;
        self.job = Some(Job {
            id: request.into(),
            preview,
            cancel,
            observe_only,
            worker: Some(worker),
        });
        Ok(())
    }
    pub fn preview(&self, profile: &Path, data: &Value) -> Option<Value> {
        let job = self.job.as_ref()?;
        let preview = job.preview.try_recv().ok()?;
        if job.cancel.load(Ordering::Acquire) || preview.titles.is_empty()
            || crate::core_install_queue::waiting::Waiting::account(&data["auth"])? != preview.owner
            || data["settings"]["market"].as_str().unwrap_or("neutral") != preview.configured
            || !preview.scope.market_current(profile, &preview.configured)
            || !data["games"].as_array()?.iter().any(|g| g["id"] == preview.selection["id"]
                && g["installState"] == "ready" && signature(g) == preview.selection) { return None; }
        Some(json!({"request":job.id,"gameId":preview.selection["id"],"items":preview.titles}))
    }
    pub fn poll(&mut self) -> Option<(String, io::Result<VerifiedPlan>)> {
        if !self
            .job
            .as_ref()
            .and_then(|j| j.worker.as_ref())
            .is_some_and(|w| w.is_finished())
        {
            return None;
        }
        let mut job = self.job.take().unwrap();
        let result = job
            .worker
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err(invalid("Related-content lookup failed")));
        Some((job.id.clone(), check(&job.cancel).and(result)))
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_fresh_unbound_display_with_session_binding_can_skip_a_duplicate_feed() {
        let mut proof = crate::core_entitlements::LibraryProof {
            account: "fixture".into(), market: "CZ".into(), checked_at: String::new(),
            expiry: chrono::Utc::now() + chrono::Duration::seconds(60),
            entries: Default::default(), purchased_roots: Default::default(),
        };
        let binding = Some("license:00000000-0000-0000-0000-000000000001:");
        assert!(display_only(false, binding, &proof));
        assert!(!display_only(true, binding, &proof));
        assert!(!display_only(false, None, &proof));
        for remaining in [10, 0, -1] {
            proof.expiry = chrono::Utc::now() + chrono::Duration::seconds(remaining);
            assert!(!display_only(false, binding, &proof));
        }
        assert_eq!(location_message(&invalid("private filesystem detail")), None);
        for message in ["The imported game has no recorded content data root",
            "Choose a shorter library path without semicolons for managed add-ons.",
            "This game's library or original package cannot bind a separate add-on"] {
            let reason = location_message(&invalid(message)).unwrap();
            assert_ne!(crate::i18n::Lang::new("cs").text(reason),reason);
        }
    }

    #[test]
    fn content_base_and_target_are_independent_of_addon_access() {
        let now = chrono::Utc::now();
        let until = now + chrono::Duration::minutes(1);
        let base = "AAA000000001";
        let addon = "BBB000000002";
        let mut proof = crate::core_entitlements::LibraryProof {
            account: "fixture".into(), market: "CZ".into(), checked_at: String::new(), expiry: until,
            entries: [(addon.into(), ("gamepass", until))].into(), purchased_roots: Default::default(),
        };
        let mut items = [json!({"productId":addon,"access":"gamepass","status":"available","installable":false})];
        let access = apply_access(&mut items, true, &proof, base).unwrap();
        assert_eq!(items[0]["installable"],false);
        for entry in [("other",until),("owned",now)] {
            proof.entries.insert(base.into(),entry);
            assert_eq!(apply_access(&mut items,true,&proof,base),Some(access));
        }
        proof.entries.insert(base.into(),("gamepass",until));
        let location = apply_access(&mut items, false, &proof, base).unwrap();
        assert_ne!(access, location);
        assert_eq!(items[0]["installable"],false);
        for message in [access,location] {
            assert_ne!(crate::i18n::Lang::new("cs").text(message),message);
            assert_eq!(crate::i18n::Lang::new("de").text(message),message);
        }
        assert!(apply_access(&mut items,true,&proof,base).is_none());
        assert_eq!(items[0]["installable"],true);
    }

    #[test]
    fn read_admission_excludes_only_overlapping_transfer_targets() {
        let game = json!({"id":"installed","storeId":"AAA000000001","offerProductId":"AAA000000002","path":"/library/Chosen"});
        for row in [json!({"gameId":"installed","kind":"update"}), json!({"id":"installed"}),
            json!({"productId":"AAA000000001"}), json!({"productId":"AAA000000002"}),
            json!({"destination":"/library/Chosen/.staged"}), json!({"destination":"/library/Chosen"})] {
            assert!(overlaps_transfer(&game, &row));
        }
        for row in [json!({"id":"other","productId":"AAA000000003","destination":"/library/Chosen Extra"}),
            json!({"id":"other","gameId":null,"destination":null}), json!({"destination":"relative"})] {
            assert!(!overlaps_transfer(&game, &row));
        }
    }

    #[test]
    fn only_a_browse_that_may_renew_blocks_the_next_transfer() {
        let mut job = Job { id:"read".into(), preview:std::sync::mpsc::channel().1, cancel:Arc::new(AtomicBool::new(false)), observe_only:true, worker:None };
        let signal = job.cancel.clone();
        let mut service = Service::default();
        service.job = Some(job);
        assert!(service.busy());
        assert!(!service.blocks_transfer_start());
        service.invalidate_store();
        assert!(signal.load(Ordering::Acquire));
        job = service.job.take().unwrap();
        job.observe_only = false;
        service.job = Some(job);
        assert!(service.blocks_transfer_start());
    }

    #[test]
    fn content_cached_plan_only_offers_the_exact_verified_package() {
        let mut plan=VerifiedPlan{owner:"original".into(),market:"CZ".into(),target:Some("a".repeat(64)),scope:None,
            plan:json!({"gameId":"parent","runtimeSupported":true,"items":[
                {"productId":"AAA000000002","status":"available","access":"owned","installable":true,
                 "contentId":"12345678-1234-abcd-9876-123456789abc"},
                {"productId":"AAA000000003","status":"available","access":"other","installable":true,
                 "contentId":"12345678-1234-abcd-9876-123456789abc"}]})};
        assert_eq!(plan.package("AAA000000002"),Some(("a".repeat(64).as_str(),"12345678-1234-abcd-9876-123456789abc")));
        assert!(plan.package("AAA000000003").is_none());
        assert!(!plan.current(Path::new("/not-a-profile"),"parent","CZ","other"));
        assert!(!plan.current(Path::new("/not-a-profile"),"parent","US","original"));
        plan.plan["items"][0]["contentId"]="invalid".into();
        assert!(plan.package("AAA000000002").is_none());
    }

    #[test]
    fn content_saved_identity_signature_ignores_presentation_but_not_package_binding() {
        let value = json!({"id":"saved","path":"/fixture/game","storeId":"AAA000000001","title":"Before","importIdentity":"first"});
        let mut changed = value.clone();
        changed["title"] = json!("After");
        assert_eq!(signature(&value), signature(&changed));
        changed["importIdentity"] = json!("other");
        assert_ne!(signature(&value), signature(&changed));
    }
    #[test]
    fn content_base_manifest_bounds_relationships_and_matches_saved_store() {
        use std::os::unix::fs::DirBuilderExt;
        let slot = tempfile::Builder::new()
            .prefix("content-base-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let path = slot.path().join("game");
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let file = path.join("MicrosoftGame.config");
        let body="<Game><Identity Name=\"Fixture.Base\" Publisher=\"CN=Fixture\" Version=\"1.0.0.0\"/><StoreId>AAA000000001</StoreId><RelatedProducts><RelatedProduct>BBB000000002</RelatedProduct></RelatedProducts></Game>";
        fs::write(&file, body).unwrap();
        let dir = directory(&path).unwrap();
        let owner = dir.metadata().unwrap().uid();
        let base = crate::core_content_files::base_metadata(&dir, owner, "AAA000000001").unwrap();
        assert_eq!(base["related"], json!(["BBB000000002"]));
        assert!(crate::core_content_files::base_metadata(&dir, owner, "CCC000000003").is_err());
        fs::write(file, body.replace("</Game>", "<RelatedProducts/></Game>")).unwrap();
        assert!(crate::core_content_files::base_metadata(&dir, owner, "AAA000000001").is_err());
    }
}
