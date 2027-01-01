//! Owned Wayland layer with an independent Slint context. The worker receives
//! only the current view model, never commands, credentials or a Core handle.
// Slint's generated code re-reads every in-property per expression, so the
// compiler's unused-variable lint cannot see uses inside the markup.
#![allow(unused_variables)]
use nix::poll::{poll, PollFd, PollFlags};
use nix::sys::memfd::{memfd_create, MemFdCreateFlag};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, VecModel};
use std::cell::Cell;
use std::collections::VecDeque;
use std::error::Error;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_pointer, wl_region, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use crate::guide_process::GuideProcess;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
#[path = "native_overlay_display.rs"]
mod display;
#[path = "native_overlay_keyboard.rs"]
mod keyboard;
#[path = "native_overlay_x11.rs"]
mod x11;
pub(crate) use display::{Capability as DisplayCapability, Probe as DisplayProbe};
pub(crate) fn x11_display_name() -> Option<String> {
    x11::display_name()
}
#[path = "native_overlay_notice.rs"]
mod notice;
#[path = "native_overlay_achievement_audio.rs"]
mod achievement_audio;
#[path = "native_overlay_notification_audio.rs"]
mod notification_audio;
pub(crate) use notice::{Notice, NoticeKind, NoticeWorker};

const WIDTH: u32 = 328;
const CHAT_WIDTH: u32 = 760;
const HEIGHT: u32 = 433;
const MAX_DIMENSION: u32 = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Person {
    pub token: i32,
    pub name: String,
    pub presence: String,
    pub online: bool,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Side {
    #[default]
    Left,
    Right,
}
// Position is measured inward from the configured horizontal edge. Keep
// that edge stable when the same Guide expands to its two-column chat layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Placement {
    edge: i32,
    top: i32,
}
impl Default for Placement {
    fn default() -> Self {
        Self { edge: 24, top: 24 }
    }
}
impl Placement {
    fn moved(self, side: Side, dx: i32, dy: i32) -> Self {
        let inward = if side == Side::Left {
            dx
        } else {
            dx.saturating_neg()
        };
        Self {
            edge: self.edge.saturating_add(inward),
            top: self.top.saturating_add(dy),
        }
    }
    fn clamped(self, bounds: (u32, u32), size: (u32, u32)) -> Self {
        Self {
            edge: self.edge.clamp(0, bounds.0.saturating_sub(size.0) as i32),
            top: self.top.clamp(0, bounds.1.saturating_sub(size.1) as i32),
        }
    }
    fn wayland(self, side: Side, centered: bool) -> (zwlr_layer_surface_v1::Anchor, (i32, i32, i32, i32)) {
        use zwlr_layer_surface_v1::Anchor;
        // Let the compositor center on its chosen output, including fractional scaling.
        if centered {
            return (Anchor::empty(), (0, 0, 0, 0));
        }
        match side {
            Side::Left => (Anchor::Top | Anchor::Left, (self.top, 0, 0, self.edge)),
            Side::Right => (Anchor::Top | Anchor::Right, (self.top, self.edge, 0, 0)),
        }
    }
}
fn drag_zone(width: u32, position: LogicalPosition) -> bool {
    let bar = 320.0f32.min(width.saturating_sub(8) as f32);
    let x = position.x - (width as f32 - bar) / 2.;
    // Matches the isolated logo/grip, not the tabs or Close.
    x >= 3. && x < 42. && (6.0..59.0).contains(&position.y)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Message {
    pub author: String,
    pub text: String,
    pub time: String,
    pub mine: bool,
}
// Decoded pixels are thread-safe; Slint images belong to their own renderer.
#[derive(Clone, Debug)]
pub(crate) struct AvatarPixels(Arc<AvatarData>);

#[derive(Debug)]
struct AvatarData {
    original: slint::SharedPixelBuffer<slint::Rgba8Pixel>,
    portraits: [std::sync::OnceLock<slint::SharedPixelBuffer<slint::Rgba8Pixel>>; 5],
}

impl AvatarPixels {
    pub(crate) fn from_image(image: &slint::Image) -> Option<Self> {
        image.to_rgba8().map(|original| Self(Arc::new(AvatarData { original, portraits: Default::default() })))
    }

    fn image(&self) -> slint::Image {
        slint::Image::from_rgba8(self.0.original.clone())
    }

    // Software rendering samples large portraits unevenly. Cache each visible
    // size with its source so speaking updates never resample the whole roster.
    fn portrait(&self, size: u32) -> slint::Image {
        let source = &self.0.original;
        if !(32..=36).contains(&size) || source.width() != source.height() || source.width() <= size {
            return self.image();
        }
        let pixels = self.0.portraits[(size - 32) as usize].get_or_init(|| {
            let Some(input) = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(source.width(), source.height(), source.as_bytes()) else { return source.clone() };
            let small = image::imageops::thumbnail(&input, size, size);
            slint::SharedPixelBuffer::clone_from_slice(small.as_raw(), size, size)
        });
        slint::Image::from_rgba8(pixels.clone())
    }
}

impl PartialEq for AvatarPixels {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for AvatarPixels {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Chat {
    pub visit: u64,
    pub token: i32,
    pub name: String,
    pub presence: String,
    pub online: bool,
    pub avatar: Option<AvatarPixels>,
    pub messages: Vec<Message>,
    pub status: String,
    pub sending: bool,
    pub sent: i32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IncomingInvite {
    pub token: i32,
    pub title: String,
    pub detail: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutgoingInvite {
    pub token: i32,
    pub title: String,
    pub phase: String,
    pub choosing: bool,
    pub can_choose: bool,
    pub can_send: bool,
    pub can_cancel: bool,
    pub recipient: String,
    pub send_label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GameDialog {
    pub id: String,
    pub heading: String,
    pub prompt: String,
    pub subtitle: String,
    pub search: String,
    pub confirm: String,
    pub enabled: bool,
    pub valid: bool,
    pub people: Vec<(i32, Person, bool)>,
}

pub(crate) const OWN_PROFILE: i32 = -1;
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RelationshipPanel {
    pub status: String,
    pub choices: Vec<RelationshipButton>,
    pub confirm_token: i32,
    pub confirm_label: String,
    pub confirm_detail: String,
    pub cancel_label: String,
    pub refresh_token: i32,
    pub refresh_label: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RelationshipButton {
    pub token: i32,
    pub label: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProfilePane {
    pub person: Person,
    pub relationship: RelationshipPanel,
    pub party: Option<(i32, String)>,
    pub status: String,
    pub score: String,
    pub about: String,
    pub location: String,
    pub history: Vec<String>,
    pub history_status: String,
    pub retry: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct InboxPanel {
    pub available: bool,
    pub open: bool,
    pub status: String,
    pub retry: bool,
    pub retry_label: String,
    pub unread_label: String,
    pub unread_hint: bool,
    pub rows: Vec<InboxRow>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InboxRow {
    pub token: i32,
    pub name: String,
    pub time: String,
    pub preview: String,
    pub unread: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RecipientPanel {
    pub visit: i32,
    pub profile_picker: bool,
    pub party_picker: bool,
    pub party_title: String,
    pub profile_title: String,
    pub search_available: bool,
    pub title: String,
    pub back: String,
    pub placeholder: String,
    pub search: String,
    pub status: String,
    pub people: Vec<Person>,
    pub busy: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DirectoryPanel {
    pub available: bool,
    pub labels: Vec<String>,
    pub index: i32,
    pub people: Vec<Person>,
    pub status: String,
    pub refresh: bool,
    pub refresh_label: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Panel {
    pub party: PartyPanel,
    pub inbox: InboxPanel,
    pub directory: DirectoryPanel,
    pub recipient: RecipientPanel,
    pub profile: Option<ProfilePane>,
    pub profile_available: bool,
    pub profile_title: String,
    pub own_profile_label: String,
    pub profile_label: String,
    pub profile_back_label: String,
    pub profile_retry_label: String,
    pub profile_history_label: String,
    pub heading: String,
    pub close_label: String,
    pub binding: String,
    pub summary: String,
    pub chat_label: String,
    pub message_label: String,
    pub invite_label: String,
    pub incoming: Vec<IncomingInvite>,
    pub friend_invites: std::collections::HashMap<i32,IncomingInvite>,
    pub reveal_invite: i32,
    pub reveal_epoch: u64,
    pub chat_incoming: Vec<IncomingInvite>,
    pub incoming_title: String,
    pub accept_label: String,
    pub incoming_failure: String,
    pub outgoing: Vec<OutgoingInvite>,
    pub game_dialog: Option<GameDialog>,
    pub recipients: Vec<String>,
    pub outgoing_failure: String,
    pub cancel_label: String,
    pub invite_reason: String,
    pub chat_invite_reason: String,
    pub invite_enabled: bool,
    pub chat_invite_enabled: bool,
    pub compose_label: String,
    pub send_label: String,
    pub keyboard_unavailable: String,
    pub people: Vec<Person>,
    // Decoded avatars for the Friends roster, keyed by the row's current
    // stable token. Only cached pixels live here; the validated source URL
    // stays in the controller so a changed or revoked source cannot paint.
    pub friend_pictures: std::collections::HashMap<i32, AvatarPixels>,
    pub inbox_pictures: std::collections::HashMap<i32, AvatarPixels>,
    pub selected: i32,
    pub chat_available: bool,
    pub chat: Option<Chat>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PartyPanel {
    pub dock: bool,
    pub invitations_title: String,
    pub input_title: String,
    pub input_note: Option<String>,
    pub available: bool,
    pub open: bool,
    pub title: String,
    pub status: String,
    pub detail: String,
    pub members_title: String,
    pub actions: Vec<PartyButton>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PartyButton {
    pub is_self: bool,
    pub control: String,
    pub checked: bool,
    pub speaking: bool,
    pub picture: Option<AvatarPixels>,
    pub inviter: String,
    pub dismiss: Option<(i32, String)>,
    pub token: i32,
    pub label: String,
    pub enabled: bool,
    pub member_name: String,
    pub member_role: String,
    pub member_detail: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Action {
    ShowParty(bool),
    Party(i32),
    Select(i32),
    OpenProfile(i32),
    ProfileParty(i32),
    CloseProfile,
    RetryProfile,
    ChooseDirectory(i32),
    RefreshDirectory,
    DirectoryProfile(i32),
    Relationship(i32),
    ConfirmRelationship(i32, bool),
    RefreshRelationship(i32),
    OpenChat(i32),
    OpenInbox,
    NewChat,
    FindPlayer,
    CancelNewChat(i32),
    EditRecipient(i32, String),
    SearchRecipient(i32, String),
    ChooseRecipient(i32, i32),
    ShowFriends,
    RetryInbox,
    OpenInboxChat(i32),
    CloseChat,
    Invite(i32),
    AcceptIncoming(i32),
    StageOutgoing(i32, String),
    SubmitOutgoing(i32, bool),
    GameSearch(String, String),
    GamePick(String, i32),
    Send(i32, String),
}

slint::slint! {
    import { ComboBox } from "std-widgets.slint";
    struct OutgoingRow { token: int, title: string, phase: string, choosing: bool, can-choose: bool, can-send: bool, can-cancel: bool, recipient: string, send-label: string }
    struct FriendRow { token: int, name: string, presence: string, online: bool, initials: string, tint: color, picture: image, picture-loaded: bool, pinned: bool, offer: int, can-join: bool, actions-above: int }
    struct GameChoice { index: int, person: FriendRow, selected: bool }
    struct RelationshipRow {token:int,label:string}
    struct PartyRow {token:int,label:string,enabled:bool,member-name:string,member-detail:string,member-role:string,control:string,checked:bool,speaking:bool,portrait:FriendRow,dismiss:int,dismiss-label:string}
    struct ConversationRow { token:int, name:string, preview:string,time:string, unread:bool, portrait:FriendRow }
    struct IncomingRow { token: int, title: string, detail: string, enabled: bool }
    struct ChatRow { author: string, message: string, time: string, mine: bool }
    component BarButton inherits Rectangle {
        in property <string> label;
        in property <bool> tab: false;
        in property <bool> compact-action: false;
        out property <length> label-width: measurement.preferred-width + 14px;
        out property <bool> label-fits: measurement.preferred-width <= (root.tab ? 84px : caption.width);
        measurement := Text { visible: false; text: root.label; font-size: 13px; font-weight: 600; }
        in property <bool> enabled: true;
        in property <bool> active;
        in property <bool> neutral;
        callback clicked;
        in property <image> icon;
        in property <bool> has-icon: false;
        in property <bool> chosen: false;
        in property <int> target: 0;
        in property <bool> show-label: !root.tab || root.chosen;
        accessible-role: button; accessible-label: root.label; accessible-enabled: root.enabled;
        accessible-action-default => { if root.enabled { root.clicked(); } }
        border-radius: 9px;
        background: !root.enabled && !root.neutral ? #2c3036 : root.active && root.enabled ? (hit.has-hover ? #00a85a : #008746) : root.neutral && !hit.has-hover && !root.chosen ? transparent : hit.has-hover ? #484e58 : #303640;
        if root.has-icon: Image {
            x:root.show-label ? (root.compact-action ? 6px : 9px) : (parent.width - self.width)/2; y:(parent.height - self.height)/2;
            width:root.tab ? 19px : root.compact-action ? 16px : 18px; height:self.width; source:root.icon;
            colorize: !root.enabled ? #939ba5 : root.chosen ? #00cc6a : root.tab ? #b4b8bf : #f5f5f5;
        }
        caption := Text { visible:root.show-label; x:root.tab ? 34px : (root.has-icon ? (root.compact-action ? 23px : 29px) : 4px); width:max(1px,parent.width - self.x - 2px);
            height:parent.height; text:root.label; color:root.enabled ? #f5f5f5 : #b4b8bf; font-size:root.compact-action ? 12px : 13px; font-weight:600;
            horizontal-alignment:root.tab ? left : center; vertical-alignment:center; overflow:elide;
        }
        hit := TouchArea { enabled: root.enabled; private property <int> pressed-target;
            pointer-event(ev) => { if ev.kind == PointerEventKind.down { self.pressed-target = root.target; } }
            clicked => { if self.pressed-target == root.target { root.clicked(); } }
        }
    }
    component VoiceButton inherits Rectangle {
        in property <PartyRow> action;
        callback trigger(int);
        in property <bool> compact: false;
        private property <string> kind: action.control;
        accessible-role: button; accessible-label: action.label; accessible-enabled: action.enabled;
        accessible-action-default => { if action.enabled { root.trigger(action.token); } }
        private property <bool> flat: root.compact && kind != "invite-accept" && kind != "invite-dismiss";
        border-radius: 9px; border-width: root.flat ? 0px : 1px; border-color: hit.has-hover ? #a0bb98 : #434950;
        background: kind == "mic" && action.checked ? (hit.has-hover ? #00a85a : #008746) : hit.has-hover ? #484e58 : root.flat ? transparent : #25292f;
        opacity: action.enabled ? 1 : 0.55;
        Image {
            x:(parent.width - self.width)/2; y:(parent.height - self.height)/2; width:root.compact ? 17px : 20px; height:self.width; colorize:root.kind == "refresh" || (root.action.member-name != "" && !root.action.checked) ? #b4b8bf : #f5f5f5;
            source: root.kind == "mic" ? (root.action.checked ? @image-url("../assets/icons/microphone.svg") : @image-url("../assets/icons/microphone-off.svg"))
                : root.kind == "audio" || root.action.member-name != "" ? (root.action.checked ? @image-url("../assets/icons/volume-2.svg") : @image-url("../assets/icons/volume-x.svg"))
                : root.kind == "settings" ? @image-url("../assets/icons/cog.svg")
                : root.kind == "choose" ? @image-url("../assets/icons/plus.svg")
                : root.kind == "refresh" ? @image-url("../assets/icons/refresh-cw.svg")
                : root.kind == "invite-accept" ? @image-url("../assets/icons/check.svg")
                : root.kind == "invite-dismiss" ? @image-url("../assets/icons/x.svg")
                : root.kind == "leave" ? @image-url("../assets/icons/quit.svg")
                : @image-url("../assets/icons/plus.svg");
        }
        hit := TouchArea { enabled: root.action.enabled; private property <int> down;
            pointer-event(ev) => { if ev.kind == PointerEventKind.down { self.down = root.action.token; } }
            clicked => { if self.down == root.action.token { root.trigger(root.action.token); } }
        }
    }
    component Avatar inherits Rectangle {
        in property <string> initials;
        in property <color> tint: #506351;
        in property <bool> online;
        in property <image> picture;
        in property <bool> picture-loaded;
        in property <bool> presence: true;
        in property <bool> speaking;
        border-radius: self.width / 2; background: root.picture-loaded ? transparent : root.tint;
        if !root.picture-loaded: Text { text: root.initials; color: #f4f6f1; font-size: 12px; font-weight: 600; overflow: elide; horizontal-alignment: center; vertical-alignment: center; }
        if root.picture-loaded: Rectangle { width:parent.width; height:parent.height; clip:true; border-radius:self.width/2;
            Image { width: parent.width; height: parent.height; source: root.picture; image-fit: cover; }
        }
        if root.presence: Rectangle { x: parent.width - 11px; y: parent.height - 11px; width: 12px; height: 12px; border-radius: 6px; border-width: 2px; border-color: #24262a; background: root.online ? #00cc6a : #939ba5; }
        if root.speaking: Rectangle { x:-4px; y:-4px; width:parent.width + 8px; height:parent.height + 8px; border-radius:self.width/2; border-width:2px; border-color:#00cc6a; }
    }
    export component GuideView inherits Window {
        background: transparent;
        default-font-family: "Noto Sans";
        in property <bool> dock;
        in property <[PartyRow]> dock-actions;
        in property <[PartyRow]> header-actions;
        in property <PartyRow> local-member;
        in property <string> invitations-title;
        in property <bool> inputs-open;
        in property <string> input-title;
        in property <string> input-note;
        in property <bool> unread;
        in property <int> unread-count;
        in property <string> unread-label;
        in property <int> member-count;
        in property <PartyRow> refresh-action;
        private property <length> dock-height: root.dock ? 67px : 0px;
        in property <image> brand;
        in property <bool> party-available;
        in property <bool> party-open;
        in property <string> party-title;
        in property <string> party-status;
        in property <string> party-detail;
        in property <bool> review-recipient;
        in property <[PartyRow]> party-actions;
        in property <string> party-members-title;
        callback show-party(bool);
        callback party-action(int);
        in property <string> heading;
        in property <string> close-label;
        in property <string> binding;
        in property <string> summary;
        in property <string> chat-label;
        in property <string> message-label;
        in property <string> invite-label;
        in property <[IncomingRow]> incoming;
        in property <[IncomingRow]> chat-incoming;
        in property <string> incoming-title;
        in property <string> accept-label;
        in property <int> action-count;
        private property <int> expanded-rows: root.alternate-people ? 0 : root.action-count;
        in property <string> incoming-failure;
        in property <[OutgoingRow]> outgoing;
        in property <string> game-request;
        in property <string> game-heading;
        in property <string> game-prompt;
        in property <string> game-subtitle;
        in property <string> game-search-label;
        in property <string> game-confirm;
        in property <bool> game-enabled;
        in property <bool> game-valid;
        in property <[GameChoice]> game-choices;
        callback game-search(string, string);
        callback game-pick(string, int);
        changed game-request => { game-input.text = ""; game-list.content-y = 0px; }
        in property <[string]> recipients;
        in property <string> outgoing-failure;
        in property <string> cancel-label;
        in property <string> invite-reason;
        in property <string> chat-invite-reason;
        in property <bool> invite-enabled;
        in property <bool> chat-invite-enabled;
        in property <string> compose-label;
        in property <string> send-label;
        in property <string> keyboard-unavailable;
        in property <[FriendRow]> people;
        in property <bool> directory-available;
        in property <[string]> directory-labels;
        in-out property <int> directory-index;
        in property <[FriendRow]> directory-people;
        in property <string> directory-status;
        in property <bool> directory-refresh;
        in property <string> directory-refresh-label;
        callback choose-directory(int);
        callback refresh-directory;
        callback directory-profile(int);
        private property <bool> alternate-people: directory-available && directory-index > 0;
        private property <[FriendRow]> visible-people: alternate-people ? directory-people : people;
        in property <int> selected;
        in property <bool> chat-available;
        in property <bool> chat-open;
        in property <bool> roster-right;
        in property <bool> profile-available;
        in property <bool> profile-open;
        in property <bool> profile-retry;
        in property <string> profile-title;
        in property <string> profile-label;
        in property <string> profile-back-label;
        in property <string> profile-retry-label;
        in property <string> profile-history-label;
        in property <FriendRow> profile-person;
        in property <[string]> profile-history;
        in property <string> profile-status;
        in property <int> profile-party-token;
        in property <string> profile-party-label;
        callback profile-party(int);
        in property <string> relationship-status;
        in property <[RelationshipRow]> relationship-choices;
        in property <int> relationship-confirm-token;
        in property <string> relationship-confirm-label;
        in property <string> relationship-confirm-detail;
        in property <string> relationship-cancel-label;
        in property <int> relationship-refresh-token;
        in property <string> relationship-refresh-label;
        callback relationship-action(int);
        callback confirm-relationship(int, bool);
        callback refresh-relationship(int);
        in property <string> profile-score;
        in property <string> profile-about;
        in property <string> profile-location;
        in property <string> profile-history-status;
        callback open-profile(int);
        callback close-profile;
        callback retry-profile;
        in property <FriendRow> peer;
        in property <image> peer-picture;
        in property <bool> peer-picture-loaded;
        in property <[ChatRow]> messages;
        in property <string> status;
        in property <bool> sending;
        in property <bool> can-compose;
        in property <bool> typing;
        in-out property <string> draft: "";
        callback dismiss;
        callback select(int);
        callback open-chat(int);
        in property <bool> inbox-available;
        in property <bool> inbox-open;
        in property <string> inbox-status;
        in property <bool> inbox-retry;
        in property <string> inbox-retry-label;
        in property <[ConversationRow]> inbox-rows;
        callback open-inbox;
        callback show-friends;
        callback retry-inbox;
        callback open-inbox-chat(int);
        in property <int> recipient-visit;
        in property <bool> recipient-search-available;
        in property <bool> recipient-busy;
        in property <string> recipient-title;
        in property <string> recipient-back;
        in property <string> recipient-placeholder;
        in property <string> recipient-search;
        in property <string> recipient-status;
        in property <[FriendRow]> recipient-people;
        in-out property <string> recipient-query;
        callback new-chat;
        callback find-player;
        in property <bool> recipient-profile-picker;
        in property <bool> recipient-party-picker;
        in property <string> party-picker-title;
        private property <bool> can-search-xbox: root.recipient-search-available && !root.recipient-party-picker;
        out property <float> friends-tab-center: (bar.x + friends-tab.x + friends-tab.width / 2) / 1px;
        out property <float> party-tab-center: (bar.x + party-tab.x + party-tab.width / 2) / 1px;
        // The layout can give up its preferred padding without wrapping any glyphs.
        out property <bool> tabs-fit-without-wrapping: friends-tab.label-fits && (!root.party-available || party-tab.label-fits);
        in property <string> recipient-profile-title;
        callback cancel-new-chat(int);
        callback edit-recipient(int, string);
        callback search-recipient(int, string);
        callback choose-recipient(int, int);
        callback close-chat;
        callback compose;
        callback invite(int);
        callback accept-incoming(int);
        callback stage-outgoing(int, string);
        callback submit-outgoing(int, bool);
        callback send(int, string);
        public function focus-compose() { if root.game-request != "" { game-input.focus(); } else if root.recipient-visit > 0 { recipient-input.focus(); } else { input.focus(); } }
        // The repeater can finish wrapping after the initial model update.
        // Stay anchored through layout changes until the reader scrolls up.
        private property <bool> follow-chat: true;
        // Keep the latest message in view even with several invitations
        // after it. The rest remain reachable by scrolling down.
        private property <length> history-end: root.messages.length == 0 ? 0px
            : min(0px, history.height - bubbles.y - bubbles.height - (root.chat-incoming.length > 0 && history.height >= 168px ? 72px : 0px));
        out property <length> history-gap: history.content-y - root.history-end;
        out property <length> history-offset: history.content-y;
        changed history-end => { if root.follow-chat { history.content-y = root.history-end; } }
        public function scroll-end() { root.follow-chat = true; history.content-y = root.history-end; }
        public function reveal-invitation(pinned: bool) {
            friends-list.content-y = pinned ? max(friends-list.height - friends-list.content-height, 0px - root.incoming-height - root.outgoing-height) : 0px;
        }
        private property <length> pane-w: root.chat-open && root.width >= 560px ? clamp(root.width * 0.425, 236px, 320px) : root.width - 8px;
        private property <bool> pair: root.chat-open && root.width >= 560px;
        private property <bool> show-people: root.recipient-visit == 0 && !root.profile-open && !root.party-open && !root.inbox-open && (!root.chat-open || root.pair);
        private property <bool> show-inbox: root.inbox-open && root.recipient-visit == 0 && !root.profile-open && !root.party-open && (!root.chat-open || root.pair);
        private property <length> chat-x: root.pair && !root.roster-right ? root.pane-w + 16px : 4px;
        private property <length> chat-w: root.pair ? root.width - root.pane-w - 20px : root.width - 8px;
        private property <length> panel-y: 59px;
        private property <length> outgoing-height: root.outgoing.length * 126px + (root.outgoing-failure == "" ? 0px : 36px);
        private property <length> incoming-height: (root.incoming.length > 0 || root.incoming-failure != "" || root.outgoing.length > 0 || root.outgoing-failure != "" ? 24px : 0px) + root.incoming.length * 50px + (root.incoming-failure == "" ? 0px : 40px);

        // A single card shares its header and voice strip across both panes.
        frame := Rectangle {
            x:4px; y:6px; width:root.width - 8px; height:root.height - 13px;
            border-radius:12px; border-color:#44484f; border-width:1px; background:#24262a;
            Rectangle { x:1px; y:1px; width:parent.width - 2px; height:52px; border-radius:11px; background:#1a1b1e; }
            Rectangle { x:1px; y:32px; width:parent.width - 2px; height:21px; background:#1a1b1e; }
            if root.pair: Rectangle { x:root.roster-right ? root.chat-w + 6px : root.pane-w + 6px; y:53px; width:1px; height:parent.height - 54px - root.dock-height; background:#3d4147; }
        }
        bar := Rectangle {
            x:(root.width - self.width)/2; y:6px; width:min(320px, frame.width); height:53px;
            property <length> tab-width: (self.width - 114px) / 2;
            Image { x:12px; y:13px; width:26px; height:26px; source:root.brand; }
            party-tab := BarButton {
                visible: root.party-available; x:49px; y:9px; width:bar.tab-width; height:34px; show-label:true;
                label:root.party-title; neutral:true; tab:true; chosen:root.party-open; has-icon:true; icon:@image-url("../assets/icons/headphones.svg");
                enabled: !root.inputs-open && root.recipient-visit == 0 && !root.profile-open;
                clicked => { root.show-party(!root.party-open); }
            }
            friends-tab := BarButton {
                x:root.party-available ? party-tab.x + party-tab.width + 8px : (bar.width - self.width)/2; y:9px; width:bar.tab-width; height:34px; show-label:true;
                label:root.heading; neutral:true; tab:true; chosen:!root.party-open; enabled:!root.inputs-open && !root.sending;
                has-icon:true; icon:@image-url("../assets/icons/users.svg");
                clicked => { if root.profile-open { root.close-profile(); } else if root.recipient-visit > 0 { root.cancel-new-chat(root.recipient-visit); } else if root.party-open { root.show-party(false); } else if root.inbox-open { root.show-friends(); } else if root.chat-open { root.close-chat(); } }
            }
            if root.unread && root.party-open: Rectangle { x:friends-tab.x + friends-tab.width - 8px; y:11px; width:7px; height:7px; border-radius:4px; background:#00cc6a; }
            Rectangle { x:parent.width - 44px; y:6px; width:39px; height:39px; border-radius:8px; background:exit-hit.has-hover ? #30343a : transparent;
                accessible-label:root.close-label; accessible-description:root.binding; accessible-role:button;
                accessible-action-default => { root.dismiss(); }
                Image { x:11px; y:11px; width:17px; height:17px; source:@image-url("../assets/icons/x.svg"); colorize:#b4b8bf; }
                if exit-hit.has-hover: Text { y:26px; width:parent.width; height:13px; text:root.binding; color:#b4b8bf; font-size:10px; horizontal-alignment:center; overflow:elide; }
                exit-hit := TouchArea { clicked => { root.dismiss(); } }
            }
        }

        if (root.party-open || root.inputs-open) && root.recipient-visit == 0: Rectangle {
            x: root.pair && root.roster-right && !root.party-open ? root.width - root.pane-w - 4px : 4px;
            y:root.panel-y; width:root.party-open ? root.width - 8px : root.pane-w; height:root.height - root.panel-y - 7px;
             clip:true;
            Flickable {
                x:14px; y:6px; width:parent.width - 28px; height:max(1px,parent.height - 10px - root.dock-height);
                content-width:self.width; content-height:max(self.height,party-body.preferred-height);
                party-body := VerticalLayout {
                    x:0px; y:0px; width:parent.width; height:self.preferred-height; spacing:7px;
                    HorizontalLayout {
                        spacing:3px; height:34px;
                        Text { text:root.inputs-open ? root.input-title : root.party-title; color:#f5f5f5; font-size:18px; font-weight:700; vertical-alignment:center; overflow:elide; horizontal-stretch:1; }
                        if !root.inputs-open && root.party-status != root.party-title: Text {
                            text:root.party-status; color:#b4b8bf; font-size:12px; font-weight:500; vertical-alignment:center; horizontal-alignment:right; overflow:elide; max-width:parent.width * 0.55;
                        }
                        for action in root.header-actions: VoiceButton { action:action; width:28px; height:32px; compact:true; trigger(token) => { root.party-action(token); } }
                    }
                    if root.inputs-open: Text { text:root.input-note; color:#b4b8bf; font-size:13px; wrap:word-wrap; }
                    for row[i] in root.party-actions: VerticalLayout {
                        spacing:7px;
                        if row.member-name == "" && row.control != "invite-accept": BarButton {
                            label:row.label; enabled:row.enabled; height:36px; chosen:row.checked; target:row.token;
                            active:row.control == "start" || row.control == "connect" || row.control == "send-friend";
                            has-icon: row.checked || row.control == "back";
                            icon: row.checked ? @image-url("../assets/icons/check.svg") : @image-url("../assets/icons/arrow-left.svg");
                            clicked => { root.party-action(row.token); }
                        }
                        if !root.inputs-open && root.party-detail != "" && row.control == "send-friend": Text { text:root.party-detail; color:#b4b8bf; font-size:13px; wrap:word-wrap; }
                        if row.member-name != "" && (i == 0 || root.party-actions[i - 1].member-name == ""): Rectangle {
                            height:24px;
                            Text { x:0px; width:parent.width - 28px; height:24px; text:root.party-members-title + "  ·  " + root.member-count; color:#b4b8bf; font-size:13px; font-weight:600; vertical-alignment:center; overflow:elide; }
                            if root.refresh-action.control == "refresh": VoiceButton { x:parent.width - 25px; y:-3px; width:28px; height:30px; compact:true; action:root.refresh-action; trigger(token) => { root.party-action(token); } }
                        }
                        if row.control == "invite-accept" && (i == 0 || root.party-actions[i - 1].control != "invite-accept"): Rectangle {
                            height:24px;
                            Rectangle { y:-2px; height:1px; width:parent.width; background:#3d4147; }
                            Text { x:0px; y:2px; width:parent.width; height:24px; text:root.invitations-title; color:#b4b8bf; font-size:13px; font-weight:600; vertical-alignment:center; overflow:elide; }
                        }
                        if row.member-name != "" || row.control == "invite-accept": Rectangle {
                            property <bool> offer:row.control == "invite-accept";
                            height:self.offer ? 32px : 42px;
                            accessible-role:text; accessible-label:row.portrait.name + " " + row.member-detail;
                            Avatar { x:parent.offer ? 0px : 5px; y:parent.offer ? 0px : 5px; width:parent.offer ? 32px : 34px; height:self.width; initials:row.portrait.initials; tint:row.portrait.tint; picture:row.portrait.picture; picture-loaded:row.portrait.picture-loaded; presence:false; speaking:row.speaking; }
                            Text { x:parent.offer ? 44px : 51px; y:row.member-role == "" ? 0px : 1px; width:parent.width - (row.dismiss > 0 ? 126px : 93px); height:row.member-role == "" ? parent.height : 21px; text:row.portrait.name; vertical-alignment:center; color:#f5f5f5; font-weight:650; font-size:14px; overflow:elide; }
                            Text { x:51px; y:22px; width:parent.width - 93px; height:19px; text:row.member-role; color:#b4b8bf; font-size:12px; overflow:elide; }
                            if row.label != "": VoiceButton { x:parent.width - (row.dismiss > 0 ? 74px : 35px); y:parent.offer ? 0px : 5px; width:32px; height:32px; compact:true; action:row; accessible-label:row.label + " " + row.portrait.name; trigger(token) => { root.party-action(token); } }
                            if row.dismiss > 0: VoiceButton { x:parent.width - 32px; y:0px; width:32px; height:32px; compact:true; action:{token:row.dismiss,label:row.dismiss-label,control:"invite-dismiss",enabled:true}; accessible-label:row.dismiss-label + " " + row.portrait.name; trigger(token) => { root.party-action(token); } }
                        }
                    }
                    if !root.inputs-open && !root.review-recipient && root.party-detail != "": Text { text:root.party-detail; color:#b4b8bf; font-size:13px; wrap:word-wrap; }
                }
            }
        }
        Rectangle {
            x: root.pair && root.roster-right ? root.width - root.pane-w - 4px : 4px; y: root.panel-y;
            width: root.pane-w; height: root.height - root.panel-y - 7px - root.dock-height;
            property <length> footer-height: root.invite-reason == "" ? 4px : (self.height >= 300px && self.search ? 60px : 43px);
            visible: root.show-people && !root.inputs-open;  clip: true;
            property <bool> search: root.recipient-search-available && !root.chat-open;
            property <bool> chats: root.inbox-available && root.chat-available && !root.chat-open && !root.alternate-people;
            property <bool> tools: self.search || self.chats;
            property <bool> notice:root.alternate-people || root.visible-people.length == 0 || !root.chat-available;
            if root.directory-available: ComboBox {
                x:14px; y:7px; width:parent.width - (root.alternate-people ? 73px : 155px); height:31px;
                model:root.directory-labels; current-index <=> root.directory-index; enabled:!root.chat-open;
                selected(value) => { root.choose-directory(self.current-index); }
            }
            // The title is the face of the native keyboard-accessible directory picker.
            Rectangle { x:11px; y:4px; width:parent.width - (root.alternate-people ? 65px : 147px); height:38px; background:#24262a;
                title := Text { x:3px; width:parent.width - 22px; height:parent.height; text:root.alternate-people ? root.directory-labels[root.directory-index] : root.heading; color:#f5f5f5; font-size:18px; font-weight:700; vertical-alignment:center; overflow:elide; }
                if root.directory-available: Image { x:min(title.preferred-width + 7px,parent.width - 17px); y:12px; width:15px; height:15px; source:@image-url("../assets/icons/chevron-down.svg"); colorize:#b4b8bf; }
            }
            if root.alternate-people: BarButton { x:parent.width - 53px; y:6px; width:42px; height:34px;
                label:root.directory-refresh-label; has-icon:true; show-label:false; neutral:true; icon:@image-url("../assets/icons/refresh-cw.svg"); enabled:root.directory-refresh; clicked => { root.refresh-directory(); } }
            if !root.alternate-people && self.search: BarButton { x:parent.width - 42px; y:6px; width:32px; height:34px; label:root.recipient-profile-title; has-icon:true; show-label:false; neutral:true; icon:@image-url("../assets/icons/plus.svg"); clicked => { root.find-player(); } }
            if self.chats: BarButton {
                x:parent.search ? parent.width - 104px : 14px; y:48px; width:parent.search ? 90px : parent.width - 28px; height:34px;
                label:root.chat-label; accessible-description:root.unread ? root.unread-label : "";
                has-icon:true; icon:@image-url("../assets/icons/message-circle.svg"); clicked => { root.open-inbox(); }
                if root.unread: Rectangle { x:22px; y:5px; width:8px; height:8px; border-radius:4px; background:#00cc6a; }
            }
            if self.search: Rectangle { x:14px; y:48px; width:parent.width - (parent.chats ? 126px : 28px); height:34px; border-radius:8px; background:find.has-hover ? #414d5d : #303640;
                accessible-role:button; accessible-label:root.recipient-profile-title; accessible-action-default => { root.find-player(); }
                Image { x:10px; y:9px; width:16px; height:16px; source:@image-url("../assets/icons/search.svg"); colorize:#b4b8bf; }
                Text { x:36px; width:parent.width - 41px; height:parent.height; text:root.recipient-profile-title; color:#b4b8bf; font-size:13px; vertical-alignment:center; overflow:elide; }
                find := TouchArea { clicked => { root.find-player(); } }
            }
            Text { x:parent.notice ? 14px : parent.width - 140px; y:parent.notice ? (parent.tools ? 86px : 44px) : 7px; width:parent.notice ? parent.width - 28px : 96px; height:34px;
                text:root.alternate-people ? root.directory-status : root.summary; color:#b4b8bf; font-size:12px; font-weight:500; vertical-alignment:center; horizontal-alignment:parent.notice ? left : right; wrap:word-wrap; overflow:elide; }
            friends-list := Flickable {
                x:14px; y:(parent.tools ? 93px : 49px) + (parent.notice ? 32px : 0px); width:parent.width - 28px;
                height: max(1px,parent.height - self.y - (root.alternate-people ? 8px : footer-height));
                content-width: self.width; content-height: max(self.height, root.incoming-height + root.outgoing-height + root.visible-people.length * 49px + root.expanded-rows * 48px);
                if root.incoming-height > 0px: Text {
                    x: 7px; y: 0px; width: parent.width - 14px; height: 20px;
                    text: root.incoming-title; color: #f5f5f5; font-size: 13px; font-weight: 600; overflow: elide;
                }
                for offer[i] in root.incoming: Rectangle {
                    y: 24px + i * 50px; width: parent.width; height: 46px;
                    background: #30343a; border-radius: 3px;
                    Text { x: 8px; y: 5px; width: parent.width - 108px; height: 18px; text: offer.title; color: #f5f5f5; font-size: 13px; font-weight: 600; overflow: elide; }
                    Text { x: 8px; y: 24px; width: parent.width - 108px; height: 16px; text: offer.detail; color: #b4b8bf; font-size: 12px; overflow: elide; }
                    BarButton { x: parent.width - 92px; y: 7px; width: 84px; height: 32px; label: root.accept-label; active: true; enabled: offer.enabled;
                        accessible-role: button; accessible-label: root.accept-label;
                        accessible-action-default => { if (offer.enabled) { root.accept-incoming(offer.token); } }
                        clicked => { root.accept-incoming(offer.token); }
                    }
                }
                if root.incoming-failure != "": Text {
                    x: 7px; y: 24px + root.incoming.length * 50px; width: parent.width - 14px; height: 36px;
                    text: root.incoming-failure; color: #d9c6bc; font-size: 11px; wrap: word-wrap; overflow: elide;
                }
                for request[i] in root.outgoing: Rectangle {
                    x: 0px; y: root.incoming-height + i * 126px; width: parent.width; height: 121px;
                    background: #30343a; border-radius: 3px;
                    Text { x: 8px; y: 5px; width: parent.width - 16px; height: 17px; text: request.title; color: #f5f5f5; font-size: 13px; font-weight: 600; overflow: elide; }
                    Text { x: 8px; y: 23px; width: parent.width - 16px; height: 32px; text: request.phase; color: #b4b8bf; font-size: 12px; wrap: word-wrap; overflow: elide; }
                    if request.choosing: ComboBox {
                        x: 8px; y: 56px; width: parent.width - 16px; height: 28px;
                        model: root.recipients; current-value: request.recipient; enabled: request.can-choose;
                        selected(value) => { root.stage-outgoing(request.token, value); }
                    }
                    if request.choosing: BarButton {
                        x: 8px; y: 88px; width: parent.width - 106px; height: 28px;
                        label: request.send-label; active: true; enabled: request.can-send;
                        clicked => { root.submit-outgoing(request.token, true); }
                    }
                    if request.choosing: BarButton {
                        x: parent.width - 92px; y: 88px; width: 84px; height: 28px;
                        label: root.cancel-label; enabled: request.can-cancel;
                        clicked => { root.submit-outgoing(request.token, false); }
                    }
                }
                if root.outgoing-failure != "": Text {
                    x: 7px; y: root.incoming-height + root.outgoing.length * 126px; width: parent.width - 14px; height: 32px;
                    text: root.outgoing-failure; color: #d9c6bc; font-size: 11px; wrap: word-wrap; overflow: elide;
                }
                for person[i] in root.visible-people: Rectangle {
                    x: 0px; y: root.incoming-height + root.outgoing-height + i * 49px + person.actions-above * 48px; width: parent.width; height: person.offer > 0 ? 94px : 46px;
                    background: person.pinned || person.token == root.selected ? #30343a : row-hit.has-hover ? #343840 : transparent;
                    border-radius:8px; border-width:person.pinned ? 1px : person.token == root.selected ? 2px : 0px; border-color:person.pinned ? #00cc6a : #a0bb98;
                    // Alternate directories render from their own token space,
                    // so they never bind the Friends roster picture map.
                    if root.alternate-people: Avatar { x: 5px; y: 6px; width: 34px; height: 34px; initials: person.initials; tint: person.tint; online: person.online; }
                    if !root.alternate-people: Avatar { x: 5px; y: 6px; width: 34px; height: 34px; initials: person.initials; tint: person.tint; online: person.online; picture: person.picture; picture-loaded: person.picture-loaded; }
                    property <bool> selected-friend: !root.alternate-people && person.token == root.selected;
                    property <length> invite-width: self.selected-friend ? clamp(self.width - 158px,36px,116px) : 33px;
                    property <length> text-width: self.width - (root.alternate-people ? 56px : self.invite-width + 86px);
                    Text { x:51px; y:3px; width:parent.text-width; height:21px; text:person.name; color:#f5f5f5; font-size:14px; font-weight:650; overflow:elide; vertical-alignment:center; }
                    Text { x:51px; y:23px; width:parent.text-width; height:20px; text:person.presence; color:#b4b8bf; font-size:12px; overflow:elide; vertical-alignment:center; }
                    property <bool> direct-chat: !root.alternate-people && root.chat-available && !root.chat-open;
                    accessible-role:button; accessible-label:self.direct-chat ? root.message-label + " " + person.name : person.name; accessible-description:person.presence;
                    callback activate();
                    activate => { if root.alternate-people { root.directory-profile(person.token); } else if self.direct-chat { root.open-chat(person.token); } else { root.select(person.token); } }
                    accessible-action-default => { self.activate(); }
                    row-hit := TouchArea { private property <int> down;
                        x:0px; y:0px; height:46px; width:root.alternate-people ? parent.width : parent.width - parent.invite-width - 39px;
                        pointer-event(ev) => { if ev.kind == PointerEventKind.down { self.down = person.token; } }
                        clicked => { if self.down == person.token { parent.activate(); } }
                    }
                    if person.offer > 0: BarButton {
                        x:8px; y:51px; width:parent.width - 16px; height:34px; label:root.accept-label;
                        active:true; enabled:person.can-join; target:person.offer;
                        accessible-role:button; accessible-label:root.accept-label;
                        accessible-action-default => { if person.can-join { root.accept-incoming(person.offer); } }
                        clicked => { root.accept-incoming(person.offer); }
                    }
                    if !root.alternate-people: BarButton {
                        x:parent.width - parent.invite-width - 39px; y:6px; width:32px; height:34px; neutral:true; has-icon:true; show-label:false; target:person.token;
                        label:root.message-label + " " + person.name; icon:@image-url("../assets/icons/message-circle.svg"); enabled:root.chat-available;
                        clicked => { root.open-chat(person.token); }
                    }
                    if !root.alternate-people && !self.selected-friend: BarButton {
                        x:parent.width - 35px; y:6px; width:32px; height:34px; neutral:true; has-icon:true; show-label:false; target:person.token;
                        label:person.name; icon:@image-url("../assets/icons/plus.svg"); clicked => { root.select(person.token); }
                    }
                    if self.selected-friend: BarButton {
                        x:parent.width - self.width - 5px; y:6px; width:parent.invite-width; height:34px; label:root.invite-label; target:person.token;
                        compact-action:true; has-icon:self.width >= 114px || self.width < 94px; show-label:self.width >= 94px; icon:@image-url("../assets/icons/gamepad-2.svg"); active:true; enabled:root.invite-enabled;
                        accessible-label:root.invite-label + " " + person.name; accessible-description:root.invite-reason;
                        clicked => { root.invite(person.token); }
                    }
                }
            }
            if !root.alternate-people && root.invite-reason != "": Rectangle {
                x:14px; y:parent.height - parent.footer-height + 2px; width:parent.width - 28px; height:parent.footer-height - 2px;
                Rectangle { y:0px; width:parent.width; height:1px; background:#3d4147; }
                Text { x:0px; width:parent.width; height:parent.height; text:root.invite-reason; color:#b4b8bf; font-size:12px; vertical-alignment:center; wrap:word-wrap; overflow:elide; }
            }
        }
        if root.show-inbox && !root.inputs-open: Rectangle {
            x: root.pair && root.roster-right ? root.width - root.pane-w - 4px : 4px; y: root.panel-y;
            width: root.pane-w; height: root.height - root.panel-y - 7px - root.dock-height;
             clip: true;
            BarButton { x:7px; y:6px; width:32px; height:34px; neutral:true; label:root.profile-back-label; has-icon:true; show-label:false; icon:@image-url("../assets/icons/arrow-left.svg"); enabled:!root.sending; clicked => { root.show-friends(); } }
            Text { x:45px; y:6px; width:parent.width - 188px; height:34px; text:root.chat-label; color:#f5f5f5; font-size:18px; font-weight:700; vertical-alignment:center; overflow:elide; }
            if root.unread: Text { x:parent.width - 140px; y:7px; width:96px; height:34px; text:root.unread-label + " · " + root.unread-count; color:#b4b8bf; font-size:12px; font-weight:500; horizontal-alignment:right; vertical-alignment:center; overflow:elide; }
            if !root.chat-open && root.chat-available: BarButton { x: parent.width - 42px; y: 6px; width: 32px; height: 34px; label: root.recipient-title; has-icon:true; show-label:false; neutral:true; icon:@image-url("../assets/icons/plus.svg"); clicked => { root.new-chat(); } }
            if root.inbox-status != "": Text { x: 13px; y: 48px; width: parent.width - 26px; height: 35px; text: root.inbox-status; color: #b4b8bf; font-size: 12px; wrap: word-wrap; }
            if root.inbox-retry: BarButton { x: 13px; y: 88px; width: 112px; height: 32px; label: root.inbox-retry-label; clicked => { root.retry-inbox(); } }
            if root.inbox-rows.length > 0: Flickable {
                x: 14px; y: root.inbox-status == "" ? 55px : 84px; width: parent.width - 28px; height: parent.height - self.y - 6px;
                viewport-width: self.width; viewport-height: max(self.height, root.inbox-rows.length * 58px);
                for row[i] in root.inbox-rows: Rectangle {
                    x:0px; y:i * 58px; width:root.pane-w - 28px; height:48px; border-radius:9px;
                    property <bool> chosen: row.token > 0 && (root.chat-open ? row.token == root.peer.token : i == 0);
                    background:self.chosen ? #30343a : hit.has-hover ? #343840 : transparent;
                    border-width:self.chosen ? 2px : 0px; border-color:#a0bb98;
                    accessible-label:row.name; accessible-description:row.preview + " " + row.time; accessible-role:button; accessible-enabled:row.token > 0 && !root.chat-open;
                    accessible-action-default => { if row.token > 0 && !root.chat-open { root.open-inbox-chat(row.token); } }
                    Avatar { x:5px; y:6px; width:36px; height:36px; initials:row.portrait.initials; tint:row.portrait.tint; picture:row.portrait.picture; picture-loaded:row.portrait.picture-loaded; presence:false; }
                    if row.unread: Rectangle { x:parent.width - 16px; y:31px; width:7px; height:7px; border-radius:4px; background:#00cc6a; }
                    Text { x:53px; y:4px; width:parent.width - stamp.width - 67px; height:21px; text:row.name; color:row.token > 0 ? #f5f5f5 : #b4b8bf; font-size:14px; font-weight:650; vertical-alignment:center; overflow:elide; }
                    stamp := Text { x:parent.width - self.width - 6px; width:min(self.preferred-width,parent.width * 0.4); y:5px; height:20px; text:row.time; color:#b4b8bf; font-size:11px; font-weight:500; vertical-alignment:center; horizontal-alignment:right; overflow:elide; }
                    Text { x:53px; y:24px; width:parent.width - 75px; height:20px; text:row.preview; color:#b4b8bf; font-size:12px; vertical-alignment:center; overflow:elide; }
                    if i > 0 && i < root.inbox-rows.length - 1: Rectangle { x:53px; y:52px; width:parent.width - 56px; height:1px; background:#3d4147; }
                    hit := TouchArea { enabled:row.token > 0 && !root.chat-open; clicked => { root.open-inbox-chat(row.token); } }
                }
            }
        }
        Rectangle {
            x: root.chat-x; y: root.panel-y; width: root.chat-w; height: root.height - root.panel-y - 7px - root.dock-height;
            visible: root.chat-open && !root.party-open && !root.profile-open && !root.inputs-open;  clip: true;
            property <length> history-top: root.chat-invite-reason == "" ? 65px : 101px;
            BarButton { x:7px; y:13px; width:32px; height:32px; neutral:true; label:root.profile-back-label; has-icon:true; show-label:false; icon:@image-url("../assets/icons/arrow-left.svg"); enabled:!root.sending; clicked => { root.close-chat(); } }
            Avatar { x:45px; y:10px; width:35px; height:35px; initials:root.peer.initials; tint:root.peer.tint; online:root.peer.online; picture:root.peer-picture; picture-loaded:root.peer-picture-loaded; }
            if root.profile-available: Rectangle { x:42px; y:8px; width:parent.width - (parent.width >= 390px ? 201px : 103px); height:42px;
                accessible-role:button; accessible-label:root.profile-label;
                TouchArea { enabled:root.peer.token > 0; clicked => { root.open-profile(root.peer.token); } }
            }
            Text { x:90px; y:8px; width:parent.width - (parent.width >= 390px ? 251px : 149px); height:22px; text:root.peer.name; color:#f5f5f5; font-size:15px; font-weight:650; overflow:elide; }
            Text { x:90px; y:30px; width:parent.width - (parent.width >= 390px ? 251px : 149px); height:19px; text:root.peer.presence; color:#b4b8bf; font-size:12px; overflow:elide; }
            BarButton { x:parent.width - self.width - 9px; y:11px; width:37px; neutral:true; height:36px; label:root.invite-label; target:root.peer.token; has-icon:true; show-label:false; icon:@image-url("../assets/icons/gamepad-2.svg"); enabled:root.chat-invite-enabled; clicked => { root.invite(root.peer.token); } }
            if root.chat-invite-reason != "": Text { x:13px; y:54px; width:parent.width - 26px; height:37px; text:root.chat-invite-reason; color:#b4b8bf; font-size:11px; overflow:elide; wrap:word-wrap; }
            Rectangle { x:13px; y:history-top - 10px; width:parent.width - 26px; height:1px; background:#3d4147; }
            history := Flickable {
                x:14px; y:history-top; width:parent.width - 28px; height:max(1px,parent.height - self.y - (root.status == "" ? 58px : 90px));
                flicked => { root.follow-chat = false; }
                changed content-y => { if abs(root.history-gap) <= 1px { root.follow-chat = true; } }
                content-width: self.width; content-height: max(self.height, bubbles.y + bubbles.height + root.chat-incoming.length * 72px);
                if root.messages.length > 0: Text { x:0px; y:0px; width:parent.width; height:20px; text:root.messages[0].time; color:#b4b8bf; font-size:11px; font-weight:500; vertical-alignment:center; horizontal-alignment:center; }
                bubbles := VerticalLayout {
                  x:0px; y:root.messages.length > 0 ? 27px : 0px; width:history.width; height:self.preferred-height;
                  for item in root.messages: Rectangle {
                    height:max(42px, body.preferred-height + 22px);
                    Rectangle {
                        width:min(parent.width, max(36px,measure.preferred-width + 30px)); height:parent.height - 8px;
                        y:0px; x:item.mine ? parent.width - self.width : 0px; background:item.mine ? #006d3b : #3a3e46; border-radius:12px;
                        accessible-role:text; accessible-label:item.author + " " + item.time + ": " + item.message;
                        measure := Text { visible:false; text:item.message; font-size:13px; }
                        body := Text { x:11px; width:parent.width - 20px; height:parent.height; text:item.message; color:#f5f5f5; font-size:13px; vertical-alignment:center; wrap:word-wrap; }
                    }
                  }
                }
                for offer[i] in root.chat-incoming: Rectangle {
                    x: 0px; y: bubbles.y + bubbles.height + i * 72px; width: history.width; height: 66px;
                    border-radius: 6px; background: #30343a;
                    Text { x: 8px; y: 8px; width: parent.width - 106px; text: offer.title; color: #eff1ed; font-size: 15px; font-weight: 600; overflow: elide; }
                    Text { x: 8px; y: 31px; width: parent.width - 106px; text: offer.detail; color: #b4b8bf; font-size: 12px; overflow: elide; }
                    BarButton { x: parent.width - 92px; y: 17px; width: 84px; height: 32px; label: root.accept-label; active: true; enabled: offer.enabled;
                        accessible-role: button; accessible-label: root.accept-label; clicked => { root.accept-incoming(offer.token); } }
                }
            }
            Text { x: 13px; y: parent.height - 86px; width: parent.width - 26px; height: 32px; text: root.status; color: #c5cdc2; font-size: 12px; wrap: word-wrap; overflow: elide; vertical-alignment: center; }
            Rectangle { x:14px; y:parent.height - 50px; width:parent.width - 75px; height:39px; border-radius:9px; border-width:2px; border-color:root.typing ? #00cc6a : root.can-compose ? #a0bb98 : #44484f; background:#303640; clip:true;
                Text { x:13px; width:parent.width - 21px; height:parent.height; visible:root.draft == ""; text:root.can-compose ? root.compose-label : root.keyboard-unavailable; color:#b4b8bf; font-size:13px; vertical-alignment:center; overflow:elide; }
                input := TextInput { x: 8px; width: parent.width - 16px; height: parent.height; text <=> root.draft; color: #f5f7f1; font-size: 13px; vertical-alignment: center; single-line: true; read-only: !root.typing || root.sending;
                    accepted => { if root.typing && !root.sending && root.draft != "" { root.send(root.peer.token, root.draft); } }
                }
                TouchArea { enabled: root.can-compose && !root.typing && !root.sending; clicked => { root.compose(); } }
            }
            BarButton { x: parent.width - 53px; y:parent.height - 50px; width:39px; height:39px; show-label:false; border-width:1px; border-color:#444950; label: root.send-label; has-icon:true; icon:@image-url("../assets/icons/send.svg"); active: true; enabled: !root.sending && root.draft != ""; clicked => { root.send(root.peer.token, root.draft); } }
        }
        if root.dock && root.recipient-visit == 0 && !root.profile-open: Rectangle {
            x:frame.x + 1px; width:frame.width - 2px; y:root.height - root.dock-height - 7px; height:root.dock-height - 1px;
            background:#1a1b1e; border-radius:11px;
            Rectangle { x:0px; y:0px; width:parent.width; height:28px; background:#1a1b1e; }
            Rectangle { x:0px; y:0px; width:parent.width; height:1px; background:#3d4147; }
            property <length> inset:max(0px,(self.width - 318px)/2);
            property <length> step:min(51px,(self.width - 60px)/4);
            Avatar {
                x:parent.inset + 23px; y:18px; width:32px; height:32px; presence:false;
                speaking:root.local-member.speaking; initials:root.local-member.portrait.initials;
                tint:root.local-member.portrait.tint; picture:root.local-member.portrait.picture;
                picture-loaded:root.local-member.portrait.picture-loaded;
                accessible-role:text; accessible-label:root.local-member.member-name;
            }
            for action[i] in root.dock-actions: VoiceButton {
                width:min(40px, parent.step - 6px); height:self.width; y:1px + (parent.height - self.height)/2;
                x:parent.width - parent.inset - 13px - (root.dock-actions.length - i) * parent.step;
                action:action;
                if root.party-open && action.control == "mic": Rectangle { x:-3px; y:-3px; width:parent.width + 6px; height:parent.height + 6px; border-radius:9px; border-width:2px; border-color:#a0bb98; }
                trigger(token) => { root.party-action(token); }
            }
        }
        Rectangle {
            visible: root.recipient-visit > 0;
            x: 4px; y: root.panel-y; width: root.width - 8px; height: root.height - root.panel-y - 7px;
             clip: true;
            Rectangle { x: 1px; y: 1px; width: parent.width - 2px; height: 40px; background: #24262a;
                BarButton { x: 8px; y: 5px; width: 76px; height: 30px; label: root.recipient-back; clicked => { root.cancel-new-chat(root.recipient-visit); } }
                Text { x: 96px; width: parent.width - 106px; height: parent.height; text: root.recipient-party-picker ? root.party-picker-title : root.recipient-profile-picker ? root.recipient-profile-title : root.recipient-title; color: #f5f5f5; font-size: 15px; font-weight: 600; vertical-alignment: center; overflow: elide; }
            }
            Rectangle { x: 13px; y: 50px; width: parent.width - (root.can-search-xbox ? 119px : 26px); height: 32px; border-radius: 3px; border-width: 1px; border-color: root.typing ? #00cc6a : #5b6059; background: #24262a; clip: true;
                Text { x: 8px; width: parent.width - 16px; height: parent.height; visible: root.recipient-query == ""; text: root.can-compose ? root.recipient-placeholder : root.keyboard-unavailable; color: #afb8ad; font-size: 12px; vertical-alignment: center; overflow: elide; }
                recipient-input := TextInput { x: 8px; width: parent.width - 16px; height: parent.height; text <=> root.recipient-query; color: #f5f7f1; font-size: 13px; vertical-alignment: center; single-line: true; read-only: !root.typing;
                    edited => { root.edit-recipient(root.recipient-visit, self.text); }
                    accepted => { if root.typing && root.can-search-xbox && !root.recipient-busy { root.search-recipient(root.recipient-visit, self.text); } }
                }
                TouchArea { enabled: root.can-compose && !root.typing; clicked => { root.compose(); } }
            }
            if root.can-search-xbox: BarButton { x: parent.width - 102px; y: 50px; width: 89px; height: 32px; label: root.recipient-search; enabled: !root.recipient-busy && root.recipient-query != ""; clicked => { root.search-recipient(root.recipient-visit, root.recipient-query); } }
            if root.recipient-status != "": Text { x: 13px; y: 89px; width: parent.width - 26px; height: 34px; text: root.recipient-status; color: #b4b8bf; font-size: 12px; wrap: word-wrap; }
            Flickable {
                x: 7px; y: root.recipient-status == "" ? 90px : 126px; width: parent.width - 14px; height: parent.height - self.y - 6px;
                viewport-width: self.width; viewport-height: max(self.height, root.recipient-people.length * 46px);
                for person[i] in root.recipient-people: Rectangle {
                    x: 0px; y: i * 46px; width: root.width - 22px; height: 43px; border-radius: 4px; background: recipient-hit.has-hover ? #343840 : transparent;
                    accessible-role: button; accessible-label: person.name;
                    Avatar { x: 7px; y: 6px; width: 30px; height: 30px; initials: person.initials; tint: person.tint; online: person.online; }
                    Text { x: 45px; width: parent.width - 53px; height: parent.height; text: person.name; color: #f5f5f5; font-size: 14px; vertical-alignment: center; overflow: elide; }
                    recipient-hit := TouchArea { clicked => { root.choose-recipient(root.recipient-visit, person.token); } }
                }
            }
        }
        if root.profile-open: Rectangle {
            x: 4px; y: root.panel-y; width: root.width - 8px; height: root.height - root.panel-y - 7px;
             clip: true;
            Rectangle { x: 1px; y: 1px; width: parent.width - 2px; height: 40px; background: #24262a;
                BarButton { x: 8px; y: 5px; width: 76px; height: 30px; label: root.profile-back-label; clicked => { root.close-profile(); } }
                Text { x: 95px; width: parent.width - 105px; height: parent.height; text: root.profile-title; color: #f5f5f5; font-size: 15px; font-weight: 600; vertical-alignment: center; overflow: elide; }
            }
            Avatar { x: 13px; y: 53px; width: 42px; height: 42px; initials: root.profile-person.initials; tint: root.profile-person.tint; online: root.profile-person.online; }
            Text { x: 65px; y: 53px; width: parent.width - 78px; height: 23px; text: root.profile-person.name; color: #f5f5f5; font-size: 17px; font-weight: 650; overflow: elide; }
            Text { x: 65px; y: 77px; width: parent.width - 78px; height: 18px; text: root.profile-person.presence; color: #b4b8bf; font-size: 12px; overflow: elide; }
            Flickable {
                x: 13px; y: 107px; width: parent.width - 26px; height: parent.height - 119px;
                viewport-width: self.width; viewport-height: max(self.height, details.preferred-height);
                details := VerticalLayout { x: 0px; y: 0px; width: root.width - 34px; height: self.preferred-height; spacing: 8px; alignment: start;
                    if root.profile-party-token > 0 && root.relationship-confirm-token == 0: BarButton {
                        height: 32px; label: root.profile-party-label; clicked => { root.profile-party(root.profile-party-token); }
                    }
                    if root.profile-status != "": Text { text: root.profile-status; color: #d7dfd4; font-size: 13px; wrap: word-wrap; }
                    if root.relationship-status != "": Text { text: root.relationship-status; color: #d7dfd4; font-size: 13px; wrap: word-wrap; }
                    if root.relationship-confirm-token > 0: Text { text: root.relationship-confirm-detail; color: #f0d3a8; font-size: 13px; wrap: word-wrap; }
                    if root.relationship-confirm-token > 0: HorizontalLayout { spacing: 7px; height: 32px;
                        BarButton { label: root.relationship-cancel-label; clicked => { root.confirm-relationship(root.relationship-confirm-token, false); } }
                        BarButton { label: root.relationship-confirm-label; active: true; clicked => { root.confirm-relationship(root.relationship-confirm-token, true); } }
                    }
                    for choice in root.relationship-choices: BarButton { height: 30px; label: choice.label; clicked => { root.relationship-action(choice.token); } }
                    if root.relationship-refresh-token > 0: BarButton { height: 30px; label: root.relationship-refresh-label; clicked => { root.refresh-relationship(root.relationship-refresh-token); } }
                    if root.profile-score != "": Text { text: root.profile-score; color: #a7df76; font-size: 14px; }
                    if root.profile-about != "": Text { text: root.profile-about; color: #f5f5f5; font-size: 13px; wrap: word-wrap; }
                    if root.profile-location != "": Text { text: root.profile-location; color: #b4b8bf; font-size: 13px; wrap: word-wrap; }
                    if root.profile-history-status != "" || root.profile-history.length > 0: Text { text: root.profile-history-label; color: #f5f5f5; font-size: 14px; font-weight: 600; }
                    if root.profile-history-status != "": Text { text: root.profile-history-status; color: #b4b8bf; font-size: 12px; wrap: word-wrap; }
                    if root.profile-retry: BarButton { height: 32px; label: root.profile-retry-label; clicked => { root.retry-profile(); } }
                    for game in root.profile-history: Text { text: game; color: #e7ebe5; font-size: 13px; wrap: word-wrap; }
                }
            }
        }
        // Share the existing Guide surface and keyboard lease. The modal
        // consumes pointer input, leaving the previous pane and draft intact.
        Rectangle {
            visible: root.game-request != ""; x:frame.x; y:frame.y; width:frame.width; height:frame.height;
            border-radius:12px; border-width:1px; border-color:#44484f; background:#24262a; clip:true;
            TouchArea {}
            Rectangle { x:1px; y:1px; width:parent.width - 2px; height:52px; border-radius:11px; background:#1a1b1e;
                Image { x:13px; y:13px; width:26px; height:26px; source:root.brand; }
                Text { x:49px; width:parent.width - 96px; height:parent.height; text:root.game-heading; color:#f5f5f5; font-size:17px; font-weight:700; vertical-alignment:center; overflow:elide; }
                Rectangle { x:parent.width - 45px; y:6px; width:39px; height:39px; border-radius:8px; background:game-exit.has-hover ? #30343a : transparent;
                    accessible-label:root.cancel-label; accessible-role:button;
                    accessible-action-default => { root.game-pick(root.game-request,-1); }
                    Image { x:11px; y:11px; width:17px; height:17px; source:@image-url("../assets/icons/x.svg"); colorize:#b4b8bf; }
                    game-exit := TouchArea { enabled:root.game-enabled; clicked => { root.game-pick(root.game-request,-1); } }
                }
            }
            Rectangle { x:14px; y:65px; width:parent.width - 28px; height:34px; border-radius:8px; border-width:1px; border-color:root.typing ? #00cc6a : #44484f; background:#1a1b1e; clip:true;
                Image { x:10px; y:9px; width:16px; height:16px; source:@image-url("../assets/icons/search.svg"); colorize:#b4b8bf; }
                Text { x:35px; width:parent.width - 44px; height:parent.height; visible:game-input.text == ""; text:root.can-compose ? root.game-search-label : root.keyboard-unavailable; color:#b4b8bf; font-size:13px; vertical-alignment:center; overflow:elide; }
                game-input := TextInput { x:35px; width:parent.width - 44px; height:parent.height; color:#f5f5f5; font-size:13px; vertical-alignment:center; single-line:true; read-only:!root.typing || !root.game-enabled;
                    edited => { game-list.content-y = 0px; root.game-search(root.game-request,self.text); }
                }
                TouchArea { enabled: root.can-compose && !root.typing; clicked => { root.compose(); } }
            }
            Text { x:15px; y:106px; width:parent.width - 30px; height:24px; text:root.game-subtitle; color:#f5f5f5; font-size:14px; font-weight:600; overflow:elide; }
            game-list := Flickable { x:8px; y:135px; width:parent.width - 16px; height:max(1px,parent.height - self.y - 62px);
                content-width:self.width; content-height:max(self.height, game-note.height + root.game-choices.length * 52px);
                game-note := Text { x:7px; y:0px; width:parent.width - 14px; height:root.game-prompt == "" ? 0px : self.preferred-height + 10px; text:root.game-prompt; color:#b4b8bf; font-size:13px; wrap:word-wrap; }
                for entry[i] in root.game-choices: Rectangle {
                    y:game-note.height + i * 52px; width:parent.width; height:49px; border-radius:8px;
                    background:entry.selected ? #303640 : game-hit.has-hover ? #343840 : transparent;
                    border-width:entry.selected ? 1px : 0px; border-color:#00cc6a;
                    accessible-role:button; accessible-label:entry.person.name;
                    accessible-action-default => { root.game-pick(root.game-request,entry.index); }
                    Avatar { x:7px; y:7px; width:34px; height:34px; initials:entry.person.initials; tint:entry.person.tint; online:entry.person.online; picture:entry.person.picture; picture-loaded:entry.person.picture-loaded; }
                    Text { x:51px; y:entry.person.presence == "" ? 14px : 5px; width:parent.width - 63px; height:20px; text:entry.person.name; color:#f5f5f5; font-size:14px; font-weight:700; overflow:elide; }
                    Text { x:51px; y:25px; width:parent.width - 63px; height:18px; text:entry.person.presence; color:#b4b8bf; font-size:12px; overflow:elide; }
                    game-hit := TouchArea { enabled:root.game-enabled; clicked => { root.game-pick(root.game-request,entry.index); } }
                }
            }
            HorizontalLayout { x:14px; y:parent.height - 49px; width:parent.width - 28px; height:35px; spacing:8px;
                BarButton { label:root.game-confirm; active:true; enabled:root.game-enabled && root.game-valid; clicked => { root.game-pick(root.game-request,-2); } }
                BarButton { label:root.cancel-label; enabled:root.game-enabled; clicked => { root.game-pick(root.game-request,-1); } }
            }
        }
    }
}

#[path = "native_overlay_pad.rs"]
mod pad;

#[derive(Default)]
struct Mailbox {
    composing: bool,
    focused_at: Option<Instant>,
    pad: Option<(Instant, crate::input::PadFrame)>,
    update: Option<Panel>,
    actions: VecDeque<Action>,
    stopped: bool,
    frames: usize,
}

fn game_picker(panel: Option<&Panel>) -> bool {
    panel.is_some_and(|p| p.game_dialog.is_some())
}

pub(crate) struct Worker {
    mailbox: Arc<Mutex<Mailbox>>,
    task: Option<JoinHandle<std::result::Result<(), String>>>,
}
type DesktopSession = (String, crate::platform::guide_shortcut::ModalShortcut);
impl Worker {
    pub(crate) fn start(panel: Panel, side: Side) -> io::Result<Self> {
        Self::start_on(panel, side, DisplayCapability::Ready, None)
    }
    pub(crate) fn start_on(
        panel: Panel,
        side: Side,
        backend: DisplayCapability,
        process: Option<GuideProcess>,
    ) -> io::Result<Self> {
        Self::start_mode(panel,side,backend,process,false,None,None)
    }
    pub(crate) fn start_mode(panel:Panel,side:Side,backend:DisplayCapability,process:Option<GuideProcess>,controller:bool,permit:Option<crate::deck_guide::Permit>,desktop_session:Option<DesktopSession>)->io::Result<Self>{
        let mailbox = Arc::new(Mutex::new(Mailbox {
            update: Some(panel),
            ..Default::default()
        }));
        let render = Arc::clone(&mailbox);
        let task = thread::Builder::new()
            .name("nexus-overlay-view".into())
            .spawn(move || {
                match backend {
                    DisplayCapability::Ready => run(&render, side, process,controller,permit,desktop_session),
                    DisplayCapability::X11Ready => x11::run(&render, side, process),
                    _ => Err("No verified Guide display backend".into()),
                }
                .map_err(|error| error.to_string())
            })?;
        Ok(Self {
            mailbox,
            task: Some(task),
        })
    }
    pub(crate) fn show(&self, panel: Panel) {
        if let Ok(mut state) = self.mailbox.lock() {
            if !state.stopped {
                state.update = Some(panel);
            }
        }
    }
    pub(crate) fn actions(&self) -> VecDeque<Action> {
        self.mailbox
            .lock()
            .map(|mut s| std::mem::take(&mut s.actions))
            .unwrap_or_default()
    }
    #[cfg(test)]
    pub(crate) fn fixture_failure(presented: bool) -> Self {
        let mailbox = Arc::new(Mutex::new(Mailbox {
            frames: usize::from(presented),
            ..Default::default()
        }));
        let task =
            thread::spawn(|| Err("raw failure with a path that must never become a notice".into()));
        let deadline = Instant::now() + Duration::from_secs(1);
        while !task.is_finished() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        Self {
            mailbox,
            task: Some(task),
        }
    }
    #[cfg(test)]
    pub(crate) fn fixture_mapped() -> Self {
        Self::fixture_opening(1)
    }
    #[cfg(test)]
    pub(crate) fn fixture_opening(frames: usize) -> Self {
        let mailbox = Arc::new(Mutex::new(Mailbox {
            frames,
            ..Default::default()
        }));
        let state = Arc::clone(&mailbox);
        let task = thread::spawn(move || {
            while state.lock().is_ok_and(|s| !s.stopped) {
                thread::park_timeout(Duration::from_millis(10));
            }
            Ok(())
        });
        Self { mailbox, task: Some(task) }
    }
    #[cfg(test)]
    pub(crate) fn fixture_action(&self, action: Action) {
        push_action(&self.mailbox, action);
    }
    pub(crate) fn composing(&self)->bool { self.deck_ready() && self.mailbox.lock().is_ok_and(|s|s.composing) }
    pub(crate) fn deck_ready(&self) -> bool {
        self.mapped() && self.mailbox.lock().is_ok_and(|s|s.focused_at.is_some_and(|t|t.elapsed()<Duration::from_millis(300)))
    }
    pub(crate) fn pad_input(&self, sample:&crate::input::PadFrame) {
        if let Ok(mut state)=self.mailbox.lock() {
            if !state.stopped {state.pad=Some((Instant::now(),sample.clone()));}
        }
    }
    pub(crate) fn mapped(&self) -> bool {
        self.was_presented() && !self.stopping() && !self.finished()
    }
    pub(crate) fn was_presented(&self) -> bool {
        self.frames() > 0
    }
    fn frames(&self) -> usize {
        self.mailbox.lock().map(|state| state.frames).unwrap_or(0)
    }
    pub(crate) fn stopping(&self) -> bool {
        self.mailbox
            .lock()
            .map(|state| state.stopped)
            .unwrap_or(true)
    }
    pub(crate) fn stop(&self) {
        if let Ok(mut state) = self.mailbox.lock() {
            state.stopped = true;
            state.update = None;
            state.actions.clear();
        }
    }
    pub(crate) fn finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub(crate) fn reap(mut self) -> std::result::Result<(), String> {
        self.task
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err("Overlay rendering stopped unexpectedly".into()))
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

struct SoftwarePlatform(Rc<MinimalSoftwareWindow>);
impl Platform for SoftwarePlatform {
    fn create_window_adapter(&self) -> std::result::Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

// The window runs on its own Slint thread, just like the production overlay.
#[cfg(test)]
pub(crate) fn fixture_press_incoming(panel: Panel) -> Option<i32> {
    thread::spawn(move || {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        apply_panel(&view, &panel, None);
        assert_eq!(view.get_accept_label(), panel.accept_label);
        let pressed = Rc::new(Cell::new(None));
        let result = pressed.clone();
        view.on_accept_incoming(move |token| result.set(Some(token)));
        // Primary Friends pane, first incoming row, Join button.
        let position = LogicalPosition::new(265., 177.);
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button: PointerEventButton::Left },
            WindowEvent::PointerReleased { position, button: PointerEventButton::Left },
        ] {
            view.window().dispatch_event(event);
        }
        pressed.get()
    }).join().unwrap()
}

struct Layer {
    surface: wl_surface::WlSurface,
    role: zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    size: Option<(u32, u32)>,
    requested_width: u32,
    requested_height: u32,
    buffers: Vec<wl_buffer::WlBuffer>,
    resized: bool,
    frame_pending: bool,
    frames: usize,
}
impl Drop for Layer {
    fn drop(&mut self) {
        // Remove the layer role before destroying its surface. No reserve zone
        // or desktop setting remains when this owner hides or exits.
        self.role.destroy();
        self.surface.destroy();
        for buffer in self.buffers.drain(..) {
            buffer.destroy();
        }
    }
}

struct Host {
    notice_pointer: Option<notice::CardPointer>,
    layer: Option<Layer>,
    pointer: Option<wl_pointer::WlPointer>,
    pointer_position: Option<LogicalPosition>,
    enter_serial: Option<u32>,
    controller:bool,
    drag_anchor: Option<LogicalPosition>,
    drag_delta: Option<(i32, i32)>,
    movable: bool,
    window: Rc<MinimalSoftwareWindow>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keymap: Option<keyboard::Keyboard>,
    keyboard_focused: bool,
    wants_keyboard: bool,
    cursor: Option<wl_surface::WlSurface>,
    closed: bool,
    dismiss: bool,
    keyboard_entered: bool,
    escape_close: Option<u32>,
    left_pressed: bool,
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for Host {
    fn event(
        host: &mut Self,
        role: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(layer) = host.layer.as_mut().filter(|layer| &layer.role == role) else {
            return;
        };
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                role.ack_configure(serial);
                layer.resized = true;
                layer.size = Some((
                    if width == 0 {
                        layer.requested_width
                    } else {
                        width
                    },
                    if height == 0 {
                        layer.requested_height
                    } else {
                        height
                    },
                ));
            }
            zwlr_layer_surface_v1::Event::Closed => host.closed = true,
            _ => {}
        }
    }
}
impl Dispatch<wl_callback::WlCallback, wl_surface::WlSurface> for Host {
    fn event(
        host: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        surface: &wl_surface::WlSurface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(layer) = host
            .layer
            .as_mut()
            .filter(|layer| &layer.surface == surface)
        {
            layer.frame_pending = false;
            layer.frames = layer.frames.saturating_add(1);
        }
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for Host {
    fn event(
        host: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) {
                if host.pointer.is_none() {
                    host.pointer = Some(seat.get_pointer(qh, ()));
                }
            } else if let Some(pointer) = host.pointer.take() {
                if pointer.version() >= 3 {
                    pointer.release();
                }
                if let Some(card) = &mut host.notice_pointer {
                    card.leave();
                    card.button(false);
                } else { host.cancel_pointer(); }
            }
            if host.notice_pointer.is_none() && caps.contains(wl_seat::Capability::Keyboard) {
                if host.keyboard.is_none() {
                    host.keyboard = Some(seat.get_keyboard(qh, ()));
                }
            } else if let Some(keyboard) = host.keyboard.take() {
                if keyboard.version() >= 3 {
                    keyboard.release();
                }
                host.keymap = None;
                host.leave_keyboard();
            }
        }
    }
}
impl Host {
    fn input_mode(&mut self,controller:bool){
        if self.controller==controller{return;}
        self.controller=controller;
        if let (Some(serial),Some(pointer))=(self.enter_serial,&self.pointer){
            pointer.set_cursor(serial,if controller{None}else{self.cursor.as_ref()},1,1);
        }
        if controller{self.window.window().dispatch_event(WindowEvent::PointerExited);}
        self.window.window().request_redraw();
    }
    fn cancel_pointer(&mut self) {
        self.enter_serial=None;
        self.pointer_position = None;
        self.drag_anchor = None;
        self.drag_delta = None;
        self.left_pressed = false;
        self.window
            .window()
            .dispatch_event(WindowEvent::PointerExited);
    }
    fn stop_typing(&mut self) {
        self.wants_keyboard = false;
        if let Some(map) = &self.keymap {
            map.reset();
        }
    }
    fn leave_keyboard(&mut self) {
        self.stop_typing();
        self.keyboard_focused = false;
        self.escape_close = None;
        self.window
            .window()
            .dispatch_event(WindowEvent::WindowActiveChanged(false));
    }
    fn key(&mut self, key: u32, pressed: bool) {
        if !pressed {
            if self.escape_close == Some(key) {
                self.escape_close = None;
                self.dismiss = true;
            }
            return;
        }
        // evdev KEY_ESC must also work without a usable compose map.
        let press = match &self.keymap {
            Some(map) => map.press(key),
            None if key == 1 => Some(keyboard::Press::Escape),
            _ => None,
        };
        match press {
            Some(keyboard::Press::Text(text)) if self.wants_keyboard => {
                self.window.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                self.window.window().dispatch_event(WindowEvent::KeyReleased { text });
            }
            Some(keyboard::Press::Escape) if self.wants_keyboard => self.stop_typing(),
            Some(keyboard::Press::Escape) => self.escape_close = Some(key),
            _ => {}
        }
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for Host {
    fn event(
        host: &mut Self,
        device: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if host.keyboard.as_ref() != Some(device) {
            return;
        }
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                host.keymap = (1..=2 * 1024 * 1024)
                    .contains(&size)
                    .then(|| {
                        let mut bytes = vec![0; size as usize];
                        File::from(fd).read_exact_at(&mut bytes, 0).ok()?;
                        keyboard::Keyboard::new(bytes)
                    })
                    .flatten();
                if host.keymap.is_none() {
                    // Keymap decoding and compositor focus are independent.
                    host.stop_typing();
                }
            }
            wl_keyboard::Event::Keymap { .. } => {
                host.keymap = None;
                host.stop_typing();
            }
            wl_keyboard::Event::Enter { surface, .. }
                if host.layer.as_ref().is_some_and(|l| l.surface == surface) =>
            {
                host.keyboard_focused = true;
                host.keyboard_entered = true;
                host.window
                    .window()
                    .dispatch_event(WindowEvent::WindowActiveChanged(true));
            }
            wl_keyboard::Event::Leave { surface, .. }
                if host.layer.as_ref().is_some_and(|l| l.surface == surface) =>
            {
                host.leave_keyboard();
                // A shell popup or deliberate switch must not leave a visible,
                // inactive Guide on top of the desktop with no close route.
                if host.keyboard_entered {
                    host.dismiss = true;
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } if host.keyboard_focused => {
                if let Some(map) = &host.keymap {
                    map.modifiers(mods_depressed, mods_latched, mods_locked, group);
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } if host.keyboard_focused => host.key(key, true),
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Released),
                ..
            } if host.keyboard_focused => host.key(key, false),
            _ => {}
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, ()> for Host {
    fn event(
        host: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if host.pointer.as_ref() != Some(pointer) || host.layer.is_none() {
            return;
        }
        if let Some(card) = &mut host.notice_pointer {
            match event {
                wl_pointer::Event::Enter { serial,surface,surface_x,surface_y,.. }
                    if host.layer.as_ref().is_some_and(|l|l.surface==surface) => {
                        if let Some(cursor)=&host.cursor {pointer.set_cursor(serial,Some(cursor),1,1);}
                        card.leave();
                        card.motion(surface_x,surface_y);
                    }
                wl_pointer::Event::Leave {..} => card.leave(),
                wl_pointer::Event::Motion {surface_x,surface_y,..} => card.motion(surface_x,surface_y),
                wl_pointer::Event::Button {button,state,..} => card.wayland_button(button,state),
                _ => {}
            }
            return;
        }
        if host.controller && host.pointer_position.is_some() && match &event {
            wl_pointer::Event::Motion{surface_x,surface_y,..}=>host.pointer_position.is_some_and(|p|(p.x-*surface_x as f32).abs()>0.5 || (p.y-*surface_y as f32).abs()>0.5),
            wl_pointer::Event::Button{..}|wl_pointer::Event::Axis{..}=>true,
            _=>false,
        } {host.input_mode(false);}
        let window = host.window.window();
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
                ..
            } if host
                .layer
                .as_ref()
                .is_some_and(|layer| layer.surface == surface) =>
            {
                host.enter_serial=Some(serial);
                pointer.set_cursor(serial,if host.controller {None}else{host.cursor.as_ref()},1,1);
                let position = LogicalPosition::new(surface_x as f32, surface_y as f32);
                host.pointer_position = Some(position);
                if !host.controller {window.dispatch_event(WindowEvent::PointerMoved { position });}
            }
            wl_pointer::Event::Leave { surface, .. }
                if host
                    .layer
                    .as_ref()
                    .is_some_and(|layer| layer.surface == surface) =>
            {
                host.cancel_pointer();
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } if host.pointer_position.is_some() && !host.controller => {
                let position = LogicalPosition::new(surface_x as f32, surface_y as f32);
                host.pointer_position = Some(position);
                if let Some(anchor) = host.drag_anchor {
                    host.drag_delta = Some((
                        (position.x - anchor.x).round() as i32,
                        (position.y - anchor.y).round() as i32,
                    ));
                } else {
                    window.dispatch_event(WindowEvent::PointerMoved { position });
                }
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                if let Some(position) = host.pointer_position {
                    let (delta_x, delta_y) = if axis == wl_pointer::Axis::VerticalScroll {
                        (0.0, -value as f32)
                    } else {
                        (-value as f32, 0.0)
                    };
                    window.dispatch_event(WindowEvent::PointerScrolled {
                        position,
                        delta_x,
                        delta_y,
                    });
                }
            }
            wl_pointer::Event::Button {
                button: 0x110,
                state: WEnum::Value(state),
                ..
            } => {
                if let Some(position) = host.pointer_position {
                    let button = PointerEventButton::Left;
                    match state {
                        wl_pointer::ButtonState::Pressed if !host.left_pressed => {
                            host.left_pressed = true;
                            let width = host
                                .layer
                                .as_ref()
                                .and_then(|layer| layer.size)
                                .map_or(WIDTH, |s| s.0);
                            if host.movable && drag_zone(width, position) {
                                host.drag_anchor = Some(position);
                            } else {
                                window.dispatch_event(WindowEvent::PointerPressed {
                                    position,
                                    button,
                                });
                            }
                        }
                        wl_pointer::ButtonState::Released
                            if std::mem::take(&mut host.left_pressed) =>
                        {
                            if host.drag_anchor.take().is_none() {
                                window.dispatch_event(WindowEvent::PointerReleased {
                                    position,
                                    button,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

delegate_noop!(Host: ignore wl_compositor::WlCompositor);
delegate_noop!(Host: ignore wl_shm::WlShm);
delegate_noop!(Host: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Host: ignore wl_surface::WlSurface);
delegate_noop!(Host: ignore wl_region::WlRegion);
impl Dispatch<wl_buffer::WlBuffer, ()> for Host {
    fn event(
        host: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_buffer::Event::Release) {
            if let Some(layer) = &mut host.layer {
                if let Some(index) = layer.buffers.iter().position(|item| item == buffer) {
                    layer.buffers.swap_remove(index).destroy();
                }
            }
        }
    }
}
delegate_noop!(Host: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);

fn layout(width: u32, height: u32) -> io::Result<(usize, i32)> {
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unsupported overlay surface size",
        ));
    }
    Ok(((width * height) as usize, (width * 4) as i32))
}

// wl_shm ARGB8888 denotes native-endian 0xAARRGGBB, with premultiplied alpha.
fn argb(pixel: PremultipliedRgbaColor) -> [u8; 4] {
    u32::from_be_bytes([pixel.alpha, pixel.red, pixel.green, pixel.blue]).to_ne_bytes()
}

fn draw(
    host: &mut Host,
    shm: &wl_shm::WlShm,
    compositor: &wl_compositor::WlCompositor,
    qh: &QueueHandle<Host>,
    side: Side,
    chat: bool,
    navigation: &pad::Navigation,
    permit: &mut Option<crate::deck_guide::Permit>,
) -> Result<()> {
    let Some(layer) = host
        .layer
        .as_mut()
        .filter(|layer| !layer.frame_pending && layer.buffers.len() < 2)
    else {
        return Ok(());
    };
    let Some((width, height)) = layer.size else {
        return Ok(());
    };
    let (pixels_len, stride) = layout(width, height)?;
    if layer.resized {
        host.window.set_size(PhysicalSize::new(width, height));
        host.window.window().request_redraw();
        layer.resized = false;
    }
    let mut data = None;
    host.window.draw_if_needed(|renderer| {
        let mut pixels = vec![PremultipliedRgbaColor::default(); pixels_len];
        renderer.render(&mut pixels, width as usize);
        data = Some(pixels);
    });
    let Some(pixels) = data else { return Ok(()) };
    if layer.frames == 0 && (pixels[0].alpha != 0 || !pixels.iter().any(|pixel| pixel.alpha == 255))
    {
        return Err("Nexus Overlay frame lacks its transparent border or opaque content".into());
    }
    let mut bytes: Vec<_> = pixels.iter().flat_map(|pixel| argb(*pixel)).collect();
    if host.controller {navigation.paint(&mut bytes,width,height);}
    let mut fd = File::from(memfd_create(
        c"nexus-overlay",
        MemFdCreateFlag::MFD_CLOEXEC,
    )?);
    fd.write_all(&bytes)?;
    let pool = shm.create_pool(fd.as_fd(), bytes.len() as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        stride,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    pool.destroy();
    let region = compositor.create_region(qh, ());
    // A passive surface supplies an empty region, not None (which would
    // make the entire surface receive pointer input).
    if host.cursor.is_some() {
        for (x, y, width, height) in input_rects(width, height, side, chat) {
            region.add(x, y, width, height);
        }
    }
    layer.surface.set_input_region(Some(&region));
    region.destroy();
    layer.surface.attach(Some(&buffer), 0, 0);
    layer.surface.damage(0, 0, width as i32, height as i32);
    layer.surface.frame(qh, layer.surface.clone());
    if permit.take().is_some_and(|p|!p.verify()) {return Err("Desktop game lost focus before first frame".into());}
    layer.surface.commit();
    layer.buffers.push(buffer);
    layer.frame_pending = true;
    Ok(())
}

fn dispatch(queue: &mut EventQueue<Host>, host: &mut Host) -> Result<()> {
    queue.dispatch_pending(host)?;
    queue.flush()?;
    if let Some(guard) = queue.prepare_read() {
        let mut fds = [PollFd::new(guard.connection_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, 30u16) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => {}
            Ok(_) => {
                guard.read()?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    queue.dispatch_pending(host)?;
    Ok(())
}

fn input_rects(w: u32, h: u32, _side: Side, _chat: bool) -> Vec<(i32, i32, i32, i32)> {
    // Only the visible card is interactive; keep all transparent outer margins passive.
    if w <= 8 || h <= 62 { return Vec::new(); }
    vec![(4, 6, w as i32 - 8, h as i32 - 13)]
}

fn push_action(mailbox: &Mutex<Mailbox>, action: Action) {
    const MAX_ACTIONS: usize = 12;
    if let Ok(mut state) = mailbox.lock() {
        if state.stopped {
            return;
        }
        if let Action::GameSearch(id, _) = &action {
            if matches!(state.actions.back(),Some(Action::GameSearch(last,_)) if id==last) {
                *state.actions.back_mut().unwrap() = action;
                return;
            }
        }
        if let Action::EditRecipient(visit, _) = &action {
            if matches!(state.actions.back(),Some(Action::EditRecipient(last,_)) if visit==last) {
                *state.actions.back_mut().unwrap() = action;
                return;
            }
        }
        if state.actions.len() < MAX_ACTIONS {
            state.actions.push_back(action);
        }
    }
}

fn set_brand(view: &GuideView) {
    if let Ok(art) = image::load_from_memory(include_bytes!("../assets/icon.png")) {
        let art = art.resize_exact(26, 26, image::imageops::FilterType::Lanczos3).to_rgba8();
        let pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            art.as_raw(),
            art.width(),
            art.height(),
        );
        view.set_brand(slint::Image::from_rgba8(pixels));
    }
}

fn friend(person: &Person) -> FriendRow {
    let initials: String = person
        .name
        .split_whitespace()
        .take(2)
        .filter_map(|part| part.chars().next())
        .flat_map(char::to_uppercase)
        .take(2)
        .collect();
    let palette = [
        (75, 96, 115),
        (104, 75, 101),
        (109, 85, 51),
        (56, 101, 86),
        (81, 84, 116),
    ];
    let seed = person.name.bytes().fold(0usize, |hash, b| {
        hash.wrapping_mul(31).wrapping_add(b as usize)
    });
    let (r, g, b) = palette[seed % palette.len()];
    FriendRow {
        token: person.token,
        name: person.name.as_str().into(),
        presence: person.presence.as_str().into(),
        online: person.online,
        initials: initials.into(),
        tint: slint::Color::from_rgb_u8(r, g, b),
        picture: slint::Image::default(),
        picture_loaded: false,
        ..Default::default()
    }
}

/// Friends rows in the primary roster only. Alternate directories reuse the
/// same `FriendRow` type from their own token space, so the decoded picture is
/// attached here from the panel map and never leaked to them.
fn roster(person: &Person, pictures: &std::collections::HashMap<i32, AvatarPixels>, size:u32) -> FriendRow {
    let mut row = friend(person);
    if let Some(pixels) = pictures.get(&person.token) {
        row.picture = pixels.portrait(size);
        row.picture_loaded = true;
    }
    row
}

fn apply_panel(view: &GuideView, panel: &Panel, previous: Option<&Panel>) {
    view.set_party_available(panel.party.available);
    view.set_party_open(panel.party.open);
    view.set_party_title(panel.party.title.as_str().into());
    view.set_party_status(panel.party.status.as_str().into());
    view.set_party_detail(panel.party.detail.as_str().into());
    view.set_party_members_title(panel.party.members_title.as_str().into());
    view.set_dock(panel.party.available && panel.party.dock && panel.party.input_note.is_none()
        && panel.recipient.visit == 0 && panel.profile.is_none());
    view.set_invitations_title(panel.party.invitations_title.as_str().into());
    view.set_inputs_open(panel.party.input_note.is_some());
    view.set_input_title(panel.party.input_title.as_str().into());
    view.set_input_note(panel.party.input_note.as_deref().unwrap_or_default().into());
    if previous.is_none_or(|old| old.party.actions != panel.party.actions || old.party.dock != panel.party.dock) {
        let mut dock = vec![];
        let mut header = vec![];
        let mut body = vec![];
        let members = panel.party.actions.iter().filter(|row| !row.member_name.is_empty()).count();
        view.set_member_count(members as i32);
        let mut refresh = PartyRow::default();
        let mut local = PartyRow::default();
        local.portrait = friend(&Person { token:0, name:String::new(), presence:String::new(), online:false });
        let unique_self = panel.party.actions.iter().filter(|row| row.is_self).count() == 1;
        for row in &panel.party.actions {
            let mut portrait = friend(&Person { token:row.token, name:if row.inviter.is_empty() {row.member_name.clone()} else {row.inviter.clone()}, presence:String::new(),online:false });
            if let Some(pic) = row.picture.as_ref() {
                portrait.picture = pic.portrait(if row.inviter.is_empty() {34} else {32});
                portrait.picture_loaded = true;
            }
            let item = PartyRow {
                token: row.token, label: row.label.as_str().into(), enabled: row.enabled,
                member_role:row.member_role.as_str().into(), member_name: row.member_name.as_str().into(), member_detail: row.member_detail.as_str().into(),
                control: row.control.as_str().into(), checked:row.checked, speaking:row.speaking, portrait,
                dismiss:row.dismiss.as_ref().map_or(0,|r|r.0), dismiss_label:row.dismiss.as_ref().map_or("",|r|r.1.as_str()).into(),
            };
            if unique_self && row.is_self && !row.member_name.is_empty() && row.inviter.is_empty() {
                local = item.clone();
                if let Some(pic) = row.picture.as_ref() { local.portrait.picture = pic.portrait(32); }
            }
            match row.control.as_str() {
                "mic" | "audio" | "settings" | "leave" if panel.party.dock => dock.push(item),
                "refresh" if members > 0 => refresh = item,
                "settings" | "refresh" | "choose" => header.push(item),
                "invite-dismiss" => (),
                _ => body.push(item),
            }
        }
        dock.sort_by_key(|r| match r.control.as_str() { "mic" => 0, "audio" => 1, "settings" => 2, _ => 3 });
        body.sort_by_key(|r| if r.control == "invite-accept" {2} else if !r.member_name.is_empty() {1} else {0});
        view.set_review_recipient(body.iter().any(|r| r.control == "send-friend"));
        view.set_refresh_action(refresh);
        local.speaking &= dock.iter().any(|r| r.control == "mic" && r.checked);
        view.set_local_member(local);
        view.set_dock_actions(crate::ui::models::sync_control_rows(view.get_dock_actions(),dock,|a,b| a.token == b.token && a.control == b.control));
        view.set_header_actions(crate::ui::models::sync_control_rows(view.get_header_actions(),header,|a,b| a.token == b.token && a.control == b.control));
        view.set_party_actions(crate::ui::models::sync_control_rows(view.get_party_actions(),body,|a,b| a.token == b.token && a.dismiss == b.dismiss && a.control == b.control));
    }
    let recipient = &panel.recipient;
    if previous.is_none_or(|old| old.recipient.visit != recipient.visit) {
        view.set_recipient_query("".into());
    }
    view.set_recipient_visit(recipient.visit);
    view.set_recipient_profile_picker(recipient.profile_picker);
    view.set_recipient_party_picker(recipient.party_picker);
    view.set_party_picker_title(recipient.party_title.as_str().into());
    view.set_recipient_profile_title(recipient.profile_title.as_str().into());
    view.set_recipient_search_available(recipient.search_available);
    view.set_recipient_busy(recipient.busy);
    view.set_recipient_title(recipient.title.as_str().into());
    view.set_recipient_back(recipient.back.as_str().into());
    view.set_recipient_placeholder(recipient.placeholder.as_str().into());
    view.set_recipient_search(recipient.search.as_str().into());
    view.set_recipient_status(recipient.status.as_str().into());
    if previous.is_none_or(|old| old.recipient.people != recipient.people) {
        view.set_recipient_people(ModelRc::new(VecModel::from(
            recipient.people.iter().map(friend).collect::<Vec<_>>(),
        )));
    }
    let directory = &panel.directory;
    view.set_directory_available(directory.available);
    view.set_directory_index(directory.index);
    view.set_directory_status(directory.status.as_str().into());
    view.set_directory_refresh(directory.refresh);
    view.set_directory_refresh_label(directory.refresh_label.as_str().into());
    if previous.is_none_or(|old| old.directory.people != directory.people) {
        view.set_directory_people(ModelRc::new(VecModel::from(
            directory.people.iter().map(friend).collect::<Vec<_>>(),
        )));
    }
    if previous.is_none_or(|old| old.directory.labels != directory.labels) {
        view.set_directory_labels(ModelRc::new(VecModel::from(
            directory
                .labels
                .iter()
                .map(|label| slint::SharedString::from(label.as_str()))
                .collect::<Vec<_>>(),
        )));
    }
    view.set_inbox_available(panel.inbox.available);
    view.set_inbox_open(panel.inbox.open);
    view.set_unread(if panel.inbox.open { panel.inbox.rows.iter().any(|r|r.unread) } else { panel.inbox.unread_hint });
    view.set_inbox_status(panel.inbox.status.as_str().into());
    view.set_unread_label(panel.inbox.unread_label.as_str().into());
    view.set_inbox_retry(panel.inbox.retry);
    view.set_inbox_retry_label(panel.inbox.retry_label.as_str().into());
    if previous.is_none_or(|old| old.inbox.rows != panel.inbox.rows || old.inbox_pictures != panel.inbox_pictures) {
        view.set_unread_count(panel.inbox.rows.iter().filter(|r|r.unread).count() as i32);
        view.set_inbox_rows(crate::ui::models::sync_control_rows(view.get_inbox_rows(),
            panel
                .inbox
                .rows
                .iter()
                .map(|row| ConversationRow {
                    portrait: roster(&Person {token:row.token, name:row.name.clone(),presence:String::new(),online:false},&panel.inbox_pictures,36),
                    token: row.token,
                    name: row.name.as_str().into(),
                    time: row.time.as_str().into(),
                    preview: row.preview.as_str().into(),
                    unread: row.unread,
                })
                .collect(), |a,b| a.token == b.token));
    }
    view.set_profile_available(panel.profile_available);
    view.set_profile_open(panel.profile.is_some());
    let profile_party = panel
        .profile
        .as_ref()
        .and_then(|profile| profile.party.as_ref());
    view.set_profile_party_token(profile_party.map_or(0, |(token, _)| *token));
    view.set_profile_party_label(
        profile_party
            .map(|(_, label)| label.as_str())
            .unwrap_or_default()
            .into(),
    );
    let relation = panel.profile.as_ref().map(|profile| &profile.relationship);
    if previous
        .is_none_or(|old| old.profile.as_ref().map(|profile| &profile.relationship) != relation)
    {
        let empty = RelationshipPanel::default();
        let relation = relation.unwrap_or(&empty);
        view.set_relationship_status(relation.status.as_str().into());
        view.set_relationship_confirm_token(relation.confirm_token);
        view.set_relationship_confirm_label(relation.confirm_label.as_str().into());
        view.set_relationship_confirm_detail(relation.confirm_detail.as_str().into());
        view.set_relationship_cancel_label(relation.cancel_label.as_str().into());
        view.set_relationship_refresh_token(relation.refresh_token);
        view.set_relationship_refresh_label(relation.refresh_label.as_str().into());
        view.set_relationship_choices(ModelRc::new(VecModel::from(
            relation
                .choices
                .iter()
                .map(|row| RelationshipRow {
                    token: row.token,
                    label: row.label.as_str().into(),
                })
                .collect::<Vec<_>>(),
        )));
    }
    view.set_profile_title(panel.profile_title.as_str().into());
    view.set_profile_label(panel.profile_label.as_str().into());
    view.set_profile_back_label(panel.profile_back_label.as_str().into());
    view.set_profile_retry_label(panel.profile_retry_label.as_str().into());
    view.set_profile_history_label(panel.profile_history_label.as_str().into());
    if previous.is_none_or(|old| old.profile != panel.profile) {
        if let Some(profile) = &panel.profile {
            view.set_profile_person(friend(&profile.person));
            view.set_profile_status(profile.status.as_str().into());
            view.set_profile_score(profile.score.as_str().into());
            view.set_profile_about(profile.about.as_str().into());
            view.set_profile_location(profile.location.as_str().into());
            view.set_profile_history_status(profile.history_status.as_str().into());
            view.set_profile_retry(profile.retry);
            view.set_profile_history(ModelRc::new(VecModel::from(
                profile
                    .history
                    .iter()
                    .map(|s| slint::SharedString::from(s.as_str()))
                    .collect::<Vec<_>>(),
            )));
        } else {
            view.set_profile_person(FriendRow::default());
            view.set_profile_status("".into());
            view.set_profile_score("".into());
            view.set_profile_about("".into());
            view.set_profile_location("".into());
            view.set_profile_history_status("".into());
            view.set_profile_retry(false);
            view.set_profile_history(ModelRc::default());
        }
    }
    view.set_heading(panel.heading.as_str().into());
    view.set_close_label(panel.close_label.as_str().into());
    view.set_binding(panel.binding.as_str().into());
    view.set_summary(panel.summary.as_str().into());
    view.set_chat_label(panel.chat_label.as_str().into());
    view.set_message_label(panel.message_label.as_str().into());
    view.set_invite_label(panel.invite_label.as_str().into());
    view.set_invite_reason(panel.invite_reason.as_str().into());
    view.set_chat_invite_reason(panel.chat_invite_reason.as_str().into());
    view.set_invite_enabled(panel.invite_enabled);
    view.set_chat_invite_enabled(panel.chat_invite_enabled);
    view.set_compose_label(panel.compose_label.as_str().into());
    view.set_send_label(panel.send_label.as_str().into());
    view.set_keyboard_unavailable(panel.keyboard_unavailable.as_str().into());
    view.set_selected(panel.selected);
    view.set_chat_available(panel.chat_available);
    if previous.is_none_or(|old| {
        old.people != panel.people || old.friend_pictures != panel.friend_pictures || old.friend_invites != panel.friend_invites
    }) {
        let mut actions = 0;
        view.set_people(crate::ui::models::sync_control_rows(view.get_people(),
            panel
                .people
                .iter()
                .map(|person| {
                    let mut row = roster(person, &panel.friend_pictures,34);
                    row.actions_above = actions;
                    if let Some(offer) = panel.friend_invites.get(&person.token) {
                        row.presence = offer.detail.as_str().into();
                        row.pinned = true; row.offer = offer.token; row.can_join = offer.enabled;
                        if offer.token > 0 { actions += 1; }
                    }
                    row
                }).collect(), |a,b| a.token == b.token && a.pinned==b.pinned && a.offer==b.offer && a.can_join==b.can_join));
        view.set_action_count(actions);
    }
    view.set_incoming_title(panel.incoming_title.as_str().into());
    view.set_accept_label(panel.accept_label.as_str().into());
    view.set_incoming_failure(panel.incoming_failure.as_str().into());
    if previous.is_none_or(|old| old.incoming != panel.incoming || old.friend_invites != panel.friend_invites) {
        view.set_incoming(ModelRc::new(VecModel::from(
            panel
                .incoming
                .iter()
                .filter(|offer| !panel.friend_invites.values().any(|pin|pin.token==offer.token))
                .map(|offer| IncomingRow {
                    token: offer.token,
                    title: offer.title.as_str().into(),
                    detail: offer.detail.as_str().into(),
                    enabled: offer.enabled,
                })
                .collect::<Vec<_>>(),
        )));
    }
    if previous.is_none_or(|old| old.chat_incoming != panel.chat_incoming) {
        view.set_chat_incoming(ModelRc::new(VecModel::from(panel.chat_incoming.iter().map(|offer| IncomingRow {
            token: offer.token, title: offer.title.as_str().into(), detail: offer.detail.as_str().into(), enabled: offer.enabled,
        }).collect::<Vec<_>>())));
    }
    view.set_cancel_label(panel.cancel_label.as_str().into());
    if previous.is_none_or(|old| old.game_dialog != panel.game_dialog || old.friend_pictures != panel.friend_pictures) {
        let empty = GameDialog::default();
        let dialog = panel.game_dialog.as_ref().unwrap_or(&empty);
        view.set_game_request(dialog.id.as_str().into());
        view.set_game_heading(dialog.heading.as_str().into());
        view.set_game_prompt(dialog.prompt.as_str().into());
        view.set_game_subtitle(dialog.subtitle.as_str().into());
        view.set_game_search_label(dialog.search.as_str().into());
        view.set_game_confirm(dialog.confirm.as_str().into());
        view.set_game_enabled(dialog.enabled);
        view.set_game_valid(dialog.valid);
        view.set_game_choices(ModelRc::new(VecModel::from(dialog.people.iter().map(|(index, person, selected)| GameChoice {
            index: *index, person: roster(person, &panel.friend_pictures, 34), selected: *selected,
        }).collect::<Vec<_>>())));
    }
    view.set_outgoing_failure(panel.outgoing_failure.as_str().into());
    if previous.is_none_or(|old| old.recipients != panel.recipients) {
        view.set_recipients(ModelRc::new(VecModel::from(
            panel
                .recipients
                .iter()
                .map(|label| label.as_str().into())
                .collect::<Vec<slint::SharedString>>(),
        )));
    }
    if previous.is_none_or(|old| old.outgoing != panel.outgoing) {
        view.set_outgoing(ModelRc::new(VecModel::from(
            panel
                .outgoing
                .iter()
                .map(|r| OutgoingRow {
                    token: r.token,
                    title: r.title.as_str().into(),
                    phase: r.phase.as_str().into(),
                    choosing: r.choosing,
                    can_choose: r.can_choose,
                    can_send: r.can_send,
                    can_cancel: r.can_cancel,
                    recipient: r.recipient.as_str().into(),
                    send_label: r.send_label.as_str().into(),
                })
                .collect::<Vec<_>>(),
        )));
    }
    let old_chat = previous.and_then(|panel| panel.chat.as_ref());
    let chat = panel.chat.as_ref();
    let avatar = chat.and_then(|chat| chat.avatar.as_ref());
    if avatar != old_chat.and_then(|chat| chat.avatar.as_ref()) {
        view.set_peer_picture(avatar.map(|pic|pic.portrait(35)).unwrap_or_default());
        view.set_peer_picture_loaded(avatar.is_some());
    }
    if chat.map(|c| (c.token, c.visit, c.sent)) != old_chat.map(|c| (c.token, c.visit, c.sent)) {
        view.set_draft("".into());
    }
    view.set_chat_open(chat.is_some() && panel.profile.is_none() && panel.party.input_note.is_none());
    if let Some(chat) = chat {
        view.set_peer(friend(&Person {
            token: chat.token,
            name: chat.name.clone(),
            presence: chat.presence.clone(),
            online: chat.online,
        }));
        view.set_status(chat.status.as_str().into());
        view.set_sending(chat.sending);
        if old_chat.is_none_or(|old| old.token != chat.token || old.messages != chat.messages) {
            let rows: Vec<_> = chat
                .messages
                .iter()
                .map(|row| ChatRow {
                        author: row.author.as_str().into(),
                        message: row.text.as_str().into(),
                        time: row.time.as_str().into(),
                        mine: row.mine,
                })
                .collect();
            view.set_messages(ModelRc::new(VecModel::from(rows)));
        }
        if old_chat.is_none_or(|old| old.token != chat.token || old.visit != chat.visit || old.messages.is_empty() && !chat.messages.is_empty()) {
            view.invoke_scroll_end();
        }
    } else {
        view.set_messages(ModelRc::default());
        view.set_sending(false);
    }
    let pinned = |p:&Panel| p.friend_invites.values().any(|r| r.token == panel.reveal_invite);
    if panel.reveal_invite > 0 && panel.incoming.iter().any(|r| r.token == panel.reveal_invite)
        && previous.is_none_or(|old| old.reveal_epoch != panel.reveal_epoch || pinned(old) != pinned(panel)
            || !old.incoming.iter().any(|r|r.token == panel.reveal_invite)) {
        view.invoke_reveal_invitation(pinned(panel));
    }
}

const CURSOR_SIZE:i32 = 18;
fn arrow_pixels() -> Vec<u8> {
    // Stable arrow on compositors without a cursor-shape manager. The game
    // may have left the previously focused surface with a hidden cursor.
    const SIZE: i32 = CURSOR_SIZE;
    let mut bytes = Vec::new();
    for y in 0..SIZE {
        for x in 0..SIZE {
            let ink = (1..=13).contains(&y) && (1..=y.min(10)).contains(&x);
            let tail = (9..=16).contains(&y) && (4 + (y - 9) / 3..=7 + (y - 9) / 3).contains(&x);
            let white = (3..=11).contains(&y) && (2..=(y - 1).min(9)).contains(&x);
            let pixel: u32 = if white {
                0xffffffff
            } else if ink || tail {
                0xff141414
            } else {
                0
            };
            bytes.extend(pixel.to_ne_bytes());
        }
    }
    bytes
}
fn arrow_cursor(
    shm: &wl_shm::WlShm,
    compositor: &wl_compositor::WlCompositor,
    qh: &QueueHandle<Host>,
) -> Result<wl_surface::WlSurface> {
    const SIZE:i32 = CURSOR_SIZE;
    let bytes=arrow_pixels();
    let mut fd = File::from(memfd_create(
        c"nexus-overlay-cursor",
        MemFdCreateFlag::MFD_CLOEXEC,
    )?);
    fd.write_all(&bytes)?;
    let pool = shm.create_pool(fd.as_fd(), bytes.len() as i32, qh, ());
    let buffer = pool.create_buffer(0, SIZE, SIZE, SIZE * 4, wl_shm::Format::Argb8888, qh, ());
    pool.destroy();
    let surface = compositor.create_surface(qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage(0, 0, SIZE, SIZE);
    surface.commit();
    buffer.destroy();
    Ok(surface)
}

struct Scene {
    window: Rc<MinimalSoftwareWindow>,
    view: GuideView,
    close: Rc<Cell<bool>>,
    compose: Rc<Cell<bool>>,
}
fn scene(mailbox: &Arc<Mutex<Mailbox>>, side: Side) -> Result<Scene> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone())))?;
    let view = GuideView::new()?;
    set_brand(&view);
    let close = Rc::new(Cell::new(false));
    let close_hit = close.clone();
    view.on_dismiss(move || close_hit.set(true));
    view.set_roster_right(side == Side::Right);
    let compose = Rc::new(Cell::new(false));
    let compose_hit = compose.clone();
    view.on_compose(move || compose_hit.set(true));
    let toggle_party = mailbox.clone();
    view.on_show_party(move |open| push_action(&toggle_party, Action::ShowParty(open)));
    let party = mailbox.clone();
    view.on_party_action(move |token| push_action(&party, Action::Party(token)));
    let select = mailbox.clone();
    view.on_select(move |token| push_action(&select, Action::Select(token)));
    let find = mailbox.clone();
    view.on_find_player(move || push_action(&find, Action::FindPlayer));
    let new_chat = mailbox.clone();
    view.on_new_chat(move || push_action(&new_chat, Action::NewChat));
    let cancel_recipient = mailbox.clone();
    view.on_cancel_new_chat(move |visit| {
        push_action(&cancel_recipient, Action::CancelNewChat(visit))
    });
    let edit_recipient = mailbox.clone();
    view.on_edit_recipient(move |visit, text| {
        push_action(
            &edit_recipient,
            Action::EditRecipient(visit, text.chars().take(65).collect()),
        )
    });
    let search_recipient = mailbox.clone();
    view.on_search_recipient(move |visit, text| {
        push_action(
            &search_recipient,
            Action::SearchRecipient(visit, text.chars().take(65).collect()),
        )
    });
    let choose_recipient = mailbox.clone();
    view.on_choose_recipient(move |visit, token| {
        push_action(&choose_recipient, Action::ChooseRecipient(visit, token))
    });
    let directory = mailbox.clone();
    view.on_choose_directory(move |index| push_action(&directory, Action::ChooseDirectory(index)));
    let refresh = mailbox.clone();
    view.on_refresh_directory(move || push_action(&refresh, Action::RefreshDirectory));
    let person = mailbox.clone();
    view.on_directory_profile(move |token| push_action(&person, Action::DirectoryProfile(token)));
    let inbox = mailbox.clone();
    view.on_open_inbox(move || push_action(&inbox, Action::OpenInbox));
    let friends = mailbox.clone();
    view.on_show_friends(move || push_action(&friends, Action::ShowFriends));
    let retry_inbox = mailbox.clone();
    view.on_retry_inbox(move || push_action(&retry_inbox, Action::RetryInbox));
    let inbox_chat = mailbox.clone();
    view.on_open_inbox_chat(move |token| push_action(&inbox_chat, Action::OpenInboxChat(token)));
    let relationship = mailbox.clone();
    view.on_relationship_action(move |token| {
        push_action(&relationship, Action::Relationship(token))
    });
    let confirm = mailbox.clone();
    view.on_confirm_relationship(move |token, accept| {
        push_action(&confirm, Action::ConfirmRelationship(token, accept))
    });
    let refresh = mailbox.clone();
    view.on_refresh_relationship(move |token| {
        push_action(&refresh, Action::RefreshRelationship(token))
    });
    let profile = mailbox.clone();
    view.on_open_profile(move |token| push_action(&profile, Action::OpenProfile(token)));
    let profile_party = mailbox.clone();
    view.on_profile_party(move |token| push_action(&profile_party, Action::ProfileParty(token)));
    let profile_back = mailbox.clone();
    view.on_close_profile(move || push_action(&profile_back, Action::CloseProfile));
    let profile_retry = mailbox.clone();
    view.on_retry_profile(move || push_action(&profile_retry, Action::RetryProfile));
    let open = mailbox.clone();
    view.on_open_chat(move |token| push_action(&open, Action::OpenChat(token)));
    let back = mailbox.clone();
    view.on_close_chat(move || push_action(&back, Action::CloseChat));
    let invite = mailbox.clone();
    view.on_invite(move |token| push_action(&invite, Action::Invite(token)));
    let accepted = mailbox.clone();
    view.on_accept_incoming(move |token| push_action(&accepted, Action::AcceptIncoming(token)));
    let stage = mailbox.clone();
    view.on_stage_outgoing(move |token, label| {
        if label.len() <= 512 {
            push_action(&stage, Action::StageOutgoing(token, label.into()));
        }
    });
    let submit = mailbox.clone();
    let search = mailbox.clone();
    view.on_game_search(move |id, text| push_action(&search, Action::GameSearch(id.into(), text.chars().take(128).collect())));
    let pick = mailbox.clone();
    view.on_game_pick(move |id, index| push_action(&pick, Action::GamePick(id.into(), index)));
    view.on_submit_outgoing(move |token, send| {
        push_action(&submit, Action::SubmitOutgoing(token, send))
    });
    let send = mailbox.clone();
    view.on_send(move |token, text| {
        // Keep even a malformed composer request bounded across the thread.
        let text: String = text.chars().take(257).collect();
        push_action(&send, Action::Send(token, text));
    });
    view.show()?;
    Ok(Scene {
        window,
        view,
        close,
        compose,
    })
}

fn wayland_output(
    registry: &mut display::Registry,
    process: Option<GuideProcess>,
) -> Result<Option<(u32, wayland_client::protocol::wl_output::WlOutput)>> {
    if registry.multiple_outputs() {
        if let Some(name) = process.and_then(x11::game_output_name) {
            if let Some(output) = registry.output(Some(&name))? {
                return Ok(Some(output));
            }
        }
        let preferred = display::active_output_hint();
        registry.output(preferred.as_deref())
    } else {
        registry.output(None)
    }
}

// Request release, never reactivate a game ourselves. Keep the existing scene
// only if the compositor returns to this exact XWayland client after Leave.
fn release_editor(host:&mut Host, queue:&mut EventQueue<Host>, compositor:&wl_compositor::WlCompositor,
                  qh:&QueueHandle<Host>, game:&crate::deck_guide::Permit) -> Result<bool> {
    let Some(layer)=host.layer.as_ref() else {return Ok(false);};
    let empty=compositor.create_region(qh,());
    layer.surface.set_input_region(Some(&empty));
    empty.destroy();
    layer.role.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
    layer.surface.commit();
    host.cancel_pointer();
    host.keyboard_entered=false; // only the requested Leave is expected
    let end=Instant::now()+Duration::from_millis(180);
    while Instant::now()<end {
        dispatch(queue,host)?;
        if host.closed || host.dismiss || host.keyboard_entered {break;}
        if !host.keyboard_focused && game.current() {
            host.window.window().request_redraw();
            return Ok(game.verify());
        }
    }
    Ok(false)
}

fn run(mailbox: &Arc<Mutex<Mailbox>>, side: Side, process: Option<GuideProcess>,controller:bool,mut permit:Option<crate::deck_guide::Permit>,desktop_session:Option<DesktopSession>) -> Result<()> {
    let mut registry = display::Registry::current()?;
    let mut queue = registry.queue::<Host>();
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = registry.bind(&qh, 4)?;
    let shell: zwlr_layer_shell_v1::ZwlrLayerShellV1 = registry.bind(&qh, 4)?;
    let shm: wl_shm::WlShm = registry.bind(&qh, 1)?;
    let _seat: Option<wl_seat::WlSeat> = registry.bind(&qh, 5).ok();
    let selected = wayland_output(&mut registry, process)?;
    let Scene {
        window,
        view,
        close,
        compose,
    } = scene(mailbox, side)?;
    let mut centered = {
        let state = mailbox.lock().map_err(|_| "Overlay owner is unavailable")?;
        if state.stopped {
            return Ok(());
        }
        game_picker(state.update.as_ref())
    };
    let surface = compositor.create_surface(&qh, ());
    let role = shell.get_layer_surface(
        &surface,
        selected.as_ref().map(|(_, output)| output),
        zwlr_layer_shell_v1::Layer::Overlay,
        "nexus-overlay".into(),
        &qh,
        (),
    );
    role.set_size(WIDTH, HEIGHT);
    let initial_bounds = registry.bounds(selected.as_ref().map(|(id, _)| *id));
    let mut desired = Placement::default();
    let mut placed = initial_bounds.map_or(desired, |b| desired.clamped(b, (WIDTH, HEIGHT)));
    let (anchor, (top, right, bottom, left)) = placed.wayland(side, centered);
    role.set_anchor(anchor);
    role.set_margin(top, right, bottom, left);
    // Activating a layer lowers KWin's fullscreen game below desktop panels.
    // Keep the pad lease separate from the desktop shortcut. Gamescope and
    // unverified or non-fullscreen windows retain the compositor keyboard.
    use zwlr_layer_surface_v1::KeyboardInteractivity;
    let game_focus = permit.clone();
    let desktop_pad = game_focus.is_some();
    let (session, shortcut) = desktop_session.filter(|_| !controller && !desktop_pad).unzip();
    let mut modal = crate::deck_guide::keyboard::Modal::for_game(session);
    let nonactivating = desktop_pad || modal.is_some();
    let mut requesting_keyboard: Option<Instant> = None;
    role.set_exclusive_zone(if centered || nonactivating { -1 } else { 0 });
    role.set_keyboard_interactivity(if nonactivating { KeyboardInteractivity::None } else { KeyboardInteractivity::Exclusive });
    let cursor = arrow_cursor(&shm, &compositor, &qh)?;
    surface.commit();
    let mut host = Host {
        layer: Some(Layer {
            surface,
            role,
            size: None,
            requested_width: WIDTH,
            requested_height: HEIGHT,
            buffers: Vec::new(),
            resized: false,
            frame_pending: false,
            frames: 0,
        }),
        pointer: None,
        pointer_position: None,
        enter_serial:None, controller,
        drag_anchor: None,
        drag_delta: None,
        movable: !centered && initial_bounds.is_some(),
        window,
        keyboard: None,
        keymap: None,
        keyboard_focused: false,
        wants_keyboard: false,
        cursor: Some(cursor),
        notice_pointer: None,
        closed: false,
        dismiss: false,
        keyboard_entered: false,
        escape_close: None,
        left_pressed: false,
    };
    let mut previous = None;
    let mut navigation=pad::Navigation::default();
    let (mut revision,mut submitted,mut displayed)=(1u64,0u64,0u64);
    let deadline = Instant::now() + if modal.is_some() { Duration::from_millis(500) } else { Duration::from_secs(3) };
    if let Some(input) = &mut modal {
        if mailbox.lock().map_err(|_| "Overlay owner is unavailable")?.stopped { return Ok(()); }
        input.acquire()?;
        host.window.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    }
    loop {
        registry.dispatch_pending()?;
        if let Some(input) = &mut modal {
            if !input.dispatch(shortcut.as_ref(), |key, state, pressed| {
                if host.dismiss || (!host.wants_keyboard && key != 1) { return; }
                if let Some(map) = &host.keymap {
                    map.modifiers((state & 0xff).into(), 0, 0, ((state >> 13) & 3).into());
                }
                host.key(key, pressed);
            })? { host.dismiss = true; }
        }
        let has_keyboard = host.keyboard_focused || modal.is_some();
        if selected
            .as_ref()
            .is_some_and(|(id, _)| !registry.has_output(*id))
        {
            host.closed = true;
        }
        let frames = host.layer.as_ref().map_or(0, |layer| layer.frames);
        // Never reinterpret a stale focus sample as a new owner. During an
        // explicit text handoff, wait for wl_keyboard.enter before dispatching
        // any more pad actions. A subsequent leave always dismisses the Guide.
        if let Some(game)=game_focus.as_ref().filter(|_| !host.dismiss && !host.closed && !host.wants_keyboard) {
            if host.keyboard_focused {
                requesting_keyboard=None;
                if !release_editor(&mut host,&mut queue,&compositor,&qh,game)? {host.dismiss=true;}
                compose.set(false);
                if let Ok(mut state)=mailbox.lock() {state.pad=None;}
            } else if requesting_keyboard.is_some() || host.keyboard_entered {
                host.dismiss=true; // aborted entry or lost seat: unmap instead of guessing
            }
        }
        let browsing = desktop_pad && requesting_keyboard.is_none() && !host.keyboard_entered;
        if host.keyboard_focused { requesting_keyboard = None; }
        if (browsing && !game_focus.as_ref().is_some_and(|p| p.current()))
            || requesting_keyboard.is_some_and(|at| at.elapsed() > Duration::from_millis(400)) {
            host.dismiss = true;
        }
        let (update,pad_sample) = {
            let mut state = mailbox.lock().map_err(|_| "Overlay owner is unavailable")?;
            if host.closed && !state.stopped && !close.get() && !host.dismiss {
                state.frames = state.frames.max(frames);
                return Err("Compositor removed the overlay surface".into());
            }
            if state.stopped || close.get() || host.dismiss {
                state.stopped = true;
                state.update = None;
                state.actions.clear();
                break;
            }
            if frames>state.frames {displayed=submitted;}
            state.frames = frames;
            state.focused_at=((has_keyboard || browsing || requesting_keyboard.is_some()) && frames>0).then(Instant::now);
            state.composing=host.wants_keyboard && has_keyboard;
            (state.update.take(),state.pad.take())
        };
        if frames == 0 && Instant::now() >= deadline {
            return Err("No compositor frame for Nexus Overlay".into());
        }
        if let Some(panel) = update.filter(|panel| previous.as_ref() != Some(panel)) {
            if panel.chat.as_ref().map(|c| c.token)
                != previous
                    .as_ref()
                    .and_then(|p: &Panel| p.chat.as_ref())
                    .map(|c| c.token)
                || panel.recipient.visit != previous.as_ref().map_or(0, |p| p.recipient.visit)
                || panel.game_dialog.as_ref().map(|d| &d.id) != previous.as_ref().and_then(|p| p.game_dialog.as_ref().map(|d| &d.id))
            {
                compose.set(false);
                host.stop_typing();
            }
            apply_panel(&view, &panel, previous.as_ref());
            navigation.panel(&view);
            previous = Some(panel);
            revision+=1;
            host.window.window().request_redraw();
        }
        let chat = previous.as_ref().is_some_and(|panel| {
            panel.game_dialog.is_none() && panel.chat.is_some() && !panel.party.open && panel.profile.is_none() && panel.party.input_note.is_none()
        });
        let recipient = previous.as_ref().is_some_and(|p| p.recipient.visit > 0 || p.game_dialog.is_some());
        let can_compose = (chat || recipient) && host.keymap.is_some() && (has_keyboard || browsing || requesting_keyboard.is_some());
        if compose.replace(false) && can_compose {
            if browsing {
                if !game_focus.as_ref().is_some_and(|p| p.verify()) {host.dismiss=true;continue;}
                let Some(layer)=host.layer.as_ref() else {break;};
                layer.role.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
                layer.surface.commit();
                requesting_keyboard=Some(Instant::now());
            }
            host.wants_keyboard = true;
        }
        if !can_compose && host.wants_keyboard {
            host.stop_typing();
        }
        view.set_can_compose(can_compose);
        let typing = has_keyboard && host.wants_keyboard;
        if view.get_typing() != typing {
            view.set_typing(typing);
            if typing {
                view.invoke_focus_compose();
                if let Ok(mut state)=mailbox.lock(){state.composing=true;}
                let _=crate::platform::steam_keyboard::keyboard(chat && !recipient);
            }
        }
        if let Some(layer) = host.layer.as_mut() {
            let requested_width = if chat { CHAT_WIDTH } else { WIDTH };
            let bounds = registry.bounds(selected.as_ref().map(|(id, _)| *id));
            let changed = centered != game_picker(previous.as_ref());
            if changed {
                centered = !centered;
                host.drag_anchor = None;
                host.drag_delta = None;
            }
            host.movable = !centered && bounds.is_some();
            let size_changed = requested_width != layer.requested_width;
            if size_changed {
                layer.requested_width = requested_width;
                layer.role.set_size(requested_width, HEIGHT);
            }
            if let Some((dx, dy)) = host.drag_delta.take().filter(|_| host.movable) {
                if dx != 0 || dy != 0 {
                    desired = placed
                        .moved(side, dx, dy)
                        .clamped(bounds.unwrap(), (requested_width, HEIGHT));
                }
            }
            let next = bounds.map_or(placed, |b| desired.clamped(b, (requested_width, HEIGHT)));
            if changed || size_changed || next != placed {
                placed = next;
                let (anchor, (top, right, bottom, left)) = placed.wayland(side, centered);
                if changed {
                    layer.role.set_anchor(anchor);
                    layer.role.set_exclusive_zone(if centered || nonactivating { -1 } else { 0 });
                }
                layer.role.set_margin(top, right, bottom, left);
                layer.surface.commit();
            }
        }
        let pad_owned = (host.keyboard_focused && (!desktop_pad || host.wants_keyboard))
            || (browsing && requesting_keyboard.is_none() && game_focus.as_ref().is_some_and(|p| p.current()));
        if let Some((at,sample))=pad_sample.filter(|(t,_)|pad_owned && !host.left_pressed && t.elapsed()<Duration::from_millis(120)) {
            if !host.controller && (sample.buttons.iter().any(|b|*b) || sample.left_x.abs().max(sample.left_y.abs())>=crate::input::DEADZONE || sample.right_y.abs()>crate::input::SCROLL_DEADZONE){
                navigation.invalidate();host.input_mode(true);revision+=1;
            }
            if host.controller && host.layer.as_ref().and_then(|layer|layer.size).is_some() {
                // While typing, Steam owns the pad. Never let a key selection
                // click a social action. B leaves the editor before navigating.
                let sized=host.layer.as_ref().is_some_and(|l|!l.resized && l.size.is_some_and(|s|s.0==l.requested_width || (chat && s.0!=WIDTH)));
                let effect=if host.wants_keyboard {navigation.typing(&sample,at)} else {navigation.input(&sample,at,displayed==revision && sized,host.window.window())};
                match effect {
                    pad::Effect::Escape if host.wants_keyboard=>host.stop_typing(),
                    pad::Effect::Escape if sample.buttons[1] && pad::back(&view)=>navigation.invalidate(),
                    pad::Effect::Escape=>{host.dismiss=true;continue;},
                    pad::Effect::Changed=>{revision+=1;host.window.window().request_redraw();},
                    pad::Effect::Idle=>(),
                }
            }
        }
        slint::platform::update_timers_and_animations();
        let pending=host.layer.as_ref().is_some_and(|layer|layer.frame_pending);
        draw(&mut host, &shm, &compositor, &qh, side, chat,&navigation,&mut permit)?;
        if !pending && host.layer.as_ref().is_some_and(|layer|layer.frame_pending){submitted=revision;}
        dispatch(&mut queue, &mut host)?;
    }
    drop(modal);
    drop(host.layer.take());
    if let Some(cursor) = host.cursor.take() {
        cursor.destroy();
    }
    queue.flush()?;
    view.hide()?;
    Ok(())
}

pub(crate) fn check() -> Result<()> {
    // Install the ordinary main UI platform first. The renderer must use its
    // own thread-local Slint context rather than replace that platform.
    let _main = crate::generated::App::new()?;
    for (cycle, side) in [(1, Side::Left), (2, Side::Right)] {
        let mut panel = Panel {
            heading: "Friends".into(),
            close_label: "Close".into(),
            summary: "Checking the first frame".into(),
            ..Panel::default()
        };
        let worker = Worker::start(panel.clone(), side)?;
        let result = (|| {
            wait_frame(&worker, 1)?;
            panel.summary = "Checking an updated frame on the same surface".into();
            panel.people.push(Person {
                token: 1,
                name: "Sample row".into(),
                presence: "Renderer check only".into(),
                online: false,
            });
            worker.show(panel);
            wait_frame(&worker, 2)
        })();
        worker.stop();
        let until = Instant::now() + Duration::from_secs(4);
        while !worker.finished() && Instant::now() < until {
            thread::sleep(Duration::from_millis(15));
        }
        if !worker.finished() {
            return Err("Overlay worker did not stop".into());
        }
        worker.reap()?;
        result?;
        eprintln!(
            "[nexus-overlay-check] cycle={cycle} mapped-and-redrawn=true surface-destroyed=true"
        );
    }
    Ok(())
}
fn wait_frame(worker: &Worker, count: usize) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(4);
    while worker.frames() < count {
        if worker.finished() || Instant::now() >= until {
            return Err("Overlay frame was not acknowledged".into());
        }
        thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_overlay_input_rects_match_the_card_and_leave_outer_margins_clickable() {
        assert_eq!(input_rects(WIDTH, HEIGHT, Side::Left, false), vec![(4, 6, 320, 420)]);
        for side in [Side::Left, Side::Right] {
            assert_eq!(input_rects(CHAT_WIDTH, HEIGHT, side, true), vec![(4, 6, 752, 420)]);
            assert_eq!(input_rects(530, HEIGHT, side, true), vec![(4, 6, 522, 420)]);
        }
        assert!(input_rects(8, HEIGHT, Side::Left, false).is_empty());
    }

    fn sample_panel() -> Panel {
        Panel {
            heading: "Přátelé".into(),
            close_label: "Zpět do hry".into(),
            binding: "Alt+G".into(),
            summary: "3 online".into(),
            chat_label: "Zprávy".into(),
            message_label: "Napsat".into(),
            invite_label: "Pozvat do hry".into(),
            invite_reason: "Nexus zatím nepodporuje herní pozvánky.".into(),
            compose_label: "Napsat zprávu…".into(),
            send_label: "Odeslat".into(),
            keyboard_unavailable: "Na tomto displeji nelze psát.".into(),
            people: [
                ("Rony", "Online", true),
                ("Jiskra", "Hraje Age of Empires II", true),
                ("Kubo", "Online", true),
                ("Tereza", "Offline", false),
            ]
            .into_iter()
            .enumerate()
            .map(|(idx, (name, presence, online))| Person {
                token: idx as i32 + 1,
                name: name.into(),
                presence: presence.into(),
                online,
            })
            .collect(),
            selected: 1,
            chat_available: true,
            ..Panel::default()
        }
    }

    #[test]
    fn native_overlay_voice_dock_renders_and_routes_compact_controls() {
        use slint::Model;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        set_brand(&view);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        let action = Rc::new(Cell::new(0));
        let hit = action.clone();
        view.on_party_action(move |token| hit.set(token));
        let hit = action.clone();
        view.on_invite(move |token| hit.set(token));
        let hit = action.clone();
        view.on_open_chat(move |token| hit.set(-token));
        let click = |x,y| {
            let position = LogicalPosition::new(x,y);
            for event in [WindowEvent::PointerMoved {position},
                WindowEvent::PointerPressed {position,button: PointerEventButton::Left},
                WindowEvent::PointerReleased {position,button: PointerEventButton::Left}] {
                view.window().dispatch_event(event);
            }
            action.replace(0)
        };
        let capture = |name:&str| {
            view.window().dispatch_event(WindowEvent::PointerExited);
            slint::platform::update_timers_and_animations();
            let Some(path) = std::env::var_os("NEXUS_TEST_OVERLAY_CAPTURES") else { return; };
            let buffer = view.window().take_snapshot().unwrap();
            image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
                .unwrap().save(std::path::PathBuf::from(path).join(format!("{name}.png"))).unwrap();
        };
        let picture = |id:usize| {
            let dir = std::env::var_os("NEXUS_TEST_OVERLAY_SYNTHETIC_PICS")?;
            let image = image::open(std::path::PathBuf::from(dir).join(format!("{id}.png"))).unwrap().to_rgba8();
            AvatarPixels::from_image(&slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(image.as_raw(), image.width(), image.height())))
        };
        let mut panel = sample_panel();
        panel.heading="Friends".into(); panel.chat_label="Chats".into(); panel.summary="4 online".into();
        panel.message_label="Message".into(); panel.invite_label="Invite to game".into();
        panel.invite_reason="An online lobby with an open slot is required.".into();
        panel.send_label="Send".into(); panel.compose_label="Type a message".into();
        panel.directory.available=true; panel.directory.labels=vec!["Friends".into(), "Followers".into()];
        panel.recipient.profile_title="Find an Xbox player".into(); panel.recipient.search_available=true; panel.recipient.search="Search".into(); panel.recipient.title="New chat".into();
        panel.inbox.unread_label="Unread".into(); panel.inbox.available=true; panel.inbox.unread_hint=true;
        for (i,(name,game,preview)) in [("EmberFox","Forza Horizon 5","Race starts in two minutes."),("NorthPeak","Online","I’ll take the next one."),("OrbitCat","Halo Infinite","Is there room for one more?"),("Luma","Online","You: That was close!")].iter().enumerate() {
            let person=&mut panel.people[i]; person.name=(*name).into(); person.presence=(*game).into(); person.online=true;
            let token=person.token + 100;
            panel.inbox.rows.push(InboxRow {token,time:["09:25","09:23","09:17","09:11"][i].into(),name:person.name.clone(),preview:(*preview).into(),unread:i==0});
            if let Some(pic)=picture(i+1) {panel.friend_pictures.insert(person.token,pic.clone());panel.inbox_pictures.insert(token,pic);}
        }
        let button = |token,kind:&str| PartyButton {token,control:kind.to_owned(),enabled:true,checked:true,label:kind.into(),..Default::default()};
        panel.party=PartyPanel {available:true,open:true,dock:true,title:"Party".into(),status:"In a party".into(),members_title:"Party members".into(),invitations_title:"Party invitations".into(),
            actions:vec![button(14,"leave"),button(13,"settings"),button(11,"mic"),button(12,"audio"),button(15,"choose"),button(16,"refresh"),
                PartyButton {is_self:true,member_name:"You".into(),member_detail:"Microphone on".into(),picture:picture(0),..Default::default()},
                PartyButton {member_name:"EmberFox".into(),member_role:"Owner".into(),member_detail:"Owner".into(),picture:picture(1),speaking:true,..button(17,"mute")},
                PartyButton {member_name:"NorthPeak".into(),member_detail:"Muted for you".into(),picture:picture(2),checked:false,..button(18,"unmute")},
                PartyButton {inviter:"OrbitCat".into(),picture:picture(3),enabled:false,token:0,dismiss:Some((20,"Dismiss".into())),..button(19,"invite-accept")},button(20,"invite-dismiss")],..Default::default()};
        apply_panel(&view,&panel,None);
        assert_eq!(view.get_dock_actions().iter().map(|r|r.token).collect::<Vec<_>>(),[11,12,13,14]);
        assert_eq!(view.get_local_member().member_name,"You");
        assert!(!view.get_local_member().speaking,"a remote speaker must not light the local ring");
        // The approved design is one uninterrupted 320 x 420 surface. Check
        // both sides of each seam, not only the bounding box of the window.
        let frame = view.window().take_snapshot().unwrap();
        let pixel = |x:usize,y:usize| &frame.as_bytes()[(y * WIDTH as usize + x) * 4..][..4];
        assert_eq!(pixel(110,5)[3],0);
        assert_eq!(pixel(110,58),[26,27,30,255]);
        assert_eq!(pixel(110,59),[36,38,42,255]);
        assert_eq!(pixel(110,359),[61,65,71,255]);
        assert_eq!(pixel(110,360),[26,27,30,255]);
        assert_eq!(pixel(110,426)[3],0);
        capture("party");
        let mut talking = panel.clone();
        talking.party.actions.iter_mut().find(|r| r.is_self).unwrap().speaking=true;
        apply_panel(&view,&talking,Some(&panel));
        assert!(view.get_local_member().speaking);
        capture("talking");
        let spoken = view.window().take_snapshot().unwrap();
        let sample = |x:usize,y:usize| &spoken.as_bytes()[(y * WIDTH as usize + x) * 4..][..4];
        assert_eq!(sample(44,394),pixel(44,394));
        assert_eq!(sample(44,374),[0,204,106,255]);
        assert_ne!(sample(44,374),pixel(44,374));
        let mut missing = talking.clone();
        missing.party.actions.retain(|r| !r.is_self);
        apply_panel(&view,&missing,Some(&talking));
        assert!(!view.get_local_member().speaking && !view.get_local_member().portrait.picture_loaded);
        apply_panel(&view,&panel,Some(&missing));
        assert_eq!(click(294.,82.),15,"separate Party picker");
        assert_eq!(click(300.,117.),16,"member refresh");
        assert_eq!(click(294.,329.),20,"dismiss targets the matching invitation");
        assert_eq!(click(254.,329.),0,"disabled accept");
        for i in 0..4 {assert_eq!(click(135. + i as f32 * 51.,398.),11+i);}
        panel.party.open=false;
        apply_panel(&view,&panel,None); capture("unavailable");
        assert_eq!(click(233.,175.),0,"disabled invite must not dispatch");
        assert_eq!(click(162.,175.),-1);
        panel.invite_enabled=true; panel.invite_reason.clear();
        apply_panel(&view,&panel,None); capture("friends");
        assert!(view.get_unread());
        assert_eq!(click(70.,224.),-2,"row opens the friend's own conversation");
        let open = action.clone();
        view.on_open_inbox(move || open.set(-99));
        assert_eq!(click(255.,124.),-99,"inbox stays reachable next to search");
        let select = action.clone();
        view.on_select(move |token| select.set(200+token));
        assert_eq!(click(291.,224.),202,"plus selects without opening or inviting");
        let mut no_chat = panel.clone();
        no_chat.chat_available=false;
        apply_panel(&view,&no_chat,Some(&panel));
        assert_eq!(click(70.,256.),202,"selection works below the 32px messaging warning");
        apply_panel(&view,&panel,Some(&no_chat));
        let mut quiet = panel.clone();
        quiet.party.dock = false;
        quiet.party.actions.clear();
        quiet.people.push(Person { token:5, name:"Skyline".into(), presence:"Offline".into(), online:false });
        apply_panel(&view,&quiet,Some(&panel));
        assert!(!view.get_dock());
        assert_eq!(view.get_dock_actions().row_count(),0);
        assert_eq!(click(255.,372.),-5,"the fifth friend reuses the dock space");
        capture("friends-quiet");
        quiet.party.open=true;
        quiet.party.status="Voice not connected here".into();
        quiet.party.actions=vec![button(13,"settings"),button(16,"refresh"),PartyButton {label:"Connect here".into(),checked:false,..button(33,"connect")}];
        apply_panel(&view,&quiet,None);
        assert_eq!(view.get_header_actions().row_data(0).unwrap().control,"settings");
        assert_eq!(click(80.,123.),33);
        quiet.party.status="Not in Party".into();
        quiet.party.detail="Start a party with your microphone off, then review the recipient. No invitation has been sent.".into();
        quiet.party.actions[2]=PartyButton {label:"Start a party".into(),checked:false,..button(35,"start")};
        quiet.party.actions.push(PartyButton {label:"Cancel recipient selection".into(),checked:false,..button(36,"")});
        apply_panel(&view,&quiet,None); capture("start");
        assert_eq!(click(80.,123.),35);
        assert_eq!(click(80.,166.),36);
        let mut connecting=quiet.clone();
        connecting.party.status="Connecting".into();
        connecting.party.actions.remove(2);
        connecting.party.detail="Connecting with your microphone off. No invitation has been sent.".into();
        apply_panel(&view,&connecting,None); capture("connecting");
        let mut review=panel.clone();
        review.party.open=true;
        review.party.detail="Check the recipient and select Invite. No invitation has been sent.".into();
        review.party.actions.iter_mut().find(|row| row.control=="mic").unwrap().checked=false;
        review.party.actions.push(PartyButton {label:"Invite to Party: Inert friend".into(),checked:false,..button(37,"send-friend")});
        review.party.actions.push(quiet.party.actions[3].clone());
        apply_panel(&view,&review,None); capture("review");
        assert_eq!(action.get(),0,"showing a proposed recipient must not send");
        assert_eq!(click(80.,123.),37);
        quiet.party.actions=vec![PartyButton {label:"Cancel".into(),checked:false,..button(34,"leave-local")}];
        apply_panel(&view,&quiet,None);
        assert!(!view.get_dock());
        assert_eq!(click(80.,123.),34);
        let mut muted = panel.clone();
        muted.party.open=true;
        muted.party.actions.iter_mut().find(|row| row.control=="mic").unwrap().checked=false;
        muted.party.actions.iter_mut().find(|row| row.is_self).unwrap().speaking=true;
        apply_panel(&view,&muted,None);
        capture("muted");
        assert_eq!(view.get_local_member().member_name,"You");
        assert!(!view.get_local_member().speaking);
        assert!(view.get_dock());
        assert!(!view.get_dock_actions().row_data(0).unwrap().checked);
        assert_eq!(click(135.,398.),11);
        apply_panel(&view,&panel,Some(&muted));
        assert_eq!(click(233.,175.),1,"invite targets only selected friend");
        let position = LogicalPosition::new(233.,175.);
        view.window().dispatch_event(WindowEvent::PointerPressed {position,button: PointerEventButton::Left});
        let mut changed = panel.clone();
        changed.selected=2;
        apply_panel(&view,&changed,Some(&panel));
        view.window().dispatch_event(WindowEvent::PointerReleased {position,button: PointerEventButton::Left});
        assert_eq!(action.replace(0),0,"changing selection must cancel the press");
        assert_eq!(click(233.,224.),2);
        apply_panel(&view,&panel,Some(&changed));
        assert_eq!(click(135.,398.),11);
        panel.inbox.open=true;
        panel.inbox.rows[2] = InboxRow { token:207, name:"RiverOak".into(), time:"09:17".into(), preview:"Is there room for one more?".into(), unread:false };
        apply_panel(&view,&panel,None); capture("chats");
        let inbox = action.clone();
        view.on_open_inbox_chat(move |token| inbox.set(token));
        assert_eq!(click(87.,250.),207,"a nonfriend chat keeps its own inbox token");
        assert_eq!(click(186.,398.),12);
        panel.inbox.rows[0].unread=false;
        panel.chat=Some(Chat {token:101,name:"EmberFox".into(),avatar:picture(1),presence:"Online".into(),online:true,
            messages:[("Ready for another race?",false),("Yep. Let’s start!",true),("Race starts in two minutes.",false)].into_iter().enumerate().map(|(i,(text,mine))| Message {author:if mine {"You"} else {"EmberFox"}.into(),text:text.into(),mine,time:format!("09:{}",23+i)}).collect(),..Default::default()});
        panel.chat_invite_enabled=true;
        apply_panel(&view,&panel,None); view.set_can_compose(true); capture("conversation");
        let mut without_voice=panel.clone();
        without_voice.party.dock=false;
        without_voice.party.actions.clear();
        apply_panel(&view,&without_voice,Some(&panel));
        capture("conversation-quiet");
        view.set_draft("Draft".into());
        apply_panel(&view,&panel,Some(&without_voice));
        assert_eq!(view.get_draft(),"Draft","voice transition must not clear input");
        view.set_draft("".into());
        assert_eq!(click(292.,87.),101);
        assert_eq!(click(237.,398.),13);
        window.set_size(PhysicalSize::new(CHAT_WIDTH,HEIGHT));
        capture("paired"); assert_eq!(click(505.,398.),14);
        let mut long=panel.clone();
        long.chat.as_mut().unwrap().messages=(1..=40).map(|i|Message { author:"EmberFox".into(),text:if i==40 {"Last message: meet at the starting line!".into()} else {format!("Message {i}: This is a longer line that may wrap in a compact chat.")},time:"09:00".into(),mine:i==40 }).collect();
        apply_panel(&view,&long,Some(&panel)); capture("tail-wide");
        assert_eq!(view.get_messages().row_count(),40);
        assert_eq!(view.get_history_gap(),0.,"wide");
        window.set_size(PhysicalSize::new(WIDTH,HEIGHT));
        capture("tail-compact");
        assert_eq!(view.get_history_gap(),0.,"compact");
        let mut shrunk=long.clone();
        shrunk.chat.as_mut().unwrap().status="Loading…".into();
        shrunk.chat_invite_reason="No open lobby".into();
        apply_panel(&view,&shrunk,Some(&long)); capture("tail-shrunk");
        assert_eq!(view.get_history_gap(),0.,"status and invitation must not cover the last line");
        let mut waiting=long.clone();
        waiting.chat.as_mut().unwrap().messages.clear();
        waiting.chat.as_mut().unwrap().status="Loading…".into();
        apply_panel(&view,&waiting,Some(&shrunk));
        slint::platform::update_timers_and_animations();
        apply_panel(&view,&long,Some(&waiting));
        slint::platform::update_timers_and_animations();
        assert_eq!(view.get_history_gap(),0.,"late history anchors on arrival");
        let scroll = |dy| {
            let position = LogicalPosition::new(120.,196.);
            view.window().dispatch_event(WindowEvent::PointerMoved {position});
            view.window().dispatch_event(WindowEvent::PointerScrolled {position,delta_x:0.,delta_y:dy});
            // Slint's wheel animation lasts 180 ms on the software platform.
            std::thread::sleep(Duration::from_millis(210));
            slint::platform::update_timers_and_animations();
        };
        scroll(128.);
        let saved=view.get_history_offset();
        assert!(view.get_history_gap()>20.,"wheel must reach older messages");
        let mut refreshed=long.clone();
        refreshed.chat.as_mut().unwrap().messages.push(Message {author:"EmberFox".into(),text:"One more message".into(),time:"09:01".into(),mine:false});
        apply_panel(&view,&refreshed,Some(&long));
        slint::platform::update_timers_and_animations();
        assert_eq!(view.get_history_offset(),saved,"a background refresh must not interrupt reading");
        let mut reopen=refreshed.clone();
        reopen.chat.as_mut().unwrap().visit+=1;
        apply_panel(&view,&reopen,Some(&refreshed));
        slint::platform::update_timers_and_animations();
        assert_eq!(view.get_history_gap(),0.,"same peer and unchanged cached rows, new visit");
        scroll(128.);
        let mut switched=reopen.clone();
        switched.chat.as_mut().unwrap().token=207;
        apply_panel(&view,&switched,Some(&reopen));
        slint::platform::update_timers_and_animations();
        assert_eq!(view.get_history_gap(),0.,"changing peer");
        let mut offers=long.clone();
        offers.accept_label="Accept".into();
        offers.chat_incoming=vec![IncomingInvite {token:5,title:"Game invitation".into(),detail:"Join the lobby".into(),enabled:true};3];
        apply_panel(&view,&offers,Some(&switched)); capture("tail-offers");
        assert_eq!(view.get_history_gap(),0.);
        panel.party.input_title="Party microphone".into();panel.party.input_note=Some("This choice takes effect next time you turn on the microphone.".into());
        panel.party.actions=vec![PartyButton {label:"Back".into(),checked:false,..button(31,"back")},PartyButton {label:"System default".into(),..button(32,"input")},PartyButton {label:"USB headset".into(),checked:false,..button(33,"input")}];
        apply_panel(&view,&panel,None);capture("settings");assert!(!view.get_dock());assert_eq!(click(237.,398.),0);
    }

    #[test]
    fn game_invite_dark_dialog_renders_both_modes_and_routes_confirm_cancel() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        set_brand(&view);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        let action = Rc::new(Cell::new(99));
        let hit = action.clone();
        view.on_game_pick(move |id,token| { assert_eq!(id,"test"); hit.set(token); });
        let click = |x,y| {
            let position = LogicalPosition::new(x,y);
            for event in [WindowEvent::PointerMoved {position},
                WindowEvent::PointerPressed {position,button: PointerEventButton::Left},
                WindowEvent::PointerReleased {position,button: PointerEventButton::Left}] {
                view.window().dispatch_event(event);
            }
            action.replace(99)
        };
        let lang = crate::i18n::Lang::new("en");
        let mut panel = sample_panel();
        panel.cancel_label = lang.t("ui.cancel_19766ed");
        for (name,generic,valid) in [("invite",false,false),("invite-ready",false,true),("players",true,true),("invite-many",false,true)] {
            let many=name=="invite-many";
            panel.game_dialog=Some(GameDialog {
                id:"test".into(), heading:lang.t(if generic {"native.choose_players"} else {"social.invite_to_game_1da866"}),
                prompt:if generic {"Choose teammates for this round.".into()} else {String::new()},
                subtitle:if generic {lang.t_values("native.player_limits",&[("count","2"),("min","1"),("max","3")])} else if many { lang.t_values("native.invite_count",&[("count","2")]) } else {lang.t("ui.friends_bd104d1")},
                search:lang.t(if generic {"native.search_players_676cd67146"} else {"social.party_search_friends"}),
                confirm:lang.t("native.picker_confirm"), enabled:true, valid,
                people:[("River Fox","Online · In a lobby"),("Amber Coast","Online"),("Skyward","Last seen yesterday"),("Green Valley","Offline")].into_iter().enumerate().map(|(i,(name,presence))|
                    (i as i32,Person {token:i as i32,name:name.into(),presence:presence.into(),online:i<2},valid && (i==0 || (generic || many) && i==2))).collect(),
            });
            apply_panel(&view,&panel,None);
            view.set_can_compose(true);
            view.window().dispatch_event(WindowEvent::PointerExited);
            slint::platform::update_timers_and_animations();
            if !generic { assert_eq!(click(90.,164.),0); }
            assert_eq!(click(75.,HEIGHT as f32 - 40.),if valid {-2} else {99});
            assert_eq!(click(WIDTH as f32 - 75.,HEIGHT as f32 - 40.),-1);
            assert_eq!(click(WIDTH as f32 - 30.,30.),-1);
        }
    }

    #[test]
    fn friend_pin_overlay_render_and_hit_exact_targets() {
        use slint::Model;
        let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view=GuideView::new().unwrap();set_brand(&view);
        window.set_size(PhysicalSize::new(WIDTH,HEIGHT));view.show().unwrap();
        let mut panel=sample_panel();panel.people.clear();panel.invite_reason.clear();
        for (i,name) in ["Lišák","Klára","ModrýBod","Jirka"].iter().enumerate(){
            panel.people.push(Person {token:10+i as i32,name:name.to_string(),presence:if i<3 {"Online"}else{"Offline"}.into(),online:i<3});
        }
        panel.heading="Přátelé".into();panel.summary="3 online".into();panel.selected=11;panel.invite_label="Pozvat".into();
        let lang=crate::i18n::Lang::new("cs");panel.accept_label=lang.t("native.join_fd30fe681b");
        let offer=IncomingInvite {token:14400,title:"Fixture Game".into(),detail:"Zve tě do hry Fixture Game".into(),enabled:true};
        panel.incoming.push(offer.clone());panel.friend_invites.insert(10,offer);
        let clicked=Rc::new(Cell::new(0));let out=clicked.clone();view.on_accept_incoming(move|token|out.set(token));
        let click=|x,y| {let position=LogicalPosition::new(x,y);view.window().dispatch_event(WindowEvent::PointerMoved{position});
            view.window().dispatch_event(WindowEvent::PointerPressed{position,button:PointerEventButton::Left});
            view.window().dispatch_event(WindowEvent::PointerReleased{position,button:PointerEventButton::Left});};
        apply_panel(&view,&panel,None);assert_eq!(view.get_incoming().row_count(),0);
        click(65.,177.);assert_eq!(clicked.get(),14400);
        let old=panel.clone();panel.incoming.clear();let preview=panel.friend_invites.get_mut(&10).unwrap();
        preview.token=0;preview.enabled=false;apply_panel(&view,&panel,Some(&old));
        clicked.set(0);click(65.,131.);assert_eq!(clicked.get(),0);assert_eq!(view.get_action_count(),0);
    }

    #[test]
    fn native_overlay_friends_rows_paint_the_loaded_avatar_and_clear_it_on_change() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        let mut model = sample_panel();
        model.heading = "Friends".into();
        model.chat_label = "Messages".into();
        model.people.truncate(2);
        // Selection repaints the row background, so no sampled row is the
        // selected one: the sample is then the Avatar disc or its initials.
        model.selected = 99;
        apply_panel(&view, &model, None);
        // Centre of the 34px avatar with search unavailable and no offers.
        let row_pixel = |row: i32| {
            let snapshot = view.window().take_snapshot().unwrap();
            let offset = (((131 + row * 49) * snapshot.width() as i32 + 40) * 4) as usize;
            <[u8; 4]>::try_from(&snapshot.as_bytes()[offset..offset + 4]).unwrap()
        };
        // Each row keeps its own tint, so compare every row with its baseline.
        let first_fallback = row_pixel(0);
        let neighbour_fallback = row_pixel(1);
        let loaded_rgb = [247, 20, 129, 255];
        let pixels = AvatarPixels::from_image(&slint::Image::from_rgba8(
            slint::SharedPixelBuffer::clone_from_slice(&loaded_rgb.repeat(16), 4, 4),
        ))
        .unwrap();
        let old = model.clone();
        model.friend_pictures.insert(model.people[0].token, pixels);
        apply_panel(&view, &model, Some(&old));
        assert_eq!(
            row_pixel(0),
            loaded_rgb,
            "the loaded Friends row must paint the decoded avatar"
        );
        assert_eq!(
            row_pixel(1),
            neighbour_fallback,
            "an unaffected neighbour keeps its own initials fallback"
        );
        // Revoking the source restores the first row's own fallback in the
        // same frame, without touching the neighbour.
        let old = model.clone();
        model.friend_pictures.clear();
        apply_panel(&view, &model, Some(&old));
        assert_eq!(row_pixel(0), first_fallback);
        assert_eq!(row_pixel(1), neighbour_fallback);
    }

    #[test]
    fn party_guide_compiled_scene_exposes_only_enabled_buttons_after_explicit_tab_click() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        let tab = Rc::new(Cell::new(false));
        let called = tab.clone();
        view.on_show_party(move |open| called.set(open));
        let choice = Rc::new(Cell::new(0));
        let called = choice.clone();
        view.on_party_action(move |token| called.set(token));
        use slint::Model;
        let mut panel = sample_panel();
        panel.party = PartyPanel {
            available: true,
            title: "Party".into(),
            status: "Party".into(),
            members_title: "Party members".into(),
            actions: vec![
                PartyButton {
                    token: 27,
                    label: "Leave".into(),
                    enabled: true,
                    ..Default::default()
                },
                PartyButton {
                    token: 28,
                    label: "Microphone".into(),
                    enabled: false,
                    ..Default::default()
                },
                PartyButton {
                    member_name: "You".into(),
                    member_detail: "Owner · Microphone off".into(),
                    ..Default::default()
                },
                PartyButton {
                    token: 29,
                    label: "Mute".into(),
                    enabled: true,
                    member_name: "Fixture peer".into(),
                    member_detail: "Not muted locally".into(),
                    ..Default::default()
                },
            ],
            ..PartyPanel::default()
        };
        apply_panel(&view, &panel, None);
        let click = |x, y| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        click(view.get_party_tab_center(), 22.);
        assert!(tab.get());
        assert_eq!(choice.get(), 0);
        panel.party.open = true;
        apply_panel(&view, &panel, None);
        click(70., 125.);
        assert_eq!(choice.get(), 27);
        click(70., 167.);
        assert_eq!(choice.get(), 27, "A disabled mic action cannot emit");
        let rows = view.get_party_actions();
        assert_eq!(view.get_party_members_title(), "Party members");
        let own = rows.row_data(2).unwrap();
        assert_eq!(own.member_name, "You");
        assert_eq!(own.member_detail, "Owner · Microphone off");
        assert_eq!(own.token, 0);
        assert_eq!(rows.row_data(3).unwrap().member_name, "Fixture peer");
        click(72., 224.);
        assert_eq!(choice.get(), 27, "The local roster row has no action");
        click(292., 292.);
        assert_eq!(choice.get(), 29);
        panel.party.members_title.clear();
        panel.party.actions = vec![PartyButton {
            token: 31,
            label: "Choose recipient…".into(),
            enabled: true,
            ..Default::default()
        }];
        apply_panel(&view, &panel, None);
        click(70., 125.);
        assert_eq!(
            choice.get(),
            31,
            "The person row emits only its selection token"
        );
        panel.party.actions = vec![
            PartyButton {
                token: 32,
                label: "Invite to Party: Fixture friend".into(),
                enabled: true,
                ..Default::default()
            },
            PartyButton {
                token: 33,
                label: "Cancel recipient selection".into(),
                enabled: true,
                ..Default::default()
            },
        ];
        apply_panel(&view, &panel, None);
        assert_eq!(
            choice.get(),
            31,
            "Rendering a confirmation must not click it"
        );
        click(70., 167.);
        assert_eq!(choice.get(), 33);
        click(70., 125.);
        assert_eq!(choice.get(), 32);
        click(view.get_friends_tab_center(), 22.);
        assert!(!tab.get());
    }

    #[test]
    fn native_overlay_people_search_and_new_chat_have_separate_entry_points() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let out = events.clone();
        view.on_find_player(move || out.borrow_mut().push(Action::FindPlayer));
        let out = events.clone();
        view.on_new_chat(move || out.borrow_mut().push(Action::NewChat));
        let out = events.clone();
        view.on_cancel_new_chat(move |visit| out.borrow_mut().push(Action::CancelNewChat(visit)));
        let click = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        let mut panel = Panel {
            chat_available: true,
            directory: DirectoryPanel {
                available: true,
                ..DirectoryPanel::default()
            },
            recipient: RecipientPanel {
                search_available: true,
                title: "New chat".into(),
                profile_title: "Find an Xbox player".into(),
                back: "Back".into(),
                search: "Search Xbox".into(),
                ..RecipientPanel::default()
            },
            ..Panel::default()
        };
        apply_panel(&view, &panel, None);
        click(255., 122.);
        let old = panel.clone();
        panel.recipient.visit = 6;
        panel.recipient.profile_picker = true;
        apply_panel(&view, &panel, Some(&old));
        assert!(view.get_recipient_profile_picker());
        assert_eq!(view.get_recipient_profile_title(), "Find an Xbox player");
        click(49., 81.);
        let old = panel.clone();
        panel.recipient.visit = 0;
        panel.recipient.profile_picker = false;
        panel.inbox.open = true;
        apply_panel(&view, &panel, Some(&old));
        click(292., 80.);
        assert_eq!(
            *events.borrow(),
            [
                Action::FindPlayer,
                Action::CancelNewChat(6),
                Action::NewChat
            ]
        );
    }

    #[test]
    fn guide_game_picker_wayland_preserves_other_placements() {
        use zwlr_layer_surface_v1::Anchor;
        let mut panel = Panel::default();
        panel.recipient.visit = 1;
        let p = Placement { edge: 82, top: 55 };
        for side in [Side::Left, Side::Right] {
            let normal = p.wayland(side, game_picker(Some(&panel)));
            assert_ne!(normal.0, Anchor::empty());
            panel.game_dialog = Some(GameDialog::default());
            assert_eq!(p.wayland(side, game_picker(Some(&panel))), (Anchor::empty(), (0, 0, 0, 0)));
            panel.game_dialog = None;
            assert_eq!(p.wayland(side, game_picker(Some(&panel))), normal);
        }
    }

    #[test]
    fn guide_full_tabs_and_drag_boundaries() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.set_heading("Friends".into());
        view.set_chat_label("Messages".into());
        view.set_party_title("Party".into());
        view.set_party_available(true);
        assert!(view.get_tabs_fit_without_wrapping());
        view.set_heading("This deliberately long tab label must wrap at the compact Guide width".into());
        assert!(!view.get_tabs_fit_without_wrapping());
        view.set_heading("Friends".into());
        for x in [
            view.get_friends_tab_center(),
            view.get_party_tab_center(),
        ] {
            assert!(!drag_zone(WIDTH, LogicalPosition::new(x, 22.)));
        }
        assert!(drag_zone(WIDTH, LogicalPosition::new(22., 22.)));
        assert!(!drag_zone(WIDTH, LogicalPosition::new(22., 66.)));
        let wanted = Placement::default().moved(Side::Right, -180, 400);
        assert_eq!(
            wanted,
            Placement {
                edge: 204,
                top: 424
            }
        );
        assert_eq!(
            wanted.clamped((800, 600), (WIDTH, HEIGHT)),
            Placement {
                edge: 204,
                top: 167
            }
        );
        assert_eq!(
            wanted.clamped((800, 600), (CHAT_WIDTH, HEIGHT)),
            Placement { edge: 40, top: 167 }
        );
    }
    #[test]
    #[ignore = "only with an isolated virtual Wayland compositor"]
    fn guide_wayland_real_drag_moves_the_tab_hit_targets() {
        assert_eq!(
            std::env::var("NEXUS_PRIVATE_GUIDE_WAYLAND_TEST").as_deref(),
            Ok("yes")
        );
        let panel = Panel {
            heading: "Friends".into(),
            chat_label: "Messages".into(),
            party: PartyPanel {
                available: true,
                title: "Party".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let worker = Worker::start_on(panel, Side::Left, DisplayCapability::Ready, None).unwrap();
        wait_frame(&worker, 1).unwrap();
        let helper = std::env::var_os("NEXUS_OVERLAY_DRAG_FIXTURE").unwrap();
        assert!(std::process::Command::new(helper)
            .status()
            .unwrap()
            .success());
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(action) = worker.actions().pop_front() {
                assert_eq!(action, Action::ShowParty(true));
                break;
            }
            assert!(
                Instant::now() < until,
                "The tab must accept clicks after the Guide moved beyond its old surface"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    fn private_input(mode: &str) {
        assert_eq!(
            std::env::var("NEXUS_PRIVATE_GUIDE_WAYLAND_TEST").as_deref(),
            Ok("yes")
        );
        let helper = std::env::var_os("NEXUS_OVERLAY_TEST_INPUT").unwrap();
        assert!(std::process::Command::new(helper)
            .arg(mode)
            .status()
            .unwrap()
            .success());
    }
    fn wait_until(mut f: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(3);
        while !f() {
            assert!(
                Instant::now() < until,
                "Private Guide fixture did not settle"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    #[test]
    #[ignore = "requires a private KWin fullscreen XWayland game and synthetic input"]
    fn desktop_fullscreen_keyboard_and_compose() {
        assert_eq!(std::env::var("NEXUS_PRIVATE_GUIDE_WAYLAND_TEST").as_deref(), Ok("yes"));
        let session = "abcdfabcdabcdabcd123456789012345";
        use crate::deck_guide::keyboard::Modal;
        assert!(Modal::for_game(Some("b0000000000000000000000000000000".into())).is_none());
        assert!(Modal::for_game(Some(session.into())).is_some());
        let mut panel = sample_panel();
        panel.chat = Some(Chat { token: 1, name: "Fixture".into(), online: true, ..Default::default() });
        let worker = Worker::start_mode(panel, Side::Left, DisplayCapability::Ready, None,
            false, None, Some((session.into(), Default::default()))).unwrap();
        wait_frame(&worker, 1).unwrap();
        private_input("compose-start");
        wait_until(|| worker.composing());
        private_input("compose-send");
        let mut actions = Vec::new();
        wait_until(|| { actions.extend(worker.actions()); !actions.is_empty() });
        assert_eq!(actions, [Action::Send(1, "Hi".into())]);
        private_input("escape-hold");
        wait_until(|| !worker.composing());
        assert!(worker.mapped());
        private_input("escape-hold");
        wait_until(|| worker.finished());
        assert!(worker.stopping());
        worker.reap().unwrap();
        private_input("after");
    }
    #[test]
    #[ignore = "requires a private KWin fullscreen pointer-lock fixture"]
    fn guide_locked_game_tabs_and_close() {
        assert_eq!(
            std::env::var("NEXUS_PRIVATE_GUIDE_WAYLAND_TEST").as_deref(),
            Ok("yes")
        );
        let worker = Worker::start(
            Panel {
                heading: "Friends".into(),
                chat_label: "Messages".into(),
                chat_available: true,
                party: PartyPanel {
                    available: true,
                    open: true,
                    title: "Party".into(),
                    ..Default::default()
                },
                inbox: InboxPanel {
                    available: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            Side::Left,
        )
        .unwrap();
        wait_frame(&worker, 1).unwrap();
        private_input("party");
        let mut actions = Vec::new();
        wait_until(|| {
            actions.extend(worker.actions());
            !actions.is_empty()
        });
        assert_eq!(actions, [Action::ShowParty(false)]);
        actions.clear();
        // The former rightmost tab now leads to Friends, which owns Chats.
        private_input("messages");
        wait_until(|| {
            actions.extend(worker.actions());
            !actions.is_empty()
        });
        assert_eq!(actions, [Action::ShowParty(false)]);
        private_input("close");
        wait_until(|| worker.finished());
        assert!(worker.stopping());
        worker.reap().unwrap();
    }
    #[test]
    #[ignore = "requires a private KWin fullscreen input fixture"]
    fn guide_wayland_esc_and_notice_is_passive() {
        assert_eq!(
            std::env::var("NEXUS_PRIVATE_GUIDE_WAYLAND_TEST").as_deref(),
            Ok("yes")
        );
        let worker = Worker::start(Panel::default(), Side::Left).unwrap();
        wait_frame(&worker, 1).unwrap();
        private_input("escape-hold");
        wait_until(|| worker.finished());
        assert!(
            worker.stopping(),
            "Escape is a clean dismissal, not a compositor error"
        );
        worker.reap().unwrap();
        for kind in [NoticeKind::Message, NoticeKind::Invitation] {
            let expected_clicks = if kind == NoticeKind::Message { 1 } else { 2 };
            let toast = NoticeWorker::start(
                Notice {
                    kind,
                    title: "Inert notice".into(),
                    body: "Fixture only".into(),
                    avatar: None,
                },
                DisplayCapability::Ready,
                None,
            )
            .unwrap();
            wait_until(|| toast.presented());
            private_input("toast");
            let log = std::env::var_os("NEXUS_OVERLAY_TEST_GAME_LOG").unwrap();
            wait_until(|| {
                std::fs::read_to_string(&log).is_ok_and(|s| {
                    s.matches("game button 272 1").count() >= expected_clicks
                })
            });
            toast.stop();
            wait_until(|| toast.finished());
            toast.reap().unwrap();
        }
    }

    #[test]
    fn native_overlay_people_directory_opens_current_profile_after_native_selection() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let out = events.clone();
        view.on_choose_directory(move |index| {
            out.borrow_mut().push(Action::ChooseDirectory(index))
        });
        let out = events.clone();
        view.on_directory_profile(move |token| {
            out.borrow_mut().push(Action::DirectoryProfile(token))
        });
        let out = events.clone();
        view.on_refresh_directory(move || out.borrow_mut().push(Action::RefreshDirectory));
        let click = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        let mut panel = Panel {
            directory: DirectoryPanel {
                available: true,
                labels: [
                    "Friends",
                    "Recent players",
                    "Suggested players",
                    "Incoming friend requests",
                    "Sent friend requests",
                    "Blocked players",
                ]
                .map(str::to_owned)
                .to_vec(),
                refresh_label: "Refresh".into(),
                ..DirectoryPanel::default()
            },
            ..Panel::default()
        };
        apply_panel(&view, &panel, None);
        click(125., 81.);
        for key in [
            slint::platform::Key::DownArrow,
            slint::platform::Key::Return,
        ] {
            view.window()
                .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            view.window()
                .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        }
        assert_eq!(*events.borrow(), [Action::ChooseDirectory(1)]);
        let before = panel.clone();
        panel.directory.index = 1;
        panel.directory.refresh = true;
        panel.directory.people.push(Person {
            token: 18,
            name: "The current player".into(),
            presence: "Recent".into(),
            online: false,
        });
        apply_panel(&view, &panel, Some(&before));
        click(70., 158.);
        click(295., 81.);
        assert_eq!(
            *events.borrow(),
            [
                Action::ChooseDirectory(1),
                Action::DirectoryProfile(18),
                Action::RefreshDirectory
            ]
        );
    }

    #[test]
    fn native_overlay_new_chat_clicks_types_searches_and_returns() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let call = events.clone();
        view.on_new_chat(move || call.borrow_mut().push(Action::NewChat));
        let call = events.clone();
        view.on_search_recipient(move |visit, text| {
            call.borrow_mut()
                .push(Action::SearchRecipient(visit, text.into()))
        });
        let call = events.clone();
        view.on_choose_recipient(move |visit, token| {
            call.borrow_mut()
                .push(Action::ChooseRecipient(visit, token))
        });
        let call = events.clone();
        view.on_cancel_new_chat(move |visit| call.borrow_mut().push(Action::CancelNewChat(visit)));
        let click = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        let mut panel = Panel {
            chat_available: true,
            chat_label: "Chats".into(),
            inbox: InboxPanel {
                open: true,
                available: true,
                ..InboxPanel::default()
            },
            recipient: RecipientPanel {
                title: "New chat".into(),
                back: "Back".into(),
                placeholder: "Find player".into(),
                search: "Search Xbox".into(),
                search_available: true,
                ..RecipientPanel::default()
            },
            ..Panel::default()
        };
        apply_panel(&view, &panel, None);
        click(292., 80.);
        assert_eq!(*events.borrow(), [Action::NewChat]);
        panel.recipient.visit = 33;
        panel.recipient.people = vec![Person {
            token: 42,
            name: "Inert friend".into(),
            presence: String::new(),
            online: false,
        }];
        apply_panel(&view, &panel, None);
        view.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        view.set_can_compose(true);
        view.set_typing(true);
        view.invoke_focus_compose();
        for text in ["a", "b"] {
            view.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.into() });
            view.window()
                .dispatch_event(WindowEvent::KeyReleased { text: text.into() });
        }
        assert_eq!(view.get_recipient_query(), "ab");
        assert_eq!(*events.borrow(), [Action::NewChat]);
        click(265., 125.);
        click(70., 167.);
        click(50., 80.);
        assert_eq!(
            *events.borrow(),
            [
                Action::NewChat,
                Action::SearchRecipient(33, "ab".into()),
                Action::ChooseRecipient(33, 42),
                Action::CancelNewChat(33)
            ]
        );
    }

    #[test]
    fn native_overlay_friends_inbox_uses_back_retry_and_only_enabled_threads() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let call = events.clone();
        view.on_open_inbox(move || call.borrow_mut().push(Action::OpenInbox));
        let call = events.clone();
        view.on_show_friends(move || call.borrow_mut().push(Action::ShowFriends));
        let call = events.clone();
        view.on_retry_inbox(move || call.borrow_mut().push(Action::RetryInbox));
        let call = events.clone();
        view.on_open_inbox_chat(move |token| call.borrow_mut().push(Action::OpenInboxChat(token)));
        let click = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        let mut panel = Panel {
            chat_available: true,
            heading: "People".into(),
            chat_label: "Chats".into(),
            inbox: InboxPanel {
                available: true,
                retry_label: "Try again".into(),
                ..InboxPanel::default()
            },
            ..Panel::default()
        };
        apply_panel(&view, &panel, None);
        click(160., 124.);
        panel.inbox.open = true;
        panel.inbox.status = "Could not load conversations".into();
        panel.inbox.retry = true;
        apply_panel(&view, &panel, None);
        click(50., 160.);
        panel.inbox.retry = false;
        panel.inbox.status.clear();
        panel.inbox.rows = vec![
            InboxRow {
                token: 9,
                name: "Inert peer".into(),
                time: String::new(),
                preview: "Hello".into(),
                unread: true,
            },
            InboxRow {
                token: 0,
                name: "Inert group".into(),
                time: String::new(),
                preview: "Unavailable".into(),
                unread: false,
            },
        ];
        apply_panel(&view, &panel, None);
        click(77., 174.);
        click(77., 125.);
        click(23., 82.);
        assert_eq!(
            *events.borrow(),
            [
                Action::OpenInbox,
                Action::RetryInbox,
                Action::OpenInboxChat(9),
                Action::ShowFriends
            ]
        );
    }

    #[test]
    fn native_overlay_relationship_requires_separate_confirmation_click() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let call = events.clone();
        view.on_relationship_action(move |token| {
            call.borrow_mut().push(Action::Relationship(token))
        });
        let call = events.clone();
        view.on_confirm_relationship(move |token, accept| {
            call.borrow_mut()
                .push(Action::ConfirmRelationship(token, accept))
        });
        let click = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        let mut panel = Panel {
            profile: Some(ProfilePane {
                party: None,
                person: Person {
                    token: 4,
                    name: "Inert player".into(),
                    presence: String::new(),
                    online: false,
                },
                relationship: RelationshipPanel {
                    choices: vec![RelationshipButton {
                        token: 9,
                        label: "Block player".into(),
                    }],
                    ..RelationshipPanel::default()
                },
                status: String::new(),
                score: String::new(),
                about: String::new(),
                location: String::new(),
                history: vec![],
                history_status: String::new(),
                retry: false,
            }),
            ..Panel::default()
        };
        apply_panel(&view, &panel, None);
        click(68., 178.);
        assert_eq!(*events.borrow(), [Action::Relationship(9)]);
        let previous = panel.clone();
        panel.profile.as_mut().unwrap().relationship = RelationshipPanel {
            confirm_token: 17,
            confirm_label: "Block player".into(),
            confirm_detail: "Confirm this change".into(),
            cancel_label: "Cancel".into(),
            ..RelationshipPanel::default()
        };
        apply_panel(&view, &panel, Some(&previous));
        click(68., 202.);
        click(254., 202.);
        assert_eq!(
            *events.borrow(),
            [
                Action::Relationship(9),
                Action::ConfirmRelationship(17, false),
                Action::ConfirmRelationship(17, true)
            ]
        );
    }

    #[test]
    fn native_overlay_profile_controls_preserve_the_chat_draft() {
        use slint::Model;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        set_brand(&view);
        view.set_roster_right(true);
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let call = events.clone();
        view.on_open_profile(move |token| call.borrow_mut().push(Action::OpenProfile(token)));
        let call = events.clone();
        view.on_close_profile(move || call.borrow_mut().push(Action::CloseProfile));
        let call = events.clone();
        view.on_profile_party(move |token| call.borrow_mut().push(Action::ProfileParty(token)));
        let click = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        let mut model = sample_panel();
        model.profile_available = true;
        model.heading = "Friends".into();
        model.chat_label = "Chat".into();
        model.profile_label = "Profile".into();
        model.own_profile_label = "My profile".into();
        model.profile_back_label = "Back".into();
        model.profile_title = "Xbox player profile".into();
        model.profile_history_label = "Games".into();
        apply_panel(&view, &model, None);
        if let Some(path) = std::env::var_os("NEXUS_GUIDE_ROSTER_CAPTURE") {
            slint::platform::update_timers_and_animations();
            let pixels = view.window().take_snapshot().unwrap();
            image::RgbaImage::from_raw(pixels.width(), pixels.height(), pixels.as_bytes().to_vec())
                .unwrap()
                .save(path)
                .unwrap();
        }
        click(180., 79.);
        click(265., 79.);
        assert!(
            events.borrow().is_empty(),
            "Friends header has no profile buttons"
        );
        model.chat = Some(Chat {
            token: 1,
            name: "Inert friend".into(),
            ..Chat::default()
        });
        window.set_size(PhysicalSize::new(CHAT_WIDTH, HEIGHT));
        apply_panel(&view, &model, None);
        view.set_draft("keep my draft".into());
        let avatar_rgb = [247, 20, 129, 255];
        let snapshot_pixel = || {
            let snapshot = view.window().take_snapshot().unwrap();
            let offset = ((86 * snapshot.width() + 65) * 4) as usize;
            <[u8; 4]>::try_from(&snapshot.as_bytes()[offset..offset + 4]).unwrap()
        };
        assert!(!view.get_peer_picture_loaded());
        let fallback_pixel = snapshot_pixel();
        let old = model.clone();
        let pixels = slint::SharedPixelBuffer::clone_from_slice(&avatar_rgb.repeat(16), 4, 4);
        model.chat.as_mut().unwrap().avatar =
            AvatarPixels::from_image(&slint::Image::from_rgba8(pixels));
        apply_panel(&view, &model, Some(&old));
        assert!(view.get_peer_picture_loaded());
        assert_eq!(snapshot_pixel(), avatar_rgb);
        assert_eq!(view.get_draft(), "keep my draft");
        click(65., 86.);
        assert_eq!(events.borrow().last(), Some(&Action::OpenProfile(1)));
        let old = model.clone();
        model.chat.as_mut().unwrap().avatar = None;
        apply_panel(&view, &model, Some(&old));
        assert!(!view.get_peer_picture_loaded());
        assert_eq!(snapshot_pixel(), fallback_pixel);
        let old = model.clone();
        model.profile = Some(ProfilePane {
            party: None,
            relationship: RelationshipPanel::default(),
            person: Person {
                token: 1,
                name: "Inert friend".into(),
                presence: String::new(),
                online: true,
            },
            status: String::new(),
            score: "125 Gamerscore".into(),
            about: "Inert bio".into(),
            location: String::new(),
            history: vec!["Fixture game".into()],
            history_status: String::new(),
            retry: false,
        });
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        apply_panel(&view, &model, Some(&old));
        assert!(view.get_profile_open());
        assert!(!view.get_chat_open());
        assert_eq!(view.get_profile_history().row_count(), 1);
        if let Some(path) = std::env::var_os("NEXUS_GUIDE_PROFILE_CAPTURE") {
            slint::platform::update_timers_and_animations();
            let buffer = view.window().take_snapshot().unwrap();
            image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
                .unwrap()
                .save(path)
                .unwrap();
        }
        click(100., 181.);
        assert_eq!(events.borrow().last(), Some(&Action::OpenProfile(1)));
        let without_party = model.clone();
        model.profile.as_mut().unwrap().party = Some((71, "Invite to Party".into()));
        apply_panel(&view, &model, Some(&without_party));
        assert_eq!(view.get_profile_party_token(), 71);
        click(100., 181.);
        assert_eq!(events.borrow().last(), Some(&Action::ProfileParty(71)));
        click(45., 79.);
        assert_eq!(events.borrow().last(), Some(&Action::CloseProfile));
        let previous = model.clone();
        model.profile = None;
        window.set_size(PhysicalSize::new(CHAT_WIDTH, HEIGHT));
        apply_panel(&view, &model, Some(&previous));
        assert!(view.get_chat_open());
        assert_eq!(view.get_draft(), "keep my draft");
        assert_eq!(view.get_profile_history().row_count(), 0);
    }

    #[test]
    fn native_overlay_real_scene_uses_game_bar_controls_and_keeps_draft_on_failed_send() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        set_brand(&view);
        view.set_roster_right(true);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        let open = Rc::new(Cell::new(0));
        let last_open = open.clone();
        view.on_open_chat(move |token| last_open.set(token));
        let mut model = sample_panel();
        apply_panel(&view, &model, None);
        let click = |x, y| {
            let position = LogicalPosition::new(x, y);
            view.window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            view.window().dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
            view.window().dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
        };
        click(162., 131.);
        assert_eq!(open.get(), 1);
        model.chat = Some(Chat {
            token: 1,
            name: "Rony".into(),
            online: true,
            presence: "Online".into(),
            messages: vec![
                Message {
                    author: "Rony".into(),
                    text: "Máš ještě místo?".into(),
                    time: "22:46".into(),
                    mine: false,
                },
                Message {
                    author: "Ty".into(),
                    text: "Jo, pošlu ti pozvánku.".into(),
                    time: "22:47".into(),
                    mine: true,
                },
            ],
            ..Chat::default()
        });
        window.set_size(PhysicalSize::new(CHAT_WIDTH, HEIGHT));
        apply_panel(&view, &model, None);
        view.set_can_compose(true);
        let invites = Rc::new(Cell::new(0));
        let clicked_invite = invites.clone();
        view.on_invite(move |token| clicked_invite.set(token));
        click(395., 87.);
        assert_eq!(invites.get(), 0, "Unavailable must not dispatch");
        let previous = model.clone();
        model.invite_enabled = true;
        model.chat_invite_enabled = true;
        model.invite_reason = "Pozvánka vyžaduje online lobby s volným místem.".into();
        model.chat_invite_reason = model.invite_reason.clone();
        apply_panel(&view, &model, Some(&previous));
        click(395., 87.);
        assert_eq!(invites.get(), 1);
        invites.set(0);
        click(658., 131.);
        assert_eq!(invites.get(), 1);
        let compose = Rc::new(Cell::new(false));
        let clicked = compose.clone();
        view.on_compose(move || clicked.set(true));
        click(62., 401.);
        assert!(compose.get());
        if let Some(path) = std::env::var_os("NEXUS_OVERLAY_CAPTURE") {
            slint::platform::update_timers_and_animations();
            let buffer = view.window().take_snapshot().unwrap();
            image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
                .unwrap()
                .save(path)
                .unwrap();
        }
        view.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        view.set_typing(true);
        view.invoke_focus_compose();
        let out = Rc::new(std::cell::RefCell::new(None));
        let reply = out.clone();
        view.on_send(move |token, text| {
            reply.replace(Some((token, text.to_string())));
        });
        for text in ["A", "h", "o", "j", "ř"] {
            view.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.into() });
            view.window()
                .dispatch_event(WindowEvent::KeyReleased { text: text.into() });
        }
        assert_eq!(view.get_draft(), "Ahojř");
        click(390., 401.);
        assert_eq!(out.borrow().as_ref(), Some(&(1, "Ahojř".into())));
        let old = model.clone();
        model.chat.as_mut().unwrap().status = "Delivery could not be confirmed".into();
        apply_panel(&view, &model, Some(&old));
        assert_eq!(view.get_draft(), "Ahojř");
        let old = model.clone();
        model.chat.as_mut().unwrap().sent = 1;
        apply_panel(&view, &model, Some(&old));
        assert_eq!(view.get_draft(), "");
    }

    #[test]
    fn native_overlay_outgoing_picker_stages_separately_from_confirmation() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        let mut panel = sample_panel();
        panel.incoming_title = "Game invitations".into();
        panel.cancel_label = "Cancel".into();
        panel.recipients = vec!["Friend".into(), "Ada".into(), "Ben".into()];
        panel.outgoing = vec![OutgoingInvite {
            token: 17,
            title: "Fixture game".into(),
            phase: "Choose a friend below, then send an invitation.".into(),
            choosing: true,
            can_choose: true,
            can_send: false,
            can_cancel: true,
            recipient: "Friend".into(),
            send_label: "Invite".into(),
        }];
        let actions = Rc::new(std::cell::RefCell::new(Vec::new()));
        let out = actions.clone();
        view.on_stage_outgoing(move |token, label| {
            out.borrow_mut()
                .push(Action::StageOutgoing(token, label.into()))
        });
        let out = actions.clone();
        view.on_submit_outgoing(move |token, send| {
            out.borrow_mut().push(Action::SubmitOutgoing(token, send))
        });
        let click = |x, y| {
            let position = LogicalPosition::new(x, y);
            view.window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            view.window().dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
            view.window().dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
        };
        let key = |key: slint::platform::Key| {
            view.window()
                .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            view.window()
                .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        };
        apply_panel(&view, &panel, None);
        click(100., 236.);
        assert!(actions.borrow().is_empty());
        click(130., 198.);
        key(slint::platform::Key::DownArrow);
        key(slint::platform::Key::Return);
        assert_eq!(
            *actions.borrow(),
            vec![Action::StageOutgoing(17, "Ada".into())]
        );
        let previous = panel.clone();
        panel.outgoing[0].recipient = "Ada".into();
        panel.outgoing[0].can_send = true;
        apply_panel(&view, &panel, Some(&previous));
        click(100., 236.);
        click(270., 236.);
        assert_eq!(
            *actions.borrow(),
            vec![
                Action::StageOutgoing(17, "Ada".into()),
                Action::SubmitOutgoing(17, true),
                Action::SubmitOutgoing(17, false)
            ]
        );
        if let Some(path) = std::env::var_os("NEXUS_GUIDE_PICKER_CAPTURE") {
            let buffer = view.window().take_snapshot().unwrap();
            image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
                .unwrap()
                .save(path)
                .unwrap();
        }
    }

    #[test]
    fn gamepad_desktop_overlay_focus_scroll_and_activate() {
        use crate::input::PadFrame;
        let mailbox=Arc::new(Mutex::new(Mailbox::default()));
        let Scene{window,view,..}=scene(&mailbox,Side::Right).unwrap();
        window.set_size(PhysicalSize::new(WIDTH,HEIGHT));view.show().unwrap();
        let mut panel=sample_panel();
        for token in 5..=30 { panel.people.push(Person{token,name:format!("Friend {token}"),presence:"Online".into(),online:true}); }
        apply_panel(&view,&panel,None);
        let mut nav=pad::Navigation::default();let mut at=Instant::now();
        let mut tap=|c:&mut pad::Navigation,key:usize|{
            let mut s=PadFrame::default();
            at+=Duration::from_millis(20);c.input(&s,at,true,view.window());
            if key==99{return pad::Effect::Idle;}if key==98{s.left_y=0.9;}else{s.buttons[key]=true;}at+=Duration::from_millis(20);c.input(&s,at,true,view.window())
        };
        tap(&mut nav,99);
        let first=nav.selected().unwrap().center();
        let mut buf=vec![0;WIDTH as usize*HEIGHT as usize*4];nav.paint(&mut buf,WIDTH,HEIGHT);
        assert!(buf.chunks_exact(4).filter(|p|*p==0xff8affbdu32.to_ne_bytes()).count()>100);
        tap(&mut nav,15);assert!(nav.selected().unwrap().center().x>first.x);
        tap(&mut nav,14);assert_eq!(nav.selected().unwrap().center(),first);
        for i in 1..20 {assert_eq!(tap(&mut nav,if i%2==0{13}else{98}),pad::Effect::Changed,"{i}");}
        assert!(nav.selected().unwrap().center().y<HEIGHT as f32);
        tap(&mut nav,0);assert_eq!(mailbox.lock().unwrap().actions.pop_front(),Some(Action::OpenChat(20)));
        tap(&mut nav,12);tap(&mut nav,0);assert_eq!(mailbox.lock().unwrap().actions.pop_front(),Some(Action::OpenChat(19)));
        let mut stick=PadFrame::default();
        nav.input(&stick,at,true,view.window());stick.left_y=0.25;
        assert_eq!(nav.input(&stick,at,true,view.window()),pad::Effect::Idle);
        stick.left_y=-0.9;assert_eq!(nav.input(&stick,at,true,view.window()),pad::Effect::Changed);
        for _ in 0..3{at+=Duration::from_millis(100);assert_eq!(nav.input(&stick,at,true,view.window()),pad::Effect::Idle);}
        at+=Duration::from_millis(100);assert_eq!(nav.input(&stick,at,true,view.window()),pad::Effect::Changed);
        stick.left_y=0.;stick.right_y=1.;at+=Duration::from_millis(35);
        assert_eq!(nav.input(&stick,at,true,view.window()),pad::Effect::Changed);assert!(nav.selected().is_some());
        nav.invalidate();let mut held=PadFrame::default();held.buttons[0]=true;nav.input(&held,at,true,view.window());assert!(mailbox.lock().unwrap().actions.is_empty());
        assert!(!pad::back(&view));view.set_chat_open(true);assert!(pad::back(&view));
        assert_eq!(mailbox.lock().unwrap().actions.pop_front(),Some(Action::CloseChat));
        let mut s=PadFrame::default();nav.typing(&s,at);s.buttons[0]=true;
        assert_eq!(nav.typing(&s,at),pad::Effect::Idle);s.buttons[0]=false;nav.typing(&s,at);s.buttons[1]=true;
        assert_eq!(nav.typing(&s,at),pad::Effect::Escape);
    }

    #[test]
    fn gamepad_desktop_overlay_friend_refresh_chat_and_history() {
        use crate::input::PadFrame;
        let mailbox=Arc::new(Mutex::new(Mailbox::default()));
        let Scene{window,view,compose,..}=scene(&mailbox,Side::Right).unwrap();
        window.set_size(PhysicalSize::new(WIDTH,HEIGHT));view.show().unwrap();
        let mut panel=sample_panel();
        for token in 5..=18 { panel.people.push(Person{token,name:format!("Friend {token}"),presence:"Online".into(),online:true}); }
        let mut nav=pad::Navigation::default();let mut at=Instant::now();
        let apply=|nav:&mut pad::Navigation,p:&Panel,old:Option<&Panel>|{
            apply_panel(&view,p,old);view.set_can_compose(p.chat.is_some());nav.panel(&view);
            slint::platform::update_timers_and_animations();view.window().take_snapshot().unwrap();
        };
        let mut tick=|nav:&mut pad::Navigation,key:usize|{
            let mut s=PadFrame::default();
            match key {90=>s.left_y=0.9,91=>{s.left_y=0.59;s.left_x=0.63;},92=>s.left_y=-0.9,93=>s.right_y=-1.,99=>(),k=>s.buttons[k]=true}
            at+=Duration::from_millis(35);nav.input(&s,at,true,view.window())
        };
        apply(&mut nav,&panel,None);tick(&mut nav,99);let start=nav.selected();
        tick(&mut nav,90);let row=nav.selected();assert_ne!(start,row);
        tick(&mut nav,91);assert_eq!(nav.selected(),row,"diagonal jitter");
        tick(&mut nav,92);assert_eq!(nav.selected(),start,"immediate reversal");
        for _ in 1..12 {tick(&mut nav,99);tick(&mut nav,13);}
        let previous=panel.clone();panel.people.reverse();apply(&mut nav,&panel,Some(&previous));
        tick(&mut nav,0);assert!(mailbox.lock().unwrap().actions.is_empty());
        tick(&mut nav,99);tick(&mut nav,0);assert_eq!(mailbox.lock().unwrap().actions.pop_front(),Some(Action::OpenChat(12)));
        let mut chat=panel.clone();chat.chat=Some(Chat{token:12,name:"Friend 12".into(),messages:(1..=30).map(|i|Message{author:"Fixture".into(),text:format!("Message {i}"),time:"12:00".into(),mine:false}).collect(),..Default::default()});
        window.set_size(PhysicalSize::new(CHAT_WIDTH,HEIGHT));apply(&mut nav,&chat,Some(&panel));
        tick(&mut nav,99);let editor=nav.selected();view.invoke_scroll_end();
        tick(&mut nav,93);assert!(view.get_history_gap()>10.);assert_eq!(nav.selected(),editor);
        tick(&mut nav,99);tick(&mut nav,0);assert!(compose.replace(false));
        assert!(pad::back(&view));assert_eq!(mailbox.lock().unwrap().actions.pop_front(),Some(Action::CloseChat));
        window.set_size(PhysicalSize::new(WIDTH,HEIGHT));apply(&mut nav,&previous,Some(&chat));
        tick(&mut nav,99);tick(&mut nav,0);assert_eq!(mailbox.lock().unwrap().actions.pop_front(),Some(Action::OpenChat(12)));
    }

    #[test]
    fn gamepad_desktop_overlay_uses_exact_slint_hit_targets() {
        use crate::input::PadFrame;
        use pad::{Navigation,Effect};
        let mailbox=Arc::new(Mutex::new(Mailbox::default()));
        let Scene{window,view,..}=scene(&mailbox,Side::Right).unwrap();
        window.set_size(PhysicalSize::new(WIDTH,HEIGHT));
        view.show().unwrap();
        let mut panel=sample_panel();
        apply_panel(&view,&panel,None);
        let mut nav=Navigation::default();
        let mut at=Instant::now();
        let mut tick=|nav:&mut Navigation,button:Option<usize>,visible:bool| {
            let mut sample=PadFrame::default();
            if let Some(i)=button {if i==17{sample.left_y=1.;}else{sample.buttons[i]=true;}}
            at+=Duration::from_millis(20);
            nav.input(&sample,at,visible,view.window())
        };
        tick(&mut nav,Some(9),true);
        tick(&mut nav,None,true);
        let y=nav.selected().unwrap().center().y;
        tick(&mut nav,Some(17),true);
        assert!(nav.selected().unwrap().center().y>y);
        tick(&mut nav,None,true);tick(&mut nav,Some(12),true);
        tick(&mut nav,None,true);
        tick(&mut nav,Some(0),false);
        tick(&mut nav,Some(0),true);
        assert!(mailbox.lock().unwrap().actions.is_empty());
        tick(&mut nav,None,true);
        tick(&mut nav,Some(0),true);
        tick(&mut nav,Some(0),true);
        assert_eq!(mailbox.lock().unwrap().actions.drain(..).collect::<Vec<_>>(),vec![Action::OpenChat(1)]);
        let previous=panel.clone();
        panel.incoming_title="Game invitations".into();panel.accept_label="Accept".into();
        panel.incoming=vec![IncomingInvite{token:14400,title:"Fixture title".into(),detail:"Invitation from Fixture sender".into(),enabled:true}];
        apply_panel(&view,&panel,Some(&previous));
        nav.invalidate();
        tick(&mut nav,None,true);tick(&mut nav,Some(0),true);
        assert_eq!(mailbox.lock().unwrap().actions.pop_front(),Some(Action::AcceptIncoming(14400)));
        let previous=panel.clone();panel.incoming[0].enabled=false;
        apply_panel(&view,&panel,Some(&previous));
        tick(&mut nav,None,true);tick(&mut nav,Some(0),true);
        assert!(mailbox.lock().unwrap().actions.is_empty());
        tick(&mut nav,None,true);assert_eq!(tick(&mut nav,Some(1),true),Effect::Escape);
        nav.invalidate();let mut bytes=vec![0;4*20*20];nav.paint(&mut bytes,20,20);
        assert!(bytes.iter().all(|v|*v==0));
    }

    #[test]
    fn native_overlay_incoming_invite_hits_only_enabled_accept_control() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        set_brand(&view);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        let mut panel = sample_panel();
        panel.incoming_title = "Game invitations".into();
        panel.accept_label = "Accept".into();
        panel.incoming = vec![IncomingInvite {
            token: 14400,
            title: "Fixture title".into(),
            detail: "Invitation from Fixture sender".into(),
            enabled: true,
        }];
        let clicked = Rc::new(Cell::new(0));
        let out = clicked.clone();
        view.on_accept_incoming(move |token| out.set(token));
        let click = |x, y| {
            let position = LogicalPosition::new(x, y);
            view.window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            view.window().dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
            view.window().dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
        };
        apply_panel(&view, &panel, None);
        click(60., 155.);
        assert_eq!(clicked.get(), 0);
        click(265., 155.);
        assert_eq!(clicked.get(), 14400);
        if let Some(path) = std::env::var_os("NEXUS_GUIDE_INCOMING_CAPTURE") {
            let buffer = view.window().take_snapshot().unwrap();
            image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
                .unwrap()
                .save(path)
                .unwrap();
        }
        let before = panel.clone();
        panel.incoming[0].enabled = false;
        clicked.set(0);
        apply_panel(&view, &panel, Some(&before));
        click(265., 155.);
        assert_eq!(clicked.get(), 0);
        eprintln!(
            "[guide-incoming-scene] real-pointer=true exact-token=true disabled-no-callback=true"
        );
    }

    #[test]
    #[ignore = "requires a private virtual Wayland compositor and its isolated input fixture"]
    fn native_overlay_receives_compositor_keyboard_only_in_explicit_composer() {
        let fixture = std::env::var_os("NEXUS_OVERLAY_INPUT_FIXTURE")
            .expect("Use the isolated input fixture");
        assert_eq!(
            std::env::var("WAYLAND_DISPLAY").as_deref(),
            Ok("nexus-fixture")
        );
        assert!(std::env::var_os("XDG_RUNTIME_DIR")
            .is_some_and(|p| p.to_string_lossy().contains("virtual-runtime")));
        let mut panel = sample_panel();
        panel.chat = Some(Chat {
            token: 1,
            name: "Fixture friend".into(),
            online: true,
            ..Chat::default()
        });
        let worker = Worker::start(panel, Side::Left).unwrap();
        wait_frame(&worker, 2).unwrap();
        let output = std::process::Command::new(fixture).output().unwrap();
        assert!(
            output.status.success(),
            "Virtual input helper failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let timeout = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(Action::Send(token, text)) = worker.actions().pop_front() {
                assert_eq!(
                    (token, text.as_str()),
                    (1, "hi"),
                    "Keys typed before targeting the composer must not be sent"
                );
                break;
            }
            assert!(
                Instant::now() < timeout,
                "No composed message from the real Wayland input path"
            );
            thread::sleep(Duration::from_millis(10));
        }
        worker.stop();
        worker.reap().unwrap();
    }

    #[test]
    fn native_overlay_pixel_and_buffer_contract() {
        assert_eq!(layout(360, 180).unwrap(), (64_800, 1440));
        for dimensions in [(0, 1), (1, 0), (u32::MAX, 1), (1, 1025)] {
            assert!(layout(dimensions.0, dimensions.1).is_err());
        }
        assert_eq!(argb(PremultipliedRgbaColor::default()), [0; 4]);
        assert_eq!(
            u32::from_ne_bytes(argb(PremultipliedRgbaColor {
                alpha: 128,
                red: 64,
                green: 32,
                blue: 16
            })),
            0x80402010
        );
    }
}
