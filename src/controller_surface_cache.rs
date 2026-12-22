//! Last confirmed UI data, never proof of ownership or launch readiness.
use super::*;
use std::time::Duration;

const TTL: Duration = Duration::from_secs(24 * 60 * 60);
// Public promotional shelves are safe to keep a little longer than account
// data. They are always refreshed on the next home visit, so this TTL only
// decides whether a cold start shows the last shelf or a spinner.
const FEED_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const FEED_CAP: usize = 512 * 1024;
const FEEDS: [&str; 2] = ["catalog-featured", "catalog-recent-gamepass"];
const ACHIEVEMENTS_CAP: usize = 1024 * 1024;
const ACHIEVEMENTS_SLOTS: u8 = 32;

fn public_page(value:&Value,market:&str)->Option<Value> {
    if value["market"]!=market {return None;}
    let rows=value["products"].as_array()?;
    if rows.is_empty() || rows.len()>1000 {return None;}
    let mut cards=Vec::with_capacity(rows.len());
    for row in rows {
        let id=row["productId"].as_str().filter(|id|crate::core_entitlements::product_id(id))?;
        let title=row["title"].as_str().filter(|s|!s.trim().is_empty()&&s.len()<=512&&!s.chars().any(char::is_control))?;
        let mut card=json!({"productId":id,"title":title});
        // Display-only projection. Action-relevant Store fields (installability,
        // installProductId, packageFormat, supportNote, price) are never
        // restored from disk; the live feed must supply them before an install
        // control can act on a card.
        for key in ["publisher","imageUrl","squareUrl","posterUrl","heroUrl","coverUrl","includedWith","releaseDate"] {
            if let Some(s)=row[key].as_str().filter(|s|s.len()<=2048&&!s.chars().any(char::is_control)) {
                if !key.ends_with("Url") || crate::images::warm_art_url(s) {card[key]=s.into();}
            }
        }
        cards.push(card);
    }
    let cursor=value["cursor"].as_str().filter(|s|s.strip_prefix("paid-").is_some_and(|n|n.parse::<u8>().is_ok_and(|x|(1..=40).contains(&x))));
    Some(json!({"market":market,"products":cards,"cursor":cursor,"hasMore":cursor.is_some(),"source":"Microsoft Store"}))
}

fn activity(value:&Value)->Option<Value> {
    if value["status"]!="available" {return None;}
    let minutes=value["minutesPlayed"].as_f64().filter(|n|n.is_finite()&&(0.0..=1_000_000_000.0).contains(n));
    let date=value["lastPlayed"].as_str().filter(|d|d.len()<=40&&chrono::DateTime::parse_from_rfc3339(d).is_ok());
    if minutes.is_none()&&date.is_none(){return None;}
    Some(json!({"status":"available","minutesPlayed":minutes,"lastPlayed":date,"partial":value["partial"]==true}))
}

fn achievements(value:&Value)->Option<Value> {
    if value["status"]!="available" {return None;}
    let partial=value["partial"].as_bool()?;
    let items=value["items"].as_array().filter(|items|items.len()<=500)?;
    for item in items {
        item["id"].as_str().filter(|id|!id.is_empty()&&id.len()<=180)?;
        item["name"].as_str().filter(|name|!name.trim().is_empty()&&name.len()<=256)?;
        item["state"].as_str().filter(|state|matches!(*state,"unlocked"|"in-progress"|"locked"))?;
        if item["gamerscore"].as_u64().is_some_and(|score|score>10_000) {return None;}
        if item["progress"].as_f64().is_some_and(|progress|!progress.is_finite()||!(0.0..=100.0).contains(&progress)) {return None;}
    }
    Some(json!({"status":"available","items":items,"partial":partial}))
}

impl Controller {
    pub(super) fn restore_activity(&self,key:&ActivityKey)->Option<Json> {
        let profile=self.local_ui_profile.as_deref()?;
        let bytes=crate::surface_cache::read(profile,"activity",&key.disk_key(),64,1024,TTL)?;
        let mut cached=activity(&serde_json::from_slice(&bytes).ok()?)?;
        cached["cached"]=true.into();
        Some(Json::from_value(&cached))
    }
    pub(super) fn remember_activity(&self,key:&ActivityKey,result:&Value) {
        let Some(profile)=self.local_ui_profile.as_deref() else{return;};
        // An authoritative empty response replaces a prior stale record. An
        // IPC/network failure never reaches this writer.
        let payload=activity(result).unwrap_or(Value::Null);
        if let Ok(bytes)=serde_json::to_vec(&payload) {let _=crate::surface_cache::write(profile,"activity",&key.disk_key(),64,&bytes);}
    }
    /// Last confirmed achievement list for exactly this account and title.
    /// The returned value is always marked `cached`; the live request is still
    /// sent and replaces it. This is presentation data only, never a claim
    /// that the account currently owns the title.
    pub(super) fn restore_achievements(&self,key:&AchievementsKey)->Option<Json> {
        let profile=self.local_ui_profile.as_deref()?;
        let bytes=crate::surface_cache::read(profile,"achievements",&key.disk_key(),ACHIEVEMENTS_SLOTS,ACHIEVEMENTS_CAP,TTL)?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        if value["locale"] != key.locale { return None; }
        let mut cached=achievements(&value)?;
        cached["cached"]=true.into();
        Some(Json::from_value(&cached))
    }
    pub(super) fn remember_achievements(&self,key:&AchievementsKey,result:&Value) {
        let Some(profile)=self.local_ui_profile.as_deref() else{return;};
        if result["locale"] != key.locale { return; }
        let Some(mut payload)=achievements(result) else{return;};
        payload["locale"] = key.locale.clone().into();
        if let Ok(bytes)=serde_json::to_vec(&payload) {
            if bytes.len()<=ACHIEVEMENTS_CAP {
                let _=crate::surface_cache::write(profile,"achievements",&key.disk_key(),ACHIEVEMENTS_SLOTS,&bytes);
            }
        }
    }
    /// An authoritative non-available reply (for example a delisted title or a
    /// revoked Xbox identity) must replace the prior list on the next open.
    pub(super) fn forget_achievements(&self,key:&AchievementsKey) {
        let Some(profile)=self.local_ui_profile.as_deref() else{return;};
        let _=crate::surface_cache::write(profile,"achievements",&key.disk_key(),ACHIEVEMENTS_SLOTS,b"null");
    }
    pub(super) fn ui_catalog_market(&self)->Option<String> {
        let market=SettingsVm::from_json(&self.snapshot).market;
        if crate::core_entitlements::market_code(&market) {Some(market)} else {crate::wire::host_catalog_market()}
    }
    pub(super) fn invalidate_catalog_scope(&mut self) {
        // Leave Core's wire bookkeeping in place, but retire every presentation
        // owner. A later switch back to the same locale must not revive it.
        self.store_search_request = None;
        self.store_browse_request = None;
        // Home artwork replies only update entries carrying their request ID.
        self.home_art.clear();
        self.home_art_retry_at = None;
        self.recent_art.clear();
        self.global_suggestions = None;
        self.global_suggest_request = None;
        self.global_suggest_after = (self.search_open && self.search.trim().chars().count() >= 2)
            .then(std::time::Instant::now);
        self.home_feed_requests = [None, None];
        self.home_feed_next = [None, None];
        self.store = StoreState {
            generation: self.store.generation,
            selected: self.store.selected.take(),
            search_query: self.store.search_query.clone(),
            ..StoreState::default()
        };
        self.gamepass = GamepassState::default();
        self.restore_home_feeds();
        self.restore_warm_home();
        let rebind_metadata = self.detail.open && (self.detail.xbox_auto_read
            || self.detail.metadata.is_some() || self.detail.metadata_request.is_some()
            || self.detail.metadata_retry_at.is_some());
        self.detail.metadata = None;
        self.detail.metadata_request = None;
        self.detail.metadata_loading = rebind_metadata;
        self.detail.metadata_retry_at = rebind_metadata.then(std::time::Instant::now);
        self.detail.metadata_retry_count = 0;
    }

    fn feed_key(&self, market: &str) -> String {
        format!("{market}:{}", self.lang.code())
    }

    pub(super) fn restore_home_feeds(&mut self) {
        let (Some(profile),Some(market))=(self.local_ui_profile.as_deref(),self.ui_catalog_market()) else{return;};
        let load=|method| {
            let bytes=crate::surface_cache::read(profile,method,&self.feed_key(&market),8,FEED_CAP,FEED_TTL)?;
            public_page(&serde_json::from_slice(&bytes).ok()?,&market).map(|v|Json::from_value(&v))
        };
        let featured=load(FEEDS[0]);let pass=load(FEEDS[1]);
        if let Some(page)=featured {self.seed_featured(page);}
        if let Some(page)=pass {self.gamepass.shelf=Some(page);self.gamepass.phase=GamepassPhase::Rows;}
    }
    pub(super) fn remember_home_feed(&self,index:usize,market:&str,result:&Value) {
        let Some(profile)=self.local_ui_profile.as_deref() else{return;};
        let payload=match public_page(result,market) {
            Some(v)=>v,
            None if result["products"].as_array().is_some_and(Vec::is_empty)=>Value::Null,
            None=>return,
        };
        if let Ok(bytes)=serde_json::to_vec(&payload) {
            if bytes.len()<=FEED_CAP {let _=crate::surface_cache::write(profile,FEEDS[index],&self.feed_key(market),8,&bytes);}
        }
    }
}

impl ActivityKey {
    fn disk_key(&self)->String {
        // This is authenticated presentation scope only. The key is hashed by
        // surface_cache; neither identity nor local paths are stored in records.
        format!("{:?}",(&self.owner,&self.market,&self.target,self.installed.as_ref().map(|fields|&fields[..5])))
    }
}

impl AchievementsKey {
    fn disk_key(&self)->String {
        // Account-bound presentation scope. surface_cache hashes the record
        // name, so neither the player identity nor local paths are stored.
        format!("{:?}",(&self.owner,&self.market,&self.title,&self.locale))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_scene() -> App {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        use std::rc::Rc;

        struct TestPlatform(Rc<MinimalSoftwareWindow>);
        impl slint::platform::Platform for TestPlatform {
            fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(TestPlatform(window))).unwrap();
        App::new().unwrap()
    }

    fn reply(c: &mut Controller, ui: &App, wire: &Wire, id: &str, result: Option<Value>) {
        assert!(wire.complete_request(id));
        match result {
            Some(result) => c.response(ui, wire, id, true, &result, None),
            None => c.response(ui, wire, id, false, &Value::Null,
                Some(&json!({"code":"CATALOG_BUSY","message":"The Store is finishing other requests. Retry shortly."}))),
        }
        assert!(!c.pending.contains_key(id) && !c.pending_labels.contains_key(id));
    }

    fn item(id:&str,state:&str)->Value {
        json!({"id":id,"name":"Achievement","description":"Do it","state":state,
            "secret":false,"revoked":false,"gamerscore":5,"progress":null,"unlockedAt":null})
    }

    #[test]
    fn only_available_well_formed_achievement_lists_are_restorable() {
        assert!(achievements(&json!({"status":"available","items":[item("a","unlocked")],"partial":false})).is_some());
        assert!(achievements(&json!({"status":"available","items":[],"partial":true})).is_some());
        for bad in [
            json!({"status":"error"}),
            json!({"status":"signed-out"}),
            json!({"status":"available","items":[item("a","unlocked")]}),
            json!({"status":"available","items":[{"id":"","name":"A","state":"unlocked"}],"partial":false}),
            json!({"status":"available","items":[{"id":"a","name":"A","state":"unknown"}],"partial":false}),
            json!({"status":"available","items":[{"id":"a","name":"A","state":"unlocked","gamerscore":10001}],"partial":false}),
            json!({"status":"available","items":[{"id":"a","name":"A","state":"unlocked","progress":101.0}],"partial":false}),
        ] {
            assert!(achievements(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn catalog_feed_disk_cache_separates_languages() {
        let (_temp, profile) = crate::surface_cache::test_profile();
        let mut c = Controller::new(Lang::new("en"));
        c.set_notification_store(&profile);
        c.snapshot = Json::from_value(&json!({"settings":{"market":"CZ"}}));
        c.remember_home_feed(0, "CZ", &json!({"market":"CZ",
            "products":[{"productId":"AAA000000001","title":"English fixture"}]}));
        c.lang = Lang::new("pl-PL");
        c.restore_home_feeds();
        assert!(c.store.featured.is_none());
        c.lang = Lang::new("en");
        c.restore_home_feeds();
        assert_eq!(c.store.featured.unwrap().items("products")[0].text("title"), Some("English fixture"));
    }

    #[test]
    fn home_art_ignores_late_replies_after_language_change() {
        let ui = test_scene();
        let product = "AAA000000001";
        let snapshot = |lang: &str| json!({
            "settings": {"interfaceLanguage": lang, "market": "CZ"},
            "games": [{"id": "fixture", "storeId": product, "title": "Fixture"}]
        });

        for method in [crate::core_catalog::ARTWORK, "game-details"] {
            let (wire, _frames) = Wire::capturing_for_tests();
            let mut c = Controller::new(Lang::new("en"));
            c.implemented = vec![method.into()];
            c.apply_snapshot(&ui, &snapshot("en"));
            c.refresh_home_art(&ui, &wire);
            let old = c.home_art[0].request.clone().unwrap();
            assert_eq!(c.pending[&old], method);
            c.home_art[0].details = Some(Json::from_value(&json!({"heroUrl": "cached-en"})));
            c.home_art_retry_at = Some(std::time::Instant::now() + Duration::from_secs(60));
            c.apply_snapshot(&ui, &snapshot("en"));
            assert_eq!(c.cached_product_art(product, true), Some("cached-en"));

            c.apply_snapshot(&ui, &snapshot("pl-PL"));
            assert_eq!(c.lang.code(), "pl-PL");
            assert!(c.home_art.is_empty() && c.home_art_retry_at.is_none());
            c.refresh_home_art(&ui, &wire);
            let current = c.home_art[0].request.clone().unwrap();
            assert_ne!(old, current);

            let result = |hero: &str| {
                let row = json!({"productId": product, "heroUrl": hero});
                if method == crate::core_catalog::ARTWORK {
                    json!({"products": [row]})
                } else {
                    row
                }
            };
            reply(&mut c, &ui, &wire, &old, Some(result("late-en")));
            assert_eq!(c.cached_product_art(product, true), None);
            assert_eq!(c.home_art[0].request.as_ref(), Some(&current));
            reply(&mut c, &ui, &wire, &current, Some(result("fresh-pl")));
            assert_eq!(c.cached_product_art(product, true), Some("fresh-pl"));
        }
    }

    #[test]
    fn catalog_scope_restarts_query_and_never_adopts_old_pages_or_errors() {
        let ui = test_scene();
        let (wire, frames) = Wire::capturing_for_tests();
        let mut c = Controller::new(Lang::new("en"));
        c.page = "store".into();
        c.implemented = vec!["catalog-search".into(), "catalog-browse".into(), "catalog-featured".into()];
        let snapshot = |lang, market| json!({"settings":{"interfaceLanguage":lang,"market":market,"firstRunCompleted":true}});
        let request = |method, args: Value| {
            let frame: Value = serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
            assert_eq!(frame["method"], method);
            assert_eq!(frame["args"], args);
            frame["id"].as_str().unwrap().to_owned()
        };
        let page = |id, cursor: &str| json!({"products":[{"productId":id}],"hasMore":true,"cursor":cursor});
        c.apply_snapshot(&ui, &snapshot("en", "CZ"));
        c.store_search(&ui, &wire, "Łódź");
        let first = request("catalog-search", json!(["Łódź"]));
        reply(&mut c, &ui, &wire, &first, Some(page("AAA000000001", "cursor-en")));
        c.store_load_more(&ui, &wire);
        let old_page = request("catalog-search", json!(["Łódź", "cursor-en"]));
        c.store_load_browse(&ui, &wire);
        let old_browse = request("catalog-browse", json!([]));

        c.apply_snapshot(&ui, &snapshot("pl-PL", "CZ"));
        c.initial(&ui, &wire);
        let stale_error = request("catalog-search", json!(["Łódź"]));
        assert!(frames.try_recv().is_err(), "visible search must not restart hidden featured reads");
        c.apply_snapshot(&ui, &snapshot("en", "CZ"));
        c.initial(&ui, &wire);
        let current = request("catalog-search", json!(["Łódź"]));
        // A featured response can also have been started before submitting a
        // query. It may seed the landing, but must not start another read here.
        c.store_load_featured(&ui, &wire, false);
        let featured = request("catalog-featured", json!([]));
        reply(&mut c, &ui, &wire, &featured, Some(json!({"market":"CZ","products":[],"hasMore":true,"cursor":"paid-2"})));
        assert!(frames.try_recv().is_err(), "featured may not start hidden browse under a search");
        c.store_load_browse(&ui, &wire);
        let current_browse = request("catalog-browse", json!(["paid-2"]));
        reply(&mut c, &ui, &wire, &old_page, Some(page("AAA000000002", "stale-cursor")));
        reply(&mut c, &ui, &wire, &stale_error, None);
        reply(&mut c, &ui, &wire, &old_browse, None);
        assert!(c.store.searching && c.store.search_error.is_none() && c.store.search.is_none());
        assert!(c.store.browse_loading && c.store.browse_error.is_none());
        reply(&mut c, &ui, &wire, &current, Some(page("AAA000000004", "fresh-cursor")));
        c.store_load_more(&ui, &wire);
        let more = request("catalog-search", json!(["Łódź", "fresh-cursor"]));
        reply(&mut c, &ui, &wire, &more, Some(page("AAA000000005", "next")));
        assert!(c.store.browse_loading, "search pagination must complete before the browse reply");
        reply(&mut c, &ui, &wire, &current_browse, Some(page("AAA000000003", "paid-3")));
        let rows = c.store.search.as_ref().unwrap().items("products");
        assert_eq!(rows.iter().filter_map(|row| row.text("productId")).collect::<Vec<_>>(), ["AAA000000004", "AAA000000005"]);
        c.apply_snapshot(&ui, &snapshot("en", "PL"));
        c.initial(&ui, &wire);
        let current = request("catalog-search", json!(["Łódź"]));
        reply(&mut c, &ui, &wire, &current, None);
        assert!(!c.store.searching && c.store.search_error.is_some());
    }

    #[test]
    fn locale_switch_restarts_visible_gamepass_and_suggestions() {
        let ui = test_scene();
        let (wire, frames) = Wire::capturing_for_tests();
        let mut c = Controller::new(Lang::new("en"));
        c.page = "store".into();
        c.recent_collection_open = true;
        c.implemented = vec!["catalog-recent-gamepass".into(), "catalog-search".into()];
        let state = |lang| json!({"settings":{"interfaceLanguage":lang,"market":"CZ","firstRunCompleted":true}});
        let request = |method, args: Value| {
            let frame: Value = serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
            assert_eq!(frame["method"], method);
            assert_eq!(frame["args"], args);
            frame["id"].as_str().unwrap().to_owned()
        };
        c.apply_snapshot(&ui, &state("en"));
        c.search_open = true;
        c.search = "game".into();
        c.global_suggest_after = Some(std::time::Instant::now());
        c.initial(&ui, &wire);
        let en_collection = request("catalog-recent-gamepass", json!([]));
        c.advance_global_search(&ui, &wire);
        let en_suggestions = request("catalog-search", json!(["game"]));
        c.apply_snapshot(&ui, &state("pl-PL"));
        c.initial(&ui, &wire);
        let pl_collection = request("catalog-recent-gamepass", json!([]));
        c.advance_global_search(&ui, &wire);
        let pl_suggestions = request("catalog-search", json!(["game"]));
        reply(&mut c, &ui, &wire, &en_collection, None);
        reply(&mut c, &ui, &wire, &en_suggestions, Some(json!({"products":[]})));
        assert_eq!(c.gamepass.phase, GamepassPhase::Loading);
        assert!(c.global_suggestions.is_none() && c.global_suggestions_loading());
        let fresh = json!({"market":"CZ","products":[{"productId":"AAA000000001","title":"Polski"}]});
        reply(&mut c, &ui, &wire, &pl_collection, Some(fresh.clone()));
        reply(&mut c, &ui, &wire, &pl_suggestions, Some(fresh));
        assert_eq!(c.gamepass.phase, GamepassPhase::Rows);
        assert_eq!(c.gamepass.shelf.unwrap().items("products")[0].text("title"), Some("Polski"));
        assert_eq!(c.global_suggestions.unwrap().items("products")[0].text("title"), Some("Polski"));
    }

    #[test]
    fn warm_history_survives_language_switch_without_adopting_old_artwork() {
        let ui = test_scene();
        let (_temp, profile) = crate::surface_cache::test_profile();
        let mut c = Controller::new(Lang::new("en"));
        c.set_notification_store(&profile);
        let state = |lang, market| json!({"settings":{"interfaceLanguage":lang,"market":market,"firstRunCompleted":true},
            "auth":{"stored":true,"username":"fixture-store","player":"fixture-player"}});
        c.apply_snapshot(&ui, &state("en", "CZ"));
        let owner = Controller::home_history_owner(&c.snapshot).unwrap();
        c.home_history = Some((owner, Json::from_value(&json!([
            {"titleId":"123","name":"Xbox fixture","lastPlayed":"2026-11-23T10:00:00Z"}
        ]))));
        c.remember_warm_history();
        c.recent_art.push(RecentArtwork { title_id: 123, market: "CZ".into(), request: None,
            attempts: 1, retry_at: None, hero: None, product_id: Some("AAA000000001".into()) });
        c.remember_warm_art();

        let mut restart = Controller::new(Lang::new("en"));
        restart.set_notification_store(&profile);
        restart.apply_snapshot(&ui, &state("pl-PL", "CZ"));
        assert_eq!(restart.lang.code(), "pl-PL");
        assert_eq!(restart.home_history.as_ref().unwrap().1.items("")[0].text("name"), Some("Xbox fixture"));
        assert!(restart.recent_art.is_empty());
        restart.apply_snapshot(&ui, &state("en", "CZ"));
        assert_eq!(restart.recent_art[0].product_id.as_deref(), Some("AAA000000001"));
        restart.apply_snapshot(&ui, &state("en", "PL"));
        assert!(restart.home_history.is_some() && restart.recent_art.is_empty());
        restart.apply_snapshot(&ui, &state("en", "CZ"));
        let (wire, _frames) = Wire::capturing_for_tests();
        let late = restart.send(&ui, &wire, "catalog-search", vec![json!({"xboxTitleId":"123"})], "recent-art").unwrap();
        restart.recent_art[0].request = Some(late.clone());
        let mut other = state("en", "CZ");
        other["auth"]["player"] = "other-fixture-player".into();
        restart.apply_snapshot(&ui, &other);
        reply(&mut restart, &ui, &wire, &late, Some(json!({"xboxTitleId":"123","productId":"AAA000000001"})));
        assert!(restart.home_history.is_none() && restart.recent_art.is_empty());
    }

    #[test]
    fn detail_locale_rebinds_metadata_only_and_retires_stale_failure() {
        let ui = test_scene();
        let (wire, frames) = Wire::capturing_for_tests();
        let mut c = Controller::new(Lang::new("en"));
        c.page = "library".into();
        c.implemented = vec!["game-details".into()];
        let product = "AAA000000001";
        let state = |lang| json!({"settings":{"interfaceLanguage":lang,"market":"CZ","firstRunCompleted":true},
            "games":[{"id":"fixture","storeId":product,"title":"Installed fixture"}]});
        let request = || {
            let frame: Value = serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
            assert_eq!(frame["method"], "game-details");
            assert_eq!(frame["args"], json!(["fixture"]));
            frame["id"].as_str().unwrap().to_owned()
        };
        c.apply_snapshot(&ui, &state("en"));
        assert!(c.set_game_detail("fixture", false));
        c.apply_snapshot(&ui, &state("pl-PL"));
        c.frame(&ui, &wire);
        assert!(frames.try_recv().is_err(), "local shortcut detail must not start a metadata read");

        c.open_game_detail(&ui, &wire, "fixture");
        let old = request();
        c.detail.activity = Some(Json::from_value(&json!({"fixture":true})));
        c.apply_snapshot(&ui, &state("en"));
        c.frame(&ui, &wire);
        let current = request();
        reply(&mut c, &ui, &wire, &old, None);
        assert_eq!(c.detail.metadata_request.as_deref(), Some(current.as_str()));
        assert!(c.detail.metadata_loading && c.detail.metadata_retry_at.is_none());
        reply(&mut c, &ui, &wire, &current, Some(json!({"productId":product,"description":"New description"})));
        assert_eq!(c.detail.metadata.as_ref().unwrap().text("description"), Some("New description"));
        assert!(c.detail.activity.is_some() && frames.try_recv().is_err());
    }

    #[test]
    fn achievement_cache_key_separates_accounts_markets_targets_and_locales() {
        let key=||AchievementsKey{owner:"player".into(),market:"CZ".into(),title:"product".into(),locale:"cs-CZ".into()};
        let mut other=key();other.owner="other".into();
        assert_ne!(key().disk_key(),other.disk_key());
        let mut other=key();other.market="US".into();
        assert_ne!(key().disk_key(),other.disk_key());
        let mut other=key();other.title="product2".into();
        assert_ne!(key().disk_key(),other.disk_key());
        let mut other=key();other.locale="pl-PL".into();
        assert_ne!(key().disk_key(),other.disk_key());
        assert_eq!(key().disk_key(),key().disk_key());
    }

    #[test]
    fn achievement_disk_cache_rejects_existing_records_without_locale() {
        let (_temp, profile) = crate::surface_cache::test_profile();
        let mut controller = Controller::new(crate::i18n::Lang::new("pl-PL"));
        controller.set_notification_store(&profile);
        let key = AchievementsKey {
            owner: "player".into(), market: "PL".into(), title: "product".into(), locale: "pl-PL".into(),
        };
        let unmarked = json!({"status":"available","partial":false,"items":[item("a","unlocked")]});
        crate::surface_cache::write(&profile, "achievements", &key.disk_key(),
            ACHIEVEMENTS_SLOTS, &serde_json::to_vec(&unmarked).unwrap()).unwrap();
        assert!(controller.restore_achievements(&key).is_none());
    }

    #[test]
    fn public_feed_cache_keeps_art_but_no_install_or_price_fields() {
        let feed = json!({"market":"CZ","products":[{
            "productId":"AAA000000001","title":"Public title","publisher":"Fixture",
            "installability":"supported","installProductId":"AAA000000002",
            "packageFormat":"MSIXVC","supportNote":"Live only","price":"1 Kč"
        }]});
        let cached = public_page(&feed,"CZ").unwrap();
        assert_eq!(cached["products"][0], json!({"productId":"AAA000000001","title":"Public title","publisher":"Fixture"}));
        assert!(public_page(&feed,"US").is_none());
    }
}
