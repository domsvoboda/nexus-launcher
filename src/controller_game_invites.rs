//! Main Social UI for incoming invitations. Only opaque IDs reach IPC.
use super::*;
use crate::core_game_invite::{valid_id, ACCEPT};
use std::collections::VecDeque;

const MAX_ROWS: usize = 32;
const MAX_IDS_PER_LAUNCH: usize = 128;
const MAX_SHOWN_NOTICES: usize = 256;
const FIRST_FOCUS: i32 = 14400;
const FAILURE: &str = "ui.the_invitation_could_not_be_processed_check_that_0e251ae";
pub(super) const CHAT_INBOX: &str = "chat-game-invite-inbox";

#[derive(Default)]
pub(super) struct ChatMailbox {
    account: Option<(String, String)>,
    request: Option<String>,
    next: Option<std::time::Instant>,
    rows: Option<Json>,
}

fn chat_account(snapshot: &Json) -> Option<(String, String)> {
    let auth = snapshot.child("auth")?;
    if auth.flag("stored") != Some(true) || auth.flag("running") == Some(true) { return None; }
    let valid = |s: &&str| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control);
    let store = auth.text("username").filter(valid)?;
    let player = Some(auth.text("player").unwrap_or(store)).filter(valid)?;
    Some((store.to_owned(), player.to_owned()))
}

pub(super) fn join_label(lang: &crate::i18n::Lang) -> String {
    lang.t("native.join_fd30fe681b")
}

#[derive(PartialEq, Eq)]
pub(super) struct Owner {
    pub(super) operation: String,
    store: String,
    pub(super) player: String,
}

pub(super) fn owner(snapshot: &Json) -> Option<Owner> {
    let op = snapshot.child("gameOperation")?;
    let auth = snapshot.child("auth")?;
    if op.text("kind") != Some("launch")
        || op.text("status") != Some("running")
        || op.flag("offline") != Some(false)
        || auth.flag("stored") != Some(true)
        || auth.flag("running") == Some(true)
    {
        return None;
    }
    let store = auth.text("username").filter(|name| !name.is_empty())?;
    // As in Core: an absent dedicated role uses the signed-in Store account.
    // A present, invalid role is not permission to fall back to another user.
    let player = auth.text("player").unwrap_or(store);
    if player.is_empty() || player.len() > 512 || player.chars().any(char::is_control) {
        return None;
    }
    Some(Owner {
        operation: op.text("id").filter(|id| !id.is_empty())?.to_owned(),
        store: store.to_owned(),
        player: player.to_owned(),
    })
}

fn invite_rows(snapshot: &Json) -> impl Iterator<Item = (&str, &str, i64, Option<&str>)> {
    let now = chrono::Utc::now().timestamp_millis() as f64;
    snapshot
        .child("gameOperation")
        .into_iter()
        .flat_map(|op| op.items("incomingInvites"))
        .take(MAX_ROWS)
        .filter_map(move |row| {
            let id = row.text("id").filter(|id| valid_id(id))?;
            let expires = row
                .number("expires")
                .filter(|value| value.is_finite() && value.fract() == 0.0)?;
            if expires <= now {
                return None;
            }
            let sender = row
                .text("sender")
                .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))?;
            let notice_key = row.text("noticeId")
                .filter(|key| key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()));
            Some((id, sender, expires as i64, notice_key))
        })
}

fn choices(snapshot: &Json) -> impl Iterator<Item = (&str, &str)> {
    invite_rows(snapshot).map(|(id, sender, _, _)| (id, sender))
}

pub(super) fn game_title(snapshot: &Json) -> Option<&str> {
    let id = snapshot.child("gameOperation")?.text("gameId")?;
    snapshot
        .items("games")
        .iter()
        .find(|game| game.text("id") == Some(id))?
        .text("title")
        .filter(|title| {
            !title.trim().is_empty() && title.len() <= 1024 && !title.chars().any(char::is_control)
        })
}

struct Slot {
    id: String,
    queued: bool,
    notice_key: String,
    notice_until: i64,
    // None: not attempted. Some(None): desktop fallback unavailable or used.
    notice: Option<Option<u64>>,
}

pub(super) struct InviteNoticeReceipt {
    key: String,
    until: i64,
}

#[derive(Default)]
pub(super) struct IncomingInvites {
    owner: Option<Owner>,
    // Keep button identity stable when another invite disappears above it.
    slots: Vec<Slot>,
    shown: VecDeque<(String, i64)>,
    pending: Option<(String, String)>,
    failed: bool,
}

impl IncomingInvites {
    pub(super) fn sync(&mut self, snapshot: &Json) {
        let next = owner(snapshot);
        if next != self.owner {
            *self = Self {
                owner: next,
                shown: std::mem::take(&mut self.shown),
                ..Self::default()
            };
        }
        let now = chrono::Utc::now().timestamp_millis();
        self.shown.retain(|(_, until)| *until > now);
        let Some(owner) = self.owner.as_ref() else { return };
        for (id, _, expires, notice_key) in invite_rows(snapshot) {
            if self.slots.len() < MAX_IDS_PER_LAUNCH && !self.slots.iter().any(|slot| slot.id == id)
            {
                self.slots.push(Slot {
                    id: id.into(),
                    queued: false,
                    notice_key: notice_key.map(str::to_owned).unwrap_or_else(|| {
                        // Older companions only have a launch-scoped row ID.
                        format!("{}\0{}\0{}\0{id}", owner.operation, owner.store, owner.player)
                    }),
                    notice_until: expires.saturating_add(999 - expires % 1000),
                    notice: None,
                });
            }
        }
    }

    fn notice_pending(&self, slot: &Slot) -> bool {
        !slot.queued && slot.notice.is_none() && !self.shown.iter().any(|(key, _)| *key == slot.notice_key)
    }

    fn remember_notice(&mut self, receipt: InviteNoticeReceipt) {
        if self.shown.iter().any(|(key, _)| *key == receipt.key) { return; }
        if self.shown.len() == MAX_SHOWN_NOTICES { self.shown.pop_front(); }
        self.shown.push_back((receipt.key, receipt.until));
    }
}

impl Controller {
    fn incoming_owner(&self) -> Option<&Owner> {
        if !self.companion_note.is_empty() || !self.implemented(ACCEPT) {
            return None;
        }
        self.game_invites.owner.as_ref()
    }

    pub(crate) fn game_notice_invites(&self) -> Vec<(String, String)> {
        if self.incoming_owner().is_none() {
            return Vec::new();
        }
        choices(&self.snapshot)
            .filter(|(id, _)| self.game_invites.slots.iter().any(|slot| slot.id == *id && self.game_invites.notice_pending(slot)))
            .map(|(id, sender)| (id.into(), sender.into()))
            .collect()
    }

    pub(super) fn game_invite_notice_receipt(&self, id: &str) -> Option<InviteNoticeReceipt> {
        self.game_invites.slots.iter().find(|slot| slot.id == id).map(|slot| InviteNoticeReceipt {
            key: slot.notice_key.clone(),
            until: slot.notice_until,
        })
    }

    pub(super) fn remember_game_invite_notice(&mut self, receipt: InviteNoticeReceipt) {
        self.game_invites.remember_notice(receipt);
    }

    pub(super) fn game_invite_sender_peer(&self, invitation: &str) -> Option<&str> {
        self.snapshot.child("gameOperation")?.items("incomingInvites").iter().take(MAX_ROWS)
            .find(|row| row.text("id") == Some(invitation))?.text("senderXuid")
            .filter(|peer| crate::core_social::xuid(peer))
    }

    fn invite_matches_chat(&self, invitation: &str, peer: &str) -> bool {
        !peer.is_empty() && self.game_invite_sender_peer(invitation) == Some(peer)
    }

    pub(super) fn incoming_invite_rows(&self) -> Vec<crate::generated::RuntimeInviteRow> {
        self.invite_rows_for(None)
    }

    pub(super) fn invite_rows_for(&self, peer: Option<&str>) -> Vec<crate::generated::RuntimeInviteRow> {
        let mut rows = Vec::new();
        if self.incoming_owner().is_none() {
            return rows;
        }
        let title = game_title(&self.snapshot)
            .map(str::to_owned)
            .unwrap_or_else(|| self.lang.t("ui.game_invitations_f9a1a45"));
        for (id, sender) in choices(&self.snapshot) {
            if peer.is_some_and(|peer| !self.invite_matches_chat(id, peer)) { continue; }
            let Some(slot) = self
                .game_invites
                .slots
                .iter()
                .position(|slot| !slot.queued && slot.id == id)
            else {
                continue;
            };
            let focus_id = FIRST_FOCUS + slot as i32;
            if rows
                .iter()
                .any(|row: &crate::generated::RuntimeInviteRow| row.focus_id == focus_id)
            {
                continue;
            }
            rows.push(crate::generated::RuntimeInviteRow {
                id: id.into(),
                title: title.clone().into(),
                detail: self
                    .lang
                    .t_values("friends.invitation_from", &[("name", sender)])
                    .into(),
                focus_id,
                enabled: self.game_invites.pending.is_none(),
            });
        }
        rows
    }

    pub(super) fn incoming_invite_failure(&self) -> String {
        if self.incoming_owner().is_some() && self.game_invites.failed {
            self.lang.t(FAILURE)
        } else {
            String::new()
        }
    }

    pub(super) fn sync_chat_invite_mailbox(&mut self) {
        let account = chat_account(&self.snapshot);
        if self.chat_invite_mailbox.account != account {
            self.chat_invite_mailbox = ChatMailbox { account, ..ChatMailbox::default() };
        }
    }

    pub(super) fn advance_chat_invite_mailbox(&mut self, ui: &App, wire: &Wire) {
        self.sync_chat_invite_mailbox();
        let now = std::time::Instant::now();
        let method = crate::core_social::GAME_INBOX_PREVIEW;
        if !self.social_open || self.social.tab != "chats" || self.social.selected.is_none()
            || self.chat_invite_mailbox.account.is_none() || self.chat_invite_mailbox.request.is_some()
            || self.chat_invite_mailbox.next.is_some_and(|next| next > now) || !self.implemented(method) {
            return;
        }
        let interval = if let Ok(request) = self.send(ui, wire, method, Vec::new(), CHAT_INBOX) {
            self.chat_invite_mailbox.request = Some(request);
            30
        } else { 1 };
        self.chat_invite_mailbox.next = Some(now + std::time::Duration::from_secs(interval));
    }

    pub(super) fn chat_invite_mailbox_reply(&mut self, ui: &App, id: &str, ok: bool, value: &Value) {
        self.sync_chat_invite_mailbox();
        if self.chat_invite_mailbox.request.as_deref() != Some(id) { return; }
        self.chat_invite_mailbox.request = None;
        if ok && value.as_array().is_some_and(|rows| rows.len() <= MAX_ROWS) {
            self.chat_invite_mailbox.rows = Some(Json::from_value(value));
        }
        self.paint(ui);
    }

    fn chat_invite_rows(&self, peer: &str) -> Vec<crate::generated::RuntimeInviteRow> {
        let mut rows = self.invite_rows_for(Some(peer));
        let active = self.snapshot.child("gameOperation")
            .filter(|op| op.text("status") == Some("running"))
            .and_then(|op| op.text("inviteInboxTitle"));
        let now = chrono::Utc::now().timestamp_millis() as f64;
        if self.chat_invite_mailbox.account.is_none() || self.chat_invite_mailbox.account != chat_account(&self.snapshot) {
            return rows;
        }
        for row in self.chat_invite_mailbox.rows.as_ref().into_iter().flat_map(|v| v.items("")) {
            if row.text("senderXuid") != Some(peer) || row.text("titleId") == active
                || row.number("expires").is_none_or(|expires| expires <= now) {
                continue;
            }
            let title = row.text("title").filter(|s| !s.is_empty());
            let Some(name) = row.text("sender") else { continue };
            rows.push(crate::generated::RuntimeInviteRow {
                title: title.map(str::to_owned).unwrap_or_else(|| self.lang.t("native.xbox_game_db4536e07e")).into(),
                detail: self.lang.t_values("friends.invitation_from", &[("name", name)]).into(),
                ..Default::default()
            });
        }
        rows
    }

    pub(crate) fn paint_incoming_invites(&self, ui: &App) {
        use crate::ui::models::sync_control_rows;
        let same = |a:&crate::generated::RuntimeInviteRow,b:&crate::generated::RuntimeInviteRow| a.id == b.id && a.enabled == b.enabled;
        let operation = self.incoming_owner().map_or("", |owner| owner.operation.as_str());
        let unchanged = ui.get_social_invite_operation().as_str() == operation;
        ui.set_social_incoming_invites(sync_control_rows(ui.get_social_incoming_invites(),self.incoming_invite_rows(),|a,b| unchanged && same(a,b)));
        let chat = self.social.selected.as_deref().filter(|_| self.social.tab == "chats")
            .map_or_else(Vec::new, |peer| self.chat_invite_rows(peer));
        ui.set_social_chat_invites(sync_control_rows(ui.get_social_chat_invites(),chat,|a,b| unchanged && same(a,b)));
        ui.set_social_chat_join_game_label(self.lang.t("native.join_game_795e1fb1d1").into());
        ui.set_social_chat_start_game_hint(self.lang.t("native.open_this_game_to_join_16c8ffcfa2").into());
        ui.set_social_invite_failure(self.incoming_invite_failure().into());
        ui.set_social_invite_operation(operation.into());
        ui.set_social_invite_title(self.lang.t("ui.game_invitations_f9a1a45").into());
        ui.set_social_invite_accept(join_label(&self.lang).into());
    }

    pub(super) fn accept_incoming_invite(
        &mut self,
        ui: &App,
        wire: &Wire,
        invitation: &str,
        operation: &str,
    ) {
        if !self.social_open
            || self.social.tab != "friends"
            || ui.get_social_in_detail()
            || !self.current_input_scope(ui).starts_with("social:")
        {
            return;
        }
        self.queue_incoming_invite(ui, wire, invitation, operation);
    }

    pub(super) fn accept_chat_invite(&mut self, ui: &App, wire: &Wire, invitation: &str, operation: &str) {
        if !self.social_open || self.social.tab != "chats" || !ui.get_social_in_detail()
            || !self.current_input_scope(ui).starts_with("social:")
            || !self.social.selected.as_deref().is_some_and(|peer| self.invite_matches_chat(invitation, peer)) {
            return;
        }
        self.queue_incoming_invite(ui, wire, invitation, operation);
    }

    pub(super) fn queue_incoming_invite(
        &mut self,
        ui: &App,
        wire: &Wire,
        invitation: &str,
        operation: &str,
    ) {
        if self.game_invites.pending.is_some() {
            return;
        }
        let Some(current) = self
            .incoming_owner()
            .filter(|owner| owner.operation == operation)
        else {
            return;
        };
        if !self
            .game_invites
            .slots
            .iter()
            .any(|slot| !slot.queued && slot.id == invitation)
            || !choices(&self.snapshot).any(|(id, _)| id == invitation)
        {
            return;
        }
        let args = vec![json!(operation), json!(current.player), json!(invitation)];
        self.game_invites.failed = false;
        match self.send(ui, wire, ACCEPT, args, "runtime-invite-accept") {
            Ok(id) => self.game_invites.pending = Some((id, invitation.into())),
            Err(_) => self.game_invites.failed = true,
        }
        self.paint(ui);
    }

    pub(crate) fn notify_incoming_invites(&mut self, mut send: impl FnMut(&str, &str) -> Option<u64>) {
        let Some(game) = game_title(&self.snapshot).map(str::to_owned) else { return };
        let heading = self.lang.t("native.game_invitation_00f505a");
        for (id, sender) in self.game_notice_invites() {
            if self.game_notices.owns_invite(&id) { continue; }
            let body = self.lang.t_values(
                "native._invited_you_to_open_friends_to_accept_8dc0050",
                &[("sender", &sender), ("game", &game)],
            );
            let desktop = send(&heading, &body);
            if let Some(slot) = self.game_invites.slots.iter_mut().find(|slot| slot.id == id) {
                // A failed fallback can be tried in a later launch, not on every tick.
                slot.notice = Some(desktop);
            }
            if let Some(receipt) = desktop.and_then(|_| self.game_invite_notice_receipt(&id)) {
                self.remember_game_invite_notice(receipt);
            }
        }
    }

    pub(crate) fn open_friends_for_invite(&mut self, ui: &App, wire: &Wire, notice: u64) -> bool {
        if self.incoming_owner().is_none() { return false; }
        let Some(slot) = self.game_invites.slots.iter_mut().find(|slot| slot.notice == Some(Some(notice))) else { return false };
        slot.notice = Some(None);
        if slot.queued || !choices(&self.snapshot).any(|(id, _)| id == slot.id) { return false; }
        self.show_invite_friends(ui, wire);
        true
    }

    pub(super) fn show_invite_friends(&mut self, ui: &App, wire: &Wire) {
        self.expanded_profile = false;
        self.notifications_open = false;
        self.search_open = false;
        self.social_open = true;
        self.social.tab = "friends".into();
        self.social.choosing_chat = false;
        self.social.selected = None;
        self.social.conversation = None;
        self.social.problem = None;
        self.social_refresh(ui, wire);
    }

    pub(super) fn incoming_invite_reply(
        &mut self,
        ui: &App,
        request: &str,
        ok: bool,
        result: &Value,
    ) {
        let state = &mut self.game_invites;
        if !state.pending.as_ref().is_some_and(|(id, _)| id == request) {
            return;
        }
        let (_, invitation) = state.pending.take().unwrap();
        if ok && result["queued"] == true {
            if let Some(slot) = state.slots.iter_mut().find(|slot| slot.id == invitation) {
                slot.queued = true;
            }
        } else {
            state.failed = true;
        }
        self.paint(ui);
    }
}
