//! System KDE dialog (GTK fallback) for installed sign-in adapters.
//! Neither picker opens a URL, runs a desktop Exec line, or changes defaults.
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use serde_json::{Value, json};
use std::{
    ffi::{CString, c_char, c_void},
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    process::{Child, Command, Stdio},
};

const KDIALOG: &str = "/usr/bin/kdialog";
const PICKER_MODE: &str = "NEXUS_BROWSER_PICKER_KDE";
const PICKER_LANGUAGE: &str = "NEXUS_BROWSER_PICKER_LANGUAGE";
const MAX_REPLY: u64 = 16_384;
const MAX_KDE_CHOICES: usize = 3_000;
const KDE_CHOICES: &[u8] = b"nexus-kde-v1 ";
const GTK_FALLBACK: &[u8] = b"nexus-gtk-fallback-v1\n";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Picker {
    Kde,
    Gtk,
}
fn picker(desktop: Option<&str>, trusted_kdialog: bool) -> Picker {
    if trusted_kdialog
        && desktop.is_some_and(|s| {
            s.split(':')
                .any(|part| part.eq_ignore_ascii_case("KDE") || part.eq_ignore_ascii_case("Plasma"))
        })
    {
        Picker::Kde
    } else {
        Picker::Gtk
    }
}
fn kdialog() -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(KDIALOG)?;
    let m = file.metadata()?;
    if !m.is_file() || m.uid() != 0 || m.mode() & 0o022 != 0 || m.mode() & 0o111 == 0 {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(file)
}

pub(crate) struct Chooser {
    child: Child,
    picker: Picker,
}
impl Chooser {
    pub(crate) fn start(language: &str) -> io::Result<Self> {
        let picker = picker(
            std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref(),
            kdialog().is_ok(),
        );
        let mut command = picker_command(
            &std::env::current_exe()?,
            picker,
            language,
        );
        let chooser = Self {
            child: command.spawn()?,
            picker,
        };
        let pipe = chooser
            .child
            .stdout
            .as_ref()
            .ok_or_else(|| io::Error::other("Missing chooser output"))?;
        nonblocking(pipe)?;
        Ok(chooser)
    }
    pub(crate) fn poll(&mut self) -> Option<Result<Option<String>, &'static str>> {
        let status = match self.child.try_wait() {
            Ok(Some(s)) => s,
            Ok(None) => return None,
            Err(_) => return Some(Err("The native browser chooser could not be observed.")),
        };
        Some((|| {
            let mut raw = Vec::new();
            self.child
                .stdout
                .take()
                .ok_or("The native chooser returned no result.")?
                .take(MAX_REPLY + 1)
                .read_to_end(&mut raw)
                .map_err(|_| "The native chooser result could not be read.")?;
            decode(self.picker, status.code(), &raw)
        })())
    }
}
fn nonblocking(pipe: impl AsFd) -> io::Result<()> {
    let pipe = pipe.as_fd();
    let flags = fcntl(pipe.as_raw_fd(), FcntlArg::F_GETFL).map_err(io::Error::from)?;
    fcntl(
        pipe.as_raw_fd(),
        FcntlArg::F_SETFL(OFlag::from_bits_retain(flags) | OFlag::O_NONBLOCK),
    )
    .map_err(io::Error::from)?;
    Ok(())
}
impl Drop for Chooser {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}


fn picker_command(
    executable: &std::path::Path,
    picker: Picker,
    language: &str,
) -> Command {
    let mut command = Command::new(executable);
    command
        .arg("--native-browser-picker")
        .env_clear()
        .env(PICKER_LANGUAGE, supported_language(language))
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if picker == Picker::Kde {
        command.env(PICKER_MODE, "1");
    }
    // Desktop application metadata and toolkit settings, not the browser profile.
    for key in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_DATA_DIRS",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_TYPE",
        "LANG",
        "LC_MESSAGES",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

fn supported_language(language: &str) -> &str {
    if crate::i18n::interface_languages().contains(&language) {
        language
    } else {
        "en"
    }
}

fn toolkit_language(language: &str) -> String {
    supported_language(language).replace('-', "_")
}

struct PickerText {
    title: String,
    prompt: String,
    empty: String,
    cancel: String,
    select: String,
}

impl PickerText {
    fn new(language: &str) -> Self {
        let lang = crate::i18n::Lang::new(supported_language(language));
        Self {
            title: lang.t("native.choose_sign_in_browser_855ddfd516"),
            prompt: lang.t("native.choose_an_installed_sign_in_browser_0e542132ad"),
            empty: lang.t("native.no_supported_sign_in_browser_found_install_b49a5115df"),
            cancel: lang.t("ui.cancel_19766ed"),
            select: lang.t("native.select_2a78025de6"),
        }
    }
}

pub(crate) fn entry() -> i32 {
    let language = std::env::var(PICKER_LANGUAGE).unwrap_or_default();
    let text = PickerText::new(&language);
    if std::env::var(PICKER_MODE).as_deref() == Ok("1") {
        let rows = crate::core_login_browser::picker_options();
        let choices = rows.iter().map(|(_, key)| key).collect::<Vec<_>>();
        let Ok(payload) = serde_json::to_vec(&choices) else {
            return 2;
        };
        if payload.len() > MAX_KDE_CHOICES {
            return 2;
        }
        {
            let mut out = io::stdout().lock();
            if out
                .write_all(KDE_CHOICES)
                .and_then(|_| out.write_all(&payload))
                .and_then(|_| out.write_all(b"\n"))
                .and_then(|_| out.flush())
                .is_err()
            {
                return 2;
            }
        }
        // Replacing the helper means dropping it also closes the KDE dialog.
        if let Ok(binary) = kdialog() {
            let mut command = Command::new(format!("/proc/self/fd/{}", binary.as_raw_fd()));
            let _ = command
                .arg0(KDIALOG)
                .env_remove(PICKER_MODE)
                .env_remove(PICKER_LANGUAGE)
                .env("LANGUAGE", toolkit_language(&language))
                .args(kde_args(&rows, &text))
                .exec();
        }
        // Only a failed exec (no KDE window ever started) can go to GTK.
        if io::stdout().write_all(GTK_FALLBACK).is_err() {
            return 2;
        }
    }
    match unsafe { native(&text) } {
        Ok(Some(id)) => {
            println!("{}", json!({"selected":id}));
            0
        }
        Ok(None) => {
            println!("{}", json!({"cancelled":true}));
            0
        }
        Err(()) => {
            println!("{}", json!({"error":"native-chooser-unavailable"}));
            2
        }
    }
}

fn kde_args<'a>(rows: &'a [(String, String)], text: &'a PickerText) -> Vec<&'a str> {
    let mut args = vec!["--title", text.title.as_str()];
    if rows.is_empty() {
        args.extend([
            "--sorry",
            text.empty.as_str(),
        ]);
    } else {
        args.extend([
            "--ok-label",
            text.select.as_str(),
            "--cancel-label",
            text.cancel.as_str(),
            "--menu",
            text.prompt.as_str(),
            "--",
        ]);
        for (label, id) in rows {
            args.extend([id.as_str(), label.as_str()]);
        }
    }
    args
}

fn decode(picker: Picker, status: Option<i32>, raw: &[u8]) -> Result<Option<String>, &'static str> {
    const INVALID: &str = "The native chooser returned an invalid result.";
    if raw.len() as u64 > MAX_REPLY {
        return Err(INVALID);
    }
    if status != Some(0) && !(picker == Picker::Kde && status == Some(1)) {
        return Err("The native application chooser is unavailable on this desktop.");
    }
    if picker == Picker::Gtk {
        return decode_gtk(raw);
    }
    let raw = raw.strip_prefix(KDE_CHOICES).ok_or(INVALID)?;
    let boundary = raw
        .iter()
        .position(|b| *b == b'\n')
        .filter(|n| *n <= MAX_KDE_CHOICES)
        .ok_or(INVALID)?;
    let offered: Vec<String> = serde_json::from_slice(&raw[..boundary]).map_err(|_| INVALID)?;
    if offered.iter().any(|id| !valid_key(id) || !id.contains(':')) {
        return Err(INVALID);
    }
    let response = &raw[boundary + 1..];
    if response.is_empty() {
        return Ok(None);
    }
    if status != Some(0) {
        return Err(INVALID);
    }
    let selected = if let Some(fallback) = response.strip_prefix(GTK_FALLBACK) {
        decode_gtk(fallback)?
    } else {
        let id = std::str::from_utf8(response)
            .map_err(|_| INVALID)?
            .strip_suffix('\n')
            .ok_or(INVALID)?;
        Some(id.to_owned())
    };
    if selected.as_ref().is_some_and(|id| !offered.contains(id)) {
        return Err(INVALID);
    }
    Ok(selected)
}
fn valid_key(id: &str) -> bool {
    id.len() <= 160 && crate::core_login_browser::known_key(id)
}
fn decode_gtk(raw: &[u8]) -> Result<Option<String>, &'static str> {
    const INVALID: &str = "The native chooser returned an invalid result.";
    let reply: Value = serde_json::from_slice(raw).map_err(|_| INVALID)?;
    if reply["cancelled"] == true {
        return Ok(None);
    }
    let id = reply["selected"].as_str().ok_or(INVALID)?;
    if !valid_key(id) {
        return Err("The native chooser returned an invalid browser identity.");
    }
    Ok(Some(id.to_owned()))
}

// GTK is optional and dynamically loaded from the installed system. Keeping it
// in a separate process avoids mixing GTK and Slint event loops or bundling GTK.
fn button_text(value: &str) -> Result<CString, ()> {
    CString::new(format!("_{}", value.replace('_', "__"))).map_err(|_| ())
}

unsafe fn native(text: &PickerText) -> Result<Option<String>, ()> {
    let title_text = CString::new(text.title.as_str()).map_err(|_| ())?;
    let prompt_text = CString::new(text.prompt.as_str()).map_err(|_| ())?;
    let empty_text = CString::new(text.empty.as_str()).map_err(|_| ())?;
    let cancel_text = button_text(&text.cancel)?;
    let select_text = button_text(&text.select)?;
    // GTK registers GLib types/callbacks: retain it until this helper exits.
    let lib =
        std::mem::ManuallyDrop::new(libloading::Library::new("libgtk-3.so.0").map_err(|_| ())?);
    macro_rules! symbol {
        ($name:literal,$ty:ty) => {
            *lib.get::<$ty>(concat!($name, "\0").as_bytes())
                .map_err(|_| ())?
        };
    }
    let init = symbol!(
        "gtk_init_check",
        unsafe extern "C" fn(*mut i32, *mut *mut *mut c_char) -> i32
    );
    let create = symbol!("gtk_dialog_new", unsafe extern "C" fn() -> *mut c_void);
    let create_chooser = symbol!(
        "gtk_combo_box_text_new",
        unsafe extern "C" fn() -> *mut c_void
    );
    let append = symbol!(
        "gtk_combo_box_text_append_text",
        unsafe extern "C" fn(*mut c_void, *const c_char)
    );
    let active = symbol!(
        "gtk_combo_box_get_active",
        unsafe extern "C" fn(*mut c_void) -> i32
    );
    let set_active = symbol!(
        "gtk_combo_box_set_active",
        unsafe extern "C" fn(*mut c_void, i32)
    );
    let title = symbol!(
        "gtk_window_set_title",
        unsafe extern "C" fn(*mut c_void, *const c_char)
    );
    let modal = symbol!(
        "gtk_window_set_modal",
        unsafe extern "C" fn(*mut c_void, i32)
    );
    let size = symbol!(
        "gtk_window_set_default_size",
        unsafe extern "C" fn(*mut c_void, i32, i32)
    );
    let content = symbol!(
        "gtk_dialog_get_content_area",
        unsafe extern "C" fn(*mut c_void) -> *mut c_void
    );
    let pack = symbol!(
        "gtk_box_pack_start",
        unsafe extern "C" fn(*mut c_void, *mut c_void, i32, i32, u32)
    );
    let label = symbol!(
        "gtk_label_new",
        unsafe extern "C" fn(*const c_char) -> *mut c_void
    );
    let button = symbol!(
        "gtk_dialog_add_button",
        unsafe extern "C" fn(*mut c_void, *const c_char, i32) -> *mut c_void
    );
    let show_all = symbol!("gtk_widget_show_all", unsafe extern "C" fn(*mut c_void));
    let run = symbol!("gtk_dialog_run", unsafe extern "C" fn(*mut c_void) -> i32);
    let destroy = symbol!("gtk_widget_destroy", unsafe extern "C" fn(*mut c_void));
    if init(std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
        return Err(());
    }
    let dialog = create();
    if dialog.is_null() {
        return Err(());
    }
    title(dialog, title_text.as_ptr());
    modal(dialog, 1);
    size(dialog, 480, 140);
    let rows = crate::core_login_browser::picker_options();
    let chooser = create_chooser();
    if chooser.is_null() {
        destroy(dialog);
        return Err(());
    }
    let area = content(dialog);
    button(dialog, cancel_text.as_ptr(), -6);
    if rows.is_empty() {
        pack(
            area,
            label(empty_text.as_ptr()),
            0,
            0,
            10,
        );
        pack(area, chooser, 0, 0, 0);
    } else {
        pack(
            area,
            label(prompt_text.as_ptr()),
            0,
            0,
            10,
        );
        pack(area, chooser, 0, 0, 6);
        for (name, _) in &rows {
            append(
                chooser,
                CString::new(name.as_str()).map_err(|_| ())?.as_ptr(),
            );
        }
        set_active(chooser, 0);
        button(dialog, select_text.as_ptr(), -5);
    }
    show_all(dialog);
    let response = run(dialog);
    let selected = if response == -5 {
        rows.get(active(chooser) as usize)
            .map(|(_, id)| Some(id.clone()))
            .ok_or(())
    } else {
        Ok(None)
    };
    destroy(dialog);
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_command_passes_validated_interface_language() {
        for mode in [Picker::Kde, Picker::Gtk] {
            for (requested, expected) in [
                ("pl-PL", "pl-PL"),
                ("cs", "cs"),
                ("de", "de"),
                ("en", "en"),
                ("xx-YY", "en"),
                ("", "en"),
            ] {
                let executable =
                    std::path::Path::new("/inert/nexus");

                let command =
                    picker_command(executable, mode, requested);

                assert_eq!(
                    command.get_program(),
                    executable.as_os_str()
                );

                assert_eq!(
                    command.get_args().collect::<Vec<_>>(),
                    vec![std::ffi::OsStr::new("--native-browser-picker")]
                );

                let env = command.get_envs()
                    .collect::<std::collections::BTreeMap<_, _>>();

                assert_eq!(
                    env.get(std::ffi::OsStr::new(PICKER_LANGUAGE)),
                    Some(&Some(std::ffi::OsStr::new(expected)))
                );

                if mode == Picker::Kde {
                    assert_eq!(
                        env.get(std::ffi::OsStr::new(PICKER_MODE)),
                        Some(&Some(std::ffi::OsStr::new("1")))
                    );
                } else {
                    assert!(!env.contains_key(
                        std::ffi::OsStr::new(PICKER_MODE)
                    ));
                }
            }
        }
    }

    #[test]
    fn picker_language_accepts_only_shipped_catalogs() {
        for language in crate::i18n::interface_languages() {
            assert_eq!(supported_language(language), language);
        }

        for language in ["", "system", "xx-YY", "pl", "PL-pl", "en\n"] {
            assert_eq!(supported_language(language), "en");
        }

        let fallback = PickerText::new("xx-YY");
        let english = PickerText::new("en");

        assert_eq!(fallback.title, english.title);
        assert_eq!(fallback.prompt, english.prompt);
        assert_eq!(fallback.empty, english.empty);
        assert_eq!(fallback.cancel, english.cancel);
        assert_eq!(fallback.select, english.select);
    }

    #[test]
    fn localized_kde_text_preserves_choice_arguments() {
        let text = PickerText {
            title: "Wybierz przeglądarkę".into(),
            prompt: "Wybierz zainstalowaną przeglądarkę.".into(),
            empty: "Nie znaleziono przeglądarki.".into(),
            cancel: "Anuluj".into(),
            select: "Wybierz".into(),
        };

        let rows = [
            ("Firefox".into(), "native:firefox:0".into()),
        ];

        assert_eq!(
            kde_args(&rows, &text),
            [
                "--title",
                "Wybierz przeglądarkę",
                "--ok-label",
                "Wybierz",
                "--cancel-label",
                "Anuluj",
                "--menu",
                "Wybierz zainstalowaną przeglądarkę.",
                "--",
                "native:firefox:0",
                "Firefox"
            ]
        );

        assert_eq!(
            kde_args(&[], &text),
            [
                "--title",
                "Wybierz przeglądarkę",
                "--sorry",
                "Nie znaleziono przeglądarki."
            ]
        );
    }

    #[test]
    fn gtk_button_text_preserves_unicode_and_mnemonics() {
        for (value, expected) in [
            ("Cancel", "_Cancel"),
            ("Select", "_Select"),
            ("Anuluj", "_Anuluj"),
            ("Wybierz", "_Wybierz"),
            ("選択", "_選択"),
            ("Zrušit", "_Zrušit"),
            ("A_B", "_A__B"),
        ] {
            let actual = button_text(value).unwrap();
            assert_eq!(actual.to_str().unwrap(), expected);
        }

        assert!(button_text("Invalid\0label").is_err());
    }

    #[test]
    fn kde_uses_system_chooser_only_on_kde_with_trusted_binary() {
        assert!(picker(Some("KDE"), true) == Picker::Kde);
        assert!(picker(Some("other:Plasma"), true) == Picker::Kde);
        assert!(picker(Some("KDE"), false) == Picker::Gtk);
        assert!(picker(Some("GNOME"), true) == Picker::Gtk);
        assert!(picker(Some("NotKDE"), true) == Picker::Gtk);
        assert!(picker(None, true) == Picker::Gtk);
    }

    #[test]
    fn kde_menu_passes_only_choices_not_browser_commands() {
        let rows = [
            ("Firefox (Snap)".into(), "snap:firefox".into()),
            ("Firefox".into(), "native:firefox:0".into()),
        ];
        assert_eq!(
            kde_args(&rows, &PickerText::new("en")),
            [
                "--title",
                "Choose sign-in browser",
                "--ok-label",
                "Select",
                "--cancel-label",
                "Cancel",
                "--menu",
                "Choose an installed sign-in browser.",
                "--",
                "snap:firefox",
                "Firefox (Snap)",
                "native:firefox:0",
                "Firefox"
            ]
        );
        assert_eq!(kde_args(&[], &PickerText::new("en"))[2], "--sorry");
    }

    #[test]
    fn localized_kde_buttons_use_translated_labels() {
        let text = PickerText::new("pl-PL");
        let rows = [("Firefox".into(), "snap:firefox".into())];

        assert_eq!(
            kde_args(&rows, &text),
            [
                "--title",
                "Wybierz przeglądarkę do logowania",
                "--ok-label",
                "Wybierz",
                "--cancel-label",
                "Anuluj",
                "--menu",
                "Wybierz zainstalowaną przeglądarkę do logowania.",
                "--",
                "snap:firefox",
                "Firefox"
            ]
        );
    }

    #[test]
    fn toolkit_language_is_bounded_and_uses_kde_locale_syntax() {
        assert_eq!(toolkit_language("pl-PL"), "pl_PL");
        assert_eq!(toolkit_language("zh-Hant"), "zh_Hant");
        assert_eq!(toolkit_language("cs"), "cs");
        for invalid in ["", "system", "xx-YY", "pl", "PL-pl", "en\n", "../../evil"] {
            assert_eq!(toolkit_language(invalid), "en");
        }
    }

    #[test]
    fn kde_requires_exact_identity_and_propagates_cancel_without_selection() {
        let frame = |reply: &[u8]| {
            [
                KDE_CHOICES,
                b"[\"snap:firefox\",\"native:firefox:0\"]\n",
                reply,
            ]
            .concat()
        };
        assert_eq!(
            decode(Picker::Kde, Some(0), &frame(b"snap:firefox\n")),
            Ok(Some("snap:firefox".into()))
        );
        assert_eq!(decode(Picker::Kde, Some(1), &frame(b"")), Ok(None));
        assert_eq!(decode(Picker::Kde, Some(0), &frame(b"")), Ok(None));
        for bad in [
            "firefox\n",
            "snap:chromium\n",
            "native:firefox:1\n",
            "firefox --profile /tmp\n",
            "snap:unknown\n",
            "snap:firefox\nnative:firefox:0\n",
            "/usr/bin/firefox\n",
            "snap:firefox",
            "snap:firefox\r\n",
        ] {
            assert!(decode(Picker::Kde, Some(0), &frame(bad.as_bytes())).is_err());
        }
        assert!(decode(Picker::Kde, Some(2), b"").is_err());
        assert!(decode(Picker::Kde, Some(1), &frame(b"snap:firefox\n")).is_err());
        assert!(decode(Picker::Kde, Some(0), b"snap:firefox\n").is_err());
        assert!(decode(Picker::Kde, None, b"").is_err());
        assert!(decode(Picker::Kde, Some(0), &vec![b'a'; MAX_REPLY as usize + 1]).is_err());
        assert_eq!(
            decode(Picker::Gtk, Some(0), br#"{"selected":"snap:firefox"}"#),
            Ok(Some("snap:firefox".into()))
        );
        assert_eq!(
            decode(Picker::Gtk, Some(0), br#"{"cancelled":true}"#),
            Ok(None)
        );
        let fallback = [GTK_FALLBACK, br#"{"selected":"native:firefox:0"}"#].concat();
        assert_eq!(
            decode(Picker::Kde, Some(0), &frame(&fallback)),
            Ok(Some("native:firefox:0".into()))
        );
        let fallback = [GTK_FALLBACK, br#"{"selected":"native:firefox:1"}"#].concat();
        assert!(decode(Picker::Kde, Some(0), &frame(&fallback)).is_err());
    }

    #[test]
    fn another_process_holding_stdout_open_cannot_block_result_read() {
        let (reader, writer) = nix::unistd::pipe().unwrap();
        nonblocking(&reader).unwrap();
        let mut out = Vec::new();
        assert_eq!(
            File::from(reader).read_to_end(&mut out).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(writer);
    }
}
