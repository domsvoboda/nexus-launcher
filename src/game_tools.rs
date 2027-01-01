//! Game-only argv/environment additions. No user string is evaluated as a shell
//! program; the sole shell fragment below is fixed code with literal argv.
use crate::core::invalid;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

pub(crate) fn words(input: &str) -> io::Result<Vec<String>> {
    if input.encode_utf16().count() > 2048 || input.chars().any(|c| matches!(c, '\0' | '\r' | '\n'))
    {
        return Err(invalid(
            "Launch options must be a single line of at most 2048 characters.",
        ));
    }
    let mut result = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        if c == '\\' && quote != Some('\'') {
            word.push(
                chars
                    .next()
                    .ok_or_else(|| invalid("Launch options end with an incomplete escape."))?,
            );
            started = true;
        } else if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                word.push(c);
            }
        } else if matches!(c, '\'' | '"') {
            quote = Some(c);
            started = true;
        } else if c.is_whitespace() {
            if started {
                result.push(std::mem::take(&mut word));
                started = false;
            }
        } else {
            if "|&;<>()`$".contains(c) {
                return Err(invalid(
                    "Shell operators and substitutions are not supported in launch options.",
                ));
            }
            word.push(c);
            started = true;
        }
    }
    if quote.is_some() {
        return Err(invalid("Launch options contain an unclosed quote."));
    }
    if started {
        result.push(word);
    }
    Ok(result)
}
fn name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && bytes.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}
fn managed(value: &str) -> bool {
    value != "STEAM_COMPAT_CONFIG"
        && (matches!(value, "WINEPREFIX" | "WINEARCH" | "WINE_DLL_FILE_MAP" | "NEXUS_INVITE_PORT" | "NEXUS_INVITE_KEY" | "NEXUS_GUIDE_SESSION" | "NEXUS_DESKTOP_GUIDE_SESSION")
            || value.starts_with("XODUS_")
            || value.starts_with("STEAM_COMPAT_")
            || value.starts_with("PRESSURE_VESSEL_")
            || value.starts_with("STEAM_LINUX_RUNTIME_")
            || value.starts_with("NEXUS_RUST_")
             || value.starts_with("NEXUS_GAME_"))
}

pub(crate) const DUAL_SENSE: &str = "dualSenseCompatibility";
pub(crate) const DUAL_SHOCK_4: &str = "dualShock4Compatibility";
const XINPUT_STEAM_XBOX: &str = "NEXUS_XINPUT_STEAM_XBOX";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ControllerMode {
    #[default]
    Inherit,
    Enabled,
    Disabled,
}

impl ControllerMode {
    pub(crate) const ALL: [Self; 3] = [Self::Inherit, Self::Enabled, Self::Disabled];

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.key() == key)
    }

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Inherit => "default",
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
        }
    }

    pub(crate) fn from_saved(value: Option<&Value>) -> io::Result<Self> {
        match value {
            None | Some(Value::Bool(false)) => Ok(Self::Inherit),
            Some(Value::Bool(true)) => Ok(Self::Enabled),
            Some(Value::String(key)) => Self::from_key(key)
                .ok_or_else(|| invalid("Invalid controller compatibility setting.")),
            _ => Err(invalid("Invalid controller compatibility setting.")),
        }
    }

    pub(crate) fn saved_value(self) -> Option<Value> {
        match self {
            Self::Inherit => None,
            Self::Enabled => Some(Value::Bool(true)),
            Self::Disabled => Some(Value::String(self.key().into())),
        }
    }

    fn enabled(self, global: bool) -> bool {
        match self {
            Self::Inherit => global,
            Self::Enabled => true,
            Self::Disabled => false,
        }
    }
}

const HDR: [&str; 2] = ["PROTON_ENABLE_WAYLAND=1", "DXVK_HDR=1"];

/// Leading plain NAME=value words, and the untouched remainder. Quoted words
/// end the scan so their text is never rewritten.
fn leading_environment(options: &str) -> (Vec<&str>, &str) {
    let mut rest = options.trim();
    let mut words = Vec::new();
    while !rest.is_empty() {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let word = &rest[..end];
        if word.contains(['"', '\'', '\\']) || !word.split_once('=').is_some_and(|(key, _)| name(key)) {
            break;
        }
        words.push(word);
        rest = rest[end..].trim_start();
    }
    (words, rest)
}

pub(crate) fn has_hdr(options: &str) -> bool {
    let (words, _) = leading_environment(options);
    HDR.iter().all(|setting| words.contains(setting))
}

/// Adds or removes the HDR variables and keeps every other launch option.
pub(crate) fn with_hdr(options: &str, enabled: bool) -> String {
    let (words, rest) = leading_environment(options);
    let ours = |word: &str| HDR.iter().any(|setting| setting.split('=').next() == word.split('=').next());
    let mut out: Vec<&str> = if enabled { HDR.to_vec() } else { Vec::new() };
    out.extend(words.into_iter().filter(|word| !ours(word)));
    if !rest.is_empty() && !(out.is_empty() && rest == "%command%") {
        out.push(rest);
    } else if enabled && rest.is_empty() {
        out.push("%command%");
    }
    out.join(" ")
}

#[derive(Clone, Default)]
pub(crate) struct Options {
    environment: BTreeMap<String, String>,
    custom: Vec<String>,
    game_args: Vec<String>,
    gamescope_args: Vec<String>,
    gamescope: bool,
    mango: bool,
    dual_sense: ControllerMode,
    dual_shock: ControllerMode,
}
impl Options {
    pub fn parse(value: &Value) -> io::Result<Self> {
        if value.is_null() {
            return Ok(Self::default());
        }
        let object = value
            .as_object()
            .filter(|o| {
                o.len() <= 6
                    && o.keys().all(|k| {
                        matches!(
                            k.as_str(),
                            DUAL_SENSE
                                | DUAL_SHOCK_4
                                | "mangoHud"
                                | "gamescope"
                                | "gamescopeArgs"
                                | "launchOptions"
                        )
                    })
            })
            .ok_or_else(|| invalid("Invalid game launch tools."))?;
        let boolean = |key: &str| -> io::Result<bool> {
            match object.get(key) {
                None => Ok(false),
                Some(value) => value
                    .as_bool()
                    .ok_or_else(|| invalid("Invalid game launch tool switch.")),
            }
        };
        let text = |key: &str| -> io::Result<&str> {
            match object.get(key) {
                None => Ok(""),
                Some(value) => value
                    .as_str()
                    .ok_or_else(|| invalid("Invalid game launch options.")),
            }
        };
        let mut words = words(text("launchOptions")?)?;
        let marker = words.iter().position(|w| w == "%command%");
        if words
            .iter()
            .enumerate()
            .any(|(i, w)| w.contains("%command%") && Some(i) != marker)
        {
            return Err(invalid("Use %command% only once, as a separate word."));
        }
        let game_args = marker
            .map(|index| words.split_off(index + 1))
            .unwrap_or_default();
        if marker.is_some() {
            words.pop();
        }
        let mut environment = BTreeMap::new();
        let mut count = 0;
        for word in &words {
            let Some((key, value)) = word.split_once('=') else {
                break;
            };
            if !name(key) {
                break;
            }
            if managed(key) {
                return Err(invalid("A prefix/session identity variable is managed by Nexus and cannot be overridden."));
            }
            environment.insert(key.into(), value.into());
            count += 1;
        }
        words.drain(..count);
        let gamescope_args = self::words(text("gamescopeArgs")?)?;
        if gamescope_args
            .iter()
            .any(|w| w == "--" || w.contains("%command%"))
        {
            return Err(invalid(
                "Gamescope options must not include -- or %command%; Nexus adds the game command.",
            ));
        }
        Ok(Self {
            environment,
            custom: words,
            game_args,
            gamescope_args,
            gamescope: boolean("gamescope")?,
            mango: boolean("mangoHud")?,
            dual_sense: ControllerMode::from_saved(object.get(DUAL_SENSE))?,
            dual_shock: ControllerMode::from_saved(object.get(DUAL_SHOCK_4))?,
        })
    }
    pub(crate) fn manual_controller_id(&self) -> bool {
        // Wine reads the narrow setting in the (case-insensitive) Windows
        // environment. Winebus reads its own Unix option before XInput and
        // considers any value not starting with '0' enabled, even empty.
        self.environment.keys().any(|k| k.eq_ignore_ascii_case(XINPUT_STEAM_XBOX))
            || self.environment.get("PROTON_SPOOF_STEAMINPUT_VIDPID").is_some_and(|v| !v.starts_with('0'))
    }

    pub(crate) fn apply_xbox_compatibility(&mut self, game: &Value, supported: impl FnOnce() -> bool) -> Option<&'static str> {
        if game["xboxControllerCompatibility"] != true || self.manual_controller_id() {
            return None;
        }
        if !supported() {
            return Some("Xbox Controller Compatibility could not be verified for this runtime. The game will start without this setting. Update the runtime to use it.");
        }
        self.environment.insert(XINPUT_STEAM_XBOX.into(), "1".into());
        None
    }

    pub fn nondefault(&self) -> bool {
        !self.environment.is_empty()
            || !self.custom.is_empty()
            || !self.game_args.is_empty()
            || self.gamescope
            || self.mango
            || self.dual_sense.enabled(false)
            || self.dual_shock.enabled(false)
    }
    #[cfg(test)]
    pub fn capture(self, cwd: &Path, overlay: bool) -> io::Result<Captured> {
        self.capture_with_controller_defaults(cwd, overlay, &Value::Null)
    }

    pub(crate) fn capture_with_controller_defaults(mut self, cwd: &Path, overlay: bool, settings: &Value) -> io::Result<Captured> {
        let dual_sense = self.dual_sense.enabled(settings[DUAL_SENSE].as_bool() == Some(true));
        let dual_shock = self.dual_shock.enabled(settings[DUAL_SHOCK_4].as_bool() == Some(true));
        let path = std::env::var("NEXUS_GAME_PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
        let explicit_preload = self.environment.contains_key("LD_PRELOAD");
        if !explicit_preload {
            if let Ok(value) = std::env::var("NEXUS_GAME_LD_PRELOAD") {
                if !value.is_empty() {
                    self.environment.insert("LD_PRELOAD".into(), value);
                }
            }
        }
        if !self.environment.contains_key("PROTON_DISABLE_HIDRAW") {
            if let Ok(value) = std::env::var("NEXUS_GAME_PROTON_DISABLE_HIDRAW") {
                self.environment
                    .insert("PROTON_DISABLE_HIDRAW".into(), value);
            }
        }
        if dual_sense || dual_shock {
            let disabled = self
                .environment
                .get("PROTON_DISABLE_HIDRAW")
                .cloned()
                .or_else(|| std::env::var("NEXUS_GAME_PROTON_DISABLE_HIDRAW").ok())
                .unwrap_or_default();
            if disabled == "1" {
                self.environment
                    .insert("PROTON_DISABLE_HIDRAW".into(), disabled);
            } else {
                let mut parts = if disabled == "0" {
                    Vec::new()
                } else {
                    disabled
                        .split(|c: char| c == ',' || c.is_whitespace())
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                };
                for device in [
                    dual_sense.then_some("0x054c/0x0ce6"),
                    dual_shock.then_some("0x054c/0x05c4"),
                    dual_shock.then_some("0x054c/0x09cc"),
                    dual_shock.then_some("0x054c/0x0ba0"),
                ]
                .into_iter()
                .flatten()
                {
                    if !parts.iter().any(|p| p.eq_ignore_ascii_case(device)) {
                        parts.push(device.into());
                    }
                }
                self.environment
                    .insert("PROTON_DISABLE_HIDRAW".into(), parts.join(","));
            }
        }
        let mut prefix = Vec::new();
        if let Some(command) = self.custom.first() {
            prefix.push(resolve(command, &path, cwd)?.to_string_lossy().into_owned());
            prefix.extend(self.custom.into_iter().skip(1));
        }
        if self.gamescope {
            prefix.push(
                resolve("gamescope", &path, cwd)?
                    .to_string_lossy()
                    .into_owned(),
            );
            prefix.extend(self.gamescope_args);
            if self.mango {
                resolve("mangoapp", &path, cwd)?;
                prefix.push("--mangoapp".into());
            }
            prefix.push("--".into());
        } else if self.mango {
            prefix.push(
                resolve("mangohud", &path, cwd)?
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        let shell = if overlay && !explicit_preload {
            resolve("sh", &path, cwd)?
        } else {
            PathBuf::from("/bin/sh")
        };
        Ok(Captured {
            environment: self.environment,
            prefix,
            game_args: self.game_args,
            explicit_preload,
            shell,
            search_path: path,
        })
    }
}
fn absolute(cwd: &Path, path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_owned()
    } else {
        cwd.join(path)
    };
    let mut result = PathBuf::new();
    for part in joined.components() {
        match part {
            std::path::Component::ParentDir => {
                result.pop();
            }
            std::path::Component::CurDir => (),
            part => result.push(part.as_os_str()),
        }
    }
    result
}
fn resolve(command: &str, path: &str, cwd: &Path) -> io::Result<PathBuf> {
    let candidates = if command.contains('/') {
        vec![absolute(cwd, Path::new(command))]
    } else {
        path.split(':')
            .filter(|s| !s.is_empty())
            .map(|dir| absolute(cwd, &Path::new(dir).join(command)))
            .collect()
    };
    candidates.into_iter().find(|p|std::fs::metadata(p).is_ok_and(|m|m.is_file()&&m.permissions().mode()&0o111!=0)&&nix::unistd::access(p,nix::unistd::AccessFlags::X_OK).is_ok()).ok_or_else(||invalid("A launch tool was not found or is not executable. Install it or disable it in this game's settings."))
}
#[derive(Clone)]
pub(crate) struct Captured {
    pub environment: BTreeMap<String, String>,
    prefix: Vec<String>,
    game_args: Vec<String>,
    pub explicit_preload: bool,
    shell: PathBuf,
    search_path: String,
}
impl Captured {
    pub fn value(&self) -> Value {
        json!({"environment":self.environment,"prefix":self.prefix,"gameArgs":self.game_args,"explicitPreload":self.explicit_preload,"shell":self.shell,"searchPath":self.search_path})
    }
    pub fn from_value(value: &Value) -> io::Result<Self> {
        let object = value
            .as_object()
            .filter(|o| {
                o.len() == 6
                    && o.keys().all(|k| {
                        matches!(
                            k.as_str(),
                            "environment"
                                | "prefix"
                                | "gameArgs"
                                | "explicitPreload"
                                | "shell"
                                | "searchPath"
                        )
                    })
            })
            .ok_or_else(|| invalid("Invalid captured game tools."))?;
        let _ = object;
        let text = |v: &Value| -> io::Result<String> {
            v.as_str()
                .filter(|s| s.len() <= 32768 && !s.contains(['\0', '\r', '\n']))
                .map(str::to_owned)
                .ok_or_else(|| invalid("Invalid captured game tool input."))
        };
        let environment = value["environment"]
            .as_object()
            .filter(|o| o.len() <= 1024)
            .ok_or_else(|| invalid("Invalid captured game environment."))?
            .iter()
            .map(|(k, v)| {
                if !name(k) || managed(k) {
                    return Err(invalid("Invalid captured managed environment."));
                }
                Ok((k.clone(), text(v)?))
            })
            .collect::<io::Result<BTreeMap<_, _>>>()?;
        let vector = |key: &str| -> io::Result<Vec<String>> {
            value[key]
                .as_array()
                .filter(|a| a.len() <= 2048)
                .ok_or_else(|| invalid("Invalid captured game argv."))?
                .iter()
                .map(text)
                .collect()
        };
        let prefix = vector("prefix")?;
        if prefix.first().is_some_and(|p| !Path::new(p).is_absolute()) {
            return Err(invalid("Invalid captured launch tool path."));
        }
        let shell = PathBuf::from(text(&value["shell"])?);
        if !shell.is_absolute() {
            return Err(invalid("Invalid captured shell path."));
        }
        Ok(Self {
            environment,
            prefix,
            game_args: vector("gameArgs")?,
            explicit_preload: value["explicitPreload"]
                .as_bool()
                .ok_or_else(|| invalid("Invalid captured preload choice."))?,
            shell,
            search_path: text(&value["searchPath"])?,
        })
    }
    pub fn apply_environment(&self, command: &mut Command) {
        if !self.environment.contains_key("PATH") {
            let base = command
                .get_envs()
                .find(|(key, _)| *key == std::ffi::OsStr::new("PATH"))
                .and_then(|(_, value)| value.map(std::ffi::OsStr::to_os_string));
            let mut path = base.unwrap_or_else(|| OsString::from("/usr/bin:/bin"));
            if !self.search_path.is_empty() {
                path.push(":");
                path.push(&self.search_path);
            }
            command.env("PATH", path);
        }
        command.envs(&self.environment);
    }
    #[cfg(test)]
    pub fn command(&self, proton: &Path, args: Vec<OsString>, overlay: &[PathBuf]) -> Command {
        self.wrapped(&[], proton, args, overlay)
    }
    pub(crate) fn wrapped(&self, container: &[OsString], proton: &Path, args: Vec<OsString>, overlay: &[PathBuf]) -> Command {
        let mut words: Vec<OsString> = self.prefix.iter().map(OsString::from).collect();
        words.extend_from_slice(container);
        if !self.explicit_preload && !overlay.is_empty() {
            words.extend([
                if container.is_empty() { self.shell.as_os_str().to_owned() } else { "/bin/sh".into() },
                "-c".into(),
                OVERLAY.into(),
                "nexus-steam-game".into(),
                overlay.len().to_string().into(),
            ]);
            words.extend(overlay.iter().map(|p| p.as_os_str().to_owned()));
        }
        words.push(proton.as_os_str().to_owned());
        words.extend(args);
        words.extend(self.game_args.iter().map(OsString::from));
        let mut command = Command::new(&words[0]);
        command.args(&words[1..]);
        command
    }
}
const OVERLAY:&str="set -f\nnexus_count=$1\nshift\nnexus_preload=${LD_PRELOAD-}\nwhile [ \"$nexus_count\" -gt 0 ]; do\n nexus_library=$1\n shift\n nexus_present=\n nexus_saved_ifs=$IFS\n IFS=' :'\n for nexus_entry in $nexus_preload; do [ \"$nexus_entry\" != \"$nexus_library\" ] || nexus_present=1; done\n IFS=$nexus_saved_ifs\n if [ -z \"$nexus_present\" ]; then nexus_preload=${nexus_preload:+$nexus_preload:}$nexus_library; fi\n nexus_count=$((nexus_count - 1))\ndone\nexport LD_PRELOAD=\"$nexus_preload\"\nexec \"$@\"";
pub(crate) fn forward(command: &mut Command) {
    for (source, target) in [
        ("PATH", "NEXUS_GAME_PATH"),
        ("LD_PRELOAD", "NEXUS_GAME_LD_PRELOAD"),
        ("PROTON_DISABLE_HIDRAW", "NEXUS_GAME_PROTON_DISABLE_HIDRAW"),
    ] {
        if let Ok(value) = std::env::var(source) {
            if !value.is_empty() && value.len() <= 32768 && !value.contains(['\0', '\r', '\n']) {
                command.env(target, value);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xbox_id_opt_in_is_launch_scoped_and_manual_assignments_win() {
        let cwd = std::env::current_dir().unwrap();
        let broad = "PROTON_SPOOF_STEAMINPUT_VIDPID";
        let on = json!({"xboxControllerCompatibility":true});
        let mut unsupported = Options::default();
        let warning = unsupported.apply_xbox_compatibility(&on, || false).unwrap();
        assert_eq!(crate::i18n::t("en", "controllers.xbox_runtime", &[]), warning);
        assert_eq!(crate::i18n::message("cs", warning), crate::i18n::t("cs", "controllers.xbox_runtime", &[]));
        assert!(unsupported.environment.is_empty());
        for (game, manual, narrow, full) in [
            (on.clone(), "", Some("1"), None),
            (json!({}), "", None, None),
            (json!({"xboxControllerCompatibility":false}), "PROTON_SPOOF_STEAMINPUT_VIDPID=1", None, Some("1")),
            (on.clone(), "PROTON_SPOOF_STEAMINPUT_VIDPID=1", None, Some("1")),
            (on.clone(), "PROTON_SPOOF_STEAMINPUT_VIDPID=0", Some("1"), Some("0")),
            (on.clone(), "NEXUS_XINPUT_STEAM_XBOX=0", Some("0"), None),
            (json!({}), "NEXUS_XINPUT_STEAM_XBOX=1", Some("1"), None),
        ] {
            let mut options = Options::parse(&json!({"launchOptions":format!("{manual} TEST=keep %command% '--a b'")})).unwrap();
            let manual_id = options.manual_controller_id();
            assert!(options.apply_xbox_compatibility(&game, || {
                assert!(game["xboxControllerCompatibility"] == true && !manual_id);
                true
            }).is_none());
            let captured = options.capture(&cwd, false).unwrap();
            let saved = Captured::from_value(&captured.value()).unwrap();
            assert_eq!(saved.environment.get(XINPUT_STEAM_XBOX).map(String::as_str), narrow);
            assert_eq!(saved.environment.get(broad).map(String::as_str), full);
            assert_eq!(saved.environment["TEST"], "keep");
            assert_eq!(saved.game_args, ["--a b"]);
        }
    }

    #[test]
    fn hdr_switch_keeps_other_launch_options() {
        assert_eq!(with_hdr("", true), "PROTON_ENABLE_WAYLAND=1 DXVK_HDR=1 %command%");
        for original in ["", "MANGOHUD=1 %command% -windowed", "gamemoderun %command%", "NAME=\"two words\" %command%"] {
            let on = with_hdr(original, true);
            assert!(has_hdr(&on) && !has_hdr(original), "{on}");
            assert_eq!(with_hdr(&on, true), on);
            assert_eq!(with_hdr(&on, false), original);
            Options::parse(&serde_json::json!({"launchOptions": on})).unwrap();
        }
        assert_eq!(with_hdr("DXVK_HDR=0 A=1 %command%", true), "PROTON_ENABLE_WAYLAND=1 DXVK_HDR=1 A=1 %command%");
        assert!(!has_hdr("%command% PROTON_ENABLE_WAYLAND=1 DXVK_HDR=1"));
    }

    #[test]
    fn overlay_is_merged_after_custom_preload_and_explicit_empty_is_an_opt_out() {
        let cwd = std::env::current_dir().unwrap();
        let overlay = vec![
            PathBuf::from("/fixture/steam64.so"),
            PathBuf::from("/fixture/steam32.so"),
        ];
        let captured = Options::parse(
            &json!({"launchOptions":"/usr/bin/env LD_PRELOAD=/fixture/tool.so %command%"}),
        )
        .unwrap()
        .capture(&cwd, true)
        .unwrap();
        let mut command = captured.command(
            Path::new("/bin/sh"),
            vec!["-c".into(), "printf '%s' \"${LD_PRELOAD-}\"".into()],
            &overlay,
        );
        command.env_clear();
        captured.apply_environment(&mut command);
        let result = command.output().unwrap();
        assert!(result.status.success());
        assert_eq!(
            result.stdout,
            b"/fixture/tool.so:/fixture/steam64.so:/fixture/steam32.so"
        );
        let captured = Options::parse(&json!({"launchOptions":"LD_PRELOAD= %command%"}))
            .unwrap()
            .capture(&cwd, true)
            .unwrap();
        let mut command = captured.command(
            Path::new("/bin/sh"),
            vec!["-c".into(), "printf '%s' \"${LD_PRELOAD-}\"".into()],
            &overlay,
        );
        command.env_clear();
        captured.apply_environment(&mut command);
        let result = command.output().unwrap();
        assert!(result.status.success());
        assert!(result.stdout.is_empty());
    }
    #[test]
    fn controller_defaults_and_game_overrides_reach_only_the_captured_game_command() {
        let cwd = std::env::current_dir().unwrap();
        let cases = [
            (Value::Null, json!({}), ""),
            (json!({"dualSenseCompatibility":false}), json!({"dualSenseCompatibility":true}), "0x054c/0x0ce6"),
            (json!({"dualShock4Compatibility":"default"}), json!({"dualShock4Compatibility":true}), "0x054c/0x05c4,0x054c/0x09cc,0x054c/0x0ba0"),
            (json!({"dualSenseCompatibility":true,"dualShock4Compatibility":"disabled"}), json!({"dualSenseCompatibility":false,"dualShock4Compatibility":true}), "0x054c/0x0ce6"),
            (json!({"dualSenseCompatibility":"disabled","dualShock4Compatibility":"enabled"}), json!({"dualSenseCompatibility":true}), "0x054c/0x05c4,0x054c/0x09cc,0x054c/0x0ba0"),
            (json!({"dualSenseCompatibility":"disabled","dualShock4Compatibility":"disabled"}), json!({"dualSenseCompatibility":true,"dualShock4Compatibility":true}), ""),
            (Value::Null, json!({"dualSenseCompatibility":"true"}), ""),
            (json!({"launchOptions":"PROTON_DISABLE_HIDRAW=0x054C/0x09CC,0x1234/0x5678 %command%"}), json!({"dualSenseCompatibility":true,"dualShock4Compatibility":true}), "0x054C/0x09CC,0x1234/0x5678,0x054c/0x0ce6,0x054c/0x05c4,0x054c/0x0ba0"),
            (json!({"launchOptions":"PROTON_DISABLE_HIDRAW=1 %command%"}), json!({"dualShock4Compatibility":true}), "1"),
            (json!({"dualShock4Compatibility":"disabled","launchOptions":"PROTON_DISABLE_HIDRAW=0x1234/0x5678 %command%"}), json!({"dualShock4Compatibility":true}), "0x1234/0x5678"),
        ];
        for (tools, settings, expected) in cases {
            let captured = Options::parse(&tools).unwrap().capture_with_controller_defaults(&cwd, false, &settings).unwrap();
            let captured = Captured::from_value(&captured.value()).unwrap();
            let mut command = captured.command(Path::new("/bin/sh"), vec!["-c".into(), "printf %s \"${PROTON_DISABLE_HIDRAW-}\"".into()], &[]);
            command.env_clear();
            captured.apply_environment(&mut command);
            let output = command.output().unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, expected.as_bytes(), "{tools} with {settings}");
        }
    }
    #[test]
    fn literal_pipeline_preserves_game_argv_and_rejects_managed_identity() {
        for bad in [
            "echo a | other",
            "WINEPREFIX=/other %command%",
            "XODUS_BRIDGE_KEY=x %command%",
            "NEXUS_RUST_SESSION_CONTEXT=x %command%",
            "NEXUS_INVITE_PORT=1337 %command%",
            "NEXUS_INVITE_KEY=x %command%",
            "NEXUS_GUIDE_SESSION=x %command%",
            "NEXUS_DESKTOP_GUIDE_SESSION=x %command%",
            "%command% %command%",
            "abc%command%",
            "'unterminated",
        ] {
            assert!(Options::parse(&json!({"launchOptions":bad})).is_err());
        }
        let cwd = std::env::current_dir().unwrap();
        let options=Options::parse(&json!({"launchOptions":"TRACE='literal $HOME' %command% '--literal=$(not-executed)' ''","dualShock4Compatibility":true})).unwrap();
        let captured = options.capture(&cwd, false).unwrap();
        let captured = Captured::from_value(&captured.value()).unwrap();
        let mut command = captured.command(
            Path::new("/bin/sh"),
            vec![
                "-c".into(),
                "printf '%s\\n' \"$TRACE\" \"$PROTON_DISABLE_HIDRAW\" \"$@\"".into(),
                "fixture".into(),
                "game-original".into(),
            ],
            &[],
        );
        command.env_clear().envs(&captured.environment);
        let result = command.output().unwrap();
        assert!(result.status.success());
        let output = String::from_utf8(result.stdout).unwrap();
        assert_eq!(output,"literal $HOME\n0x054c/0x05c4,0x054c/0x09cc,0x054c/0x0ba0\ngame-original\n--literal=$(not-executed)\n\n");
        let empty = Options::parse(&json!({"launchOptions":"LD_PRELOAD= %command%"}))
            .unwrap()
            .capture(&cwd, false)
            .unwrap();
        assert!(empty.explicit_preload);
        assert_eq!(
            empty.environment.get("LD_PRELOAD").map(String::as_str),
            Some("")
        );
    }
}
