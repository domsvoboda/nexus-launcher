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
    templates: Vec<Template>,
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

struct Template {
    key: String,
    names: Vec<String>,
    pattern: regex::Regex,
    specificity: (usize, usize),
}

impl Template {
    fn new(key: &str, text: &str) -> Option<Self> {
        let mut pattern = String::from(r"\A");
        let mut names = Vec::new();
        let mut rest = text;
        let mut literal_len = 0;
        while let Some((literal, after)) = rest.split_once("{{") {
            let (name, tail) = after.split_once("}}")?;
            if name.is_empty() || name.contains('{') {
                return None;
            }
            names.push(name.to_owned());
            literal_len += literal.len();
            pattern.push_str(&regex::escape(literal));
            pattern.push_str("(.+?)");
            rest = tail;
        }
        literal_len += rest.len();
        pattern.push_str(&regex::escape(rest));
        pattern.push_str(r"\z");
        Some(Self {
            key: key.to_owned(),
            names,
            pattern: regex::Regex::new(&pattern).ok()?,
            specificity: (text.find("{{")?, literal_len),
        })
    }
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
            if text.contains("{{") {
                if let Some(template) = Template::new(key, text) {
                    templates.push(template);
                }
            } else {
                exact.entry(text.replace('\u{2014}', ",")).or_insert_with(|| key.clone());
            }
        }
        // A fixed prefix wins over a generic suffix matching part of a parameter.
        // Prefer "… {{remaining}} of {{max}}" over the shorter "… {{remaining}}".
        templates.sort_by_key(|item| std::cmp::Reverse(item.specificity));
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
        .and_then(|map| map.get(key))
        .or_else(|| catalogs.by_language.get("en").and_then(|map| map.get(key)))
        .cloned()
        .unwrap_or_else(|| key.to_string());
    if values.is_empty() {
        return text;
    }
    // Insert values once. A parameter can itself contain a literal "{{name}}".
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some((head, after)) = rest.split_once("{{") {
        let Some((name, tail)) = after.split_once("}}") else { break };
        out.push_str(head);
        if let Some((_, value)) = values.iter().find(|(key, _)| *key == name) {
            out.push_str(value);
        } else {
            out.push_str(&rest[head.len()..rest.len() - tail.len()]);
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Localizes a launcher-owned English message over IPC. Game titles, chat
/// text, log lines and protocol values never pass through here.
pub fn message(language: &str, text: &str) -> String {
    message_with_templates(language, text, |_| true)
}

fn message_with_templates(language: &str, text: &str, allow: impl Fn(&Template) -> bool) -> String {
    if text.is_empty() || text.len() > 12_000 || text.contains('\n') || text.contains('\r') {
        return text.to_string();
    }
    let normalized = text.replace('\u{2014}', ",");
    let catalogs = catalogs();
    if let Some(key) = catalogs.messages.exact.get(&normalized) {
        return t(language, key, &[]);
    }
    // Capture from the original message so punctuation in parameters survives.
    for template in &catalogs.messages.templates {
        if !allow(template) {
            continue;
        }
        if let Some(found) = template.pattern.captures(text) {
            let pairs: Vec<_> = template.names.iter().enumerate()
                .map(|(i, name)| (name.as_str(), &found[i + 1]))
                .collect();
            return t(language, &template.key, &pairs);
        }
    }
    text.to_string()
}

/// Per-render handle: one language for catalog lookups and message
/// translation. A language change rebuilds every view model.
#[derive(Clone, Debug)]
pub struct Lang {
    language: String,
}

impl Lang {
    pub fn new(language: &str) -> Lang {
        Lang { language: language.to_string() }
    }

    pub fn code(&self) -> &str {
        &self.language
    }

    /// `ui(key)`.
    pub fn t(&self, key: &str) -> String {
        t(&self.language, key, &[])
    }

    /// `ui(key, values)`.
    pub fn t_values(&self, key: &str, values: &[(&str, &str)]) -> String {
        t(&self.language, key, values)
    }

    /// Two queue errors wrap another launcher message or an opaque OS error.
    /// Translate the cause once, without applying unrelated UI templates to paths.
    pub(crate) fn download_error(&self, value: &str) -> String {
        let (key, reason) = if let Some(reason) = value.strip_prefix("The download stopped, but file deletion did not finish: ") {
            ("downloads.delete_failed", reason)
        } else if let Some(reason) = value.strip_suffix(". Existing game, prefix, saves and partial content were kept.") {
            ("downloads.content_kept", reason)
        } else {
            // Require a literal prefix. Suffix-only templates like "{{game}} artwork"
            // can otherwise rewrite an opaque OS path. content_kept is handled above.
            return message_with_templates(&self.language, value, |template| template.specificity.0 > 0);
        };
        let translated = if catalogs().messages.exact.contains_key(reason)
            || reason.starts_with("Deletion was incomplete. ")
            || reason.starts_with("The download server returned HTTP ")
            || reason.starts_with("Microsoft content licensing returned a server error (HTTP ")
            || reason.starts_with("Store content scope too large (")
        {
            self.text(reason)
        } else {
            reason.to_owned()
        };
        // The content wrapper already supplies a period after the cause.
        let cause = if key == "downloads.content_kept" && translated != reason {
            translated.strip_suffix('.').unwrap_or(&translated)
        } else {
            &translated
        };
        self.t_values(key, &[("error", cause)])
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
    fn download_errors_translate_wrappers_and_keep_opaque_parameters() {
        let pl = Lang::new("pl-PL");
        for raw in [
            "EACCES — /fixture/Paused artwork",
            "/fixture/Queued cover",
            "EACCES — /fixture/Paused (unavailable)",
        ] {
            assert_eq!(pl.download_error(raw), raw);
        }
        assert_eq!(pl.text("Example artwork"), "Grafika gry Example");
        let dlc = "The download server returned HTTP 503. Resume to request a new download link.. Existing game, prefix, saves and partial content were kept.";
        assert_eq!(Lang::new("en").download_error(dlc), dlc);
        assert_eq!(pl.download_error(dlc), "Serwer pobierania zwrócił kod HTTP 503. Wznów pobieranie, aby uzyskać nowy link. Zachowano dotychczasową grę, prefiks, zapisy i częściowo pobraną zawartość.");
        let prefix = "The download stopped, but file deletion did not finish: ";
        let error = format!("{prefix}Deletion was incomplete. Remaining files are in the original folder. EACCES /tmp/Failed");
        assert_eq!(pl.download_error(&error), "Pobieranie zatrzymano, ale nie udało się zakończyć usuwania plików: Nie usunięto wszystkich plików. Pozostałe pliki są w pierwotnym folderze. EACCES /tmp/Failed");
        assert!(pl.download_error(&format!("{prefix}/fixture/Queued artwork")).ends_with("/fixture/Queued artwork"));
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
    fn message_translation_matches_exact_and_template() {
        let word = message("en", "Ready");
        assert_eq!(word, "Ready");
        let template = message("en", "Download 42%");
        assert!(template.contains("42"), "{template}");
    }

    #[test]
    fn steam_missing_profile_message_is_localized() {
        let original = "No Steam profile found. Open Steam, sign in, then try again.";
        assert_eq!(Lang::new("en").text(original), original);
        assert_eq!(Lang::new("pl-PL").text(original),
            "Nie znaleziono profilu Steam. Uruchom Steam, zaloguj się i spróbuj ponownie.");
    }

    #[test]
    fn polish_ui_labels_and_offline_error() {
        let pl = Lang::new("pl-PL");
        assert_eq!(pl.t("ui.cancel_19766ed"), "Anuluj");
        assert_eq!(pl.t("ui.searching"), "Wyszukiwanie…");
        assert_eq!(
            pl.text("Offline permissions could not be checked. Check your connection and sign-in, then try again."),
            "Nie udało się sprawdzić uprawnień offline. Sprawdź połączenie z internetem i stan logowania, a następnie spróbuj ponownie."
        );
    }

    #[test]
    fn chinese_home_description_survives_message_lookup() {
        let lang = Lang::new("zh-CN");
        let description = lang.t("ui.import_an_existing_xodus_installation_or_install_a7f793f");
        assert!(description.starts_with('导'));
        assert_eq!(lang.text(&description), description);
    }

    #[test]
    fn template_literals_and_unicode_are_anchored() {
        let single = Template::new("single", "{{value}}").unwrap();
        for character in ["A", "é", "导", "🎮", "Łódź 🎮"] {
            assert_eq!(&single.pattern.captures(character).unwrap()[1], character);
        }
        assert!(!single.pattern.is_match(""));
        let pair = Template::new("pair", r"[VC++] ({{a}}{{b}}) $.*?\").unwrap();
        let values = pair.pattern.captures(r"[VC++] (导🎮) $.*?\").unwrap();
        assert_eq!((&values[1], &values[2]), ("导", "🎮"));
        for bad in [r"[VC++] (导) $.*?\", r"x[VC++] (ab) $.*?\", r"[VC++] (ab) $.*?\x"] {
            assert!(!pair.pattern.is_match(bad));
        }
        assert!(Template::new("bad", "Missing {{end").is_none());
        assert!(Template::new("bad", "{{}}").is_none());
    }

    #[test]
    fn every_english_template_captures_its_own_parameters() {
        for (key, text) in &catalogs().by_language["en"] {
            if !text.contains("{{") {
                continue;
            }
            let template = catalogs().messages.templates.iter().find(|item| &item.key == key).unwrap();
            let args: Vec<_> = template.names.iter().map(|name| (name.as_str(), name.as_str())).collect();
            let sample = t("en", key, &args);
            let captures = template.pattern.captures(&sample).unwrap();
            for (i, name) in template.names.iter().enumerate() {
                assert_eq!(&captures[i + 1], name, "{key}");
            }
        }
    }

    #[test]
    fn catalog_templates_preserve_arguments_and_fallback() {
        let pl = Lang::new("pl-PL");
        assert_eq!(pl.text("Changes left in this 30-day period: 2 of 5."),
            "Pozostałe zmiany w tym okresie 30-dniowym: 2 z 5.");
        assert_eq!(pl.text("Łódź 🎮 artwork"), "Grafika gry Łódź 🎮");
        assert_eq!(pl.t_values("downloads.current", &[("state", "{{total}}"), ("current", "2"), ("total", "5")]),
            "{{total}} (2/5)");
        for message in ["Unknown fixture 🦀", "Companion channel fault: ", "Companion channel fault: x\ny",
            "The private companion failed (exit code 5)!", "XThe private companion failed (exit code 5)."] {
            assert_eq!(pl.text(message), message);
        }
        assert_eq!(pl.text(&"x".repeat(12001)), "x".repeat(12001));
    }

    #[test]
    fn companion_messages_translate_without_rewriting_parameters() {
        for (en, pl) in [
            ("Operation not implemented yet", "Operacja nie jest jeszcze obsługiwana"),
            ("Operation not implemented yet: a-b", "Operacja nie jest jeszcze obsługiwana: a-b"),
            ("Unknown launcher channel A.b", "Nieznany kanał launchera: A.b"),
            ("Companion handshake rejected: Ż—🎮", "Odrzucono uzgadnianie połączenia z procesem pomocniczym: Ż—🎮"),
            ("The private companion exited.", "Proces pomocniczy zakończył działanie."),
            ("The private companion failed (exit code -9).", "Proces pomocniczy zakończył się błędem (kod wyjścia: -9)."),
            ("Companion channel fault: Fixture has finished downloading.",
             "Błąd kanału procesu pomocniczego: Fixture has finished downloading."),
            ("Companion channel fault: x (5).", "Błąd kanału procesu pomocniczego: x (5)."),
        ] {
            assert_eq!(message("en", en), en);
            assert_eq!(message("xx-YY", en), en);
            assert_eq!(message("pl-PL", en), pl);
        }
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
