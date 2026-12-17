//! The desktop People selector, separate from gamertag search and the chat picker.
use super::{App, Controller, Fields, Json, PickerState, Value, Wire};
use crate::domain::snapshot::AuthVm;
use serde_json::json;

pub(super) const LABEL: &str = "social-people-list";
const METHOD: &str = "xbox-social-people";
const PICKER: &str = "social-people-list";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum List {
    #[default]
    Friends,
    Recent,
    Suggested,
    Incoming,
    Sent,
    Blocked,
}
impl List {
    pub(crate) const ALL: [Self; 6] = [
        Self::Friends,
        Self::Recent,
        Self::Suggested,
        Self::Incoming,
        Self::Sent,
        Self::Blocked,
    ];
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Friends => "friends",
            Self::Recent => "recent",
            Self::Suggested => "suggested",
            Self::Incoming => "received-requests",
            Self::Sent => "sent-requests",
            Self::Blocked => "blocked",
        }
    }
    pub(crate) fn label(self, lang: &crate::i18n::Lang) -> String {
        let key = match self {
            Self::Friends => "ui.friends_bd104d1",
            Self::Recent => "native.recent_players_4ce9332441",
            Self::Suggested => "native.suggested_players_e043f6cb75",
            Self::Incoming => "native.incoming_friend_requests_48cee381d5",
            Self::Sent => "native.sent_friend_requests_22c06fafb1",
            Self::Blocked => "native.blocked_players_fe9b29c1d3",
        };
        lang.t(key)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Account {
    player: String,
    store: Option<String>,
}
impl Account {
    fn current(snapshot: &Json) -> Option<Self> {
        let auth = AuthVm::from_json(snapshot);
        if snapshot.child("auth")?.flag("running") == Some(true) {
            return None;
        }
        let store = auth.username.filter(|_| auth.stored == Some(true));
        let player = auth
            .player
            .or_else(|| store.clone())
            .filter(|s| !s.is_empty())?;
        Some(Self { player, store })
    }
}
#[derive(Clone, Debug, Default)]
pub(crate) struct People {
    pub(crate) list: List,
    account: Option<Account>,
    pub(crate) rows: Option<Json>,
    pub(crate) truncated: bool,
    pub(crate) failed: bool,
    dirty: bool,
    pub(crate) request: Option<String>,
}
impl Controller {
    fn people_account(&self) -> Option<Account> {
        if !self.social_open || !self.implemented(METHOD) || !self.companion_note.is_empty() {
            return None;
        }
        Account::current(&self.snapshot)
            .filter(|a| self.social.identity.as_deref() == Some(a.player.as_str()))
    }
    fn people_selector(&self) -> bool {
        self.people_account().is_some()
            && self.social.tab == "friends"
            && !self.social.choosing_chat
    }
    pub(super) fn sync_people_scope(&mut self) {
        let account = self.people_account();
        let pane = &mut self.social.lists;
        if pane.account != account {
            *pane = People {
                account,
                ..People::default()
            };
            if self
                .picker
                .as_ref()
                .is_some_and(|picker| picker.kind == PICKER)
            {
                self.picker = None;
            }
        }
    }
    pub(super) fn open_people_picker(&mut self, ui: &App) {
        if !self.people_selector() || self.picker.is_some() || self.dialog.is_some() {
            return;
        }
        let list = self.social.lists.list;
        self.picker = Some(PickerState {
            kind: PICKER.into(),
            title: self.lang.t("social.people_list_8dcadc"),
            options: List::ALL
                .into_iter()
                .map(|entry| {
                    (
                        entry.key().into(),
                        entry.label(&self.lang),
                        entry == list && self.social.search.trim().is_empty(),
                    )
                })
                .collect(),
        });
        self.paint(ui);
    }
    pub(super) fn select_people_label(&mut self,ui:&App,wire:&Wire,label:&str) {
        if let Some(list)=List::ALL.into_iter().find(|entry|entry.label(&self.lang)==label) {
            self.pick_people_list(ui,wire,list.key());
        }
    }
    pub(super) fn pick_people_list(&mut self, ui: &App, wire: &Wire, key: &str) {
        self.sync_people_scope();
        if !self.people_selector() {
            return;
        }
        let Some(list) = List::ALL.into_iter().find(|list| list.key() == key) else {
            return;
        };
        let account = self.social.lists.account.clone();
        self.social.lists = People {
            list,
            account,
            ..People::default()
        };
        // Invalidates both the last search reply and its debounce callback.
        self.social.search.clear();
        self.social.search_after = None;
        self.social.people = None;
        self.social.people_request = None;
        self.ensure_people_list(ui, wire);
        self.paint(ui);
    }
    pub(super) fn ensure_people_list(&mut self, ui: &App, wire: &Wire) {
        self.sync_people_scope();
        if !self.people_selector() || !self.social.search.trim().is_empty() {
            return;
        }
        let pane = &self.social.lists;
        if pane.list == List::Friends
            || pane.request.is_some()
            || (!pane.dirty && (pane.failed || pane.rows.is_some()))
        {
            return;
        }
        let key = pane.list.key();
        let request = self
            .send(ui, wire, METHOD, vec![json!(key), Value::Null], LABEL)
            .ok();
        let pane = &mut self.social.lists;
        pane.rows = None;
        pane.truncated = false;
        pane.failed = request.is_none();
        pane.dirty = false;
        pane.request = request;
        self.paint(ui);
    }
    pub(super) fn people_list_reply(&mut self, ui: &App, id: &str, ok: bool, result: &Value) {
        self.sync_people_scope();
        let pane = &mut self.social.lists;
        if pane.request.as_deref() != Some(id) {
            return;
        }
        pane.request = None;
        let items = ok
            .then(|| result["items"].as_array())
            .flatten()
            .filter(|items| items.len() <= 100);
        pane.failed = items.is_none();
        pane.rows = items.map(|_| Json::from_value(&result["items"]));
        pane.truncated = !pane.failed && result["truncated"] == true;
        self.paint(ui);
    }
    pub(super) fn people_list_changed(&mut self) {
        self.guide_directory_changed();
        let pane = &mut self.social.lists;
        pane.dirty = true;
        pane.request = None;
    }
    pub(super) fn listed_blocked(&self, peer: &str) -> bool {
        let pane = &self.social.lists;
        pane.account.is_some()
            && pane.account == self.people_account()
            && pane.list == List::Blocked
            && !self.social.choosing_chat
            && self.social.search.trim().is_empty()
            && pane.rows.as_ref().is_some_and(|rows| {
                rows.items("")
                    .iter()
                    .any(|row| row.text("xuid") == Some(peer))
            })
    }
    pub(super) fn retry_people_list(&mut self, ui: &App, wire: &Wire) {
        if self.people_selector()
            && self.social.lists.failed
            && self.social.search.trim().is_empty()
        {
            self.people_list_changed();
            self.ensure_people_list(ui, wire);
        }
    }
    pub(crate) fn paint_people_list(&self, ui: &App) {
        let lang = &self.lang;
        let enabled = self.people_selector();
        let pane = &self.social.lists;
        let active = enabled && pane.list != List::Friends && self.social.search.trim().is_empty();
        ui.set_people_list_enabled(enabled);
        ui.set_people_list_choice(pane.list.label(lang).into());
        ui.set_people_list_options(crate::ui::models::sync_control_rows(ui.get_people_list_options(),
            List::ALL.into_iter().map(|entry|slint::SharedString::from(entry.label(lang))).collect::<Vec<_>>(),
            PartialEq::eq));
        ui.set_people_list_key(
            if active {
                pane.list.key()
            } else if enabled && !self.social.search.trim().is_empty() {
                "search"
            } else {
                "friends"
            }
            .into(),
        );
        ui.set_people_list_label(
            if enabled && !self.social.search.trim().is_empty() {
                lang.t("social.search_results_e978b0")
            } else {
                pane.list.label(lang)
            }
            .into(),
        );
        ui.set_people_list_empty(
            if active {
                lang.t("native.nobody_in_this_list_f0478140c6")
            } else {
                String::new()
            }
            .into(),
        );
        ui.set_people_list_status(
            if active && pane.failed {
                lang.t("native.xbox_could_not_load_this_list_e0104a644f")
            } else if active && pane.truncated {
                lang.t("native.xbox_reports_that_this_list_is_incomplet_e1679ac2e7")
            } else {
                String::new()
            }
            .into(),
        );
        ui.set_people_list_busy(
            active && !pane.failed && (pane.request.is_some() || pane.rows.is_none() || pane.dirty),
        );
        ui.set_people_list_retry(active && pane.failed);
        ui.set_people_list_retry_label(lang.t("social.try_again_d8b839").into());
    }
}
