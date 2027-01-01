//! Launcher-owned social overlay. Only the controller resolves local row tokens
//! to Xbox recipients, and only while the original game and account are current.
use super::{App, Controller, Fields, Json, Value, Wire};
use crate::core_game_invite::SEND as INVITE;
use crate::native_overlay::{
    Action, AvatarPixels, Chat, IncomingInvite, Message, OutgoingInvite, Panel, PartyButton,
    PartyPanel, Person, Worker,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

#[path = "controller_overlay_profile.rs"]
mod profile;
pub(super) use profile::REPLY as PROFILE_REPLY;
#[path = "controller_overlay_inbox.rs"]
mod inbox;
pub(super) use inbox::REPLY as INBOX_REPLY;
#[path = "controller_overlay_recipient.rs"]
mod recipient;
pub(super) use recipient::REPLY as RECIPIENT_REPLY;
#[path = "controller_overlay_directory.rs"]
mod directory;
pub(super) use directory::REPLY as DIRECTORY_REPLY;
#[path = "controller_overlay_relationship.rs"]
mod relation;
pub(super) use relation::{
    READ_REPLY as GUIDE_RELATIONSHIP_READ, WRITE_REPLY as GUIDE_RELATIONSHIP_WRITE,
};

const FRIENDS: &str = "xbox-social-friends";
const CONVERSATION: &str = "xbox-social-conversation";
const SEND: &str = "xbox-social-send";
pub(super) const REPLY: &str = "native-overlay-friends";
pub(super) const CHAT_REPLY: &str = "native-overlay-conversation";
pub(super) const SEND_REPLY: &str = "native-overlay-send";
pub(super) const INVITE_REPLY: &str = "native-overlay-game-invite";
pub(super) const PARTY_REPLY: &str = "native-overlay-party";
#[path = "controller_overlay_notices.rs"]
mod notices;
pub(crate) use notices::GameNotices;
pub(super) use notices::NOTICE_SENDER;
pub(crate) use notices::{AchievementNotices, NOTICE_ACHIEVEMENTS};

#[derive(Debug, PartialEq, Eq)]
struct Scope {
    operation: String,
    game: String,
    account: String,
    login: Option<String>,
    player: Option<String>,
}
impl Scope {
    fn current(snapshot: &Json) -> Option<Self> {
        let operation = snapshot.child("gameOperation")?;
        if operation.text("kind") != Some("launch") || operation.text("status") != Some("running") {
            return None;
        }
        let owned = |key| {
            operation
                .text(key)
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 128
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                })
                .map(str::to_owned)
        };
        let auth = snapshot.child("auth")?;
        if auth.flag("running") == Some(true) || auth.flag("stored") != Some(true) {
            return None;
        }
        let valid = |s: &&str| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control);
        let login = auth.text("username").filter(valid);
        let player = auth.text("player");
        let account = player.or(login).filter(valid)?;
        Some(Self {
            operation: owned("id")?,
            game: owned("gameId")?,
            account: account.to_owned(),
            login: login.map(str::to_owned),
            player: player.map(str::to_owned),
        })
    }
}

#[derive(Clone, Copy)]
enum Failure {
    Open,
    Interrupted,
}
impl Failure {
    fn message(self, lang: &crate::i18n::Lang) -> String {
        match self {
            Self::Open => lang.t("social.guide_open_failed"),
            Self::Interrupted => lang.t("social.guide_closed_unexpectedly"),
        }
    }
}
pub(super) struct GuideProblem {
    scope: Scope,
    failure: Failure,
}

#[derive(PartialEq, Eq)]
struct PartyRecipient {
    session: String,
    token: i32,
    peer: String,
}

pub(super) struct Guide {
    pub(super) deck_accept: Option<String>,
    scope: Scope,
    pub(super) picker_owned: bool,
    worker: Worker,
    panel: Panel,
    profile_visit: Option<profile::Visit>,
    inbox: inbox::Inbox,
    directory: directory::Directory,
    recipients: recipient::Recipients,
    relationship: relation::Pane,
    relationship_blocked: HashSet<String>,
    request: Option<String>,
    next_refresh: Instant,
    peers: HashMap<i32, String>,
    all_friends: Vec<Person>,
    friend_avatar_urls: HashMap<String, String>,
    friend_avatars: HashMap<i32, (String, AvatarPixels)>,
    loaded_chat_avatar_url: Option<String>,
    next_token: i32,
    chat_request: Option<(String, i32)>,
    chat_visit: u64,
    chat_refresh: Instant,
    send_request: Option<(String, i32)>,
    unconfirmed_token: Option<i32>,
    invite_request: Option<(String, i32)>,
    invite_note: Option<(i32, InviteNote)>,
    outgoing_tokens: HashMap<i32, String>,
    next_outgoing_token: i32,
    party_buttons: PartyTokens,
    inputs: Option<GuideInputs>,
    own_picture: Option<(String, AvatarPixels)>,
    party_recipient: Option<PartyRecipient>,
    party_draft: Option<super::party_invitation_controller::Draft>,
    next_profile_party: i32,
    party_request: Option<String>,
    party_error: String,
}

impl Guide {
    fn party_friends(&self) -> &[Person] {
        if self.all_friends.is_empty() {
            &self.panel.people
        } else {
            &self.all_friends
        }
    }
    fn new(scope: Scope, worker: Worker, panel: Panel) -> Self {
        Self {
            scope,
            deck_accept: None,
            picker_owned: false,
            worker,
            panel,
            profile_visit: None,
            inbox: Default::default(),
            directory: Default::default(),
            recipients: Default::default(),
            relationship: Default::default(),
            relationship_blocked: HashSet::new(),
            request: None,
            next_refresh: Instant::now(),
            peers: HashMap::new(),
            all_friends: Vec::new(),
            friend_avatar_urls: HashMap::new(),
            friend_avatars: HashMap::new(),
            loaded_chat_avatar_url: None,
            next_token: 0,
            chat_request: None,
            chat_visit: 0,
            chat_refresh: Instant::now(),
            send_request: None,
            unconfirmed_token: None,
            invite_request: None,
            invite_note: None,
            outgoing_tokens: HashMap::new(),
            next_outgoing_token: 0,
            party_buttons: PartyTokens::default(),
            inputs: None,
            own_picture: None,
            party_recipient: None,
            party_draft: None,
            next_profile_party: 0,
            party_request: None,
            party_error: String::new(),
        }
    }
}

// Device identities never leave this thread. The renderer gets display labels
// and short-lived Party tokens that expire when the picker or session changes.
struct GuideInputs {
    session: String,
    pending: Option<std::thread::JoinHandle<std::io::Result<Vec<(String, String)>>>>,
    devices: Vec<Option<String>>,
    options: Vec<crate::generated::PartyAction>,
    note: String,
}

impl GuideInputs {
    fn open(session: String, lang: &crate::i18n::Lang) -> Self {
        let pending = std::thread::Builder::new().name("guide-inputs".into())
            .spawn(crate::core_party_media::list_inputs).ok();
        let note = lang.t(if pending.is_some() { "social.party_inputs_loading" } else { "social.party_inputs_failed" });
        Self { session, pending, devices: vec![], options: vec![], note }
    }

    fn populate(&mut self, lang: &crate::i18n::Lang, rows: Vec<(String, String)>, saved: Option<Option<String>>) {
        self.devices = vec![None];
        let mut names = vec![lang.t("social.party_input_default")];
        for (i,(id,label)) in rows.iter().enumerate() {
            self.devices.push(Some(id.clone()));
            names.push(if rows.iter().filter(|(_,name)| name == label).count() > 1 {
                format!("{} ({})", label, rows[..=i].iter().filter(|(_,name)| name == label).count())
            } else { label.clone() });
        }
        self.options = names.into_iter().enumerate().map(|(i,name)| crate::generated::PartyAction {
            key: format!("input:{i}").into(), label: name.into(), enabled: true,
            checked: saved.as_ref() == Some(&self.devices[i]), control: "input".into(), ..Default::default()
        }).collect();
        self.note = lang.t(if saved.is_none() { "social.party_inputs_failed" }
            else if !self.options.iter().any(|row| row.checked) { "social.party_input_missing" }
            else { "social.party_input_next" });
    }
}

#[derive(Default)]
struct PartyTokens {
    next: i32,
    current: HashMap<i32, (String, String)>,
}
impl PartyTokens {
    fn update(
        &mut self,
        session: &str,
        buttons: Vec<crate::generated::PartyAction>,
    ) -> Vec<PartyButton> {
        let mut old = std::mem::take(&mut self.current);
        let mut rows = Vec::new();
        for row in buttons {
            let key = row.key.to_string();
            let token = if row.enabled && !key.is_empty() {
                let found = old
                    .iter()
                    .find_map(|(token, (s, k))| (s == session && k == &key).then_some(*token));
                if let Some(token) = found {
                    old.remove(&token);
                    self.current.insert(token, (session.into(), key));
                    token
                } else if let Some(token) = self.next.checked_add(1) {
                    self.next = token;
                    self.current.insert(token, (session.into(), key));
                    token
                } else {
                    0
                }
            } else {
                0
            };
            rows.push(PartyButton {
                token,
                is_self: !row.member_name.is_empty() && row.member_xuid.is_empty(),
                label: row.label.into(),
                member_name: row.member_name.into(),
                member_detail: row.member_detail.into(),
                member_role: row.member_role.into(),
                control: row.control.into(),
                checked: row.checked,
                speaking: row.speaking,
                picture: None,
                inviter: String::new(),
                dismiss: None,
                enabled: token > 0,
            });
        }
        rows
    }
    fn resolve(&self, token: i32) -> Option<(String, String)> {
        self.current.get(&token).cloned()
    }
}

#[derive(Clone, Copy)]
enum InviteNote {
    Sent,
    NotJoinable,
    Failed,
    Unconfirmed,
    Unavailable,
}
impl InviteNote {
    fn text(self, lang: &crate::i18n::Lang) -> String {
        let key = match self {
            Self::Sent => "native.xbox_accepted_the_invite_delivery_is_not_c_dd8ccf270d",
            Self::NotJoinable => "native.xbox_did_not_confirm_the_invite_nexus_coul_a34a5d008d",
            Self::Failed => "native.the_game_could_not_send_the_invitation_a6abdda44d",
            Self::Unconfirmed => "native.the_game_did_not_confirm_delivery_do_not_0681504643",
            Self::Unavailable => "native.the_game_is_no_longer_ready_for_invitati_dec2d4c585",
        };
        lang.t(key)
    }
}

fn clean(text: &str, length: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(length)
        .collect::<String>()
        .trim()
        .to_owned()
}
#[derive(Default)]
struct FriendsProjection {
    people: Vec<Person>,
    peers: HashMap<i32, String>,
    avatar_urls: HashMap<String, String>,
}

fn people_with_limit(
    rows: &[Value],
    previous: &HashMap<i32, String>,
    next: &mut i32,
    limit: usize,
) -> FriendsProjection {
    let old: HashMap<_, _> = previous
        .iter()
        .map(|(token, id)| (id.as_str(), *token))
        .collect();
    let mut seen = HashSet::new();
    let mut projection = FriendsProjection::default();
    let mut list: Vec<_> = rows
        .iter()
        .take(2000)
        .filter_map(|row| {
            let id = row["xuid"]
                .as_str()
                .filter(|id| crate::core_social::xuid(id))?;
            let name = clean(row["gamertag"].as_str()?, 64);
            (!name.is_empty() && seen.insert(id)).then_some((id, name, row))
        })
        .collect();
    list.sort_by_key(|(_, _, row)| row["online"].as_bool() != Some(true));
    for (id, name, row) in list.into_iter().take(limit) {
        let token = if let Some(token) = old.get(id) {
            *token
        } else if let Some(token) = next.checked_add(1) {
            *next = token;
            token
        } else {
            continue;
        };
        projection.peers.insert(token, id.to_owned());
        if let Some(url) = row["avatarUrl"].as_str().filter(|url| {
            url.len() <= 2048 && !url.chars().any(char::is_control) && crate::images::is_allowed(url)
        }) {
            projection.avatar_urls.insert(id.to_owned(), url.to_owned());
        }
        projection.people.push(Person {
            token,
            name,
            presence: clean(row["presence"].as_str().unwrap_or_default(), 120),
            online: row["online"].as_bool() == Some(true),
        });
    }
    projection
}


fn messages(rows: &[Value], peer: &str, lang: &crate::i18n::Lang) -> Vec<Message> {
    let today = chrono::Local::now().date_naive();
    let mut sorted: Vec<_> = rows
        .iter()
        .take(100)
        .filter_map(|row| {
            let when = chrono::DateTime::parse_from_rfc3339(row["timestamp"].as_str()?).ok()?;
            let mine = row["mine"].as_bool()?;
            let text = if row["hidden"].as_bool() == Some(true) {
                lang.t("native.message_hidden_by_xbox_c25317a982")
            } else {
                row["text"]
                    .as_str()?
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\n')
                    .take(640)
                    .collect()
            };
            let time = lang.chat_timestamp(row["timestamp"].as_str()?, today);
            Some((
                when,
                Message {
                    author: if mine {
                        lang.t("social.party_you")
                    } else {
                        peer.to_owned()
                    },
                    text,
                    time,
                    mine,
                },
            ))
        })
        .collect();
    sorted.sort_by_key(|(when, _)| *when);
    let start = sorted.len().saturating_sub(40);
    sorted
        .into_iter()
        .skip(start)
        .map(|(_, message)| message)
        .collect()
}

impl Controller {
    pub(crate) fn guide_shortcut_available(&self) -> bool {
        self.has_snapshot
            && self.companion_note.is_empty()
            && self.implemented(FRIENDS)
            && self.guide_display.status.supported()
    }
    fn guide_scope(&self) -> Option<Scope> {
        self.guide_shortcut_available()
            .then(|| Scope::current(&self.snapshot))
            .flatten()
    }
    pub(super) fn configure_guide_shortcut(&mut self, ui: &App, ready: bool, apply: bool) {
        if !ready
            || self.page != "settings"
            || self.dialog.is_some()
            || self.picker.is_some()
            || !self.guide_shortcut_available()
        {
            return;
        }
        let description = self.lang.text("Open or close Nexus Overlay");
        if apply {
            self.guide_shortcut.apply_recorded(description);
        } else {
            self.guide_shortcut.toggle(description);
        }
        self.paint(ui);
    }
    pub(super) fn open_guide_side(&mut self, ui: &App, ready: bool) {
        use crate::native_overlay::Side;
        if !ready
            || self.page != "settings"
            || self.dialog.is_some()
            || self.picker.is_some()
            || !self.guide_shortcut_available()
        {
            return;
        }
        let side = self.guide_shortcut.side;
        self.picker = Some(super::PickerState {
            kind: "guide-side".into(),
            title: self.lang.t("settings.guide_side"),
            options: vec![
                (
                    "left".into(),
                    self.lang.t("settings.guide_left"),
                    side == Side::Left,
                ),
                (
                    "right".into(),
                    self.lang.t("settings.guide_right"),
                    side == Side::Right,
                ),
            ],
        });
        self.paint(ui);
    }
    pub(super) fn set_guide_side(&mut self, ui: &App, value: &str) {
        use crate::native_overlay::Side;
        if self.page != "settings" || self.dialog.is_some() || !self.guide_shortcut_available() {
            return;
        }
        let side = match value {
            "left" => Side::Left,
            "right" => Side::Right,
            _ => return,
        };
        self.guide_shortcut.set_side(side);
        self.paint(ui);
    }
    pub(super) fn change_guide_shortcut(&mut self, ui: &App, ready: bool) {
        if ready
            && self.page == "settings"
            && self.dialog.is_none()
            && self.picker.is_none()
            && self.guide_shortcut_available()
        {
            if self.guide_shortcut.can_edit_on_desktop() {
                self.guide_shortcut.configure_desktop();
            } else if self.guide_shortcut.can_record() {
                self.guide_shortcut.recording = !self.guide_shortcut.recording;
                self.paint(ui);
            }
        }
    }
    pub(crate) fn finish_guide_recording(&mut self, ui: &App, binding: Option<String>) {
        if !self.guide_shortcut.recording {
            return;
        }
        self.guide_shortcut.recording = false;
        if let Some(binding) = binding.filter(|_| self.guide_shortcut.can_record()) {
            self.guide_shortcut.draft = Some(binding);
        }
        self.paint(ui);
    }
    fn desktop_guide_session(&self) -> Option<&str> {
        self.snapshot.child("gameOperation")
            .filter(|op| !self.deck.captured() && op.text("status") == Some("running")
                && op.text("steamGameId").is_none() && crate::deck_guide::desktop())
            .and_then(|op| op.text("guideSession"))
    }
    pub(crate) fn advance_guide_shortcut(&mut self, ui: &App, connected: bool) {
        let display_changed = connected && self.guide_display.poll();
        let before = self.guide_shortcut.status.clone();
        let before_editor = self.guide_shortcut.desktop_editor;
        let before_persistence = self.guide_shortcut.preference_problem;
        let available = connected && self.guide_shortcut_available();
        if self.guide_shortcut.recording
            && (!available
                || self.page != "settings"
                || self.dialog.is_some()
                || self.picker.is_some())
        {
            self.finish_guide_recording(ui, None);
        }
        let wait_release = self.desktop_guide_session().is_some();
        let press = self
            .guide_shortcut
            .poll(available, wait_release, || self.lang.text("Open or close Nexus Overlay"));
        if press {
            self.toggle_guide_from_shortcut(ui, connected);
        }
        if display_changed
            || self.guide_shortcut.status != before
            || self.guide_shortcut.desktop_editor != before_editor
            || self.guide_shortcut.preference_problem != before_persistence
        {
            self.paint(ui);
        }
    }
    fn guide_failed(&mut self, ui: &App, scope: Scope, failure: Failure) {
        self.guide_problem = Some(GuideProblem { scope, failure });
        self.toast(ui, "error", &failure.message(&self.lang));
    }

    pub(crate) fn deliver_guide_problem(
        &mut self,
        launcher_foreground: bool,
        notify: impl FnOnce(&str, &str),
    ) {
        let Some(problem) = self.guide_problem.take() else {
            return;
        };
        if !launcher_foreground && Scope::current(&self.snapshot).as_ref() == Some(&problem.scope) {
            notify("Nexus Overlay", &problem.failure.message(&self.lang));
        }
    }

    pub(crate) fn guide_open(&self) -> bool {
        self.guide
            .as_ref()
            .is_some_and(|guide| !guide.worker.stopping() && !guide.worker.finished())
    }
    pub(super) fn guide_mapped(&self) -> bool {
        self.guide.as_ref().is_some_and(|guide| {
            guide.worker.mapped() && self.guide_scope().as_ref() == Some(&guide.scope)
        })
    }
    pub(crate) fn guide_enabled(&self) -> bool {
        // Do not enable a second map while the old surface is being destroyed.
        if self.guide.is_some() {
            return self.guide_open();
        }
        self.guide_scope().is_some()
    }
    pub(super) fn toggle_guide(&mut self, ui: &App, ready: bool) {
        if self.page != "settings" || self.dialog.is_some() || self.picker.is_some() {
            return;
        }
        self.toggle_guide_from_shortcut(ui, ready);
    }
    fn toggle_guide_from_shortcut(&mut self, ui: &App, ready: bool) {
        if !ready || self.deck.captured() {
            return;
        }
        let Some(scope) = self.guide_scope() else {
            return;
        };
        if self.guide.is_some() {
            self.stop_guide();
            self.paint(ui);
            return;
        }
        self.start_guide(ui, scope, false);
    }
    fn can_reveal_invite(&self, scope: &Scope) -> bool {
        self.guide.as_ref().is_none_or(|g| {
            &g.scope == scope && !g.worker.stopping() && !g.worker.finished() && !g.picker_owned
                && g.panel.game_dialog.is_none() && g.inputs.is_none() && g.party_recipient.is_none()
                && g.party_draft.is_none() && g.panel.recipient.visit == 0 && g.profile_visit.is_none()
                && g.panel.chat.is_none() && g.send_request.is_none()
                && g.directory.list == super::people_controller::List::Friends
        })
    }
    fn reveal_invite(&mut self, ui: &App, token: i32) {
        let Some(scope) = self.guide_scope().filter(|s| self.can_reveal_invite(s)) else { return };
        if self.guide.is_none() { self.start_guide(ui, scope, false); }
        let Some(g) = self.guide.as_mut() else { return };
        if g.panel.inbox.open { g.hide_inbox(); }
        g.panel.party.open = false;
        g.panel.reveal_invite = token;
        g.panel.reveal_epoch = g.panel.reveal_epoch.wrapping_add(1);
        g.order_friends();
        self.update_guide_incoming();
        if let Some(g) = &self.guide { g.worker.show(g.panel.clone()); }
    }
    pub(super) fn open_picker_guide(&mut self, ui: &App) {
        if self.guide.is_none() {
            if let Some(scope) = self.guide_scope() {
                self.start_guide(ui, scope, true);
            }
        }
    }
    pub(crate) fn deck_frame(&mut self, ui:&App, sample:Option<(&str,&crate::input::PadFrame,bool)>, launcher_active:bool, connected:bool) -> bool {
        let was = self.deck.captured();
        let desktop=crate::deck_guide::kde_wayland();
        let enabled=(desktop && self.guide_shortcut.enabled()) || self.guide_shortcut.deck_enabled();
        let link = (|| {
            // A late capture or picker may not take over a keyboard-owned surface.
            if !was && self.guide.is_some() {return None;}
            if !connected || !enabled || self.guide_display.status != crate::native_overlay::DisplayCapability::Ready
                || (launcher_active && !was) {return None;}
            let scope = self.guide_scope()?;
            let (node, pad, virtual_pad) = sample?;
            let picker=virtual_pad && !desktop && self.deck_picker_requested();
            self.deck.request_picker(picker);
            let operation = self.snapshot.child("gameOperation")?;
            let session = operation.text("guideSession")?;
            let composing=self.deck.captured() && self.guide.as_ref().is_some_and(|g|g.worker.composing());
            let owner=if desktop {
                if operation.text("status")!=Some("running") {return None;}
                if was {crate::deck_guide::Owner::Game} else {
                    self.deck_focus.desktop_game(session,virtual_pad)?
                }
            } else {self.deck_focus.owner(operation.text("steamGameId")?,composing)?};
            // Steam+X belongs to Steam. While composing, suppress the chord
            // without tearing down the focused Wayland text field.
            if pad.buttons[16] && (!composing || (desktop && operation.text("steamGameId").is_some())) {return None;}
            if self.deck.poll(session,node,pad).ok()? {
                if self.guide.is_some() {return None;}
                self.start_guide(ui,scope,picker);
            }
            if self.deck.captured() {
                let guide = self.guide.as_ref()?;
                if guide.worker.finished() {return None;}
                if guide.worker.stopping() {return self.deck.closing().then_some(true);}
                let ready = guide.worker.deck_ready();
                if !self.deck.focused(ready) {return None;}
                if ready && owner==crate::deck_guide::Owner::Game {guide.worker.pad_input(pad);}
                return Some(true);
            }
            Some(false)
        })();
        if let Some(owned) = link {return owned;}
        if !connected || !enabled || self.guide_scope().is_none() || (desktop && (sample.is_none() || launcher_active)) {
            self.deck_focus=Default::default();
        }
        if was || self.deck.captured() {self.stop_guide();}
        self.deck=Default::default();
        was
    }
    fn start_guide(&mut self, ui: &App, scope: Scope, picker_owned: bool) {
        let lang = &self.lang;
        let panel = Panel {
            // Map the game picker in its final position even before the first frame.
            game_dialog: if picker_owned {
                self.game_dialog(&self.recipient_options(), &Default::default())
            } else {
                None
            },
            heading: lang.t("ui.friends_bd104d1"),
            close_label: lang.t("native.back_to_game_ed25d3fc83"),
            binding: match &self.guide_shortcut.status {
                crate::platform::guide_shortcut::Status::Active(binding) => binding.clone(),
                _ => String::new(),
            },
            summary: lang.t("native.loading_xbox_friends_21b39d59d7"),
            chat_label: lang.t("social.chats_ef5b40"),
            inbox: crate::native_overlay::InboxPanel {
                available: self.implemented(inbox::READ),
                unread_label: lang.t("social.unread_1b9f38"),
                retry_label: lang.t("social.try_again_d8b839"),
                ..Default::default()
            },
            recipient: recipient::labels(lang, self.implemented(recipient::SEARCH)),
            directory: directory::labels(lang, self.implemented(directory::METHOD)),
            profile_available: self.implemented(profile::PEOPLE),
            profile_title: lang.t("social.xbox_player_profile_b05c1d"),
            own_profile_label: lang.t("native.my_profile_271c62fa2d"),
            profile_label: lang.t("native.profile_d696a35bdd"),
            profile_back_label: lang.t("native.back_76900f1bfd"),
            profile_retry_label: lang.t("social.try_again_d8b839"),
            profile_history_label: lang.t("social.games_d9dae7"),
            message_label: lang.t("ui.message_2f77668"),
            invite_label: lang.t("social.invite_to_game_1da866"),
            incoming_title: lang.t("ui.game_invitations_f9a1a45"),
            accept_label: super::game_invite_controller::join_label(lang),
            compose_label: lang.t("social.type_a_message_00cd58"),
            send_label: lang.t("ui.send_f6f4688"),
            keyboard_unavailable: lang.t("native.this_display_does_not_allow_typing_here_8f1111d549"),
            chat_available: self.implemented(CONVERSATION) && self.implemented(SEND),
            ..Panel::default()
        };
        let process = self
            .snapshot
            .child("gameOperation")
            .and_then(|op| op.child("guideProcess"))
            .and_then(crate::guide_process::GuideProcess::from_json);
        let permit=if self.deck.captured() && crate::deck_guide::kde_wayland() {
            let Some(permit)=self.deck_focus.permit() else {return;};Some(permit)
        }else{None};
        let desktop_session = self.desktop_guide_session()
            .map(|session| (session.to_owned(), self.guide_shortcut.modal_shortcut()));
        match Worker::start_mode(
            panel.clone(),
            self.guide_shortcut.side,
            self.guide_display.status,
            process, self.deck.captured(),permit,desktop_session,
        ) {
            Ok(worker) => {
                let mut guide = Guide::new(scope, worker, panel);
                guide.picker_owned = picker_owned;
                self.guide = Some(guide);
            }
            Err(error) => {
                eprintln!("[nexus-overlay] renderer could not start: {error}");
                self.guide_failed(ui, scope, Failure::Open);
            }
        }
        self.paint(ui);
    }
    pub(crate) fn stop_guide(&mut self) {
        self.guide_problem = None;
        if let Some(guide) = &mut self.guide {
            guide.worker.stop();
            guide.request = None;
            guide.panel.people.clear();
            guide.panel.party = PartyPanel::default();
            guide.inputs = None;
            guide.own_picture = None;
            guide.party_buttons.current.clear();
            guide.party_recipient = None;
            guide.party_draft = None;
            guide.party_request = None;
            guide.party_error.clear();
            guide.panel.incoming.clear();
            guide.panel.outgoing.clear();
            guide.panel.game_dialog = None;
            guide.panel.recipients.clear();
            guide.outgoing_tokens.clear();
            guide.panel.incoming_failure.clear();
            guide.panel.chat = None;
            guide.close_profile();
            guide.relationship_blocked.clear();
            guide.hide_inbox();
            guide.clear_directory(&self.lang);
            guide.clear_recipient_picker();
            guide.peers.clear();
            guide.all_friends.clear();
            guide.friend_avatar_urls.clear();
            guide.friend_avatars.clear();
            guide.panel.friend_pictures.clear();
            guide.loaded_chat_avatar_url = None;
            guide.chat_request = None;
            guide.send_request = None;
            guide.invite_request = None;
        }
    }
    pub(super) fn check_guide_scope(&mut self) {
        if self
            .guide
            .as_ref()
            .is_some_and(|guide| self.guide_scope().as_ref() != Some(&guide.scope))
        {
            self.stop_guide();
        }
    }
    pub(crate) fn advance_guide(&mut self, ui: &App, wire: &Wire, connected: bool) {
        if !connected {
            self.stop_guide();
        }
        self.check_guide_scope();
        let Some(guide) = self.guide.as_ref() else {
            return;
        };
        if guide.worker.finished() {
            let guide = self.guide.take().unwrap();
            let stopped = guide.worker.stopping();
            let failure = if guide.worker.was_presented() {
                Failure::Interrupted
            } else {
                Failure::Open
            };
            if let Err(error) = guide.worker.reap() {
                if !stopped {
                    eprintln!("[nexus-overlay] renderer unavailable: {error}");
                    self.guide_failed(ui, guide.scope, failure);
                }
            }
            self.paint(ui);
            return;
        }
        if !guide.worker.mapped() {
            return;
        }
        let state = self.guide_invite_state().to_owned();
        let actions = guide.worker.actions();
        let had_actions=!actions.is_empty();
        // Reuse the current account's existing notifications. Only a flag
        // crosses into the Guide; no new inbox read, preview, or target.
        use slint::Model as _;
        let unread = guide.panel.inbox.available && guide.panel.chat_available
            && ui.get_unread_message_peers().iter()
                .any(|peer| !self.relationship_blocks_message(peer.as_str()));
        if guide.panel.inbox.unread_hint != unread {
            let guide = self.guide.as_mut().unwrap();
            guide.panel.inbox.unread_hint = unread;
            guide.worker.show(guide.panel.clone());
        }
        self.guide
            .as_mut()
            .unwrap()
            .update_invites(&self.lang, &state);
        self.update_guide_incoming();
        self.update_guide_outgoing();
        self.update_guide_party();
        self.update_guide_profile_party();
        for action in actions {
            self.guide_action(ui, wire, action);
        }
        self.advance_guide_chat_avatar();
        self.advance_guide_friend_avatars();
        if self
            .guide
            .as_ref()
            .is_some_and(|guide| guide.profile_visit.is_some())
        {
            self.advance_guide_profile(ui, wire);
            self.advance_guide_relationship(ui, wire);
            return;
        }
        if had_actions {
            self.update_guide_incoming();
            self.update_guide_outgoing();
        }
        if self.guide.as_ref().is_some_and(|g| g.panel.party.open)
            && self
                .party_reads
                .next
                .is_none_or(|next| Instant::now() >= next)
        {
            self.request_party_reads(ui, wire);
            self.update_guide_party();
        } else if had_actions {
            self.update_guide_party();
        }
        if self.advance_guide_inbox(ui, wire) || self.advance_guide_directory(ui, wire) {
            return;
        }
        let guide = self.guide.as_ref().unwrap();
        if !guide.worker.mapped() {
            return;
        }
        let now = Instant::now();
        if guide.request.is_none()
            && now >= guide.next_refresh
            && !self.pending.values().any(|method| method == FRIENDS)
        {
            let request = self.send(ui, wire, FRIENDS, Vec::new(), REPLY);
            let guide = self.guide.as_mut().unwrap();
            guide.next_refresh = now + Duration::from_secs(20);
            match request {
                Ok(request) => guide.request = Some(request),
                Err(_) => guide.friends_unavailable(&self.lang),
            }
        }
        let guide = self.guide.as_ref().unwrap();
        if guide.panel.party.open {
            return;
        }
        let Some(chat) = guide.panel.chat.as_ref().filter(|c| !c.sending) else {
            return;
        };
        if guide.chat_request.is_some()
            || now < guide.chat_refresh
            || self.pending.values().any(|method| method == CONVERSATION)
        {
            return;
        }
        let token = chat.token;
        let Some(peer) = guide.chat_peer(token).map(str::to_owned) else {
            return;
        };
        let request = self.send(ui, wire, CONVERSATION, vec![json!(peer)], CHAT_REPLY);
        let guide = self.guide.as_mut().unwrap();
        guide.chat_refresh = now + Duration::from_secs(5);
        match request {
            Ok(id) => guide.chat_request = Some((id, token)),
            Err(_) => {
                guide.panel.chat.as_mut().unwrap().status = self.lang.t("native.could_not_load_xbox_messages_d8f5c6665b");
                guide.worker.show(guide.panel.clone());
            }
        }
    }

    fn advance_guide_chat_avatar(&mut self) {
        let Some(guide) = self.guide.as_ref().filter(|guide| {
            guide.worker.mapped() && !guide.panel.party.open && guide.panel.profile.is_none()
        }) else {
            return;
        };
        let Some(chat) = guide.panel.chat.as_ref() else {
            return;
        };
        let url = guide.chat_avatar_url(chat.token);
        if (url.is_none() && chat.avatar.is_none())
            || (chat.avatar.is_some() && url == guide.loaded_chat_avatar_url.as_deref())
        {
            return;
        }
        let url = url.map(str::to_owned);
        let pixels = self
            .peek_avatar(url.as_deref())
            .and_then(|image| AvatarPixels::from_image(&image));
        let guide = self.guide.as_mut().unwrap();
        let chat = guide.panel.chat.as_mut().unwrap();
        guide.loaded_chat_avatar_url = pixels.as_ref().and(url);
        if chat.avatar.is_some() || pixels.is_some() {
            chat.avatar = pixels;
            guide.worker.show(guide.panel.clone());
        }
    }

    /// Roster pictures arrive asynchronously, so this re-checks the roster rows
    /// whose current validated source is not cached yet. Every unresolved row
    /// is probed (a cache hit is cheap and a bounded queue drops the rest), so
    /// a few slow or failing CDN images cannot starve later rows. No new
    /// source, and a publish whenever the row pictures actually change,
    /// including a removal.
    fn advance_guide_friend_avatars(&mut self) {
        let Some(guide) = self.guide.as_ref().filter(|guide| {
            guide.worker.mapped() && guide.panel.profile.is_none()
        }) else {
            return;
        };
        let mut rows = Vec::new();
        for person in guide.panel.people.iter().take(40) {
            let Some(url) = guide.friend_avatar_source(person.token) else {
                continue;
            };
            let cached = guide
                .friend_avatars
                .get(&person.token)
                .is_some_and(|(loaded, _)| loaded == url);
            if !cached {
                rows.push((person.token, url.to_owned()));
            }
        }
        for (token, url) in rows {
            if !self
                .guide
                .as_ref()
                .is_some_and(|guide| guide.friend_avatar_source(token) == Some(url.as_str()))
            {
                continue;
            }
            // A cache miss only queues a bounded fetch; the image itself is
            // re-checked when it arrives, never fetched outside guide scope.
            let Some(pixels) = self
                .peek_avatar(Some(&url))
                .and_then(|image| AvatarPixels::from_image(&image))
            else {
                continue;
            };
            let guide = self.guide.as_mut().unwrap();
            if guide.friend_avatar_source(token) == Some(url.as_str()) {
                guide.cache_friend_avatar(token, &url, pixels);
            }
        }
        let guide = self.guide.as_mut().unwrap();
        if guide.sync_friend_avatars() {
            guide.worker.show(guide.panel.clone());
        }
    }

    fn guide_invite_state(&self) -> &str {
        if !self.implemented(INVITE) {
            return "unsupported-runtime";
        }
        self.snapshot
            .child("gameOperation")
            .and_then(|op| op.text("inviteState"))
            .unwrap_or("unsupported-runtime")
    }

    pub(super) fn update_guide_incoming(&mut self) {
        let Some(g) = self.guide.as_ref().filter(|g|g.worker.mapped()) else {return};
        let preferred = g.panel.reveal_invite;
        let mut pins = self.friend_invitations_for(g.all_friends.iter().filter_map(|p|g.peers.get(&p.token))
            .filter(|id|!g.relationship_blocked.contains(*id)).map(String::as_str), preferred);
        let mut pinned = HashMap::new();
        if !pins.is_empty() {
            let target = g.all_friends.iter().find(|p| preferred > 0 && g.peers.get(&p.token)
                .and_then(|id|pins.get(id)).is_some_and(|row|row.focus_id == preferred));
            for person in target.into_iter().chain(&g.all_friends) {
                let Some(row) = g.peers.get(&person.token).and_then(|id|pins.remove(id)) else {continue};
                pinned.insert(person.token, IncomingInvite { token:row.focus_id, title:row.title.to_string(),detail:row.detail.to_string(),enabled:row.enabled });
                if pinned.len() == 40 { break; }
            }
        }
        let mut rows = self
            .incoming_invite_rows()
            .into_iter()
            .map(|offer| IncomingInvite {
                token: offer.focus_id,
                title: offer.title.to_string(),
                detail: offer.detail.to_string(),
                enabled: offer.enabled,
            })
            .collect::<Vec<_>>();
        if preferred > 0 { rows.sort_by_key(|r| r.token != preferred); }
        let chat_rows = self.guide.as_ref()
            .and_then(|guide| guide.panel.chat.as_ref().and_then(|chat| guide.chat_peer(chat.token)))
            .map_or_else(Vec::new, |peer| self.invite_rows_for(Some(peer)))
            .into_iter().map(|row| IncomingInvite { token: row.focus_id, title: row.title.to_string(), detail: row.detail.to_string(), enabled: row.enabled }).collect::<Vec<_>>();
        let failure = self.incoming_invite_failure();
        if let Some(guide) = self.guide.as_mut().filter(|g| g.worker.mapped()) {
            if !rows.iter().any(|r|r.token == preferred) { guide.panel.reveal_invite = 0; }
            let changed = guide.panel.friend_invites != pinned;
            if changed {
                guide.panel.friend_invites = pinned;
                guide.order_friends();
                guide.sync_friend_avatars();
            }
            if changed || guide.panel.incoming != rows || guide.panel.chat_incoming != chat_rows || guide.panel.incoming_failure != failure {
                guide.panel.incoming = rows;
                guide.panel.chat_incoming = chat_rows;
                guide.panel.incoming_failure = failure;
                guide.worker.show(guide.panel.clone());
            }
        }
    }

    fn update_guide_outgoing(&mut self) {
        let options = self.recipient_options();
        let avatars = self.guide.iter().flat_map(|g| g.peers.iter()).map(|(&token,id)| (id.clone(),token)).collect();
        let dialog = self.game_dialog(&options, &avatars);
        let rows = self.runtime_picker_rows(&options);
        let failure = self.runtime_picker_failure();
        let labels = if rows.is_empty() {
            Vec::new()
        } else {
            std::iter::once(self.lang.t("friends.friend"))
                .chain(options.into_iter().map(|(_, label)| label))
                .collect::<Vec<_>>()
        };
        let cancel_label = self.lang.t("ui.cancel_19766ed");
        let Some(guide) = self.guide.as_mut().filter(|g| g.worker.mapped()) else {
            return;
        };
        let mut tokens = HashMap::new();
        let outgoing = rows
            .into_iter()
            .filter_map(|row| {
                let id = row.id.to_string();
                let token = if let Some((&token, _)) = guide
                    .outgoing_tokens
                    .iter()
                    .find(|(_, known)| **known == id)
                {
                    token
                } else {
                    guide.next_outgoing_token = guide.next_outgoing_token.checked_add(1)?;
                    guide.next_outgoing_token
                };
                tokens.insert(token, id);
                Some(OutgoingInvite {
                    token,
                    title: row.title.to_string(),
                    phase: row.phase.to_string(),
                    choosing: row.choosing,
                    can_choose: row.can_choose,
                    can_send: row.can_send,
                    can_cancel: row.enabled,
                    recipient: row.recipient.to_string(),
                    send_label: row.send_label.to_string(),
                })
            })
            .collect::<Vec<_>>();
        guide.outgoing_tokens = tokens;
        if guide.panel.game_dialog != dialog || guide.panel.outgoing != outgoing
            || guide.panel.recipients != labels
            || guide.panel.outgoing_failure != failure
            || guide.panel.cancel_label != cancel_label
        {
            guide.panel.game_dialog = dialog;
            guide.panel.outgoing = outgoing;
            guide.panel.recipients = labels;
            guide.panel.outgoing_failure = failure;
            guide.panel.cancel_label = cancel_label;
            guide.worker.show(guide.panel.clone());
        }
    }

    fn open_guide_party_picker(&mut self, session: &str) {
        let options = self
            .guide
            .as_ref()
            .filter(|guide| guide.panel.party.open)
            .map(|guide| {
                guide
                    .party_friends()
                    .iter()
                    .filter_map(|person| {
                        let peer = guide.peers.get(&person.token)?;
                        (self.party_prepare_session(peer) == Some(session)).then_some(peer.clone())
                    })
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default();
        if options.is_empty() {
            return;
        }
        if let Some(guide) = self.guide.as_mut() {
            guide.open_party_recipient(session, options, &self.lang);
        }
    }

    fn stage_guide_party_recipient(&mut self, target: PartyRecipient) {
        use super::party_invitation_controller::Draft;
        let voice = self.party_voice();
        let connected = voice.and_then(|v| v.text("phase")) == Some("connected");
        let draft = if connected {
            None
        } else {
            Self::home_history_owner(&self.snapshot)
                .zip(target.session.parse().ok())
                .map(|(owner, before)| Draft::new(owner, before, &target.peer))
        };
        if let Some(guide) = self.guide.as_mut() {
            guide.party_error.clear();
            guide.party_draft = draft;
            guide.party_recipient = connected.then_some(target);
        }
    }

    fn sync_guide_party_draft(&mut self) {
        use super::party_invitation_controller::Progress;
        let Some(guide) = self.guide.as_ref() else {
            return;
        };
        let Some(draft) = guide.party_draft.as_ref() else {
            return;
        };
        let current = (|| {
            let view = self.party_voice()?;
            let session = view.text("session")?;
            let phase = view.text("phase")?;
            let owner = Self::home_history_owner(&self.snapshot)?;
            let peer = draft.peer();
            if !guide.panel.party.open
                || self.guide_scope().as_ref() != Some(&guide.scope)
                || self.relationship_blocks_message(peer)
            {
                return None;
            }
            let token = guide
                .party_friends()
                .iter()
                .find(|p| guide.peers.get(&p.token).is_some_and(|key| key == peer))?
                .token;
            let progress = draft.progress(
                &owner,
                session.parse().ok()?,
                phase,
                view.bool_or("retryLeave", false) || self.party_leave_pending(),
            );
            Some((
                progress,
                PartyRecipient {
                    session: session.into(),
                    token,
                    peer: peer.into(),
                },
            ))
        })();
        let guide = self.guide.as_mut().unwrap();
        match current {
            Some((Progress::Wait, _)) => (),
            Some((Progress::Ready, target)) => {
                guide.party_draft = None;
                guide.party_recipient = Some(target);
            }
            _ => guide.party_draft = None,
        }
    }

    fn update_guide_party(&mut self) {
        self.sync_guide_party_draft();
        let current = self.party_voice().and_then(|v| v.text("session")).map(str::to_owned);
        let connected = self.party_voice().and_then(|v| v.text("phase")) == Some("connected");
        let own = connected.then(|| super::AuthVm::from_json(&self.snapshot).avatar).flatten();
        if self.guide.as_ref().is_some_and(|g| g.own_picture.as_ref().map(|v| &v.0) != own.as_ref()) {
            let pixels = own.and_then(|url| Some((url.clone(), AvatarPixels::from_image(&self.peek_avatar(Some(&url))?)?)));
            self.guide.as_mut().unwrap().own_picture = pixels;
        }
        let leaving = self.party_leave_pending();
        if let Some(guide) = &mut self.guide {
            if guide.inputs.as_ref().is_some_and(|p| Some(&p.session) != current.as_ref() || leaving
                || guide.panel.recipient.visit != 0 || guide.panel.profile.is_some()
                || !connected && !guide.panel.party.open) {
                guide.inputs = None;
            }
            if let Some(picker) = &mut guide.inputs {
                if picker.pending.as_ref().is_some_and(|p| p.is_finished()) {
                    let rows = picker.pending.take().unwrap().join().ok().and_then(Result::ok);
                    let saved = self.local_ui_profile.as_deref().and_then(|p| crate::core_party_media::selected_input(p).ok());
                    let failed = rows.is_none();
                    picker.populate(&self.lang, rows.unwrap_or_default(), saved);
                    if failed { picker.note = self.lang.t("social.party_inputs_failed"); }
                }
            }
        }
        let Some(guide) = self.guide.as_ref() else {
            return;
        };
        let available = self.party_voice().is_some();
        let open = available && guide.panel.party.open;
        let view = self.party_voice();
        let session = view
            .and_then(|v| v.text("session"))
            .unwrap_or("")
            .to_owned();
        let phase = view.and_then(|v| v.text("phase")).unwrap_or("idle");
        let selected = guide.party_recipient.as_ref().filter(|choice| {
            open && phase == "connected"
                && choice.session == session
                && guide.peers.get(&choice.token) == Some(&choice.peer)
                && guide
                    .party_friends()
                    .iter()
                    .any(|person| person.token == choice.token)
                && !self.relationship_blocks_message(&choice.peer)
                && view.is_some_and(|v| {
                    !v.items("peers")
                        .iter()
                        .any(|row| row.text("xuid") == Some(choice.peer.as_str()))
                })
        });
        let selection_valid = selected.is_some();
        let title = self.lang.t("social.party_dfa82f");
        let presentation = crate::ui::paint::party_presentation(
            &self.lang, self.party_reads_available(), &self.party_reads, view,
            self.party_leave_pending(), open && (guide.party_draft.is_some() || selection_valid), self.party_invite_pending(),
        );
        let detail = [&guide.party_error, &presentation.error, &presentation.membership, &presentation.notes]
            .into_iter().map(String::as_str).filter(|line| !line.is_empty())
            .collect::<Vec<_>>().join("\n");
        let mut buttons = Vec::new();
        // Only the local voice session owns the dock. Account membership,
        // joining, and microphone/output state are not connection signals.
        let show_dock = connected && !leaving && guide.panel.recipient.visit == 0 && guide.panel.profile.is_none();
        if open || show_dock {
            buttons.extend(crate::ui::paint::party_actions(self, |peer| {
                guide
                    .party_friends()
                    .iter()
                    .find(|p| guide.peers.get(&p.token).is_some_and(|id| id == peer))
                    .map(|p| p.name.clone())
            }).into_iter().filter(|row| {
                // While Leave is in flight a connected snapshot can still
                // arrive. Do not move its dock buttons into the Party list.
                if connected && !show_dock && matches!(row.control.as_str(), "mic" | "audio" | "settings" | "leave") { return false; }
                if row.control == "invite-unnamed" { return false; }
                if let Some(selection) = row.key.strip_prefix("dismiss-invite:") {
                    return open && self.party_reads.invites.as_ref().is_some_and(|rows| rows.items("").iter().any(|invite|
                        invite.text("selection") == Some(selection) && invite.text("gamertag").is_some_and(|s| !s.trim().is_empty())));
                }
                open || matches!(row.control.as_str(), "mic" | "audio" | "settings" | "leave") || !row.member_name.is_empty()
            }).map(|mut row| {
                if !open && !row.member_name.is_empty() { row.enabled = false; }
                if row.key == "start" { row.control = "start".into(); }
                if row.key.starts_with("connect-existing:") { row.control = "connect".into(); }
                if guide.party_draft.is_some() && matches!(row.control.as_str(), "start" | "connect") {
                    row.key = format!("review:{}",row.key).into();
                }
                row
            }));
        }
        if open {
            if phase == "connected" {
                if let Some(choice) = selected {
                    let name = guide
                        .party_friends()
                        .iter()
                        .find(|row| row.token == choice.token)
                        .unwrap()
                        .name
                        .as_str();
                    buttons.push(crate::generated::PartyAction {
                        key: format!("send-friend:{}", choice.token).into(),
                        control: "send-friend".into(),
                        label: format!(
                            "{}: {name}",
                            self.lang.t("native.invite_to_party_bf1d98350f")
                        )
                        .into(),
                        enabled: self.party_invite_args(&choice.peer).is_some(),
                        ..Default::default()
                    });
                    buttons.push(crate::generated::PartyAction {
                        key: format!("cancel-friend:{}", choice.token).into(),
                        label: self
                            .lang
                            .t("native.cancel_recipient_selection_e21dc2091a")
                            .into(),
                        enabled: true,
                        ..Default::default()
                    });
                }
            }
            if guide.party_draft.is_some() {
                buttons.push(crate::generated::PartyAction {
                    key: "cancel-draft".into(),
                    label: self
                        .lang
                        .t("native.cancel_recipient_selection_e21dc2091a")
                        .into(),
                    enabled: true,
                    ..Default::default()
                });
            }
            if selected.is_none()
                && guide.party_draft.is_none()
                && guide.party_friends().iter().any(|person| {
                    guide.peers.get(&person.token).is_some_and(|peer| {
                        self.party_prepare_session(peer) == Some(session.as_str())
                    })
                })
            {
                buttons.push(crate::generated::PartyAction {
                        key: "choose-recipient".into(),
                        control: "choose".into(),
                    label: self
                        .lang
                        .t("native.choose_recipient_ebd842c1eb")
                        .into(),
                    enabled: true,
                    ..Default::default()
                });
            }
            buttons.push(crate::generated::PartyAction {
                key: "refresh".into(),
                control: "refresh".into(),
                label: self.lang.t("offline.refresh").into(),
                enabled: !self.party_reads.loading(),
                ..Default::default()
            });
        }
        let members_title = if buttons.iter().any(|row| !row.member_name.is_empty()) {
            self.lang.t("social.party_members_aaf4a3")
        } else {
            String::new()
        };
        if let Some(picker) = &guide.inputs {
            buttons.clear();
            buttons.push(crate::generated::PartyAction { key:"input-close".into(), control:"back".into(),
                label:self.lang.t("native.back_76900f1bfd").into(), enabled:true, ..Default::default() });
            buttons.extend(picker.options.iter().cloned());
        }
        let picture = |id: &str| guide.panel.people.iter().find(|p| guide.peers.get(&p.token).is_some_and(|x| x == id))
            .and_then(|p| guide.panel.friend_pictures.get(&p.token)).cloned();
        let visuals: Vec<_> = buttons.iter().map(|row| {
            if let Some(key) = row.key.strip_prefix("accept-invite:") {
                if let Some(invite) = self.party_reads.invites.as_ref().and_then(|rows| rows.items("").iter().find(|r| r.text("selection") == Some(key))) {
                    return (invite.text("gamertag").unwrap_or_default().to_owned(), invite.text("senderXuid").and_then(picture));
                }
            }
            let pic = if row.member_name.is_empty() { None } else if row.member_xuid.is_empty() {
                guide.own_picture.as_ref().map(|v| v.1.clone())
            } else { picture(&row.member_xuid) };
            (String::new(),pic)
        }).collect();
        let guide = self.guide.as_mut().unwrap();
        if !selection_valid {
            guide.party_recipient = None;
        }
        // Never associate a dismissal by display name, order or adjacent index.
        let offer_keys: Vec<_> = buttons.iter().map(|b| b.key.to_string()).collect();
        let mut actions = guide.party_buttons.update(&session, buttons);
        let dismissals: HashMap<_,_> = offer_keys.iter().zip(&actions).filter_map(|(key,row)| {
            let selection = key.strip_prefix("dismiss-invite:")?;
            (row.enabled && row.control == "invite-dismiss").then(|| (selection,(row.token,row.label.clone())))
        }).collect();
        for (key,row) in offer_keys.iter().zip(&mut actions) {
            row.dismiss = key.strip_prefix("accept-invite:").and_then(|id| dismissals.get(id)).cloned();
        }
        for (row,(name,pic)) in actions.iter_mut().zip(visuals) { row.inviter = name; row.picture = pic; }
        let panel = PartyPanel {
            invitations_title: self.lang.t("native.party_invitations_d98dc8cc73"),
            input_title: self.lang.t("social.party_input_title"),
            input_note: guide.inputs.as_ref().map(|p| p.note.clone()),
            dock: show_dock,
            available,
            open,
            title,
            status: presentation.status,
            detail,
            members_title,
            actions,
        };
        if guide.panel.party != panel {
            guide.panel.party = panel;
            guide.worker.show(guide.panel.clone());
        }
    }

    pub(super) fn guide_party_reply(&mut self, id: &str, ok: bool) {
        let Some(guide) = self
            .guide
            .as_mut()
            .filter(|g| g.party_request.as_deref() == Some(id))
        else {
            return;
        };
        super::party_invitation_controller::Draft::reply(&mut guide.party_draft, id, ok);
        guide.party_request = None;
        if !ok && guide.panel.party.open && guide.worker.mapped() {
            guide.party_error = self.lang.t("native.xbox_party_request_unavailable_63d5f5a787");
        }
    }

    fn guide_action(&mut self, ui: &App, wire: &Wire, action: Action) {
        if let Some(dialog) = self.guide.as_ref().and_then(|g| g.panel.game_dialog.as_ref()) {
            if self.guide_mapped() && dialog.enabled {
                match action {
                    Action::GameSearch(id, query) if id == dialog.id => self.dialog_query(&id, query),
                    Action::GamePick(id, index) if id == dialog.id && (index == -1 || index == -2 && dialog.valid || dialog.people.iter().any(|r| r.0 == index)) => self.dialog_action(ui, wire, &id, index),
                    _ => (),
                }
            }
            return;
        }
        if matches!(action, Action::GameSearch(..) | Action::GamePick(..)) { return; }
        if self.guide.as_ref().is_some_and(|g| g.inputs.is_some()) && !matches!(action,Action::Party(_)) { return; }
        if self.guide_profile_party_action(ui, wire, &action)
            || self.guide_directory_action(&action)
            || self.guide_relationship_action(ui, wire, &action)
            || self.guide_profile_action(&action)
            || self.guide_recipient_action(ui, wire, &action)
        {
            return;
        }
        let peer_token = match &action {
            Action::Send(token, _)
            | Action::OpenChat(token)
            | Action::OpenInboxChat(token)
            | Action::Invite(token) => Some(*token),
            _ => None,
        };
        if peer_token
            .and_then(|token| self.guide.as_ref()?.chat_peer(token))
            .is_some_and(|peer| self.relationship_blocks_message(peer))
        {
            return;
        }
        let scope = self.guide_scope();
        let invitation_state = self.guide_invite_state().to_owned();
        let invite_ready = invitation_state == "ready";
        let Some(guide) = self
            .guide
            .as_mut()
            .filter(|g| g.worker.mapped() && Some(&g.scope) == scope.as_ref())
        else {
            return;
        };
        match action {
            Action::ShowParty(open) if !open || guide.panel.party.available => {
                guide.panel.party.open = open;
                guide.party_buttons.current.clear();
                guide.party_recipient = None;
                guide.party_draft = None;
                guide.party_error.clear();
                if open {
                    self.request_party_reads(ui, wire);
                }
                self.update_guide_party();
                return;
            }
            Action::Party(token) if (guide.panel.party.open || guide.panel.party.dock)
                && guide.panel.recipient.visit == 0 && guide.panel.profile.is_none() => {
                let Some((session, key)) = guide.party_buttons.resolve(token) else {
                    return;
                };
                if !guide.panel.party.open && !matches!(key.as_str(), "mic-on" | "mic-off" | "audio-on" | "audio-off" | "leave" | "leave-current" | "party-settings" | "input-close") && !key.starts_with("input:") { return; }
                if let Some(picker) = &mut guide.inputs {
                    if key == "input-close" { guide.inputs = None; }
                    else if let Some(i) = key.strip_prefix("input:").and_then(|i| i.parse::<usize>().ok()) {
                        let Some(id) = picker.devices.get(i) else { return; };
                        if picker.session != session { return; }
                        if self.local_ui_profile.as_deref().is_some_and(|p| crate::core_party_media::save_input(p,id.as_deref()).is_ok()) {
                            for (idx,row) in picker.options.iter_mut().enumerate() { row.checked = idx == i; }
                            picker.note = self.lang.t("social.party_input_next");
                        } else { picker.note = self.lang.t("social.party_inputs_failed"); }
                    }
                    self.update_guide_party();
                    return;
                }
                if key == "party-settings" {
                    if self.party_voice().and_then(|v|v.text("session")) != Some(&session) || self.party_leave_pending() { return; }
                    self.guide.as_mut().unwrap().inputs = Some(GuideInputs::open(session, &self.lang));
                    self.update_guide_party();
                    return;
                }
                if let Some(selection) = key.strip_prefix("dismiss-invite:") {
                    if self.party_voice().and_then(|v|v.text("session")) == Some(&session) {
                        self.dismiss_offer(selection);
                        self.paint(ui);
                        self.update_guide_party();
                    }
                    return;
                }
                if key == "choose-recipient" {
                    self.open_guide_party_picker(&session);
                    return;
                }
                if key == "refresh" || key == "cancel-draft" {
                    guide.party_draft = None;
                    guide.party_recipient = None;
                    if key == "refresh" {
                        self.request_party_reads(ui, wire);
                    }
                    self.update_guide_party();
                    return;
                }
                let review = key.strip_prefix("review:");
                if review.is_some() && guide.party_draft.is_none() { return; }
                let friend = key
                    .split_once(':')
                    .and_then(|(op, number)| {
                        matches!(op, "cancel-friend" | "send-friend")
                            .then_some((op, number.parse::<i32>().ok()?))
                    })
                    .and_then(|(op, token)| {
                        let peer = guide.peers.get(&token)?.clone();
                        let staged = guide.party_recipient.as_ref().is_some_and(|choice| {
                            choice.token == token
                                && choice.session == session
                                && choice.peer == peer
                        });
                        Some((op, token, peer, staged))
                    });
                let request = if let Some((op, token, peer, staged)) = friend {
                    if self.party_voice().and_then(|v| v.text("session")) != Some(session.as_str())
                    {
                        return;
                    }
                    match op {
                        "cancel-friend" if staged => {
                            self.guide.as_mut().unwrap().party_recipient = None;
                            self.update_guide_party();
                            return;
                        }
                        "send-friend" if staged => self
                            .party_invite_args(&peer)
                            .map(|args| (crate::core_party::INVITE, args)),
                        _ => None,
                    }
                } else {
                    self.party_action_args(review.unwrap_or(&key), &session)
                };
                if let Some((method, args)) = request {
                    let id = if review.is_some() {
                        self.connect_for_review(ui, wire, method, args, PARTY_REPLY)
                    } else { self.send_party_action(ui, wire, method, args, PARTY_REPLY) }.ok();
                    let guide = self.guide.as_mut().unwrap();
                    if let Some(id) = id.as_deref() {
                        super::party_invitation_controller::Draft::command(
                            &mut guide.party_draft,
                            method,
                            id,
                        );
                    }
                    if method == crate::core_party::INVITE && id.is_some() {
                        guide.party_recipient = None;
                    }
                    guide.party_error = if id.is_none() {
                        self.lang.text("Xbox Party request unavailable.")
                    } else {
                        String::new()
                    };
                    guide.party_request = id;
                }
                self.update_guide_party();
                return;
            }
            Action::Party(_) | Action::ShowParty(_) => return,
            Action::OpenInbox => (), // Tab navigation is a read-only transition.
            _ if guide.panel.party.open => return,
            _ => (),
        }
        if guide.panel.inbox.open
            && matches!(
                action,
                Action::StageOutgoing(..) | Action::SubmitOutgoing(..) | Action::AcceptIncoming(..)
            )
        {
            return; // This tab does not present those confirmation controls.
        }
        match &action {
            Action::StageOutgoing(token, label) => {
                if let Some(id) = guide.outgoing_tokens.get(token).cloned().filter(|_| {
                    guide
                        .panel
                        .outgoing
                        .iter()
                        .any(|r| r.token == *token && r.choosing && r.can_choose)
                }) {
                    self.stage_runtime_choice(ui, &id, label, true);
                }
                return;
            }
            Action::SubmitOutgoing(token, invite) => {
                if let Some(id) = guide.outgoing_tokens.get(token).cloned().filter(|_| {
                    guide.panel.outgoing.iter().any(|r| {
                        r.token == *token
                            && r.choosing
                            && if *invite { r.can_send } else { r.can_cancel }
                    })
                }) {
                    self.submit_runtime_choice(ui, wire, &id, *invite);
                }
                return;
            }
            _ => (),
        }
        if let Action::AcceptIncoming(token) = action {
            if !guide
                .panel
                .incoming
                .iter()
                .any(|offer| offer.token == token && offer.enabled)
            {
                return;
            }
            let operation = guide.scope.operation.clone();
            if let Some(offer) = self
                .incoming_invite_rows()
                .into_iter()
                .find(|row| row.focus_id == token && row.enabled)
            {
                self.queue_incoming_invite(ui, wire, offer.id.as_str(), &operation);
            }
            return;
        }
        match action {
            Action::OpenInbox
                if guide.panel.inbox.available
                    && guide.panel.chat_available
                    && guide.panel.recipient.visit == 0
                    && guide.profile_visit.is_none()
                    && (guide.panel.party.open
                        || (guide.panel.chat.is_none() && !guide.panel.inbox.open)) =>
            {
                guide.panel.party.open = false;
                guide.party_buttons.current.clear();
                guide.party_recipient = None;
                guide.party_draft = None;
                guide.party_error.clear();
                guide.show_inbox(&self.lang);
            }
            Action::RetryInbox if guide.panel.inbox.open && guide.panel.chat.is_none() => {
                guide.retry_inbox(&self.lang)
            }
            Action::ShowFriends if guide.panel.inbox.open && guide.send_request.is_none() => {
                guide.panel.chat = None;
                guide.chat_request = None;
                guide.hide_inbox();
                guide.clear_recipient_picker();
            }
            Action::Select(token)
                if !guide.panel.inbox.open
                    && guide.directory.list == super::people_controller::List::Friends
                    && guide
                        .panel
                        .people
                        .iter()
                        .any(|person| person.token == token) =>
            {
                guide.panel.selected = token;
            }
            Action::OpenChat(token)
                if !guide.panel.inbox.open
                    && guide.directory.list == super::people_controller::List::Friends
                    && guide.panel.chat_available
                    && guide.send_request.is_none() =>
            {
                let Some(person) = guide
                    .panel
                    .people
                    .iter()
                    .find(|person| person.token == token)
                    .cloned()
                else {
                    return;
                };
                guide.panel.selected = token;
                guide.begin_chat(person, &self.lang);
            }
            Action::OpenInboxChat(token)
                if guide.panel.inbox.open
                    && guide.panel.chat_available
                    && guide.panel.chat.is_none() =>
            {
                let Some(person) = guide.inbox.person(token).cloned() else {
                    return;
                };
                guide.begin_chat(person, &self.lang);
            }
            Action::CloseChat if guide.send_request.is_none() => {
                guide.panel.chat = None;
                guide.chat_request = None;
                guide.recipients.chosen = None;
            }
            Action::Invite(token) if invite_ready && guide.invite_request.is_none() => {
                if (guide.panel.selected != token
                    || guide.panel.inbox.open
                    || guide.directory.list != super::people_controller::List::Friends)
                    && guide.panel.chat.as_ref().is_none_or(|c| c.token != token)
                {
                    return;
                }
                let Some(peer) = guide.online_friend(token) else {
                    return;
                };
                let args = vec![
                    json!(guide.scope.operation),
                    json!(guide.scope.account),
                    json!(peer),
                ];
                let result = self.send(ui, wire, INVITE, args, INVITE_REPLY);
                let state = self.guide_invite_state().to_owned();
                let guide = self.guide.as_mut().unwrap();
                match result {
                    Ok(request) => {
                        guide.invite_request = Some((request, token));
                        guide.invite_note = None;
                    }
                    Err(_) => guide.invite_note = Some((token, InviteNote::Unavailable)),
                }
                guide.update_invites(&self.lang, &state);
                return;
            }
            Action::Send(token, text)
                if guide.panel.chat_available && guide.send_request.is_none() =>
            {
                let Some(peer) = guide.chat_peer(token).map(str::to_owned) else {
                    return;
                };
                let Some(chat) = guide.panel.chat.as_mut().filter(|chat| chat.token == token)
                else {
                    return;
                };
                if text.trim().is_empty()
                    || text.chars().count() > 256
                    || text.chars().any(char::is_control)
                {
                    chat.status = self.lang.t("native.enter_a_message_of_1_256_characters_7fbf07f750");
                } else {
                    let args = vec![json!(guide.scope.account), json!(peer), json!(text)];
                    let request = self.send(ui, wire, SEND, args, SEND_REPLY);
                    let guide = self.guide.as_mut().unwrap();
                    let chat = guide.panel.chat.as_mut().unwrap();
                    match request {
                        Ok(id) => {
                            guide.send_request = Some((id, token));
                            guide.unconfirmed_token = None;
                            chat.sending = true;
                            chat.status = self.lang.t("native.sending_b8ed5279e8");
                        }
                        Err(_) => {
                            guide.unconfirmed_token = Some(token);
                            chat.status = self
                                .lang
                                .t("ui.sending_could_not_be_confirmed_your_draft_is_kep_504246d");
                        }
                    }
                    guide.worker.show(guide.panel.clone());
                    return;
                }
            }
            _ => return,
        }
        guide.update_invites(&self.lang, &invitation_state);
        guide.worker.show(guide.panel.clone());
    }

    pub(super) fn guide_reply(&mut self, label: &str, id: &str, ok: bool, result: &Value) {
        let current = self.guide_scope();
        let state = self.guide_invite_state().to_owned();
        let Some(guide) = self
            .guide
            .as_mut()
            .filter(|g| current.as_ref() == Some(&g.scope) && g.worker.mapped())
        else {
            return;
        };
        let lang = &self.lang;
        match label {
            REPLY if guide.request.as_deref() == Some(id) => {
                guide.request = None;
                let Some(rows) = result.as_array().filter(|_| ok) else {
                    guide.friends_unavailable(lang);
                    return;
                };
                let friends = people_with_limit(rows, &guide.peers, &mut guide.next_token, 2000);
                guide.all_friends = friends.people;
                guide.peers = friends.peers;
                guide.friend_avatar_urls = friends.avatar_urls;
                guide.order_friends();
                guide.revoke_removed_profile();
                guide.replace_recipient_friends(lang);
                if !guide
                    .panel
                    .people
                    .iter()
                    .any(|person| person.token == guide.panel.selected)
                {
                    guide.panel.selected =
                        guide.panel.people.first().map_or(0, |person| person.token);
                }
                if let Some(chat) = guide.panel.chat.as_mut() {
                    if let Some(person) = guide.panel.people.iter().find(|p| p.token == chat.token)
                    {
                        chat.name = person.name.clone();
                        chat.presence = person.presence.clone();
                        chat.online = person.online;
                    } else if guide.inbox.peer(chat.token).is_none()
                        && !guide
                            .recipients
                            .chosen
                            .as_ref()
                            .is_some_and(|(person, _)| person.token == chat.token)
                        && guide.send_request.is_none()
                    {
                        guide.panel.chat = None;
                        guide.chat_request = None;
                    }
                }
                let count = guide.panel.people.iter().filter(|p| p.online).count();
                guide.panel.summary = if guide.panel.people.is_empty() {
                    lang.t("ui.no_friends_returned_by_xbox_decddb3")
                } else if !guide.panel.chat_available {
                    lang.t("native.xbox_messages_are_unavailable_f2a59a32dc")
                } else {
                    lang.online_count(count)
                };
                // A kept picture is republished only when its exact validated
                // source is still current, so this snapshot never carries a
                // row picture that no longer matches the reply.
                guide.sync_friend_avatars();
            }
            CHAT_REPLY
                if guide
                    .chat_request
                    .as_ref()
                    .is_some_and(|(request, _)| request == id) =>
            {
                let (_, token) = guide.chat_request.take().unwrap();
                if guide.chat_peer(token).is_none() {
                    return;
                }
                let Some(chat) = guide.panel.chat.as_mut().filter(|chat| chat.token == token)
                else {
                    return;
                };
                if let Some(rows) = result.as_array().filter(|_| ok) {
                    chat.messages = messages(rows, &chat.name, lang);
                    if !chat.sending && guide.unconfirmed_token != Some(token) {
                        chat.status = if chat.messages.is_empty() {
                            lang.t("social.no_messages_in_this_conversation_1e56e8")
                        } else {
                            String::new()
                        };
                    }
                } else if !chat.sending && guide.unconfirmed_token != Some(token) {
                    chat.status = lang.t("native.could_not_load_xbox_messages_d8f5c6665b");
                }
            }
            INVITE_REPLY
                if guide
                    .invite_request
                    .as_ref()
                    .is_some_and(|(request, _)| request == id) =>
            {
                let (_, token) = guide.invite_request.take().unwrap();
                let note = if !ok {
                    InviteNote::Unavailable
                } else {
                    match result["outcome"].as_str() {
                        Some("sent") => InviteNote::Sent,
                        Some("not-joinable") => InviteNote::NotJoinable,
                        Some("failed") => InviteNote::Failed,
                        _ => InviteNote::Unconfirmed,
                    }
                };
                guide.invite_note = Some((token, note));
                guide.update_invites(lang, &state);
                return;
            }
            SEND_REPLY
                if guide
                    .send_request
                    .as_ref()
                    .is_some_and(|(request, _)| request == id) =>
            {
                let (_, token) = guide.send_request.take().unwrap();
                let current_peer = guide.chat_peer(token).is_some();
                let Some(chat) = guide.panel.chat.as_mut().filter(|chat| chat.token == token)
                else {
                    return;
                };
                chat.sending = false;
                if !current_peer {
                    guide.panel.chat = None;
                    guide.chat_request = None;
                } else if ok && result["id"].as_str().is_some_and(|id| !id.is_empty()) {
                    chat.sent = chat.sent.wrapping_add(1);
                    chat.status = lang.t("native.message_sent_a3d34439a0");
                    guide.unconfirmed_token = None;
                } else {
                    guide.unconfirmed_token = Some(token);
                    chat.status =
                        lang.t("ui.sending_could_not_be_confirmed_your_draft_is_kep_504246d");
                }
                guide.chat_refresh = Instant::now();
            }
            _ => return,
        }
        guide.update_invites(lang, &state);
        guide.worker.show(guide.panel.clone());
    }
}

impl Guide {
    fn chat_avatar_url(&self, token: i32) -> Option<&str> {
        // A conversation opened from the inbox or recipient picker can have a
        // different local token from the same person in the Friends roster.
        let peer = self.chat_peer(token)?;
        if self.relationship_blocked.contains(peer) {
            return None;
        }
        self.friend_avatar_urls.get(peer).map(String::as_str)
    }

    fn order_friends(&mut self) {
        let invited = |p:&&Person| self.panel.friend_invites.contains_key(&p.token);
        let mut people: Vec<_> = self.all_friends.iter().filter(invited)
            .chain(self.all_friends.iter().filter(|p| !invited(p))).take(40).cloned().collect();
        if self.panel.reveal_invite > 0 {
            if let Some(index) = people.iter().position(|p| self.panel.friend_invites.get(&p.token)
                .is_some_and(|r|r.token == self.panel.reveal_invite)) { people[..=index].rotate_right(1); }
        }
        for token in [Some(self.panel.selected),self.panel.chat.as_ref().map(|c|c.token)].into_iter().flatten() {
            if !people.iter().any(|p|p.token==token) {
                if let Some(person)=self.all_friends.iter().find(|p|p.token==token) { people.push(person.clone()); }
            }
        }
        self.panel.people = people;
    }

    /// The validated Friends source for one roster row, or `None` when the row
    /// token, the peer projection or the blocked state is no longer current.
    fn friend_avatar_source(&self, token: i32) -> Option<&str> {
        let peer = self.peers.get(&token)?;
        if self.relationship_blocked.contains(peer) {
            return None;
        }
        self.friend_avatar_urls.get(peer).map(String::as_str)
    }

    /// Republishable pictures: only cached pixels whose exact validated source
    /// is still current. The stored URL is the identity, so a changed or
    /// revoked source can never keep painting an older picture.
    fn friend_pictures(&self) -> HashMap<i32, AvatarPixels> {
        self.panel
            .people
            .iter()
            .filter_map(|person| {
                let (url, pixels) = self.friend_avatars.get(&person.token)?;
                (self.friend_avatar_source(person.token) == Some(url.as_str()))
                    .then(|| (person.token, pixels.clone()))
            })
            .collect()
    }

    /// Recomputes the panel map after the source set changed in place (for
    /// example after a block). Returns whether the published map changed, so
    /// the caller only pays for a `show` when a row picture actually goes away.
    pub(super) fn sync_friend_avatars(&mut self) -> bool {
        let wanted = self.friend_pictures();
        let inbox_pictures: HashMap<_,_> = self.panel.inbox.rows.iter().filter_map(|row| {
            let id = self.inbox.peer(row.token)?;
            let friend = self.panel.people.iter().find(|p| self.peers.get(&p.token).is_some_and(|peer| peer == id))?;
            Some((row.token, wanted.get(&friend.token)?.clone()))
        }).collect();
        // Do not pin old image buffers as friends enter and leave the visible roster.
        self.friend_avatars.retain(|token, _| wanted.contains_key(token));
        if self.panel.friend_pictures == wanted && self.panel.inbox_pictures == inbox_pictures {
            return false;
        }
        self.panel.friend_pictures = wanted;
        self.panel.inbox_pictures = inbox_pictures;
        true
    }

    /// Caches one decoded roster avatar. The URL is kept only as identity for
    /// the exact source that produced these pixels; nothing is fetched here.
    fn cache_friend_avatar(&mut self, token: i32, url: &str, pixels: AvatarPixels) {
        self.friend_avatars.insert(token, (url.to_owned(), pixels));
    }

    fn begin_chat(&mut self, person: Person, lang: &crate::i18n::Lang) {
        if self
            .panel
            .chat
            .as_ref()
            .is_some_and(|chat| chat.token == person.token)
        {
            return;
        }
        let Some(visit) = self.chat_visit.checked_add(1) else { return; };
        self.chat_visit = visit;
        self.panel.chat = Some(Chat {
            visit,
            token: person.token,
            name: person.name,
            presence: person.presence,
            online: person.online,
            status: lang.t("social.desktop_loading"),
            ..Chat::default()
        });
        self.chat_request = None;
        self.chat_refresh = Instant::now();
    }
    fn online_friend(&self, token: i32) -> Option<&str> {
        let peer = self.chat_peer(token)?;
        if self.relationship_blocked.contains(peer) {
            return None;
        }
        self.panel
            .people
            .iter()
            .any(|person| {
                person.online && self.peers.get(&person.token).is_some_and(|id| id == peer)
            })
            .then_some(peer)
    }
    fn update_invites(&mut self, lang: &crate::i18n::Lang, state: &str) {
        let present = |token| self.online_friend(token).is_some();
        let chat = self.panel.chat.as_ref().map_or(0, |chat| chat.token);
        let available = |token| state == "ready" && self.invite_request.is_none() && present(token);
        let detail = |token| {
            if self.invite_request.is_some() {
                return lang.t("native.waiting_for_the_game_to_confirm_the_invi_11a5b00f2e");
            }
            if let Some((_, note)) = self.invite_note.filter(|(peer, _)| *peer == token) {
                return note.text(lang);
            }
            let key = match state {
                "ready" if token == 0 => {
                    "native.select_a_friend_to_invite_7e8950e5fe"
                }
                "ready"
                    if self
                        .inbox
                        .peer(token)
                        .is_some_and(|peer| !self.peers.values().any(|id| id == peer)) =>
                {
                    "native.game_invitations_in_guide_require_an_xbo_a698279fde"
                }
                "ready" if !present(token) => "native.this_friend_is_offline_d1f31e8307",
                "ready" => return String::new(),
                "waiting-for-game" => "native.start_or_join_an_online_lobby_to_enable_5e8428a262",
                "verifying-player" => "native.verifying_the_xbox_player_for_this_game_f8a3841836",
                "player-unavailable" => "native.could_not_verify_the_xbox_player_checkin_1d667e7d1a",
                "different-player" => "native.the_game_is_using_a_different_xbox_playe_a2ca69e0f8",
                "missing-title" => "native.this_game_has_no_verified_xbox_title_id_2da12f593b",
                "account-changed" => "native.the_xbox_account_changed_restart_the_gam_41e13f7474",
                "bridge-unavailable" => "native.could_not_connect_to_the_game_s_invite_s_612d4a0ebf",
                "sending" => "native.waiting_for_the_game_to_confirm_the_invi_11a5b00f2e",
                "unconfirmed" => "native.delivery_unconfirmed_restart_the_game_be_b8d9963380",
                "closed" => "native.the_game_session_has_closed_8ac5c2dfa3",
                _ => "native.the_selected_runtime_does_not_support_ga_afdb8fbb0c",
            };
            lang.t(key)
        };
        let left = (available(self.panel.selected), detail(self.panel.selected));
        let right = (available(chat), detail(chat));
        if left != (self.panel.invite_enabled, self.panel.invite_reason.clone())
            || right
                != (
                    self.panel.chat_invite_enabled,
                    self.panel.chat_invite_reason.clone(),
                )
        {
            (self.panel.invite_enabled, self.panel.invite_reason) = left;
            (
                self.panel.chat_invite_enabled,
                self.panel.chat_invite_reason,
            ) = right;
            self.worker.show(self.panel.clone());
        }
    }
    fn friends_unavailable(&mut self, lang: &crate::i18n::Lang) {
        self.panel.summary = lang.t("native.xbox_friends_are_unavailable_399227730a");
        // Keep the last validated projection while this same game and account
        // are active; stale data never survives an owner or connection change.
        if self.recipients.filtering_friends() && self.panel.recipient.people.is_empty() {
            self.panel.recipient.status = lang.t("native.could_not_load_xbox_friends_5617c5459c");
        }
        self.worker.show(self.panel.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn friend_pin_guide_full_roster_consumes_on_dispatch_only() {
        use slint::{ComponentHandle,Model};
        use slint::platform::software_renderer::{MinimalSoftwareWindow,RepaintBufferType};
        struct TestPlatform(std::rc::Rc<MinimalSoftwareWindow>);
        impl slint::platform::Platform for TestPlatform {
            fn create_window_adapter(&self)->Result<std::rc::Rc<dyn slint::platform::WindowAdapter>,slint::PlatformError> { Ok(self.0.clone()) }
        }
        slint::platform::set_platform(Box::new(TestPlatform(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer)))).unwrap();
        let ui=App::new().unwrap();ui.show().unwrap();
        let mut c=Controller::new(crate::i18n::Lang::new("en"));
        let (wire,frames)=Wire::capturing_for_tests();
        c.implemented.extend([FRIENDS.into(),crate::core_game_invite::ACCEPT.into()]);
        c.guide_display.status=crate::native_overlay::DisplayCapability::Ready;
        let now=chrono::Utc::now().timestamp_millis();
        let key="a".repeat(32);
        let preview=json!({"sender":"Same","noticeId":key,"until":now+30000,"expires":now+600000,
            "avatarKey":crate::core_game_invite::preview_avatar_key("fixture",&key,"45")});
        let mut data=json!({"settings":{"firstRunCompleted":true},"auth":{"stored":true,"username":"fixture"},
            "games":[{"id":"demo","title":"Fixture"}],"gameOperation":{"kind":"launch","status":"running","id":"demo-run","gameId":"demo","offline":false,"invitePreviews":[preview]}});
        c.apply_snapshot(&ui,&data);
        c.guide_shortcut.gaming=true;
        assert!(!c.guide_shortcut.deck_enabled());
        assert!(c.guide_enabled(), "keyboard Overlay remains available without a pad lease");
        c.guide_shortcut.status = crate::platform::guide_shortcut::Status::Active("Alt+G".into());
        assert!(c.guide_shortcut.deck_enabled());
        assert!(c.guide_enabled(), "an older runtime must not disable keyboard access");
        c.social_open=true;c.social.tab="friends".into();c.social.identity=Some("fixture".into());
        let rows: Vec<_>=(1..=45).map(|id|json!({"gamertag":"Same","xuid":id.to_string(),"online":id<45})).collect();
        c.social.friends=Some(crate::domain::json::Json::from_value(&json!(rows)));
        let mut guide=Guide::new(c.guide_scope().unwrap(),Worker::fixture_mapped(),Panel::default());
        let projection=people_with_limit(&rows,&guide.peers,&mut guide.next_token,2000);
        guide.peers=projection.peers;guide.all_friends=projection.people;
        let selected=guide.all_friends[1].token;let first=guide.all_friends[0].token;let target=guide.all_friends[44].token;
        guide.panel.selected=selected;guide.order_friends();c.guide=Some(guide);
        assert!(!c.deck_frame(&ui,None,false,true));
        assert!(c.guide_mapped() && !c.deck.captured());
        c.guide_shortcut.gaming=false;
        c.update_guide_incoming();c.paint(&ui);
        let panel=c.guide.as_ref().unwrap().panel.clone();
        assert_eq!(panel.people[0].token,target);assert_eq!(panel.people[1].token,first);assert_eq!(panel.selected,selected);
        let row=&panel.friend_invites[&target];assert_eq!(row.token,0);assert!(!row.enabled);
        assert!(ui.get_social_people().row_data(0).unwrap().pinned);
        c.guide_action(&ui,&wire,Action::AcceptIncoming(0));assert!(frames.try_recv().is_err());
        let live="12345678-1234-1234-1234-123456789abc";
        data["gameOperation"]["invitePreviews"]=json!([]);
        data["gameOperation"]["incomingInvites"]=json!([{"id":live,"senderXuid":"45","sender":"Same","noticeId":key,"expires":now+600000}]);
        c.apply_snapshot(&ui,&data);c.update_guide_incoming();
        let token=c.guide.as_ref().unwrap().panel.friend_invites[&target].token;assert!(token>0);
        let second="12345678-1234-1234-1234-123456789abd";
        let original=data.clone();
        data["gameOperation"]["incomingInvites"].as_array_mut().unwrap().push(json!({"id":second,"senderXuid":"45","sender":"Same","noticeId":"b".repeat(32),"expires":now+600000}));
        c.apply_snapshot(&ui,&data);c.update_guide_incoming();
        let second_token=c.invite_destination(second).unwrap().token;
        assert_ne!(token,second_token);
        c.reveal_invite(&ui,second_token);
        let g=c.guide.as_ref().unwrap();assert!(g.worker.mapped());
        assert_eq!(g.panel.friend_invites[&target].token,second_token);
        assert_eq!(g.panel.incoming[0].token,second_token);assert_eq!(g.panel.people[0].token,target);
        assert!(frames.try_recv().is_err());
        c.reveal_invite(&ui,token);assert_eq!(c.guide.as_ref().unwrap().panel.friend_invites[&target].token,token);
        data=original;c.apply_snapshot(&ui,&data);c.update_guide_incoming();
        c.guide_action(&ui,&Wire::detached_for_tests(),Action::AcceptIncoming(token));
        assert!(!ui.get_social_invite_failure().is_empty());
        assert!(c.guide.as_ref().unwrap().panel.friend_invites[&target].enabled);
        c.seed_invite_queue_for_test();assert!(c.game_notices.owns_invite(live));
        for ok in [false,true] {
            c.guide_action(&ui,&wire,Action::AcceptIncoming(token));
            assert!(!c.game_notices.owns_invite(live));
            assert!(c.guide.as_ref().unwrap().panel.friend_invites.is_empty());
            assert!(ui.get_social_people().iter().all(|p|!p.pinned));
            assert_eq!(c.guide.as_ref().unwrap().panel.people[0].token,first);
            c.guide_action(&ui,&wire,Action::AcceptIncoming(token));
            let frame=frames.try_recv().unwrap();let req:Value=serde_json::from_slice(&frame[4..]).unwrap();
            assert_eq!(req["args"],json!(["demo-run","fixture",live]));
            let id=req["id"].as_str().unwrap();wire.complete_request(id);
            let refusal=json!({"code":"GAME_INVITE_UNAVAILABLE","message":"The game is not ready to accept an invitation."});
            c.response(&ui,&wire,id,ok,&json!({"queued":ok}),(!ok).then_some(&refusal));
            assert!(frames.try_recv().is_err());
            assert_eq!(c.guide.as_ref().unwrap().panel.friend_invites.contains_key(&target),!ok);
        }
        data["gameOperation"]["incomingInvites"]=json!([]);data["gameOperation"]["invitePreviews"]=json!([preview]);
        c.apply_snapshot(&ui,&data);c.update_guide_incoming();
        assert!(c.guide.as_ref().unwrap().panel.friend_invites.is_empty());
        c.guide_action(&ui,&wire,Action::AcceptIncoming(token));assert!(frames.try_recv().is_err());
        let panel=&c.guide.as_ref().unwrap().panel;assert!(panel.friend_invites.is_empty());
        assert_eq!(panel.people[0].token,first);assert_eq!(panel.selected,selected);
        assert!(ui.get_social_people().iter().all(|p|!p.pinned));assert!(c.overlay_invites().is_empty());
        assert!(frames.try_recv().is_err());

        // Native Guide -> captured controller frame -> actual Core acceptance
        // -> authenticated mailbox-v1 claim. No network service or game.
        let b=crate::core_game_invite::Bridge::fixture_start(123).unwrap();
        let hello=["hello-events","42","123"];let poll=["mailbox-v1","42","123","1","",""];
        b.fixture_exchange(&hello);assert!(b.query_identity());b.identity(Some("42"));
        assert_eq!(b.fixture_exchange(&hello).0,0);assert_eq!(b.fixture_exchange(&poll).0,0);
        b.fixture_baseline("42","fixture");assert!(b.query_inbox());
        let stamp=|ms|chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339();
        let handle="12345678-1234-1234-1234-123456789bbb";
        let raw=json!({"recipient":"42","items":[{"id":"fixture","kind":"game","handleType":"mpsd","gameInvite":true,
            "titleId":"123","sender":"45","gamertag":"Same","handle":handle,"timestamp":stamp(now-1000),"expiration":stamp(now+60000)}]});
        b.apply_inbox(Some(&raw),"fixture");let (actions,notices)=b.invite_views();assert_eq!(actions.len(),1);
        data["gameOperation"]["invitePreviews"]=json!(notices);data["gameOperation"]["incomingInvites"]=json!(actions);
        c.apply_snapshot(&ui,&data);c.update_guide_incoming();
        assert_eq!(ui.get_social_people().row_data(0).unwrap().invite.id,actions[0]["id"].as_str().unwrap());
        assert!(c.game_notice_invites().is_empty());assert_eq!(c.overlay_invites()[0].0,notices[0]["noticeId"]);
        let offer=c.guide.as_ref().unwrap().panel.friend_invites[&target].token;assert!(offer>0);
        c.guide_action(&ui,&wire,Action::AcceptIncoming(offer));
        assert!(c.guide.as_ref().unwrap().panel.friend_invites.is_empty());assert!(c.overlay_invites().is_empty());
        let frame=frames.try_recv().unwrap();let req:Value=serde_json::from_slice(&frame[4..]).unwrap();
        assert_eq!(req["args"],json!(["demo-run","fixture",actions[0]["id"]]));
        b.accept(req["args"][2].as_str().unwrap()).unwrap();let msg=b.fixture_exchange(&poll).1;
        assert_eq!(msg[2],format!("ms-xbl-multiplayer://inviteHandleAccept?handle={handle}&invitedXuid=42&senderXuid=45"));
        assert!(b.fixture_exchange(&poll).1.is_empty());c.stop_guide();
    }

    #[test]
    #[ignore = "run with the synthetic Windows SDK fixture in a network namespace"]
    fn cross_runtime_invite_reaches_both_surfaces_and_one_callback() {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Child, Command, Stdio};
        use std::rc::Rc;
        use slint::{ComponentHandle, Model, PhysicalSize};
        use slint::platform::{Platform, PlatformError, WindowAdapter};
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};

        struct Offscreen(Rc<MinimalSoftwareWindow>);
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
        }
        struct Reap(Child);
        impl Drop for Reap {
            fn drop(&mut self) {
                if self.0.try_wait().ok().flatten().is_none() {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
        }

        let standalone = std::env::var_os("NEXUS_INVITE_LOOPBACK_FIXTURE")
            .expect("Run only through the isolated loopback script");
        let bridge = crate::core_game_invite::Bridge::fixture_start(123).unwrap();
        let mut command = Command::new(standalone);
        bridge.environment(&mut command);
        let mut child = Reap(command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap());
        let mut commands = child.0.stdin.take().unwrap();
        let mut output = BufReader::new(child.0.stdout.take().unwrap());
        let mut next = || {
            let mut line = String::new();
            assert_ne!(output.read_line(&mut line).unwrap(), 0, "SDK fixture ended early");
            line.trim_end().to_owned()
        };
        assert_eq!(next(), "HELLO_PROBE");
        assert!(bridge.query_identity());
        bridge.identity(Some("42"));
        writeln!(commands, "verified").unwrap();
        assert_eq!(next(), "PUBLISHED");

        let offers = bridge.incoming();
        assert_eq!(offers.len(), 1);
        let id = offers[0]["id"].as_str().unwrap();
        assert_eq!(offers[0]["sender"], "Ada Fixture");
        assert!(offers[0].get("uri").is_none());
        let mut snapshot = json!({
            "settings":{"firstRunCompleted":true,"interfaceLanguage":"en"},
            "auth":{"stored":true,"running":false,"username":"fixture-store","player":"fixture-player"},
            "games":[{"id":"fixture","title":"Fixture lobby"}],
            "gameOperation":{"id":"fixture-operation","kind":"launch","status":"running","gameId":"fixture","offline":false,"incomingInvites":offers}
        });
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        let ui = App::new().unwrap();
        window.set_size(PhysicalSize::new(1280, 800));
        ui.show().unwrap();
        let (wire, requests) = Wire::capturing_for_tests();
        let mut controller = Controller::new(crate::i18n::Lang::new("en"));
        controller.implemented.extend([FRIENDS.into(), crate::core_game_invite::ACCEPT.into()]);
        controller.guide_display.status = crate::native_overlay::DisplayCapability::Ready;
        controller.social_open = true;
        controller.social.tab = "friends".into();
        controller.apply_snapshot(&ui, &snapshot);
        assert!(ui.get_social_open() && !ui.get_social_in_detail());
        assert!(controller.current_input_scope(&ui).starts_with("social:"));
        let scope = controller.guide_scope().expect("synthetic owned game");
        controller.guide = Some(Guide::new(scope, Worker::fixture_mapped(), Panel {
            heading: "Friends".into(),
            incoming_title: "Pozvánky".into(),
            accept_label: crate::controller::game_invite_controller::join_label(&controller.lang),
            ..Panel::default()
        }));
        controller.update_guide_incoming();
        let panel = controller.guide.as_ref().unwrap().panel.clone();
        let social = ui.get_social_incoming_invites();
        assert_eq!(social.row_count(), 1);
        let row = social.row_data(0).unwrap();
        assert_eq!(row.id, id);
        assert_eq!(ui.get_social_invite_accept(), "Join");
        assert_eq!(panel.accept_label, "Join");
        assert_eq!(panel.incoming.len(), 1);
        assert_eq!(panel.incoming[0].token, row.focus_id);
        assert_eq!(panel.incoming[0].detail, row.detail.as_str());
        assert!(requests.try_recv().is_err(), "display is never acceptance");
        assert_eq!(bridge.fixture_exchange(&["events", "0"]).0, 0x8000_000a,
            "the game mailbox stays pending before either explicit Join");

        let pressed = crate::native_overlay::fixture_press_incoming(panel).expect("enabled overlay control");
        controller.guide_action(&ui, &wire, Action::AcceptIncoming(pressed));
        let frame = requests.try_recv().expect("overlay must issue the real Core request");
        let request: Value = serde_json::from_slice(&frame[4..]).unwrap();
        assert_eq!(request["method"], crate::core_game_invite::ACCEPT);
        assert_eq!(request["args"], json!(["fixture-operation", "fixture-player", id]));
        controller.intent(&ui, &wire, "fixture", &crate::domain::connection::Connection::Ready,
            "social-runtime-invite-accept", id, "fixture-operation");
        assert!(requests.try_recv().is_err(), "a second surface cannot queue a second acceptance");

        bridge.accept(request["args"][2].as_str().unwrap()).unwrap();
        let rpc = request["id"].as_str().unwrap();
        wire.complete_request(rpc);
        controller.response(&ui, &wire, rpc, true, &json!({"queued":true}), None);
        writeln!(commands, "accept").unwrap();
        drop(commands);
        assert_eq!(next(), "ACTIVATED 1");
        assert!(child.0.wait().unwrap().success());
        assert!(bridge.accept(id).is_err(), "retired offer cannot activate again");
        assert!(bridge.incoming().is_empty());
        snapshot["gameOperation"]["incomingInvites"] = json!([]);
        controller.apply_snapshot(&ui, &snapshot);
        controller.update_guide_incoming();
        assert_eq!(ui.get_social_incoming_invites().row_count(), 0);
        assert!(controller.guide.as_ref().unwrap().panel.incoming.is_empty());
        controller.stop_guide();
    }

    #[test]
    fn guide_recipient_draft_starts_or_connects_muted_and_requires_explicit_send() {
        use slint::platform::{software_renderer::{MinimalSoftwareWindow, RepaintBufferType}, Platform, PlatformError, WindowAdapter};
        use std::rc::Rc;
        struct Offscreen(Rc<MinimalSoftwareWindow>);
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> { Ok(self.0.clone()) }
        }
        slint::platform::set_platform(Box::new(Offscreen(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer)))).unwrap();
        let ui = App::new().unwrap();
        for existing in [false, true] {
            let (wire, requests) = Wire::capturing_for_tests();
            let mut c = Controller::new(crate::i18n::Lang::new("en"));
            c.guide_display.status = crate::native_overlay::DisplayCapability::Ready;
            c.implemented.extend(crate::core_party::METHODS.iter().copied().chain([
                FRIENDS, CONVERSATION, SEND, crate::core_social::PARTY_ACTIVE, crate::core_social::PARTY_INVITES,
            ]).map(str::to_owned));
            let mut snapshot = json!({"settings":{"firstRunCompleted":true,"interfaceLanguage":"en"},
                "auth":{"stored":true,"username":"fixture-store","player":"fixture-player"},
                "gameOperation":{"id":"fixture-op","gameId":"fixture-game","kind":"launch","status":"running"},
                "partyVoice":{"phase":"idle","session":"4","mic":false,"peers":[]}});
            c.apply_snapshot(&ui,&snapshot);
            let mut guide = Guide::new(c.guide_scope().unwrap(),Worker::fixture_mapped(),Panel::default());
            let person = Person { token:1, name:"Fixture friend".into(), presence:String::new(),online:true };
            guide.begin_chat(person.clone(),&c.lang);
            let visit = guide.panel.chat.as_ref().unwrap().visit;
            guide.begin_chat(person.clone(),&c.lang);
            assert_eq!(guide.panel.chat.as_ref().unwrap().visit,visit);
            guide.panel.chat=None;
            guide.begin_chat(person.clone(),&c.lang);
            assert!(guide.panel.chat.as_ref().unwrap().visit>visit);
            guide.panel.chat=None;
            guide.peers.insert(1,"43".into());
            guide.panel.people.push(person);
            guide.panel.party.open=true;
            c.guide=Some(guide);
            c.party_reads.active=Some(if existing {1} else {0});
            if existing { c.party_reads.existing.push("a".repeat(64)); }
            let stage = |c:&mut Controller| {
                assert_eq!(c.party_prepare_session("43"),Some("4"));
                c.stage_guide_party_recipient(PartyRecipient{session:"4".into(),token:1,peer:"43".into()});
                c.update_guide_party();
            };
            let token = |c:&Controller,kind:&str| c.guide.as_ref().unwrap().panel.party.actions.iter()
                .find(|r|r.control==kind && r.enabled).unwrap().token;
            let kind=if existing {"connect"} else {"start"};
            stage(&mut c);
            let stale=token(&c,kind);
            let cancel=c.guide.as_ref().unwrap().panel.party.actions.iter().find(|r|r.label=="Cancel recipient selection").unwrap().token;
            c.guide_action(&ui,&wire,Action::Party(cancel));
            c.guide_action(&ui,&wire,Action::Party(stale));
            assert!(requests.try_recv().is_err());
            stage(&mut c);
            c.guide_action(&ui,&wire,Action::Party(token(&c,kind)));
            let next=||->Value{serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap()};
            let start=next();
            assert_eq!(start["method"],if existing {crate::core_party::CONNECT} else {crate::core_party::START});
            if existing {assert_eq!(start["args"][2],"a".repeat(64));}
            assert!(c.initial_mic.is_none() && requests.try_recv().is_err());
            snapshot["partyVoice"]=json!({"phase":"connected","session":"5","mic":false,"output":false,"peers":[]});
            c.apply_snapshot(&ui,&snapshot); c.update_guide_party();
            assert!(!c.guide.as_ref().unwrap().panel.party.actions.iter().any(|r|r.control=="send-friend"));
            let id=start["id"].as_str().unwrap(); wire.complete_request(id);
            c.response(&ui,&wire,id,true,&json!({"queued":true}),None); c.update_guide_party();
            assert!(c.take_initial_mic().is_none() && requests.try_recv().is_err());
            let panel=&c.guide.as_ref().unwrap().panel.party;
            assert!(panel.detail.contains("No invitation has been sent") && !panel.detail.contains("Your microphone is separate"));
            let send=token(&c,"send-friend");
            assert!(panel.actions.iter().any(|r|r.token==send && r.label.contains("Fixture friend")));
            c.guide_action(&ui,&wire,Action::Party(send));
            c.guide_action(&ui,&wire,Action::Party(send));
            let invite=next();
            assert_eq!(invite["method"],crate::core_party::INVITE);
            assert_eq!(invite["args"],json!(["fixture-store","fixture-player","5","43"]));
            assert!(requests.try_recv().is_err());
            let id=invite["id"].as_str().unwrap(); wire.complete_request(id);
            c.response(&ui,&wire,id,false,&Value::Null,None); c.update_guide_party();
            assert!(c.guide.as_ref().unwrap().panel.party.detail.contains("Xbox Party request unavailable"));
        }
    }

    #[test]
    fn game_invite_overlay_opens_once_and_player_selection_never_sends() {
        use crate::core_game_invite::{CHOOSE, CANCEL, PLAYERS};
        use slint::platform::{software_renderer::{MinimalSoftwareWindow, RepaintBufferType}, Platform, PlatformError, WindowAdapter};
        use std::rc::Rc;
        struct Offscreen(Rc<MinimalSoftwareWindow>);
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> { Ok(self.0.clone()) }
        }
        slint::platform::set_platform(Box::new(Offscreen(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer)))).unwrap();
        let ui = App::new().unwrap();
        const ID: &str = "11223344-1234-1234-1234-123456789abc";
        for (generic, mapped, cancel, many) in [(false,false,false,false),(true,false,false,false),(false,true,true,false),(true,true,true,false),(false,false,false,true),(false,true,true,true)] {
            let (wire, requests) = Wire::capturing_for_tests();
            let next = |step: &str| -> Value { serde_json::from_slice(&requests.try_recv().unwrap_or_else(|_| panic!("missing {step}, generic={generic}, cancel={cancel}"))[4..]).unwrap() };
            let mut c = Controller::new(crate::i18n::Lang::new("en"));
            c.guide_display.status = crate::native_overlay::DisplayCapability::Ready;
            c.implemented.extend([FRIENDS, CHOOSE, CANCEL, PLAYERS, INVITE].map(str::to_owned));
            let row = if generic { json!({"id":ID,"phase":"players","min":2,"max":2,"prompt":"Choose a team","allowed":["81","82"],"initial":["82"]}) } else { json!({"id":ID,"phase":"choosing","many":many}) };
            let mut snapshot = json!({"settings":{"firstRunCompleted":true},"auth":{"stored":true,"username":"store","player":"player"},
                "gameOperation":{"id":"fixture-op","gameId":"fixture-game","kind":"launch","status":"running","offline":false,"inviteState":"sending","invitePickerRequests":[row]}});
            c.apply_snapshot(&ui,&snapshot);
            let start = |c: &mut Controller,_:&App| {
                let mut guide = Guide::new(c.guide_scope().unwrap(),Worker::fixture_mapped(),Panel::default());
                guide.picker_owned = !mapped;
                c.guide = Some(guide);
            };
            if mapped { start(&mut c,&ui); }
            assert!(!c.advance_picker_with(&ui,&wire,|c,ui| { assert!(!mapped); start(c,ui); }));
            assert!(c.guide_mapped() && !c.social_open);
            c.apply_snapshot(&ui,&snapshot);
            assert!(!c.advance_picker_with(&ui,&wire,|_,_|panic!("reopened")));
            let req = next("friends");
            assert_eq!(req["method"],FRIENDS);
            let id = req["id"].as_str().unwrap();
            wire.complete_request(id);
            c.response(&ui,&wire,id,true,&json!([{"xuid":"81","gamertag":"Ada"},{"xuid":"82","gamertag":"Ben"},{"xuid":"83","gamertag":"Una"}]),None);
            c.update_guide_outgoing();
            let d = c.guide.as_ref().unwrap().panel.game_dialog.as_ref().unwrap();
            assert_eq!(d.people.len(),if generic {2} else {3});
            assert!(!d.valid);
            assert_eq!(d.people[1].2,generic);
            c.guide_action(&ui,&wire,Action::GamePick(ID.into(),-2));
            c.guide_action(&ui,&wire,Action::GamePick("stale".into(),0));
            c.guide_action(&ui,&wire,Action::GameSearch(ID.into(),"ad".into()));
            c.update_guide_outgoing();
            assert_eq!(c.guide.as_ref().unwrap().panel.game_dialog.as_ref().unwrap().people.len(),1);
            c.guide_action(&ui,&wire,Action::GamePick(ID.into(),0));
            c.update_guide_outgoing();
            assert!(c.guide.as_ref().unwrap().panel.game_dialog.as_ref().unwrap().valid);
            if many {
                c.guide_action(&ui,&wire,Action::GameSearch(ID.into(),"ben".into()));
                c.update_guide_outgoing();
                let d=c.guide.as_ref().unwrap().panel.game_dialog.as_ref().unwrap();
                assert_eq!(d.people[0].0,1);
                c.guide_action(&ui,&wire,Action::GamePick(ID.into(),1));
                c.guide_action(&ui,&wire,Action::GameSearch(ID.into(),String::new()));
                for _ in 0..2 { c.guide_action(&ui,&wire,Action::GamePick(ID.into(),2)); }
                c.apply_snapshot(&ui,&snapshot);
                c.update_guide_outgoing();
                let d=c.guide.as_ref().unwrap().panel.game_dialog.as_ref().unwrap();
                assert!(d.people[0].2 && d.people[1].2 && !d.people[2].2 && d.valid && d.subtitle.contains("2 selected"));
            }
            assert!(requests.try_recv().is_err());
            for _ in 0..2 { c.guide_action(&ui,&wire,Action::GamePick(ID.into(),if cancel {-1} else {-2})); }
            let req=next("submit");
            assert_eq!(req["method"],if generic {PLAYERS} else if cancel {CANCEL} else {CHOOSE});
            assert_eq!(req["args"][2],ID);
            assert_eq!(req["args"][3],if cancel { Value::Null } else if generic { json!("82,81") } else if many { json!("81,82") } else { json!("81") });
            assert!(requests.try_recv().is_err());
            let id = req["id"].as_str().unwrap();
            wire.complete_request(id);
            c.response(&ui,&wire,id,true,&json!({"phase":if generic {"finished"} else if cancel {"cancelled"} else {"sending"}}),None);
            assert!(!c.advance_runtime_invite_picker(&ui,&wire));
            assert_eq!(c.guide_open(), mapped);
            if many && !cancel {
                snapshot["gameOperation"]["invitePickerRequests"][0]=json!({"id":ID,"phase":"failed","many":true,"accepted":1,"attempted":2,"total":2});
                c.apply_snapshot(&ui,&snapshot);
                assert!(c.runtime_picker_rows(&[])[0].phase.contains("1 of 2"));
            }
            snapshot["gameOperation"]["status"]="ended".into();
            c.apply_snapshot(&ui,&snapshot);
            c.check_guide_scope();
            assert!(!c.guide_open());
        }
        // A map in progress must not raise the desktop. Once it fails there
        // is exactly one fallback, not an automatic launch loop.
        for generic in [false,true] {
            let (wire,requests) = Wire::capturing_for_tests();
            let mut c = Controller::new(crate::i18n::Lang::new("en"));
            c.guide_display.status = crate::native_overlay::DisplayCapability::Ready;
            c.implemented.extend([FRIENDS, CHOOSE, CANCEL, PLAYERS, INVITE].map(str::to_owned));
            let snapshot = json!({"settings":{"firstRunCompleted":true},"auth":{"stored":true,"username":"store","player":"player"},
                "gameOperation":{"id":"fixture-op","gameId":"fixture-game","kind":"launch","status":"running","offline":false,
                    "invitePickerRequests":[{"id":ID,"phase":if generic {"players"} else {"choosing"},"min":1,"max":1,"allowed":["81"],"initial":[]}]}});
            c.apply_snapshot(&ui,&snapshot);
            assert!(!c.advance_picker_with(&ui,&wire,|c,_| {
                let mut guide=Guide::new(c.guide_scope().unwrap(),Worker::fixture_opening(0),Panel::default());
                guide.picker_owned=true;
                c.guide=Some(guide);
            }));
            assert!(!c.advance_picker_with(&ui,&wire,|_,_|panic!("reopened")));
            assert!(!c.social_open && requests.try_recv().is_err());
            c.stop_guide();
            c.guide.take();
            assert_eq!(c.advance_picker_with(&ui,&wire,|_,_|panic!("retried failed map")), !generic);
            assert_eq!(c.social_open,!generic);
            if generic {
                let req: Value=serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
                assert_eq!(req["method"],PLAYERS);
                assert!(req["args"][3].is_null());
                assert!(requests.try_recv().is_err());
            }
            assert!(!c.advance_picker_with(&ui,&wire,|_,_|panic!("retry loop")));
        }
    }

    #[test]
    fn guide_voice_dock_rechecks_generation_and_game_invites_use_the_selected_online_friend() {
        use slint::platform::{software_renderer::{MinimalSoftwareWindow, RepaintBufferType}, Platform, PlatformError, WindowAdapter};
        use std::rc::Rc;
        struct Offscreen(Rc<MinimalSoftwareWindow>);
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> { Ok(self.0.clone()) }
        }
        slint::platform::set_platform(Box::new(Offscreen(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer)))).unwrap();
        let ui = App::new().unwrap();
        let (wire, requests) = Wire::capturing_for_tests();
        let mut controller = Controller::new(crate::i18n::Lang::new("en"));
        controller.guide_display.status = crate::native_overlay::DisplayCapability::Ready;
        controller.implemented.extend(crate::core_party::METHODS.iter().copied().chain([
            FRIENDS, SEND, CONVERSATION, INVITE, crate::core_social::PARTY_ACTIVE, crate::core_social::PARTY_INVITES,
        ]).map(str::to_owned));
        let mut snapshot = json!({
            "settings":{"firstRunCompleted":true},
            "auth":{"stored":true,"username":"fixture-store","player":"fixture-player"},
            "gameOperation":{"id":"fixture-op","gameId":"fixture-game","kind":"launch","status":"running","inviteState":"waiting-for-game"},
            "partyVoice":{"phase":"connected","session":"4","mic":true,"output":true,"peers":[{"xuid":"42","speaking":true}]}
        });
        controller.apply_snapshot(&ui, &snapshot);
        let scope = controller.guide_scope().unwrap();
        let mut guide = Guide::new(scope, Worker::fixture_mapped(), Panel::default());
        for (token,id) in [(1,"42"),(2,"43")] {
            guide.peers.insert(token,id.into());
            guide.panel.people.push(Person {token,name:"Same name".into(),presence:String::new(),online:true});
        }
        guide.panel.selected=2;
        guide.update_invites(&controller.lang,"waiting-for-game");
        assert!(!guide.panel.invite_enabled && !guide.panel.invite_reason.is_empty());
        controller.guide=Some(guide);
        controller.update_guide_party();
        let party=&controller.guide.as_ref().unwrap().panel.party;
        assert!(!party.open && party.dock);
        assert!(party.actions.iter().any(|r| r.speaking && !r.enabled && r.token==0));
        let old=party.actions.iter().find(|r|r.control=="mic").unwrap().token;
        controller.guide_action(&ui,&wire,Action::Invite(2));
        assert!(requests.try_recv().is_err());
        snapshot["gameOperation"]["inviteState"]="ready".into();
        snapshot["partyVoice"]["session"]="5".into();
        controller.apply_snapshot(&ui,&snapshot);
        controller.update_guide_party();
        controller.guide_action(&ui,&wire,Action::Party(old));
        controller.guide_action(&ui,&wire,Action::Invite(1));
        let guide=controller.guide.as_mut().unwrap();
        guide.panel.people[1].online=false;
        controller.guide_action(&ui,&wire,Action::Invite(2));
        let guide=controller.guide.as_mut().unwrap();
        guide.panel.people[1].online=true;
        guide.relationship_blocked.insert("43".into());
        controller.guide_action(&ui,&wire,Action::Invite(2));
        assert!(requests.try_recv().is_err());
        let guide=controller.guide.as_mut().unwrap();
        guide.relationship_blocked.clear();
        guide.update_invites(&controller.lang,"ready");
        assert!(guide.panel.invite_enabled && guide.panel.invite_reason.is_empty());
        controller.guide_action(&ui,&wire,Action::Invite(2));
        controller.guide_action(&ui,&wire,Action::Invite(2));
        let frame=requests.try_recv().unwrap();
        let req:Value=serde_json::from_slice(&frame[4..]).unwrap();
        assert_eq!(req["method"],INVITE);
        assert_eq!(req["args"],json!(["fixture-op","fixture-player","43"]));
        assert!(requests.try_recv().is_err());
        let guide=controller.guide.as_mut().unwrap();
        let mut inputs=GuideInputs {session:"5".into(),pending:None,devices:vec![],options:vec![],note:String::new()};
        inputs.populate(&controller.lang,vec![("fake-a".into(),"Headset".into()),("fake-b".into(),"Headset".into())],Some(Some("fake-b".into())));
        assert_eq!(inputs.options[1].label,"Headset (1)");
        assert!(inputs.options[2].checked);
        guide.inputs=Some(inputs);
        controller.update_guide_party();
        let token=controller.guide.as_ref().unwrap().panel.party.actions.iter().find(|r|r.control=="input").unwrap().token;
        let close=controller.guide.as_ref().unwrap().panel.party.actions.iter().find(|r|r.control=="back").unwrap().token;
        controller.guide_action(&ui,&wire,Action::Party(close));
        assert!(controller.guide.as_ref().unwrap().party_buttons.resolve(token).is_none());
        controller.guide_action(&ui,&wire,Action::Party(token));
        let guide=controller.guide.as_mut().unwrap();
        guide.panel.inbox.open=true;
        let mic=guide.panel.party.actions.iter().find(|r|r.control=="mic").unwrap().token;
        controller.guide_action(&ui,&wire,Action::Party(mic));
        let frame=requests.try_recv().unwrap();
        let req:Value=serde_json::from_slice(&frame[4..]).unwrap();
        assert_eq!(req["method"],crate::core_party::MIC);
        assert_eq!(req["args"][2],"5");
        assert_eq!(req["args"][3],false);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn overlay_scope_requires_a_running_owned_launch_and_changes_with_account_or_game() {
        let mut snapshot = json!({"gameOperation":{"id":"nexus-runner-a","gameId":"saved-game","kind":"launch","status":"running"},"auth":{"stored":true,"username":"login-a","player":"player-a"}});
        let first = Scope::current(&Json::from_value(&snapshot)).unwrap();
        snapshot["gameOperation"]["status"] = "finalizing".into();
        assert!(Scope::current(&Json::from_value(&snapshot)).is_none());
        snapshot["gameOperation"]["status"] = "running".into();
        snapshot["gameOperation"]["id"] = "nexus-runner-b".into();
        assert_ne!(Scope::current(&Json::from_value(&snapshot)).unwrap(), first);
        snapshot["gameOperation"]["id"] = "nexus-runner-a".into();
        snapshot["auth"]["username"] = "login-b".into();
        assert_ne!(Scope::current(&Json::from_value(&snapshot)).unwrap(), first);
        snapshot["auth"]["running"] = true.into();
        assert!(Scope::current(&Json::from_value(&snapshot)).is_none());
        snapshot["auth"]["running"] = false.into();
        snapshot["auth"]["stored"] = false.into();
        assert!(Scope::current(&Json::from_value(&snapshot)).is_none());
    }

    #[test]
    fn party_voice_main_and_guide_agree_on_account_membership_and_local_voice_in_czech() {
        use slint::Model;
        use slint::platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Platform, PlatformError, WindowAdapter,
        };
        use std::rc::Rc;
        struct Offscreen(Rc<MinimalSoftwareWindow>);
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window))).unwrap();
        let ui = App::new().unwrap();
        let mut controller = Controller::new(crate::i18n::Lang::new("cs"));
        controller.implemented.extend(crate::core_party::METHODS.iter().copied().chain([
            FRIENDS, crate::core_social::PARTY_ACTIVE, crate::core_social::PARTY_INVITES,
        ]).map(str::to_owned));
        controller.guide_display.status = crate::native_overlay::DisplayCapability::Ready;
        controller.social_open = true;
        controller.social.tab = "party".into();
        let mut snapshot = json!({
            "settings":{"firstRunCompleted":true,"interfaceLanguage":"cs"},
            "auth":{"stored":true,"username":"fixture-store","player":"fixture-player"},
            "gameOperation":{"id":"fixture-op","gameId":"fixture-game","kind":"launch","status":"running"},
            "partyVoice":{"phase":"idle","session":"4","mic":false}
        });
        controller.apply_snapshot(&ui, &snapshot);
        let scope = controller.guide_scope().expect("synthetic owned launch with an available Guide");
        let mut panel = Panel::default();
        panel.party.open = true;
        controller.guide = Some(Guide::new(scope, Worker::fixture_mapped(), panel));
        let (wire, requests) = Wire::capturing_for_tests();
        let finish_reads = |ctrl: &mut Controller, active: Option<Value>| {
            for (method, result) in [(crate::core_social::PARTY_ACTIVE, active),
                (crate::core_social::PARTY_INVITES, Some(json!([])))] {
                let frame = requests.try_recv().unwrap();
                let req: Value = serde_json::from_slice(&frame[4..]).unwrap();
                assert_eq!(req["method"], method);
                let id = req["id"].as_str().unwrap();
                wire.complete_request(id);
                ctrl.response(&ui, &wire, id, result.is_some(), &result.unwrap_or(Value::Null), None);
            }
        };
        let compare = |ctrl: &mut Controller| {
            ctrl.paint(&ui);
            ctrl.update_guide_party();
            let guide = &ctrl.guide.as_ref().unwrap().panel.party;
            assert!(guide.open);
            assert_eq!(guide.dock, ctrl.party_voice().and_then(|v| v.text("phase")) == Some("connected") && !ctrl.party_leave_pending());
            assert_eq!(ui.get_social_party_status().as_str(), guide.status);
            let detail = [ui.get_social_party_error(), ui.get_social_party_active_summary(), ui.get_social_party_voice_note()];
            assert_eq!(detail.iter().map(|line| line.as_str()).filter(|line| !line.is_empty())
                .collect::<Vec<_>>().join("\n"), guide.detail);
        };
        let choice = "a".repeat(64);
        controller.party_reads.active = Some(0);
        let expiry = chrono::Utc::now().timestamp_millis() + 60_000;
        let offer = |letter: &str, name: &str| json!({"selection":letter.repeat(64),"gamertag":name,"expiresAt":expiry});
        let a = offer("a", "Ada#42");
        let b = offer("b", "Guest#73");
        controller.party_reads.invites = Some(Json::from_value(&json!([a,b,offer("c", "")])));
        compare(&mut controller);
        let guide = controller.guide.as_ref().unwrap();
        let mut tokens = Vec::new();
        for (name, id) in [("Ada#42", "a"), ("Guest#73", "b")] {
            let button = guide.panel.party.actions.iter().find(|r| r.label == format!("Přijmout pozvánku od {name}")).unwrap();
            let (session, action) = guide.party_buttons.resolve(button.token).unwrap();
            assert_eq!(action, format!("accept-invite:{}", id.repeat(64)));
            let dismiss = button.dismiss.as_ref().unwrap().0;
            assert_eq!(guide.party_buttons.resolve(dismiss).unwrap(), (session.clone(),format!("dismiss-invite:{}",id.repeat(64))));
            assert_eq!(controller.party_action_args(&action, &session).unwrap().1[2], id.repeat(64));
            tokens.push(button.token);
        }
        assert_ne!(tokens[0],tokens[1]);
        assert_eq!(guide.panel.party.actions.iter().filter(|r| r.control == "settings").count(), 1);
        assert_eq!(guide.panel.party.actions.iter().filter(|r| r.control == "invite-dismiss").count(), 2);
        assert_eq!(guide.panel.party.actions.iter().filter(|r| r.control == "invite-accept").map(|r|r.inviter.as_str()).collect::<Vec<_>>(), ["Ada#42", "Guest#73"]);
        assert!(guide.party_buttons.current.iter().all(|(token,(_,key))|
            matches!(key.as_str(), "start" | "refresh" | "party-settings") || tokens.contains(token)
            || ["a","b"].iter().any(|id| key == &format!("dismiss-invite:{}", id.repeat(64)))));
        assert_eq!(ui.get_social_party_invitations().row_count(),3);
        let fresh = offer("d", "Ada#42");
        assert_eq!(controller.current_offers(&[a.clone(), b.clone()]).len(), 2);
        snapshot["partyVoice"]["retiredOffer"] = json!(choice);
        controller.apply_snapshot(&ui, &snapshot);
        assert_eq!(controller.current_offers(&[a.clone(), fresh.clone()]), vec![fresh]);
        assert_eq!(controller.party_reads.invites.as_ref().unwrap().items("").len(), 2);
        snapshot["partyVoice"]["retiredOffer"] = Value::Null;
        compare(&mut controller);
        let buttons = &controller.guide.as_ref().unwrap().party_buttons;
        assert!(buttons.resolve(tokens[0]).is_none());
        assert!(buttons.resolve(tokens[1]).is_some());
        controller.party_reads.active = None;
        compare(&mut controller);
        assert!(controller.guide.as_ref().unwrap().party_buttons.resolve(tokens[1]).is_none());
        assert!(requests.try_recv().is_err());
        controller.request_party_reads(&ui, &wire);
        finish_reads(&mut controller, Some(json!({"count":1,"choices":[choice]})));
        compare(&mut controller);
        assert_eq!(ui.get_social_party_status(), controller.lang.t("social.party_in_party"));
        assert!(ui.get_social_party_active_summary().is_empty());
        assert!(!ui.get_social_party_voice_note().contains("Hlas tu není připojený."));
        assert!(ui.get_social_party_voice_note().contains("Pokud jsi v této Party i na jiném zařízení"));
        assert!(controller.guide.as_ref().unwrap().panel.party.actions.iter().any(|row| row.enabled && row.control == "connect" && row.label == "Připojit se tady"));
        assert!(requests.try_recv().is_err(), "Copy cannot send Connect, Leave or Invite");

        controller.request_party_reads(&ui, &wire);
        compare(&mut controller);
        assert!(!ui.get_social_party_voice_note().contains("Hlas tu není připojený."));
        assert!(!ui.get_social_party_voice_note().contains("Pokud jsi v této Party i na jiném zařízení"));
        finish_reads(&mut controller, None);
        compare(&mut controller);
        assert_eq!(ui.get_social_party_active_summary(), "Aktivní Xbox Party se nepodařilo ověřit.");
        for (phase, expected) in [("connecting", "Připojuji se k Xbox Party…"),
            ("connected", "V Party"), ("leaving", "Opouštím Xbox Party…"),
            ("error", "Xbox Party leave not confirmed")] {
            snapshot["partyVoice"]["phase"] = phase.into();
            snapshot["partyVoice"]["retryLeave"] = json!(matches!(phase, "error" | "leaving"));
            controller.apply_snapshot(&ui, &snapshot);
            compare(&mut controller);
            assert_eq!(ui.get_social_party_status(), expected);
            assert!(ui.get_social_party_active_summary().is_empty());
            if phase == "connected" {
                assert_eq!(ui.get_social_party_voice_note(), "");
                assert!(!ui.get_social_party_voice_note().contains("Mikrofon"));
            }
        }
        snapshot["partyVoice"]["retryLeave"] = json!(false);
        snapshot["partyVoice"]["phase"] = "connecting".into();
        controller.apply_snapshot(&ui, &snapshot);
        compare(&mut controller);
        assert!(ui.get_social_party_actions().iter().any(|row| {
            row.key == "leave" && row.label == controller.lang.t("native.leave_party_080aba5354").as_str()
        }), "Before provenance is known, do not claim that stopping is local-only");
        snapshot["partyVoice"]["localVoiceOnly"] = json!(true);
        let mut cancel_token = None;
        for phase in ["connecting", "connected"] {
            let (key, control, label) = if phase == "connecting" {
                ("leave", "leave-local", controller.lang.t("ui.cancel_19766ed"))
            } else { ("leave-current", "leave", "Opustit Party".to_owned()) };
            snapshot["partyVoice"]["phase"] = phase.into();
            controller.apply_snapshot(&ui, &snapshot);
            compare(&mut controller);
            assert!(ui.get_social_party_actions().iter().any(|row| {
                row.key == key && row.control == control && row.label == label.as_str() && row.accessible_label == label.as_str()
            }));
            let guide = controller.guide.as_ref().unwrap();
            let token = guide.panel.party.actions.iter().find(|row| row.label == label.as_str()).unwrap().token;
            let (session, action) = guide.party_buttons.resolve(token).unwrap();
            assert_eq!(action, key);
            let (method, args) = controller.party_action_args(&action, &session).unwrap();
            assert_eq!(method, crate::core_party::LEAVE);
            if phase == "connecting" {
                cancel_token = Some(token);
                assert_eq!(args.len(), 3);
                assert!(controller.party_action_args("leave-current", &session).is_none());
            } else {
                assert!(guide.party_buttons.resolve(cancel_token.unwrap()).is_none());
                assert!(controller.party_action_args("leave", &session).is_none());
                assert_eq!(args[3], "current");
            }
            assert!(!ui.get_social_party_actions().iter().any(|row| row.label == "Disconnect voice here"));
            assert!(!controller.guide.as_ref().unwrap().panel.party.actions.iter().any(|row| row.label == "Disconnect voice here" || row.label == "Ukončit místní hlas"));
            if phase == "connecting" {
                assert_eq!(ui.get_social_party_status(), "Připojuji se k Xbox Party…");
                assert!(ui.get_social_party_active_summary().is_empty());
            } else {
                assert_eq!(ui.get_social_party_status(), "Party");
                assert_eq!(ui.get_social_party_active_summary(), "Členství v Party zatím není potvrzené.");
            }
        }
        snapshot["partyVoice"]["membershipConfirmed"] = true.into();
        snapshot["partyVoice"]["selfMember"] = json!({"role":null});
        controller.apply_snapshot(&ui, &snapshot);
        compare(&mut controller);
        assert_eq!(ui.get_social_party_status(), controller.lang.t("social.party_in_party"));
        assert!(ui.get_social_party_active_summary().is_empty());
        let session = snapshot["partyVoice"]["session"].as_str().unwrap();
        assert_eq!(controller.party_action_args("leave-current", session).unwrap().1[3], "current");
        assert!(controller.party_action_args("leave", session).is_none());
        snapshot["partyVoice"]["output"] = true.into();
        snapshot["partyVoice"]["peers"] = json!([{"xuid":"43","role":"owner","speaking":true}]);
        controller.apply_snapshot(&ui, &snapshot);
        compare(&mut controller);
        assert!(ui.get_social_party_actions().iter().any(|r| r.key == "mute:43" && r.speaking && !r.member_role.is_empty()));
        let guide = controller.guide.as_ref().unwrap();
        let peer_token = guide.panel.party.actions.iter().find(|row| {
            guide.party_buttons.resolve(row.token).is_some_and(|(_,key)| key == "mute:43")
        }).unwrap().token;
        assert_eq!(guide.panel.party.actions.iter().filter(|row| row.is_self).count(),1);
        assert!(guide.panel.party.actions.iter().any(|row|row.token==peer_token && !row.is_self));
        snapshot["partyVoice"]["peers"] = json!([]);
        snapshot["partyVoice"]["selfMember"] = json!({"role":"owner"});
        controller.apply_snapshot(&ui, &snapshot);
        compare(&mut controller);
        assert!(controller.guide.as_ref().unwrap().party_buttons.resolve(peer_token).is_none());
        assert!(ui.get_social_party_actions().iter().any(|r| r.member_xuid.is_empty() && !r.member_role.is_empty()));
        assert!(!ui.get_social_party_actions().iter().any(|r| r.key == "mute:43" || r.speaking));
        assert_eq!(ui.get_social_party_status(), controller.lang.t("social.party_in_party"));
        snapshot["partyVoice"]["membershipConfirmed"] = false.into();
        controller.apply_snapshot(&ui, &snapshot);
        compare(&mut controller);
        assert_eq!(ui.get_social_party_active_summary(), "Členství v Party zatím není potvrzené.");
        snapshot["partyVoice"]["phase"] = "leaving".into();
        controller.apply_snapshot(&ui, &snapshot);
        compare(&mut controller);
        assert_eq!(ui.get_social_party_status(), "Odpojuji hlas na tomto zařízení…");
        snapshot["partyVoice"]["phase"] = "error".into();
        snapshot["partyVoice"]["localVoiceOnly"] = json!(false);
        snapshot["partyVoice"]["error"] = "Xbox did not provide a voice answer in time. Voice did not connect on this device.".into();
        controller.apply_snapshot(&ui, &snapshot);
        compare(&mut controller);
        assert_eq!(ui.get_social_party_error(), "Xbox did not provide a voice answer in time. Voice did not connect on this device.");
        snapshot["partyVoice"]["error"] = "Xbox Party status is unavailable.".into();
        controller.apply_snapshot(&ui, &snapshot);
        compare(&mut controller);
        assert_eq!(ui.get_social_party_error(), "Stav Xbox Party není dostupný.");
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn party_guide_tokens_survive_reorder_but_not_disconnect_or_a_new_session() {
        let mut map = PartyTokens::default();
        let rows = |reverse| {
            let mut rows = vec![
                ("mic-on".to_owned(), "Microphone".to_owned(), true),
                ("leave".to_owned(), "Leave".to_owned(), true),
            ];
            if reverse {
                rows.reverse();
            }
            rows.into_iter()
                .map(|(key, label, enabled)| crate::generated::PartyAction {
                    key: key.into(),
                    label: label.into(),
                    enabled,
                    ..Default::default()
                })
                .collect()
        };
        let first = map.update("4", rows(false));
        assert_eq!(
            map.resolve(first[0].token),
            Some(("4".into(), "mic-on".into()))
        );
        assert_eq!(map.update("4", rows(true))[1].token, first[0].token);
        map.update("5", rows(false));
        assert!(map.resolve(first[0].token).is_none());
        let changed = map.update("5", rows(false));
        map.update("5", vec![]);
        let reopened = map.update("5", rows(false));
        assert!(map.resolve(changed[0].token).is_none());
        assert_ne!(reopened[0].token, changed[0].token);
    }

    #[test]
    fn overlay_people_projection_only_contains_bounded_display_data() {
        let rows: Vec<_> = (1..=45).map(|i| json!({"gamertag":"Friend\n", "presence":"Game".repeat(100), "online":true, "xuid":i.to_string(), "avatarUrl":"not-forwarded"})).collect();
        let mut next = 0;
        let first = people_with_limit(&rows, &HashMap::new(), &mut next, 40);
        assert_eq!(first.people.len(), 40);
        assert_eq!(first.people[0].name, "Friend");
        assert_eq!(first.people[0].presence.len(), 120);
        assert!(first.people[0].online);
        assert!(first.avatar_urls.is_empty());
        let selected = first.people[0].token;
        let switched = people_with_limit(
            &[rows[1].clone(), rows[0].clone()],
            &first.peers,
            &mut next,
            40,
        );
        assert_eq!(
            switched.people[1].token, selected,
            "Reordering cannot change the original recipient"
        );
        assert_eq!(switched.peers[&selected], "1");
        let empty = people_with_limit(
            &[json!({"gamertag":"Invalid", "xuid":"not a recipient"})],
            &switched.peers,
            &mut next,
            40,
        );
        assert!(!empty.peers.contains_key(&selected));
    }

    #[test]
    fn guide_chat_avatar_uses_only_current_validated_friend_for_the_exact_peer() {
        const AVATAR: &str = "https://gamerpic.xboxlive.com/fixture.png?size=96";
        let rows = [
            json!({"xuid":"1","gamertag":"Same name","avatarUrl":AVATAR}),
            json!({"xuid":"2","gamertag":"Same name","avatarUrl":"https://example.test/fixture.png"}),
            json!({"xuid":"3","gamertag":"Userinfo","avatarUrl":"https://user@gamerpic.xboxlive.com/fixture.png"}),
            json!({"xuid":"4","gamertag":"Port","avatarUrl":"https://gamerpic.xboxlive.com:8443/fixture.png"}),
            json!({"xuid":"5","gamertag":"Inline","avatarUrl":"data:image/png;base64,AA=="}),
            json!({"xuid":"6","gamertag":"Long","avatarUrl":format!("{AVATAR}{}", "a".repeat(2048))}),
            json!({"xuid":"7","gamertag":"Control","avatarUrl":format!("{AVATAR}\n")}),
        ];
        let mut next = 0;
        let friends = people_with_limit(&rows, &HashMap::new(), &mut next, 40);
        assert_eq!(friends.avatar_urls.len(), 1);
        let first = friends.people[0].clone();
        let other = friends.people[1].clone();
        let mut guide = Guide::new(
            Scope {
                operation: "fixture".into(),
                game: "fixture".into(),
                account: "fixture".into(),
                login: None,
                player: None,
            },
            Worker::fixture_failure(false),
            Panel::default(),
        );
        guide.peers = friends.peers;
        guide.friend_avatar_urls = friends.avatar_urls;
        assert_eq!(guide.chat_avatar_url(first.token), Some(AVATAR));
        assert_eq!(guide.chat_avatar_url(other.token), None);
        assert_eq!(guide.chat_avatar_url(50), None);

        guide.recipients.chosen = Some((Person { token: 50, ..first }, "1".into()));
        assert_eq!(guide.chat_avatar_url(50), Some(AVATAR));
        guide.relationship_blocked.insert("1".into());
        assert_eq!(guide.chat_avatar_url(50), None);
        guide.relationship_blocked.clear();
        guide.friend_avatar_urls.clear();
        assert_eq!(guide.chat_avatar_url(50), None);
    }

    #[test]
    fn guide_friend_pictures_follow_the_current_validated_source_per_row() {
        const AVATAR: &str = "https://gamerpic.xboxlive.com/fixture.png?size=96";
        const SECOND: &str = "https://avatar-ssl.xboxlive.com/fixture.png";
        let scope = || Scope {
            operation: "fixture".into(),
            account: "fixture".into(),
            login: None,
            player: None,
            game: "fixture".into(),
        };
        let mut next = 0;
        let friends = people_with_limit(
            &[
                json!({"xuid":"1","gamertag":"Loaded","avatarUrl":AVATAR}),
                json!({"xuid":"2","gamertag":"Fallback"}),
            ],
            &HashMap::new(),
            &mut next,
            40,
        );
        let mut guide = Guide::new(scope(), Worker::fixture_failure(false), Panel::default());
        let loaded = friends.people[0].clone();
        let neighbour = friends.people[1].clone();
        guide.panel.people = friends.people;
        guide.peers = friends.peers;
        guide.friend_avatar_urls = friends.avatar_urls;
        let decode = |rgb: [u8; 4]| {
            AvatarPixels::from_image(&slint::Image::from_rgba8(
                slint::SharedPixelBuffer::clone_from_slice(&rgb.repeat(16), 4, 4),
            ))
            .unwrap()
        };
        let first = decode([247, 20, 129, 255]);
        guide.cache_friend_avatar(loaded.token, AVATAR, first.clone());
        assert!(guide.sync_friend_avatars());
        assert_eq!(guide.panel.friend_pictures.len(), 1);
        assert!(guide.panel.friend_pictures[&loaded.token] == first);
        assert!(!guide.panel.friend_pictures.contains_key(&neighbour.token));
        assert!(!guide.sync_friend_avatars(), "unchanged map must not publish");

        // A row whose validated source changed must not keep the old picture.
        guide.friend_avatar_urls.insert("1".into(), SECOND.to_owned());
        assert!(guide.sync_friend_avatars());
        assert!(guide.panel.friend_pictures.is_empty());
        // The same source replaced by a re-decoded image is the only change.
        let second = decode([9, 9, 9, 255]);
        guide.friend_avatar_urls.insert("1".into(), AVATAR.to_owned());
        guide.cache_friend_avatar(loaded.token, AVATAR, second.clone());
        assert!(guide.sync_friend_avatars());
        assert!(guide.panel.friend_pictures[&loaded.token] == second);

        // A revoked or blocked row drops out in the same publish.
        guide.relationship_blocked.insert("1".into());
        assert!(guide.sync_friend_avatars());
        assert!(guide.panel.friend_pictures.is_empty());
        guide.relationship_blocked.clear();
        guide.friend_avatar_urls.clear();
        guide.cache_friend_avatar(loaded.token, AVATAR, second);
        assert!(!guide.sync_friend_avatars());
        assert!(guide.panel.friend_pictures.is_empty());

        // Removal from the roster clears immediately even if a token lingers.
        let mut next = 0;
        let narrowed = people_with_limit(
            &[json!({"xuid":"2","gamertag":"Fallback"})],
            &guide.peers,
            &mut next,
            40,
        );
        guide.panel.people = narrowed.people;
        guide.peers = narrowed.peers;
        guide.friend_avatar_urls = narrowed.avatar_urls;
        guide.cache_friend_avatar(loaded.token, AVATAR, decode([1, 2, 3, 255]));
        assert!(!guide.sync_friend_avatars());
        assert!(guide.panel.friend_pictures.is_empty());
        assert!(guide.friend_avatars.is_empty());
    }

    #[test]
    fn guide_party_filter_reaches_friends_beyond_the_visible_roster() {
        let mut rows = (1..=120)
            .map(|i| json!({"xuid":i.to_string(),"gamertag":format!("Friend {i:03}")}))
            .collect::<Vec<_>>();
        rows[119]["gamertag"] = "Unique late friend".into();
        let mut next = 0;
        let friends = people_with_limit(&rows, &HashMap::new(), &mut next, 2000);
        assert_eq!(friends.people.len(), 120);
        assert!(!friends.people[..40]
            .iter()
            .any(|p| p.name == "Unique late friend"));
        let mut guide = Guide::new(
            Scope {
                operation: "fixture".into(),
                account: "fixture".into(),
                login: None,
                player: None,
                game: "fixture".into(),
            },
            Worker::fixture_failure(false),
            Panel::default(),
        );
        guide.all_friends = friends.people;
        guide.peers = friends.peers;
        guide.next_token = next;
        let options = guide.peers.values().cloned().collect();
        let lang = crate::i18n::Lang::new("en");
        guide.open_party_recipient("17", options, &lang);
        assert_eq!(guide.panel.recipient.people.len(), 60);
        guide.test_filter_party("UNIQUE", &lang);
        assert_eq!(guide.panel.recipient.people[0].name, "Unique late friend");
        assert_eq!(guide.panel.recipient.people.len(), 1);
    }
    #[test]
    fn guide_failure_notice_is_scoped_one_shot_and_only_outside_foreground() {
        use slint::platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Platform, PlatformError, WindowAdapter,
        };
        use std::rc::Rc;
        struct Headless(Rc<MinimalSoftwareWindow>);
        impl Platform for Headless {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
        }
        slint::platform::set_platform(Box::new(Headless(MinimalSoftwareWindow::new(
            RepaintBufferType::NewBuffer,
        ))))
        .unwrap();
        let ui = App::new().unwrap();
        let (wire, requests) = Wire::capturing_for_tests();
        let mut controller = Controller::new(crate::i18n::Lang::new("en"));
        controller.implemented.push(FRIENDS.into());
        controller.guide_display.status = crate::native_overlay::DisplayCapability::Ready;
        let state = |id: &str, status: &str| json!({"settings":{"firstRunCompleted":true},"gameOperation":{"id":id,"gameId":"fixture","kind":"launch","status":status},"auth":{"stored":true,"username":"private-fixture"}});
        controller.apply_snapshot(&ui, &state("owned", "running"));
        let fail = |controller: &mut Controller, mapped: bool| {
            let worker = Worker::fixture_failure(mapped);
            assert!(worker.finished());
            controller.guide = Some(Guide::new(
                controller.guide_scope().unwrap(),
                worker,
                Panel::default(),
            ));
            controller.advance_guide(&ui, &wire, true);
        };
        let mut delivered = vec![];
        let mut emit =
            |title: &str, body: &str| delivered.push((title.to_string(), body.to_string()));
        fail(&mut controller, false);
        assert!(controller
            .toast
            .as_ref()
            .unwrap()
            .1
            .contains("could not open"));
        controller.deliver_guide_problem(false, &mut emit);
        controller.deliver_guide_problem(false, &mut emit);
        fail(&mut controller, true);
        assert!(controller
            .toast
            .as_ref()
            .unwrap()
            .1
            .contains("closed unexpectedly"));
        controller.deliver_guide_problem(false, &mut emit);
        fail(&mut controller, false);
        controller.deliver_guide_problem(true, &mut emit);
        controller.deliver_guide_problem(false, &mut emit);
        fail(&mut controller, true);
        controller.apply_snapshot(&ui, &state("replacement", "running"));
        controller.deliver_guide_problem(false, &mut emit);
        let worker = Worker::fixture_failure(true);
        controller.guide = Some(Guide::new(
            controller.guide_scope().unwrap(),
            worker,
            Panel::default(),
        ));
        controller.stop_guide();
        controller.advance_guide(&ui, &wire, true);
        controller.deliver_guide_problem(false, &mut emit);
        let worker = Worker::fixture_failure(false);
        controller.guide = Some(Guide::new(
            controller.guide_scope().unwrap(),
            worker,
            Panel::default(),
        ));
        controller.apply_snapshot(&ui, &state("replacement", "complete"));
        controller.advance_guide(&ui, &wire, true);
        controller.deliver_guide_problem(false, &mut emit);
        assert_eq!(
            delivered,
            [
                (
                    "Nexus Overlay".into(),
                    "Nexus Overlay could not open. Reopen the overlay and try again.".into()
                ),
                (
                    "Nexus Overlay".into(),
                    "Nexus Overlay closed unexpectedly. Reopen the overlay and try again.".into()
                )
            ]
        );
        assert!(requests.try_recv().is_err());
    }

    #[test]
    #[ignore = "requires a connected Wayland compositor with layer-shell"]
    fn overlay_owned_session_routes_chat_and_unmaps_on_game_exit() {
        use slint::platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Platform, PlatformError, WindowAdapter,
        };
        use std::rc::Rc;

        struct Offscreen(Rc<MinimalSoftwareWindow>);
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window))).unwrap();
        let ui = App::new().unwrap();
        let (wire, requests) = Wire::capturing_for_tests();
        let mut controller = Controller::new(crate::i18n::Lang::new("en"));
        controller.guide_display.status = crate::native_overlay::DisplayCapability::Ready;
        controller.page = "library".into();
        controller.implemented.extend(
            [
                FRIENDS,
                CONVERSATION,
                SEND,
                INVITE,
                profile::PEOPLE,
                inbox::READ,
                crate::core_game_invite::ACCEPT,
                crate::core_game_invite::CHOOSE,
                crate::core_game_invite::CANCEL,
            ]
            .into_iter()
            .map(str::to_owned),
        );
        assert!(!controller.guide_enabled());
        controller.toggle_guide_from_shortcut(&ui, true);
        assert!(
            !controller.guide_open(),
            "Global trigger requires a game session"
        );
        let mut snapshot = json!({"gameOperation":{"id":"nexus-runner-test","gameId":"owned-fixture","kind":"launch","status":"running","offline":false},"games":[{"id":"owned-fixture","title":"Fixture title"}],"auth":{"stored":true,"username":"inert-store","player":"inert"}});
        controller.apply_snapshot(&ui, &snapshot);
        assert!(
            controller.guide_enabled(),
            "Fixture launch and account should admit the action"
        );
        controller.toggle_guide(&ui, true);
        assert!(
            !controller.guide_open(),
            "Settings action is not a global trigger"
        );
        controller.toggle_guide_from_shortcut(&ui, false);
        assert!(
            !controller.guide_open(),
            "Disconnected launcher may not open the overlay"
        );
        controller.toggle_guide_from_shortcut(&ui, true);
        let deadline = Instant::now() + Duration::from_secs(5);
        let frame = loop {
            controller.advance_guide(&ui, &wire, true);
            if let Ok(frame) = requests.try_recv() {
                break frame;
            }
            assert!(
                Instant::now() < deadline,
                "No friends request after compositor map"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let request: Value = serde_json::from_slice(&frame[4..]).unwrap();
        assert_eq!(request["method"], FRIENDS);
        assert_eq!(request["window"], "main");
        assert_eq!(request["args"], json!([]));
        let id = request["id"].as_str().unwrap();
        controller.guide_reply(
            REPLY,
            "different-request",
            true,
            &json!([{"gamertag":"Wrong view"}]),
        );
        assert!(controller.guide.as_ref().unwrap().panel.people.is_empty());
        wire.complete_request(id);
        controller.response(
            &ui,
            &wire,
            id,
            true,
            &json!([{"gamertag":"Inert friend", "presence":"Online", "online":true, "xuid":"123"}]),
            None,
        );
        assert_eq!(
            controller.guide.as_ref().unwrap().panel.people[0].name,
            "Inert friend"
        );
        let token = controller.guide.as_ref().unwrap().panel.people[0].token;
        let queue =
            |ctrl: &Controller, action| ctrl.guide.as_ref().unwrap().worker.fixture_action(action);
        let next_request = || -> Value {
            serde_json::from_slice(
                &requests
                    .try_recv()
                    .expect("Expected bounded fixture request")[4..],
            )
            .unwrap()
        };
        let inbox_answer = |ctrl: &mut Controller, req: &Value, ok: bool, data: Value| {
            let id = req["id"].as_str().unwrap();
            wire.complete_request(id);
            ctrl.response(&ui, &wire, id, ok, &data, None);
        };
        let party_methods = crate::core_party::METHODS.iter().copied().chain([
            crate::core_social::PARTY_ACTIVE,
            crate::core_social::PARTY_INVITES,
        ]);
        controller
            .implemented
            .extend(party_methods.map(str::to_owned));
        snapshot["partyVoice"] = json!({"phase":"connected","session":"16","mic":false,"peers":[]});
        controller.apply_snapshot(&ui, &snapshot);
        controller.advance_guide(&ui, &wire, true);
        queue(&controller, Action::ShowParty(true));
        controller.advance_guide(&ui, &wire, true);
        for (method, result) in [
            (crate::core_social::PARTY_ACTIVE, json!({"count":0})),
            (crate::core_social::PARTY_INVITES, json!([])),
        ] {
            let request = next_request();
            assert_eq!(request["method"], method);
            inbox_answer(&mut controller, &request, true, result);
        }
        let party_button = |ctrl: &Controller, label: &str| {
            ctrl.guide
                .as_ref()
                .unwrap()
                .panel
                .party
                .actions
                .iter()
                .find(|row| row.label == label && row.enabled)
                .unwrap_or_else(|| panic!("Expected enabled Guide Party action: {label}"))
                .token
        };
        let choose = |ctrl: &mut Controller| {
            queue(ctrl, Action::Party(party_button(ctrl, "Choose recipient…")));
            ctrl.advance_guide(&ui, &wire, true);
            let panel = &ctrl.guide.as_ref().unwrap().panel.recipient;
            assert!(panel.party_picker && panel.visit > 0);
            let token = panel
                .people
                .iter()
                .find(|p| p.name == "Inert friend")
                .unwrap()
                .token;
            queue(ctrl, Action::ChooseRecipient(panel.visit, token));
        };
        let confirm = |ctrl: &Controller| party_button(ctrl, "Invite to Party: Inert friend");
        choose(&mut controller);
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let cancelled = confirm(&controller);
        queue(
            &controller,
            Action::Party(party_button(&controller, "Cancel recipient selection")),
        );
        queue(&controller, Action::Party(cancelled));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        choose(&mut controller);
        controller.advance_guide(&ui, &wire, true);
        let expired = confirm(&controller);
        snapshot["partyVoice"]["session"] = "17".into();
        controller.apply_snapshot(&ui, &snapshot);
        queue(&controller, Action::Party(expired));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        choose(&mut controller);
        controller.advance_guide(&ui, &wire, true);
        let joined = confirm(&controller);
        snapshot["partyVoice"]["peers"] = json!([{"xuid":"123","muted":false}]);
        controller.apply_snapshot(&ui, &snapshot);
        queue(&controller, Action::Party(joined));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        snapshot["partyVoice"]["peers"] = json!([]);
        controller.apply_snapshot(&ui, &snapshot);
        controller.advance_guide(&ui, &wire, true);
        choose(&mut controller);
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let selected = confirm(&controller);
        queue(&controller, Action::Party(selected));
        queue(&controller, Action::Party(selected));
        controller.advance_guide(&ui, &wire, true);
        let invite = next_request();
        assert_eq!(invite["method"], crate::core_party::INVITE);
        assert_eq!(invite["args"], json!(["inert-store", "inert", "17", "123"]));
        assert!(requests.try_recv().is_err());
        inbox_answer(&mut controller, &invite, true, json!({"queued":true}));
        controller.advance_guide(&ui, &wire, true);
        eprintln!("[guide-party-invite] selection read-only; cancel, generation and membership retire confirmation; exactly one separate Invite");
        queue(&controller, Action::ShowParty(false));
        controller.advance_guide(&ui, &wire, true);
        let profile_party = |c: &Controller| {
            c.guide
                .as_ref()?
                .panel
                .profile
                .as_ref()?
                .party
                .as_ref()
                .map(|(t, _)| *t)
        };
        let load_profile = |c: &mut Controller| {
            queue(c, Action::OpenProfile(token));
            c.advance_guide(&ui, &wire, true);
            assert!(
                profile_party(c).is_none(),
                "Loading details must not offer Party"
            );
            let details = next_request();
            assert_eq!(details["args"], json!(["profile", "123"]));
            inbox_answer(
                c,
                &details,
                true,
                json!({"xuid":"123","isSelf":false,"gamertag":"Inert friend"}),
            );
            c.advance_guide(&ui, &wire, true);
            let history = next_request();
            assert_eq!(history["args"], json!(["games", "123"]));
            inbox_answer(c, &history, true, json!({"items":[]}));
            profile_party(c).expect("A loaded current friend can open the Party chooser")
        };
        let old_visit = load_profile(&mut controller);
        queue(&controller, Action::CloseProfile);
        controller.advance_guide(&ui, &wire, true);
        let old_session = load_profile(&mut controller);
        assert_ne!(old_visit, old_session);
        queue(&controller, Action::ProfileParty(old_visit));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        assert!(profile_party(&controller).is_some());
        snapshot["partyVoice"]["session"] = "18".into();
        controller.apply_snapshot(&ui, &snapshot);
        queue(&controller, Action::ProfileParty(old_session));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let current = profile_party(&controller).unwrap();
        assert_ne!(old_session, current);
        queue(&controller, Action::ProfileParty(current));
        queue(&controller, Action::ProfileParty(current));
        controller.advance_guide(&ui, &wire, true);
        for (method, result) in [
            (crate::core_social::PARTY_ACTIVE, json!({"count":0})),
            (crate::core_social::PARTY_INVITES, json!([])),
        ] {
            let req = next_request();
            assert_eq!(req["method"], method);
            inbox_answer(&mut controller, &req, true, result);
        }
        assert!(requests.try_recv().is_err());
        assert!(controller.guide.as_ref().unwrap().panel.profile.is_none());
        queue(&controller, Action::Party(confirm(&controller)));
        controller.advance_guide(&ui, &wire, true);
        let invite = next_request();
        assert_eq!(invite["method"], crate::core_party::INVITE);
        assert_eq!(invite["args"], json!(["inert-store", "inert", "18", "123"]));
        inbox_answer(&mut controller, &invite, true, json!({"queued":true}));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        eprintln!("[guide-profile-party] stale profile and session rejected; profile button only stages, separate Invite sent once");
        queue(&controller, Action::ShowParty(false));
        controller.advance_guide(&ui, &wire, true);
        snapshot["partyVoice"] = json!({"phase":"idle","session":"18","mic":false,"peers":[]});
        controller.apply_snapshot(&ui, &snapshot);
        let proposal = load_profile(&mut controller);
        queue(&controller, Action::ProfileParty(proposal));
        controller.advance_guide(&ui, &wire, true);
        for (method, result) in [
            (crate::core_social::PARTY_ACTIVE, json!({"count":0})),
            (crate::core_social::PARTY_INVITES, json!([])),
        ] {
            let req = next_request();
            assert_eq!(req["method"], method);
            inbox_answer(&mut controller, &req, true, result);
        }
        assert!(requests.try_recv().is_err());
        controller.advance_guide(&ui, &wire, true);
        let draft_panel = &controller.guide.as_ref().unwrap().panel.party;
        assert!(draft_panel.detail.contains("No invitation has been sent"));
        assert!(draft_panel.actions.iter().any(|r|r.control=="start" && r.enabled));
        assert!(!draft_panel
            .actions
            .iter()
            .any(|row| row.label.starts_with("Invite to Party:")));
        queue(
            &controller,
            Action::Party(party_button(&controller, "Start a party")),
        );
        controller.advance_guide(&ui, &wire, true);
        let start = next_request();
        assert_eq!(start["method"], crate::core_party::START);
        assert!(controller.initial_mic.is_none());
        assert!(requests.try_recv().is_err());
        snapshot["partyVoice"] =
            json!({"phase":"connecting","session":"19","mic":false,"peers":[]});
        controller.apply_snapshot(&ui, &snapshot);
        controller.advance_guide(&ui, &wire, true);
        inbox_answer(&mut controller, &start, true, json!({"queued":true}));
        snapshot["partyVoice"]["phase"] = "connected".into();
        controller.apply_snapshot(&ui, &snapshot);
        controller.advance_guide(&ui, &wire, true);
        assert!(controller.take_initial_mic().is_none());
        let review = &controller.guide.as_ref().unwrap().panel.party;
        assert!(review.detail.contains("No invitation has been sent"));
        assert!(review.actions.iter().any(|r|r.control=="send-friend" && r.enabled));
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::Party(confirm(&controller)));
        queue(&controller, Action::Party(confirm(&controller)));
        controller.advance_guide(&ui, &wire, true);
        let invite = next_request();
        assert_eq!(invite["method"], crate::core_party::INVITE);
        assert_eq!(invite["args"], json!(["inert-store", "inert", "19", "123"]));
        inbox_answer(&mut controller, &invite, true, json!({"queued":true}));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        eprintln!("[guide-party-draft] disconnected profile stages only; explicit Start and scoped acknowledgement, then one separate Invite");
        queue(
            &controller,
            Action::Party(party_button(&controller, "Turn microphone on")),
        );
        controller.advance_guide(&ui, &wire, true);
        let mic = next_request();
        assert_eq!(mic["method"], crate::core_party::MIC);
        assert_eq!(mic["args"], json!(["inert-store", "inert", "19", true]));
        let leave_token = party_button(&controller, "Leave Party");
        queue(&controller, Action::Party(leave_token));
        queue(&controller, Action::Party(leave_token));
        controller.advance_guide(&ui, &wire, true);
        let leave = next_request();
        assert_eq!(leave["method"], crate::core_party::LEAVE);
        assert_eq!(leave["args"], json!(["inert-store", "inert", "19"]));
        assert!(requests.try_recv().is_err());
        snapshot["partyVoice"]["phase"] = "leaving".into();
        controller.apply_snapshot(&ui, &snapshot);
        inbox_answer(&mut controller, &leave, true, json!({"queued":true}));
        inbox_answer(&mut controller, &mic, false, Value::Null);
        assert!(controller.guide.as_ref().unwrap().party_error.is_empty());
        assert!(controller.guide.as_ref().unwrap().panel.party.open);
        controller.guide_action(&ui, &wire, Action::OpenInbox);
        let panel = &controller.guide.as_ref().unwrap().panel;
        assert!(
            !panel.party.open && panel.inbox.open,
            "Messages switches from Party without toggling it first"
        );
        controller.guide_action(&ui, &wire, Action::ShowFriends);
        assert!(
            requests.try_recv().is_err(),
            "Tab navigation did not send a write"
        );
        snapshot.as_object_mut().unwrap().remove("partyVoice");
        controller.apply_snapshot(&ui, &snapshot);
        controller.implemented.retain(|method| {
            !crate::core_party::METHODS.contains(&method.as_str())
                && method != crate::core_social::PARTY_ACTIVE
                && method != crate::core_social::PARTY_INVITES
        });
        eprintln!("[guide-party] Leave interrupts pending mic request; exact account/session sent once and late error ignored");
        queue(&controller, Action::ChooseDirectory(42));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::ChooseDirectory(1));
        controller.advance_guide(&ui, &wire, true);
        let recent = next_request();
        assert_eq!(recent["method"], directory::METHOD);
        assert_eq!(recent["args"], json!(["recent", null]));
        queue(&controller, Action::ChooseDirectory(2));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        inbox_answer(
            &mut controller,
            &recent,
            true,
            json!({"items":[{"xuid":"333","gamertag":"Old recent player"}],"truncated":false}),
        );
        assert!(controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .directory
            .people
            .is_empty());
        controller.advance_guide(&ui, &wire, true);
        let suggestion = next_request();
        assert_eq!(suggestion["args"], json!(["suggested", null]));
        inbox_answer(
            &mut controller,
            &suggestion,
            true,
            json!({"items":[{"xuid":"456","gamertag":"Suggested fixture","reason":"Fixture reason"}],"truncated":true}),
        );
        let current = &controller.guide.as_ref().unwrap().panel.directory;
        assert!(current.status.contains("incomplete"));
        assert_eq!(current.people[0].presence, "Fixture reason");
        let previous = current.people[0].token;
        queue(&controller, Action::ChooseDirectory(3));
        queue(&controller, Action::DirectoryProfile(previous));
        controller.advance_guide(&ui, &wire, true);
        let incoming = next_request();
        assert_eq!(incoming["args"], json!(["received-requests", null]));
        assert!(requests.try_recv().is_err());
        inbox_answer(&mut controller, &incoming, false, Value::Null);
        assert!(controller.guide.as_ref().unwrap().panel.directory.refresh);
        queue(&controller, Action::RefreshDirectory);
        controller.advance_guide(&ui, &wire, true);
        let retry_directory = next_request();
        assert_eq!(retry_directory["args"], incoming["args"]);
        inbox_answer(
            &mut controller,
            &retry_directory,
            true,
            json!({"items":[],"truncated":false}),
        );
        queue(&controller, Action::ChooseDirectory(4));
        controller.advance_guide(&ui, &wire, true);
        let sent_requests = next_request();
        assert_eq!(sent_requests["args"], json!(["sent-requests", null]));
        inbox_answer(
            &mut controller,
            &sent_requests,
            true,
            json!({"items":[],"truncated":false}),
        );
        queue(&controller, Action::ChooseDirectory(5));
        controller.advance_guide(&ui, &wire, true);
        let blocked_directory = next_request();
        assert_eq!(blocked_directory["args"], json!(["blocked", null]));
        inbox_answer(
            &mut controller,
            &blocked_directory,
            true,
            json!({"items":[{"xuid":"444","gamertag":"Blocked fixture"}],"truncated":false}),
        );
        let blocked_token = controller.guide.as_ref().unwrap().panel.directory.people[0].token;
        assert!(controller.guide_blocks_peer("444"));
        let relationship_read = crate::social_relationship::READ;
        let relationship_write = crate::social_relationship::CHANGE;
        controller
            .implemented
            .extend([relationship_read, relationship_write].map(str::to_owned));
        queue(&controller, Action::DirectoryProfile(blocked_token));
        controller.advance_guide(&ui, &wire, true);
        let directory_profile = next_request();
        assert_eq!(directory_profile["args"], json!(["profile", "444"]));
        let check_blocked = next_request();
        assert_eq!(check_blocked["method"], relationship_read);
        assert_eq!(check_blocked["args"], json!(["444"]));
        inbox_answer(&mut controller, &directory_profile, false, Value::Null);
        let state = |blocked| json!({"xuid":"444","favorite":false,"isFriend":false,"blocked":blocked,"requestState":"none","isFollowing":false,"isFollower":false});
        inbox_answer(&mut controller, &check_blocked, true, state(true));
        let options = &controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .profile
            .as_ref()
            .unwrap()
            .relationship
            .choices;
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].label, "Unblock");
        let unblock = options[0].token;
        queue(&controller, Action::Relationship(unblock));
        controller.advance_guide(&ui, &wire, true);
        let unblocked = next_request();
        assert_eq!(unblocked["method"], relationship_write);
        assert_eq!(unblocked["args"], json!(["inert", "444", "unblock"]));
        inbox_answer(
            &mut controller,
            &unblocked,
            true,
            json!({"success":true,"xuid":"444"}),
        );
        let unblocked_read = next_request();
        assert_eq!(unblocked_read["method"], relationship_read);
        inbox_answer(&mut controller, &unblocked_read, true, state(false));
        assert!(!controller.guide_blocks_peer("444"));
        queue(&controller, Action::CloseProfile);
        queue(&controller, Action::DirectoryProfile(blocked_token));
        controller.advance_guide(&ui, &wire, true);
        let refreshed = next_request();
        assert_eq!(refreshed["args"], blocked_directory["args"]);
        assert!(requests.try_recv().is_err());
        inbox_answer(
            &mut controller,
            &refreshed,
            true,
            json!({"items":[],"truncated":false}),
        );
        controller.implemented.retain(|method| {
            !matches!(
                method.as_str(),
                crate::social_relationship::READ | crate::social_relationship::CHANGE
            )
        });
        queue(&controller, Action::ChooseDirectory(0));
        controller.advance_guide(&ui, &wire, true);
        let friend_refresh = next_request();
        assert_eq!(friend_refresh["method"], FRIENDS);
        inbox_answer(
            &mut controller,
            &friend_refresh,
            true,
            json!([{"gamertag":"Inert friend","presence":"Online","online":true,"xuid":"123"}]),
        );
        eprintln!("[guide-people] five exact lists, stale reply/token and wrong index refused, retry/partial details, verified blocked-row Unblock and refresh");
        queue(&controller, Action::FindPlayer);
        controller.advance_guide(&ui, &wire, true);
        let picker = &controller.guide.as_ref().unwrap().panel.recipient;
        let find_visit = picker.visit;
        assert!(picker.profile_picker);
        queue(&controller, Action::EditRecipient(find_visit, "Ada".into()));
        queue(&controller, Action::OpenProfile(token));
        controller.advance_guide(&ui, &wire, true);
        assert!(
            requests.try_recv().is_err(),
            "Typing and hidden People rows must not issue requests"
        );
        queue(
            &controller,
            Action::SearchRecipient(find_visit, "Ada".into()),
        );
        controller.advance_guide(&ui, &wire, true);
        let find = next_request();
        assert_eq!(find["method"], recipient::SEARCH);
        assert_eq!(find["args"], json!(["search", "Ada"]));
        inbox_answer(
            &mut controller,
            &find,
            true,
            json!({"items":[{"xuid":"543","gamertag":"Ada fixture"}],"truncated":false}),
        );
        let found_token = controller.guide.as_ref().unwrap().panel.recipient.people[0].token;
        queue(
            &controller,
            Action::ChooseRecipient(find_visit, found_token + 1),
        );
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(
            &controller,
            Action::ChooseRecipient(find_visit, found_token),
        );
        controller.advance_guide(&ui, &wire, true);
        let exact_profile = next_request();
        assert_eq!(exact_profile["args"], json!(["profile", "543"]));
        assert!(requests.try_recv().is_err());
        assert!(controller.guide.as_ref().unwrap().panel.chat.is_none());
        inbox_answer(
            &mut controller,
            &exact_profile,
            true,
            json!({"xuid":"543","gamertag":"Exact Ada"}),
        );
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .profile
                .as_ref()
                .unwrap()
                .person
                .name,
            "Exact Ada"
        );
        queue(&controller, Action::CloseProfile);
        queue(&controller, Action::FindPlayer);
        controller.advance_guide(&ui, &wire, true);
        let cancel_find = controller.guide.as_ref().unwrap().panel.recipient.visit;
        assert_ne!(cancel_find, find_visit);
        queue(
            &controller,
            Action::SearchRecipient(cancel_find, "Grace".into()),
        );
        controller.advance_guide(&ui, &wire, true);
        let pending_find = next_request();
        queue(&controller, Action::CancelNewChat(cancel_find));
        controller.advance_guide(&ui, &wire, true);
        inbox_answer(
            &mut controller,
            &pending_find,
            true,
            json!({"items":[{"xuid":"654","gamertag":"Cancelled"}]}),
        );
        assert!(controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .recipient
            .people
            .is_empty());
        assert!(requests.try_recv().is_err());
        eprintln!("[guide-people-search] explicit query, hidden controls ignored, exact profile instead of chat, late reply cannot reopen picker");
        queue(&controller, Action::OpenInbox);
        controller.advance_guide(&ui, &wire, true);
        let inbox_request = next_request();
        assert_eq!(inbox_request["method"], inbox::READ);
        assert_eq!(inbox_request["args"], json!([]));
        inbox_answer(&mut controller, &inbox_request, false, Value::Null);
        assert!(controller.guide.as_ref().unwrap().panel.inbox.retry);
        queue(&controller, Action::RetryInbox);
        controller.advance_guide(&ui, &wire, true);
        let retry_inbox = next_request();
        assert_eq!(retry_inbox["method"], inbox::READ);
        let rows = json!([
            {"id":"outside-friends","type":"OneToOne","participants":["789"],"gamertag":"Inert outside friend list","unread":true,"lastMessage":{"hidden":true,"text":"DO NOT DISPLAY"}},
            {"id":"group","type":"Group","participants":["123","789"],"gamertag":"Group"},
            {"id":"duplicate-a","type":"OneToOne","participants":["555"],"gamertag":"First duplicate"},
            {"id":"duplicate-b","type":"OneToOne","participants":["555"],"gamertag":"Second duplicate"}
        ]);
        inbox_answer(&mut controller, &retry_inbox, true, rows.clone());
        let inbox_rows = &controller.guide.as_ref().unwrap().panel.inbox.rows;
        assert_eq!(inbox_rows.len(), 4);
        let inbox_token = inbox_rows[0].token;
        assert!(inbox_token > 0 && inbox_token != token);
        assert!(inbox_rows[0].unread);
        assert!(!inbox_rows[0].preview.contains("DO NOT DISPLAY"));
        assert!(inbox_rows[1..].iter().all(|row| row.token == 0));
        queue(&controller, Action::OpenInboxChat(0));
        queue(&controller, Action::OpenInboxChat(token));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::OpenInboxChat(inbox_token));
        controller.advance_guide(&ui, &wire, true);
        let conversation = next_request();
        assert_eq!(conversation["method"], CONVERSATION);
        assert_eq!(conversation["args"], json!(["789"]));
        assert!(controller
            .guide
            .as_ref()
            .unwrap()
            .online_friend(inbox_token)
            .is_none());
        inbox_answer(
            &mut controller,
            &conversation,
            true,
            json!([{"text":"Outside-friends message","timestamp":"2026-11-24T10:00:00Z","mine":false}]),
        );
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .chat
                .as_ref()
                .unwrap()
                .messages[0]
                .text,
            "Outside-friends message"
        );
        queue(
            &controller,
            Action::Send(token, "Hidden friend must not receive this".into()),
        );
        queue(&controller, Action::Send(inbox_token, "Inert reply".into()));
        controller.advance_guide(&ui, &wire, true);
        let reply = next_request();
        assert_eq!(reply["method"], SEND);
        assert_eq!(reply["args"], json!(["inert", "789", "Inert reply"]));
        assert!(requests.try_recv().is_err());
        inbox_answer(&mut controller, &reply, true, json!({"id":"sent-inert"}));
        queue(&controller, Action::CloseChat);
        controller.advance_guide(&ui, &wire, true);
        assert!(controller.guide.as_ref().unwrap().panel.inbox.open);
        queue(&controller, Action::NewChat);
        controller.advance_guide(&ui, &wire, true);
        let picker = &controller.guide.as_ref().unwrap().panel.recipient;
        let picker_id = picker.visit;
        let old_friend = picker.people[0].token;
        queue(&controller, Action::EditRecipient(picker_id, "Al".into()));
        queue(&controller, Action::ChooseRecipient(picker_id, old_friend));
        queue(&controller, Action::SearchRecipient(picker_id, "A".into()));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(
            &controller,
            Action::SearchRecipient(picker_id, "  Alpha  ".into()),
        );
        controller.advance_guide(&ui, &wire, true);
        let alpha = next_request();
        assert_eq!(alpha["method"], recipient::SEARCH);
        assert_eq!(alpha["args"], json!(["search", "Alpha"]));
        queue(&controller, Action::EditRecipient(picker_id, "Beta".into()));
        controller.advance_guide(&ui, &wire, true);
        inbox_answer(
            &mut controller,
            &alpha,
            true,
            json!({"items":[{"xuid":"912","gamertag":"Expired result"}]}),
        );
        assert!(controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .recipient
            .people
            .is_empty());
        queue(
            &controller,
            Action::SearchRecipient(picker_id, "Beta".into()),
        );
        controller.advance_guide(&ui, &wire, true);
        let beta = next_request();
        assert_eq!(beta["args"], json!(["search", "Beta"]));
        inbox_answer(
            &mut controller,
            &beta,
            true,
            json!({"items":[{"xuid":"987","gamertag":"Beta player"}],"truncated":false}),
        );
        let beta_token = controller.guide.as_ref().unwrap().panel.recipient.people[0].token;
        queue(&controller, Action::ChooseRecipient(picker_id, beta_token));
        controller.advance_guide(&ui, &wire, true);
        let beta_chat = next_request();
        assert_eq!(beta_chat["method"], CONVERSATION);
        assert_eq!(beta_chat["args"], json!(["987"]));
        assert!(
            requests.try_recv().is_err(),
            "Selecting a search result must not send a message"
        );
        inbox_answer(&mut controller, &beta_chat, true, json!([]));
        queue(&controller, Action::CloseChat);
        queue(&controller, Action::NewChat);
        controller.advance_guide(&ui, &wire, true);
        let picker = &controller.guide.as_ref().unwrap().panel.recipient;
        let new_visit = picker.visit;
        let friend = picker.people[0].token;
        assert_ne!(new_visit, picker_id);
        queue(&controller, Action::ChooseRecipient(picker_id, beta_token));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::ChooseRecipient(new_visit, friend));
        controller.advance_guide(&ui, &wire, true);
        let friend_chat = next_request();
        assert_eq!(friend_chat["method"], CONVERSATION);
        assert_eq!(friend_chat["args"], json!(["123"]));
        inbox_answer(&mut controller, &friend_chat, true, json!([]));
        queue(&controller, Action::CloseChat);
        queue(&controller, Action::NewChat);
        controller.advance_guide(&ui, &wire, true);
        let cancel_visit = controller.guide.as_ref().unwrap().panel.recipient.visit;
        queue(&controller, Action::CancelNewChat(cancel_visit));
        controller.advance_guide(&ui, &wire, true);
        assert_eq!(controller.guide.as_ref().unwrap().panel.recipient.visit, 0);
        assert!(controller.guide.as_ref().unwrap().panel.inbox.open);
        assert!(requests.try_recv().is_err());
        eprintln!("[guide-new-chat] explicit bounded search, edited/stale results rejected, remote and friend conversations only read, cancel restores inbox");
        queue(&controller, Action::ShowFriends);
        controller.advance_guide(&ui, &wire, true);
        assert!(!controller.guide.as_ref().unwrap().panel.inbox.open);
        queue(&controller, Action::OpenInbox);
        controller.advance_guide(&ui, &wire, true);
        let late = next_request();
        queue(&controller, Action::OpenInboxChat(inbox_token));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::ShowFriends);
        controller.advance_guide(&ui, &wire, true);
        inbox_answer(&mut controller, &late, true, rows);
        assert!(controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .inbox
            .rows
            .is_empty());
        eprintln!("[guide-inbox] exact main-window read/retry, hidden preview, disabled group/duplicate, exact nonfriend chat+send, stale row/reply rejected");
        queue(&controller, Action::OpenChat(token + 1));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::OpenChat(token));
        controller.advance_guide(&ui, &wire, true);
        let read = next_request();
        assert_eq!(read["method"], CONVERSATION);
        assert_eq!(read["args"], json!(["123"]));
        let read_id = read["id"].as_str().unwrap();
        wire.complete_request(read_id);
        controller.response(&ui, &wire, read_id, true, &json!([
            {"text":"Hello from the fixture", "timestamp":"2026-11-24T10:00:00Z","mine":false,"hidden":false}
        ]), None);
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .chat
                .as_ref()
                .unwrap()
                .messages[0]
                .text,
            "Hello from the fixture"
        );
        let answer_profile = |ctrl: &mut Controller, request: &Value, ok: bool, value: Value| {
            let id = request["id"].as_str().unwrap();
            wire.complete_request(id);
            ctrl.response(&ui, &wire, id, ok, &value, None);
        };
        queue(&controller, Action::OpenProfile(token + 1));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::OpenProfile(token));
        queue(
            &controller,
            Action::Send(token, "Hidden chat must not send".into()),
        );
        controller.advance_guide(&ui, &wire, true);
        let first = next_request();
        assert_eq!(first["method"], profile::PEOPLE);
        assert_eq!(first["window"], "main");
        assert_eq!(first["args"], json!(["profile", "123"]));
        assert!(requests.try_recv().is_err());
        answer_profile(
            &mut controller,
            &first,
            true,
            json!({"xuid":"456","gamertag":"Foreign player"}),
        );
        assert!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .profile
                .as_ref()
                .unwrap()
                .retry
        );
        queue(&controller, Action::RetryProfile);
        controller.advance_guide(&ui, &wire, true);
        let retry = next_request();
        assert_eq!(retry["args"], first["args"]);
        answer_profile(
            &mut controller,
            &retry,
            true,
            json!({"xuid":"123","gamertag":"Confirmed friend","gamerscore":"125","bio":"Inert bio"}),
        );
        controller.advance_guide(&ui, &wire, true);
        let history = next_request();
        assert_eq!(history["args"], json!(["games", "123"]));
        answer_profile(
            &mut controller,
            &history,
            true,
            json!({"items":[{"name":"Fixture game","currentGamerscore":5,"totalGamerscore":25}]}),
        );
        let card = controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .profile
            .as_ref()
            .unwrap();
        assert_eq!(card.person.name, "Confirmed friend");
        assert_eq!(card.score, "125 Gamerscore");
        assert_eq!(card.about, "Inert bio");
        assert_eq!(card.history, ["Fixture game · 5/25 G"]);
        use crate::social_relationship as relation_api;
        controller
            .implemented
            .extend([relation_api::READ, relation_api::CHANGE].map(str::to_owned));
        controller.advance_guide(&ui, &wire, true);
        let relationship_read = next_request();
        assert_eq!(relationship_read["method"], relation_api::READ);
        assert_eq!(relationship_read["args"], json!(["123"]));
        let state = |favorite| json!({"xuid":"123","favorite":favorite,"isFriend":true,"blocked":false,"requestState":"none","isFollowing":false,"isFollower":false});
        answer_profile(&mut controller, &relationship_read, true, state(false));
        let key = |ctrl: &Controller, label: &str| {
            ctrl.guide
                .as_ref()
                .unwrap()
                .panel
                .profile
                .as_ref()
                .unwrap()
                .relationship
                .choices
                .iter()
                .find(|row| row.label == label)
                .unwrap()
                .token
        };
        let remove = key(&controller, "Remove friend");
        queue(&controller, Action::ConfirmRelationship(remove, true));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::Relationship(remove));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let confirm = controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .profile
            .as_ref()
            .unwrap()
            .relationship
            .confirm_token;
        assert_ne!(confirm, remove);
        queue(&controller, Action::ConfirmRelationship(confirm + 1, true));
        queue(&controller, Action::ConfirmRelationship(confirm, false));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::ConfirmRelationship(confirm, true));
        queue(&controller, Action::Relationship(remove));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let favorite = key(&controller, "Add to favourites");
        queue(&controller, Action::Relationship(favorite));
        queue(&controller, Action::Relationship(favorite));
        controller.advance_guide(&ui, &wire, true);
        let mark = next_request();
        assert_eq!(mark["method"], relation_api::CHANGE);
        assert_eq!(mark["window"], "main");
        assert_eq!(mark["args"], json!(["inert", "123", "favorite"]));
        assert!(requests.try_recv().is_err());
        answer_profile(
            &mut controller,
            &mark,
            true,
            json!({"success":true,"xuid":"999"}),
        );
        queue(&controller, Action::Relationship(favorite));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let pane = &controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .profile
            .as_ref()
            .unwrap()
            .relationship;
        assert!(pane.choices.is_empty());
        assert!(pane.status.contains("Refresh before"));
        let refresh = pane.refresh_token;
        queue(&controller, Action::RefreshRelationship(refresh));
        controller.advance_guide(&ui, &wire, true);
        let read = next_request();
        assert_eq!(read["method"], relation_api::READ);
        answer_profile(&mut controller, &read, true, state(true));
        let unmark = key(&controller, "Remove from favourites");
        queue(&controller, Action::Relationship(unmark));
        controller.advance_guide(&ui, &wire, true);
        let verified = next_request();
        assert_eq!(verified["args"], json!(["inert", "123", "unfavorite"]));
        answer_profile(
            &mut controller,
            &verified,
            true,
            json!({"success":true,"xuid":"123"}),
        );
        let fresh = next_request();
        assert_eq!(fresh["method"], relation_api::READ);
        assert_eq!(fresh["args"], json!(["123"]));
        answer_profile(&mut controller, &fresh, true, state(false));
        eprintln!("[guide-relationship] allowlisted choices, distinct confirmation, Cancel+stale rejection, exact account/peer writes, ambiguous no replay, confirmed readback");
        queue(&controller, Action::CloseProfile);
        controller.advance_guide(&ui, &wire, true);
        let new_roster = next_request();
        assert_eq!(new_roster["method"], FRIENDS);
        answer_profile(
            &mut controller,
            &new_roster,
            true,
            json!([{"gamertag":"Inert friend","presence":"Online","online":true,"xuid":"123"}]),
        );
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .chat
                .as_ref()
                .unwrap()
                .messages[0]
                .text,
            "Hello from the fixture"
        );
        queue(
            &controller,
            Action::OpenProfile(crate::native_overlay::OWN_PROFILE),
        );
        controller.advance_guide(&ui, &wire, true);
        let own = next_request();
        assert_eq!(own["args"], json!(["profile", "me"]));
        queue(&controller, Action::CloseProfile);
        controller.advance_guide(&ui, &wire, true);
        answer_profile(
            &mut controller,
            &own,
            true,
            json!({"xuid":"41","gamertag":"Closed profile","isSelf":true}),
        );
        assert!(controller.guide.as_ref().unwrap().panel.profile.is_none());
        assert!(requests.try_recv().is_err());
        eprintln!("[guide-profile] exact friend and own reads, mismatched reply retry, history, hidden chat protected, old reply ignored after Back");
        queue(&controller, Action::Send(token + 1, "Wrong peer".into()));
        queue(&controller, Action::Send(token, "x".repeat(257)));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::Send(token, "Fixture message".into()));
        queue(&controller, Action::Send(token, "Duplicate".into()));
        controller.advance_guide(&ui, &wire, true);
        let sent = next_request();
        assert_eq!(sent["method"], SEND);
        assert_eq!(sent["args"], json!(["inert", "123", "Fixture message"]));
        assert!(requests.try_recv().is_err());
        let sent_id = sent["id"].as_str().unwrap();
        controller.guide_reply(SEND_REPLY, "wrong-send-reply", true, &json!({"id":"wrong"}));
        assert!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .chat
                .as_ref()
                .unwrap()
                .sending
        );
        wire.complete_request(sent_id);
        controller.response(&ui, &wire, sent_id, false, &Value::Null, None);
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .chat
                .as_ref()
                .unwrap()
                .sent,
            0
        );
        queue(&controller, Action::Send(token, "Fixture message".into()));
        controller.advance_guide(&ui, &wire, true);
        let retry = next_request();
        assert_eq!(retry["args"], sent["args"]);
        let retry_id = retry["id"].as_str().unwrap();
        wire.complete_request(retry_id);
        controller.response(
            &ui,
            &wire,
            retry_id,
            true,
            &json!({"id":"fixture-confirmation"}),
            None,
        );
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .chat
                .as_ref()
                .unwrap()
                .sent,
            1
        );
        queue(&controller, Action::Invite(token));
        // Consume the refresh after message confirmation; unavailable invitations
        // must never emit an invite request regardless of a stale worker click.
        controller.advance_guide(&ui, &wire, true);
        let refresh = next_request();
        assert_eq!(refresh["method"], CONVERSATION);
        assert!(requests.try_recv().is_err());
        snapshot["gameOperation"]["inviteState"] = "ready".into();
        controller.apply_snapshot(&ui, &snapshot);
        queue(&controller, Action::Invite(token + 1));
        queue(&controller, Action::Invite(token));
        queue(&controller, Action::Invite(token));
        controller.advance_guide(&ui, &wire, true);
        let invite = next_request();
        assert_eq!(invite["method"], INVITE);
        assert_eq!(invite["args"], json!(["nexus-runner-test", "inert", "123"]));
        assert!(requests.try_recv().is_err());
        assert!(!controller.guide.as_ref().unwrap().panel.invite_enabled);
        controller.guide_reply(
            INVITE_REPLY,
            "wrong-invite-reply",
            true,
            &json!({"outcome":"sent"}),
        );
        assert!(controller.guide.as_ref().unwrap().invite_request.is_some());
        let invite_id = invite["id"].as_str().unwrap();
        wire.complete_request(invite_id);
        controller.response(
            &ui,
            &wire,
            invite_id,
            true,
            &json!({"outcome":"not-joinable"}),
            None,
        );
        assert!(controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .invite_reason
            .contains("Xbox did not confirm the invite"));
        const OUT: &str = "12345678-1234-1234-1234-123456789010";
        const CANCELLED: &str = "12345678-1234-1234-1234-123456789011";
        snapshot["gameOperation"]["invitePickerRequests"] =
            json!([{"id":OUT,"phase":"choosing"},{"id":CANCELLED,"phase":"choosing"}]);
        controller.apply_snapshot(&ui, &snapshot);
        assert!(
            !controller.advance_runtime_invite_picker(&ui, &wire),
            "an open Guide owns the reveal; no desktop focus change"
        );
        assert!(!controller.social_open);
        let req = next_request();
        assert_eq!(req["method"], FRIENDS);
        let id = req["id"].as_str().unwrap();
        wire.complete_request(id);
        controller.response(
            &ui,
            &wire,
            id,
            true,
            &json!([{"xuid":"77","gamertag":"Fixture picker friend"}]),
            None,
        );
        controller.advance_guide(&ui, &wire, true);
        let panel = &controller.guide.as_ref().unwrap().panel;
        assert_eq!(panel.outgoing.len(), 2);
        assert_eq!(panel.recipients.last().unwrap(), "Fixture picker friend");
        let first = panel.outgoing[0].token;
        assert_ne!(first, panel.outgoing[1].token);
        queue(&controller, Action::StageOutgoing(first, "Foreign".into()));
        queue(&controller, Action::SubmitOutgoing(first, true));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(
            &controller,
            Action::GamePick(OUT.into(), 0),
        );
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        assert_eq!(
            controller.runtime_picker_rows(&controller.recipient_options())[0].recipient,
            "Fixture picker friend"
        );
        queue(&controller, Action::GamePick(OUT.into(), -2));
        queue(&controller, Action::GamePick(CANCELLED.into(), -1));
        controller.advance_guide(&ui, &wire, true);
        let req = next_request();
        assert_eq!(req["method"], crate::core_game_invite::CHOOSE);
        assert_eq!(req["window"], "main");
        assert_eq!(
            req["args"],
            json!(["nexus-runner-test", "inert", OUT, "77"])
        );
        assert!(requests.try_recv().is_err());
        let id = req["id"].as_str().unwrap();
        wire.complete_request(id);
        controller.response(&ui, &wire, id, true, &json!({"phase":"sending"}), None);
        controller.advance_guide(&ui, &wire, true);
        assert!(!controller.guide.as_ref().unwrap().panel.outgoing[0].choosing);
        queue(&controller, Action::GamePick(CANCELLED.into(), -1));
        controller.advance_guide(&ui, &wire, true);
        let req = next_request();
        assert_eq!(req["method"], crate::core_game_invite::CANCEL);
        assert_eq!(
            req["args"],
            json!(["nexus-runner-test", "inert", CANCELLED])
        );
        let id = req["id"].as_str().unwrap();
        wire.complete_request(id);
        controller.response(&ui, &wire, id, true, &json!({"phase":"cancelled"}), None);
        snapshot["gameOperation"]["invitePickerRequests"][0]["phase"] = "sent".into();
        snapshot["gameOperation"]["invitePickerRequests"][1]["phase"] = "cancelled".into();
        controller.apply_snapshot(&ui, &snapshot);
        controller.advance_guide(&ui, &wire, true);
        assert!(controller.guide.as_ref().unwrap().panel.outgoing[0]
            .phase
            .to_lowercase()
            .contains("sent"));
        queue(&controller, Action::SubmitOutgoing(first, false));
        eprintln!("[guide-outgoing] no-desktop-takeover=true staged-locally=true exact-choose-and-cancel=true shared-pending=true runtime-sent=true");
        const OFFER: &str = "12345678-1234-1234-1234-123456789abc";
        const OTHER: &str = "12345678-1234-1234-1234-123456789abd";
        let expiry = chrono::Utc::now().timestamp_millis() + 60_000;
        snapshot["gameOperation"]["incomingInvites"] = json!([
            {"id":OFFER,"sender":"Fixture sender","expires":expiry},
            {"id":OTHER,"sender":"Second sender","expires":expiry}
        ]);
        controller.apply_snapshot(&ui, &snapshot);
        controller.advance_guide(&ui, &wire, true);
        let rows = &controller.guide.as_ref().unwrap().panel.incoming;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].title, "Fixture title");
        assert!(rows[0].detail.contains("Fixture sender"));
        let accept = rows[0].token;
        let other = rows[1].token;
        queue(&controller, Action::CloseChat);
        queue(&controller, Action::OpenInbox);
        queue(&controller, Action::AcceptIncoming(accept));
        queue(
            &controller,
            Action::OpenProfile(crate::native_overlay::OWN_PROFILE),
        );
        controller.advance_guide(&ui, &wire, true);
        let inbox_only = next_request();
        assert_eq!(inbox_only["method"], inbox::READ);
        assert!(
            requests.try_recv().is_err(),
            "Hidden People controls may not queue an invite or profile read"
        );
        queue(&controller, Action::ShowFriends);
        controller.advance_guide(&ui, &wire, true);
        inbox_answer(&mut controller, &inbox_only, true, json!([]));
        queue(&controller, Action::AcceptIncoming(accept - 1));
        queue(&controller, Action::AcceptIncoming(accept));
        queue(&controller, Action::AcceptIncoming(other));
        controller.advance_guide(&ui, &wire, true);
        let accepted = next_request();
        assert_eq!(accepted["window"], "main");
        assert_eq!(accepted["method"], crate::core_game_invite::ACCEPT);
        assert_eq!(
            accepted["args"],
            json!(["nexus-runner-test", "inert", OFFER])
        );
        assert!(
            requests.try_recv().is_err(),
            "one pending accept across both surfaces"
        );
        assert!(controller.incoming_invite_rows().iter().all(|r| !r.enabled));
        let request = accepted["id"].as_str().unwrap();
        wire.complete_request(request);
        controller.response(&ui, &wire, request, false, &Value::Null, Some(&json!({"code":"GAME_INVITE_UNAVAILABLE","message":"The game is not ready to accept an invitation."})));
        controller.advance_guide(&ui, &wire, true);
        assert!(!controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .incoming_failure
            .is_empty());
        controller.queue_incoming_invite(&ui, &wire, OFFER, "nexus-runner-test");
        let accepted = next_request();
        queue(&controller, Action::AcceptIncoming(other));
        controller.advance_guide(&ui, &wire, true);
        assert!(
            requests.try_recv().is_err(),
            "main-window request also blocks Guide"
        );
        let request = accepted["id"].as_str().unwrap();
        wire.complete_request(request);
        controller.response(&ui, &wire, request, true, &json!({"queued":true}), None);
        controller.advance_guide(&ui, &wire, true);
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .incoming
                .iter()
                .map(|row| row.token)
                .collect::<Vec<_>>(),
            [other]
        );
        queue(&controller, Action::OpenProfile(token));
        controller.advance_guide(&ui, &wire, true);
        let inspected = next_request();
        assert_eq!(inspected["args"], json!(["profile", "123"]));
        answer_profile(
            &mut controller,
            &inspected,
            true,
            json!({"xuid":"123","gamertag":"Inert friend","isSelf":false}),
        );
        controller.advance_guide(&ui, &wire, true);
        let history = next_request();
        assert_eq!(history["args"], json!(["games", "123"]));
        let read = next_request();
        assert_eq!(read["method"], relation_api::READ);
        answer_profile(&mut controller, &history, true, json!({"items":[]}));
        answer_profile(&mut controller, &read, true, state(false));
        let block = key(&controller, "Block player");
        queue(&controller, Action::Relationship(block));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let confirm = controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .profile
            .as_ref()
            .unwrap()
            .relationship
            .confirm_token;
        queue(&controller, Action::ConfirmRelationship(confirm, true));
        controller.advance_guide(&ui, &wire, true);
        let blocked = next_request();
        assert_eq!(blocked["method"], relation_api::CHANGE);
        assert_eq!(blocked["args"], json!(["inert", "123", "block"]));
        assert!(controller.guide_blocks_peer("123"));
        queue(&controller, Action::AcceptIncoming(other));
        queue(&controller, Action::Invite(token));
        queue(
            &controller,
            Action::Send(token, "Queued before shutdown".into()),
        );
        snapshot["gameOperation"]["status"] = "finalizing".into();
        controller.apply_snapshot(&ui, &snapshot);
        assert!(
            !controller.guide_open(),
            "A terminal snapshot must stop the overlay immediately"
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while controller.guide.is_some() {
            assert!(
                Instant::now() < deadline,
                "Overlay worker must settle after game exit"
            );
            controller.advance_guide(&ui, &wire, true);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            requests.try_recv().is_err(),
            "Closed overlay may not poll Social"
        );
        assert!(!controller.guide_enabled());
        answer_profile(
            &mut controller,
            &blocked,
            true,
            json!({"success":true,"xuid":"123"}),
        );
        assert!(
            requests.try_recv().is_err(),
            "Late relationship response must not reopen Guide or read a previous peer"
        );
        eprintln!("[guide-relationship-close] exact confirmed block command and late write reply ignored after exit");
        eprintln!("[guide-owned-layer] incoming=true exact-main-frame=true shared-pending=true failure-visible=true accepted-row-removed=true exit-revokes=true");
    }
}
