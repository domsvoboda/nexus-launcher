//! Restore only the current player's last verified recent-title presentation.
use super::*;
use crate::images::warm_art_url;
use std::{path::Path, time::Duration};

const TTL:Duration=Duration::from_secs(24*60*60);
const MAX:usize=96*1024;

fn project(rows:&Value)->Vec<Value> {
    rows.as_array().into_iter().flatten().take(100).filter_map(|row| {
        let id=row["titleId"].as_str()?.parse::<u32>().ok().filter(|id|*id>0)?;
        let name=row["name"].as_str().filter(|s|!s.trim().is_empty()&&s.len()<=512&&!s.chars().any(char::is_control))?;
        let played=row["lastPlayed"].as_str().filter(|s|s.len()<=40&&chrono::DateTime::parse_from_rfc3339(s).is_ok())?;
        let image=row["imageUrl"].as_str().filter(|s|warm_art_url(s));
        Some(json!({"titleId":id.to_string(),"name":name,"lastPlayed":played,"imageUrl":image}))
    }).take(12).collect()
}

fn read(profile:&Path,kind:&str,scope:&str)->Option<Value> {
    let bytes=crate::surface_cache::read(profile,kind,scope,8,MAX,TTL)?;
    serde_json::from_slice(&bytes).ok()
}

fn write(profile:&Path,kind:&str,scope:&str,value:&Value) {
    if let Ok(bytes)=serde_json::to_vec(value) {
        if bytes.len()<=MAX {let _=crate::surface_cache::write(profile,kind,scope,8,&bytes);}
    }
}

impl Controller {
    pub(super) fn restore_warm_home(&mut self) {
        let Some(profile)=self.local_ui_profile.as_deref() else{return;};
        let Some(owner)=Self::home_history_owner(&self.snapshot) else{return;};
        let configured_market=SettingsVm::from_json(&self.snapshot).market;
        if self.home_history.is_none() {
            // Xbox's own history is scoped to the current player, not the
            // Microsoft Store market or the launcher's presentation locale.
            let key=json!([owner]).to_string();
            let legacy=json!([owner,configured_market]).to_string();
            if let Some(value)=read(profile,"recent",&key).or_else(||read(profile,"recent",&legacy)) {
                self.home_history=Some((owner.clone(), Json::from_value(&json!(project(&value["history"])))));
            }
        }
        let Some(effective_market)=self.ui_catalog_market() else{return;};
        let key=json!([owner,effective_market,self.lang.code()]).to_string();
        let Some(value)=read(profile,"recent-art",&key) else{return;};
        for entry in value.as_array().into_iter().flatten().take(12) {
            let Some(title_id)=entry["titleId"].as_u64().and_then(|id|u32::try_from(id).ok()).filter(|id|*id>0) else{continue;};
            let hero=entry["hero"].as_str().filter(|s|warm_art_url(s)&&crate::images::is_store_art(s)).map(str::to_owned);
            let product_id=entry["productId"].as_str().filter(|id|crate::core_entitlements::product_id(id)).map(str::to_owned);
            if hero.is_none() && product_id.is_none() {continue;}
            if !self.recent_art.iter().any(|art|art.market==configured_market&&art.title_id==title_id){
                if self.recent_art.len()>=24 {break;}
                // Older cached art has no identity; the existing Home lookup can resolve it.
                let attempts = u8::from(product_id.is_some());
                self.recent_art.push(RecentArtwork{title_id,market:configured_market.clone(),request:None,attempts,retry_at:None,hero,product_id});
            }
        }
    }

    pub(super) fn remember_warm_history(&self) {
        let Some(profile)=self.local_ui_profile.as_deref() else{return;};
        let Some((owner,history))=self.home_history.as_ref() else{return;};
        if Self::home_history_owner(&self.snapshot).as_ref()!=Some(owner){return;}
        let rows:Vec<_>=history.items("").iter().take(100).map(|row|json!({"titleId":row.text("titleId"),"name":row.text("name"),
             "lastPlayed":row.text("lastPlayed"),"imageUrl":row.text("imageUrl")})).collect();
        let key=json!([owner]).to_string();
        write(profile,"recent",&key,&json!({"history":project(&json!(rows))}));
    }

    pub(super) fn remember_warm_art(&self) {
        let (Some(profile),Some(market),Some(owner))=(self.local_ui_profile.as_deref(),self.ui_catalog_market(),Self::home_history_owner(&self.snapshot)) else{return;};
        let configured_market=SettingsVm::from_json(&self.snapshot).market;
        let key=json!([owner,market,self.lang.code()]).to_string();
        let art:Vec<_>=self.recent_art.iter().filter(|row|row.market==configured_market).filter_map(|row| {
            let hero=row.hero.as_deref().filter(|url|warm_art_url(url)&&crate::images::is_store_art(url));
            (hero.is_some() || row.product_id.is_some()).then(||json!({"titleId":row.title_id,"hero":hero,"productId":row.product_id}))
        }).take(12).collect();
        write(profile,"recent-art",&key,&json!(art));
    }
}
