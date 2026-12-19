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
    pub(super) fn restore_home_feeds(&mut self) {
        let (Some(profile),Some(market))=(self.local_ui_profile.as_deref(),self.ui_catalog_market()) else{return;};
        let load=|method| {
            let bytes=crate::surface_cache::read(profile,method,&market,8,FEED_CAP,FEED_TTL)?;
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
            if bytes.len()<=FEED_CAP {let _=crate::surface_cache::write(profile,FEEDS[index],market,8,&bytes);}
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
