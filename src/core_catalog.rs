//! Public Microsoft Store browsing and descriptions. Never an entitlement proof.
//! Mirrors the Electron catalog's endpoints, PC Game Pass order and paid-offer policy.
use crate::core_entitlements::{market_code, product_id};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io::{self, Read},
    time::{Duration, SystemTime},
};
pub(crate) const ARTWORK: &str = "catalog-artwork";
pub(crate) const ARTWORK_BATCH: usize = 24;
pub(crate) const METHODS: &[&str] = &[
    ARTWORK,
    "catalog-featured",
    "catalog-browse",
    "catalog-search",
    "catalog-recent-gamepass",
    "game-details",
];
fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Invalid Store request")
}
fn unavailable() -> io::Error {
    io::Error::other("Microsoft Store could not be loaded. Check your connection and retry.")
}
fn fetch(endpoint: &str, pairs: &[(&str, &str)]) -> io::Result<Value> {
    let mut url = url::Url::parse(endpoint).map_err(|_| bad())?;
    url.query_pairs_mut().extend_pairs(pairs.iter().copied());
    static AGENT:std::sync::OnceLock<ureq::Agent>=std::sync::OnceLock::new();
    let agent=AGENT.get_or_init(||ureq::Agent::config_builder()
        .https_only(true).max_redirects(0).timeout_global(Some(Duration::from_secs(12))).build().into());
    let response = agent
        .get(url.as_str())
        .header("Accept", "application/json")
        .call()
        .map_err(|_| unavailable())?;
    if response.status().as_u16() != 200 {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(4_000_001)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 4_000_000 {
        return Err(unavailable());
    }
    serde_json::from_slice(&bytes).map_err(|_| unavailable())
}
// Xbox history identifies a game by title ID, not by its localized title (the
// Store's text search can omit bases that are sold as part of an edition).
fn recent_title_art(catalog: &Value, id: &str) -> Value {
    let Some(rows) = catalog["Products"].as_array().filter(|rows| rows.len() <= 25) else {
        return Value::Null;
    };
    let mut matches = rows.iter().filter(|product| {
        product["ProductType"] == "Game"
            && product["ProductId"].as_str().is_some_and(product_id)
            && crate::core_library::xbox_title_id(product).as_deref() == Some(id)
    });
    let Some(game) = matches.next().filter(|_| matches.next().is_none()) else {
        return Value::Null;
    };
    let mut result = json!({"xboxTitleId":id,"productId":game["ProductId"]});
    let Some(images) = game["LocalizedProperties"][0]["Images"].as_array() else {
        return result;
    };
    for purpose in ["SuperHeroArt", "TitledHeroArt", "Hero", "Screenshot"] {
        let best = images.iter().take(200).filter_map(|image| {
            if image["ImagePurpose"] != purpose { return None; }
            let (w, h) = (image["Width"].as_u64()?, image["Height"].as_u64()?);
            if h == 0 || w.saturating_mul(2) < h.saturating_mul(3) { return None; }
            let raw = image["Uri"].as_str().filter(|url| url.len() <= 2048)?;
            let url = if raw.starts_with("//") { format!("https:{raw}") } else { raw.to_owned() };
            crate::images::is_store_art(&url).then_some((w.saturating_mul(h), url))
        }).max_by_key(|(pixels, _)| *pixels);
        if let Some((_, hero)) = best {
            result["heroUrl"] = hero.into();
            break;
        }
    }
    result
}

fn title_art_id(selector: &Value) -> Option<&str> {
    let object = selector.as_object().filter(|object| object.len() == 1)?;
    let id = object.get("xboxTitleId")?.as_str()?;
    (!id.is_empty() && id.len() <= 10 && !id.starts_with('0')
        && id.bytes().all(|part| part.is_ascii_digit()) && id.parse::<u32>().is_ok()).then_some(id)
}

// Use the same supported UI locale and ordered fallback as game details.
struct StoreLocale {
    languages: String,
}

impl StoreLocale {
    fn new(interface_language: Option<&str>) -> Self {
        let language = crate::i18n::resolve_core(interface_language);
        Self { languages: crate::core_library::detail_languages(&language) }
    }

    fn search_params<'a>(&'a self, market: &'a str) -> [(&'static str, &'a str); 2] {
        let primary = self.languages.split(',').next().unwrap_or_default();
        [("gl", market), ("hl", primary)]
    }

    fn lookup_params<'a>(&'a self, market: &'a str, id: &'a str) -> [(&'static str, &'a str); 5] {
        [("alternateId", "XboxTitleID"), ("value", id), ("market", market),
         ("languages", &self.languages), ("fieldsTemplate", "Details")]
    }
}

fn collection(name: &str, market: &str, page: u32, locale: &StoreLocale) -> io::Result<Value> {
    let [gl, hl] = locale.search_params(market);
    fetch(
        "https://apps.microsoft.com/api/Reco/GetComputedProductsList",
        &[
            ("listName", name),
            ("pgNo", &page.to_string()),
            ("noItems", "12"),
            ("filteredCategories", "AllProducts"),
            ("mediaType", "Games"),
            gl, hl,
            ("exp", "0"),
        ],
    )
}
fn rows(payload: &Value) -> io::Result<Vec<Value>> {
    let rows = payload["productsList"]
        .as_array()
        .filter(|a| a.len() <= 256)
        .ok_or_else(unavailable)?;
    Ok(rows.iter().filter(|r| r.is_object()).cloned().collect())
}
fn cursor(payload: &Value, page: u32) -> Option<u32> {
    (page < 40
        && payload["hasMorePages"] == true
        && payload["nextPageNumber"].as_u64() == Some((page + 1).into())
        && payload["productsList"]
            .as_array()
            .is_some_and(|a| !a.is_empty()))
    .then_some(page + 1)
}
fn excluded(search: &Value, card: &Value) -> bool {
    let offer = &card["publicOffer"];
    if search["isDemo"] == true || search["isTrial"] == true || offer["blocked"] == true {
        return true;
    }
    if offer["paidOrUnknown"] == true {
        return false;
    }
    let price = &search["priceInfo"];
    let values: Vec<_> = ["msrp", "listPrice", "price"]
        .iter()
        .filter_map(|k| price[*k].as_f64().filter(|n| n.is_finite() && *n >= 0.0))
        .collect();
    if values.iter().any(|n| *n > 0.0) {
        return false;
    }
    let malformed = ["msrp", "listPrice", "price"].iter().any(|k| {
        price
            .get(*k)
            .is_some_and(|v| v.as_f64().is_none_or(|n| !n.is_finite() || n < 0.0))
    });
    offer["free"] == true
        || price["isFree"] == true
        || (!malformed && !values.is_empty() && values.iter().all(|n| *n == 0.0))
}
fn text(value: &Value, limit: usize) -> Option<String> {
    let value = value.as_str()?.trim();
    if value.is_empty() || value.len() > limit {
        return None;
    }
    Some(value.to_owned())
}
fn normalized(search: &[Value], market: &str, featured: bool, locale: &StoreLocale) -> io::Result<Vec<Value>> {
    if search.len() > 120 {
        return Err(unavailable());
    }
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for row in search {
        if row["isGame"] == false {
            continue;
        }
        if let Some(id) = row["productId"]
            .as_str()
            .map(str::to_ascii_uppercase)
            .filter(|id| product_id(id) && seen.insert(id.clone()))
        {
            ids.push(id);
        }
    }
    let mut cards = Vec::new();
    for chunk in ids.chunks(60) {
        let ids: Vec<_> = chunk.iter().map(String::as_str).collect();
        cards.extend(crate::core_library::resolved_metadata_mode(&ids, market, &locale.languages, false)?);
    }
    if !ids.is_empty() && cards.is_empty() {
        return Err(unavailable());
    }
    let mut games = HashSet::new();
    if featured {
        let references: HashSet<_> = cards
            .iter()
            .flat_map(|card| card["bundleRefs"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if references.len() > 512 {
            return Err(unavailable());
        }
        let references: Vec<_> = references.iter().map(String::as_str).collect();
        for chunk in references.chunks(60) {
            for row in crate::core_library::catalog_metadata(chunk, market)? {
                if row["productType"] == "Game" {
                    if let Some(id) = row["productId"].as_str() {
                        games.insert(id.to_owned());
                    }
                }
            }
        }
    }
    let mut groups = HashSet::new();
    let mut result = Vec::new();
    for mut card in cards {
        let Some(source) = search.iter().find(|row| {
            row["productId"].as_str().is_some_and(|id| {
                card["productId"]
                    .as_str()
                    .is_some_and(|wanted| id.eq_ignore_ascii_case(wanted))
            })
        }) else {
            continue;
        };
        if excluded(source, &card) {
            continue;
        }
        if featured {
            if card["productType"] != "Game" && card["productType"] != "Bundle" {
                continue;
            }
            let references = card["bundleRefs"].as_array();
            if (card["productType"] != "Game" && references.is_none_or(Vec::is_empty))
                || references
                    .into_iter()
                    .flatten()
                    .any(|id| id.as_str().is_none_or(|id| !games.contains(id)))
            {
                continue;
            }
            let group = card["productGroupId"]
                .as_str()
                .or_else(|| card["productId"].as_str())
                .unwrap_or("")
                .to_owned();
            if !groups.insert(group) {
                continue;
            }
        } else if card["productType"] != "Game" {
            continue;
        }
        if let Some(price) = text(&source["priceInfo"]["displayPrice"], 128)
            .filter(|s| !s.eq_ignore_ascii_case("included"))
        {
            card["purchasePrice"] = price.into();
        }
        if let Some(included) = text(&source["plaintextPassName"], 128) {
            card["includedWith"] = included.into();
        } else if let Some(name) = source["skusSummary"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|sku| sku["includedWith"].as_array().into_iter().flatten())
            .find_map(|entry| text(&entry["name"], 128))
        {
            card["includedWith"] = name.into();
        }
        if let Some(rating) = source["averageRating"]
            .as_f64()
            .filter(|r| r.is_finite() && *r >= 0.0 && *r <= 5.0)
        {
            card["averageRating"] = rating.into();
        }
        if let Some(object) = card.as_object_mut() {
            object.remove("publicOffer");
        }
        result.push(card);
    }
    Ok(result)
}
fn result(query: &str, market: &str, mut products: Vec<Value>, cursor: Option<String>) -> Value {
    for card in &mut products {
        if let Some(row) = card.as_object_mut() {
            for key in ["publicOffer", "bundleRefs", "productGroupId", "productType"] {
                row.remove(key);
            }
        }
    }
    json!({"query":query,"market":market,"products":products,"hasMore":cursor.is_some(),"cursor":cursor,"fetchedAt":chrono::DateTime::<chrono::Utc>::from(SystemTime::now()).to_rfc3339(),"source":"Microsoft Store"})
}
fn featured(market: &str, locale: &StoreLocale) -> io::Result<Value> {
    let (trending,first_paid)=std::thread::scope(|scope| {
        let trending=scope.spawn(||collection("TopTrending",market,1,locale));
        let paid=collection("TopPaid",market,1,locale);
        (trending.join().unwrap_or_else(|_|Err(unavailable())),paid)
    });
    let mut first_paid=Some(first_paid);
    let mut all = Vec::new();
    let mut loaded = trending.is_ok();
    if let Ok(payload) = trending {
        all.extend(rows(&payload)?);
    }
    let mut next = Some(1);
    let mut pages = 0;
    while pages < 3 {
        let Some(page) = next else {
            break;
        };
        let Ok(payload) = first_paid.take().unwrap_or_else(||collection("TopPaid", market, page, locale)) else {
            break;
        };
        loaded = true;
        all.extend(rows(&payload)?);
        pages += 1;
        next = cursor(&payload, page);
    }
    if !loaded {
        return Err(unavailable());
    }
    let mut products = normalized(&all, market, true, locale)?;
    while products.len() < 3 && pages < 5 {
        let Some(page) = next else {
            break;
        };
        let Ok(payload) = collection("TopPaid", market, page, locale) else {
            break;
        };
        pages += 1;
        next = cursor(&payload, page);
        let extra = normalized(&rows(&payload)?, market, true, locale)?;
        for row in extra {
            if !products.iter().any(|p| {
                p["productId"] == row["productId"]
                    || (p["productGroupId"].as_str().is_some()
                        && p["productGroupId"] == row["productGroupId"])
            }) {
                products.push(row);
            }
        }
    }
    Ok(result(
        "Featured games",
        market,
        products,
        next.map(|p| format!("paid-{p}")),
    ))
}
pub(crate) fn detail_id(target: &Value, games: &Value) -> io::Result<String> {
    if let Some(object) = target.as_object() {
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "productId" | "scope"))
            || object
                .get("scope")
                .is_some_and(|scope| scope != "public-store")
        {
            return Err(bad());
        }
        return target["productId"]
            .as_str()
            .filter(|id| product_id(id))
            .map(str::to_owned)
            .ok_or_else(bad);
    }
    let id = target.as_str().filter(|s| s.len() <= 128).ok_or_else(bad)?;
    let game = games
        .as_array()
        .into_iter()
        .flatten()
        .find(|g| g["id"] == id)
        .ok_or_else(bad)?;
    ["productId", "storeProductId", "storeId"]
        .iter()
        .find_map(|key| {
            game[*key]
                .as_str()
                .filter(|s| product_id(s))
                .map(str::to_owned)
        })
        .ok_or_else(bad)
}
fn artwork(args: &[Value], market: &str,
    fetch: impl FnOnce(&[&str], &str) -> io::Result<Vec<Value>>) -> io::Result<Value> {
    let [ids] = args else { return Err(bad()); };
    let ids = ids.as_array().filter(|rows| (1..=ARTWORK_BATCH).contains(&rows.len())).ok_or_else(bad)?;
    let mut seen = HashSet::new();
    let ids = ids.iter().map(|id| id.as_str().filter(|s| product_id(s) && seen.insert(*s)).ok_or_else(bad))
        .collect::<io::Result<Vec<_>>>()?;
    let rows = fetch(&ids, market)?;
    let products: Vec<_> = rows.into_iter().filter_map(|row| {
        let id = row["productId"].as_str().filter(|id| seen.contains(id))?;
        let mut result = json!({"productId":id});
        for key in ["squareUrl", "posterUrl", "heroUrl"] {
            if let Some(url) = row[key].as_str().filter(|url| url.len() <= 2048 && crate::images::is_store_art(url)) {
                result[key] = url.into();
            }
        }
        Some(result)
    }).collect();
    Ok(json!({"products":products}))
}

pub(crate) fn request(
    method: &str,
    args: &[Value],
    market: &str,
    games: &Value,
    interface_language: Option<&str>,
) -> io::Result<Value> {
    if !market_code(market) {
        return Err(bad());
    }
    let locale = &StoreLocale::new(interface_language);
    match method {
        ARTWORK => artwork(args, market, |ids, market| {
            crate::core_library::catalog_metadata_with_languages(ids, market, &locale.languages, false)
        }),
        "game-details" => {
            let [target] = args else {
                return Err(bad());
            };
            let id = detail_id(target, games)?;
            let language = crate::i18n::resolve_core(interface_language);
            crate::core_library::detail_metadata(&id, market, &language)
        }
        "catalog-featured" => {
            if !args.is_empty() {
                return Err(bad());
            }
            featured(market, locale)
        }
        "catalog-browse" => {
            if args.len() > 1 {
                return Err(bad());
            }
            let page = match args.first() {
                None => 1,
                Some(v) => v
                    .as_str()
                    .and_then(|s| s.strip_prefix("paid-"))
                    .filter(|s| {
                        !s.is_empty() && s.len() <= 2 && s.bytes().all(|c| c.is_ascii_digit())
                    })
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|p| *p >= 1 && *p <= 40)
                    .ok_or_else(bad)?,
            };
            let payload = collection("TopPaid", market, page, locale)?;
            Ok(result(
                "Top paid games",
                market,
                normalized(&rows(&payload)?, market, false, locale)?,
                cursor(&payload, page).map(|p| format!("paid-{p}")),
            ))
        }
        "catalog-search" => {
            if let [selector] = args {
                if selector.is_object() {
                    let id = title_art_id(selector).ok_or_else(bad)?;
                    let catalog = fetch("https://displaycatalog.mp.microsoft.com/v7.0/products/lookup",
                        &locale.lookup_params(market, id))?;
                    return Ok(recent_title_art(&catalog, id));
                }
            }
            if !(1..=2).contains(&args.len()) {
                return Err(bad());
            }
            let query = args[0]
                .as_str()
                .map(str::trim)
                .filter(|s| {
                    (2..=100).contains(&s.chars().count()) && !s.chars().any(char::is_control)
                })
                .ok_or_else(bad)?;
            let cursor = args
                .get(1)
                .map(|v| {
                    v.as_str()
                        .filter(|s| {
                            !s.is_empty()
                                && s.len() <= 4096
                                && s.bytes()
                                    .all(|c| c.is_ascii_alphanumeric() || b"+/=_-".contains(&c))
                        })
                        .ok_or_else(bad)
                })
                .transpose()?;
            let mut pairs = vec![
                ("query", query),
                ("mediaType", "games"),
                ("age", "all"),
                ("price", "all"),
                ("category", "all"),
                ("subscription", "all"),
            ];
            pairs.extend(locale.search_params(market));
            if let Some(cursor) = cursor {
                pairs.push(("cursor", cursor));
            }
            let payload = fetch("https://apps.microsoft.com/api/products/search", &pairs)?;
            let next = if payload["hasMorePages"] == true {
                text(&payload["cursor"], 4096).filter(|s| {
                    s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"+/=_-".contains(&c))
                })
            } else {
                None
            };
            Ok(result(
                query,
                market,
                normalized(&rows(&payload)?, market, false, locale)?,
                next,
            ))
        }
        "catalog-recent-gamepass" => {
            if !args.is_empty() {
                return Err(bad());
            }
            let ids = crate::core_library::recent_ids(market)?;
            let ids: Vec<_> = ids.iter().map(String::as_str).collect();
            let mut products=Vec::new();
            for page in ids.chunks(60) {
                let cards = crate::core_library::resolved_metadata_mode(page, market, &locale.languages, false)?;
                products.extend(cards.into_iter().filter(|row| row["productType"] == "Game"));
            }
            if !ids.is_empty() && products.is_empty() {
                return Err(unavailable());
            }
            products.retain(|p| !excluded(&Value::Null, p));
            // This is the complete editorial collection, not a twelve-card preview.
            for product in &mut products {
                product["includedWith"] = "Game Pass".into();
                if let Some(p) = product.as_object_mut() {
                    p.remove("publicOffer");
                    // Details are read separately on click. Keep the full collection bounded.
                    p.remove("description");p.remove("screenshots");
                }
            }
            let mut value = result("Recently added in Game Pass", market, products, None);
            value["stale"] = false.into();
            Ok(value)
        }
        _ => Err(bad()),
    }
}

#[cfg(test)]
mod recent_art_tests {
    use super::*;

    #[test]
    fn catalog_search_and_lookup_use_ui_locale_and_keep_market_and_title_id() {
        for (ui, primary, languages) in [
            ("pl-PL", "pl-pl", "pl-pl,en-us,neutral"),
            ("en", "en-us", "en-us,neutral"),
            ("zz-ZZ", "en-us", "en-us,neutral"),
        ] {
            let locale = StoreLocale::new(Some(ui));
            let mut url = url::Url::parse("https://example.invalid/search").unwrap();
            url.query_pairs_mut().extend_pairs(locale.search_params("CZ")).append_pair("query", "Łódź & 東京");
            let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
            assert_eq!(query["gl"], "CZ");
            assert_eq!(query["hl"], primary);
            assert_eq!(query["query"], "Łódź & 東京");
            let lookup = locale.lookup_params("CZ", "123456");
            assert_eq!(lookup, [("alternateId", "XboxTitleID"), ("value", "123456"),
                ("market", "CZ"), ("languages", languages), ("fieldsTemplate", "Details")]);
        }
    }

    #[test]
    #[ignore = "uses the public Microsoft catalog and mutable published descriptions"]
    fn game_detail_localizes_library_and_store_with_english_fallback() {
        let gears = "C2KDNLT2H7DM";
        let games = json!([{"id":"local-gears","productId":gears}]);
        let library = json!("local-gears");
        let store = json!({"productId":gears,"scope":"public-store"});
        let detail = |target, language| request("game-details", &[target], "CZ", &games, Some(language)).unwrap();

        // Warm the cache in English, switch language and use both selectors.
        let en = detail(store.clone(), "en");
        let cs = detail(library, "cs");
        assert_eq!(cs["productId"], gears);
        assert!(en["description"].as_str().unwrap().contains("celebrated campaign"));
        assert!(cs["description"].as_str().unwrap().contains("kampaň"));
        assert_eq!(detail(store.clone(), "cs")["description"], cs["description"]);
        assert_eq!(detail(store, "en")["description"], en["description"]);
        assert_eq!(cs["installability"], en["installability"]);

        // DOOM Eternal PC does not currently have Czech catalog copy.
        let doom = json!({"productId":"9P74BRFBXXC6","scope":"public-store"});
        let fallback = detail(doom.clone(), "cs");
        assert!(fallback["description"].as_str().unwrap().contains("Doom Eternal")
            || fallback["description"].as_str().unwrap().contains("Hell’s armies"));
        assert_eq!(fallback["description"], detail(doom, "en")["description"]);
    }

    #[test]
    fn public_artwork_batch_projects_only_requested_ids_and_safe_images() {
        const A: &str = "9AAAAAAAAAAA";
        const B: &str = "9BBBBBBBBBBB";
        const C: &str = "9CCCCCCCCCCC";
        const URL: &str = "https://store-images.s-microsoft.com/image/fixture";
        let reply = artwork(&[json!([A,B])], "CZ", |ids, market| {
            assert_eq!(ids, &[A,B]); assert_eq!(market, "CZ");
            Ok(vec![json!({"productId":B,"posterUrl":URL,"heroUrl":"https://other.example/image","access":"owned"}),
                json!({"productId":C,"posterUrl":URL}), json!({"productId":A,"squareUrl":URL,"description":"not needed"})])
        }).unwrap();
        assert_eq!(reply, json!({"products":[{"productId":B,"posterUrl":URL},{"productId":A,"squareUrl":URL}]}));
        for invalid in [json!([]),json!([A,A]),json!([A,"bad"]),json!(vec![A; ARTWORK_BATCH+1])] {
            assert!(artwork(&[invalid], "CZ", |_,_| panic!("invalid art batch must not make requests")).is_err());
        }
    }

    const SNIPER_TITLE: &str = "1864659895";
    const SNIPER_HERO: &str = "//store-images.s-microsoft.com/image/apps.39546.14403486953530579.6bfc3ab0-0fcb-4aba-afa5-8c49b9b8755d.35198801-8741-4302-8e1a-422d0a71aec2";

    #[test]
    fn recent_art_exact_xbox_title_resolves_unlisted_base_and_ranks_landscape() {
        // Text search surfaces the Deluxe offer; the XboxTitleID endpoint also
        // returns the exact base game even when it is not a standalone offer.
        let deluxe = json!({"ProductId":"9P8WWN640564","ProductType":"Game",
            "LocalizedProperties":[{"ProductTitle":"Sniper Ghost Warrior Contracts 2 Deluxe Arsenal Edition"}]});
        let deluxe_only = json!({"Products":[deluxe.clone()]});
        assert_eq!(recent_title_art(&deluxe_only, SNIPER_TITLE), Value::Null);
        let base = json!({"ProductId":"9NV8BWGH15GN","ProductType":"Game",
            "AlternateIds":[{"IdType":"XboxTitleId","Value":SNIPER_TITLE}],
            "LocalizedProperties":[{"ProductTitle":"Sniper Ghost Warrior Contracts 2","Images":[
                {"ImagePurpose":"TitledHeroArt","Width":1440,"Height":2160,"Uri":"//store-images.s-microsoft.com/portrait"},
                {"ImagePurpose":"TitledHeroArt","Width":3840,"Height":2160,"Uri":"https://example.invalid/wide"},
                {"ImagePurpose":"TitledHeroArt","Width":640,"Height":360,"Uri":"//store-images.s-microsoft.com/small"},
                {"ImagePurpose":"TitledHeroArt","Width":1920,"Height":1080,"Uri":SNIPER_HERO},
                {"ImagePurpose":"SuperHeroArt","Width":3840,"Height":2160,"Uri":"//store-images.s-microsoft.com/untitled"}
            ]}]});
        let catalog = json!({"Products":[deluxe,base.clone()]});
        // The untitled 4K key art wins over the titled 1080p banner.
        assert_eq!(recent_title_art(&catalog, SNIPER_TITLE), json!({"xboxTitleId":SNIPER_TITLE,"productId":"9NV8BWGH15GN","heroUrl":"https://store-images.s-microsoft.com/untitled"}));
        let mut titled_only = base.clone();
        titled_only["LocalizedProperties"][0]["Images"].as_array_mut().unwrap().retain(|image| image["ImagePurpose"] != "SuperHeroArt");
        let titled_catalog = json!({"Products":[deluxe, titled_only]});
        assert_eq!(recent_title_art(&titled_catalog, SNIPER_TITLE), json!({"xboxTitleId":SNIPER_TITLE,"productId":"9NV8BWGH15GN","heroUrl":format!("https:{SNIPER_HERO}")}));
        assert_eq!(recent_title_art(&catalog, "42"), Value::Null);

        let mut no_art = base.clone();
        no_art["LocalizedProperties"] = Value::Null;
        assert_eq!(recent_title_art(&json!({"Products":[no_art]}), SNIPER_TITLE),
            json!({"xboxTitleId":SNIPER_TITLE,"productId":"9NV8BWGH15GN"}));
        let mut different = base.clone();
        different["ProductId"] = "AAA000000001".into();
        assert_eq!(recent_title_art(&json!({"Products":[base,different]}), SNIPER_TITLE), Value::Null);
    }

    #[test]
    fn recent_art_selector_accepts_only_one_canonical_xbox_title_id() {
        for value in ["", "0", "01", "42/1", "+42", "4294967296", "12345678901"] {
            assert!(title_art_id(&json!({"xboxTitleId":value})).is_none());
        }
        for value in [json!({"xboxTitleId":42}), json!({"xboxTitleId":"42","market":"US"}), json!({"notXboxTitleId":"42"})] {
            assert_eq!(request("catalog-search", &[value], "US", &Value::Null, None).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
        assert_eq!(title_art_id(&json!({"xboxTitleId":SNIPER_TITLE})), Some(SNIPER_TITLE));
    }
}
