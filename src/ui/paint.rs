// Paint step: writes the complete view model into the Slint window. It is the
// only place that touches window properties, so no page can show stale state
// and every control receives a value derived from the current snapshot.

use crate::controller::{Controller, TitleOrder, library_grid_filter, package_bytes};
use crate::domain::json::{Fields, Json};
use crate::domain::snapshot::{self, AuthVm, BackendVm, GameVm, SettingsVm};
use crate::game_tools::{DUAL_SENSE, DUAL_SHOCK_4};
use crate::generated::{App, GameCard, NavRow, RecentRow, Icons, QueuePreviewRow};
use slint::ComponentHandle;
use crate::ui::models::{model,sync_control_rows,sync_model};
use slint::Model;

fn component_transfer_detail(progress: &Json, active_id: &str, t: &crate::i18n::Lang) -> Option<String> {
    let transfer = progress.get("transfer")?;
    if transfer.text("componentId") != Some(active_id) { return None; }
    let positive_integer = |field: &str| transfer.number(field)
        .filter(|n| n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(n));
    let received = positive_integer("receivedBytes")? as u64;
    let percent = if transfer.get("totalBytes")?.is_null() {
        None
    } else {
        let total = positive_integer("totalBytes")? as u64;
        if received >= total { return None; }
        Some((u128::from(received) * 100 / u128::from(total)).to_string())
    };
    let rate = positive_integer("bytesPerSecond").map(|n| {
        if n < 1024.0 { format!("{n:.0} B/s") }
        else if n < 1048576.0 { format!("{:.2} KiB/s", n / 1024.0) }
        else { format!("{:.2} MiB/s", n / 1048576.0) }
    });
    Some(match (percent, rate) {
        (Some(percent), Some(rate)) => t.t_values("updates.download_percent_rate", &[("percent", &percent), ("rate", &rate)]),
        (Some(percent), None) => t.t_values("updates.download_percent", &[("percent", &percent)]),
        (None, Some(rate)) => t.t_values("updates.download_rate", &[("rate", &rate)]),
        (None, None) => t.t("ui.downloading_37b3455"),
    })
}

fn paint_component_checklist(ui: &App, ctrl: &Controller, t: &crate::i18n::Lang) -> Option<String> {
    let data = ctrl.dialog.as_ref().filter(|dialog| dialog.kind == "component-update-running")
        .and_then(|dialog| ctrl.component_update_checklist(&dialog.target));
    let review = ctrl.dialog.as_ref().is_some_and(|dialog| dialog.kind == "component-update-preview");
    let mut rows = if review { ctrl.component_update_review_rows.clone() } else { Vec::new() };
    let mut summary = String::new();
    let mut fraction = 0.0;
    let mut indeterminate = false;
    let mut active_title = None;
    if let Some((plan, progress)) = data {
        let items = plan.items("items");
        let total = items.iter().filter(|item| item.text("state") == Some("ready")).count();
        let mut results = std::collections::BTreeMap::new();
        let mut active = None;
        let measured = progress.and_then(|progress| {
            let actual = progress.get("items")?.as_list()?;
            if actual.len() > items.len() { return None; }
            let mut verified = std::collections::BTreeMap::new();
            for row in actual {
                let id = row.text("id")?;
                if !items.iter().any(|item| item.text("id") == Some(id)) || verified.insert(id, row).is_some() {
                    return None;
                }
            }
            if let Some(id) = progress.text("activeId") {
                if verified.contains_key(id) || !items.iter().any(|item| item.text("id") == Some(id) && item.text("state") == Some("ready")) {
                    return None;
                }
                active = Some(id);
            }
            results = verified;
            Some(())
        }).is_some();
        let mut done = 0;
        for item in items.iter().take(12) {
            let Some(id) = item.text("id") else { continue };
            let label: String = item.text("label").unwrap_or(id).chars().filter(|ch| !ch.is_control()).take(112).collect();
            let title = if label.is_empty() { t.t("native.component") } else { t.text(&label) };
            let cleanup=progress.filter(|_|active==Some(id) && id.starts_with("runtime-")).and_then(|p|p.text("cleanupPhase"));
            if active == Some(id) {
                active_title = Some(cleanup.map(|phase|t.text(phase)).or_else(||progress.and_then(|progress| component_transfer_detail(progress, id, t))).unwrap_or_else(|| title.clone()));
            }
            let row = results.get(id).copied();
            let (key, tone) = match row.and_then(|row| row.text("outcome")) {
                Some("updated") => {
                    if item.text("state") == Some("ready") { done += 1; }
                    (if matches!(id, "launcher" | "backend") && row.is_some_and(|row| row.flag("committed") == Some(true)) {
                        "updates.restart_pending"
                    } else { "updates.updated" }, "done")
                }
                Some("failed-before-commit") => ("native.failed_before_applying_28c8b2eeb1", "attention"),
                Some("committed-needs-attention") => ("native.applied_needs_attention_d618131048", "attention"),
                Some("stale") => ("native.stale_plan_6422449330", "attention"),
                Some("not-run") => ("updates.not_run", "idle"),
                Some("skipped") => ("updates.skipped", "idle"),
                Some("deferred") => ("updates.deferred", "idle"),
                Some("unchanged") => ("updates.unchanged", "idle"),
                Some(_) => ("native.result_could_not_be_verified_72141c5376", "attention"),
                None if cleanup.is_some() => ("ui.installed_f8b32f4", "active"),
                None if active == Some(id) => ("updates.in_progress", "active"),
                None => (match item.text("state") {
                    Some("skipped") => "updates.skipped",
                    Some("unchanged") => "updates.unchanged",
                    Some("deferred") => "updates.deferred",
                    Some("ready") if measured => "updates.queued",
                    _ => "updates.not_reported",
                }, "idle"),
            };
            rows.push(crate::generated::ComponentUpdateRow { title: title.into(), detail: Default::default(), status: t.t(key).into(), tone: tone.into() });
        }
        indeterminate = !measured || total == 0;
        if indeterminate {
            summary = t.t_values("updates.planned_count", &[("total", &total.to_string())]);
        } else {
            fraction = done as f32 * 100.0 / total as f32;
            summary = t.t_values("updates.finished_count", &[("done", &done.to_string()), ("total", &total.to_string())]);
        }
    }
    ui.set_dialog_update_review(review);
    ui.set_dialog_update_rows(sync_model(ui.get_dialog_update_rows(), rows));
    ui.set_dialog_update_summary(summary.into());
    ui.set_dialog_update_completion(fraction);
    ui.set_dialog_update_indeterminate(indeterminate);
    active_title
}

fn same_game_controls(a: &GameCard, b: &GameCard) -> bool {
    a.key == b.key && a.product == b.product && a.action == b.action
        && a.focus_id == b.focus_id && a.action_id == b.action_id && a.menu_id == b.menu_id
}

/// Builds one typed row for the shared `GameCard` model.
#[allow(clippy::too_many_arguments)]
fn card_row(
    key: &str,
    title: &str,
    subtitle: &str,
    line3: &str,
    image: Option<slint::Image>,
    fit: bool,
    status: &str,
    status_tone: &str,
    focus_id: i32,
    menu_id: i32,
) -> GameCard {
    let loaded = image.is_some();
    GameCard {
        key: key.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        line3: line3.into(),
        art: image.unwrap_or_default(),
        loaded,
        fit,
        badge: Default::default(),
        badge_tone: Default::default(),
        status: status.into(),
        status_tone: status_tone.into(),
        transfer_percent: -1.,
        action: Default::default(),
        action_enabled: false,
        busy: false,
        focus_id,
        action_id: 0,
        menu_id,
        product: false,
    }
}

fn queue_status(t: &crate::i18n::Lang, status: &str) -> String {
    match status {
        "queued" => return t.t("ui.queued_661ff40"),
        "running" => return t.t("downloads.running"),
        "paused" => return t.t("ui.paused_e159b06"),
        "failed" => return t.t("downloads.failed"),
        "cancelled" => return t.t("downloads.cancelled"),
        "interrupted" => return t.t("native.interrupted_132d124d6b"),
        "complete" => return t.t("downloads.complete"),
        _ => (),
    }
    // Keep the previous display fallback for unknown status identifiers.
    let mut chars = status.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

const QUEUE_PREVIEW_LIMIT: usize = 6;

fn queue_cover(ctrl: &mut Controller, task: &snapshot::DownloadVm, games: &[GameVm]) -> Option<slint::Image> {
    let game = games.iter().find(|g| task.game_id.as_deref() == Some(g.id.as_str())
        || g.store_id.as_deref() == Some(task.product_id.as_str()) || g.offer_product_id.as_deref() == Some(task.product_id.as_str()));
    let catalog = ctrl.store_product(&task.product_id);
    let art = task.cover_url.as_deref().filter(|url| !url.is_empty())
        .or_else(|| game.and_then(|g| g.art(false)))
        .or_else(|| catalog.as_ref().and_then(|g| g.text("squareUrl").or_else(|| g.text("posterUrl"))))
        .or_else(|| ctrl.cached_product_art(&task.product_id, false)).map(str::to_owned);
    ctrl.peek_art(art.as_deref())
}

// Prefer an already decoded panorama for this transfer only. The queue
// should not start a full-resolution fetch on every progress notification.
fn queue_banner(ctrl: &mut Controller, task: &snapshot::DownloadVm, games: &[GameVm]) -> Option<slint::Image> {
    let game = games.iter().find(|g| task.game_id.as_deref() == Some(g.id.as_str()))
        .or_else(|| games.iter().find(|g| !task.product_id.is_empty() && g.matches_product(&task.product_id)));
    let recent = game.and_then(|g| ctrl.recent_hero(g, false));
    let catalog = ctrl.store_product(&task.product_id);
    let original = game.and_then(|g|g.hero_url.as_deref()).or_else(|| catalog.as_ref()?.text("heroUrl"))
        .or_else(||ctrl.cached_product_art(&task.product_id, true)).map(str::to_owned);
    [recent, original].into_iter().flatten().find_map(|url| ctrl.images().peek(&url)
        .or_else(||ctrl.images().peek(&format!("nexus-thumb:{url}"))))
}

fn preview_state(t: &crate::i18n::Lang, task: &snapshot::DownloadVm) -> String {
    match task.status.as_str() {
        _ if task.kind.as_deref() == Some("update") && task.cancelling => t.t("native.cancelling_20d55e8c33"),
        _ if task.kind.as_deref() == Some("update") && task.control_pending => t.t("ui.working_5474eef"),
        "queued" if task.kind.as_deref() == Some("update") && task.phase == "initializing" => t.t("ui.preparing_5d1fa38"),
        "paused" if task.kind.as_deref() == Some("update") && task.recovered && !task.can_resume_recovered => t.t("native.interrupted_132d124d6b"),
        "queued" | "paused" => queue_status(t, &task.status),
        _ if task.cancelling => t.t("native.cancelling_20d55e8c33"),
        _ if task.kind.as_deref() == Some("update") && matches!(task.phase.as_str(), "initializing" | "metadata" | "Preparing installation…") => t.t("ui.preparing_5d1fa38"),
        _ if task.kind.as_deref() == Some("update") => t.t("updates.in_progress"),
        _ if matches!(task.phase.as_str(), "finalizing" | "complete") => t.t("native.installing_8749b1693f"),
        _ => t.t("ui.downloading_37b3455"),
    }
}

// For updates, downloadedBytes counts reconstructed output, not network traffic.
fn update_amount(t: &crate::i18n::Lang, current: Option<f64>, total: Option<f64>) -> String {
    let current = current.filter(|n| n.is_finite() && *n >= 0.).map(snapshot::size_text);
    if let Some(total) = total.filter(|n| n.is_finite() && *n > 0.) {
        format!("{} / {}", current.unwrap_or_else(|| t.t("ui.size_pending_aedf846")), snapshot::size_text(total))
    } else {
        current.unwrap_or_else(|| t.t("ui.size_not_reported_yet_0686eec"))
    }
}

fn queue_preview_row(t: &crate::i18n::Lang, task: &snapshot::DownloadVm, cover: Option<slint::Image>) -> QueuePreviewRow {
    let queued = task.status == "queued";
    let current = task.downloaded_bytes.filter(|n| n.is_finite() && *n >= 0.0);
    let total = task.total_bytes.filter(|n| n.is_finite() && *n > 0.0);
    let detail = if queued {
        t.t("ui.waiting_to_start_f5e5f81")
    } else if task.kind.as_deref() == Some("update") {
        update_amount(t, current, total)
    } else if let Some(total) = total {
        let current = current.map(snapshot::size_text).unwrap_or_else(|| t.t("ui.size_pending_aedf846"));
        format!("{} / {}", current, snapshot::size_text(total))
    } else if let Some(current) = current {
        let size = snapshot::size_text(current);
        t.t_values("ui.downloaded_6d09ba2", &[("size", &size)])
    } else {
        t.t("ui.size_not_reported_yet_0686eec")
    };
    let ceiling = if task.kind.as_deref() == Some("update") { 99. } else { 100. };
    let progress = task.progress.filter(|value| !queued && value.is_finite()).map(|value| value.clamp(0., ceiling));
    let state = preview_state(t, task);
    let percent = progress.filter(|_| task.running() && !task.cancelling).map(|value| format!("{}%", value.round() as i64));
    QueuePreviewRow {
        title: task.title.as_str().into(), detail: detail.into(), marker: percent.as_deref().unwrap_or(&state).into(),
        state: state.into(), percent: percent.unwrap_or_default().into(),
        progress: progress.unwrap_or_default() as f32,
        indeterminate: task.running() && !task.cancelling && progress.is_none(),
        cover_loaded: cover.is_some(), cover: cover.unwrap_or_default(),
    }
}

fn paint_queue_preview(ctrl: &mut Controller, ui: &App, t: &crate::i18n::Lang, snapshot: &Json, games: &[GameVm]) {
    let mut active = snapshot::active_downloads(snapshot);
    active.sort_by_key(|task| task.status == "queued");
    let queued = active.partition_point(|task| task.status != "queued");
    active[queued..].reverse();
    // The active transfer wins over older paused checkpoints; the remaining
    // queued entries keep the same FIFO order as the full queue page.
    active.sort_by_key(|task| !task.running());
    ui.set_queue_active(ctrl.page == "downloads");
    ui.set_queue_preview_count(active.len().min(i32::MAX as usize) as i32);
    ui.set_queue_preview_more(t.t("native.open_install_queue_to_see_all_items_02220267ac").into());
    let rows: Vec<_> = active.iter().take(QUEUE_PREVIEW_LIMIT).map(|task| {
        queue_preview_row(t, task, queue_cover(ctrl, task, games))
    }).collect();
    if let (Some(task), Some(row)) = (active.first(), rows.first()) {
        let state = preview_state(t, task);
        let label = if active.len() == 1 { state } else { format!("{state} (1/{})", active.len()) };
        ui.set_queue_title(label.into());
        ui.set_queue_detail(row.title.clone());
        ui.set_queue_head(row.clone());
    } else {
        ui.set_queue_title(t.t("ui.install_queue_128d2c9").into());
        ui.set_queue_detail(t.t("ui.manage_installations_88e169c").into());
        ui.set_queue_head(QueuePreviewRow::default());
    }
    ui.set_queue_preview_rows(sync_model(ui.get_queue_preview_rows(), rows));
}

fn popup_cover(ctrl: &mut Controller, game: &GameVm) -> Option<slint::Image> {
    let url = ctrl.installed_cover(game, false).map(str::to_owned)
        .or_else(|| ctrl.recent_hero(game, true))?;
    let key = format!("nexus-thumb:{url}");
    if let Some(image) = ctrl.images().peek(&key) { return Some(image); }
    // The Library can already be displaying the portrait for this game.
    // Do not wait for a second (square) rendition just to fill the bell.
    if let Some(poster) = ctrl.installed_cover(game, true).filter(|p| *p != url).map(str::to_owned) {
        if let Some(image) = ctrl.images().peek(&format!("nexus-thumb:{poster}")) { return Some(image); }
    }
    ctrl.images().request_shelf(&key)
}

fn notice_picture(ctrl: &mut Controller, games: &[GameVm], notice: &crate::notifications::Item) -> Option<slint::Image> {
    if !ctrl.notifications_open { return None; }
    popup_cover(ctrl, games.iter().find(|game| game.id == notice.target)?)
}

fn recent_game_detail(t: &crate::i18n::Lang, game: &GameVm) -> String {
    let Some(time) = game.last_played.as_deref().and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok()) else {
        return t.t(if game.ready() { "native.ready_to_play_0ed7e603e8" } else { "ui.in_your_library_b9da1b7" });
    };
    match (chrono::Utc::now() - time.with_timezone(&chrono::Utc)).num_days().max(0) {
        0 => t.t("native.last_played_today_74355e1f7d"),
        1 => t.t("ui.last_played_one_day_ago"),
        days => t.t_values("native.last_played_d_ago_1d4e371267", &[("days", &days.to_string())]),
    }
}

#[test]
fn recent_game_detail_localizes_elapsed_days_and_missing_history() {
    let pl = crate::i18n::Lang::new("pl-PL");
    let en = crate::i18n::Lang::new("en");
    let mut game = GameVm::from_json(&Json::from_value(&serde_json::json!({"id":"fixture"}))).unwrap();
    assert_eq!(recent_game_detail(&pl, &game), "W Twojej bibliotece");
    game.install_state = "ready".into();
    game.last_played = Some("invalid".into());
    assert_eq!(recent_game_detail(&pl, &game), "Gotowe do grania");
    let now = chrono::Utc::now();
    for (days, polish, english) in [
        (-1, "Ostatnio grano dzisiaj", "Last played today"),
        (0, "Ostatnio grano dzisiaj", "Last played today"),
        (1, "Ostatnio grano: 1 dzień temu", "Last played 1d ago"),
        (21, "Ostatnio grano: 21 dni temu", "Last played 21d ago"),
    ] {
        game.last_played = Some((now - chrono::Duration::days(days)).to_rfc3339());
        assert_eq!(recent_game_detail(&pl, &game), polish);
        assert_eq!(recent_game_detail(&en, &game), english);
    }
}

pub fn paint(ctrl: &mut Controller, ui: &App, textures_only: bool) {
    ctrl.pad_mode=ui.get_pad();
    ui.global::<crate::generated::Focus>().set_pad(ctrl.pad_mode);
    ui.set_page(ctrl.page.clone().into());
    if ctrl.page == "release-notes" { super::release_notes::paint(ctrl, ui); }
    ui.set_social_open(ctrl.social_open);
    ui.set_expanded_profile(ctrl.social_open && ctrl.expanded_profile && ctrl.social.tab == "profile");
    ui.set_notifications_open(ctrl.notifications_open);
    if let Some((kind, message)) = &ctrl.toast {
        ui.set_toast_kind(kind.clone().into());
        ui.set_toast_message(message.clone().into());
        ui.set_toast_visible(true);
    } else {
        ui.set_toast_visible(false);
    }
    let account_action = ctrl.account_action();
    let account_busy = ctrl.account_busy();
    ui.set_credential_check_status(account_availability(ctrl).into());
    let cancelling = account_action == Some(crate::domain::wire::CANCEL_LOGIN);
    let label = if cancelling { ctrl.lang().text("Cancel sign-in") }
        else if account_action == Some("login") { ctrl.lang().t("ui.sign_in_bfd402b") }
        else { ctrl.lang().t("offline.refresh") };
    ui.set_credential_check_label(label.into());
    ui.set_credential_check_enabled(account_action.is_some() && (!account_busy || cancelling));
    ui.set_credential_check_busy(account_busy && !cancelling);

    // ------------------------------------------------------------- sidebar
    let t = ctrl.lang().clone();
    ui.set_pad_hint_label(t.t("native.d_pad_left_stick_move_a_select_b_back_x_op_61e13601b1").into());
    ui.set_pad_hint_social_label(t.t("native.d_pad_left_stick_move_a_select_b_back_view_5d60b7c03d").into());
    let snapshot = ctrl.snapshot().clone();
    let local = ctrl.local_games();
    let games = local.games.as_slice();
    let auth = AuthVm::from_json(&snapshot);
    let backend = BackendVm(&snapshot);
    let settings = SettingsVm::from_json(&snapshot);

    let nav = vec![
        NavRow { key: "home".into(), label: t.t("ui.home_3a78695").into(), active: ctrl.page == "home", focus_id: 1101 },
        NavRow { key: "library".into(), label: t.t("ui.my_library_d931dba").into(), active: ctrl.page == "library", focus_id: 1102 },
        NavRow { key: "store".into(), label: t.t("ui.store_ee7da93").into(), active: ctrl.page == "store", focus_id: 1103 },
    ];
    let bottom = vec![NavRow {
        key: "settings".into(),
        label: t.t("ui.settings_74a883a").into(),
        active: matches!(ctrl.page.as_str(), "settings" | "release-notes"),
        focus_id: 1104,
    }];
    ui.set_nav(sync_model(ui.get_nav(), nav));
    ui.set_nav_icons(model(vec![ui.global::<Icons>().get_home(), ui.global::<Icons>().get_library(), ui.global::<Icons>().get_store()]));
    ui.set_bottom_nav(sync_model(ui.get_bottom_nav(), bottom));
    ui.set_bottom_icons(model(vec![ui.global::<Icons>().get_settings()]));

    let mut recents = Vec::new();
    // Queue visible Home art before sidebar, decoration, or store shelves.
    let recent = if ctrl.social_open || (!ctrl.detail.open && ctrl.page != "release-notes") { ctrl.home_recent() } else { Vec::new() };
    if ctrl.page=="home" && !ctrl.detail.open {
        for (index,game) in recent.iter().enumerate() {let _=ctrl.recent_image(game,index>0);}
    }
    for (index, game) in local.sidebar_games(ui).enumerate() {
        let cover = ctrl.installed_cover(game, false).map(str::to_owned);
        let image = cover.as_deref().filter(|url| !url.is_empty())
            .and_then(|url| ctrl.images().request_shelf(&format!("nexus-thumb:{url}")));
        recents.push(RecentRow {
            id: game.id.clone().into(),
            title: game.title.clone().into(),
            detail: if let Some(task) = ctrl.active_update(&game.id) {
                if task.text("status") == Some("paused") { queue_status(&t, "paused") }
                else { ctrl.update_label(task) }
            } else if ctrl.update_pending(&game.id) {
                t.t("ui.preparing_5d1fa38")
            } else { recent_game_detail(&t, game) }.into(),
            art: image.clone().unwrap_or_default(),
            loaded: image.is_some(),
            focus_id: 1110 + index as i32,
        });
    }
    ui.set_recents(sync_control_rows(ui.get_recents(), recents, |a,b| a.id == b.id));
    ui.set_recents_label(t.t("ui.most_recent_7459b86").into());

    ui.set_account_name(auth.label(&t).into());
    let membership = auth.membership(&t).unwrap_or_default();
    ui.set_membership_badge(auth.stored == Some(true) && auth.subscription_badge.is_some());
    ui.set_membership(membership.into());
    let avatar = ctrl.peek_avatar(auth.avatar.as_deref());
    ui.set_avatar(avatar.clone().unwrap_or_default());
    ui.set_avatar_loaded(avatar.is_some());
    ui.set_players_label(t.t("players.title").into());
    ui.set_players_open(ctrl.players_open);
    if ctrl.players_open {
        use crate::generated::{PlayerPanelData, SavedPlayerRow};
        let current = auth.player.as_deref().or_else(|| auth.username.as_deref().filter(|_| auth.stored == Some(true)));
        let saved = ctrl.saved_players().into_iter().flat_map(|list| list.items("accounts").iter())
            .filter_map(Json::as_str).filter(|name| Some(*name) != current)
            .map(|name| SavedPlayerRow {
                name: name.into(), initial: name.chars().take(1).collect::<String>().to_uppercase().into(),
            }).collect();
        let store = match auth.stored {
            Some(true) => auth.username.clone().unwrap_or_else(|| t.t("ui.microsoft_account_6c2b1f2")),
            Some(false) => t.t("ui.not_signed_in_491fc91"),
            None => t.t("ui.status_unavailable_7eb5af9"),
        };
        ui.set_player_panel(PlayerPanelData {
            saved: sync_control_rows(ui.get_player_panel().saved, saved, |a,b| a.name == b.name),
            active: current.is_some(), can_switch: ctrl.player_switch_enabled(), can_add: ctrl.player_add_enabled(),
            current: t.t(if current.is_some() { "players.current" } else { "players.manage" }).into(),
            profile: t.t(if ctrl.can_open_full_profile("me") { "social.view_profile_d4788f" } else { "players.manage" }).into(),
            saved_label: t.t("players.saved").into(), switch_label: t.t("players.switch").into(),
            add: t.t("players.add").into(), manage: t.t("players.manage").into(),
            store_label: t.t("auth.store_account").into(), store: store.into(),
            subscription: if ui.get_membership_badge() { ui.get_membership() } else { Default::default() },
            note: ctrl.player_panel_note(&auth).into(),
        });
    } else if !ui.get_player_panel().store_label.is_empty() {
        ui.set_player_panel(Default::default());
    }

    paint_queue_preview(ctrl, ui, &t, &snapshot, &games);

    ui.set_social_label(t.t("social.social_f1b750").into());
    ui.set_close_label(t.t("ui.close_7d9eb7a").into());
    // The host owns shutdown labels so unrelated snapshots and paints cannot
    // overwrite a pending shutdown reason.
    ui.set_quit_label(t.t("ui.loading_nexus_2e92cfd").into());
    ui.set_search_placeholder(t.t("ui.search_games_add_ons_and_your_library_55858e9").into());
    ui.set_search_label(t.t(if ctrl.global_suggestions_loading(){"native.searching_78c9d9f6ac"}else{"native.search_all_games_7d7f39460b"}).into());
    ui.set_search_loading(ctrl.global_suggestions_loading());
    ui.set_notices_title(t.t("notifications.title").into());
    ui.set_notices_empty(t.t("notifications.empty").into());
    let peers = ctrl.notifications.unread_message_peers();
    ui.set_unread_message_peers(model(peers.into_iter().map(slint::SharedString::from).collect()));
    let notices=ctrl.notifications.items_for(&snapshot, games);
    ui.set_unread_count(notices.iter().filter(|n|n.unread).count() as i32);
    let mut unavailable=Vec::new();
    if !ctrl.implemented("check-game-updates"){unavailable.push(t.text("Game update notifications are not available in the native service yet."));}
    ui.set_notices_unsupported(unavailable.join(" ").into());
    ui.set_notices_updates(t.t("notifications.game_updates").into());
    let rows = notices.into_iter().enumerate().map(|(index,n)| {
        let picture = ctrl.notifications_open.then(|| notice_picture(ctrl, games, &n)).flatten();
        crate::generated::Notice {
            key:n.key.into(), target:n.target.into(), kind:n.kind.into(),
            loaded:picture.is_some(), picture:picture.unwrap_or_default(),
            title:if n.title.is_empty(){t.t("notifications.player")}else{n.title}.into(),
            detail:n.detail.into(),
            unread:n.unread, focus_id:15100+index as i32, dismiss_id:21000+index as i32,
        }
    }).collect();
    ui.set_notices(sync_control_rows(ui.get_notices(),rows,|a,b| a.key == b.key && a.target == b.target && a.kind == b.kind));
    ui.set_notices_dismiss_label(t.t("native.remove_notification_6d34d82942").into());
    ui.set_notices_clear_label(t.t("notifications.clear_all").into());

    // -------------------------------------------------------------- topbar
    ui.set_query(ctrl.search.clone().into());
    let term = ctrl.search.trim().to_lowercase();
    let matches: Vec<&GameVm> = if term.is_empty() { Vec::new() } else {
        local.search.iter().zip(games).filter_map(|(key,game)|key.contains(&term).then_some(game)).take(8).collect()
    };
    let show_all = term.chars().count() >= 2;
    let open = ctrl.search_open && (!matches.is_empty() || show_all);
    let mut results = Vec::new();
    for (index, game) in matches.iter().take(8).enumerate() {
        let image = ctrl.peek_art(game.art(false));
        results.push(RecentRow {
            id: game.id.clone().into(),
            title: game.title.clone().into(),
            detail: recent_game_detail(&t, game).into(),
            art: image.clone().unwrap_or_default(),
            loaded: image.is_some(),
            focus_id: 14100 + index as i32,
        });
    }
    if let Some(page)=ctrl.global_suggestions.clone(){
        for product in page.items("products"){
            if results.len()>=8{break;}let Some(id)=product.text("productId")else{continue};
            if games.iter().any(|game|game.store_id.as_deref()==Some(id)||game.offer_product_id.as_deref()==Some(id)){continue;}
            let image=ctrl.peek_art(product.text("posterUrl").or_else(||product.text("thumbnailUrl")));
            results.push(RecentRow{id:format!("catalog:{id}").into(),title:product.string("title").into(),detail:product.string("publisher").into(),art:image.clone().unwrap_or_default(),loaded:image.is_some(),focus_id:14100+results.len() as i32});
        }
    }
    ui.set_search_open(open);
    ui.set_show_search_all(show_all);
    ui.set_search_results(sync_control_rows(ui.get_search_results(),results,|a,b| a.id == b.id));
    match snapshot::top_status(&snapshot, &t) {
        Some(status) => {
            ui.set_show_update(true);
            ui.set_update_available(status.update_available);
            ui.set_update_label(status.label.into());
            ui.set_update_tooltip(status.tooltip.into());
        }
        None => ui.set_show_update(false),
    }

    let page_ambient = ui.get_expanded_profile() || (!ctrl.detail.open && matches!(ctrl.page.as_str(), "library" | "store" | "settings" | "downloads" | "release-notes"));
    let shelf = ctrl.social_open && !ui.get_expanded_profile();
    if page_ambient || shelf {
        let primary = recent.first().and_then(|g| ctrl.recent_hero(g, false).or_else(|| g.art(false).map(str::to_owned)));
        let featured = ctrl.store.featured.as_ref().and_then(|feed|feed.items("products").first())
            .and_then(|p| p.text("heroUrl").or_else(||p.text("posterUrl"))).map(str::to_owned);
        let ambient = [primary, featured].into_iter().flatten().find_map(|url|ctrl.images().peek(&format!("nexus-blur:{url}")));
        if shelf {
            ui.set_social_ambient(Ambient::shelf(&mut ctrl.shelf_ambient, ambient.clone().unwrap_or_default()));
        }
        if page_ambient {
            let flat = ambient.or_else(|| ui.get_expanded_profile().then(slint::Image::default))
                .and_then(|image| Ambient::compose(ctrl, ui, image));
            ui.set_ambient_loaded(flat.is_some());
            ui.set_ambient(flat.unwrap_or_default());
        }
    }
    if !page_ambient { ctrl.ambient_cache = None; }
    if !shelf && ctrl.shelf_ambient.take().is_some() { ui.set_social_ambient(Default::default()); }
    // Hidden pages must not fetch/compete for the visible page's textures.
    if ctrl.page=="home" && !ctrl.detail.open {
    // ---------------------------------------------------------------- home
    let featured = recent.first();
    let mut primary = t.t("ui.import_a_game_54c0a6d");
    let mut primary_mode = "setup";
    let mut primary_enabled = true;
    let mut primary_busy = false;
    let mut state = String::new();
    let mut tone = "green";
    let mut body = String::new();
    let mut overline = t.t("ui.hero_overline");
    let mut title = t.t("ui.your_pc_games_brought_together_354f2fc");
    let mut spotlight_art = None;
    if let Some(game) = featured.as_ref() {
        let history_only = snapshot::xbox_recent_key(&game.id);
        overline = t.t("ui.continue_playing_86c00e5");
        title = game.title.clone();
        let ready_body = t.t_values("ui.ready_in_your_library_ac8a64f", &[("publisher", game.publisher.as_deref().unwrap_or(&t.t("home.local_installation")))]);
        body = t.text(game.install_message.clone().unwrap_or(ready_body).as_str());
        let art = ctrl.recent_hero(game, false).or_else(||game.art(false).map(str::to_owned));
        spotlight_art = ctrl.peek_blur(art.as_deref());
        state = match game.install_state.as_str() {
            "ready" => t.t("ui.ready_5fa7aac"),
            "staged" => {
                tone = "amber";
                t.t("native.installed_launch_unavailable_924ef27e33")
            }
            "incomplete" => {
                tone = "amber";
                t.t("ui.incomplete_75f33cd")
            }
            _ => {
                tone = "grey";
                t.t("ui.imported_321f179")
            }
        };
        primary = if history_only {
            overline = t.t("native.played_on_xbox_bcd2f7cfe8");
            body.clear();
            state.clear();
            if game.store_id.is_some() {
                primary_mode = "details";
                t.t("native.open_game_details_699620a7a1")
            } else {
                primary_mode = "store";
                primary_enabled = ctrl.implemented("catalog-search");
                t.t("native.search_store_818b8eeefa")
            }
        } else if ctrl.game_busy(&game.id) {
            primary_mode = "stop";
            primary_enabled = ctrl.can_stop_game(&game.id);
            primary_busy = !primary_enabled;
            if snapshot.child("gameOperation").and_then(|op|op.text("status"))==Some("finalizing"){t.text("Finishing session...")}else{t.t("ui.stop_cae7d57")}
        } else if ctrl.home_vc_blocks_play(&game.id) && !ctrl.home_runtime_checking(&game.id) {
            primary_mode = "details";
            body = t.text("Install the required Microsoft VC++ runtime before playing.");
            t.text("Open game details")
        } else if ctrl.can_attempt_home(&game.id) || ctrl.home_runtime_checking(&game.id) {
            primary_mode = "play";
            primary_enabled = ctrl.can_launch_home(&game.id);
            primary_busy = !primary_enabled && ctrl.home_runtime_checking(&game.id);
            t.t("ui.play_436e610")
        } else { t.t("ui.finish_setup_bc01ae7") };
    } else {
        body = t.text(&t.t("ui.import_an_existing_xodus_installation_or_install_a7f793f"));
    }
    if spotlight_art.is_none(){
        let art=ctrl.store.featured.as_ref().and_then(|feed|feed.items("products").first()).and_then(|p|p.text("heroUrl").or_else(||p.text("posterUrl"))).map(str::to_owned);
        spotlight_art=ctrl.peek_blur(art.as_deref());
    }
    ui.set_home_has_featured(featured.is_some());
    ui.set_cloud_saves(false);
    ui.set_cloud_label(Default::default());
    let featured_card = featured.map(|game| {
        // The lead card always fills. While the wide hero is still being
        // fetched, a square cover is cropped instead of letterboxed, so the
        // card never looks like a small image with black side bars.
        let (image, _) = ctrl.recent_image(game, false);
        card_row(&game.id, &game.title, &overline, "", image, false, "", "", 1020, 0)
    }).unwrap_or_default();
    let featured_actions=featured.map(|game|serde_json::json!([game.id,primary_mode]).to_string().into()).into_iter().collect();
    ui.set_home_spotlight_action(sync_control_rows(ui.get_home_spotlight_action(),featured_actions,PartialEq::eq));
    ui.set_home_featured_card(featured_card);
    ui.set_spotlight_art(spotlight_art.clone().unwrap_or_default());
    ui.set_spotlight_art_loaded(spotlight_art.is_some());
    ui.set_spotlight_overline(overline.into());
    ui.set_spotlight_title(title.into());
    ui.set_spotlight_body(body.into());
    ui.set_spotlight_primary(primary.into());
    ui.set_spotlight_primary_mode(primary_mode.into());
    ui.set_spotlight_primary_enabled(primary_enabled);
    ui.set_spotlight_primary_busy(primary_busy);
    ui.set_spotlight_library(t.t("ui.view_library_108eb25").into());
    ui.set_spotlight_state(state.into());
    ui.set_spotlight_state_tone(tone.into());

    let (personalized, picks) = ctrl.home_picks();
    let secondary_cards:Vec<GameCard>=picks.iter().enumerate().map(|(index,product)|{
        let image=ctrl.shelf_art(0,index,product);
        let id=product.text("productId").unwrap_or("");let mut row=card_row(id,product.text("title").unwrap_or(""),product.text("publisher").unwrap_or(""),"",image,false,"","",1250+index as i32,0);
        if ctrl.product_access(id).as_deref()==Some("gamepass")||product.text("includedWith").is_some_and(|value|value.to_ascii_lowercase().contains("game pass")){row.badge=t.t("ui.game_pass_5c83b40").into();}row
    }).collect();
    ui.set_home_secondary(sync_control_rows(ui.get_home_secondary(),secondary_cards,same_game_controls));
    let heading = if personalized == 0 {
        t.t("store.chart_games")
    } else if personalized == picks.len() {
        t.t("native.picks_for_you_96a49aab7a")
    } else {
        format!("{} ({personalized}) · {} ({})", t.t("native.picks_for_you_96a49aab7a"), t.t("store.chart_games"), picks.len()-personalized)
    };
    ui.set_home_picks_title(heading.into());
    ui.set_home_picks_busy(picks.is_empty() && ctrl.store.featured_loading);
    ui.set_home_picks_note(if let Some(error)=&ctrl.store.featured_error{t.text(error)}else if picks.is_empty() && ctrl.store.featured_loading{t.text("Loading game picks...")}else if picks.is_empty(){t.text("Browse the Store to discover games.")}else{String::new()}.into());

    let recent_cards: Vec<GameCard> = recent.iter()
        .enumerate()
        .map(|(index, game)| {
            let (image, contain) = if index == 0 { (None, true) } else { ctrl.recent_image(game, true) };
            let detail = if index == 0 { String::new() } else { recent_game_detail(&t, game) };
            card_row(&game.id, &game.title, &detail, "", image, contain, "", "", 1200 + index as i32, 0)
        })
        .collect();
    ui.set_recent_title(t.text("Recently played").into());
    ui.set_see_all(t.t("ui.see_all_d7a8c44").into());
    ui.set_recent_games(sync_control_rows(ui.get_recent_games(),recent_cards,same_game_controls));
    ui.set_publisher_fallback(t.t("ui.in_your_library_b9da1b7").into());
    ui.set_home_empty_title(t.text("Nothing played yet").into());
    ui.set_home_empty_action(t.t("ui.view_library_108eb25").into());
    ui.set_home_empty_detail(t.text("Games you launch from Nexus will appear here.").into());

    // Game Pass shelf: honest state, rows only from a successful reply.
    let gamepass = ctrl.gamepass.clone();

    let gamepass_rows: Vec<GameCard> = gamepass
        .shelf
        .as_ref()
        .map(|shelf| {
            shelf
                .items("products")
                .iter()
                .enumerate()
                .map(|(index, product)| {
                    let image = ctrl.shelf_art(1,index,product);
                    let publisher = product.text("publisher").unwrap_or(product.text("productId").unwrap_or("")).to_string();
                    let mut row = card_row(product.text("productId").unwrap_or(""), product.text("title").unwrap_or(""), &publisher, "", image, false, "", "", 1300 + index as i32, 0);
                    row.badge = t.t("ui.game_pass_5c83b40").into();
                    row
                })
                .collect()
        })
        .unwrap_or_default();
    ui.set_gamepass_games(sync_control_rows(ui.get_gamepass_games(),gamepass_rows,same_game_controls));
    ui.set_gamepass_busy(gamepass.phase == crate::controller::GamepassPhase::Loading);
    ui.set_gamepass_error(if gamepass.shelf.is_none(){gamepass.error.clone().unwrap_or_default()}else{String::new()}.into());
    ui.set_gamepass_stale(if gamepass.phase == crate::controller::GamepassPhase::Stale && gamepass.shelf.is_some() {
        t.t("native.last_loaded_0c72b4cc5d")
    } else { String::new() }.into());
    ui.set_gamepass_title(t.text("Recently added to Game Pass").into());
    ui.set_gamepass_badge(t.t("ui.game_pass_5c83b40").into());
    ui.set_gamepass_loading(t.t("ui.loading_live_store_collection_20763b0").into());
    // Only an actually successful, empty reply may claim an empty shelf.
    ui.set_gamepass_warning(
        match gamepass.phase {
            crate::controller::GamepassPhase::Empty => t.t("ui.no_new_pc_game_pass_games_are_available_right_now_08d8175"),
            crate::controller::GamepassPhase::Stale => t.t("ui.showing_the_last_loaded_pc_game_pass_list_try_agai_4344aca"),
            _ => String::new(),
        }
        .into(),
    );
    ui.set_gamepass_retry(t.t("social.try_again_d8b839").into());

    }
    // First run: blocks the app until `firstRunCompleted` is written.
    paint_wizard(ctrl, ui);
    let _ = settings;
    if ctrl.page != "library" || ctrl.detail.open {
        ctrl.library_sources.clear();
        ctrl.library_art_scope.clear();
    } else if textures_only && !ctrl.library_sources.is_empty() {
        let rows = ctrl.library_art_rows;
        move_library_window(ctrl, ui, rows, rows);
    } else {
        paint_library(ctrl, ui, &snapshot, &games, &auth);
    }
    if textures_only && ctrl.page == "store" && !ctrl.detail.open {
        move_store_window(ctrl, ui, ctrl.store_art_rows, ctrl.store_art_rows);
    } else { paint_store(ctrl, ui); }
    if ctrl.page == "downloads" && !ctrl.detail.open {
        paint_queue(ctrl, ui);
    } else {
        if ui.get_queue_rows().row_count() != 0 {ui.set_queue_rows(Default::default());}
        if ui.get_queue_update_rows().row_count() != 0 {ui.set_queue_update_rows(Default::default());}
        ctrl.queue_visible.clear();
    }
    // Validation text must follow a locale switch even outside Settings.
    ui.set_settings_shader_range_hint(t.t("message.shader_cache_limit_must_be_between_0_25_and_1024_bb31894").into());
    if ctrl.page == "settings" || !settings.first_run_completed { paint_settings(ctrl, ui); }
    paint_detail(ctrl, ui);
    paint_social(ctrl, ui);
    paint_content(ctrl, ui);
    if ctrl.detail.open {
        eprintln!(
            "[nexus-detail] rendered gallery={}/{} achievements={} facts={} art_ready={}",
            ctrl.gallery.map(|index| index + 1).unwrap_or(0),
            ctrl.detail_gallery().len(),
            slint::Model::row_count(&ui.get_detail_achievements()),
            slint::Model::row_count(&ui.get_detail_facts()),
            ctrl.images_ready_count(),
        );
    }
    paint_overlays(ctrl, ui);
}

fn content_policy(t: &crate::i18n::Lang, can_install: bool, separate_player: bool) -> String {
    let mut notes = Vec::new();
    if separate_player {
        notes.push(t.t("ui.content_store_account"));
    }
    if !can_install {
        notes.push(t.t("native.add_on_installation_is_unavailable_2e742b8a8b"));
    }
    notes.join("\n")
}

#[test]
fn content_store_account_note_is_localized_and_preserves_install_warning() {
    use crate::i18n::Lang;
    let en = Lang::new("en");
    let note = content_policy(&en, true, true);
    assert!(note.contains("active Store account") && note.contains("Xbox player"));
    assert!(content_policy(&en, true, false).is_empty());
    assert_eq!(content_policy(&en, false, true), format!("{note}\n{}", content_policy(&en, false, false)));
    assert!(content_policy(&Lang::new("cs"), true, true).contains("aktivním účtu"));
    assert_eq!(content_policy(&Lang::new("xx-YY"), true, true), note);
}

/// DLC/content dialog (renderer `GameContentDialog` + `ContentList`). Item
/// statuses and their action enablement come from the applied plan.
fn paint_content(ctrl: &mut Controller, ui: &App) {
    let t = ctrl.lang().clone();
    let content = ctrl.content.clone();
    ui.set_content_open(content.open);
    if !content.open {
        return;
    }
    let snapshot = ctrl.snapshot().clone();
    let game = snapshot::game(&snapshot, &content.game_id);
    let plan = content.plan.clone().unwrap_or(Json::Null);
    ui.set_content_title(t.t("ui.manage_content_459a3de").into());
    ui.set_content_addon_label(t.t("ui.add_on").into());
    ui.set_content_access_label(t.t("ui.access_ec5ba0a").into());
    ui.set_content_status_label(t.t("ui.content_status").into());
    let banner = game.as_ref().and_then(|g| ctrl.recent_hero(g, false)
        .or_else(|| ctrl.installed_cover(g, false).map(str::to_owned)));
    ui.set_content_banner(ctrl.peek_hero(banner.as_deref()).unwrap_or_default());
    ui.set_content_game_title(game.as_ref().map(|game| game.title.clone()).unwrap_or_default().into());
    let can_install = ctrl.implemented("install-game-content");
    ui.set_content_policy(content_policy(&t, can_install, AuthVm::from_json(&snapshot).player.is_some()).into());
    ui.set_content_loading_label(if content.waiting_for_transfer {
        if ctrl.library_install_active() {
            t.t("native.waiting_for_the_active_transfer_to_finish_7be999ea95")
        } else { t.t("native.add_ons_will_be_checked_after_you_close_th_66f313ab3f") }
    } else {t.t("ui.checking_account_licenses_and_packages_1ace530")}.into());
    ui.set_content_error(t.text(&content.error.clone().unwrap_or_default()).into());
    ui.set_content_runtime_warning(
        if plan.flag("runtimeSupported") == Some(false) { plan.text("runtimeReason").map(|reason|t.text(reason)).unwrap_or_else(||t.t("ui.update_the_nexus_runtime_in_settings_before_inst_ace6eca")) } else { String::new() }.into(),
    );
    ui.set_content_refresh_label(t.t("offline.refresh").into());
    ui.set_content_close_label(t.t("ui.close_7d9eb7a").into());
    ui.set_content_empty_label(if content.retry.is_some() { t.text("This add-on is no longer listed for the installed game.") }
        else { t.t("ui.no_related_add_ons_were_found_for_this_game_37fb940") }.into());
    ui.set_content_loading(content.loading || content.waiting_for_transfer);
    ui.set_content_pending(content.pending.clone().unwrap_or_default().into());
    let queue_active = snapshot::downloads(&snapshot).iter().any(|task| task.active() && task.game_id.as_deref() == Some(content.game_id.as_str()));
    ui.set_content_queue_note(
        if queue_active { t.t("ui.content_download_is_in_install_queue_pause_resum_69c2b12") } else { String::new() }.into(),
    );
    let op_busy = snapshot
        .child("gameOperation")
        .map(|operation| matches!(operation.text("status").unwrap_or(""), "preparing" | "running" | "stopping" | "finalizing"))
        .unwrap_or(false);
    ui.set_content_busy(op_busy);
    let mut items = Vec::new();
    if content.loading {
        for (id, title) in &content.titles {
            if content.retry.as_ref().is_some_and(|(_, product)| product != id) { continue; }
            items.push(crate::generated::ContentItem {
                product_id: id.as_str().into(), title: title.as_str().into(),
                access: t.t("ui.checking_ec963ff").into(), status: t.t("ui.checking_ec963ff").into(),
                state: "checking".into(), ..Default::default()
            });
        }
    }
    for item in plan.items("items") {
        if content.retry.as_ref().is_some_and(|(_, product)| item.text("productId") != Some(product.as_str())) { continue; }
        let status = item.text("status").unwrap_or("");
        let status_label = match status {
            "installed" => t.t("ui.installed_f8b32f4"),
            "verify" => t.t("ui.license_check_required_cb65e96"),
            "available" => t.t("ui.not_installed_d177cdc"),
            "license-only" => t.t("ui.no_download_required_56d8478"),
            "bundle" => t.t("ui.content_bundle_ccfe4f2"),
            "unsupported" => t.t("ui.unsupported_package_d72ac5f"),
            _ => t.t("ui.unavailable_ca18449"),
        };
        let access = match item.text("access") {
            Some("owned") => t.t("ui.owned_17b760c"),
            Some("gamepass") => t.t("ui.game_pass_5c83b40"),
            Some("other") => t.t("ui.other_access_542b2ae"),
            _ => t.t("ui.license_not_verified_b4ac386"),
        };
        let enabled = ctrl.content_item_installable(item);
        let action = if enabled { t.t("ui.install_569ca49") } else { String::new() };
        let mut detail = String::new();
        if let Some(bytes) = item.number("downloadBytes") {
            detail.push_str(&t.t("ui.download_7502fd3"));
            detail.push_str(&format!(" {:.1} {}", bytes / 1024.0 / 1024.0, t.t("ui.mib_dea6cb8")));
        }
        if let Some(note) = item.text("note").filter(|note| !note.is_empty()) {
            if !detail.is_empty() { detail.push('\n'); }
            // Only the canonical backend note repeats the separate status verbatim.
            // Preserve all other notes (including offer-specific qualifications).
            if status == "license-only" && note == "No download required. The game must verify this license through the runtime." {
                detail.push_str(&t.t("ui.content_runtime_check"));
            } else {
                detail.push_str(&t.text(note));
            }
        }
        items.push(crate::generated::ContentItem {
            product_id: item.text("productId").unwrap_or("").into(),
            title: item.text("title").unwrap_or("").into(),
            access: access.into(),
            state: status.into(),
            status: status_label.into(),
            detail: detail.into(),
            action: action.into(),
            action_enabled: enabled,
        });
    }
    ui.set_content_items(sync_control_rows(ui.get_content_items(),items,|a,b| a.product_id == b.product_id && a.action == b.action));
}

/// Xbox social surface (XboxSocial.tsx): tabs, people, inbox, conversation and
/// the party panel from real replies only.
fn paint_social(ctrl: &mut Controller, ui: &App) {
    let row_initial = |name:&str| name.trim_start().chars().next()
        .and_then(|ch|ch.to_uppercase().next()).map(|ch|ch.to_string()).unwrap_or_default();
    if !ctrl.social_open { ctrl.sync_party_start(); return; }
    ctrl.sync_party_start();
    let t = ctrl.lang().clone();
    let snapshot = ctrl.snapshot().clone();
    let auth = AuthVm::from_json(&snapshot);
    let identity=auth.player.clone().or_else(||if auth.stored==Some(true){auth.username.clone()}else{None});
    let social=if ctrl.social.identity==identity{ctrl.social.clone()}else{crate::controller::SocialState::default()};
    let signed_in = auth.player.is_some() || auth.stored == Some(true);
    ui.set_social_signed_in(signed_in);
    ui.set_social_sign_in_notice(t.t("social.sign_in_through_nexus_settings_to_load_friends_and_mess_134b98").into());
    let merged = signed_in && social.tab == "friends" && !social.choosing_chat
        && social.lists.list == crate::controller::people_controller::List::Friends;
    ui.set_social_people_title(if social.choosing_chat{t.text("New chat")}else{t.t("social.people_and_chats")}.into());
    ui.set_social_row_actions_label(t.t("social.row_actions").into());
    ui.set_social_add_friend_label(t.t("native.add_friend_c1f8728197").into());
    ui.set_social_request_title(t.t("native.incoming_friend_requests_48cee381d5").into());
    ui.set_social_request_intro(t.t("social.incoming_request_intro").into());
    ui.set_social_request_accept(t.t("ui.accept_89713b9").into());
    ui.set_social_request_decline(t.t("social.request_decline").into());
    ui.set_social_chats_title(t.t("social.chats_ef5b40").into());
    ui.set_social_refresh(t.t("offline.refresh").into());
    ui.set_social_back(t.text("Back").into());
    ui.set_social_new_chat(t.text("New chat").into());
    ui.set_social_search_label(t.text("Search players").into());
    ui.set_social_search_placeholder(if merged { t.t("social.search_people_and_chats") } else { t.text("Search gamertags") }.into());
    ui.set_social_search_value(social.search.clone().into());
    ui.set_social_empty(t.t("social.message_unavailable").into());
    ui.set_social_loading(t.t("ui.loading_ba3bbbe").into());
    ui.set_social_loading_active(ctrl.social_loading());
    ui.set_social_busy(ctrl.social_sending());
    ui.set_social_problem(social.problem.clone().unwrap_or_default().into());
    let own_profile=social.profile_target.is_empty()||social.profile_target=="me";
    ui.set_social_profile_is_own(own_profile);
    ui.set_social_profile_message_label(t.t("social.send_message_93a26b").into());
    ui.set_social_profile_party_session(ctrl.profile_party_invite_session(&social.profile_target).unwrap_or_default().into());
    ui.set_social_profile_party_label(t.t("native.invite_to_party_bf1d98350f").into());
    ctrl.paint_relationship(ui);
    ctrl.paint_people_list(ui);
    ui.set_social_choosing_chat(social.choosing_chat);
    ui.set_social_profile_target(social.profile_target.clone().into());
    ui.set_social_in_detail(social.selected.is_some()||social.choosing_chat||(social.tab=="profile"&&!own_profile)||ctrl.incoming_requests_visible());
    ui.set_social_tab(social.tab.clone().into());

    let picker=ctrl.party_start_picker_view();
    ui.set_social_party_pick_open(picker.is_some());
    ui.set_social_party_pick_title(t.t("social.party_pick_title").into());
    ui.set_social_party_pick_subtitle(t.t("social.party_pick_subtitle").into());
    ui.set_social_party_pick_search_placeholder(t.t("social.party_search_friends").into());
    ui.set_social_party_pick_friends_title(t.t("ui.friends_bd104d1").into());
    ui.set_social_party_pick_skip_hint(t.t("social.party_skip_hint").into());
    ui.set_social_party_pick_skip(t.t("social.party_skip").into());
    let mut picker_rows=Vec::new();
    let mut picker_status=String::new();
    if let Some(view)=picker.as_ref() {
        ui.set_social_party_pick_search_value(view.query.clone().into());
        ui.set_social_party_pick_selected(t.t_values(
            "social.party_selected_of_limit",
            &[("count",&view.selected.len().to_string()),("limit",&ctrl.party_start_limit().to_string())],
        ).into());
        ui.set_social_party_pick_invite(t.t_values(
            "social.party_invite_count",&[("count",&view.selected.len().to_string())],
        ).into());
        ui.set_social_party_pick_can_invite(view.can_invite);
        let query=view.query.trim().to_lowercase();
        if let Some(friends)=social.friends.as_ref() {
            let mut matched=0usize;
            for row in friends.items("") {
                let Some(xuid)=row.text("xuid").filter(|id|crate::core_social::xuid(id)
                    && auth.player.as_deref()!=Some(*id)) else {continue;};
                if ctrl.relationship_blocks_message(xuid) {continue;}
                let Some(gamertag)=row.text("gamertag").map(str::trim).filter(|name|!name.is_empty()) else {continue;};
                if !query.is_empty() && !gamertag.to_lowercase().contains(&query) {continue;}
                matched+=1;
                if picker_rows.len()>=100 {continue;}
                let selected=view.selected.iter().any(|id|id==xuid);
                let image=ctrl.peek_avatar(row.text("avatarUrl"));
                picker_rows.push(crate::generated::PartyPickRow{
                    xuid:xuid.into(),
                    gamertag:gamertag.into(),
                    initial:row_initial(gamertag).into(),
                    avatar:image.clone().unwrap_or_default(),
                    avatar_loaded:image.is_some(),
                    online:row.bool_or("online",false),
                    presence:t.t(if row.bool_or("online",false) {"ui.online_0d21bd5"} else {"ui.offline_a179478"}).into(),
                    selected,
                    enabled:selected||!view.at_limit,
                    focus_id:16600+picker_rows.len() as i32,
                });
            }
            picker_status=if matched==0 {
                t.t(if query.is_empty(){"social.party_no_friends"}else{"social.party_no_results"})
            } else if matched>100 {
                t.t("social.party_friends_truncated")
            } else {String::new()};
        } else if let Some(problem)=social.problem.as_ref() {
            picker_status=t.text(problem);
        } else {
            picker_status=t.t("ui.loading_ba3bbbe");
        }
    } else {
        ui.set_social_party_pick_search_value(Default::default());
        ui.set_social_party_pick_selected(Default::default());
        ui.set_social_party_pick_invite(Default::default());
        ui.set_social_party_pick_can_invite(false);
    }
    ui.set_social_party_pick_status(picker_status.into());
    ui.set_social_party_pick_friends(sync_control_rows(
        ui.get_social_party_pick_friends(),picker_rows,
        |a,b| a.xuid==b.xuid && a.selected==b.selected && a.enabled==b.enabled && a.gamertag==b.gamertag,
    ));

    // Read-only Party is available independently of the media owner.
    let party_available = ctrl.party_reads_available();
    let mut tabs = Vec::new();
    let mut icons: Vec<slint::Image> = Vec::new();
    let icons_global = ui.global::<Icons>();
    let mut push = |key: &str, label: String, icon: slint::Image, index: i32| {
        tabs.push(crate::generated::SocialTab { key: key.into(), label: label.into(), selected: social.tab == key, focus_id: 9500 + index });
        icons.push(icon);
    };
    if party_available {
        push("party", t.t("social.party_dfa82f"), slint::Image::default(), 0);
    }
    push("friends", t.t("social.people_and_chats"), icons_global.get_people(), 1);
    push("profile", t.t("native.profile_d696a35bdd"), icons_global.get_toast_info(), 3);
    ui.set_social_tabs(sync_control_rows(ui.get_social_tabs(),tabs,|a,b| a.key == b.key));
    ui.set_social_tab_icons(sync_model(ui.get_social_tab_icons(),icons));
    let own_initial = auth.gamertag.clone().or_else(|| auth.player.clone()).unwrap_or_default();
    let initial: String = own_initial.chars().next().map(|ch| ch.to_uppercase().to_string()).unwrap_or_default();
    ui.set_social_own_initial(initial.into());
    let avatar = ctrl.peek_avatar(auth.avatar.as_deref());
    ui.set_social_own_avatar(avatar.clone().unwrap_or_default());
    ui.set_social_own_avatar_loaded(avatar.is_some());

    let profile=social.profile.as_ref();
    let known_profile=social.people.as_ref().into_iter().chain(social.friends.as_ref()).chain(social.lists.rows.as_ref()).flat_map(|rows|rows.items("")).find(|person|person.text("xuid")==Some(social.profile_target.as_str()));
    let profile_name=profile.and_then(|p|p.text("gamertag")).or_else(||known_profile.and_then(|p|p.text("gamertag"))).map(str::to_owned).or_else(||if own_profile{auth.gamertag.clone()}else{None}).unwrap_or_else(||t.text("Xbox player"));
    let profile_art=ctrl.peek_avatar(profile.and_then(|p|p.text("avatarUrl")).or_else(||known_profile.and_then(|p|p.text("avatarUrl"))).or_else(||if own_profile{auth.avatar.as_deref()}else{None}));
    ui.set_social_profile_name(profile_name.into());
    ui.set_social_profile_games_label(t.t("social.games_d9dae7").into());
    ui.set_social_full_profile_label(t.t("social.open_full_xbox_profile_640631").into());
    ui.set_social_full_profile_enabled(false);
    let score=profile.and_then(|p|p.text("gamerscore").map(str::to_owned).or_else(||p.number("gamerscore").map(|n|format!("{n:.0}"))));
    ui.set_social_profile_score(score.map(|n|format!("{n} G")).unwrap_or_default().into());
    ui.set_social_profile_avatar(profile_art.clone().unwrap_or_default());ui.set_social_profile_avatar_loaded(profile_art.is_some());
    let bio=profile.and_then(|p|p.text("bio")).unwrap_or("");
    let location=profile.and_then(|p|p.text("location")).unwrap_or("");
    let counts=[("friends","ui.friends_bd104d1"),("followers","social.followers"),("following","social.following")].into_iter().filter_map(|(key,label)|{
        let value=profile?.child("counts")?.number(key)?;
        (value.is_finite() && value>=0.0 && value.fract()==0.0).then(||crate::generated::ProfileCount{label:t.t(label).into(),value:format!("{value:.0}").into()})
    }).collect::<Vec<_>>();
    let additional_details=!bio.is_empty() || !location.is_empty() || !counts.is_empty();
    ui.set_social_profile_bio(bio.into());
    ui.set_social_profile_location(location.into());
    ui.set_social_profile_counts(model(counts));
    ui.set_social_profile_about(t.t("social.about_4efca0").into());
    let active_profile=signed_in && social.tab=="profile";
    ui.set_social_profile_status(if active_profile && social.profile_failed {
        t.text("Xbox could not load this player’s profile. Their privacy settings may limit the details available.")
    } else if active_profile && profile.is_none() {
        t.t("social.loading_xbox_profile_ffd580")
    } else if ctrl.expanded_profile && !additional_details {
        t.t("social.xbox_hasn_t_shared_additional_profile_details_for_this_a223b6")
    } else {String::new()}.into());
    let can_retry=active_profile && ctrl.implemented("xbox-social-people");
    ui.set_social_profile_failed(can_retry && social.profile_failed);
    ui.set_social_profile_games_failed(can_retry && social.profile_games_failed);
    ui.set_social_profile_retry_label(t.t("social.try_again_d8b839").into());
    let history=social.profile_games.as_ref().map(|games|games.items("items").iter().take(100).map(|game|{
        let art=ctrl.peek_art(game.text("imageUrl"));
        let mut detail=Vec::new();
        if let Some(last)=game.text("lastPlayed").and_then(|last|t.history_timestamp(last)) {
            detail.push(format!("{}: {last}",t.t("ui.last_played_63abe4e")));
        }
        for (current, total, progress, no_total, parameter) in [
            ("achievementsUnlocked", "achievementsTotal", "social.achievement_progress", "social.achievements_unlocked", "count"),
            ("currentGamerscore", "totalGamerscore", "social.gamerscore_progress", "native.gamerscore_value", "total"),
        ] {
            let Some(count)=game.number(current).filter(|count|count.is_finite() && *count>=0.0 && count.fract()==0.0) else {continue;};
            let max=game.number(total).filter(|max|*max>0.0 && *max>=count && max.fract()==0.0);
            if let Some(max) = max {
                detail.push(t.t_values(progress, &[("count", &format!("{count:.0}")), ("total", &format!("{max:.0}"))]));
            } else if count > 0.0 {
                detail.push(t.t_values(no_total, &[(parameter, &format!("{count:.0}"))]));
            }
        }
        crate::generated::ProfileGame{title:game.string("name").into(),detail:detail.join("\n").into(),art:art.clone().unwrap_or_default(),loaded:art.is_some()}
    }).collect::<Vec<_>>()).unwrap_or_default();
    ui.set_social_profile_games_status(if active_profile && social.profile_games_failed {
        t.text("Xbox could not share this player’s game history. It may be private.")
    } else if active_profile && social.profile_games.is_none() {
        t.t("ui.loading_games_578df84")
    } else if active_profile && history.is_empty() {
        t.t("social.no_games_shared_by_this_player_282d02")
    } else if social.profile_games.as_ref().is_some_and(|games|games.flag("truncated")==Some(true)) {
        t.t_values("social.truncated_game_history", &[("count", &history.len().to_string())])
    } else {String::new()}.into());
    ui.set_social_profile_games(model(history));

    // The Friends stream is one list: conversations first by latest message,
    // then contacts with no conversation in their existing order.
    ui.set_social_stream_visible(merged);
    let mut conversations = social.inbox.as_ref().map(|inbox| inbox.items("").iter().collect::<Vec<_>>()).unwrap_or_default();
    let stamp = |row:&Json| row.child("lastMessage").and_then(|last|last.text("timestamp"))
        .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok());
    if merged && !social.search.trim().is_empty() {
        let query=social.search.trim().to_lowercase();
        conversations.retain(|row| {
            let peer=row.items("participants").first().and_then(Json::as_str);
            let friend=social.friends.as_ref().and_then(|rows|rows.items("").iter().find(|r|r.text("xuid")==peer));
            [row.text("gamertag"),friend.and_then(|r|r.text("gamertag")),
                row.child("lastMessage").filter(|last|last.flag("hidden")!=Some(true)).and_then(|last|last.text("text"))]
                .into_iter().flatten().any(|text|text.to_lowercase().contains(&query))
        });
    }
    conversations.sort_by(|a,b| stamp(b).cmp(&stamp(a)));
    // Promote the actual friend only in the normal Friends stream. Search,
    // directories and recipient pickers own distinct models and ordering.
    let mut pins = if merged && social.search.trim().is_empty() {
        ctrl.friend_invitations(social.friends.iter().flat_map(|f| f.items("")).filter_map(|row|row.text("xuid")))
    } else { Default::default() };
    if pins.len() > 40 {
        let visible = social.friends.iter().flat_map(|f| f.items("")).filter_map(|row|row.text("xuid"))
            .filter(|id|pins.contains_key(*id)).take(40).collect::<std::collections::HashSet<_>>();
        pins.retain(|id,_|visible.contains(id.as_str()));
    }
    let mut pinned_chats = std::collections::HashMap::new();
    conversations.retain(|row| {
        if row.text("type")==Some("OneToOne") && row.items("participants").len()==1 {
            if let Some(peer)=row.items("participants")[0].as_str().filter(|peer|pins.contains_key(*peer)) {
                pinned_chats.entry(peer).or_insert(row.text("id").unwrap_or(""));
                return false;
            }
        }
        true
    });
    conversations.truncate(40);
    let covered = conversations.iter().filter(|row| row.text("type") == Some("OneToOne") && row.items("participants").len() == 1)
        .filter_map(|row| row.items("participants")[0].as_str()).collect::<std::collections::HashSet<_>>();
    let mut people = Vec::new();
    let remote = !social.choosing_chat && social.search.trim().is_empty() && social.lists.list != crate::controller::people_controller::List::Friends;
    let shown_people = if remote { social.lists.rows.as_ref() } else if social.search.trim().is_empty() { social.friends.as_ref() } else { social.people.as_ref() };
    if let Some(friends) = shown_people {
        let mut ordered:Vec<_> = friends.items("").iter().filter(|row| !merged || !row.text("xuid").is_some_and(|id| covered.contains(id))).collect();
        if !pins.is_empty() { ordered.sort_by_key(|row| !row.text("xuid").is_some_and(|id|pins.contains_key(id))); }
        for (index, friend) in ordered.into_iter().enumerate().take(if remote { 100 } else { 40 }) {
            let peer = friend.text("xuid").unwrap_or("");
            let invite = pins.remove(peer);
            let (gamertag, suffix) = crate::domain::util::split_gamertag(friend.text("gamertag").unwrap_or(""));
            let image = ctrl.peek_avatar(friend.text("avatarUrl"));
            people.push(crate::generated::SocialPerson {
                pinned: invite.is_some(), invite: invite.unwrap_or_default(),
                conversation: pinned_chats.get(peer).copied().unwrap_or("").into(),
                xuid: friend.text("xuid").unwrap_or("").into(),
                initial: row_initial(&gamertag).into(),
                gamertag: gamertag.into(),
                suffix: suffix.unwrap_or_default().into(),
                presence: friend.text("presence").unwrap_or("").to_string().into(),
                online: friend.bool_or("online", false),
                avatar: image.clone().unwrap_or_default(),
                avatar_loaded: image.is_some(),
                reason: friend.text("reason").unwrap_or("").into(),
                focus_id: 9600 + index as i32,
                menu_id: 9700 + index as i32,
                party_id: if merged && friend.text("xuid").is_some_and(|id|ctrl.can_prepare_friend_party_invite(id)) { 17800 + index as i32 } else { 0 },
            });
        }
    }
    ui.set_social_people_count(if merged && people.is_empty() && !conversations.is_empty() { Default::default() } else { people.len().to_string().into() });
    let same_operation = ui.get_social_invite_operation().as_str() == snapshot.child("gameOperation").and_then(|op|op.text("id")).unwrap_or("");
    ui.set_social_people(sync_control_rows(ui.get_social_people(),people,|a,b| (!a.pinned || same_operation)
        && a.xuid == b.xuid && a.pinned == b.pinned && a.conversation == b.conversation
        && a.invite.id == b.invite.id && a.invite.enabled == b.invite.enabled));
    ctrl.paint_incoming_invites(ui);
    ctrl.paint_runtime_invite_picker(ui);

    // Inbox.
    let mut inbox = Vec::new();
    {
        for (index, row) in conversations.into_iter().enumerate() {
            let peer=row.items("participants").first().and_then(Json::as_str);
            let enabled = row.text("type") == Some("OneToOne") && row.items("participants").len() == 1
                && peer.is_some_and(crate::core_social::xuid);
            let person=social.friends.as_ref().and_then(|friends|friends.items("").iter().find(|person|person.text("xuid")==peer));
            let image = ctrl.peek_avatar(person.and_then(|p|p.text("avatarUrl")).or_else(||row.text("avatarUrl")));
            let gamertag = person.and_then(|p|p.text("gamertag")).or_else(||row.text("gamertag")).unwrap_or("");
            let preview = row.child("lastMessage").and_then(|message| message.text("text")).unwrap_or("").to_string();
            inbox.push(crate::generated::SocialConversation {
                id: row.text("id").unwrap_or("").into(),
                peer: if enabled { peer.unwrap_or_default().into() } else { Default::default() },
                gamertag: gamertag.into(),
                initial: row_initial(gamertag).into(),
                preview: preview.into(),
                unread: row.bool_or("unread", false),
                online: person.is_some_and(|p|p.bool_or("online",false)),
                avatar: image.clone().unwrap_or_default(),
                avatar_loaded: image.is_some(),
                enabled,
                focus_id: 9800 + index as i32,
                menu_id: if merged && enabled { 17900 + index as i32 } else { 0 },
                party_id: if merged && enabled && peer.is_some_and(|id|ctrl.can_prepare_friend_party_invite(id)) { 17950 + index as i32 } else { 0 },
            });
        }
    }
    ui.set_social_inbox(sync_control_rows(ui.get_social_inbox(),inbox,|a,b| a.id == b.id && a.peer == b.peer && a.enabled == b.enabled));

    // Conversation view.
    let selected = social.selected.clone();
    let person=social.friends.as_ref().and_then(|friends|friends.items("").iter().find(|person|person.text("xuid")==selected.as_deref()));
    let peer_profile=social.profile.as_ref().filter(|p|p.text("xuid")==selected.as_deref());
    let player_fallback = t.t("notifications.player");
    let peer_name=person.and_then(|p|p.text("gamertag")).or_else(||peer_profile.and_then(|p|p.text("gamertag"))).unwrap_or(&player_fallback);
    ui.set_social_chat_heading(if selected.is_some(){peer_name}else{""}.into());
    ui.set_chat_pop_out_enabled(selected.as_ref().is_some_and(|peer| ctrl.can_pop_chat(peer)));
    ui.set_chat_pop_out_peer(selected.clone().unwrap_or_default().into());
    ui.set_profile_pop_out_enabled(ctrl.can_pop_chat(&social.profile_target));
    ui.set_pop_out_chat_label(t.t("social.pop_out_chat_b325ca").into());
    let peer_art=ctrl.peek_avatar(person.and_then(|p|p.text("avatarUrl")).or_else(||peer_profile.and_then(|p|p.text("avatarUrl"))));
    ui.set_social_chat_avatar(peer_art.clone().unwrap_or_default());ui.set_social_chat_avatar_loaded(peer_art.is_some());
    ui.set_social_chat_subtitle(t.t("social.chats_ef5b40").into());
    ui.set_social_chat_empty(t.text("No messages in this conversation.").into());
    ui.set_social_chat_compose(t.t("social.type_a_message_00cd58").into());
    ui.set_social_chat_draft(social.draft.clone().into());
    ui.set_social_chat_send(t.text("Send").into());
    ui.set_social_chat_typed(social.draft.chars().count() as i32);
    ui.set_social_chat_sending(ctrl.social_sending());
    ui.set_social_chat_problem(social.chat_problem.clone().unwrap_or_default().into());
    ui.set_social_messages(chat_messages(social.conversation.as_ref(), ctrl.social_pending_text(), &t));

    // The read-only overview is retained when the media service is unavailable.
    let party = ctrl.party_reads.clone();
    let voice=ctrl.party_voice().cloned();
    let recipients=ctrl.party_recipient_view();
    let draft=ctrl.party_recipient_waits_for_connection();
    let presentation = party_presentation(
        &t, party_available, &party, voice.as_ref(), ctrl.party_leave_pending(),
        draft || recipients.as_ref().is_some_and(|r| !r.selected.is_empty()), ctrl.party_invite_pending(),
    );
    let mut actions=party_actions(ctrl,|id|ctrl.party_friend_name(id).or_else(||social.friends.as_ref().and_then(|rows|rows.items("").iter().find(|row|row.text("xuid")==Some(id)))
        .and_then(|row|row.text("gamertag")).map(str::to_owned)));
    let mut member_avatars=std::collections::HashMap::new();
    if let Some(rows)=social.friends.as_ref() {
        for row in rows.items("") {
            if let (Some(id),Some(url))=(row.text("xuid"),row.text("avatarUrl")) {
                member_avatars.insert(id.to_owned(),url.to_owned());
            }
        }
    }
    let own_avatar=auth.avatar.clone();
    for row in actions.iter_mut().filter(|row|!row.member_name.is_empty()) {
        let url=if row.member_xuid.is_empty(){own_avatar.as_deref()}else{member_avatars.get(row.member_xuid.as_str()).map(String::as_str)};
        row.initial=row_initial(&row.member_name).into();
        if let Some(image)=ctrl.peek_avatar(url) {
            row.avatar=image;
            row.avatar_loaded=true;
        }
    }
    let mut control_actions=Vec::new();
    for kind in ["mic", "audio", "leave"] {
        if let Some(row)=actions.iter().find(|row|row.member_name.is_empty()&&(
            row.control==kind || (kind=="leave" && row.control=="leave-local")
        )) {
            control_actions.push(row.clone());
        }
    }
    // Keep distinct numbered labels for multiple parties; never collapse
    // ambiguous targets into identical icons. Invitation names stay visible.
    let mut plain_actions=Vec::new();
    for row in actions.iter_mut().filter(|row|row.member_name.is_empty()&&row.control.is_empty()) {
        if draft && (row.key == "start" || row.key.starts_with("connect-existing:")) {
            row.key = format!("review:{}",row.key).into();
            plain_actions.push(row.clone());
            continue;
        }
        let kind=match row.key.as_str() {
            "start" if party.current_active()==Some(0) => "start",
            key if party.existing.len()==1 && key.starts_with("connect-existing:") => "connect",
            key if party.existing.len()==1 && key.starts_with("leave-existing:") => "leave",
            "start" => continue,
            _ => {plain_actions.push(row.clone()); continue;}
        };
        let mut icon=row.clone();
        icon.control=kind.into();
        control_actions.push(icon);
    }
    if let Some(settings) = actions.iter().find(|row| row.control == "settings") {
        let before_leave = control_actions.iter().position(|row| matches!(row.control.as_str(), "leave" | "leave-local")).unwrap_or(control_actions.len());
        control_actions.insert(before_leave, settings.clone());
    }
    let roster_actions:Vec<_>=actions.iter().filter(|row|!row.member_name.is_empty()).cloned().collect();
    let controls_visible=!control_actions.is_empty();
    let mut strip=party_strip(
        &t, party_available, &party, voice.as_ref(), &actions,
        ctrl.party_leave_pending(), ctrl.party_start_batch_active(),
        ctrl.party_start_status(),
    );
    if !merged {
        strip.visible=false;
        strip.offset=0.;
    }
    ui.set_social_party_controls_visible(controls_visible);
    ui.set_social_party_strip_visible(strip.visible);
    ui.set_social_party_strip_connected(strip.connected);
    ui.set_social_party_strip_title(strip.title.into());
    ui.set_social_party_strip_detail(strip.detail.into());
    ui.set_social_party_strip_status(strip.status.into());
    ui.set_social_party_strip_actions(sync_control_rows(
        ui.get_social_party_strip_actions(), strip.actions,
        |a,b| a.key == b.key && a.label == b.label && a.enabled == b.enabled && a.checked == b.checked
            && a.control == b.control && a.accessible_label == b.accessible_label,
    ));
    ui.set_social_party_strip_offset(strip.offset);
    ui.set_social_party_members_title(if actions.iter().any(|row|!row.member_name.is_empty()) {t.t("social.party_members_aaf4a3").into()} else {Default::default()});
    let session=voice.as_ref().and_then(|v|v.text("session")).unwrap_or("");
    let same_session=ui.get_social_party_session().as_str()==session;
    ui.set_social_party_actions(sync_control_rows(ui.get_social_party_actions(),actions,|a,b| same_party_action(a,b,same_session)));
    ui.set_social_party_control_actions(sync_control_rows(ui.get_social_party_control_actions(),control_actions,|a,b| same_party_action(a,b,same_session)));
    ui.set_social_party_plain_actions(sync_control_rows(ui.get_social_party_plain_actions(),plain_actions,|a,b| same_party_action(a,b,same_session)));
    ui.set_social_party_roster_actions(sync_control_rows(ui.get_social_party_roster_actions(),roster_actions,|a,b| same_party_action(a,b,same_session)));
    ui.set_social_party_session(session.into());
    ui.set_social_party_error(presentation.error.into());
    ui.set_social_party_status(presentation.status.into());
    ui.set_social_party_voice_note(if let Some(status)=ctrl.party_start_status() {
        if presentation.notes.is_empty() {status} else {format!("{}\n{}", presentation.notes, status)}
    } else {presentation.notes.clone()}.into());
    ui.set_social_party_refresh_label(t.t("offline.refresh").into());
    ui.set_social_party_refresh_ready(party_available && !party.loading());
    ui.set_social_party_active_summary(presentation.membership.into());
    let now = chrono::Utc::now().timestamp_millis();
    let invitations: Vec<crate::generated::PartyAction> = party.invites.as_ref().filter(|_| party_available).into_iter()
        .flat_map(|rows| rows.items(""))
        .enumerate().filter(|(_, row)| party_invite_live(row, now))
        .map(|(index,row)| {
            let name = row.text("gamertag").filter(|s| !s.trim().is_empty()).map(str::to_owned).unwrap_or_else(|| format!("{} #{}",t.t("notifications.player"),index+1));
            let mut item = crate::generated::PartyAction { label: name.into(), ..Default::default() };
            if let Some(id) = row.text("selection").filter(|id| crate::core_party_service::valid_selection(id)) {
                let key = format!("accept-invite:{id}");
                if let Some(action) = ui.get_social_party_actions().iter().find(|a| a.key == key.as_str()) {
                    item.key = action.key;
                    item.focus_id = action.focus_id;
                    item.enabled = action.enabled;
                    item.accessible_label = action.accessible_label;
                    item.dismiss_key = format!("dismiss-invite:{id}").into();
                    item.dismiss_label = t.t("social.party_dismiss_local").into();
                }
            }
            item
        })
        .collect();
    ui.set_social_party_invitations_title(t.t("native.party_invitations_d98dc8cc73").into());
    ui.set_social_party_invite_summary(if party_available && party.inbox_loading() && invitations.is_empty() {
        t.t("ui.loading_ba3bbbe")
    } else if !party_available || party.failed[1] {
        t.t("native.could_not_load_xbox_party_invitations_ff577df4ed")
    } else if party.invites.is_none() {
        t.t("ui.loading_ba3bbbe")
    } else if invitations.is_empty() {
        t.t("native.no_active_party_invitations_816bbb2fae")
    } else { String::new() }.into());
    ui.set_social_party_invitations(model(invitations));
    ui.set_social_party_recipient_open(recipients.is_some());
    ui.set_social_party_recipient_title(t.t("social.invite_an_xbox_friend_0f5ccf").into());
    ui.set_social_party_recipient_send(t.t("social.invite_1fd9ae").into());
    ui.set_social_party_recipient_can_choose(recipients.as_ref().is_some_and(|v|v.can_choose));
    ui.set_social_party_recipient_can_send(recipients.as_ref().is_some_and(|v|v.can_send));
    if let Some(view)=recipients {
        let selected=view.options.iter().position(|(token,_)|token==&view.selected).map_or(0,|index|index as i32+1);
        let (mut keys,mut names)=(vec![slint::SharedString::default()],vec![slint::SharedString::from(t.t("social.choose_a_friend_35a26f"))]);
        for (token,name) in view.options {keys.push(token.into());names.push(name.into());}
        ui.set_social_party_recipient_keys(sync_model(ui.get_social_party_recipient_keys(),keys));
        ui.set_social_party_recipient_names(sync_model(ui.get_social_party_recipient_names(),names));
        ui.set_social_party_recipient_key(view.selected.into());
        ui.set_social_party_recipient_index(selected);
        ui.set_social_party_recipient_label(view.label.into());
        ui.set_social_party_recipient_status(view.status.into());
    } else {
        ui.set_social_party_recipient_keys(model(Vec::new()));
        ui.set_social_party_recipient_names(model(Vec::new()));
        ui.set_social_party_recipient_key(Default::default());
    }
    let _ = &snapshot;
}

pub(crate) struct PartyPresentation {
    pub(crate) status: String,
    pub(crate) membership: String,
    pub(crate) notes: String,
    pub(crate) error: String,
}

pub(crate) struct PartyStripView {
    pub visible: bool,
    pub connected: bool,
    pub title: String,
    pub detail: String,
    pub status: String,
    pub actions: Vec<crate::generated::PartyAction>,
    pub offset: f32,
}

fn party_status_once(view: &mut PartyStripView, text: String) {
    if view.status.is_empty() {
        view.status = text;
    }
}

fn party_player_count_text(t: &crate::i18n::Lang, count: usize) -> String {
    if count == 1 {
        t.t("social.party_player_one")
    } else {
        t.t_values("social.party_players", &[("count", &count.to_string())])
    }
}

pub(crate) fn party_invite_live(row: &Json, now: i64) -> bool {
    row.number("expiresAt").is_some_and(|end| end > now as f64)
}

fn same_party_action(a: &crate::generated::PartyAction, b: &crate::generated::PartyAction, same_session: bool) -> bool {
    same_session
        && a.key == b.key && a.label == b.label && a.enabled == b.enabled
        && a.checked == b.checked && a.control == b.control
        && a.speaking == b.speaking
        && a.accessible_label == b.accessible_label
        && a.member_name == b.member_name && a.member_detail == b.member_detail
        && a.member_role == b.member_role && a.member_xuid == b.member_xuid
        && a.avatar_loaded == b.avatar_loaded && a.initial == b.initial
}

fn party_strip(
    t: &crate::i18n::Lang,
    available: bool,
    reads: &crate::controller::PartyReads,
    voice: Option<&Json>,
    actions: &[crate::generated::PartyAction],
    leave_pending: bool,
    batch_active: bool,
    batch_status: Option<String>,
) -> PartyStripView {
    let mut view = PartyStripView {
        visible: available,
        connected: false,
        title: String::new(),
        detail: String::new(),
        status: batch_status.unwrap_or_default(),
        actions: Vec::new(),
        offset: 0.,
    };
    if !available {
        return view;
    }
    let phase = voice
        .and_then(|value| value.text("phase"))
        .unwrap_or("idle");
    let retry = voice.is_some_and(|value| value.bool_or("retryLeave", false));
    // A previous poll is not evidence while a fresh account read is pending.
    let active = reads.current_active();
    let open_party_count = voice.and_then(|value| {
        value
            .child("selfMember")
            .filter(|row| matches!(row, Json::Object(_)))
            .map(|_| 1 + value.items("peers").len())
    });
    let open_party_label = t.t("social.open_party");
    let open_party_detail = open_party_count.map(|count| party_player_count_text(t, count));
    let open_party = || crate::generated::PartyAction {
        key: "open-party".into(),
        label: open_party_label.clone().into(),
        enabled: true,
        focus_id: 9466,
        accessible_label: match open_party_detail.as_ref() {
            Some(detail) => format!("{open_party_label}, {detail}").into(),
            None => open_party_label.clone().into(),
        },
        ..Default::default()
    };
    if voice.is_none() {
        if active.is_none() {
            view.detail = t.t(if reads.failed[0] {
                "native.could_not_check_active_xbox_parties_66af580d2d"
            } else {
                "social.party_checking"
            });
        } else if active == Some(0) {
            view.title = t.t("social.party_dfa82f");
            view.detail = t.t("social.party_voice_unavailable");
        } else {
            view.title = t.t("social.party_in_party");
            party_status_once(&mut view, t.t("social.party_voice_unavailable"));
        }
        if reads.failed[0] || active.is_some() {
            view.actions.push(open_party());
        }
    } else if phase == "connecting" || phase == "leaving" || leave_pending {
        view.title = if phase == "connecting" {
            t.t("native.connecting_to_xbox_party_bc6afaeea9")
        } else {
            t.t("native.leaving_xbox_party_37c48656a3")
        };
    } else if retry {
        view.title = t.t("social.party_voice_leave_unconfirmed");
        view.actions.push(open_party());
    } else if phase == "connected" {
        view.connected = true;
        view.title = open_party_label.clone();
        view.detail = open_party_detail.clone().unwrap_or_default();
        view.actions.push(open_party());
        for row in actions.iter().filter(|row| matches!(row.key.as_str(), "mic-on" | "mic-off" | "audio-on" | "audio-off")) {
            view.actions.push(row.clone());
        }
    } else if active.is_none() {
        view.detail = t.t(if reads.failed[0] {
            "native.could_not_check_active_xbox_parties_66af580d2d"
        } else {
            "social.party_checking"
        });
        if reads.failed[0] {
            view.actions.push(open_party());
        }
    } else if active == Some(0) {
        if !batch_active {
            if let Some(start) = actions.iter().find(|row| row.key == "start") {
                view.actions.push(start.clone());
            }
        }
    } else {
        view.title = t.t("social.party_in_party");
        if !batch_active && reads.existing.len() == 1 {
            if let Some(connect) = actions
                .iter()
                .find(|row| row.enabled && row.key.starts_with("connect-existing:"))
            {
                view.actions.push(connect.clone());
            }
        }
        if view.actions.is_empty() {
            view.actions.push(open_party());
        }
        if reads.existing.len() > 1 {
            party_status_once(&mut view, t.t("social.party_multiple_active"));
        }
    }

    if let Some(voice) = voice {
        if view.status.is_empty() {
            if let Some(error) = voice.text("error").filter(|text| !text.is_empty()) {
                view.status = party_voice_error(t, error);
            }
        }
    }

    let mut height = if view.connected {
        54.
    } else if !view.title.is_empty() {
        44.
    } else if !view.actions.is_empty() {
        40.
    } else {
        0.
    };
    if !view.connected && view.title.is_empty() && !view.detail.is_empty() {
        height += 18.;
    }
    if !view.status.is_empty() {
        height += 38.;
    }
    view.offset = if height > 0. { height + 10. } else { 0. };
    view
}

fn party_voice_error(t: &crate::i18n::Lang, error: &str) -> String {
    if error == crate::core_party_session::CURRENT_LEAVE_UNKNOWN {
        return t.t("social.party_current_leave_unknown");
    }
    if error == crate::core_party_session::CREATE_UNKNOWN {
        // Account membership cannot prove which attempt created the Party.
        return t.t("social.party_create_unknown_here");
    }
    t.text(error)
}

/// Copy only. The current action tokens, account checks and Core remain authoritative.
pub(crate) fn party_presentation(
    t: &crate::i18n::Lang,
    reads_available: bool,
    reads: &crate::controller::PartyReads,
    voice: Option<&Json>,
    leave_pending: bool,
    recipient_draft: bool,
    invite_pending: bool,
) -> PartyPresentation {
    let voice = voice.filter(|_| reads_available);
    let phase = voice.and_then(|v| v.text("phase"));
    let leaving = voice.is_some() && (leave_pending || phase == Some("leaving"));
    let retry = voice.is_some_and(|v| v.bool_or("retryLeave", false));
    let connecting = phase == Some("connecting");
    let connected = phase == Some("connected");
    let local_voice_only = voice.is_some_and(|v| v.bool_or("localVoiceOnly", false));
    let verified_connected = connected && voice.is_some_and(|v| match v.flag("membershipConfirmed") {
        Some(confirmed) => confirmed && matches!(v.child("selfMember"), Some(Json::Object(_))),
        None => !local_voice_only,
    });
    let ready_for_choice = matches!(phase, Some("idle" | "error")) && !leaving && !retry;
    // The service reports account Party IDs, not which device is online.
    let active = reads_available.then(|| reads.current_active()).flatten();
    let in_party = active.is_some_and(|count| count > 0);
    let has_existing_choice = in_party && !reads.existing.is_empty();
    let status = if leaving && local_voice_only && !connected {
        t.t("social.party_voice_disconnecting_here")
    } else if leaving {
        t.t("native.leaving_xbox_party_37c48656a3")
    } else if retry {
        t.t("social.party_voice_leave_unconfirmed")
    } else if connecting {
        t.t("native.connecting_to_xbox_party_bc6afaeea9")
    } else if connected && !verified_connected {
        t.t("social.party_dfa82f")
    } else if verified_connected || in_party {
        t.t("social.party_in_party")
    } else if active == Some(0) {
        t.t("social.party_not_in_party")
    } else if reads_available && !reads.failed[0] && active.is_none() {
        t.t("social.party_checking")
    } else {
        t.t("social.party_dfa82f")
    };
    let membership = if leaving || retry || connecting || verified_connected {
        String::new()
    } else if connected {
        t.t("social.party_membership_unconfirmed")
    } else if !reads_available {
        t.t("native.xbox_party_status_is_unavailable_426653a87e")
    } else if reads.failed[0] {
        t.t("native.could_not_check_active_xbox_parties_66af580d2d")
    } else {
        String::new()
    };
    let mut notes = Vec::new();
    if voice.is_none() {
        notes.push(t.t("native.joining_parties_and_voice_chat_are_not_ava_a529117133"));
    } else if !leaving && !retry {
        if connected {
            if invite_pending {
                notes.push(t.t("social.party_invite_pending"));
            } else if recipient_draft {
                notes.push(t.t("social.party_invite_review"));
            } else if let Some(sent) = voice.and_then(|v| v.flag("inviteResult")) {
                notes.push(t.t(if sent {
                    "native.xbox_accepted_the_invite_delivery_is_not_c_dd8ccf270d"
                } else {
                    "native.xbox_did_not_confirm_sending_the_party_inv_7c4b9a64f8"
                }));
            }
        } else if ready_for_choice && in_party {
            if has_existing_choice {
                notes.push(t.t("native.leaving_an_existing_party_also_disconnects_97f7b69a02"));
            }
        }
        if recipient_draft && (connecting || ready_for_choice) {
            notes.push(t.t(if connecting {
                "social.party_invite_connecting"
            } else if has_existing_choice {
                "social.party_invite_connect"
            } else {
                "social.party_voice_recipient_draft"
            }));
        }
    }
    PartyPresentation {
        status,
        membership,
        notes: notes.join("\n"),
        error: voice.and_then(|v| v.text("error")).map(|s| party_voice_error(t,s)).unwrap_or_default(),
    }
}

pub(crate) fn party_actions(ctrl:&Controller, friend_name:impl Fn(&str)->Option<String>)->Vec<crate::generated::PartyAction>{
    let t=ctrl.lang();let party=&ctrl.party_reads;let voice=ctrl.party_voice();
    let phase=voice.and_then(|v|v.text("phase")).unwrap_or("idle");
    let mic=voice.is_some_and(|v|v.bool_or("mic",false));
    let retry=voice.is_some_and(|v|v.bool_or("retryLeave",false));
    let pending=ctrl.party_command_pending();
    let control_pending=voice.is_some_and(|v|v.bool_or("controlPending",false));
    let audio_pending=pending||control_pending;
    let mic_enabled=!pending && !control_pending;
    let local_only=voice.is_some_and(|v|v.bool_or("localVoiceOnly",false));
    let mut actions=Vec::new();
    fn push_action(actions:&mut Vec<crate::generated::PartyAction>,key:&str,label:String,focus_id:i32,enabled:bool,member:Option<(String,String)>)->usize {
        let (name,detail)=member.unwrap_or_default();
        actions.push(crate::generated::PartyAction{key:key.into(),label:label.clone().into(),focus_id,enabled,member_name:name.into(),member_detail:detail.into(),accessible_label:label.into(),..Default::default()});
        actions.len()-1
    }
    let detail=|row:&Json,status:String|if row.text("role")==Some("owner") {
        format!("{} · {status}",t.t("social.owner_4b1b8a"))
    }else{status};
    if let Some(voice)=voice {
        if retry || matches!(phase,"connected"|"connecting") {
            if retry {
                let label=t.t("native.retry_leave_b5bff870b5");
                let idx=push_action(&mut actions,"leave",label.clone(),9461,!ctrl.party_leave_pending(),None);
                actions[idx].accessible_label=label.into();
            } else if local_only && phase=="connecting" {
                // Cancelling setup is not a request to leave a joined Party.
                let label=t.t("ui.cancel_19766ed");
                let idx=push_action(&mut actions,"leave",label.clone(),9461,!ctrl.party_leave_pending(),None);
                actions[idx].accessible_label=label.into();
                actions[idx].control="leave-local".into();
            } else {
                let label=t.t("native.leave_party_080aba5354");
                let key=if local_only {"leave-current"} else {"leave"};
                let idx=push_action(&mut actions,key,label.clone(),9461,!ctrl.party_leave_pending(),None);
                actions[idx].accessible_label=label.into();
                if phase=="connected" { actions[idx].control="leave".into(); }
            }
        } else if matches!(phase,"idle"|"error") {
            if party.existing.is_empty() {
                push_action(&mut actions,"start",t.t("native.start_a_party_f2b92eef4f"),9460,party.active==Some(0)&&!pending&&!party.active_loading(),None);
            } else if party.current_active().is_some_and(|count| count > 0) {
                for (i,key) in party.existing.iter().enumerate() {
                    let i=i as i32;
                    let connect=t.t("social.connect_here_e56500");
                    let leave=t.t("native.leave_existing_party_6dcace7f49");
                    let suffix=if party.existing.len()>1 {format!(" ({})",i+1)}else{String::new()};
                    push_action(&mut actions,&format!("connect-existing:{key}"),format!("{connect}{suffix}"),16200+2*i,!pending&&!party.active_loading(),None);
                    push_action(&mut actions,&format!("leave-existing:{key}"),format!("{leave}{suffix}"),16201+2*i,!pending&&!party.loading(),None);
                }
            }
        }
        if matches!(phase,"idle"|"error"|"connected") {
            let idx=push_action(&mut actions,"party-settings",t.t("social.party_input_settings"),9467,!ctrl.party_leave_pending(),None);
            actions[idx].control="settings".into();
        }
        {
            if let Some(inbox)=party.invites.as_ref() {
                let now=chrono::Utc::now().timestamp_millis();
                for (index,invite) in inbox.items("").iter().take(100).enumerate() {
                    let Some(key)=invite.text("selection").filter(|key|crate::core_party_service::valid_selection(key)) else{continue;};
                    if !party_invite_live(invite, now){continue;}
                    let can_join = matches!(phase,"idle"|"error") && !retry && party.active == Some(0) && !pending && !party.loading();
                    let name=invite.text("gamertag").filter(|s| !s.trim().is_empty());
                    let label=name.map(|s| t.t_values("social.party_invite_accept",&[("name",s)]))
                        .unwrap_or_else(|| t.t_values("social.party_invite_accept",&[("name",&format!("{} #{}",t.t("notifications.player"),index+1))]));
                    let accept=push_action(&mut actions,&format!("accept-invite:{key}"),label,16400+index as i32,can_join,None);
                    actions[accept].control=if name.is_some(){"invite-accept"}else{"invite-unnamed"}.into();
                    let dismiss=push_action(&mut actions,&format!("dismiss-invite:{key}"),t.t("social.party_dismiss_local"),16500+index as i32,true,None);
                    actions[dismiss].control="invite-dismiss".into();
                }
            }
        }
        if phase=="connected" {
            let idx=push_action(&mut actions,if mic{"mic-off"}else{"mic-on"},if mic{t.t("social.microphone_disable")}else{t.t("social.microphone_enable")},9462,mic_enabled,None);
            actions[idx].control="mic".into();
            actions[idx].checked=mic;
            actions[idx].accessible_label=t.t("social.party_microphone_control").into();
            if let Some(output)=voice.flag("output") {
                let idx=push_action(&mut actions,if output{"audio-off"}else{"audio-on"},if output{t.t("social.party_audio_on")}else{t.t("social.party_audio_off")},9465,!audio_pending,None);
                actions[idx].control="audio".into();
                actions[idx].checked=output;
                actions[idx].accessible_label=t.t("social.party_audio_control").into();
            }
            if let Some(me)=voice.child("selfMember").filter(|row|matches!(row,Json::Object(_))) {
                let status=if mic{t.t("social.microphone_on")}else{t.t("social.microphone_off")};
                let idx=push_action(&mut actions,"",String::new(),0,false,Some((t.t("social.party_you"),detail(me,status))));
                actions[idx].speaking=mic && me.bool_or("speaking",false);
                if me.text("role")==Some("owner") { actions[idx].member_role=t.t("social.owner_4b1b8a").into(); }
            }
            for (i,peer) in voice.items("peers").iter().take(128).enumerate() {
                let Some(id)=peer.text("xuid").filter(|id|crate::core_social::xuid(id)) else {continue;};
                let name=friend_name(id).map(|name|name.chars().filter(|c|!c.is_control()).take(64).collect::<String>())
                    .filter(|name|!name.trim().is_empty()).unwrap_or_else(||t.t("notifications.player"));
                let muted=peer.bool_or("muted",false);
                let verb=if muted{t.t("native.unmute_ce4ee4efc5")}else{t.t("native.mute_8dd6857baf")};
                let status=if muted{t.t("native.muted_for_you_14b81036ef")}else{t.t("native.not_muted_locally_8bf30c6c23")};
                let idx=push_action(&mut actions,&format!("{}:{id}",if muted{"unmute"}else{"mute"}),verb,16000+i as i32,!audio_pending,Some((name.clone(),detail(peer,status))));
                actions[idx].member_xuid=id.into();
                actions[idx].speaking=!muted && voice.bool_or("output",false) && peer.bool_or("speaking",false);
                actions[idx].checked=!muted;
                if peer.text("role")==Some("owner") { actions[idx].member_role=t.t("social.owner_4b1b8a").into(); }
                actions[idx].accessible_label=t.t_values("social.party_member_audio_control",&[("name",&name)]).into();
            }
        }
    }
    actions
}

#[test]
fn chat_timestamp_uses_local_time_and_keeps_dates_for_older_messages() {
    let raw = "2026-11-30T21:15:00Z";
    let local = chrono::DateTime::parse_from_rfc3339(raw).unwrap().with_timezone(&chrono::Local);
    let day = local.date_naive();
    let cs = crate::i18n::Lang::new("cs");
    let en = crate::i18n::Lang::new("en");
    let pl = crate::i18n::Lang::new("pl-PL");
    assert_eq!(cs.chat_timestamp(raw, day), local.format("%H:%M").to_string());
    assert_eq!(cs.chat_timestamp(raw, day.pred_opt().unwrap()), local.format("%-d. %-m. %H:%M").to_string());
    assert_eq!(en.chat_timestamp(raw, day.pred_opt().unwrap()), local.format("%b %-d, %H:%M").to_string());
    assert_eq!(pl.chat_timestamp(raw, day), local.format("%H:%M").to_string());
    for other in [day.pred_opt().unwrap(), day - chrono::Days::new(366)] {
        assert_eq!(pl.chat_timestamp(raw, other), local.format("%d.%m.%Y %H:%M").to_string());
    }
    assert!(pl.chat_timestamp("bad input", day).is_empty());
}

pub(crate) fn chat_messages(conversation: Option<&Json>, pending: Option<(&str,&str)>, lang: &crate::i18n::Lang) -> slint::ModelRc<crate::generated::SocialMessage> {
    let today = chrono::Local::now().date_naive();
    let mut messages = Vec::new();
    if let Some(conversation) = conversation {
        for message in conversation.items("").iter() {
            messages.push(crate::generated::SocialMessage {
                id: message.text("id").unwrap_or("").into(),
                text: message.text("text").unwrap_or("").into(),
                time: message.text("timestamp").map(|raw| lang.chat_timestamp(raw, today)).unwrap_or_default().into(),
                mine: message.bool_or("mine", false),
                filtered: message.bool_or("hidden", false),
            });
        }
    }
    if let Some((id,text))=pending {
        messages.push(crate::generated::SocialMessage {
            id:format!("local-sending:{id}").into(), text:text.into(), mine:true, filtered:false,
            time:lang.t("native.sending_b8ed5279e8").into(),
        });
    }
    model(messages)
}

fn account_storage_note(ctrl: &Controller, auth: &AuthVm) -> String {
    let mut note = ctrl.lang().text(&auth.note);
    let store = ctrl.snapshot().child("credentialStore");
    let text = match store.and_then(|s| s.text("availability")) {
        Some("ready") if auth.stored != Some(true) => "Local encrypted storage is available.",
        Some("unavailable") if store.and_then(|s| s.text("healthCode")) == Some("provider-component-unavailable") =>
            "The local credential component is unavailable.",
        Some("unavailable") => "Local encrypted storage could not be verified.",
        _ => return note,
    };
    if !note.is_empty() { note.push('\n'); }
    note.push_str(&ctrl.lang().text(text));
    note
}

fn backend_bootstrap_status(ctrl:&Controller) -> String {
    let t=ctrl.lang();
    match ctrl.snapshot().text("backendBootstrap") {
        Some("installing") => t.t("native.installing_nexus_backend_before_sign_in_93a73e0f00"),
        Some("no-release") => t.t("native.no_compatible_nexus_backend_is_published_o_fa86373de7"),
        Some("failed") => t.t("native.nexus_backend_could_not_be_installed_or_ve_b8bca4cb2f"),
        _ => t.t("native.nexus_backend_is_unavailable_microsoft_sig_97b38e32e9"),
    }
}

fn account_availability(ctrl: &Controller) -> String {
    let store = ctrl.snapshot().child("credentialStore");
    let note = match store.and_then(|value| value.text("reason")) {
        Some("AUTH_SYSTEM_BROWSER_UNSUPPORTED") if AuthVm::from_json(ctrl.snapshot()).stored != Some(true) =>
            "This build cannot add a Microsoft Store account through your browser yet.",
        Some("AUTH_SYSTEM_BROWSER_UNSUPPORTED") => return String::new(),
        Some("AUTH_BROWSER_NOT_SELECTED") if AuthVm::from_json(ctrl.snapshot()).stored == Some(true) => return String::new(),
        Some("AUTH_BROWSER_NOT_SELECTED") => "Sign in opens the system browser chooser.",
        Some("AUTH_BROWSER_UNAVAILABLE") => "The selected browser is unavailable. Choose another explicitly.",
        Some("AUTH_DISPLAY_UNAVAILABLE") => "Microsoft sign-in needs a graphical session.",
        Some("AUTH_BACKEND_UNAVAILABLE") => return backend_bootstrap_status(ctrl),
        Some(_) => "Microsoft sign-in is unavailable.",
        None => return String::new(),
    };
    ctrl.lang().text(note)
}

fn paint_offline_permissions(ctrl:&Controller,ui:&App,t:&crate::i18n::Lang) {
    let (status,error)=ctrl.offline_permissions_info();
    let enabled=status.and_then(|row|row["enabled"].as_bool());
    ui.set_settings_offline_visible(ctrl.offline_permissions_visible());
    ui.set_settings_offline_title(t.t("native.offline_permissions_742214735e").into());
    ui.set_settings_offline_status(enabled.map(|enabled|t.t(if enabled{"offline.on"}else{"offline.off"})).unwrap_or_default().into());
    ui.set_settings_offline_tone(if enabled==Some(true) {"ready"}else{"off"}.into());
    ui.set_settings_offline_refresh(t.t("offline.refresh").into());
    ui.set_settings_offline_busy(ctrl.offline_permissions_busy());
    ui.set_settings_offline_refresh_enabled(ctrl.offline_permissions_can_check());
    let can_set=ctrl.implemented(crate::core_offline_status::SET);
    ui.set_settings_offline_toggle_visible(can_set && enabled.is_some());
    ui.set_settings_offline_toggle_enabled(ctrl.offline_permissions_can_change());
    ui.set_settings_offline_checked(enabled==Some(true));
    ui.set_settings_offline_toggle_label(t.t("offline.toggle").into());
    let detail=if let Some(error)=error {t.text(error)} else if ctrl.offline_permissions_busy() {
        t.t("offline.checking")
    } else if let Some(enabled)=enabled {
        if enabled { String::new() } else { t.t("offline.disabled_note") }
    } else {t.text("Check the current Xbox offline designation for this device.")};
    ui.set_settings_offline_detail(detail.into());
    let quota=status.map(|row|{
        let count=|key|row[key].as_u64().filter(|n|*n<=10_000);
        let days=count("periodDays").filter(|days|*days>0 && *days!=365).map(|days|days.to_string());
        let max=count("maxToggles").filter(|max|*max>0);
        let next=row["nextChangeAt"].as_str().and_then(|date|chrono::DateTime::parse_from_rfc3339(date).ok())
            .map(|date|date.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string());
        match (count("remainingToggles"),days.as_deref(),max,next.as_deref()) {
            (Some(0),Some(days),_,Some(date))=>t.t_values("message.you_have_used_every_change_for_this_cd98b78",&[("days",days),("date",date)]),
            (Some(0),None,_,Some(date))=>t.t_values("message.you_have_used_every_change_for_this_d9c16e9",&[("date",date)]),
            (Some(0),Some(days),_,None)=>t.t_values("message.you_have_used_every_change_for_this_ad01041",&[("days",days)]),
            (Some(0),_,_,_)=>t.t("message.you_have_used_every_change_for_this_484928d"),
            (Some(remaining),Some(days),Some(max),_)=>t.t_values("message.changes_left_in_this_day_period_of_95e484e",&[("days",days),("remaining",&remaining.to_string()),("max",&max.to_string())]),
            (Some(remaining),None,Some(max),_)=>t.t_values("message.changes_left_this_year_of_5c74aad",&[("remaining",&remaining.to_string()),("max",&max.to_string())]),
            (Some(remaining),Some(days),None,_)=>t.t_values("message.changes_left_in_this_day_period_10bace0",&[("days",days),("remaining",&remaining.to_string())]),
            (Some(remaining),_,_,_)=>t.t_values("message.changes_left_this_year_ff06332",&[("remaining",&remaining.to_string())]),
            (None,Some(days),Some(max),_)=>t.t_count("offline.limit_days",max,&[("days",days)]),
            (None,None,Some(max),_)=>t.t_count("offline.limit_year",max,&[]),
            _=>t.t("offline.limit_unknown"),
        }
    }).unwrap_or_default();
    ui.set_settings_offline_quota(quota.into());
    let limit=if can_set {
        if status.is_some_and(|row|row["launchSupported"]==false) {t.t("offline.compatible_components_required")}
        else if enabled==Some(true) {t.t("offline.enabled_note")} else {String::new()}
    } else {t.text(match status.and_then(|row|row["launchSupported"].as_bool()) {
        Some(true)=>"Changing the designated device is not available here. On a designated device, play each game once online before playing offline.",
        Some(false)=>"Changing the designated device is not available here. Offline play requires a compatible managed runtime.",
        None=>"Changing the designated device is not available here.",
    })};
    ui.set_settings_offline_limit(limit.into());
}

/// A pre-Core setup has no account capability snapshot yet. Signing in there
/// commits the same folder selections and opens the normal account flow.
fn paint_wizard(ctrl: &mut Controller, ui: &App) {
    let t = ctrl.lang().clone();
    ui.set_first_run(ctrl.wizard_active());
    if !ui.get_first_run() {return;}
    if ui.get_wizard_ambient().size().width==0 {
        if let Some(pixels)=Ambient::render(slint::SharedPixelBuffer::new(1,1),800,500){ui.set_wizard_ambient(slint::Image::from_rgb8(pixels));}
    }
    let recover=ctrl.storage.recovery;
    let previous=crate::app_paths::storage::previous();
    let confirm=ctrl.storage.confirm_back;
    ui.set_wizard_heading(t.t(if recover {"storage.title"}else{"storage.folders"}).into());
    ui.set_wizard_title(t.t("storage.welcome").into());
    ui.set_wizard_report(t.t("storage.report").into());
    ui.set_wizard_choose_hint(t.t(if recover {"storage.missing"}else{"storage.later"}).into());
    ui.set_wizard_data_label(t.t("storage.data").into());
    ui.set_wizard_data_hint(t.t("storage.includes").into());
    ui.set_wizard_data(ctrl.storage.root().display().to_string().into());
    ui.set_wizard_data_enabled(ctrl.storage.bootstrap && !recover);
    ui.set_wizard_recovery(recover);
    ui.set_wizard_folder_label(t.t("ui.games_folder_4253203").into());
    ui.set_wizard_folder_hint(if crate::platform::chooser::valid_path(&ctrl.settings.install_root) {
        t.t("storage.games")
    } else {t.text("Choose an absolute games folder or use Browse.")}.into());
    ui.set_wizard_browse_label(t.t("ui.browse_3227aa9").into());
    ui.set_wizard_login(if recover && previous.is_some(){t.t(if confirm{"ui.cancel_19766ed"}else{"storage.back"})}
        else if ctrl.storage.bootstrap && !recover {t.t("native.sign_in_with_microsoft_92fa49e988")}else{String::new()}.into());
    ui.set_wizard_login_enabled(ctrl.storage.bootstrap && (recover || ctrl.wizard_can_finish()));
    ui.set_wizard_start(t.t(if confirm {"storage.back"}else if recover {"social.try_again_d8b839"}else{"ui.start_using_nexus_0eef2be"}).into());
    ui.set_wizard_saving(ctrl.wizard_saving);
    ui.set_wizard_folder_enabled(ctrl.wizard_can_edit());
    ui.set_wizard_start_enabled(recover || ctrl.wizard_can_finish());
    ui.set_wizard_install_root(ctrl.settings.install_root.clone().into());
    let hint=if confirm {t.t_values("storage.revert",&[("path",&previous.unwrap_or_default().display().to_string())])}
        else if recover {String::new()}else if ctrl.storage.bootstrap {t.t("storage.optional")}
        else {let auth=AuthVm::from_json(ctrl.snapshot());let status=account_availability(ctrl);
            if ctrl.account_busy() || auth.stored==Some(true) {account_storage_note(ctrl,&auth)}else if status.is_empty(){t.t("storage.optional")}else{status}};
    ui.set_wizard_signin_hint(hint.into());
}

fn game_release_date(raw: &str) -> Option<chrono::NaiveDate> {
    // Use the calendar day in the Store's offset, even near midnight.
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|date| date.date_naive())
        .or_else(|_| raw.parse::<chrono::NaiveDate>())
        .ok()
}

#[test]
fn game_release_date_preserves_store_day_and_rejects_invalid_input() {
    let day = chrono::NaiveDate::from_ymd_opt(2026, 9, 29);
    for raw in ["2026-09-29", "2026-09-29T00:01:00+14:00", "2026-09-29T23:59:00-11:00"] {
        assert_eq!(game_release_date(raw), day);
    }
    for raw in ["", "invalid", "2026-02-29", "2026-09-29T25:00:00Z"] {
        assert_eq!(game_release_date(raw), None);
    }
}

/// Game detail (`GameDetails.tsx`). Values come only from the applied
/// `game-details` / `game-activity` / `game-achievements` replies.
fn paint_detail(ctrl: &mut Controller, ui: &App) {
    let t = ctrl.lang().clone();
    let snapshot = ctrl.snapshot().clone();
    let detail = ctrl.detail.clone();
    ui.set_detail_open(detail.open);
    // Key the viewport to navigation, not to asynchronously refreshed metadata.
    ui.set_detail_view_key(if detail.open {
        let game_id = if detail.kind == "catalog" { "" } else { detail.id.as_str() };
        serde_json::json!([detail.kind, game_id, detail.product_id]).to_string().into()
    } else { Default::default() });
    ui.set_achievements_dialog_open(detail.open && detail.achievements_open);
    let cloud=if detail.open&&detail.kind=="game"{ctrl.detail_cloud.for_game(&snapshot,&detail.id)}else{None};
    use crate::detail_cloud::Status;
    let (label,heading,body)=cloud.as_ref().map(|view|view.copy(&t)).unwrap_or_default();
    ui.set_detail_cloud_label(label.into());
    ui.set_detail_cloud_heading(heading.into());
    ui.set_detail_cloud_detail(body.into());
    ui.set_detail_cloud_expanded(cloud.is_some()&&detail.cloud_expanded);
    ui.set_detail_cloud_finishing(cloud.as_ref().is_some_and(|v|v.status==Status::Finishing));
    ui.set_detail_cloud_review_label(if cloud.as_ref().is_some_and(|v|v.review)&&ctrl.can_acknowledge_cloud_warning() {
        t.t("native.acknowledge_for_next_launch_c9b3c2f7df").into()
    }else{Default::default()});
    ui.set_detail_cloud_compare_label(if cloud.as_ref().is_some_and(|v|v.status==Status::Resolver) {
        t.t("native.how_to_compare_saves_05b9686c22").into()
    }else{Default::default()});
    if !detail.open {
        ui.set_gallery_open(false);
        ui.set_detail_backdrop_loaded(false);
        ui.set_detail_backdrop(Default::default());
        return;
    }
    let game = snapshot::game(&snapshot, &detail.id);
    let metadata = detail.metadata.clone().unwrap_or(Json::Null);
    let product = ctrl.detail_catalog_product().cloned();

    let title = metadata.text("title").map(str::to_string)
        .or_else(|| game.as_ref().map(|game| game.title.clone()))
        .or_else(|| product.as_ref().and_then(|product| product.text("title")).map(str::to_string))
        .unwrap_or_default();
    let publisher = metadata.text("publisher").map(str::to_string)
        .or_else(|| game.as_ref().and_then(|game| game.publisher.clone()))
        .or_else(|| product.as_ref().and_then(|product| product.text("publisher")).map(str::to_string))
        .unwrap_or_default();
    let hero_url = metadata.text("heroUrl").map(str::to_string)
        .or_else(|| game.as_ref().and_then(|game| game.hero_url.clone()))
        .or_else(|| product.as_ref().and_then(|product| product.text("heroUrl").or_else(||product.text("posterUrl"))).map(str::to_string));
    let hero = hero_url.as_deref().filter(|url| !url.is_empty())
        .and_then(|url|ctrl.images().request_detail_hero(url, ui.get_detail_hero_aspect()));
    let backdrop = hero_url.as_deref().filter(|url|!url.is_empty()).and_then(|url|
        ctrl.images().request(&format!("nexus-detail-blur:{}:{url}",ui.get_detail_hero_aspect().clamp(4,28))));
    ui.set_detail_back_label(match detail.back_to.as_str() {
        "store" => t.t("game.back_to_store"), "home" => t.t("game.back_to_home"),
        "downloads" => t.text("Back to Install Queue"), _ => t.t("ui.my_library_d931dba"),
    }.into());
    ui.set_detail_title(title.clone().into());
    ui.set_detail_publisher(publisher.clone().into());
    ui.set_detail_hero(hero.clone().unwrap_or_default());
    ui.set_detail_hero_loaded(hero.is_some());
    ui.set_detail_backdrop_loaded(backdrop.is_some());
    ui.set_detail_backdrop(backdrop.unwrap_or_default());
    ui.set_detail_about_title(t.t("ui.about_the_game_e2a1493").into());
    ui.set_detail_read_more(t.t("ui.read_more_83b7941").into());
    ui.set_detail_show_less(t.t("ui.show_less_94ea9b1").into());
    // Row counts follow the column the page will actually lay out, so cards and
    // thumbnails keep their size instead of stretching on a wide window. The
    // thresholds mirror `GameDetailPage` in ui/features/detail.slint.
    let page_area = ui.get_rendered_width() - if ui.get_narrow_sidebar() { 82.0 } else { 242.0 };
    let column = (page_area * 0.88).clamp(1460.0, 2240.0).min(page_area)
        - if ui.get_narrow_page() { 32.0 } else { 76.0 };
    let text_column = if ui.get_narrow_page() { column } else { column - 263.0 };
    // Keep all four public entries ready while Slint adapts to a resize.
    let achievement_count = 4;
    let screenshot_count = if text_column >= 1530.0 { 6 }
        else if text_column >= 1250.0 { 5 }
        else if text_column >= 970.0 { 4 }
        else if text_column >= 690.0 { 3 } else { 2 };
    ui.set_detail_gallery_title(t.t("ui.screenshots_067348c").into());
    ui.set_detail_info_title(t.t("ui.game_information_978fa44").into());
    ui.set_detail_refresh(t.t("offline.refresh").into());
    ui.set_detail_manage_label(t.t("ui.manage_5a23444").into());
    ui.set_detail_store_label(t.t("ui.store_page_9c667df").into());
    ui.set_detail_about_expanded(detail.about_expanded);
    let description = metadata.text("description").filter(|text| !text.trim().is_empty())
        .or_else(|| product.as_ref().and_then(|row| row.text("description")));
    ui.set_detail_description(description.unwrap_or("").into());
    let vc = ctrl.detail_vc_hint();
    ui.set_detail_compatibility_note(Default::default());
    let launch_note = if game.as_ref().is_some_and(|game| game.ready()) {
        let backend = BackendVm(snapshot.child("backend").unwrap_or(&Json::Null));
        if !ctrl.companion_note.is_empty() {
            t.text(&ctrl.companion_note)
        } else if !ctrl.implemented("launch-game") {
            t.text("Game launch is not available yet.")
        } else if snapshot.flag("portablePlay") != Some(true) && (!backend.available() || !backend.caps().run()) {
            t.text("The selected backend cannot launch games.")
        } else if !ctrl.implemented("game-runtime-readiness") {
            t.text("The selected runtime could not be verified.")
        } else if ctrl.active_update(&detail.id).is_some() {
            // A completed refusal predating the update remains actionable.
            detail.runtime_problem.as_deref().map(|reason|t.text(reason)).unwrap_or_default()
        } else if ctrl.detail_runtime_checking() {
            // Pending work is shown by the busy Play control, not a red error.
            String::new()
        } else if detail.runtime_ready.is_none() {
            // No completed result can mean a busy channel or a superseded
            // read. Only a real refusal may describe a runtime problem.
            detail.runtime_problem.as_deref().map(|reason|t.text(reason)).unwrap_or_default()
        } else if detail.runtime_ready == Some(false) {
            detail.runtime_problem.as_deref().or_else(|| detail.launch_options.as_ref().and_then(|value| value.text("runtimeReason")))
                .map(|reason| t.text(reason)).unwrap_or_else(|| t.text("The selected runtime is not ready."))
        } else if vc.and_then(|hint| hint.flag("vcBlocksPlay")) == Some(true) {
            t.text("Install the required Microsoft VC++ runtime before playing.")
        } else {
            String::new()
        }
    } else { String::new() };
    let problem = detail.error.as_deref().map(|message|t.text(message)).unwrap_or(launch_note);
    ui.set_detail_problem(problem.into());
    let update = game.as_ref().and_then(|game| snapshot.child("gameUpdates").and_then(|updates| updates.child(&game.id)));
    let active = ctrl.active_update(&detail.id);
    let failed = detail.update_failure_id.as_deref().and_then(|id|snapshot.items("downloads").iter().find(|row|row.text("id")==Some(id)));
    let meter = active.filter(|task| task.text("status") == Some("running"))
        .filter(|_| game.is_some() && !ctrl.game_busy(&detail.id))
        .map(|task| {
            let value = task.number("progress").filter(|n| n.is_finite()).map(|n| n.clamp(0., 99.));
            crate::generated::UpdateMeter {
                visible: true,
                amount: update_amount(&t, task.number("downloadedBytes"), task.number("totalBytes")).into(),
                percent: value.map(|v| format!("{}%", v.round() as i64)).unwrap_or_default().into(),
                progress: value.unwrap_or_default() as f32,
                indeterminate: value.is_none() && task.flag("cancelling") != Some(true),
            }
        }).unwrap_or_default();
    let (update_text, update_tone) = match (update, active, failed) {
        (Some(status), _, _) if status.text("error").is_some_and(|s|!s.is_empty()) => (t.text(&status.string("error")), "error"),
        (_, Some(task), _) => {
            if let Some(error) = task.text("error").filter(|s| !s.is_empty()) {
                (t.download_error(error), "error")
            } else if meter.visible {
                (String::new(), "neutral")
            } else {
                let mut progress = Vec::new();
                if task.text("status") == Some("paused") { progress.push(queue_status(&t, "paused")); }
                if let Some(percent) = task.number("progress") {
                    progress.push(format!("{}%", percent.round().clamp(0., 99.) as i64));
                }
                if let Some(total) = task.number("totalBytes").filter(|n| *n > 0.) {
                    progress.push(format!("{} / {}", snapshot::size_text(task.number("downloadedBytes").unwrap_or(0.)), snapshot::size_text(total)));
                }
                (progress.join(" · "), "neutral")
            }
        }
        _ if ctrl.update_pending(&detail.id) => (String::new(), "neutral"),
        (_, _, Some(task)) => (task.text("error").filter(|s|!s.is_empty()).map(|e| t.download_error(e)).unwrap_or_else(||queue_status(&t,"failed")), "error"),
        (Some(status), _, _) if status.flag("checking") == Some(true) => (t.t("ui.checking_ec963ff"), "neutral"),
        (Some(status), _, _) if status.flag("available") == Some(true) => {
            let installed = game.as_ref().and_then(|game| game.installed_version.clone()).unwrap_or_else(|| t.t("game.installed_version"));
            (format!("{} {installed} → {}", t.t("ui.update_available_0ed88ac"), status.string("latestVersion")), "ready")
        }
        _ => (String::new(), "neutral"),
    };
    ui.set_detail_update_meter(meter);
    ui.set_detail_update_status(update_text.into());
    ui.set_detail_update_tone(update_tone.into());
    ui.set_detail_metadata_loading(detail.metadata_loading);

    // Readiness + Play availability: only a fully installed game may launch.
    let (readiness, tone) = match &game {
        Some(game) => {
            let label = match game.install_state.as_str() {
                "ready" => t.t("ui.installed_f8b32f4"),
                "staged" => t.t("native.installed_launch_unavailable_924ef27e33"),
                "incomplete" => t.t("ui.incomplete_75f33cd"),
                "imported" => t.t("ui.imported_321f179"),
                _ => t.t("ui.not_installed_d177cdc"),
            };
            (label, if game.ready() { "ok" } else { "neutral" })
        }
        None => (t.t("ui.not_installed_d177cdc"), "neutral"),
    };
    ui.set_detail_readiness(readiness.into());
    ui.set_detail_readiness_tone(tone.into());
    let operation = snapshot.child("gameOperation").filter(|operation| operation.text("gameId") == Some(detail.id.as_str()));
    let (diagnostic_id, diagnostics) = ctrl.detail_launch_diagnostics().unwrap_or_default();
    ui.set_detail_launch_log_key(diagnostic_id.into());
    ui.set_detail_launch_log(diagnostics.into());
    ui.set_detail_launch_log_copy_label(t.text("Copy log").into());
    ui.set_detail_launch_log_title(t.text("Launch diagnostics").into());
    ui.set_detail_retained_log_read_label(t.text("Read retained log").into());ui.set_detail_retained_log_copy_label(t.text("Copy full redacted log").into());ui.set_detail_retained_log_folder_label(t.text("Show log folder").into());
    let launch_busy = ctrl.game_busy(&detail.id);
    let can_stop = ctrl.can_stop_game(&detail.id);
    let installed = game.is_some();
    let queued = ctrl.detail_install_queued();
    let install_pending = !installed && !queued && ctrl.install_preview_pending(&detail.product_id);
    let install_retry = !installed && !queued && ctrl.install_preview_retry(&detail.product_id);
    ui.set_detail_play_visible(installed || ctrl.detail_install_access());
    ui.set_detail_play_mode(if launch_busy { "stop" } else if installed { "play" } else { "install" }.into());
    ui.set_detail_play_label(if operation.is_some_and(|op|op.text("status")==Some("finalizing")){t.text("Finishing saves...")}else if launch_busy { t.t("ui.stop_cae7d57") } else if installed { t.t("ui.play_436e610") }
        else if queued { t.t("ui.in_install_queue_7c818f2") } else if install_pending { t.t("ui.preparing_5d1fa38") }
        else if install_retry { t.t("social.try_again_d8b839") } else if ctrl.detail_checks_package() { t.text("Check packages") }
        else if ctrl.detail_bundle_install() { t.t("ui.verify_and_install_27d773b") }
        else if ctrl.detail_subscription_base().is_some() { t.t("native.install_base_game_0d86450a4f") }
        else { t.t("ui.install_569ca49") }.into());
    let staged = game.as_ref().is_some_and(|game| game.install_state == "staged");
    ui.set_detail_play_enabled(!staged && (can_stop || ctrl.can_launch_detail() || ctrl.can_install_detail()));
    ui.set_detail_play_busy((launch_busy && !can_stop)||install_pending);
    let update = if installed && !launch_busy {ctrl.game_update_button(&detail.id)} else {None};
    ui.set_detail_update_enabled(update.as_ref().is_some_and(|item|item.enabled));
    ui.set_detail_update_label(update.map(|item|if item.action=="apply-game-update"&&item.label==t.t("ui.update_game_60a47ea"){t.t("native.update_c1c1009d3f")}else{item.label}).unwrap_or_default().into());
    ui.set_detail_manage_visible(ctrl.detail_has_manage_menu());
    ui.set_detail_activity_available(ctrl.implemented("game-activity"));
    let (operation_title, operation_phase, operation_tone) = operation
        .map(|op| detail_operation(&t, op))
        .unwrap_or_else(|| (String::new(), String::new(), "neutral"));
    ui.set_detail_operation_title(operation_title.into());
    ui.set_detail_operation_phase(operation_phase.into());
    ui.set_detail_operation_tone(operation_tone.into());
    ui.set_detail_store_enabled(ctrl.detail_has_store_page() && !ctrl.detail_store_page_in_menu());

    // Activity: minutes played and the source's note per status.
    let activity = detail.activity.clone().unwrap_or(Json::Null);
    let minutes = activity.number("minutesPlayed");
    let value = match minutes {
        None if detail.activity_loading && detail.activity.is_none() => t.t("ui.loading_ba3bbbe"),
        Some(minutes) if minutes < 1.0 => t.t("time.under_minute"),
        Some(minutes) => {
            let hours = (minutes / 60.0).floor() as i64;
            let rest = (minutes % 60.0).floor() as i64;
            if hours > 0 && rest > 0 {
                t.t_values("time.hours_minutes", &[("hours", &hours.to_string()), ("minutes", &rest.to_string())])
            } else if hours > 0 {
                t.t_values("time.hours", &[("count", &hours.to_string())])
            } else {
                t.t_values("time.minutes", &[("count", &rest.to_string())])
            }
        }
        None => t.t("ui.unavailable_ca18449"),
    };
    let xbox_date=activity.text("lastPlayed");
    let local_date=game.as_ref().and_then(|game|game.last_played.as_deref()).filter(|date|chrono::DateTime::parse_from_rfc3339(date).is_ok());
    let local_is_newer=local_date.is_some_and(|date| {
        xbox_date.and_then(|date|chrono::DateTime::parse_from_rfc3339(date).ok())
            .is_none_or(|xbox|chrono::DateTime::parse_from_rfc3339(date).is_ok_and(|local|local>xbox))
    });
    let last_played=(if local_is_newer {local_date}else{xbox_date})
        .and_then(|date|crate::domain::json::format_detail_datetime(date,t.code())).unwrap_or_else(||
            t.t(if detail.activity_loading && detail.activity.is_none() {"ui.loading_ba3bbbe"}else{"ui.unavailable_ca18449"}));
    let note = match activity.text("status") {
        _ if activity.bool_or("cached",false) => t.t("native.last_verified_xbox_activity_066d091a8c"),
        _ if detail.activity_loading && detail.activity.is_none() => String::new(),
        Some("signed-out") => t.t("ui.sign_in_to_view_xbox_activity_8f133b5"),
        Some("unsupported") => t.text("Xbox activity is unavailable for this Store product."),
        Some("error") => t.t("ui.xbox_activity_could_not_be_loaded_try_refreshing_4198490"),
        Some("available" | "unavailable") if activity.bool_or("partial", false) => t.t("ui.some_xbox_activity_could_not_be_retrieved_2983ce6"),
        Some("unavailable") => t.t("ui.xbox_has_no_activity_available_for_this_game_1316723"),
        _ => String::new(),
    };
    ui.set_detail_activity_label(t.t("native.time_played_3e320e2ffc").into());
    ui.set_detail_activity_value(value.into());
    ui.set_detail_last_played_label(if local_is_newer {t.t("native.last_played_on_this_device_ffbd601bd9")}else{t.t("ui.last_played_63abe4e")}.into());
    ui.set_detail_last_played_value(last_played.into());
    ui.set_detail_activity_note(note.into());
    ui.set_detail_activity_loading(detail.activity_loading);

    // Facts (publisher, release date, categories, metadata source).
    let mut facts = Vec::new();
    let mut fact = |label: String, value: String| {
        if !value.is_empty() {
            facts.push(crate::generated::FactRow { label: label.into(), value: value.into() });
        }
    };
    let unavailable = t.t("ui.unavailable_ca18449");
    fact(t.t("ui.publisher_2137854"), if publisher.is_empty() { unavailable.clone() } else { publisher.clone() });
    let release = metadata.text("releaseDate")
        .and_then(game_release_date)
        .map(|date| t.release_date(date))
        .unwrap_or_else(|| unavailable.clone());
    fact(t.t("ui.release_date_bd84924"), release);
    let categories: Vec<&str> = metadata.items("categories").iter().filter_map(Json::as_str).collect();
    fact(t.t("ui.categories_b8b1d89"), if categories.is_empty() { unavailable } else { categories.join(" · ") });
    if detail.metadata.is_some() { fact(t.t("ui.metadata_source_7be21e8"), t.t("ui.microsoft_store")); }
    if let Some(hint) = vc {
        let value = match hint.text("vcStatus") {
            Some("ready") => format!("{} {}", t.text("Ready"), hint.text("vcVersion").unwrap_or("")).trim_end().to_owned(),
            Some("needs-runtime") if hint.flag("vcAutoInstall") == Some(true) => t.t("native.installed_as_needed_on_play_ef0f473ed8"),
            Some("needs-runtime") if hint.flag("vcBlocksPlay") == Some(true) => t.text("Required before Play"),
            Some("needs-runtime") => t.text("Optional update available"),
            Some("not-required") => t.text("Not required"),
            _ => String::new(),
        };
        fact(t.t("ui.microsoft_vc_runtime"), value);
        let elytra = match hint.text("elytraStatus") {
            Some("installed") => t.t("native.installed_in_the_proton_prefix_8a5ccd0b82"),
            Some("install-on-play") => t.t("native.installed_as_needed_on_play_ef0f473ed8"),
            Some("runtime-required") => t.t("native.requires_a_managed_proton_runtime_bcafe0fd2f"),
            Some("unavailable") => t.t("native.installation_could_not_be_verified_0433f511f7"),
            _ => String::new(),
        };
        fact("Elytra".into(), elytra);
    }
    ui.set_detail_facts(model(facts));

    // Like Electron's Installation details, only displayed for a saved game.
    let technical = game.as_ref().map(|game| {
        let missing = t.t("ui.not_found_e3ebaa1");
        let version = game.installed_version.as_deref().map(str::trim).filter(|v| !v.is_empty());
        version.into_iter().map(|v| ("game.installed_version", Some(v))).chain([
            ("ui.store_id_4a3eac6", game.store_id.as_deref()),
            ("ui.executable_72cd8a6", game.executable.as_deref()),
            ("ui.location_15b6197", Some(game.path.as_str())),
        ]).map(|(label, value)| crate::generated::FactRow {
            label: t.t(label).into(), value: value.filter(|value| !value.is_empty()).unwrap_or(&missing).into(),
        }).collect()
    }).unwrap_or_default();
    ui.set_detail_installation_title(t.t("ui.installation_details_7ee3b59").into());
    ui.set_detail_installation_key(game.as_ref().map(|game| game.id.as_str()).unwrap_or_default().into());
    ui.set_detail_installation_facts(model(technical));

    // Gallery from the applied metadata screenshots.
    let images = ctrl.detail_gallery();
    let mut thumbs = Vec::new();
    for (index, url) in images.iter().take(screenshot_count).enumerate() {
        let image = ctrl.images().request_gallery(url, false);
        thumbs.push(crate::generated::GalleryThumb { index: index as i32, art: image.clone().unwrap_or_default(), loaded: image.is_some(), focus_id: 7300 + index as i32 });
    }
    ui.set_detail_gallery_count(images.len() as i32);
    ui.set_detail_gallery(sync_model(ui.get_detail_gallery(), thumbs));
    match ctrl.gallery {
        Some(index) if index < images.len() => {
            let image = ctrl.images().request_gallery(&images[index], true)
                .or_else(|| ctrl.images().request_gallery(&images[index], false));
            ui.set_gallery_open(true);
            ui.set_gallery_title(title.clone().into());
            ui.set_gallery_index(index as i32);
            ui.set_gallery_count(images.len() as i32);
            ui.set_gallery_current(image.clone().unwrap_or_default());
            ui.set_gallery_current_loaded(image.is_some());
            ui.set_gallery_source_label(t.t("ui.microsoft_store_d4479a8").into());
            ui.set_gallery_close_label(t.t("ui.close_7d9eb7a").into());
            ui.set_gallery_previous_label(t.t("ui.previous_a57b08a").into());
            ui.set_gallery_next_label(t.t("ui.next_1ff57a2").into());
        }
        _ => {
            ui.set_gallery_open(false);
            if ctrl.gallery.is_some() {
                ctrl.gallery = None;
            }
        }
    }
    ui.set_detail_index(ctrl.gallery.unwrap_or(0) as i32);

    // Unsupported is not the same as a successful Xbox response with no items.
    let achievements = detail.achievements.as_ref().unwrap_or(&Json::Null);
    ui.set_detail_achievements_title(t.t("ui.achievements_74cf2bc").into());
    let supported = ctrl.implemented("game-achievements");
    let status = achievements.text("status");
    let partial = achievements.bool_or("partial", false);
    let cached = achievements.bool_or("cached", false);
    let refresh_failed = achievements.bool_or("refreshFailed", false);
    let mut items = if supported && status == Some("available") { achievements.items("items").iter().collect::<Vec<_>>() } else { Vec::new() };
    items.sort_by(|a, b| {
        (b.text("state") == Some("unlocked")).cmp(&(a.text("state") == Some("unlocked")))
            .then_with(|| b.text("unlockedAt").cmp(&a.text("unlockedAt")))
            .then_with(|| a.text("name").cmp(&b.text("name")))
    });
    let unlocked = items.iter().filter(|item| item.text("state") == Some("unlocked")).count();
    let mut summary = String::new();
    if !items.is_empty() {
        summary = t.t_values(if partial { "ui.unlocked_in_loaded_7f6b13b" } else { "ui.unlocked_39d0a88" },
            &[("earned", &unlocked.to_string()), ("total", &items.len().to_string())]);
        if items.iter().all(|item| item.number("gamerscore").is_some()) {
            let total: f64 = items.iter().filter_map(|item| item.number("gamerscore")).sum();
            let earned: f64 = items.iter().filter(|item| item.text("state") == Some("unlocked")).filter_map(|item| item.number("gamerscore")).sum();
            summary.push_str(&format!(" · {earned:.0} / {total:.0} G"));
        }
        if cached {
            summary.push_str(" · ");
            summary.push_str(&t.t("native.last_verified_de1eec4178"));
        }
    }
    ui.set_detail_achievements_summary(summary.into());
    let auth = AuthVm::from_json(&snapshot);
    let note = if !supported {
        t.text("Xbox achievements are unavailable in this build.")
    } else if detail.achievements_loading && status.is_none() {
        t.t("ui.loading_xbox_achievements_cb468cf")
    } else if refresh_failed {
        t.t("native.xbox_could_not_be_refreshed_showing_the_la_0a602f27d8")
    } else if cached {
        if items.is_empty() {
            t.t("native.last_verified_xbox_achievements_25e251133c")
        } else { String::new() }
    } else if !items.is_empty() {
        if partial { t.t("ui.incomplete_list_counts_and_gamerscore_describe_l_87878b8") } else { String::new() }
    } else {
        match status {
            Some("signed-out") => t.t("ui.sign_in_to_view_your_xbox_achievements_970a464"),
            Some("unsupported") => t.text("Xbox achievements are unavailable for this Store product."),
            Some("retrying") => t.t("native.xbox_has_not_answered_yet_retrying_5f8266dd48"),
            Some("error") => t.t("ui.xbox_achievements_could_not_be_loaded_try_refres_4abc110"),
            Some("available" | "unavailable") if partial => t.t("ui.the_achievement_list_is_incomplete_try_refreshin_876bc80"),
            Some("available" | "unavailable") => t.t("ui.no_xbox_achievements_are_available_for_this_game_9615682"),
            None if auth.stored == Some(false) => t.t("ui.sign_in_to_view_your_xbox_achievements_970a464"),
            _ => t.t("ui.unavailable_ca18449"),
        }
    };
    ui.set_detail_achievements_empty(note.into());
    ui.set_detail_achievements_refresh_visible(supported);
    ui.set_detail_achievements_loading(detail.achievements_loading);
    ui.set_detail_achievements_view_all(if items.is_empty() { String::new() }
        else { t.t("native.view_all_30a64216ea") }.into());
    let mut row = |item: &Json, index: usize, hidden: bool, load_art: bool| {
        let icon = if hidden || !load_art { None } else { ctrl.peek_art(item.text("iconUrl")) };
        crate::generated::AchievementRow {
            key: item.text("id").unwrap_or("").into(),
            name: if hidden { t.t("ui.secret_achievement_92cc1bc") } else { item.string("name") }.into(),
            description: if hidden { t.t("ui.reveal_the_details_only_if_you_want_to_see_spoil_bed0858") } else { item.string("description") }.into(),
            points: item.number("gamerscore").map(|score| format!("{} G", score as i64)).unwrap_or_default().into(),
            state: match item.text("state") {
                Some("unlocked") => item.text("unlockedAt").and_then(|at|crate::domain::json::format_detail_datetime(at,t.code()))
                    .map(|at| format!("{} · {at}", t.t("ui.unlocked_531c7b2"))).unwrap_or_else(|| t.t("ui.unlocked_531c7b2")),
                Some("in-progress") => t.t("ui.in_progress_c1f88e9"),
                Some("locked") if item.bool_or("revoked", false) => t.t("ui.revoked_f6f738d"),
                _ => t.t("ui.locked_a424e33"),
            }.into(),
            icon: icon.clone().unwrap_or_default(), icon_loaded: icon.is_some(),
            progress: item.number("progress").unwrap_or(0.0).clamp(0.0, 100.0) as f32,
            show_progress: !hidden && item.text("state") == Some("in-progress") && item.number("progress").is_some(),
            secret: hidden,
            focus_id: 7700 + index as i32,
        }
    };
    let secret = |item: &Json| item.bool_or("secret", false) && item.text("state") != Some("unlocked");
    ui.set_detail_achievements(model(items.iter().filter(|item| !item.bool_or("secret", false))
        .take(achievement_count).enumerate().map(|(index, item)| row(item, index, false, true)).collect()));
    if detail.achievements_open {
        let rows = items.iter().filter(|item| match detail.achievements_filter.as_str() {
            "unlocked" => item.text("state") == Some("unlocked"),
            "locked" => item.text("state") != Some("unlocked"),
            _ => true,
        }).enumerate().map(|(index, item)| {
            let revealed = detail.achievements_revealed.iter().any(|id| Some(id.as_str()) == item.text("id"));
            row(item, index, secret(item) && !revealed, index < 24 || revealed)
        }).collect::<Vec<_>>();
        ui.set_achievements_dialog_filter(detail.achievements_filter.into());
        ui.set_achievements_dialog_all(t.t("ui.all_achievements_e2adb0c").into());
        ui.set_achievements_dialog_unlocked(t.t("ui.unlocked_531c7b2").into());
        ui.set_achievements_dialog_locked(t.t("ui.locked_a424e33").into());
        ui.set_achievements_dialog_close(t.t("ui.close_7d9eb7a").into());
        ui.set_achievements_dialog_reveal(t.t("ui.reveal_details_e929755").into());
        let dialog_note = if refresh_failed {
            t.t("native.xbox_could_not_be_refreshed_showing_the_la_0a602f27d8")
        } else if cached {
            t.t("native.last_verified_xbox_achievements_25e251133c")
        } else if partial {
            t.t("ui.only_part_of_the_achievement_list_is_available_c_676ba89")
        } else { String::new() };
        ui.set_achievements_dialog_note(dialog_note.into());
        ui.set_achievements_dialog_empty(t.t("ui.no_achievements_match_this_filter_311c982").into());
        ui.set_achievements_dialog_items(sync_control_rows(ui.get_achievements_dialog_items(),rows,|a,b|
            a.key == b.key && a.secret == b.secret));
    } else {
        ui.set_achievements_dialog_items(model(Vec::new()));
    }


}

fn detail_operation(t: &crate::i18n::Lang, op: &Json) -> (String, String, &'static str) {
    let prerequisite = matches!(op.text("kind"), Some("vc-runtime" | "prerequisite"));
    let status = op.text("status");
    let phase = op.text("phase").map(|phase| t.text(phase)).unwrap_or_default();
    let title = match status {
        Some("failed") if prerequisite => t.t("ui.prerequisite_failed_6280cb4"),
        Some("failed") => t.t("ui.launch_failed_1755d50"),
        Some("complete") if prerequisite => t.t("ui.prerequisite_ready_69e19bb"),
        Some("complete") => t.t("ui.game_exited_f7bab8a"),
        Some("preparing" | "running" | "stopping" | "finalizing") if prerequisite => t.t("ui.installing_prerequisite_5a71466"),
        // Stop already conveys activity. Keep real prerequisite progress, not
        // the routine SteamRT check. Never filter terminal errors by message.
        Some("preparing") if op.text("phase") != Some(crate::steamrt::PHASE) => {
            return (phase, String::new(), "neutral");
        }
        // An unconfirmed exit retains running status so Stop remains available.
        Some("running") if !matches!(op.text("phase"), None | Some("" | "Game session is active." | "Running with offline license checks.")) => {
            let recovery = matches!(op.text("phase"), Some(crate::steamrt::WAIT_FAILED | crate::steamrt::LOST));
            return (phase, String::new(), if recovery { "error" } else { "neutral" });
        }
        Some("preparing" | "running") => return (String::new(), String::new(), "neutral"),
        Some("stopping") => t.text("Stopping game…"),
        Some("finalizing") => t.text("Finishing saves..."),
        _ => return (String::new(), String::new(), "neutral"),
    };
    (title, phase, if status == Some("failed") { "error" } else { "neutral" })
}

#[test]
fn detail_operation_omits_routine_activity_but_keeps_progress_and_errors() {
    let t = crate::i18n::Lang::new("en");
    for (status, phase) in [("preparing", ""), ("preparing", crate::steamrt::PHASE), ("running", "Game session is active."), ("running", "Running with offline license checks.")] {
        let op = Json::from_value(&serde_json::json!({"kind":"launch","status":status,"phase":phase}));
        assert_eq!(detail_operation(&t, &op), (String::new(), String::new(), "neutral"));
    }
    for phase in [crate::steamrt::WAIT_FAILED, crate::steamrt::LOST] {
        let op = Json::from_value(&serde_json::json!({"kind":"launch","status":"running","phase":phase}));
        assert_eq!(detail_operation(&t, &op), (phase.to_owned(), String::new(), "error"));
    }
    let progress = "Downloading Microsoft VC++: 4 MiB";
    let op = Json::from_value(&serde_json::json!({"kind":"launch","status":"preparing","phase":progress}));
    assert_eq!(detail_operation(&t, &op).0, progress);
    let op = Json::from_value(&serde_json::json!({"kind":"vc-runtime","status":"preparing","phase":progress}));
    assert_eq!(detail_operation(&t, &op).1, progress);
    for (status, label) in [("stopping", "Stopping game…"), ("finalizing", "Finishing saves..."), ("failed", "Launch failed")] {
        let op = Json::from_value(&serde_json::json!({"kind":"launch","status":status,"phase":"Game session is active."}));
        let (title, phase, tone) = detail_operation(&t, &op);
        assert_eq!(title, label);
        assert_eq!(phase, "Game session is active.");
        assert_eq!(tone == "error", status == "failed");
    }
}

fn localized_eta(t: &crate::i18n::Lang, value: &str) -> String {
    let mut parts=value.strip_prefix('~').unwrap_or_default().split_whitespace();
    let Some(first)=parts.next() else {return value.into();};
    let count=first.trim_end_matches(|c:char|c.is_ascii_alphabetic());
    let second=parts.next().unwrap_or_default().trim_end_matches(|c:char|c.is_ascii_alphabetic());
    match first.strip_prefix(count) {
        Some("s")=>t.t_values("time.seconds_left",&[("count",count)]),
        Some("m")=>t.t_values("time.minutes_left",&[("count",count)]),
        Some("h")=>t.t_values("time.hours_left",&[("first",count),("second",second)]),
        Some("d")=>t.t_values("time.days_left",&[("first",count),("second",second)]),
        _=>value.into(),
    }
}

// Downloads / Install Queue (ui-inventory S-07 and Appendix B).
fn paint_queue(ctrl: &mut Controller, ui: &App) {
    let t = ctrl.lang().clone();
    let snapshot = ctrl.snapshot().clone();
    let tasks = snapshot::ordered_downloads(&snapshot);
    ui.set_queue_page_title(t.t("ui.install_queue_128d2c9").into());
    ui.set_queue_clear_finished(t.t(if ctrl.queue_updates {"downloads.clear_completed_updates"} else {"ui.clear_finished_2a16b4f"}).into());
    let history = if ctrl.queue_updates {ctrl.update_history(None)} else {Default::default()};
    let finished = if ctrl.queue_updates {!history.is_empty()} else {tasks.iter().any(|task| task.kind.as_deref()!=Some("update") && task.terminal())};
    ui.set_queue_updates(ctrl.queue_updates);
    ui.set_queue_downloads_label(t.t("ui.downloads_d5fdc1a").into());
    ui.set_queue_updates_label(t.t("native.updates_22e2bada8f").into());
    let cleanup_busy = ctrl.queue_cleanup_pending() || !ctrl.companion_note.is_empty()
        || snapshot.flag(crate::core_game_content::INSTALL_ACTIVE) == Some(true)
        || tasks.iter().any(|task| task.cancelling);
    ui.set_queue_show_clear(ctrl.implemented("clear-finished-downloads"));
    ui.set_queue_clear_enabled(finished && !cleanup_busy && tasks.iter().filter(|task| (task.kind.as_deref()==Some("update"))==ctrl.queue_updates).all(|task| {
        task.active() || (task.terminal() && !task.control_pending)
    }));
    ui.set_queue_empty_title(if ctrl.queue_updates{t.t("native.no_game_updates_8428b0a11b")}else{t.t("ui.nothing_in_the_queue_ef2b1ef")}.into());
    ui.set_queue_empty_detail(if ctrl.queue_updates{t.t("native.available_updates_appear_here_a2a78eaf3d")}else{t.t("ui.installations_started_from_store_will_appear_her_a8638da")}.into());
    ui.set_queue_progress_note(if !ctrl.implemented("start-install") {
        t.text("Starting new downloads is not available in this build.")
    } else if ctrl.game_delays_installs() && tasks.iter().any(|task|task.status=="queued") {
        t.t("native.downloads_that_overlap_the_running_game_wa_bc222c6726")
    } else if snapshot.flag("downloadProgressSupported") == Some(false) {
        t.t("ui.update_the_nexus_backend_in_settings_for_numeric_0385fd0")
    } else { String::new() }.into());
    let mut rows = Vec::new();
    let local = ctrl.local_games();
    let games = local.games.as_slice();
    let updates = if ctrl.queue_updates {
        games.iter().filter_map(|game| {
            let version=snapshot.child("gameUpdates")?.child(&game.id)?;
            if version.flag("available")!=Some(true)||version.text("error").is_some_and(|e|!e.is_empty())||version.flag("error")==Some(true){return None;}
            if ctrl.update_pending(&game.id) || ctrl.active_update(&game.id).is_some() {return None;}
            let last=version.text("latestVersion").filter(|text|!text.is_empty())?;
            let version=game.installed_version.as_deref().map_or_else(||last.to_owned(),|old|format!("{old} → {last}"));
            Some((game,version))
        }).take(256).collect::<Vec<_>>().into_iter().enumerate().map(|(i,(game,version))|{
            let action=ctrl.game_update_button(&game.id);
            let url=game.art(false).or_else(||game.store_id.as_deref().and_then(|id|ctrl.cached_product_art(id,false))).map(str::to_owned);
            let cover=ctrl.queue_visible.contains(&format!("u:{}",game.id)).then(||ctrl.peek_art(url.as_deref())).flatten();
            crate::generated::GameUpdateRow {
            id:game.id.clone().into(), title:game.title.clone().into(),version:version.into(),
            label:action.as_ref().filter(|item|item.action=="preview-update").map(|item|item.label.clone()).unwrap_or_else(||t.t("native.update_c1c1009d3f")).into(),
            enabled:action.is_some_and(|item|item.enabled), focus_id:22000+i as i32,
            cover_loaded:cover.is_some(), cover:cover.unwrap_or_default(),
        }}).collect::<Vec<_>>()
    }else{Vec::new()};
    let old = ui.get_queue_update_rows();
    let updated = sync_control_rows(old.clone(),updates,|a,b| a.id==b.id && a.focus_id==b.focus_id);
    if !std::ptr::eq(old.as_any(),updated.as_any()) {ctrl.queue_visible.retain(|key|!key.starts_with("u:"));}
    ui.set_queue_update_rows(updated);
    // Admission has no Core task id yet. Render a non-actionable placeholder,
    // superseded by the first real row even when its RPC reply is still pending.
    if ctrl.queue_updates {
        for game in games.iter().filter(|g| ctrl.update_pending(&g.id) && ctrl.active_update(&g.id).is_none()) {
            rows.push(crate::generated::DownloadRow {
                id: format!("admission:{}",game.id).into(), state: "admission".into(),
                heading: t.t_values("ui.update_dfb8b4a", &[("game", &game.title)]).into(),
                state_label: t.t("ui.preparing_5d1fa38").into(), indeterminate: true,
                detail: game.store_id.clone().unwrap_or_default().into(),
                ..Default::default()
            });
        }
    }
    let mut featured_index = None;
    for (index, task) in tasks.iter().enumerate() {
        if (task.kind.as_deref()==Some("update")) != ctrl.queue_updates {continue;}
        if history.get(&task.id).is_some_and(|stamp| ctrl.hiding_update(&task.id, stamp)) { continue; }
        let running = task.running();
        let preparing = ctrl.queue_updates && task.status == "queued" && task.phase == "initializing";
        let featured = (running || preparing) && featured_index.is_none();
        if featured { featured_index = Some(rows.len()); }
        let recovering = task.recovered && ctrl.checkpoint_resume_pending(&task.id);
        let paused = task.status == "paused";
        let queued = task.status == "queued";
        let failed = task.status == "failed";
        let active = task.active();
        let cover = if featured || ctrl.queue_visible.contains(&format!("d:{}",task.id)) {
            featured.then(||queue_banner(ctrl,task,games)).flatten().or_else(||queue_cover(ctrl,task,games))
        } else { None };
        let complete = task.status == "complete";
        let progress = if complete { Some(100.0) } else { task.progress };
        let detail = if task.destination.is_empty() {task.product_id.clone()}else{format!("{} · {}", task.product_id, task.destination)};
        let mut phase = if let Some(error)=&task.error {
            t.download_error(error)
        } else if paused && !task.recovered {
            queue_status(&t, &task.status)
        } else { match task.phase.as_str() {
            "Preparing installation…"=>format!("{}…", t.t("native.preparing_installation_4e05732bf9")),
            "failed"=>queue_status(&t, "failed"),
            "downloading" if task.status == "cancelled" => queue_status(&t, &task.status),
            "addon-waiting"=>t.t("native.waiting_to_install_6e22aa4f4b"),
            "addon-preparing"=>t.t("native.preparing_add_on_installation_77b8fbcaaa"),
            "addon-not-started"=>t.t("native.add_on_not_started_select_resume_to_instal_2fd3866d88"),
            "initializing"=>t.t("native.preparing_download_4aed751022"),
            "metadata"=>t.t("native.reading_package_metadata_180907991a"),
            "downloading" if ctrl.queue_updates => t.t("updates.in_progress"),
            "downloading" if task.msixvc2 => t.t("native.downloading_game_files_b97afc0fe0"),
            "downloading" if task.reused_bytes.is_some()=>t.t("native.updating_files_from_local_data_and_downloa_fd4da9b671"),
            "downloading" if task.kind.as_deref()==Some("content")=>t.t("native.downloading_and_extracting_add_on_files_52063a2fbe"),
            "downloading"=>t.t("native.downloading_and_extracting_game_files_a6522af083"),
            "finalizing"|"complete" if !complete=>t.t("native.finalizing_installation_92b09d4f30"),
            _=>t.text(&task.phase),
        }};
        if recovering { phase = t.text("Checking saved download…"); }
        if complete {
            phase = if ctrl.queue_updates {
                t.t("native.game_update_complete_9d261f8")
            } else if task.msixvc2 {
                t.t("native.installed_launch_unavailable_924ef27e33")
            } else {
                t.t("message.installation_complete_2cee7aa")
            };
        }
        else if phase.is_empty() { phase = queue_status(&t, &task.status); }
        if let Some(total) = task.total_bytes.or_else(|| complete.then_some(task.downloaded_bytes).flatten()).filter(|total| *total > 0.0) {
            phase.push_str(&format!(" · {} / {}", snapshot::size_text(task.downloaded_bytes.unwrap_or(0.0)), snapshot::size_text(total)));
        }
        let breakdown=if ctrl.queue_updates { None } else { match (task.reused_bytes,task.network_bytes) {
            (Some(reused),Some(network))=>Some(t.t_values("downloads.reused_and_network",&[("reused",&snapshot::size_text(reused)),("network",&snapshot::size_text(network))])),
            (Some(reused),None)=>Some(format!("{} {}",snapshot::size_text(reused),t.t("native.reused_locally_5e1a45a0f7"))),
            (None,Some(network))=>Some(format!("{} {}",snapshot::size_text(network),t.t("native.downloaded_b7a8a844a6"))),
            (None,None)=>None,
        }};
        // Retain terminal byte counts, but not the last live speed or ETA.
        if running && !task.cancelling && !task.control_pending && !matches!(task.phase.as_str(), "finalizing" | "complete") {
            let measured=task.bytes_per_second;
            let display=measured.map(|n|if n<1024.0 {format!("{n:.0} B/s")} else if n<1024.0*1024.0 {format!("{:.2} KiB/s",n/1024.0)}else{format!("{:.2} MiB/s",n/1048576.0)}).or_else(||task.transfer_rate.clone());
            if let Some(rate)=display {
                phase.push_str(&format!(" · {rate}"));
            }
            let eta = if let Some(rate) = task.eta_bytes_per_second {
                snapshot::estimate_time_remaining_bytes(rate, task.downloaded_bytes, task.total_bytes)
            } else if measured.is_none() {
                snapshot::estimate_time_remaining(task.transfer_rate.as_deref(), task.downloaded_bytes, task.total_bytes)
            } else {
                None
            };
            if let Some(eta) = eta {
                phase.push_str(&format!(" · {}", localized_eta(&t, &eta)));
            }
        }
        // Rate and ETA refer to reconstructed bytes above, not network bytes.
        if let Some(breakdown)=breakdown{phase.push_str(&format!(" · {breakdown}"));}
        let expanded = ctrl.expanded_download.as_deref() == Some(task.id.as_str());
        let mut log = Vec::new();
        if expanded {
            if task.terminal() {
                if let Some(signal) = &task.exit_signal {
                    log.push(format!("{}: {signal}", t.text("Process signal")));
                } else if let Some(code) = task.exit_code {
                    log.push(if code < 0 { t.text("No process exit status was recorded.") }
                        else { format!("{}: {code}", t.text("Process exit code")) });
                }
            }
            log.extend(task.log.iter().cloned());
            if log.is_empty() { log.push(t.t("ui.xodus_has_not_emitted_text_output_yet_31c3664")); }
        }
        let row = crate::generated::DownloadRow {
            featured,
            state_label: (if preparing { t.t("ui.preparing_5d1fa38") }
                else if task.recovered { queue_status(&t, "interrupted") }
                else if running { preview_state(&t, task) }
                else { queue_status(&t, &task.status) }).into(),
            id: task.id.clone().into(),
            heading: (if task.kind.as_deref() == Some("update") { t.t_values("ui.update_dfb8b4a", &[("game", &task.title)]) } else { task.title.clone() }).into(),
            detail: detail.into(),
            percent: (if task.recovered { queue_status(&t, "interrupted") } else {
                match progress {
                    Some(value) => format!("{}%", if complete {100}else{value.round().clamp(0.,99.) as i64}),
                    None if running => t.t("ui.active_9234069"),
                    None => queue_status(&t, &task.status),
                }
            }).into(),
            progress: progress.unwrap_or(0.0) as f32,
            indeterminate: progress.is_none() && (running || preparing),
            state: (if task.recovered { "recovered" } else { task.status.as_str() }).into(),
            status: phase.clone().into(),
            cover: cover.clone().unwrap_or_default(),
            cover_loaded: cover.is_some(),
            log: log.join("\n").into(),
            log_label: if expanded { t.text("Hide log") } else { t.t("ui.show_log_34b6683") }.into(),
            expanded,
            error: if failed { phase.into() } else { Default::default() },
            show_pause: active && !queued && (!task.recovered || task.can_resume_recovered || recovering)
                && ctrl.implemented(if paused { "resume-download" } else { "pause-download" }),
            pause_enabled: task.control_method().is_some() && !ctrl.queue_control_pending(task.recovered),
            pause_busy: task.control_pending || recovering,
            paused,
            pause_label: t.t(if paused { "ui.resume_download_808463a" } else if task.can_pause { "ui.pause_download_13bbded" }
                else { "ui.pause_is_available_while_downloading_game_files_04c9c46" }).into(),
            show_cancel: (task.can_cancel || ctrl.can_review_download_delete(&task)) && ctrl.implemented("cancel-download"),
            cancel_busy: task.cancelling || recovering,
            show_retry: match task.kind.as_deref() {
                Some("update") => ctrl.implemented("check-game-updates") && ctrl.queue_update_game(&task.id).is_some(),
                Some("content") => ctrl.implemented("game-content") && ctrl.queue_content_target(&task.id).is_some(),
                _ => ctrl.implemented("install-plan") && ctrl.implemented("start-install") && ctrl.retry_queue_product(&task.id).is_some(),
            },
            retry_enabled: match task.kind.as_deref() {
                Some("update") => ctrl.can_recheck_queue_update(&task.id),
                Some("content") => ctrl.can_review_queue_content(&task.id),
                _ => ctrl.can_retry_queue_install(&task.id),
            },
            retry_label: match task.kind.as_deref() {
                Some("update") => t.text("Check update again"),
                Some("content") => t.text("Check add-on again"),
                _ if ctrl.install_preview_pending(&task.id) => t.t("ui.preparing_5d1fa38"),
                _ if ctrl.install_preview_retry(&task.id) => t.t("social.try_again_d8b839"),
                _ => t.t("ui.retry_installation_c427806"),
            }.into(),
            show_remove: task.terminal() && ctrl.implemented("remove-download") && (!ctrl.queue_updates || history.contains_key(&task.id)
                || snapshot.items("downloads").iter().any(|row|row.text("id")==Some(&task.id) && row.flag("preTransferHistory")==Some(true))),
            busy: cleanup_busy || task.control_pending,
            pause_id: 5100 + index as i32,
            cancel_id: 5200 + index as i32,
            retry_id: 5300 + index as i32,
            log_id: 5400 + index as i32,
            show_folder: ctrl.implemented(crate::domain::wire::DOWNLOAD_FOLDER),
            folder_enabled: ctrl.folder_available(crate::domain::wire::DOWNLOAD_FOLDER),
            folder_id: 5500 + index as i32,
            remove_id: 5600 + index as i32,
        };
        rows.push(row);
    }
    // Keep the original action IDs, and preserve the order of every other row.
    if let Some(i) = featured_index { rows[..=i].rotate_right(1); }
    else if ctrl.queue_updates {
        if let Some(first) = rows.first_mut() { first.featured = first.state == "admission" || first.state == "queued"; }
    }
    // Progress, speed and log changes must not destroy a pressed Pause button.
    // If the target or meaning changes, cancel the old press instead.
    let old = ui.get_queue_rows();
    let updated = sync_control_rows(old.clone(),rows,|a,b|
        a.id==b.id && a.pause_id==b.pause_id && a.paused==b.paused && a.state==b.state);
    if !std::ptr::eq(old.as_any(),updated.as_any()) {ctrl.queue_visible.retain(|key|!key.starts_with("d:"));}
    ui.set_queue_rows(updated);
}

fn library_display_name(id: &str, name: Option<&str>, t: &crate::i18n::Lang) -> String {
    match (id, name) {
        ("default", _) => t.t("native.built_in_library_a637a5a8c4"),
        (_, None) => t.t("native.game_library_2e3c1deb7a"),
        (_, Some(folder)) => folder.to_owned(),
    }
}

#[test]
fn library_folder_names_never_match_message_templates() {
    let pl = crate::i18n::Lang::new("pl-PL");
    assert_eq!(library_display_name("external", Some("My artwork"), &pl), "My artwork");
    assert_eq!(library_display_name("external", Some("Game library"), &pl), "Game library");
    assert_eq!(library_display_name("external", None, &pl), pl.text("Game library"));
}

/// Settings (ui-inventory S-08): every card reads the real draft/snapshot.
fn paint_settings(ctrl: &mut Controller, ui: &App) {
    let t = ctrl.lang().clone();
    let snapshot = ctrl.snapshot().clone();
    let settings = SettingsVm::from_json(&snapshot);
    let auth = AuthVm::from_json(&snapshot);
    let backend = BackendVm(&snapshot);
    let draft = ctrl.settings.clone();

    ui.set_settings_libraries_visible(ctrl.implemented("add-game-library"));
    ui.set_storage_root(if ctrl.storage.enabled {ctrl.storage.root().display().to_string()}else{String::new()}.into());
    ui.set_storage_heading(t.t("storage.data").into());
    ui.set_storage_help(t.t("storage.change").into());
    ui.set_storage_move(t.t("storage.move").into());
    ui.set_storage_restore(if crate::app_paths::storage::previous().is_some(){t.t("storage.back")}else{String::new()}.into());
    ui.set_storage_enabled(ctrl.storage_idle());
    ui.set_settings_libraries_title(t.text("Game libraries").into());
    ui.set_settings_library_add(t.text("Add library").into());
    ui.set_settings_library_default(t.text("Make default").into());
    ui.set_settings_library_default_badge(t.t("native.default_21b111cbfe").into());
    ui.set_settings_library_remove(t.text("Remove location").into());
    ui.set_settings_library_restore(t.t("native.use_built_in_library_a63043a18a").into());
    ui.set_settings_libraries_help(t.text("Choose a library for each installation. Removing a location never moves or deletes its games.").into());
    let locations = snapshot.child("gameLibraries");
    ui.set_settings_library_restore_visible(locations.is_some_and(|view|view.flag("builtinHidden")==Some(true)));
    let rows = locations.as_ref().map(|data|data.items("locations")).unwrap_or(&[]).iter().enumerate().map(|(i,row)| {
        let is_default=row.bool_or("default",false);
        let available=row.bool_or("available",false);
        let name=library_display_name(row.text("id").unwrap_or(""), row.text("name"), &t);
        let capacity=if !available {t.text("Drive or folder unavailable")}else{
            let free=package_bytes(row,"availableBytes").map(snapshot::size_text).unwrap_or_else(||t.text("Unavailable"));
            let total=package_bytes(row,"totalBytes").map(snapshot::size_text).unwrap_or_else(||t.text("Unavailable"));
            format!("{}: {free} / {total}",t.text("Free space"))
        };
        crate::generated::LibraryLocationRow {id:row.text("id").unwrap_or("").into(),name:name.into(),path:row.text("path").unwrap_or("").into(),capacity:capacity.into(),is_default,available,removable:row.bool_or("removable",false),default_focus_id:6700+i as i32*2,remove_focus_id:6701+i as i32*2}
    }).collect();
    ui.set_settings_library_locations(sync_control_rows(ui.get_settings_library_locations(),rows,|a,b|
        a.id == b.id && a.path == b.path));
    ui.set_settings_index_labels(sync_control_rows(ui.get_settings_index_labels(), vec![
        t.t("settings.index_interface").into(),
        t.t("native.launcher_22614ace1a").into(),
        t.t("settings.index_controllers").into(),
        t.t("settings.index_accounts").into(),
        t.t("settings.index_offline").into(),
        t.t("settings.index_backend").into(),
        t.t("settings.index_runtime").into(),
        t.t(if ctrl.storage.enabled {"storage.title"}else{"native.game_libraries_e3ec15545d"}).into(),
        t.t("ui.downloads_d5fdc1a").into(),
        t.t("settings.index_shaders").into(),
        t.t("native.advanced_9f088dbebd").into(),
    ], PartialEq::eq));
    ui.set_settings_title(t.t("ui.settings_74a883a").into());
    ui.set_settings_language_options(sync_control_rows(ui.get_settings_language_options(),ctrl.interface_language_options().into_iter().map(|(_,label,_)|label.into()).collect(),PartialEq::eq));
    ui.set_settings_language_enabled(ctrl.supports_setting("interfaceLanguage") && !ctrl.interface_saving());
    let scale_options=ctrl.interface_scale_options();
    let scale_value=scale_options.iter().find(|(_,_,selected)| *selected).map(|(_,label,_)|label.clone()).unwrap_or_default();
    ui.set_settings_scale_options(sync_control_rows(ui.get_settings_scale_options(),scale_options.into_iter().map(|(_,label,_)|label.into()).collect(),PartialEq::eq));
    ui.set_settings_scale_value(scale_value.into());
    ui.set_settings_scale_visible(ctrl.supports_setting(crate::core_settings::ui::SCALE));
    ui.set_settings_scale_enabled(ctrl.supports_setting(crate::core_settings::ui::SCALE) && !ctrl.interface_saving());
    ui.set_settings_scale_label(t.t("native.interface_scale_6ba5218d81").into());
    ui.set_settings_scale_note(t.t("native.scale_changes_apply_the_next_time_you_open_00d999d70b").into());
    ui.set_settings_interface_title(t.t("native.interface_settings_a49c5f67dc").into());
    ui.set_settings_interface_saving(ctrl.interface_saving());
    ui.set_settings_tray_editable(ctrl.supports_setting("closeToTray"));
    ui.set_settings_shader_enabled(ctrl.shader_cache_editable());
    ui.set_settings_language_label(t.t("settings.interface_language").into());
    ui.set_settings_system_language(t.t("settings.system_language").into());
    ui.set_settings_save_language(t.t("ui.save_1509f56").into());
    ui.set_settings_language_value(if draft.interface_language == "system" { t.t("settings.system_language") } else { crate::domain::json::language_display_name(&draft.interface_language) }.into());
    ui.set_settings_tray_label(t.t("settings.close_to_tray").into());
    let tray_available = ctrl.tray_capability == crate::platform::tray::TrayCapability::Published;
    let tray_help = if tray_available {
        t.t("settings.close_to_tray_help")
    } else {
        t.text("The system tray is unavailable in this session.")
    };
    ui.set_settings_tray_help(tray_help.into());
    ui.set_settings_tray_available(tray_available);
    ui.set_settings_tray_on(settings.close_to_tray);
    ui.set_settings_launcher_check_enabled(ctrl.can_check_component_updates());
    ui.set_settings_launcher_check_busy(ctrl.component_update_check_pending());
    ui.set_settings_update_all_visible(ctrl.component_update_ready());
    ui.set_settings_update_all_label(t.t("updates.action").into());
    ui.set_settings_launcher_steam_label(t.text("Add launcher to Steam").into());
    ui.set_settings_launcher_steam_enabled(ctrl.launcher_steam_available());
    ui.set_settings_launcher_steam_busy(ctrl.steam_shortcut_pending());
    ui.set_settings_launcher_quit_label(t.t("native.quit_nexus_0d3adc18e9").into());
    ui.set_settings_auto_steam_label(t.t("native.import_installed_games_to_steam_09d3c687de").into());
    ui.set_settings_auto_steam_help(t.t("native.automatically_imports_games_into_your_stea_07bfe35bc1").into());
    ui.set_settings_auto_steam_on(snapshot.child("settings").and_then(|s|s.flag(crate::core_settings::AUTO_STEAM))==Some(true));
    ui.set_settings_auto_steam_enabled(ctrl.supports_setting(crate::core_settings::AUTO_STEAM));
    let auto_update=crate::core_settings::AUTO_GAME_UPDATES;
    ui.set_settings_auto_update_label(t.t("native.automatically_update_games_d9586c132e").into());
    ui.set_settings_auto_update_help(t.t("native.downloads_available_updates_when_nexus_is_f658b72d8a").into());
    ui.set_settings_auto_update_on(snapshot.child("settings").and_then(|s|s.flag(auto_update))==Some(true));
    ui.set_settings_auto_update_enabled(ctrl.supports_setting(auto_update)&&ctrl.implemented("update-installed-game"));
    ui.set_settings_controller_title(t.t("native.controllers_baebf11e83").into());
    ui.set_settings_controller_help(t.t("native.defaults_for_all_games_override_them_in_ea_721ea6a0ec").into());
    let mut controller_rows: Vec<_> = [(DUAL_SENSE, 6126), (DUAL_SHOCK_4, 6127)].into_iter().map(|(key, focus_id)| crate::generated::ToggleRow {
        key: key.into(), label: ctrl.controller_label(key).into(), detail: controller_help(&t, key).into(),
        checked: ctrl.controller_default(key), enabled: ctrl.controller_default_editable(key), as_switch: true, focus_id,
    }).collect();
    let shortcut = &ctrl.guide_shortcut;
    if shortcut.gaming {
        let available = ctrl.guide_shortcut_available() && ctrl.guide_display.status == crate::native_overlay::DisplayCapability::Ready;
        let detail = if shortcut.deck_save_failed { t.text("Preference could not be saved.") }
            else if !available { t.t("guide.deck_unavailable") }
            else { format!("{} {}", t.t("guide.deck_setup"), t.t("guide.deck_runtime")) };
        controller_rows.push(crate::generated::ToggleRow {
            key: "guide-gamepad".into(), label: t.t("guide.deck_chord").into(), detail: detail.into(),
            checked: shortcut.deck_enabled(), enabled: available || shortcut.deck_enabled(), as_switch: true, focus_id: 6189,
        });
    }
    ui.set_settings_controller_defaults(sync_model(ui.get_settings_controller_defaults(), controller_rows));
    ui.set_settings_launcher_version(env!("CARGO_PKG_VERSION").into());
    ui.set_settings_release_notes_label(t.t("native.what_s_new_135e912e89").into());
    let overline = t.t("auth.store_account");
    ui.set_settings_account_overline(overline.into());
    let account_name = if auth.player.is_some() { auth.username.as_deref() }
        else { auth.gamertag.as_deref().or(auth.username.as_deref()) };
    ui.set_settings_account_title(account_name.map(str::to_owned).unwrap_or_else(|| {
        if auth.stored == Some(false) { t.t("ui.not_signed_in_491fc91") } else { t.t("ui.account_status_unavailable_3b97a47") }
    }).into());
    let player_name = auth.player.as_deref().map(|player| match auth.gamertag.as_deref().filter(|tag| *tag != player) {
        Some(tag) => format!("{tag} · {player}"), None => player.to_owned(),
    });
    ui.set_settings_account_player_role(player_name.map(|name| t.t_values("auth.active_player", &[("name", name.as_str())])).unwrap_or_default().into());
    ui.set_settings_player_title(t.t("native.separate_player_account_ea392685ec").into());
    ui.set_settings_player_detail(t.t("ui.player_account_help_1d6f365").into());
    let account_busy = ctrl.account_busy();
    let can_cancel = ctrl.can_cancel_sign_in();
    ui.set_settings_account_login_label(if can_cancel { t.text("Cancel sign-in") }
        else if auth.stored == Some(true) { t.t("ui.sign_in_again_51fbe1d") } else { t.text("Sign in with Microsoft") }.into());
    ui.set_settings_account_refresh_label(t.t("ui.refresh_status_442c4b8").into());
    ui.set_settings_account_login_enabled(can_cancel || (!account_busy && auth.stored.is_some() && ctrl.account_sign_in_available()));
    ui.set_settings_account_refresh_enabled(!account_busy && ctrl.account_refresh_available());
    ui.set_settings_account_login_busy(!can_cancel && ctrl.account_request_pending("login"));
    ui.set_settings_account_refresh_busy(ctrl.account_request_pending("account-refresh"));
    ui.set_settings_account_logout_label(t.t(if auth.player.is_some() {"auth.sign_out_all"}else{"ui.sign_out_48f0d3d"}).into());
    ui.set_settings_account_logout_visible(ctrl.signout_visible(false));
    ui.set_settings_account_logout_enabled(ctrl.signout_enabled(false));
    ui.set_settings_account_logout_busy(ctrl.signout_pending(false));
    ui.set_settings_player_logout_label(t.t("ui.sign_out_player_account_013bd34").into());
    let players=ctrl.saved_players();
    let player_signout=ctrl.signout_visible(true);
    let player_signin=ctrl.player_signin_args().is_some();
    ui.set_settings_player_card_visible(player_signout || player_signin || ctrl.saved_player_management());
    ui.set_settings_player_logout_visible(player_signout);
    ui.set_settings_player_logout_enabled(ctrl.signout_enabled(true));
    ui.set_settings_player_logout_busy(ctrl.signout_pending(true));
    ui.set_settings_player_login_visible(player_signin);
    ui.set_settings_player_login_enabled(player_signin&&!account_busy);
    ui.set_settings_player_login_label(t.t("ui.sign_in_bfd402b").into());
    ui.set_settings_saved_player_actions_enabled(!account_busy);
    ui.set_settings_saved_player_use_allowed(ctrl.implemented(crate::core_saved_players::USE));
    ui.set_settings_saved_player_forget_allowed(ctrl.implemented(crate::core_saved_players::FORGET));
    ui.set_settings_saved_player_use_label(t.t("native.use_c36d819e7b").into());
    let active_player=auth.player.as_deref().unwrap_or_default();
    let active_store=auth.username.as_deref().unwrap_or_default();
    let same_account=ui.get_settings_saved_active_account().as_str()==active_store && ui.get_settings_saved_player_active().as_str()==active_player;
    let player_scope=players.and_then(|p|p.text("scope")).unwrap_or_default();
    let same_scope=same_account && ui.get_settings_saved_player_scope().as_str()==player_scope;
    ui.set_settings_saved_player_active(active_player.into());
    ui.set_settings_saved_player_scope(player_scope.into());
    ui.set_settings_saved_player_names(sync_control_rows(ui.get_settings_saved_player_names(),players.into_iter().flat_map(|p|p.items("accounts").iter()).filter_map(Json::as_str).map(Into::into).collect(),|a,b| same_scope && a==b));
    let saved_open=ctrl.saved_management_open();
    ui.set_settings_saved_management_visible(ctrl.saved_management_visible());
    ui.set_settings_saved_management_enabled(ctrl.saved_management_visible() && !account_busy && auth.stored.is_some());
    ui.set_settings_saved_management_busy(ctrl.saved_management_busy());
    ui.set_settings_saved_management_open(saved_open);
    ui.set_settings_saved_management_label(t.t(if saved_open {"auth.hide_management"}else{"auth.manage_multiple"}).into());
    ui.set_settings_saved_management_title(t.t("ui.saved_store_accounts_a1c4e72").into());
    ui.set_settings_saved_current_label(t.t("ui.account_in_use_5b09d3f").into());
    ui.set_settings_saved_active_account(active_store.into());
    ui.set_settings_saved_empty_note(t.text("No saved Store accounts yet. Store sign-ins will be kept on this device.").into());
    ui.set_settings_saved_account_names(sync_control_rows(ui.get_settings_saved_account_names(),if saved_open {auth.saved.iter().map(|name|name.as_str().into()).collect()}else{Vec::new()},|a,b| same_account && a==b));
    ui.set_settings_saved_use_allowed(ctrl.implemented(crate::core_saved_accounts::USE));
    ui.set_settings_saved_forget_allowed(ctrl.implemented(crate::core_saved_accounts::FORGET));
    ui.set_settings_saved_actions_enabled(ctrl.saved_actions_enabled());
    ui.set_settings_saved_use_label(t.t("ui.use_this_account_e71c0a8").into());
    ui.set_settings_saved_forget_label(t.t("ui.forget_account_3d8f6b1").into());
    paint_offline_permissions(ctrl,ui,&t);
    let (status, tone) = match auth.stored {
        Some(true) => (t.t("ui.stored_1afc73e"), "ready"),
        Some(false) => (t.t("ui.signed_out_db8436b"), "off"),
        None => (t.t("ui.unknown_2375999"), "unknown"),
    };
    ui.set_settings_account_status(status.into());
    ui.set_settings_account_status_tone(tone.into());
    ui.set_settings_account_note(account_availability(ctrl).into());
    ui.set_settings_busy(auth.running);
    let portable = snapshot.child("portableBackend");
    let native_sdk_check = ctrl.implemented(crate::core_components::BACKEND_CHECK);
    ui.set_settings_portable_visible(portable.is_some() || native_sdk_check);
    ui.set_settings_native_sdk_check(native_sdk_check);
    ui.set_settings_portable_title(t.t("native.nexus_backend_f1ea5b26bb").into());
    ui.set_settings_portable_detail(if snapshot.text("backendBootstrap").is_some_and(|s|s!="ready") {backend_bootstrap_status(ctrl)} else {match (snapshot.flag("nativeBackendUnavailable"),snapshot.text("nativeBackendVersion")) {
        (Some(true),_)=>t.text("Unavailable"),
        (_,Some(version))=>version.to_owned(),
        _=>String::new(),
    }}.into());
    ui.set_settings_backend_title(t.text("Game backend").into());
    ui.set_settings_backend_version(
        backend
            .version()
            .map(|version| t.t_values("ui.nexus_backend_909289e", &[("version", version)]))
            .or_else(|| backend.0.child("capabilities").and_then(|caps| caps.text("version")).map(|version| t.t_values("ui.backend_cli_02229de", &[("version", version)])))
            .unwrap_or_else(|| t.t("ui.install_the_prebuilt_nexus_backend_bd247cd"))
            .into(),
    );
    ui.set_settings_backend_available(backend.available());
    ui.set_settings_backend_status(if backend.available() { t.t("ui.validated_3dac322") } else { t.text("Unavailable") }.into());
    ui.set_settings_backend_status_tone(if backend.available() { "ready" } else { "unknown" }.into());
    ui.set_settings_backend_block(backend.block_reason().map(|reason| t.text(reason)).unwrap_or_default().into());
    let component_updates=ctrl.implemented("component-updates-plan");
    ui.set_settings_backend_check(t.t("ui.check_for_updates_f26f327").into());
    ui.set_settings_backend_check_enabled(if component_updates {ctrl.can_check_backend_release()} else {ctrl.can_check_backend_packages()});
    ui.set_settings_backend_check_busy(ctrl.backend_release_check_pending());
    ui.set_settings_backend_update_visible(ctrl.pending_backend_update().is_some());
    ui.set_settings_backend_update_enabled(ctrl.backend_update_enabled());
    ui.set_settings_backend_folder_label(if snapshot.flag("nativeBackendManaged")==Some(true) && ctrl.implemented(crate::domain::wire::BACKEND_FOLDER) {t.t("native.open_backend_folder_8fef997a99").into()} else {Default::default()});
    ui.set_settings_backend_folder_enabled(ctrl.backend_folder_available());
    ui.set_settings_backend_diagnostics_label(t.t("ui.open_diagnostic_log_56966bb").into());
    ui.set_settings_backend_diagnostics_visible(ctrl.implemented("read-backend-diagnostic-log"));
    ui.set_settings_backend_diagnostics_enabled(ctrl.backend_diagnostics_available());
    ui.set_settings_backend_import(t.t("backend.install_from_archive").into());
    ui.set_settings_backend_update(if component_updates {t.t("native.update_c1c1009d3f")} else if backend.available() { t.t("ui.update_backend_bddcd8b") } else { t.t("ui.install_backend_73e7239") }.into());
    ui.set_settings_runtime_title(t.t("ui.nexus_runtime_9578a00").into());
    ui.set_settings_runtime_detail(Default::default());
    ui.set_settings_runtime_location_label(t.text("Choose runtime folder").into());
    ui.set_settings_runtime_root_enabled(ctrl.can_choose_runtime_root());
    ui.set_settings_runtime_open_label(t.t("native.open_runtime_folder_6b79c9554d").into());
    ui.set_settings_runtime_open_enabled(ctrl.runtime_folder_available());
    ui.set_settings_runtime_check_label(t.t("native.check_releases_d312730469").into());
    ui.set_settings_runtime_check_enabled(ctrl.can_check_runtime_release());
    ui.set_settings_runtime_check_busy(ctrl.runtime_release_pending().unwrap_or("").into());
    ui.set_settings_runtime_check_visible(ctrl.implemented("runtime-family-check"));
    ui.set_settings_runtime_scan(t.text("Refresh installed runtimes").into());
    ui.set_settings_runtime_scan_enabled(ctrl.can_scan_runtimes());
    ui.set_settings_runtime_scan_busy(ctrl.runtime_scan_pending());
    let runtime = snapshot.child("runtime").unwrap_or(&Json::Null);
    let scanned = matches!(runtime.child("variants"), Some(Json::List(_)));
    let families = [
        ("nexus", t.t("native.standard_runtime_f315959711")),
        ("nexus-cachyos", t.t("native.cachyos_runtime_81a5eb9b26")),
    ].into_iter().map(|(id, title)| {
        let state = runtime.items("managedFamilies").iter().find(|item| item.text("id") == Some(id));
        let installed = state.and_then(|item| item.child("installed")).filter(|item| item.text("id") == Some(id))
            .or_else(|| runtime.items("variants").iter().find(|item| item.text("id") == Some(id)));
        let (status, tone) = if installed.is_some() { (t.t("ui.ready_c2e3ac4"), "ready") }
            else if ctrl.runtime_scan_pending() { (t.text("Checking"), "unknown") }
            else if scanned { (t.t("runtime.families_not_installed"), "unknown") }
            else { (t.text("Not checked"), "unknown") };
        let mut lines = Vec::new();
        if let Some(installed) = installed {
            let version = state.and_then(|item| item.text("version")).or_else(|| installed.text("version"));
            if let Some(version) = version { lines.push(t.t_values("runtime.families_version", &[("version", version)])); }
            else if let Some(build) = installed.text("buildId").filter(|s| s.len()==64 && s.bytes().all(|b|b.is_ascii_hexdigit())) {
                lines.push(format!("{} {}", t.t("native.build_bdd254b65b"), &build[..12]));
            }
        }
        if let Some(review)=ctrl.runtime_release_review(id) {
            if let Some(error)=review.text("error") {lines.push(t.text(error));}
            if let Some(available)=review.child("available") {
                if let Some(version)=available.text("version") {
                    let channel=t.t(if available.text("channel")==Some("prerelease"){"native.pre_release_a90d2f735a"}else{"runtime.stable"});
                    lines.push(format!("{} · {channel}",t.t_values("runtime.families_available",&[("version",version)])));
                }
                if let (false,Some(launcher),Some(backend))=(review.flag("installSupported").unwrap_or(true),available.text("requiresLauncherVersion"),available.text("requiresBackendVersion")) {
                    lines.push(t.t_values("runtime.families_requires",&[("launcher",launcher),("backend",backend)]));
                }
                if installed.is_some() && review.flag("updateAvailable")==Some(false) {lines.push(t.t("runtime.families_current"));}
                if review.flag("installSupported")==Some(false) {
                    lines.push(t.text("Release metadata checked. Download and installation are not available here yet."));
                } else if ctrl.runtime_import_root().is_none() {
                    lines.push(t.text("Choose a runtime folder and check the release again before installing."));
                }
            }
        }
        if let Some(state) = state {
            if let Some(version) = state.child("available").and_then(|item| item.text("version")) {
                if installed.is_some() && state.flag("updateAvailable") == Some(false) {
                    lines.push(t.t("runtime.families_current"));
                } else {
                    lines.push(t.t_values("runtime.families_available", &[("version", version)]));
                }
            }
            if let Some(error) = state.text("error") { lines.push(t.text(error)); }
        }
        let install_label=ctrl.runtime_install_offer(id).map(|offer|if installed.is_some() || offer.text("planId").is_some() {
            t.t("native.update_c1c1009d3f")
        } else {t.t("ui.install_569ca49")});
        crate::generated::RuntimeFamilyRow {id:id.into(),title:title.into(),detail:lines.join("\n").into(),status:status.into(),tone:tone.into(),
            install_label:install_label.unwrap_or_default().into(),install_enabled:ctrl.can_install_runtime_release(id) }
    }).collect();
    ui.set_settings_runtime_families(sync_control_rows(ui.get_settings_runtime_families(),families,|a,b|
        a.id == b.id && a.install_label == b.install_label));
    ui.set_settings_storage_title(t.t("native.advanced_9f088dbebd").into());
    ui.set_settings_save_import_visible(ctrl.implemented(crate::core_save_import::PREVIEW)
        && ctrl.implemented(crate::core_save_import::APPLY));
    ui.set_settings_save_import_enabled(ctrl.can_review_save_import() && !ui.get_booting());
    ui.set_settings_save_import_label(t.t("native.import_saved_data_990c259380").into());
    ui.set_settings_save_import_help(t.t("native.check_for_saves_from_the_previous_electr_19d326aa08").into());
    ui.set_settings_install_root_label(t.t("ui.default_game_location_5e830cb").into());
    ui.set_settings_market_label(t.t("native.store_region_56b156b0e0").into());
    ui.set_settings_market_help(t.t("native.controls_which_microsoft_store_catalog_nex_537c523574").into());
    ui.set_settings_parallel_label(t.t("native.parallel_download_streams_47de3078fc").into());
    ui.set_settings_parallel_help(t.t("native.number_of_connections_used_to_download_one_5141f8fea8").into());
    ui.set_settings_runtime_root_label(t.t("ui.versioned_runtime_directory_3764480").into());
    ui.set_settings_wine_label(t.t("ui.wine_proton_binary_2b08a4a").into());
    ui.set_settings_save(t.t("ui.save_1509f56").into());
    ui.set_settings_shader_title(t.t("ui.shader_cache_d7b5738").into());
    ui.set_settings_shader_detail(t.t("ui.limit_mesa_and_nvidia_driver_caches_per_game_13f5b89").into());
    ui.set_settings_shader_label(t.t("ui.driver_cache_limit_gib_acf77d9").into());
    ui.set_settings_save_shader(t.t("ui.save_cache_limit_a1d0333").into());
    ui.set_settings_bandwidth_title(t.t("native.limit_download_speed_947aae8865").into());
    ui.set_settings_bandwidth_detail(t.t("ui.limit_the_combined_game_download_speed_across_al_baea745").into());
    ui.set_settings_bandwidth_label(t.t("ui.download_speed_limit_mib_s_1b1cf51").into());
    ui.set_settings_save_bandwidth(t.t("ui.save_download_limit_8abf702").into());
    ui.set_settings_guide_title(t.t("settings.guide_title").into());
    ui.set_settings_guide_enabled(ctrl.guide_enabled());
    ui.set_settings_guide_state(t.t(if ctrl.guide_open(){"native.close_overlay_1130405934"}else{"native.open_overlay_3cf2d58b2d"}).into());
    {
        use crate::platform::guide_shortcut::Status;
        let shortcut = &ctrl.guide_shortcut;
        let available = ctrl.guide_shortcut_available();
        let status = match &shortcut.status {
            Status::Waiting => t.text("Approve the shortcut in your desktop settings."),
            Status::Active(key) => format!("{}: {key}", t.text("Global shortcut")),
            Status::Unassigned => t.t("native.no_shortcut_is_assigned_0aa4daee2b"),
            Status::Failed if shortcut.opted_in() => t.text("Shortcut could not be restored. Turn it off and back on to retry."),
            Status::Failed => t.text("The desktop did not enable the shortcut. Check permissions and retry."),
            Status::Stopping => t.text("Closing the desktop shortcut session…"),
            Status::Off if available => t.t("settings.guide_off"),
            Status::Off => match ctrl.guide_display.status {
                crate::native_overlay::DisplayCapability::Checking => t.t("native.checking_guide_display_support_fe8b3a7486"),
                crate::native_overlay::DisplayCapability::MissingLayerShell => t.t("native.this_wayland_compositor_does_not_support_t_8e1d143855"),
                crate::native_overlay::DisplayCapability::Unavailable => t.t("native.the_wayland_connection_for_guide_could_not_7900fe3ebe"),
                crate::native_overlay::DisplayCapability::NoWayland => t.t("native.the_in_game_guide_needs_a_supported_waylan_31a00fddd2"),
                crate::native_overlay::DisplayCapability::X11Unavailable => t.t("native.the_local_x11_display_could_not_support_th_73c2b33707"),
                crate::native_overlay::DisplayCapability::Ready|crate::native_overlay::DisplayCapability::X11Ready => t.t("native.the_launcher_service_is_not_ready_for_guid_9fb44f7b69"),
            },
        };
        let save = available && shortcut.draft.is_some() && shortcut.can_record() && !shortcut.recording;
        let status = if save { t.t("native.save_to_apply_the_recorded_shortcut_9f24f66019") } else { status };
        ui.set_settings_guide_shortcut_status(if shortcut.preference_problem || shortcut.side_save_failed { format!("{status} {}", t.text("Preference could not be saved.")) } else { status }.into());
        ui.set_settings_guide_shortcut_label(t.t("native.save_shortcut_5a88d622eb").into());
        ui.set_settings_guide_shortcut_enabled(save);
        ui.set_settings_guide_on(shortcut.enabled());
        ui.set_settings_guide_switch_enabled(available && shortcut.status != Status::Stopping && !shortcut.recording);
        ui.set_settings_guide_recording(shortcut.recording);
        ui.set_settings_guide_controls_label(t.t("settings.guide_controls").into());
        ui.set_settings_guide_keyboard_label(t.t("settings.guide_shortcut").into());
        ui.set_settings_guide_keyboard_help(if shortcut.desktop_editor {
            t.t("native.your_desktop_manages_this_shortcut_confi_4de08471a2")
        } else {
            t.t("native.press_a_new_key_combination_then_save_it_72eb73d1fa")
        }.into());
        ui.set_settings_guide_side_label(t.t("settings.guide_side").into());
        ui.set_settings_guide_side_value(t.t(if shortcut.side == crate::native_overlay::Side::Right { "settings.guide_right" } else { "settings.guide_left" }).into());
        ui.set_settings_guide_side_enabled(available && !shortcut.recording);
        ui.set_settings_guide_shortcut_binding(if shortcut.recording { t.text("Press a shortcut, or Esc to cancel") } else if shortcut.binding().is_empty() { t.t("native.not_assigned_13075c2336") } else { shortcut.binding().to_owned() }.into());
        ui.set_settings_guide_shortcut_record(if shortcut.recording { t.t("ui.cancel_19766ed") } else { t.t("native.change_shortcut_908fd5139a") }.into());
        ui.set_settings_guide_shortcut_record_enabled(available && (shortcut.can_record() || shortcut.can_edit_on_desktop()));
    }
    ui.set_settings_verbose_label(t.t("ui.verbose_game_logs_58e750b").into());
    ui.set_settings_verbose_help(t.text("Applies to the next game launch. The launcher keeps only summarized diagnostics.").into());
    ui.set_settings_save_diagnostics(t.t("ui.save_diagnostics_52fe7bd").into());
    ui.set_settings_diagnostics_editable(ctrl.can_edit_diagnostics());
    ui.set_settings_diagnostics_can_save(ctrl.can_save_diagnostics());
    ui.set_settings_verbose_logs(draft.verbose_logs);
    ui.set_settings_diagnostic_report_heading(t.t("ui.diagnostic_report_abb39b8").into());
    ui.set_settings_diagnostic_report_help(t.t("ui.versions_system_information_backend_and_recent_d_49311e0").into());
    let diagnostic_games = ctrl.diagnostics_game_options();
    let diagnostic_index = diagnostic_games.iter().position(|(_,_,selected)|*selected).unwrap_or_default();
    ui.set_settings_diagnostic_game(diagnostic_games[diagnostic_index].1.clone().into());
    ui.set_settings_diagnostic_game_index(diagnostic_index as i32);
    let keys=diagnostic_games.iter().map(|(key,_,_)|slint::SharedString::from(key.as_str())).collect::<Vec<_>>();
    let current_keys=ui.get_settings_diagnostic_game_keys();
    let same_targets=current_keys.iter().eq(keys.iter().cloned());
    ui.set_settings_diagnostic_game_keys(sync_control_rows(current_keys,keys,PartialEq::eq));
    ui.set_settings_diagnostic_game_options(sync_control_rows(ui.get_settings_diagnostic_game_options(),diagnostic_games.into_iter().map(|(_,title,_)|title.into()).collect(),|a,b| same_targets && a==b));
    ui.set_settings_guide_side_options(sync_control_rows(ui.get_settings_guide_side_options(),vec![t.t("settings.guide_left").into(),t.t("settings.guide_right").into()],PartialEq::eq));
    ui.set_settings_diagnostic_report_label(t.t("ui.export_diagnostic_report_f984fba").into());
    ui.set_settings_diagnostic_report_visible(true);
    ui.set_settings_diagnostic_report_enabled(ctrl.diagnostic_report_available());
    ui.set_settings_install_root(draft.install_root.clone().into());
    ui.set_settings_market(draft.market.clone().into());
    ui.set_settings_market_only(ctrl.implemented(crate::domain::wire::SET_STORE_MARKET));
    let market = crate::core_market::normalized(&draft.market);
    ui.set_settings_market_valid(market.is_some());
    let parallel_supported=ctrl.supports_setting("parallelDownloads");
    ui.set_settings_parallel_supported(parallel_supported);
    ui.set_settings_parallel_valid(ctrl.parallel_draft().is_some());
    ui.set_settings_market_save_enabled(market.is_some_and(|m|m!=settings.market || (parallel_supported && ctrl.parallel_changed()))
        && (!parallel_supported || ctrl.parallel_draft().is_some())
        && !ctrl.parallel_pending() && !ctrl.account_request_pending(crate::domain::wire::SET_STORE_MARKET));
    ui.set_settings_parallel(draft.parallel_downloads.clone().into());
    ui.set_settings_runtime_root(draft.runtime_root.clone().into());
    ui.set_settings_wine_path(draft.wine_path.clone().into());
    let bandwidth = ctrl.bandwidth_draft();
    ui.set_settings_shader_limit(draft.shader_cache.clone().into());
    ui.set_settings_shader_invalid(ctrl.shader_cache_draft().is_none());
    ui.set_settings_bandwidth_limit(draft.download_limit.clone().into());
    let active_limit=settings.download_limit_mib>0.0;
    ui.set_settings_bandwidth_active(active_limit);
    ui.set_settings_bandwidth_can_toggle(ctrl.can_save_bandwidth(0.0) && (active_limit || ctrl.bandwidth_available()));
    ui.set_settings_bandwidth_needs_repair(ctrl.snapshot().flag("downloadBandwidthRecordInvalid")==Some(true));
    ui.set_settings_bandwidth_disabled(ctrl.bandwidth_locked() || ctrl.bandwidth_pending() || !ctrl.supports_setting("downloadLimitMiB"));
    ui.set_settings_bandwidth_invalid(bandwidth.is_none());
    ui.set_settings_bandwidth_can_save(bandwidth.is_some_and(|value| ctrl.can_save_bandwidth(value)));
    ui.set_settings_bandwidth_pending(ctrl.bandwidth_pending());
    let help = if ctrl.snapshot().flag("downloadBandwidthRecordInvalid")==Some(true) {
        t.text("The saved download speed limit is invalid. Save a new value before downloading.")
    } else if ctrl.bandwidth_locked() {
        t.text("Stop the current download before changing its speed limit.")
    } else if bandwidth.is_none() {
        t.text("Enter 0 for unlimited, or 0.001 to 1024 MiB/s.")
    } else if !ctrl.bandwidth_available() {
        t.text("Positive speed limits require a verified download backend. Set 0 to clear an old limit.")
    } else {
        t.t("ui.0_unlimited_applies_to_active_and_future_game_do_2374ba9")
    };
    ui.set_settings_bandwidth_help(help.into());
}

/// `publicStorePrice` (renderer/CatalogGameDetails.tsx): a parsed price is only
/// shown as USD when the market is US; otherwise the raw string stands alone.
fn public_store_price(product: &Json, market: &str) -> (String, bool) {
    let price = product.text("purchasePrice").unwrap_or("").to_string();
    let parsed = price.trim_start().starts_with('$');
    (price, parsed && market.eq_ignore_ascii_case("US"))
}

/// Store (ui-inventory S-04). One visible feed at a time; featured landing plus
/// its continuation, or the search feed.
pub(crate) fn move_store_window(ctrl: &mut Controller, ui: &App, old: (usize,usize), new: (usize,usize)) {
    let rows = ui.get_store_rows();
    let columns = ui.get_store_columns().max(1) as usize;
    let visible = new.0..=new.1;
    for i in (old.0..=old.1).filter(|i| !visible.contains(i)).chain(visible.clone()) {
        let Some(row) = rows.row_data(i) else { continue };
        for (j, mut card) in row.cards.iter().enumerate() {
            let key = ctrl.store_posters.get(i*columns+j).and_then(Option::as_ref)
                .filter(|_|visible.contains(&i)).map(|url|format!("nexus-thumb:{url}"));
            let image = key.and_then(|key|ctrl.images().request_shelf(&key));
            let loaded = image.is_some();
            let art = image.unwrap_or_default();
            if card.loaded != loaded || card.art != art {
                card.loaded = loaded;
                card.art = art;
                row.cards.set_row_data(j,card);
            }
        }
    }
    if !ui.get_store_search_mode() && (old.0 == 0 || new.0 == 0) {
        for (i,product) in ctrl.store.chart_products().iter().enumerate() {
            let Some(mut tile) = ui.get_store_featured().row_data(i) else { continue };
            let (art,cover) = if new.0 == 0 {
                (ctrl.peek_hero(product.text("heroUrl")), ctrl.peek_art(product.text("squareUrl").or_else(||product.text("posterUrl"))))
            } else { (None,None) };
            tile.art = art.unwrap_or_default();
            tile.cover = cover.unwrap_or_default();
            ui.get_store_featured().set_row_data(i,tile);
        }
    }
}

fn paint_store(ctrl: &mut Controller, ui: &App) {
    if ctrl.page!="store" || ctrl.detail.open{return;}
    let t = ctrl.lang().clone();
    let snapshot = ctrl.snapshot().clone();
    let settings = SettingsVm::from_json(&snapshot);
    let state = ctrl.store.clone();
    let collection=ctrl.recent_collection_open;
    ui.set_store_title(if collection{t.text("Recently added to Game Pass")}else{t.t("ui.store_ee7da93")}.into());
    ui.set_store_source(t.t("ui.microsoft_store").into());
    ui.set_store_featured_title(t.t("store.chart_games").into());
    ui.set_store_top_paid_title(t.t("ui.top_paid_games_8040f77").into());
    ui.set_store_loading(if state.searching{t.text("Searching games...")}else{t.t("ui.loading_live_store_collection_20763b0")}.into());
    ui.set_store_try_again(t.t("social.try_again_d8b839").into());
    ui.set_store_no_more_pages(t.t("store.no_more_pages").into());
    ui.set_store_load_more(t.t("ui.load_more_results_e03f1e4").into());
    ui.set_store_empty_title(t.t("ui.featured_games_are_temporarily_unavailable_3901a69").into());
    ui.set_store_empty_detail(t.t("ui.search_still_works_with_live_microsoft_store_dat_b3eeb72").into());
    // The loading block is shown only before the FIRST reply; once a featured
    // page is applied the rail owns the area and the block is not instantiated.
    ui.set_store_featured_loading(!collection && state.featured_loading && state.featured.is_none() && state.search.is_none());
    let search_mode = ctrl.store_grid_search_mode();
    ui.set_store_search_mode(search_mode);
    ui.set_store_searching(if collection{ctrl.gamepass.phase==crate::controller::GamepassPhase::Loading}else{state.searching});
    if search_mode {
        ui.set_store_empty_title(t.t("ui.no_games_found_6da4c04").into());
        ui.set_store_empty_detail(t.t("ui.try_a_different_title_or_a_microsoft_store_produ_326af8c").into());
    }
    ui.set_store_results_title(
        if collection { t.text("Recently added to Game Pass") } else if state.search.is_some() { t.t_values("ui.results_for_343a212", &[("query", &state.search_query)]) } else { t.t_values("ui.results_for_343a212", &[("query", &state.search_query)]) }.into(),
    );
    let error = if collection {ctrl.gamepass.error.clone()}else if search_mode { state.search_error.clone() } else { state.featured_error.clone().or_else(|| state.browse_error.clone()) }.unwrap_or_default();
    ui.set_store_error(t.text(&error).into());

    let featured = state.chart_products();
    // Keep the selected product across artwork repaints, reordering and detail return.
    let previous = ui.get_store_featured();
    let selected = previous.row_data(ui.get_store_featured_index() as usize);
    let mut tiles = Vec::new();
    let publisher_fallback=t.t("ui.microsoft_store");
    for product in &featured {
        let (art,cover) = if search_mode || ctrl.store_art_rows.0>0 {(None,None)} else {
            (ctrl.peek_hero(product.text("heroUrl")), ctrl.peek_art(product.text("squareUrl").or_else(||product.text("posterUrl"))))
        };
        let verified = product.text("installability") == Some("supported");
        tiles.push(crate::generated::FeaturedTile {
            product_id: product.text("productId").unwrap_or("").into(),
            title: product.text("title").unwrap_or("").into(),
            publisher: product.text("publisher").unwrap_or(&publisher_fallback).into(),
            support: t.t(if verified {"store.verified_pc"} else {"ui.check_package_support_79592da"}).into(),
            verified,
            cover: cover.unwrap_or_default(),
            art: art.unwrap_or_default(),
        });
    }
    let active = selected.and_then(|old| tiles.iter().position(|tile| tile.product_id == old.product_id)).unwrap_or(0);
    ui.set_store_featured_index(active as i32);
    ui.set_store_featured(sync_control_rows(previous,tiles,|a,b| a.product_id == b.product_id));

    // The landing grid skips only the selected chart products, not Home's first three.
    let products: Vec<Json> = ctrl.store_grid_products().into_iter().cloned().collect();
    let page = if state.search.is_some() { state.search.clone() } else { state.browse.clone() };
    let has_more = if collection {false}else if search_mode { state.search.as_ref().is_some_and(|page| page.bool_or("hasMore", false) && page.text("cursor").is_some()) } else { state.browse.as_ref().is_some_and(|page| page.bool_or("hasMore", false)) };
    ui.set_store_has_more(has_more);
    ui.set_store_page_loading(if collection {false}else if search_mode { state.searching && state.search.is_some() } else { state.browse_loading });
    ui.set_store_stalled(!collection && page.as_ref().is_some_and(|page| page.bool_or("stalled", false)));
    let content_width = ui.get_rendered_width() - if ui.get_narrow_sidebar() { 82.0 } else { 242.0 };
    let window_width = ui.get_rendered_width();
    let inset = if window_width <= 820.0 { 20.0 } else if window_width <= 1100.0 { 28.0 } else { 38.0 };
    // Keep the gap in sync with StorePage.card-gap; Slint uses these same rows for artwork.
    let columns = (content_width - 2.0 * inset + 24.0) / (214.0 + 24.0);
    ui.set_store_columns((columns.floor() as i32).clamp(1, 8));

    ctrl.store_posters = products.iter().map(|p| p.text("posterUrl").filter(|url| !url.is_empty()).map(str::to_owned)).collect();
    let installed: std::collections::HashSet<String> = ctrl.local_games().games.iter()
        .flat_map(|game| [game.store_id.as_ref(), game.offer_product_id.as_ref()]).flatten().map(|id| id.to_uppercase()).collect();
    let queued: std::collections::HashSet<String> = snapshot::active_downloads(&snapshot)
        .into_iter()
        .filter(|task| task.active())
        .map(|task| task.product_id.to_uppercase())
        .collect();
    let mut rows = Vec::new();
    for (index, product) in products.iter().enumerate() {
        let id = product.text("productId").unwrap_or("");
        let row=index/(ui.get_store_columns().max(1) as usize);
        let image=if (ctrl.store_art_rows.0..=ctrl.store_art_rows.1).contains(&row) {
            product.text("posterUrl").filter(|url|!url.is_empty()).and_then(|url|ctrl.images().request_shelf(&format!("nexus-thumb:{url}")))
        } else {None};
        let (price, usd) = public_store_price(product, &settings.market);
        let price_line = if !collection && price.is_empty() { t.t("ui.price_unavailable_6a9e657") } else { price };
        let installability = product.text("installability").unwrap_or("unknown");
        let base=ctrl.subscription_base(id);
        let is_installed = installed.contains(&id.to_uppercase()) || base.is_some_and(|base|installed.contains(&base.to_uppercase()));
        let is_queued = queued.contains(&id.to_uppercase()) || base.is_some_and(|base|queued.contains(&base.to_uppercase()));
        // Install needs capability + package support + POSITIVE entitlement
        // evidence from `store-access`; public catalog metadata is not a
        // licence, so without that evidence the card keeps the Store-page
        // action instead.
        let access = ctrl.product_access(id);
        let bundle = ctrl.bundle_install_available(id);
        let licensed = matches!(access.as_deref(), Some("owned" | "gamepass")) || bundle || base.is_some();
        let can_install = ctrl.implemented("start-install") && installability == "supported" && !is_installed && !is_queued && licensed;
        let can_open_store = id.len() == 12 && id.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit());
        let store_page = !licensed || installability != "supported";
        let preparing=can_install && ctrl.install_preview_pending(id);
        let label = if store_page {
            t.t("ui.store_page_9c667df")
        } else if is_installed {
            t.t("ui.installed_f8b32f4")
        } else if is_queued {
            t.t("ui.in_install_queue_7c818f2")
        } else if preparing {
            t.t("ui.preparing_5d1fa38")
        } else if can_install && ctrl.install_preview_retry(id) {
            t.t("social.try_again_d8b839")
        } else if bundle {
            t.t("ui.verify_and_install_27d773b")
        } else if base.is_some() {
            t.t("native.install_base_game_0d86450a4f")
        } else {
            t.t("ui.install_569ca49")
        };
        rows.push(crate::generated::CatalogCard {
            product_id: id.into(),
            action_target: if store_page { id } else { base.unwrap_or(id) }.into(),
            title: product.text("title").unwrap_or("").into(),
            publisher: product.text("publisher").unwrap_or(id).into(),
            price: price_line.into(),
            price_note: if usd { t.t("store.us_price_short").into() } else { Default::default() },
            included_with: product.text("includedWith").unwrap_or_default().into(),
            installed: !store_page && is_installed,
            support: if installability == "supported" { "PC".into() } else if installability == "unsupported" { t.t("ui.unsupported_5432465").to_uppercase().into() } else { Default::default() },
            support_tone: if installability == "supported" { "ok".into() } else { "warn".into() },
            art: image.clone().unwrap_or_default(),
            loaded: image.is_some(),
            action: label.into(),
            action_enabled: if store_page { can_open_store } else { can_install && ctrl.install_controls_available() },
            install_action: !store_page,
            busy: preparing,
            verify: false,
            focus_id: 3100 + index as i32 + 10,
            action_id: 3400 + index as i32,
        });
    }
    // Wrap into typed rows of `columns` cards: Slint GridLayout does not wrap.
    let columns = ui.get_store_columns().max(1) as usize;
    // Never let Accept on a focused external link turn into an install
    // preview (or vice versa). Keep focus on the same game instead.
    if ctrl.focused >= 3400 {
        let old = ui.get_store_rows().iter().find_map(|row|
            row.cards.iter().find(|card| card.action_id == ctrl.focused));
        if let Some(old) = old {
            if rows.iter().find(|card| card.product_id == old.product_id)
                .is_some_and(|card| card.install_action != old.install_action
                    || card.action_target != old.action_target || card.action != old.action
                    || (card.action_enabled && !card.busy) != (old.action_enabled && !old.busy)) {
                // prepare_input_frame resolves the old card by product ID after reordering.
                ctrl.focused = old.focus_id;
            }
        }
    }
    let mut grouped: Vec<crate::generated::CatalogRow> = Vec::new();
    for (index, chunk) in rows.chunks(columns).enumerate() {
        let previous=ui.get_store_rows().row_data(index).map(|row|row.cards).unwrap_or_default();
        grouped.push(crate::generated::CatalogRow { index: index as i32, cards: sync_control_rows(previous,chunk.to_vec(),|a,b|
            a.product_id == b.product_id && a.action_target == b.action_target && a.install_action == b.install_action && a.verify == b.verify
                && a.focus_id == b.focus_id && a.action_id == b.action_id) });
    }
    ui.set_store_rows(sync_model(ui.get_store_rows(), grouped));
    // The bounded `store-access` read for the visible products is issued from
    // the controller tick, which owns the wire (paint is a pure apply step).
    // Store page content counters (actual window models, not test scaffolding).
    eprintln!(
        "[nexus-store] featured={} grid={} art_ready={}/{}",
        ui.get_store_featured().row_count(),
        slint::Model::row_count(&ui.get_store_rows()),
        ui.get_store_featured().iter().filter(|tile| tile.art.size().width > 0 || tile.cover.size().width > 0).count(),
        ui.get_store_featured().row_count(),
    );
    let _ = page;
}

fn controller_help(t: &crate::i18n::Lang, key: &str) -> String {
    if key == DUAL_SENSE {
        t.t("native.use_sdl_input_if_a_dualsense_is_not_detect_41b29bca7f")
    } else {
        t.t("native.use_sdl_input_if_a_dualshock_4_is_not_dete_83ddddc156")
    }
}

/// Overlays: menu, dialog, select picker.
fn paint_overlays(ctrl: &mut Controller, ui: &App) {
    let t = ctrl.lang().clone();
    let detail_menu = ctrl.manage_menu_open && ctrl.detail.open && ctrl.menu.is_none();
    ui.set_detail_manage_open(detail_menu);
    let game = match &ctrl.menu {
        Some(menu) => {
            let surface = if menu.social_owner.is_some() { "social" } else { "library" };
            let items = menu.items.iter().map(|item| item.row(surface,&menu.game_id)).collect();
            ui.set_menu_items(sync_control_rows(ui.get_menu_items(),items,|a,b| a.key == b.key));
            ui.set_menu_x(menu.x);
            ui.set_menu_y(menu.y);
            (surface == "library" && menu.items.iter().take(2).map(|item| item.action.as_str()).eq(["settings", "content"]))
                .then(|| snapshot::game(ctrl.snapshot(), &menu.game_id)).flatten()
        }
        None if detail_menu => {
            let items = ctrl.manage_menu_items();
            ui.set_menu_items(sync_control_rows(ui.get_menu_items(),items,|a,b| a.key == b.key));
            ui.set_menu_x(ctrl.manage_menu_anchor.0);
            ui.set_menu_y(ctrl.manage_menu_anchor.1);
            snapshot::game(ctrl.snapshot(), &ctrl.detail.id)
        }
        None => None,
    };
    ui.set_game_popup(game.is_some() || detail_menu);
    if let Some(game) = game {
        ui.set_popup_title(game.title.as_str().into());
        ui.set_popup_status(if game.ready() { t.t("ui.installed_f8b32f4").into() } else { Default::default() });
        ui.set_popup_cover(popup_cover(ctrl, &game).unwrap_or_default());
    } else if detail_menu {
        // Entitled catalog detail may offer only the Store page, without a local game.
        ui.set_popup_title(ui.get_detail_title());
        ui.set_popup_status(Default::default());
        ui.set_popup_cover(Default::default());
    }
    ui.set_menu_open(ctrl.menu.is_some() || detail_menu);
    ui.set_dialog_game_settings(ctrl.game_settings.is_some());
    if ctrl.game_settings.is_some() {
        let poster = ctrl.dialog.as_ref().filter(|d| d.kind == "game-settings")
            .and_then(|d| snapshot::game(ctrl.snapshot(), &d.target))
            .and_then(|game| ctrl.installed_cover(&game, true).map(str::to_owned)
                .or_else(|| ctrl.recent_hero(&game, false)));
        ui.set_game_settings_poster(ctrl.peek_hero(poster.as_deref()).unwrap_or_default());
    }
    if let Some(draft) = &ctrl.game_settings {
        ui.set_game_settings_name(draft.title.clone().into());
        let cloud_disable_supported=ctrl.game_cloud_disable_supported(&draft.runtime);
        ui.set_game_settings_cloud_saves_label(t.t("native.disable_cloud_saves_9215049ff6").into());
        ui.set_game_settings_cloud_saves_enabled(cloud_disable_supported || draft.cloud_saves_disabled);
        ui.set_game_settings_cloud_saves_detail(if cloud_disable_supported {
            t.t("native.applies_to_xbox_game_saves_from_the_next_l_6eed57f0bf")
        } else {String::new()}.into());
        ui.set_game_settings_cloud_saves_disabled(draft.cloud_saves_disabled);
        let tools = &draft.launch_tools;
        let previous = ui.get_game_settings_launch_tools();
        let controller_field = |key, focus_id, previous| {
            let options = ctrl.game_controller_options(key);
            let value = options.iter().find(|(_, _, selected)| *selected).map(|(_, label, _)| label.as_str().into()).unwrap_or_default();
            crate::generated::ControllerModeFieldData {
                key: key.into(), label: ctrl.controller_label(key).into(), help: controller_help(&t, key).into(), focus_id, value,
                options: sync_model(previous, options.into_iter().map(|(_, label, _)| label.into()).collect()),
            }
        };
        ui.set_game_settings_launch_tools(crate::generated::LaunchToolFields {
            general_tab: t.text("General").into(),
            tools_tab: t.t("ui.launch_tools_c1a69e7").into(),
            save_only: Default::default(),
            mango_hud_label: t.t("ui.enable_mangohud_dcae6c8").into(),
            gamescope_label: t.t("ui.run_in_gamescope_58f2d35").into(),
            gamescope_args_label: t.t("ui.gamescope_options_cb81326").into(),
            launch_options_label: t.t("ui.launch_options_5dfe538").into(),
            launch_options_example: t.t_values("ui.launch_options_example", &[
                ("command", "PROTON_ENABLE_WAYLAND=1 gamemoderun %command% --launcher-skip"),
            ]).into(),
            launch_options_help: t.text("NAME=value and wrappers before %command%, game arguments after it.").into(),
            xbox_label: t.t("controllers.xbox_compatibility").into(),
            xbox_help: t.t("controllers.xbox_help").into(),
            xbox_compatibility: draft.xbox_compatibility,
            xbox_notice: if draft.xbox_compatibility && !tools.launch_options.is_empty()
                && crate::game_tools::Options::parse(&serde_json::json!({"launchOptions":tools.launch_options}))
                    .is_ok_and(|options| options.manual_controller_id()) {
                t.t("controllers.xbox_manual").into()
            } else { Default::default() },
            dual_sense: controller_field(DUAL_SENSE, 5310, previous.dual_sense.options),
            dual_shock: controller_field(DUAL_SHOCK_4, 5311, previous.dual_shock.options),
            mango_hud: tools.mango_hud, gamescope: tools.gamescope,
            gamescope_args: tools.gamescope_args.clone().into(),
            launch_options: tools.launch_options.clone().into(),
        });
        let name = snapshot::game_runtime_label(&draft.runtime, &t);
        let current_runtime_verified=ctrl.detail.runtime_ready==Some(true)&&ctrl.detail_runtime_current()
            &&ctrl.dialog.as_ref().is_some_and(|dialog|dialog.target==ctrl.detail.id)
            &&snapshot::game(ctrl.snapshot(),&ctrl.detail.id).is_some_and(|game|game.runtime.as_deref()==Some(draft.runtime.as_str()));
        let imported_runtime=ctrl.game_runtime_uses_import_origin();
        let runtime_label = if imported_runtime { name.clone() }
            else if ctrl.runtime_choices_loading() { t.text("Checking installed runtimes…") }
            else if draft.runtime != "default" && !current_runtime_verified && !snapshot::runtime_family_installed(ctrl.snapshot(), &draft.runtime) {
                t.t_values("runtime.unavailable", &[("name", &name)])
            } else { name };
        let mut runtime_options:Vec<slint::SharedString>=ctrl.game_runtime_options().into_iter().map(|(_,label,_)|label.into()).collect();
        if !runtime_options.iter().any(|label|label.as_str()==runtime_label){runtime_options.push(runtime_label.clone().into());}
        ui.set_game_settings_runtime_options(sync_model(ui.get_game_settings_runtime_options(),runtime_options));
        ui.set_game_settings_runtime(runtime_label.into());
        ui.set_game_settings_runtime_label(t.t("runtime.game_runtime").into());
        ui.set_game_settings_runtime_scanning(ctrl.runtime_choices_loading());
        ui.set_game_settings_runtime_hint(if imported_runtime {
            t.t("native.this_game_keeps_its_imported_runtime_locat_edb4ad81e7")
        } else {t.text("Install managed runtimes in Settings. Changing the family keeps the existing game prefix and saves.")}.into());
        ui.set_game_settings_name_label(t.t("ui.display_name_2b7f6a8").into());
        ui.set_game_settings_locale_label(t.t("ui.game_language_2334975").into());
        let scanning = draft.locale_loading();
        let locale = if scanning { t.text("Reading package languages…") }
            else if draft.locale.is_empty() { t.t("settings.system_language") }
            else { snapshot::game_locale_label(&draft.locale, &t) };
        let mut locale_options:Vec<slint::SharedString>=ctrl.game_locale_options().into_iter().filter(|(key,_,_)|!key.starts_with(':')).map(|(_,label,_)|label.into()).collect();
        if !locale_options.iter().any(|label|label.as_str()==locale){locale_options.push(locale.clone().into());}
        ui.set_game_settings_locale_options(sync_model(ui.get_game_settings_locale_options(),locale_options));
        ui.set_game_settings_locale(locale.into());
        ui.set_game_settings_locale_scanning(scanning);
        ui.set_game_settings_locale_hint(t.t("native.choosing_a_language_does_not_download_lang_794fde1879").into());
    }
    ui.set_dialog_report_editor(ctrl.diagnostic_editor_visible());
    ui.set_dialog_editor_key(ctrl.dialog.as_ref().filter(|d|d.kind=="diagnostic-report").map(|d|d.target.clone()).unwrap_or_default().into());
    ui.set_dialog_editor_note(t.text("Automatic redaction is best effort. Review and remove private details before sharing. Maximum 4 MiB.").into());
    ui.set_dialog_folder_label(if ctrl.diagnostic_folder_target().is_some() { t.t("native.show_log_folder_71a721474b").into() } else { "".into() });
    ui.set_dialog_folder_enabled(ctrl.diagnostic_folder_available());
    let save_preview=ctrl.dialog.as_ref().is_some_and(|d|d.kind=="save-import-preview");
    ui.set_dialog_save_import_path(if save_preview {ctrl.save_import_path.as_str().into()}else{Default::default()});
    ui.set_dialog_save_import_destination(t.t("native.destination_in_nexus_e87ba85cb2").into());
    ui.set_dialog_save_import_note(t.t("native.close_the_previous_launcher_and_any_games_986de18484").into());
    let location_step=ctrl.dialog.as_ref().is_some_and(|d|d.kind=="package-location");
    let content_open=ctrl.dialog.as_ref().is_some_and(|d|matches!(d.kind.as_str(),"package-content"|"package-location"))
        && ctrl.install_content_selection().is_some();
    let active_component = paint_component_checklist(ui, ctrl, &t);
    match &ctrl.dialog {
        Some(dialog) => {
            let runtime=ctrl.snapshot().child("runtimeImport").filter(|v|dialog.kind=="runtime-import-running" && v.text("requestId")==Some(dialog.target.as_str()));
            let cleanup=runtime.is_some_and(|v|v.flag("cleanup")==Some(true));
            ui.set_dialog_title(if cleanup {t.t("native.runtime_installed_4e5f5a2b75")} else {dialog.title.clone()}.into());
            let detail = if dialog.kind == "component-update-running" {
                active_component.or_else(|| ctrl.component_update_phase(&dialog.target).map(|phase| t.text(&phase))).unwrap_or_else(|| dialog.detail.clone())
            } else if dialog.kind == "vc-running" {
                ctrl.vc_phase(&dialog.target).unwrap_or_else(|| dialog.detail.clone())
            } else if dialog.kind=="runtime-import-running"{
                runtime.and_then(|v|v.text("phase")).map(|p|t.text(p)).unwrap_or_else(||dialog.detail.clone())
            } else { dialog.detail.clone() };
            // Present the captured title, never the currently selected game. Keep
            // the entire message if a future confirmation uses different copy.
            let vc = (dialog.kind == "vc-confirm").then(|| t.t("native.download_and_install_the_verified_microsof_997277e424"));
            let subject = vc.as_ref().and_then(|body| detail.strip_suffix(body.as_str()))
                .and_then(|prefix| prefix.strip_suffix("\n\n")).filter(|name| !name.is_empty());
            ui.set_dialog_subject(subject.unwrap_or_default().into());
            ui.set_dialog_detail(if subject.is_some() { vc.unwrap_or(detail) } else { detail }.into());
            ui.set_dialog_symbol(match dialog.kind.as_str() {
                "vc-confirm" => "vc",
                "vc-running" | "battleye-install-confirm" => "package",
                "cancel-download" | "quit-active-download" => "warning",
                "saved-use-confirm" | "saved-forget-confirm" | "saved-player-use" | "saved-player-forget"
                | "player-signout-confirm" | "signout-confirm" | "offline-confirm" => "account",
                "component-update-preview" | "component-update-running" | "component-update-result" | "component-restart"
                | "game-update-loading" | "game-update-info" | "game-update-confirm" => "update",
                "diagnostic-report" | "backend-diagnostics" => "diagnostic",
                "runtime-import-confirm" | "runtime-import-running" | "runtime-import-result"
                | "runtime-update-confirm" | "runtime-rollback-confirm" | "parity-review" => "runtime",
                "save-import-running" | "save-import-result" | "storage-review" | "storage-scan" => "folder",
                "cloud-compare-info" | "cloud-launch-review" => "cloud",
                _ => "",
            }.into());
            ui.set_dialog_scroll_detail(matches!(dialog.kind.as_str(), "storage-review" | "package-preview" | "component-update-result" | "component-restart" | "backend-package-check" | "diagnostic-report" | "backend-diagnostics" | "runtime-import-confirm" | "runtime-import-result"));
            ui.set_dialog_log_style(matches!(dialog.kind.as_str(),"diagnostic-report"|"backend-diagnostics"));
            ui.set_dialog_cancel(if runtime.is_some_and(|v|v.flag("stopping")==Some(true)) {t.t("native.cancelling_20d55e8c33")}
                else if cleanup {t.t("ui.stop_cae7d57")} else {dialog.cancel.clone()}.into());
            ui.set_dialog_confirm(dialog.confirm.clone().unwrap_or_else(|| t.t("ui.save_1509f56")).into());
            ui.set_dialog_danger(dialog.danger.clone().unwrap_or_default().into());
            ui.set_dialog_show_cancel(true);
            ui.set_dialog_show_confirm(dialog.confirm.is_some());
            let removal = matches!(dialog.kind.as_str(), "remove" | "delete-files-confirm");
            ui.set_dialog_game_removal(removal);
            if removal {
                ui.set_removal_title(ctrl.removal_entry.0.clone().into());
                ui.set_removal_path(ctrl.removal_entry.1.clone().into());
                ui.set_removal_folder_label(t.t("native.installation_folder_adb878c9b0").into());
                ui.set_removal_safe_note(t.t("native.only_the_library_entry_will_be_removed_gam_cd41a1e6b7").into());
                let warning = if dialog.kind == "delete-files-confirm" && !dialog.busy && dialog.confirm.is_none() {
                    dialog.detail.clone()
                } else if dialog.kind == "remove" && dialog.danger.is_none() {
                    t.t("native.this_folder_could_not_be_verified_for_safe_0e2168afa1")
                } else {
                    t.t("native.the_installation_folder_and_its_verified_c_341a752634")
                };
                ui.set_removal_warning(warning.into());
            }
            ui.set_dialog_confirm_danger(dialog.kind == "delete-files-confirm");
            let deletion_checkbox=dialog.kind=="cancel-download" && dialog.danger.is_some();
            ui.set_dialog_delete_check_label(if deletion_checkbox {t.t("native.permanently_delete_this_incomplete_install_aec7847ea0").into()}else{Default::default()});
            ui.set_dialog_delete_checked(deletion_checkbox&&ctrl.cancel_delete_checked);
            let download_cancel=dialog.kind=="cancel-download";
            let delete_hint=deletion_checkbox && ctrl.cancel_delete_needs_confirmation && !dialog.busy;
            ui.set_dialog_progress_note(if download_cancel && dialog.busy {
                if ctrl.cancel_download_deleting && ctrl.cancel_delete_is_prepared() {t.t("native.checking_the_folder_before_deleting_downlo_4b2c723731").into()}
                else if ctrl.cancel_download_deleting {t.t("native.stopping_the_download_before_deleting_its_1c266b13ca").into()}
                else {t.t("native.cancelling_the_download_42eb523eea").into()}
            }else{Default::default()});
            ui.set_dialog_delete_hint(if delete_hint {t.t("native.tick_the_box_to_confirm_permanent_deletion_776cfc10ec").into()}else{Default::default()});
            ui.set_dialog_show_danger(dialog.danger.is_some());
            let manual_import = dialog.kind == "import-path";
            ui.set_dialog_import_path(manual_import);
            ui.set_dialog_confirm_enabled(!dialog.busy && (dialog.kind!="diagnostic-report"||ctrl.diagnostic_report_content_valid()) && (!manual_import || ctrl.import_path_valid())
                && ctrl.game_settings.as_ref().is_none_or(|draft| !draft.title.trim().is_empty() && ctrl.companion_note.is_empty()));
            ui.set_dialog_steam(matches!(dialog.kind.as_str(), "steam-preparing" | "steam-running"));
            // A VC++ operation can be cancelled, not dismissed while its prefix is owned.
            ui.set_dialog_busy(if dialog.kind=="vc-running"{!ctrl.can_cancel_vc()}else if matches!(dialog.kind.as_str(),"steam-preparing"|"steam-running"){!ctrl.can_cancel_steam()}else if dialog.kind=="runtime-import-running"{!ctrl.can_cancel_runtime_import()}else if dialog.kind=="save-import-running"{!ctrl.can_cancel_save_import()}else{dialog.busy});
            ui.set_dialog_open(!content_open);
        }
        None => { ui.set_dialog_open(false); ui.set_dialog_import_path(false); }
    }
    ui.set_install_content_open(content_open);
    ui.set_install_location_step(location_step);
    if content_open {
        ui.set_install_content_label(t.t("install.content").into());
        ui.set_install_location_label(t.text("Game library").into());
        if let Some((plan,content,_))=ctrl.install_content_selection() {
            let id=plan.text("rootProductId").unwrap_or("");
            let choice=plan.items("choices").iter().find(|r|r.text("contentId")==Some(content));
            ui.set_install_game(choice.and_then(|r|r.text("title")).or_else(||plan.text("title")).unwrap_or("").into());
            let art=if !id.is_empty() && ctrl.detail.open && ctrl.detail.product_id.eq_ignore_ascii_case(id) && ui.get_detail_hero_loaded() {
                Some(ui.get_detail_hero())
            } else {
                ui.get_library_rows().iter().find_map(|r|r.cards.iter().find(|c|c.product && c.loaded && c.key.eq_ignore_ascii_case(id)).map(|c|c.art))
                    .or_else(||ui.get_store_rows().iter().find_map(|r|r.cards.iter().find(|c|c.loaded && c.product_id.eq_ignore_ascii_case(id)).map(|c|c.art)))
            };
            ui.set_install_art(art.unwrap_or_default());
        }
    }
    if let Some((plan,content,selected))=ctrl.install_content_selection().filter(|_|content_open&&!location_step) {
        let mut rows=Vec::new();
        let package_sizes=|row:&Json| {
            let download=package_bytes(row,"downloadBytes");
            let installed=package_bytes(row,"installBytes");
            let size=|bytes:Option<f64>|bytes.map(snapshot::size_text).unwrap_or_else(||t.text("Unavailable"));
            // A catalog size can describe only a descriptor, not the payload it references.
            if download.is_some() && installed.is_none() {
                format!("{}: {} · {}",t.t("native.store_reports_864f5eebe7"),size(download),t.t("native.total_size_unavailable_dacfce1aa8"))
            } else {
                format!("{}: {} · {}: {}",t.text("Download"),size(download),t.text("Installed"),size(installed))
            }
        };
        let choices=plan.items("choices");
        if choices.len()>1 {
            for base in choices.iter() {
                if let (Some(id),Some(title))=(base.text("contentId"),base.text("title")) {
                    rows.push(crate::generated::InstallContentRow{content_id:format!("base:{id}").into(),title:title.into(),detail:package_sizes(base).into(),checked:id==content,enabled:true});
                }
            }
        }
        ui.set_install_base_count(if choices.len()==1 {1} else {rows.len() as i32});
        if let Some(base)=choices.iter().find(|r|r.text("contentId")==Some(content)) {
            if choices.len()==1 {
                let base_title=base.text("title").map(str::to_owned).unwrap_or_else(||t.t("ui.base_game"));
                rows.push(crate::generated::InstallContentRow{content_id:content.into(),title:format!("{} ({})",base_title,t.text("Required")).into(),detail:package_sizes(base).into(),checked:true,enabled:false});
            }
            for addon in base.items("addons") {
                let cid=addon.text("contentId").unwrap_or("");let checked=selected.iter().any(|s|s==cid);
                let enabled=addon.bool_or("installable",false)&&!cid.is_empty()&&(checked||selected.len()<32);
                let detail=if addon.bool_or("licenseOnly",false){t.text("No separate download. The game verifies this license.")}else{package_sizes(addon)};
                let addon_title=addon.text("title").map(str::to_owned).unwrap_or_else(||t.t("ui.add_on"));
                rows.push(crate::generated::InstallContentRow{content_id:cid.into(),title:addon_title.into(),detail:detail.into(),checked,enabled});
            }
        }
        if content.is_empty() {
            ui.set_dialog_detail(t.t("ui.choose_files_to_install_4a6019d").into());
            ui.set_dialog_confirm(t.t("ui.next_1ff57a2").into());
            ui.set_install_content_summary("".into());
            ui.set_install_content_items(sync_model(ui.get_install_content_items(),rows));
        } else {
            let (total,known)=ctrl.install_space();
            let mut summary=if let Some(bytes)=total {format!("{}: {}",t.text("Estimated disk space"),snapshot::size_text(bytes))}
                else if known>0.0 {format!("{}: {}",t.t("native.minimum_disk_space_01ea7ac940"),snapshot::size_text(known))}
                else {t.t("native.the_store_did_not_report_a_package_size_dc915816f8")};
            summary.push_str(&format!("\n{}: {}",t.text("Selected add-ons"),selected.len()));
            let mut detail=t.text("The base game is required. Only add-ons with current Store access and a matching PC package can be selected.");
            if let Some(note)=plan.text("addonsUnavailable"){detail.push_str(&format!("\n{}",t.text(note)));}
            ui.set_dialog_detail(detail.into());ui.set_install_content_summary(summary.into());
            ui.set_install_content_items(sync_model(ui.get_install_content_items(),rows));
        }
    }
    if content_open && location_step {
        let mut rows=Vec::new();
        let mut location_name=t.t("native.choose_a_library_c2f98126ed");
        let mut location_detail=String::new();
        if let Some((libraries,selected))=ctrl.install_library_selection(){
            for row in libraries.items("locations"){
                let id=row.text("id").unwrap_or("");
                let free=package_bytes(row,"availableBytes").map(snapshot::size_text).unwrap_or_else(||t.text("Unavailable"));
                let available=row.bool_or("available",false);
                let capacity=if available{format!("{}: {free}",t.text("Free space"))}else{t.t("offline.header")};
                let title=library_display_name(id, row.text("name"), &t);
                let detail=format!("{}\n{capacity}",row.text("path").unwrap_or(""));
                if id==selected {location_name=title.clone();location_detail=detail.clone();}
                rows.push(crate::generated::InstallContentRow{content_id:id.into(),title:title.into(),detail:detail.into(),checked:id==selected,enabled:available});
            }
        }
        ui.set_install_content_items(sync_model(ui.get_install_content_items(),rows));
        ui.set_install_location_name(location_name.into());
        ui.set_install_location_detail(location_detail.into());
        if !ui.get_dialog_show_confirm() {ui.set_dialog_confirm(t.t("ui.install_569ca49").into());}
        ui.set_install_content_summary(ctrl.dialog.as_ref().map(|d|d.detail.clone()).unwrap_or_default().into());
        ui.set_dialog_detail(t.text("Select a game library. Existing games and saves stay where they are.").into());
    }
    match &ctrl.picker {
        Some(picker) => {
            let options: Vec<crate::generated::MenuEntry> = picker
                .options
                .iter()
                .enumerate()
                .map(|(index, (key, label, checked))| crate::generated::MenuEntry {
                    key: key.clone().into(),
                    scope: picker.kind.as_str().into(),
                    label: label.clone().into(),
                    detail: Default::default(),
                    checked: *checked,
                    enabled: picker.enabled(key),
                    focus_id: if picker.enabled(key) { 4100 + index as i32 } else { 0 },
                })
                .collect();
            if !ui.get_picker_open() || ui.get_picker_options().row_count() == 0 {
                let initial = options.iter().find(|option| option.enabled && option.checked)
                    .or_else(|| options.iter().find(|option| option.enabled));
                ui.set_picker_focus_id(initial.map_or(4099, |option| option.focus_id));
            }
            ui.set_picker_steam(picker.kind.starts_with("steam-target:"));
            ui.set_picker_title(picker.title.clone().into());
            ui.set_picker_options(sync_control_rows(ui.get_picker_options(),options,|a,b| a.scope == b.scope && a.key == b.key));
            ui.set_picker_cancel(t.t("ui.cancel_19766ed").into());
            ui.set_picker_open(true);
        }
        None => ui.set_picker_open(false),
    }
}

/// The software backend otherwise blends the same image, tint and three
/// gradients on every scroll. Cache one opaque, already blurred backdrop.
pub(crate) struct Ambient {
    source: slint::Image,
    flat: slint::Image,
    size: (u32, u32),
}
impl Ambient {
    fn tinted_pixel(p: slint::Rgba8Pixel, fade: f32) -> slint::Rgb8Pixel {
        // Keep some of the artwork's colour without letting vivid covers overpower the ambient tint.
        let luma = 0.2126 * p.r as f32 + 0.7152 * p.g as f32 + 0.0722 * p.b as f32;
        let art = 0.09 * (p.a as f32 / 255.);
        let channel = |base: f32, tint: f32, value: u8| {
            let muted = luma + 0.32 * (value as f32 - luma);
            (base + fade * (0.32 * (tint - base) + art * (muted - base))).round() as u8
        };
        slint::Rgb8Pixel::new(channel(16., 52., p.r), channel(18., 119., p.g), channel(21., 76., p.b))
    }

    fn compose(ctrl: &mut Controller, ui: &App, source: slint::Image) -> Option<slint::Image> {
        let w = (ui.get_rendered_width() - if ui.get_narrow_sidebar() {82.} else {242.}).max(1.);
        let h = ui.get_rendered_height().max(1.);
        // The input blur is at most 640px. Match the window aspect, not the
        // artwork aspect, so the fades stay anchored at 49% and 58%.
        let scale = (800. / w.max(h)).min(1.);
        let (width, height) = ((w*scale).round().max(1.) as u32, (h*scale).round().max(1.) as u32);
        if let Some(cache) = &ctrl.ambient_cache {
            if cache.size == (width,height) && (cache.source == source
                || (cache.source.size().width == 0 && source.size().width == 0)) { return Some(cache.flat.clone()); }
        }
        // A profile may open before any artwork arrives. Cache a tint-only backdrop then.
        let pixels = if source.size().width == 0 { slint::SharedPixelBuffer::new(1, 1) } else { source.to_rgba8()? };
        let flat = slint::Image::from_rgb8(Self::render(pixels, width, height)?);
        ctrl.ambient_cache = Some(Self { source, flat:flat.clone(), size:(width,height) });
        Some(flat)
    }

    // The drawer is 440 logical pixels wide with a 1px border. Render only
    // on a cache miss, from the existing blur or a tint-only fallback.
    fn shelf(cache: &mut Option<Self>, source: slint::Image) -> slint::Image {
        // Slint's empty Image compares unequal even to another empty Image.
        if let Some(hit) = cache.as_ref().filter(|hit| hit.source == source
            || (hit.source.size().width == 0 && source.size().width == 0)) {
            return hit.flat.clone();
        }
        let width = 438;
        let height = 800;
        let rgb = source.to_rgba8().and_then(|src| Self::render(src, width, height))
            .unwrap_or_else(|| Self::render(slint::SharedPixelBuffer::new(1, 1), width, height).unwrap());
        // Software clipping alone does not round an image. Bake the top
        // corners into a fixed-height cap; Slint stretches only the body.
        let mut dst = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width, rgb.height());
        for (i, (out, p)) in dst.make_mut_slice().iter_mut().zip(rgb.as_slice()).enumerate() {
            let x = i as u32 % width;
            let y = i as u32 / width;
            let dx = (22.5 - x.min(width - 1 - x) as f32).max(0.);
            let dy = (22.5 - y as f32).max(0.);
            let alpha = if dx > 0. && dy > 0. { (23.5 - dx.hypot(dy)).clamp(0., 1.) } else { 1. };
            *out = slint::Rgba8Pixel::new(p.r, p.g, p.b, (255. * alpha).round() as u8);
        }
        let flat = slint::Image::from_rgba8(dst);
        *cache = Some(Self { source, flat: flat.clone(), size: (width,height) });
        flat
    }

    fn render(src: slint::SharedPixelBuffer<slint::Rgba8Pixel>, width: u32, height: u32)
        -> Option<slint::SharedPixelBuffer<slint::Rgb8Pixel>> {
        let (sw,sh) = (src.width() as f32, src.height() as f32);
        if sw == 0. || sh == 0. {return None;}
        let step = (sw / width as f32).min(sh / height as f32);
        let sample = |i:u32, span:u32, pixels:f32| ((pixels + (2.*i as f32+1.-span as f32)*step)*0.5).clamp(0.,pixels-1.) as usize;
        let columns: Vec<_> = (0..width).map(|x| {
            let edge = (x.min(width-1-x) as f32+0.5)/(width as f32*0.49);
            (sample(x,width,sw), 1. - (218./255.)*(1.-edge).max(0.))
        }).collect();
        let rows = (height as f32 * 0.58).ceil() as u32;
        let mut dst = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(width,rows);
        for (y,line) in dst.make_mut_slice().chunks_exact_mut(width as usize).enumerate() {
            let offset = sample(y as u32,height,sh) * src.width() as usize;
            let fade = (239./255.)*(1.-(y as f32+0.5)/rows as f32);
            for (pixel,&(x,side)) in line.iter_mut().zip(&columns) {
                *pixel = Self::tinted_pixel(src.as_slice()[offset+x], side * fade);
            }
        }
        Some(dst)
    }
}

#[test]
fn ambient_shelf_reuses_pixels_and_rounds_only_the_top() {
    let mut cache = None;
    let fallback = Ambient::shelf(&mut cache, Default::default());
    assert!(fallback == Ambient::shelf(&mut cache, Default::default()));
    let img = fallback.to_rgba8().unwrap();
    let pixels = img.as_slice();
    assert_eq!((pixels[0].a, pixels[437].a, pixels[219].a), (0,0,255));
    assert!(pixels[219].g > pixels[219].r && pixels[219].g > pixels[23].g);
    assert_eq!(*pixels.last().unwrap(), slint::Rgba8Pixel::new(16,18,21,255));
    let art = slint::Image::from_rgb8(slint::SharedPixelBuffer::new(2, 2));
    let next = Ambient::shelf(&mut cache, art.clone());
    assert!(fallback != next);
    assert!(next == Ambient::shelf(&mut cache, art));
}

#[test]
fn ambient_mutes_saturated_covers_and_fades_to_canvas() {
    use slint::{Rgb8Pixel as Rgb, Rgba8Pixel as Rgba};
    let mix = Ambient::tinted_pixel;
    assert_eq!(mix(Rgba::new(255, 0, 0, 255), 1.), Rgb::new(37, 52, 40));
    assert_eq!(mix(Rgba::new(0, 0, 255, 255), 1.), Rgb::new(27, 50, 45));
    assert_eq!(mix(Rgba::new(0, 255, 0, 0), 1.), Rgb::new(28, 50, 39));
    assert_eq!(mix(Rgba::new(255, 255, 255, 255), 0.), Rgb::new(16, 18, 21));
}

pub(crate) struct LibrarySource {
    slot: String,
    cover: Option<String>,
    alternate: Option<String>,
    product: Option<String>,
    // Keep the ID even after the metadata reply so the next batch cannot
    // evict a visible texture's only source and request it again forever.
    needs_metadata: bool,
}
impl LibrarySource {
    pub(crate) fn metadata_product(&self) -> Option<&String> {
        self.product.as_ref().filter(|_| self.needs_metadata)
    }
}

/// A viewport move changes textures, never the order, targets or input
/// generation. Release departing rows so scrolling can't bypass the LRU.
pub(crate) fn move_library_window(ctrl:&mut Controller, ui:&App, old:(usize,usize), new:(usize,usize)) {
    let rows = ui.get_library_rows();
    let columns = ui.get_library_columns().max(1) as usize;
    let mut sources = std::mem::take(&mut ctrl.library_sources);
    let scope = std::mem::take(&mut ctrl.library_art_scope);
    let visible = new.0..=new.1;
    if old != new && !ctrl.notifications_open {
        let urls = |(first, last): (usize,usize)| sources.iter().skip(first * columns)
            .take((last + 1 - first) * columns).flat_map(|s| [s.cover.as_deref(), s.alternate.as_deref()].into_iter().flatten());
        let mut departed: std::collections::HashSet<_> = urls(old).collect();
        for url in urls(new) { departed.remove(url); }
        ctrl.images().release_waiting_thumbs(&departed);
    }
    // Both endpoints are normally overscan. Give the middle (on-screen)
    // rows first claim on the bounded queue after a large jump.
    let order = (new.0+1..new.1).chain(std::iter::once(new.0)).chain((new.1 != new.0).then_some(new.1));
    for i in (old.0..=old.1).filter(|i| !visible.contains(i)).chain(order) {
        let Some(row) = rows.row_data(i) else { continue };
        for (j, mut card) in row.cards.iter().enumerate() {
            let Some(source) = sources.get_mut(i * columns + j) else {continue};
            let image = if visible.contains(&i) {library_art(ctrl,&scope,source)} else {None};
            let loaded = image.is_some();
            let art = image.unwrap_or_default();
            if card.loaded != loaded || card.art != art {
                card.loaded = loaded;
                card.art = art;
                row.cards.set_row_data(j,card);
            }
        }
    }
    ctrl.library_sources = sources;
    ctrl.library_art_scope = scope;
}

/// One Library card's artwork for the current account/market scope. A card
/// keeps its own previously ready texture while a changed preferred source
/// loads. Offscreen rows must not hold or touch LRU entries.
fn library_art(ctrl: &mut Controller, scope: &str, source: &mut LibrarySource) -> Option<slint::Image> {
    let Some(url) = source.cover.as_deref() else {
        return ctrl.images().slot_peek(&source.slot, scope, None);
    };
    let key = format!("nexus-thumb:{url}");
    let image = ctrl.images().slot_art(&source.slot, scope, Some(&key), true);
    let failed = ctrl.images().failed(&key);
    if image.is_some() && !failed { return image; }
    if source.alternate.is_none() {
        if let Some(id) = source.product.as_deref() {
            source.alternate = ctrl.library_alternate(id, url).map(str::to_owned);
            if failed && source.alternate.is_none() { ctrl.lookup_failed_library_cover(id); }
            source.needs_metadata |= failed || source.alternate.is_some();
        }
    }
    let Some(other) = source.alternate.as_deref() else { return image; };
    let other = format!("nexus-thumb:{other}");
    // Reuse an already decoded sibling while pending. Do not double the
    // request load: only start an alternate fetch after a terminal failure.
    if failed { ctrl.images().slot_art(&source.slot, scope, Some(&other), true) }
    else { ctrl.images().slot_peek(&source.slot, scope, Some(&other)) }
}

/// Library page (ui-inventory S-03). Views merge the installed snapshot games
/// with the account library page exactly like `AccountGames`.
fn paint_library(ctrl: &mut Controller, ui: &App, snapshot: &Json, games: &[GameVm], auth: &AuthVm) {
    if ctrl.page!="library" || ctrl.detail.open{return;}
    let t = ctrl.lang().clone();
    let state = ctrl.library.clone();
    // Artwork kept across a preferred-source change stays inside this account
    // and market, never a previous scope.
    let art_scope = format!(
        "{}\u{1}{}",
        SettingsVm::from_json(snapshot).market,
        auth.player.as_deref().or(auth.username.as_deref()).unwrap_or_default()
    );

    ui.set_library_scope(if state.recent { 1 } else if state.play_state == "installed" { 0 } else { 2 });
    ui.set_library_access(match state.kind.as_str() { "all" => 0, "owned" => 1, "gamepass" => 2, _ => 3 });
    ui.set_library_tabs(sync_control_rows(ui.get_library_tabs(), vec![t.t("ui.installed_f8b32f4").into(), t.t("native.recently_played_452ec9f553").into(), t.t("library.my_games").into()], PartialEq::eq));
    ui.set_library_chips(sync_control_rows(ui.get_library_chips(), vec![t.t("native.all_a52ace420f").into(), t.t("ui.owned_17b760c").into(), t.t("ui.game_pass_5c83b40").into()], PartialEq::eq));
    ui.set_library_expanded(state.expanded);
    ui.set_library_compact(state.compact);
    let order = state.effective_title_order();
    ui.set_library_alphabetical(order.is_some());
    ui.set_library_filters_label(t.t("library.filters").into());
    ui.set_library_large_label(t.t("library.large").into());
    ui.set_library_compact_label(t.t("library.compact").into());
    ui.set_library_order_label(t.t(match order {
        Some(TitleOrder::Ascending) => "library.alphabetical",
        Some(TitleOrder::Descending) => "library.reverse_alphabetical",
        None => "ui.sort_bec6903",
    }).into());
    ui.set_library_title(t.t("ui.my_library_d931dba").into());
    ui.set_library_manage_label(t.t("ui.manage_game_549ca46").into());
    ui.set_library_check_updates(t.t("ui.check_game_updates_11270a1").into());
    ui.set_library_stop_updates(if ctrl.game_update_stopping() { t.text("Stopping check…") } else { t.t("library.stop_update_check") }.into());
    ui.set_library_import_game(t.t("ui.import_game_692bcb8").into());
    ui.set_library_import_enabled(ctrl.can_import_game());
    ui.set_library_checking(ctrl.game_update_checking() || ctrl.game_update_stopping());
    ui.set_library_updates_enabled(ctrl.can_check_game_updates());
    ui.set_library_stop_updates_enabled(ctrl.can_stop_game_update_check());
    let kind_label = match state.kind.as_str() {
        "owned" => t.t("ui.owned_17b760c"),
        "gamepass" => t.t("ui.in_game_pass_69c8edf"),
        "other" => t.t("ui.other_access_542b2ae"),
        _ => t.t("ui.all_games_cf2bf15"),
    };
    let play_label = match state.play_state.as_str() {
        "installed" => t.t("ui.installed_f8b32f4"),
        "installable" => t.t("ui.ready_to_install_bda18b9"),
        _ => t.t("ui.all_states_f189411"),
    };
    let options=|kind:&str|ctrl.library_filter_options(kind).1.into_iter().map(|(_,label,_)|slint::SharedString::from(label)).collect();
    ui.set_library_access_options(sync_control_rows(ui.get_library_access_options(),options("library-access"),PartialEq::eq));
    ui.set_library_play_options(sync_control_rows(ui.get_library_play_options(),options("library-play"),PartialEq::eq));
    ui.set_library_sort_options(sync_control_rows(ui.get_library_sort_options(),options("library-sort"),PartialEq::eq));
    ui.set_library_access_label(t.t("ui.access_ec5ba0a").into());
    ui.set_library_access_value(kind_label.into());
    ui.set_library_play_label(t.t("ui.play_state_6f423d1").into());
    ui.set_library_play_value(play_label.into());
    ui.set_library_show_sort(!state.recent && state.kind == "gamepass" && state.expanded);
    ui.set_library_sort_label(t.t("ui.sort_bec6903").into());
    ui.set_library_sort_value(if state.sort.as_deref() == Some("recent-gamepass") { t.t("ui.recently_added_to_game_pass_0c69d8c") } else { t.t("ui.default_order_f44484d") }.into());
    ui.set_library_search_label(t.t("ui.search_49c266b").into());
    ui.set_library_search_placeholder(t.t("ui.search_your_games_17caf33").into());
    ui.set_library_query(state.query.clone().into());
    ui.set_library_refresh_label(t.t("ui.refresh_library_c628c56").into());
    let available = ctrl.library_available();
    let current = ctrl.library_page_current();
    let deferred = current && state.refresh_after_install;
    // A previous account's request must not mask local rows after sign-out.
    let loading = current && state.loading;
    ui.set_library_refresh_enabled(available && !loading && !deferred);
    ui.set_library_refresh_busy(loading);
    ui.set_library_busy(loading);
    ui.set_library_unavailable_note(
        if !available {
            if auth.running {
                t.t("ui.wait_for_sign_in_to_finish_621aaa0")
            } else if auth.stored == Some(false) {
                t.t("ui.sign_in_to_load_your_account_games_installed_gam_580df7e")
            } else {
                t.text("Account library is unavailable. Installed games remain available.")
            }
        } else if deferred {
            if ctrl.library_install_active() { t.t("native.library_refresh_pending_until_installation_647b864327") }
            else { t.t("native.library_will_refresh_after_you_close_the_g_43d422ab51") }
        } else {
            String::new()
        }
        .into(),
    );
    ui.set_library_error(if current { state.error.clone().unwrap_or_default() } else { String::new() }.into());
    let page = state.page.as_deref().filter(|_| current);
    ui.set_library_skipped_note(
        page
            .map(|page| {
                let skipped = page.int("skippedEntitlements").unwrap_or(0) + page.int("excludedEntitlements").unwrap_or(0);
                if skipped > 0 { t.t("ui.some_license_records_could_not_be_verified_and_w_8d3b7e0") } else { String::new() }
            })
            .unwrap_or_default()
            .into(),
    );
    ui.set_library_license_note(Default::default());
    ui.set_library_gamepass_note(Default::default());
    ui.set_library_load_more(t.t("ui.load_more_games_e0e4528").into());
    ui.set_library_loading_games(t.t("ui.loading_games_578df84").into());
    ui.set_library_searching_games(t.t("ui.searching_all_library_games_69f22cc").into());
    ui.set_library_has_more(!state.recent && !deferred && state.play_state != "installed" && page.and_then(|page| page.text("cursor")).is_some());
    let matches_title = crate::domain::util::library_title_filter(&state.query);
    let searching = ctrl.library_searching();
    ui.set_library_searching(searching);
    let page_width = ui.get_rendered_width();
    let content_width = page_width - if ui.get_narrow_sidebar() { 82.0 } else { 242.0 };
    let (inset, minimum) = if ui.get_narrow_page() { (18.0, 150.0) } else if page_width <= 1280.0 { (24.0, 160.0) } else { (38.0, 175.0) };
    let fit = |tile: f32| ((content_width - 2.0 * inset + 24.0) / (tile + 24.0)).floor().max(1.) as usize;
    let compact = fit(minimum).min(8);
    // At wide sizes both densities used to saturate at eight columns. Keep
    // the compact layout and reserve a real step even at rounding boundaries.
    let large = fit(if ui.get_narrow_page() { 182.0 } else { 225.0 }).min(6).min(compact.saturating_sub(1).max(1));
    let columns = if state.compact { compact } else { large };
    ui.set_library_columns(columns as i32);

    // Rows: installed games filtered by access + title, then account products
    // filtered by play state; all filtered by the query (source AccountGames).
    // Membership affects this filter only, never the direct access map, an
    // install decision or a different edition with the same title/offer.
    let access = page.and_then(|p| p.child("accessByProductId"));
    let members: std::collections::HashSet<_> = page.filter(|_| state.kind == "owned")
        .into_iter().flat_map(|p| p.items("products")).filter(|row| {
            row.text("access") == Some("bundle") && row.items("libraryBundleSources")
                .iter().filter_map(Json::as_str).any(|root| access.and_then(|a| a.text(root)) == Some("owned"))
        }).filter_map(|row| row.text("productId")).collect();
    let history = state.recent.then(|| ctrl.played_history());
    let local = ctrl.local_games();
    let ordered: Box<dyn Iterator<Item=&GameVm> + '_> = match history.as_ref() {
        Some(history) => Box::new(history.iter()),
        None => Box::new(local.alphabetical.iter().map(|&i| &games[i])),
    };
    let installed: Vec<_> = ordered
        .filter(|_| state.play_state != "installable")
        .filter(|game| state.kind == "all" || game.store_id.as_ref().is_some_and(|id| {
            let id = id.to_ascii_uppercase();
            access.and_then(|a| a.text(&id)) == Some(state.kind.as_str()) || members.contains(id.as_str())
        }))
        .filter(|game| matches_title(&game.title))
        .collect();
    let account_grid_product=library_grid_filter(games,&state.query,&state.play_state);
    let products: Vec<&Json> = page.filter(|_| !state.recent)
        .map(|page| {
            page.items("products")
                .iter()
                .filter(|product| account_grid_product(product))
                .collect()
        })
        .unwrap_or_default();

    // Each card keeps its own source so artwork is requested only after the
    // final order (including the recent-gamepass ranking) is known.
    let mut cards: Vec<(GameCard, LibrarySource)> = Vec::new();
    // Paging can put hundreds of products beside local games. Give each
    // index four separate slots, outside static controls such as Load more.
    let slots = |index: usize| 100_000 + 4 * index as i32;
    for (index, game) in installed.iter().enumerate() {
        let history_only = snapshot::xbox_recent_key(&game.id);
        // A history-only title can have a verified Store match without an
        // Xbox image. Reuse that exact product's public art, not its actions.
        let (cover, source) = ctrl.library_cover_source(game);
        let needs_metadata = source.is_some();
        let cover = cover.map(str::to_owned).or_else(|| history_only.then(|| ctrl.recent_hero(game,true)).flatten());
        let alternate = game.cover_data_url.as_ref().filter(|data| Some(*data) != cover.as_ref()).cloned();
        let slot = format!("game:{}", game.id);
        let update = snapshot.child("gameUpdates").and_then(|rows|rows.child(&game.id));
        let (status, tone) = match game.install_state.as_str() {
            _ if history_only => (String::new(), ""),
            "staged" => (t.t("native.installed_launch_unavailable_924ef27e33"), "amber"),
            "incomplete" => (t.t("ui.incomplete_75f33cd"), "amber"),
            _ if ctrl.update_pending(&game.id) => (t.t("ui.preparing_5d1fa38"), "progress"),
            _ if update.is_some_and(|u|u.flag("error")==Some(true) || u.text("error").is_some_and(|e| !e.is_empty())) => (t.text("Update check failed"), "amber"),
            _ if update.is_some_and(|u|u.flag("available")==Some(true)) => (t.t("ui.update_available_ff8b555"), "green"),
            _ => (String::new(), ""),
        };
        let menu = if history_only { 0 } else { slots(index) + 1 };
        cards.push((card_row(&game.id, &game.title, "", "", None, game.is_local_cover(), &status, tone, slots(index), menu),
            // Legacy installations can carry lowercase IDs. Normalize only
            // the public art key, never the game's identity or actions.
            LibrarySource { slot, cover, alternate, product: game.store_id.as_deref().map(str::to_ascii_uppercase), needs_metadata }));
    }
    for (index, product) in products.iter().enumerate() {
        let id = product.text("productId").unwrap_or("");
        let slot = format!("product:{id}");
        let title = product.text("title").unwrap_or("");
        let publisher = product.text("publisher").unwrap_or(id).to_string();
        let access = match product.text("access") {
            Some("owned") => t.t("ui.owned_17b760c"),
            Some("bundle") => t.t("native.owned_bundle_bea84e2c6f"),
            Some("gamepass") => t.t("ui.game_pass_5c83b40"),
            _ => t.t("ui.other_access_542b2ae"),
        };
        let installable = product.text("installability") == Some("supported");
        let queued = snapshot::product_install_queued(snapshot, id, product.text("installProductId"));
        let unsupported = product.text("installability") == Some("unsupported");
        let label = if unsupported { t.t("ui.store_page_9c667df") }
            else if queued { t.t("ui.in_install_queue_7c818f2") }
            else { String::new() };
        let mut row = card_row(id, title, &publisher, &access, None, false, &label, "", slots(index) + 2, 0);
        row.product = true;
        row.badge = if installable { "PC".into() } else if unsupported { t.t("ui.unsupported_5432465").to_uppercase().into() } else { Default::default() };
        row.badge_tone = if installable { "ok".into() } else { "warn".into() };
        // Installation lives on detail. Only unsupported titles retain a Store link.
        if unsupported && crate::core_entitlements::product_id(id) {
            row.action = label.into();
            row.action_enabled = true;
            row.action_id = slots(index) + 3;
        }
        let supplied = ["posterUrl", "squareUrl", "coverUrl", "heroUrl"].into_iter()
            .find_map(|key| product.text(key).filter(|url| !url.is_empty()));
        let cover = supplied.or_else(|| ctrl.cached_product_art(id, false)).or_else(|| ctrl.cached_product_art(id, true));
        let alternate = ["squareUrl", "coverUrl", "heroUrl"].into_iter().filter_map(|k| product.text(k))
            .find(|url| Some(*url) != cover && crate::images::is_store_art(url)).map(str::to_owned);
        cards.push((row, LibrarySource { slot, cover: cover.map(str::to_owned), alternate,
            product: Some(id.to_owned()), needs_metadata: supplied.is_none() }));
    }
    // Electron ranks the combined grid, not only the uninstalled products.
    // Stable sorting keeps its default relative order for unranked cards.
    if let Some(order) = state.title_order.filter(|_| !state.recent) {
        match order {
            TitleOrder::Ascending => cards.sort_by_cached_key(|entry| entry.0.title.to_lowercase()),
            TitleOrder::Descending => cards.sort_by_cached_key(|entry| std::cmp::Reverse(entry.0.title.to_lowercase())),
        }
    } else if !state.recent && state.kind == "gamepass" && state.sort.as_deref() == Some("recent-gamepass") {
        if let Some(page) = page {
            let ranks: std::collections::HashMap<_, _> = page.items("recentProductIds").iter().enumerate()
                .filter_map(|(index, id)| id.as_str().map(|id| (id.to_ascii_uppercase(), index)))
                .collect();
            let installed_ids: std::collections::HashMap<_, _> = installed.iter()
                .filter_map(|game| game.store_id.as_ref().map(|id| (game.id.as_str(), id.to_ascii_uppercase())))
                .collect();
            cards.sort_by_cached_key(|entry| {
                let row=&entry.0;
                (if row.product { ranks.get(&row.key.as_str().to_ascii_uppercase()).copied() }
                else { installed_ids.get(row.key.as_str()).and_then(|id| ranks.get(id)).copied() }).unwrap_or(usize::MAX)
            });
        }
    }
    // Artwork follows the final order, so the viewport window covers exactly the
    // rows on screen in every sort mode and offscreen rows queue nothing.
    let tasks = snapshot::active_downloads(snapshot);
    for (index, (row, source)) in cards.iter_mut().enumerate() {
        if let Some(task) = tasks.iter().find(|task| task.active() && task.kind.as_deref() != Some("content") &&
            (if row.product { task.product_id.eq_ignore_ascii_case(&row.key) } else { task.game_id.as_deref() == Some(row.key.as_str()) })) {
            let progress = task.progress.filter(|v| v.is_finite() && task.running()).map(|v|v.clamp(0.,100.));
            row.transfer_percent = progress.unwrap_or(-1.) as f32;
            row.status = progress.map(|v|format!("{v:.0}%"))
                .unwrap_or_else(||queue_status(&t,&task.status)).into();
            row.status_tone = "progress".into();
        }
        let visible = ctrl.library_art_visible(index / columns);
        let image = if visible { library_art(ctrl, &art_scope, source) } else { None };
        row.loaded = image.is_some();
        row.art = image.unwrap_or_default();
    }
    let (rows, sources): (Vec<GameCard>, Vec<_>) = cards.into_iter().unzip();
    ctrl.library_sources = sources;
    ctrl.library_art_scope = art_scope;
    let mut grouped: Vec<crate::generated::LibraryRow> = Vec::new();
    for (index, chunk) in rows.chunks(columns).enumerate() {
        let previous=ui.get_library_rows().row_data(index).map(|row|row.cards).unwrap_or_default();
        grouped.push(crate::generated::LibraryRow { index: index as i32, cards: sync_control_rows(previous,chunk.to_vec(),same_game_controls) });
    }
    ui.set_library_rows(sync_model(ui.get_library_rows(), grouped));
    let row_count = installed.len() + products.len();
    ui.set_library_count(if ui.get_library_has_more() || searching || loading || deferred || (current && state.error.is_some()) { String::new() }
        else { t.t_count("library.count", row_count as u64, &[]) }.into());
    ui.set_library_empty_note(
        if row_count == 0 && !loading && !searching && (!current || state.error.is_none()) {
            if ui.get_library_has_more() {
                t.t("ui.no_games_match_these_filters_in_the_loaded_resul_10d7834")
            } else {
                t.t("ui.no_games_match_these_filters_e0e0d54")
            }
        } else {
            String::new()
        }
        .into(),
    );
    ui.set_library_selected_game(state.selected.clone().unwrap_or_default().into());
}
