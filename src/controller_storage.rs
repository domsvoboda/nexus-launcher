//! UI state is deliberately separate from Core snapshots. A missing drive is
//! not a new account, and the first screen must work without a Core process.
use super::*;
use crate::app_paths::{
    self,
    storage::{self, Boot, Plan, Target},
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
};

#[derive(Default)]
pub(crate) struct StorageUi {
    pub bootstrap: bool,
    pub recovery: bool,
    pub confirm_back: bool,
    pub target: Option<Target>,
    pub games: Option<crate::core_game_libraries::SetupFolder>,
    pub enabled: bool,
    pub reviewed: Option<Plan>,
    preview: Option<Receiver<io::Result<Plan>>>,
    pub shutdown: Option<Plan>,
    pub acknowledged: bool,
    copying: Option<Receiver<io::Result<()>>>,
    pub restart: Option<&'static str>,
    notice: Option<String>,
}
impl StorageUi {
    pub fn root(&self) -> PathBuf {
        self.target
            .as_ref()
            .map(|t| t.root.clone())
            .unwrap_or_else(|| app_paths::instance_data_directory().unwrap_or_default())
    }
    pub fn copying(&self) -> bool {
        self.copying.is_some()
    }
    pub fn start_copy(&mut self, plan: Plan) {
        let (tx, rx) = mpsc::channel();
        self.copying = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(plan.apply());
        });
    }
    pub fn poll_copy(&mut self) -> bool {
        let Some(rx) = &self.copying else {
            return false;
        };
        let notice = match rx.try_recv() {
            Ok(Ok(())) => "done",
            Err(TryRecvError::Empty) => return false,
            Ok(Err(err)) => storage::notice(&err).unwrap_or("failed"),
            _ => "failed",
        };
        self.copying = None;
        self.restart = Some(notice);
        true
    }
}
impl Controller {
    pub(crate) fn init_storage(&mut self, ui: &App, mode: Boot, enabled: bool, notice: Option<String>) {
        self.storage.enabled = enabled;
        self.storage.notice = notice;
        if mode == Boot::Normal {
            return;
        }
        self.storage.bootstrap = true;
        self.storage.recovery = mode == Boot::Missing;
        self.settings.install_root = app_paths::default_profile().join("Games").display().to_string();
        self.companion_note.clear();
        ui.set_booting(false);
    }
    pub(crate) fn storage_idle(&self) -> bool {
        self.storage.enabled
            && self.runtime_input_idle()
            && !self.account_busy()
            && self.pending_chooser.is_none()
            && self.storage.preview.is_none()
            && self.storage.shutdown.is_none()
            && !self.wizard_active()
            && !self.snapshot.bool_or("componentRestartRequired", false)
            && !self
                .snapshot
                .child("componentUpdates")
                .is_some_and(|v| v.bool_or("applying", false))
            && !self
                .snapshot
                .child("gameOperation")
                .and_then(|v| v.text("status"))
                .is_some_and(|v| matches!(v, "running" | "starting" | "launching" | "preparing" | "stopping"))
            && !snapshot::downloads(&self.snapshot)
                .iter()
                .any(|d| !d.terminal() && d.status != "paused")
    }
    pub(crate) fn storage_error(&mut self, ui: &App, error: io::Error) {
        let key = storage::notice(&error).unwrap_or(match error.kind() {
            io::ErrorKind::StorageFull => "storage.full",
            io::ErrorKind::WouldBlock => "storage.busy",
            _ => "storage.invalid",
        });
        self.toast(ui, "error", &self.lang.t(key));
    }
    pub(super) fn choose_data(&mut self, ui: &App, path: &str, initial: bool) {
        if initial {
            if !self.storage.bootstrap || self.storage.recovery || !self.wizard_can_edit() {
                return;
            }
            let builtin = self.storage.root().join("profile/Games");
            let choice = if Path::new(path) == storage::anchor() {
                None
            } else {
                match storage::target(Path::new(path)) {
                    Ok(t) => Some(t),
                    Err(e) => {
                        self.storage_error(ui, e);
                        return;
                    }
                }
            };
            self.storage.target = choice;
            if Path::new(&self.settings.install_root) == builtin {
                self.storage.games = None;
                self.settings.install_root = self.storage.root().join("profile/Games").display().to_string();
            }
        } else if self.storage_idle() && self.dialog.is_none() {
            let path = PathBuf::from(path);
            let (tx, rx) = mpsc::channel();
            self.storage.preview = Some(rx);
            self.dialog = Some(DialogState {
                kind: "storage-scan".into(),
                target: String::new(),
                title: self.lang.t("storage.move"),
                detail: self.lang.t("storage.scan"),
                cancel: self.lang.t("ui.cancel_19766ed"),
                confirm: None,
                danger: None,
                busy: false,
            });
            std::thread::spawn(move || {
                let _ = tx.send(storage::target(&path).and_then(Plan::preview));
            });
        }
    }
    pub(super) fn storage_review(&mut self, ui: &App, plan: Plan) {
        if !self.storage_idle() || self.dialog.is_some() {
            return;
        }
        let (title, detail, confirm) = match &plan {
            Plan::Rollback => {
                let Some(path) = storage::previous() else {
                    return;
                };
                (
                    "storage.back",
                    self.lang
                        .t_values("storage.revert", &[("path", &path.display().to_string())]),
                    "storage.back",
                )
            }
            Plan::Copy(p) if p.resuming => (
                "storage.resume",
                self.lang.t_values(
                    "storage.resume_review",
                    &[
                        ("source", &p.source.display().to_string()),
                        ("target", &p.target.root.display().to_string()),
                        ("reuse", &snapshot::size_text(p.reusable as f64)),
                        ("remaining", &snapshot::size_text((p.bytes - p.reusable) as f64)),
                    ],
                ),
                "storage.resume_confirm",
            ),
            Plan::Copy(p) => (
                "storage.move",
                self.lang.t_values(
                    "storage.review",
                    &[
                        ("source", &p.source.display().to_string()),
                        ("target", &p.target.root.display().to_string()),
                        ("size", &snapshot::size_text(p.bytes as f64)),
                        ("games", &snapshot::size_text(p.games as f64)),
                    ],
                ),
                "storage.confirm",
            ),
        };
        self.storage.reviewed = Some(plan);
        self.dialog = Some(DialogState {
            kind: "storage-review".into(),
            target: String::new(),
            title: self.lang.t(title),
            detail,
            cancel: self.lang.t("ui.cancel_19766ed"),
            confirm: Some(self.lang.t(confirm)),
            danger: None,
            busy: false,
        });
        self.paint(ui);
    }
    pub(super) fn cancel_storage(&mut self) {
        self.storage.preview = None;
        self.storage.reviewed = None;
    }
    pub(crate) fn poll_storage(&mut self, ui: &App, wire: &Wire) {
        if self.has_snapshot && !ui.get_booting() {
            if let Some(notice) = self.storage.notice.take() {
                if self.page != "settings" {
                    return;
                }
                if notice == "login" {
                    ui.set_settings_show_accounts(true);
                } else {
                    ui.set_settings_show_storage(true);
                }
                match notice.as_str() {
                    "login"
                        if self.account_sign_in_available()
                            && !self.account_busy()
                            && AuthVm::from_json(&self.snapshot).stored == Some(false) =>
                    {
                        self.send_account_action(ui, wire, "login")
                    }
                    "login" if self.snapshot.text("backendBootstrap") == Some("installing") => {
                        self.storage.notice = Some(notice)
                    }
                    "login" => self.toast(ui, "info", &self.lang.t("storage.optional")),
                    key @ ("storage.noexec" | "storage.launcher" | "storage.bound_import") => {
                        self.toast(ui, "error", &self.lang.t(key))
                    }
                    "failed" => self.toast(ui, "error", &self.lang.t("storage.failed")),
                    "done" => self.toast(ui, "info", &self.lang.t("storage.done")),
                    _ => (),
                }
            }
        }
        let Some(rx) = self.storage.preview.as_ref() else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(_) => Err(io::Error::other("Storage review ended")),
        };
        self.storage.preview = None;
        if !self.dialog.as_ref().is_some_and(|d| d.kind == "storage-scan") {
            return;
        }
        self.dialog = None;
        match result {
            Ok(plan) if self.storage_idle() => self.storage_review(ui, plan),
            Ok(_) => self.toast(ui, "error", &self.lang.t("storage.busy")),
            Err(e) => self.storage_error(ui, e),
        }
        self.paint(ui);
    }
    pub(super) fn complete_storage(&mut self, ui: &App, login: bool) {
        if self.wizard_saving || self.pending_chooser.is_some() {
            return;
        }
        if self.storage.recovery {
            if login {
                if storage::previous().is_none() {
                    return;
                }
                self.storage.confirm_back = !self.storage.confirm_back;
                self.paint(ui);
                return;
            }
            if self.storage.confirm_back && Plan::Rollback.apply().is_err() {
                self.toast(ui, "error", &self.lang.t("storage.failed"));
                return;
            }
            self.storage.restart = Some("retry");
        } else {
            if !self.wizard_can_finish() {
                return;
            }
            if let Err(e) = storage::setup(
                self.storage.target.as_ref(),
                &self.settings.install_root,
                self.storage.games.as_ref(),
            ) {
                self.storage_error(ui, e);
                return;
            }
            self.storage.restart = Some(if login { "login" } else { "start" });
        }
        self.wizard_saving = true;
        self.paint(ui);
        let _ = slint::quit_event_loop();
    }
}
