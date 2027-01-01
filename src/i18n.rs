//! The catalogs in `locales/` are embedded at build time. Missing translations
//! fall back to the English catalog.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde_json::Value;

/// `include_str!` of a catalog copied into the build output by `build.rs`.
macro_rules! catalog {
    ($language:literal) => {
        include_str!(concat!(env!("OUT_DIR"), "/loc/", $language, ".json"))
    };
}

pub const LANGUAGES: &[(&str, &str)] = &[
    ("cs", catalog!("cs")),
    ("de", catalog!("de")),
    ("en", catalog!("en")),
    ("es", catalog!("es")),
    ("fi", catalog!("fi")),
    ("fr", catalog!("fr")),
    ("it", catalog!("it")),
    ("ja", catalog!("ja")),
    ("nl", catalog!("nl")),
    ("pl-PL", catalog!("pl-PL")),
    ("pt-BR", catalog!("pt-BR")),
    ("ru", catalog!("ru")),
    ("sv", catalog!("sv")),
    ("uk", catalog!("uk")),
    ("zh-CN", catalog!("zh-CN")),
    ("zh-Hant", catalog!("zh-Hant")),
];

pub struct Catalogs {
    by_language: BTreeMap<String, BTreeMap<String, String>>,
    /// Reverse index of catalog *values* for `message` translation: launcher-
    /// owned English strings arriving over IPC are localized by exact match or
    /// template match against the English catalog, never game/chat text.
    messages: MessageIndex,
}

struct MessageIndex {
    exact: BTreeMap<String, String>,
    templates: Vec<(String, Vec<String>, regex::Regex)>,
}

static CATALOGS: OnceLock<Catalogs> = OnceLock::new();

fn parse(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) {
        for (key, value) in map {
            if let Some(value) = value.as_str() {
                out.insert(key, value.to_string());
            }
        }
    }
    out
}

fn escape(literal: &str) -> String {
    regex::escape(literal).replace(',', "[,\u{2014}]")
}

fn catalogs() -> &'static Catalogs {
    CATALOGS.get_or_init(|| {
        let mut by_language = BTreeMap::new();
        for (language, text) in LANGUAGES {
            by_language.insert(language.to_string(), parse(text));
        }
        let english = by_language.get("en").cloned().unwrap_or_default();
        let mut exact = BTreeMap::new();
        let mut templates = Vec::new();
        for (key, text) in &english {
            // These are view templates, not evidence that an arbitrary game
            // name or an opaque error ending in " G" is a launcher message.
            if matches!(key.as_str(), "social.history_score" | "social.history_progress" | "social.online_count") {
                continue;
            }
            if text.contains("{{") {
                let mut names = Vec::new();
                let mut built = String::new();
                let mut rest = text.as_str();
                while let Some(start) = rest.find("{{") {
                    let head = &rest[..start];
                    let literal = head.replace('\u{2014}', ",");
                    built.push_str(&escape(&literal));
                    let after = &rest[start + 2..];
                    let Some(end) = after.find("}}") else {
                        built.push_str(&escape(&rest[start..]));
                        rest = "";
                        break;
                    };
                    let name = after[..end].to_string();
                    names.push(name);
                    built.push_str("(.+?)");
                    rest = &after[end + 2..];
                }
                if !rest.is_empty() {
                    built.push_str(&escape(&rest.replace('\u{2014}', ",")));
                }
                templates.push((key.clone(), names, anchored(&built)));
            } else {
                exact.entry(text.replace('\u{2014}', ",")).or_insert_with(|| key.clone());
            }
        }
        // Existing IPC spellings share one source and translation. Never
        // fuzzy-match arbitrary names or alter the protocol to normalize them.
        for (alias, key) in [
            ("Cloud saves need attention.", "cloud.warning_title"),
            ("Enter a message of 1–256 characters", "native.enter_a_message_of_1_256_characters_7fbf07f750"),
            ("Nexus backend", "native.nexus_backend_f1ea5b26bb"),
            ("Preparing installation…", "native.preparing_installation_4e05732bf9"),
            ("That Xbox Party is no longer active on this account", "social.party_error_624225a728"),
            ("The backend returned an unreadable offline-permission status", "message.the_backend_returned_an_unreadable_offline_permission_6d5b666"),
            ("Xbox returned a different Party", "social.party_error_4d6ef52c17"),
            ("Wait for the current component update to finish", "message.wait_for_the_current_component_update_to_finish_c85dbe0535"),
            ("The private launcher profile is busy.", "message.the_private_launcher_profile_is_busy_99af9c03e3"),
            ("The saved install queue could not be opened.", "message.the_saved_install_queue_could_not_be_opened_8d1d5e260a"),
            ("This game is already in the install queue.", "message.this_game_is_already_in_the_install_queue_4c4e44a0a0"),
            ("The native backend could not be verified", "message.the_native_backend_could_not_be_verified_4d097f9618"),
            ("Native Party audio could not start", "message.native_party_audio_could_not_start_94aa43f362"),
            ("The desktop display is unavailable", "message.the_desktop_display_is_unavailable_43bcfa9bd3"),
            ("The launcher profile changed", "message.the_launcher_profile_changed_dd231ad6e2"),
            ("Desktop HOME is unavailable", "message.desktop_home_is_unavailable_44d8f66ef2"),
            ("Choose an Xbox player.", "message.choose_an_xbox_player_ba1487661a"),
            ("Choose an installed sign-in browser", "native.choose_an_installed_sign_in_browser_0e542132ad"),
            ("Game launch cancelled", "message.game_launch_cancelled_70060e8a96"),
            ("Invalid active Xbox Party response", "social.party_error_e2de1d6fc9"),
            ("Invalid imported-content task", "downloads.invalid_imported_content_task_c5620cd5b3"),
            ("Invalid game language.", "message.invalid_game_language_ee8fff8a25"),
            ("Invalid game manifest root.", "downloads.invalid_game_manifest_root_be1e738a49"),
            ("No game is running.", "message.no_game_is_running_300734b8b7"),
            ("The backend returned an unsupported offline-permission status", "message.the_backend_returned_an_unsupported_offline_permission_cff660c"),
            ("The game dependency manifest is invalid.", "message.the_game_dependency_manifest_is_invalid_c3ac0d88db"),
        ] {
            exact.entry(alias.into()).or_insert_with(|| key.into());
        }
        // Prefer "Invite to {{game}}" over "Invite {{name}}" and similar
        // overlaps. Equal patterns retain the deterministic catalog order.
        templates.sort_by_key(|(_, names, pattern)| {
            std::cmp::Reverse(pattern.as_str().len() - names.len() * "(.+?)".len())
        });
        Catalogs { by_language, messages: MessageIndex { exact, templates } }
    })
}

/// Names of the shipped catalogs, sorted like `interfaceLanguages`.
pub fn interface_languages() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = LANGUAGES.iter().map(|(name, _)| *name).collect();
    names.sort_unstable();
    names
}

pub(crate) fn resolve_local(preference: Option<&str>) -> String {
    // Keep the frontend and Core on the same locale, including System default.
    let mut system = Vec::new();
    if preference.is_none_or(|value| value == "system" || canonical(value).is_none()) {
        for key in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(value) = std::env::var(key) {
                for part in value.split(':') {
                    let code = part.split(['.', '@']).next().unwrap_or("").replace('_', "-");
                    if !code.is_empty() && !system.contains(&code) {
                        system.push(code);
                    }
                }
            }
        }
    }
    resolve(preference, &system)
}

pub(crate) const CORE_SYSTEM_LANGUAGE: &str = "NEXUS_CORE_SYSTEM_LANGUAGE";

pub(crate) fn resolve_core(preference: Option<&str>) -> String {
    match std::env::var(CORE_SYSTEM_LANGUAGE) {
        Ok(system) => resolve(preference, &[system]),
        Err(_) => resolve_local(preference),
    }
}

/// Resolves a `settings.interfaceLanguage` preference against the system
/// locales. Mirrors `resolveInterfaceLanguage` (exact locale, Chinese by
/// script, then progressive truncation), with English as the final fallback.
pub fn resolve(preference: Option<&str>, system: &[String]) -> String {
    let supported: Vec<&str> = interface_languages();
    let candidates: Vec<String> = match preference {
        Some(value) if value != "system" && canonical(value).is_some() => vec![value.to_string()],
        _ => system.to_vec(),
    };
    for candidate in candidates {
        let Some(mut language) = canonical(&candidate) else { continue };
        if supported.contains(&language.as_str()) {
            return language;
        }
        if language.starts_with("zh") {
            let traditional = language.contains("Hant")
                || matches!(language.as_str(), "zh-TW" | "zh-HK" | "zh-MO");
            let alternatives: &[&str] = if traditional { &["zh-Hant", "zh-TW", "zh-HK"] } else { &["zh-Hans", "zh-CN", "zh-SG"] };
            if let Some(hit) = alternatives.iter().find(|entry| supported.contains(entry)) {
                return (*hit).to_string();
            }
        }
        loop {
            if supported.contains(&language.as_str()) {
                return language;
            }
            match language.rfind('-') {
                Some(index) => language.truncate(index),
                None => break,
            }
        }
    }
    "en".to_string()
}

fn canonical(value: &str) -> Option<String> {
    if value.is_empty() || value.len() > 48 {
        return None;
    }
    let mut chars = value.chars();
    let Some(first) = chars.next() else { return None };
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut seen_separator = false;
    for ch in chars {
        if ch == '-' {
            if seen_separator {
                return None;
            }
            seen_separator = true;
        } else if !(ch.is_ascii_alphanumeric()) {
            return None;
        } else {
            seen_separator = false;
        }
    }
    if seen_separator {
        return None;
    }
    // Normalize the region subtag to upper case, like Intl.getCanonicalLocales.
    let mut parts = value.split('-');
    let language = parts.next().unwrap_or("en").to_ascii_lowercase();
    let rest: Vec<String> = parts.map(|part| part.to_string()).collect();
    Some(std::iter::once(language).chain(rest).collect::<Vec<_>>().join("-"))
}

/// `ui(key, values)` with `{{name}}` interpolation and English fallback.
pub fn t(language: &str, key: &str, values: &[(&str, &str)]) -> String {
    let catalogs = catalogs();
    let text = catalogs
        .by_language
        .get(language)
        .and_then(|map| map.get(key).or_else(|| match key {
            // Keep translations that exist only under an older equivalent key.
            "offline.refresh" => map.get("ui.refresh_0e91610"),
            "social.try_again_d8b839" => map.get("ui.try_again_d8b839"),
            "social.party_you" => map.get("ui.you_08b0419"),
            "ui.cancel_19766ed" => map.get("settings.guide_cancel_recording"),
            "runtime.families_current" => map.get("runtime.cachyos_current"),
            _ => None,
        }))
        .or_else(|| catalogs.by_language.get("en").and_then(|map| map.get(key)))
        .cloned()
        .unwrap_or_else(|| key.to_string());
    interpolate(text, values)
}

fn interpolate(text: String, values: &[(&str, &str)]) -> String {
    if values.is_empty() {
        return text;
    }
    // Insert values once. A parameter can itself contain a literal "{{name}}".
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some((before, after_open)) = rest.split_once("{{") {
        out.push_str(before);
        let Some((name, after_close)) = after_open.split_once("}}") else {
            out.push_str("{{");
            rest = after_open;
            break;
        };
        if let Some((_, value)) = values.iter().find(|(candidate, _)| *candidate == name) {
            out.push_str(value);
        } else {
            out.push_str("{{");
            out.push_str(name);
            out.push_str("}}");
        }
        rest = after_close;
    }
    out.push_str(rest);
    out
}

fn cardinal_suffix(language: &str, count: u64) -> Option<&'static str> {
    use icu_plurals::{PluralCategory::*, PluralRules};
    let locale: icu_locale::Locale = language.parse().ok()?;
    Some(match PluralRules::try_new_cardinal(locale.into()).ok()?.category_for(count) {
        Zero => "zero",
        One => "one",
        Two => "two",
        Few => "few",
        Many => "many",
        Other => "other",
    })
}

fn cardinal_text<'a>(
    catalog: &'a BTreeMap<String, BTreeMap<String, String>>,
    language: &str,
    key: &str,
    count: u64,
) -> Option<&'a str> {
    let lookup = |language| {
        let suffix = cardinal_suffix(language, count)?;
        catalog.get(language)?.get(&format!("{key}_{suffix}")).map(String::as_str)
            .filter(|text| !text.trim().is_empty())
    };
    // A missing form falls back to English using English grammar, not the
    // requested language's suffix or an unrelated local plural form.
    lookup(language).or_else(|| lookup("en"))
}

/// Localizes a launcher-owned English message over IPC. Game titles, chat
/// text, log lines and protocol values never pass through here.
pub fn message(language: &str, text: &str) -> String {
    message_matching(language, text, |_| true)
}

fn message_matching(language: &str, text: &str, allow_template: impl Fn(&str) -> bool) -> String {
    if text.is_empty() || text.len() > 12_000 || text.contains('\n') || text.contains('\r') {
        return text.to_string();
    }
    let normalized = text.replace('\u{2014}', ",");
    let catalogs = catalogs();
    if let Some(key) = catalogs.messages.exact.get(&normalized) {
        return t(language, key, &[]);
    }
    for (key, names, pattern) in &catalogs.messages.templates {
        if !allow_template(key) { continue; }
        if let Some(values) = capture(pattern, text) {
            if values.len() != names.len() {
                continue;
            }
            let pairs: Vec<(&str, &str)> = names.iter().map(String::as_str).zip(values).collect();
            return t(language, key, &pairs);
        }
    }
    text.to_string()
}

/// Only escaped catalog literals and generated capture groups enter this pattern.
fn anchored(pattern: &str) -> regex::Regex {
    regex::Regex::new(&format!(r"\A{pattern}\z")).expect("valid escaped message template")
}

fn capture<'a>(pattern: &regex::Regex, text: &'a str) -> Option<Vec<&'a str>> {
    let groups = pattern.captures(text)?;
    groups.iter().skip(1).map(|group| group.map(|value| value.as_str())).collect()
}

/// Per-render handle: one language for catalog lookups and message
/// translation. A language change rebuilds every view model.
#[derive(Clone, Debug)]
pub struct Lang {
    language: String,
}

fn scale_label(
    catalog: Option<&std::collections::BTreeMap<String, String>>,
    fallback: impl FnOnce() -> String,
) -> String {
    catalog
        .and_then(|map| map.get("settings.system_scale"))
        .cloned()
        .unwrap_or_else(fallback)
}

impl Lang {
    pub fn new(language: &str) -> Lang {
        Lang { language: language.to_string() }
    }

    pub fn code(&self) -> &str {
        &self.language
    }

    /// Calendar dates (e.g. release dates) must not be shifted to local time.
    pub(crate) fn release_date(&self, date: chrono::NaiveDate) -> String {
        let pattern = match self.language.as_str() {
            "pl-PL" => "%d.%m.%Y",
            "cs" => "%-d. %-m. %Y",
            _ => "%b %-d, %Y",
        };
        date.format(pattern).to_string()
    }

    pub(crate) fn history_timestamp(&self, raw: &str) -> Option<String> {
        let last = chrono::DateTime::parse_from_rfc3339(raw).ok()?;
        let pattern = match self.language.split('-').next() {
            Some("en") => "%-d %b %Y, %H:%M",
            Some("cs" | "sk" | "de") => "%-d. %-m. %Y, %H:%M",
            _ => "%-d/%-m/%Y, %H:%M",
        };
        Some(last.with_timezone(&chrono::Local).format(pattern).to_string())
    }

    /// Conversation timestamps represent an instant, unlike a release date.
    pub(crate) fn chat_timestamp(&self, raw: &str, today: chrono::NaiveDate) -> String {
        use chrono::Datelike;
        let Ok(value) = chrono::DateTime::parse_from_rfc3339(raw) else { return String::new() };
        let local = value.with_timezone(&chrono::Local);
        let language = self.language.split('-').next().unwrap_or_default();
        let pattern = match (local.date_naive() == today, local.year() == today.year(), language) {
            (true, _, _) => "%H:%M",
            (false, _, "pl") => "%d.%m.%Y %H:%M",
            (false, true, "cs") => "%-d. %-m. %H:%M",
            (false, true, _) => "%b %-d, %H:%M",
            (false, false, "cs") => "%-d. %-m. %Y %H:%M",
            (false, false, _) => "%b %-d, %Y %H:%M",
        };
        local.format(pattern).to_string()
    }

    /// `ui(key)`.
    pub fn t(&self, key: &str) -> String {
        t(&self.language, key, &[])
    }

    /// `ui(key, values)`.
    pub fn t_values(&self, key: &str, values: &[(&str, &str)]) -> String {
        t(&self.language, key, values)
    }

    pub fn t_count(&self, key: &str, count: u64, values: &[(&str, &str)]) -> String {
        let text = cardinal_text(&catalogs().by_language, &self.language, key, count)
            .unwrap_or(key);
        let text = text.replace("{{count}}", &count.to_string());
        interpolate(text, values)
    }

    /// Prefer the dedicated scale translation when available.
    /// Preserve the previous localized label until catalog sync.
    pub fn system_scale_label(&self) -> String {
        scale_label(
            catalogs().by_language.get(&self.language),
            || self.t("settings.system_language"),
        )
    }

    /// Temporary bridge until the full Friends summary has been translated.
    /// Never reuse a legacy label that also means offline in this catalog.
    pub(crate) fn online_count(&self, count: usize) -> String {
        if let Some(map) = catalogs().by_language.get(&self.language) {
            if !map.contains_key("social.online_count") {
                if let Some(online) = map.get("ui.online_0d21bd5") {
                    let label = online.to_lowercase();
                    if map.get("ui.offline_a179478").is_none_or(|s| s.to_lowercase() != label) {
                        return format!("{count} {label}");
                    }
                }
            }
        }
        self.t_values("social.online_count", &[("count", &count.to_string())])
    }

    /// Localize known download messages without treating an opaque error or
    /// filename as a generic suffix-only UI template.
    pub(crate) fn download_error(&self, value: &str) -> String {
        let known = |text| message_matching(&self.language, text, |key| {
            catalogs().by_language["en"].get(key).is_some_and(|source| !source.starts_with("{{"))
        });
        if let Some(cause) = value.strip_suffix(". Existing game, prefix, saves and partial content were kept.") {
            let translated = known(cause);
            let displayed = if translated != cause { translated.strip_suffix('.').unwrap_or(&translated) } else { cause };
            return self.t_values("downloads.content_kept", &[("error", displayed)]);
        }
        known(value)
    }

    /// `uiText(value)` for launcher-owned English messages over IPC.
    pub fn text(&self, value: &str) -> String {
        message(&self.language, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equivalent_ipc_spellings_share_existing_translations() {
        for language in interface_languages() {
            let lang = Lang::new(language);
            assert_eq!(lang.download_error("Invalid imported-content task"),
                       lang.download_error("Invalid imported content task"));
            assert_eq!(lang.text("The private companion failed (exit code 128)."),
                       lang.t_values("native.the_private_companion_failed_exit_code_8a96e08aa8", &[("arg1", "128")]));
        }
    }

    #[test]
    fn friends_summary_keeps_localized_counts_until_the_template_is_available() {
        for (locale, previous) in [
            ("es", "3 en línea"), ("fr", "3 en ligne"), ("zh-CN", "3 在线"),
            ("zh-Hant", "3 線上"), ("ja", "3 online"), ("en", "3 online"),
        ] {
            let lang = Lang::new(locale);
            let expected = if catalogs().by_language[locale].contains_key("social.online_count") {
                lang.t_values("social.online_count", &[("count", "3")])
            } else { previous.to_string() };
            assert_eq!(lang.online_count(3), expected, "{locale}");
        }
        assert_eq!(Lang::new("xx-YY").online_count(3), "3 online");
    }

    #[test]
    fn launcher_messages_and_overlay_templates_keep_their_context() {
        let index = &catalogs().messages;
        for value in [
            "Ambiguous game language manifest.",
            "Invalid game language manifest.",
            "Unsupported game language manifest.",
            "Game language manifest is too large.",
            "Recently added order is unavailable. Choose Default order.",
            "Choose a valid game library.",
            "The game was forcibly stopped. Cloud upload completion could not be confirmed. Keep your local saves.",
        ] {
            assert!(index.exact.contains_key(value));
            assert_eq!(message("xx-YY", value), value);
        }
        let busy = "all 32 request slots are in flight";
        assert!(index.templates.iter().any(|(_, _, regex)| regex.is_match(busy)));
        assert_eq!(message("xx-YY", busy), busy);
        let lang = Lang::new("xx-YY");
        assert_eq!(lang.t_values("social.online_count", &[("count", "3")]), "3 online");
        let values = &[("game", "{{count}}"), ("count", "5"), ("total", "25")];
        assert_eq!(lang.t_values("social.history_progress", values), "{{count}} · 5/25 G");
        assert_eq!(lang.t_values("social.history_score", values), "{{count}} · 5 G");
        assert!(lang.history_timestamp("invalid").is_none());
        assert_ne!(Lang::new("cs").t("offline.refresh"), lang.t("offline.refresh"));
    }

    #[test]
    fn download_errors_preserve_opaque_causes_and_actual_recovery_location() {
        let en = Lang::new("en");
        let pl = Lang::new("pl-PL");
        let raw = "/fixture/Łódź — Queued artwork";
        assert_eq!(pl.download_error(raw), raw);
        let wrapped = format!("{raw}. Existing game, prefix, saves and partial content were kept.");
        assert_eq!(en.download_error(&wrapped), wrapped);
        assert!(pl.download_error(&wrapped).contains(raw));
        let original = format!("Deletion was incomplete. Remaining files are in the original folder. {raw}");
        let moved = format!("Deletion was incomplete. Remaining files are in the .nexus-delete folder beside the installation. {raw}");
        let kept = pl.download_error(&original);
        let relocated = pl.download_error(&moved);
        assert!(kept.ends_with(raw) && relocated.ends_with(raw));
        assert!(!kept.contains(".nexus-delete") && relocated.contains(".nexus-delete"));
        assert_ne!(kept, original);
        assert_ne!(relocated, moved);
    }

    #[test]
    fn native_followup_catalog_keys_resolve() {
        let cases = [
            ("native.searching_78c9d9f6ac", "Searching..."),
            ("native.search_all_games_7d7f39460b", "Search all games"),
            ("settings.system_scale", "System default"),
            ("native.no_steam_profile_found_open_steam_sign_in_bcfba0d690",
             "No Steam profile found. Open Steam, sign in, then try again."),
            ("native.choose_sign_in_browser_855ddfd516",
             "Choose sign-in browser"),
            ("native.choose_an_installed_sign_in_browser_0e542132ad",
             "Choose an installed sign-in browser."),
            ("native.no_supported_sign_in_browser_found_install_b49a5115df",
             "No supported sign-in browser found. Install Firefox (native, Snap or Flatpak)."),
            ("native.select_2a78025de6", "Select"),
        ];

        for (key, expected) in cases {
            assert_eq!(t("en", key, &[]), expected);
            assert_eq!(t("xx-YY", key, &[]), expected);
        }
    }

    #[test]
    fn party_device_and_relay_errors_resolve_by_message() {
        for (text, key) in [
            ("The Party microphone disconnected. Check the input device and turn the microphone on again.",
             "social.party_microphone_disconnected"),
            ("Xbox returned an invalid Party relay answer.", "social.party_invalid_relay_answer"),
        ] {
            assert_eq!(catalogs().messages.exact.get(text).map(String::as_str), Some(key));
            assert_eq!(message("xx-YY", text), text);
            assert_ne!(message("cs", text), text);
            for language in interface_languages() {
                assert_eq!(message(language, text), t(language, key, &[]));
            }
        }
    }

    #[test]
    fn native_followup_steam_error_resolves_by_message() {
        let text = "No Steam profile found. Open Steam, sign in, then try again.";
        let key = "native.no_steam_profile_found_open_steam_sign_in_bcfba0d690";

        assert_eq!(
            catalogs().messages.exact.get(text).map(String::as_str),
            Some(key)
        );

        for language in interface_languages() {
            assert_eq!(message(language, text), t(language, key, &[]));
        }
    }

    #[test]
    fn native_followup_scale_preserves_language_lookup() {
        assert_eq!(
            catalogs().messages.exact.get("System default").map(String::as_str),
            Some("settings.system_language")
        );

        assert_eq!(t("en", "settings.system_scale", &[]), "System default");
        assert_eq!(t("en", "settings.system_language", &[]), "System default");

        let polish = catalogs()
            .by_language
            .get("pl-PL")
            .expect("Polish catalog");

        let expected = polish
            .get("settings.system_language")
            .expect("Polish system language translation");

        assert_eq!(
            t("pl-PL", "settings.system_language", &[]),
            expected.as_str()
        );
    }

    #[test]
    fn native_followup_scale_prefers_synced_translation() {
        let mut catalog = std::collections::BTreeMap::new();

        catalog.insert(
            "settings.system_language".to_owned(),
            "Domyślny systemowy".to_owned(),
        );

        assert_eq!(
            scale_label(Some(&catalog), || {
                "Domyślny systemowy".to_owned()
            }),
            "Domyślny systemowy"
        );

        catalog.insert(
            "settings.system_scale".to_owned(),
            "Domyślna skala systemu".to_owned(),
        );

        assert_eq!(
            scale_label(Some(&catalog), || {
                panic!("Dedicated translation must take precedence")
            }),
            "Domyślna skala systemu"
        );

        assert_eq!(
            scale_label(None, || "System default".to_owned()),
            "System default"
        );
    }

    #[test]
    fn native_followup_scale_preserves_shipped_translations() {
        let catalogs = catalogs();

        let english = catalogs
            .by_language
            .get("en")
            .expect("English catalog");

        let english_default = english
            .get("settings.system_language")
            .expect("English system language translation");

        assert_eq!(english_default, "System default");

        let languages = interface_languages();

        assert_eq!(
            languages.len(),
            catalogs.by_language.len()
        );

        for language in languages {
            let catalog = catalogs
                .by_language
                .get(language)
                .expect("Shipped language catalog");

            let expected = catalog
                .get("settings.system_scale")
                .or_else(|| catalog.get("settings.system_language"))
                .unwrap_or(english_default);

            assert_eq!(
                Lang::new(language).system_scale_label(),
                expected.as_str(),
                "{language}"
            );
        }

        assert_eq!(
            Lang::new("xx-YY").system_scale_label(),
            english_default.as_str()
        );
    }

    #[test]
    fn english_catalog_is_complete_and_keys_resolve() {
        let value = t("en", "ui.home_3a78695", &[]);
        assert_eq!(value, "Home");
        assert_eq!(t("en", "nope.missing", &[]), "nope.missing");
    }

    #[test]
    fn embedded_catalogs_only_expose_the_current_brand() {
        for (language, raw) in LANGUAGES {
            for (key,value) in parse(raw) {
                let key=key.to_ascii_lowercase();
                let value=value.to_ascii_lowercase();
                for old in ["xodus nexus", "xodus_nexus", "xodus-nexus", "xodusnexus"] {
                    assert!(!key.contains(old) && !value.contains(old), "{language}: {key}");
                }
            }
        }
        assert_eq!(t("sv", "ui.loading_nexus_2e92cfd", &[]), "Läser in Nexus Launcher");
        assert!(t("sv", "runtime.unsupported_host", &[("arch","arm64")]).contains("Nexus Launcher"));
    }

    #[test]
    fn interpolation_and_fallback() {
        assert_eq!(t("fr", "ui.ready_5fa7aac", &[]), "Ready");
        let text = t("en", "ui.artwork_1bf7d06", &[("game", "Forza")]);
        assert!(text.contains("Forza"), "{text}");
    }

    #[test]
    fn interpolation_never_replaces_tokens_inside_inserted_values() {
        let key = "ui.action_unavailable_6342da9";
        for values in [
            [("game", "Łódź {{status}}"), ("status", "Paused")],
            [("status", "Paused"), ("game", "Łódź {{status}}")],
        ] {
            assert_eq!(t("en", key, &values), "Łódź {{status}}, Paused. Action unavailable");
        }
        assert_eq!(t("en", key, &[("game", "Łódź")]), "Łódź, {{status}}. Action unavailable");
    }

    #[test]
    fn truncated_history_translates_as_a_complete_sentence() {
        let args = &[("count", "100")];
        let english = "Showing the first 100 games shared by Xbox.";
        assert_eq!(Lang::new("en").t_values("social.truncated_game_history", args), english);
        assert_eq!(Lang::new("de").t_values("social.truncated_game_history", args), "Die ersten 100 von Xbox geteilten Spiele werden angezeigt.");
        assert_eq!(Lang::new("cs").t_values("social.truncated_game_history", args), english);
    }

    #[test]
    fn cardinal_counts_follow_locale_rules_and_fallback_language_grammar() {
        for (locale, count, suffix) in [
            ("en", 1, "one"), ("en", 2, "other"), ("fr", 0, "one"),
            ("cs", 2, "few"), ("cs", 5, "other"), ("pl-PL", 2, "few"),
            ("pl-PL", 5, "many"), ("pl-PL", 12, "many"), ("pl-PL", 22, "few"),
            ("ja", 1, "other"),
        ] {
            assert_eq!(cardinal_suffix(locale, count), Some(suffix));
        }
        let fixture = BTreeMap::from([
            ("en".into(), BTreeMap::from([("example_one".into(), "one".into()), ("example_other".into(), "other".into())])),
            ("fr".into(), BTreeMap::from([("example_one".into(), " ".into()), ("example_other".into(), "unrelated".into())])),
        ]);
        assert_eq!(cardinal_text(&fixture, "fr", "example", 0), Some("other"));
        assert_eq!(cardinal_text(&fixture, "fr", "example", 2), Some("unrelated"));
        assert_eq!(Lang::new("en").t_count("offline.limit_year", 1, &[]), "Microsoft allows 1 change of this setting per year.");
        assert_eq!(Lang::new("en").t_count("offline.limit_days", 2, &[("days", "30")]), "Microsoft allows 2 changes of this setting every 30 days.");
        assert!(Lang::new("pl-PL").t_count("offline.limit_year", 22, &[]).contains("22 na rok"));
        assert_eq!(Lang::new("uk").t_count("offline.limit_year", 1, &[]), "Microsoft allows 1 change of this setting per year.");
    }

    #[test]
    fn message_translation_matches_exact_and_template() {
        let word = message("en", "Ready");
        assert_eq!(word, "Ready");
        let template = message("en", "Download 42%");
        assert!(template.contains("42"), "{template}");
    }

    #[test]
    fn chinese_home_description_survives_message_lookup() {
        let lang = Lang::new("zh-CN");
        let description = lang.t("ui.import_an_existing_xodus_installation_or_install_a7f793f");
        assert!(description.starts_with('导'));
        assert_eq!(lang.text(&description), description);
    }

    #[test]
    fn empty_literal_consumes_one_unicode_character_or_rejects_empty_input() {
        for character in ["A", "é", "导", "🎮"] {
            assert_eq!(capture(&anchored("(.+?)"), character), Some(vec![character]));
        }
        assert_eq!(capture(&anchored("(.+?)"), ""), None);
        assert_eq!(capture(&anchored("(.+?)(.+?)"), "导"), None);
    }

    #[test]
    fn ipc_aliases_resolve_without_duplicate_catalog_entries() {
        let index = catalogs();
        for key in index.messages.exact.values() {
            assert!(index.by_language["en"].contains_key(key), "{key}");
        }
        assert_eq!(message("uk", "Cloud saves need attention."), "Хмарні збереження вимагають уваги");
        assert_eq!(message("en", "Preparing installation…"), "Preparing installation");
    }

    #[test]
    fn ipc_templates_preserve_unicode_arguments_and_match_literal_punctuation() {
        assert_eq!(message("uk", "Remove Legends 🎮?"), "Видалити Legends 🎮?");
        assert_eq!(message("uk", "Remove Halo \u{2014} Legends?"), "Видалити Halo \u{2014} Legends?");
        assert_eq!(message("uk", "Remove Legends!"), "Remove Legends!");
        assert_eq!(message("uk", "Before Remove Legends?"), "Before Remove Legends?");
        assert_eq!(message("pl-PL", "Invite to Legends"),
                   t("pl-PL", "friends.invite_to", &[("game", "Legends")]));
        assert_eq!(message("pl-PL", "Changes left in this 30-day period: 1 of 3."),
                   "Pozostałe zmiany w tym okresie 30-dniowym: 1 z 3.");
        assert_eq!(message("pl-PL", "Requires backend 0.2 and launcher 0.6 or newer."),
                   "Wymaga backendu 0.2 i launchera 0.6 lub nowszych.");
    }

    #[test]
    fn language_resolution() {
        assert_eq!(resolve(Some("pl-PL"), &[]), "pl-PL");
        assert_eq!(resolve(Some("system"), &["de-DE".into(), "en".into()]), "de");
        assert_eq!(resolve(Some("system"), &["zh-TW".into()]), "zh-Hant");
        assert_eq!(resolve(Some("xx-YY"), &[]), "en");
    }

    #[test]
    fn czech_catalog_resolves_for_system_and_has_english_fallback() {
        assert!(interface_languages().contains(&"cs"));
        assert_eq!(resolve(Some("cs-CZ"), &[]), "cs");
        let czech = resolve(Some("system"), &["cs-CZ".into(), "en".into()]);
        assert_eq!(czech, "cs");
        assert_eq!(t(&czech, "ui.home_3a78695", &[]), "Domů");
        for (key, english) in &catalogs().by_language["en"] {
            if !catalogs().by_language["cs"].contains_key(key) {
                assert_eq!(&t(&czech, key, &[]), english, "{key}");
            }
        }
    }

    #[test]
    fn ukrainian_uses_the_reviewed_catalog_and_english_fallback() {
        let tag = resolve(Some("system"), &["uk-UA".into()]);
        assert_eq!(tag, "uk");
        assert_eq!(crate::domain::json::language_display_name(&tag), "українська");
        assert_eq!(t(&tag, "common.remove_game", &[("game", "Nexus")]), "Видалити Nexus?");
        assert_eq!(t(&tag, "ui.home_3a78695", &[]), "Home");
    }

    #[test]
    fn japanese_catalog_resolves_for_system_locale() {
        let japanese = resolve(Some("system"), &["ja-JP".into()]);
        assert_eq!(japanese, "ja");
        assert_eq!(t(&japanese, "ui.home_3a78695", &[]), "ホーム");
    }

    #[test]
    fn partial_tolgee_catalogs_are_selectable_and_interpolate() {
        for (locale, tag, display_name) in [
            ("fi-FI", "fi", "suomi"),
            ("nl-NL", "nl", "Nederlands"),
            ("ru-RU", "ru", "русский"),
        ] {
            assert!(interface_languages().contains(&tag));
            assert_eq!(resolve(Some("system"), &[locale.into()]), tag);
            assert_eq!(crate::domain::json::language_display_name(tag), display_name);
            let player = [("name", "Example")];
            let text = t(tag, "auth.active_player", &player);
            assert_ne!(text, t("en", "auth.active_player", &player));
            assert!(text.contains("Example"));
        }
        assert_eq!(t("fi", "ui.home_3a78695", &[]), "Home");
    }

    #[test]
    fn native_store_region_text_is_available_for_translation() {
        assert_eq!(catalogs().messages.exact.get("Store region").map(String::as_str), Some("native.store_region_56b156b0e0"));
        assert_eq!(message("xx-YY", "Store region"), "Store region");
    }

    #[test]
    fn native_ui_messages_are_available_for_translation() {
        let cases = [
            ("Cancel recipient selection", "native.cancel_recipient_selection_e21dc2091a"),
            ("Choose recipient…", "native.choose_recipient_ebd842c1eb"),
            ("Error code:", "native.error_code_2c35f669a9"),
            ("Force quit launcher", "native.force_quit_launcher_014255b845"),
            ("Hide to tray", "native.hide_to_tray_fac215487b"),
            ("Microsoft sign-in is unavailable.", "native.microsoft_sign_in_is_unavailable_f8452baa63"),
            ("Microsoft sign-in needs a graphical session.", "native.microsoft_sign_in_needs_a_graphical_sessio_fc075dd3f1"),
            ("No friends available to invite.", "native.no_friends_available_to_invite_83bc1c7439"),
            ("Show Nexus Launcher", "native.show_nexus_launcher_09ea96edde"),
            ("Sign in opens the system browser chooser.", "native.sign_in_opens_the_system_browser_chooser_9160e27407"),
            ("The selected browser is unavailable. Choose another explicitly.", "native.the_selected_browser_is_unavailable_choose_b2d21f0031"),
            ("This build cannot add a Microsoft Store account through your browser yet.", "native.this_build_cannot_add_a_microsoft_store_ac_e901f0346c"),
            ("Waiting for launcher operations to finish…", "native.waiting_for_launcher_operations_to_finish_00293edd49"),
        ];

        for (text, key) in cases {
            assert_eq!(
                catalogs().messages.exact.get(text).map(String::as_str),
                Some(key),
                "{text}"
            );
            assert_eq!(t("en", key, &[]), text);
            assert_ne!(t("cs", key, &[]), text, "{key}");
            assert_eq!(message("xx-YY", text), text);
        }
    }

    #[test]
    fn active_player_catalog_interpolates_existing_translations() {
        let cases = [
            ("en", "Xbox player: TestPlayer"),
            ("de", "Xbox Profil: TestPlayer"),
            ("it", "Giocatore Xbox: TestPlayer"),
            ("pt-BR", "Jogador: TestPlayer"),
            ("pl-PL", "Gracz Xbox: TestPlayer"),
            ("fi", "Xbox-pelaaja: TestPlayer"),
            ("nl", "Xbox speler: TestPlayer"),
            ("ru", "Игрок Xbox: TestPlayer"),
            ("sv", "Xbox-spelare: TestPlayer"),
            ("xx-YY", "Xbox player: TestPlayer"),
        ];

        for (language, expected) in cases {
            let lang = Lang::new(language);
            assert_eq!(
                lang.t_values("auth.active_player", &[("name", "TestPlayer")]),
                expected,
                "{language}"
            );
        }
    }
}
