//! Sidebar player selection. Only Settings can opt into account retention.
use super::*;
use crate::core_saved_players as saved;

impl Controller {
    pub(super) fn open_player_panel(&mut self, ui: &App) {
        if !self.current_input_scope(ui).starts_with("page:") || self.wizard_active() {
            return;
        }
        // A previous opening (including a late reply) is not evidence that a
        // saved credential is still present. Recheck metadata, never Show.
        self.saved_players_read = SavedPlayersRead::Idle;
        self.saved_list_attempted = false;
        // Manage can leave this overlay on the return stack of another page.
        // A new sidebar opening belongs to the page that invoked it, unlike
        // Back from the nested switch confirmation, which restores its row.
        self.focus_stack.retain(|(scope, _)| scope != "players");
        self.players_open = true;
        self.focused = 1001;
        self.text_entry_active = false;
        ui.invoke_focus_navigation();
        self.paint(ui);
    }

    fn account_section(&mut self, ui: &App, wire: &Wire) {
        self.players_open = false;
        ui.set_settings_show_accounts(true);
        self.navigate_live(ui, wire, "settings");
        self.focus_moved(ui, 6203);
    }

    fn needs_player_consent(&self) -> bool {
        !SettingsVm::from_json(&self.snapshot).multi_account_enabled
            || AuthVm::from_json(&self.snapshot).saved_accounts_enabled == Some(false)
    }

    pub(crate) fn player_add_enabled(&self) -> bool {
        !self.account_busy()
            && !self.library_profile_active()
            && self.management_available()
            && self.account_sign_in_available()
            && self.implemented(crate::core_logout::METHOD)
            && self.role_args(false).is_some()
            && (self.needs_player_consent() || self.player_signin_args().is_some())
    }

    pub(crate) fn player_switch_enabled(&self) -> bool {
        !self.account_busy()
            && !self.library_profile_active()
            && self.implemented(saved::USE)
            && self.saved_players().is_some()
    }

    pub(crate) fn player_panel_note(&self, auth: &AuthVm) -> String {
        let key = if auth.stored.is_none() || !self.companion_note.is_empty() {
            "auth.players_refresh"
        } else if self.library_profile_active() {
            "auth.players_busy"
        } else if self.account_request_pending(saved::READ)
            || self.account_request_pending(crate::core_saved_accounts::READ)
        {
            "ui.loading_ba3bbbe"
        } else if self.account_busy() {
            "auth.busy_player"
        } else if auth.stored == Some(false) && auth.player.is_none() {
            "ui.sign_in_to_your_microsoft_account_in_settings_fi_187cd60"
        } else if !self.management_available()
            || !self.implemented(saved::READ)
            || (self.snapshot.flag("savedPlayersProbeOnRead") != Some(true)
                && self.snapshot.flag("savedPlayersSupported") != Some(true))
        {
            "auth.players_unsupported"
        } else if !self.account_sign_in_available() {
            "native.microsoft_sign_in_is_unavailable_f8452baa63"
        } else if self.needs_player_consent() {
            if self.player_add_enabled() {
                "players.opt_in"
            } else {
                return String::new();
            }
        } else if auth.saved_accounts_enabled.is_none() && self.saved_list_attempted {
            "auth.players_refresh"
        } else if matches!(self.saved_players_read, SavedPlayersRead::Checked(None))
            || !self.implemented(saved::USE)
        {
            "message.saved_xbox_players_are_unavailable_with_this_backend_or_prof_78a3cc4cac"
        } else {
            return String::new();
        };
        self.lang.t(key)
    }

    pub(super) fn player_panel_intent(
        &mut self,
        ui: &App,
        wire: &Wire,
        ready: bool,
        action: &str,
        target: &str,
    ) {
        match action {
            "players-close" => {
                self.players_open = false;
                self.paint(ui);
            }
            "players-manage" => self.account_section(ui, wire),
            "players-current" => {
                if ready && self.can_open_full_profile("me") {
                    self.players_open = false;
                    self.open_own_profile(ui, wire, ready);
                } else {
                    self.account_section(ui, wire);
                }
            }
            "players-switch" if ready && self.player_switch_enabled() => {
                self.confirm_saved_player(ui, saved::USE, target);
            }
            "players-add" if ready && self.player_add_enabled() => {
                if self.needs_player_consent() {
                    self.account_section(ui, wire);
                } else if let Some(args) = self.player_signin_args() {
                    self.begin_signin_browser(ui, args);
                }
            }
            _ => {}
        }
    }
}
