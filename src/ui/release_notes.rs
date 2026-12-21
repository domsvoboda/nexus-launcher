use crate::{
    controller::Controller,
    domain::json::{Fields, Json},
    generated::{App, NotesBlock, NotesFilter, NotesRow, NotesView},
    i18n::Lang,
    release_notes::{BlockKind, Release, Source},
    ui::models::{sync_control_rows, sync_model},
};

fn component(lang: &Lang, source: Source) -> String {
    match source {
        Source::Launcher => "Nexus Launcher".into(),
        Source::Backend => "Nexus Backend".into(),
        Source::Standard => lang.t("native.standard_runtime_f315959711"),
        Source::Cachy => lang.t("native.cachyos_runtime_81a5eb9b26"),
    }
}

pub(super) fn release_date(date: chrono::NaiveDate, lang: &Lang) -> String {
    let pattern = match lang.code() {
        "pl-PL" => "%d.%m.%Y",
        "cs" => "%-d. %-m. %Y",
        _ => "%b %-d, %Y",
    };
    date.format(pattern).to_string()
}

#[test]
fn release_date_keeps_original_offset() {
    let date = chrono::DateTime::parse_from_rfc3339("2026-02-01T00:01:00+09:00").unwrap();
    assert_eq!(release_date(date.date_naive(), &Lang::new("pl-PL")), "01.02.2026");
    assert_eq!(release_date(date.date_naive(), &Lang::new("en")), "Feb 1, 2026");
    assert_eq!(release_date(date.date_naive(), &Lang::new("cs")), "1. 2. 2026");
}

fn installed(
    release: &Release,
    snapshot: &Json,
    root: Option<&str>,
    launcher_version: &str,
) -> bool {
    match release.source {
        Source::Launcher => release.version == launcher_version && !release.prerelease,
        Source::Backend => {
            snapshot.flag("nativeBackendUnavailable") != Some(true)
                && snapshot.text("nativeBackendVersion") == Some(&release.version)
                && !release.prerelease
        }
        Source::Standard | Source::Cachy => {
            let family = release.source.component().strip_prefix("runtime-").unwrap();
            snapshot
                .child("runtime")
                .filter(|runtime| root.is_some() && runtime.text("root") == root)
                .is_some_and(|runtime| {
                    runtime.items("managedFamilies").iter().any(|row| {
                        row.text("id") == Some(family)
                            && row.text("version") == Some(&release.tag)
                            && row
                                .child("installed")
                                .is_some_and(|entry| entry.text("id") == Some(family))
                    })
                })
        }
    }
}

pub(crate) fn paint(ctrl: &Controller, ui: &App) {
    let lang = ctrl.lang();
    let history = &ctrl.release_notes;
    let selected = history.selected();
    let key = selected.map(Release::key).unwrap_or_default();
    let root = ctrl.runtime_import_root();
    let plan = crate::domain::snapshot::pending_component_plan(ctrl.snapshot())
        .or_else(|| ctrl.pending_backend_update());
    let badge = |entry: &Release| -> (String, bool) {
        if installed(
            entry,
            ctrl.snapshot(),
            root.as_deref(),
            env!("CARGO_PKG_VERSION"),
        ) {
            (lang.t("ui.installed_f8b32f4"), true)
        } else if plan.as_ref().is_some_and(|plan| {
            plan.items("items").iter().any(|row| {
                let target = match entry.source {
                    Source::Launcher | Source::Backend => &entry.version,
                    _ => &entry.tag,
                };
                row.text("id") == Some(entry.source.component())
                    && row.text("state") == Some("ready")
                    && row.text("targetVersion") == Some(target)
                    && (!entry.prerelease || row.text("channel") == Some("prerelease"))
            })
        }) {
            (lang.t("native.available_e674447337"), true)
        } else if entry.prerelease {
            (lang.t("native.pre_release_a90d2f735a"), false)
        } else {
            (String::new(), false)
        }
    };
    let date = |entry: &Release| release_date(entry.date.date_naive(), lang);
    let title = |entry: &Release| format!("{} {}", component(lang, entry.source), entry.version);
    let previous = ui.get_release_notes();
    let rows = sync_control_rows(
        previous.rows,
        history
            .visible()
            .enumerate()
            .map(|(i, entry)| {
                let runtime = matches!(entry.source, Source::Standard | Source::Cachy);
                NotesRow {
                    key: entry.key().into(),
                    title: if runtime {
                        component(lang, entry.source)
                    } else {
                        title(entry)
                    }
                    .into(),
                    version: if runtime {
                        entry.version.as_str().into()
                    } else {
                        Default::default()
                    },
                    detail: date(entry).into(),
                    focus_id: 6400 + i as i32,
                }
            })
            .collect(),
        |a, b| a.key == b.key,
    );
    let filters = sync_model(
        previous.filters,
        std::iter::once(None)
            .chain(Source::ALL.into_iter().map(Some))
            .enumerate()
            .map(|(i, source)| NotesFilter {
                key: source.map_or("all", Source::component).into(),
                label: match source {
                    None => lang.t("native.all_a52ace420f"),
                    Some(Source::Launcher) => lang.t("native.launcher_22614ace1a"),
                    Some(Source::Backend) => "Backend".into(),
                    Some(source) => component(lang, source),
                }
                .into(),
                focus_id: 6360 + i as i32,
                active: history.filter == source,
            })
            .collect(),
    );
    // Keep an unchanged markdown model mounted during snapshot paints and scrolling.
    let blocks = sync_model(
        previous.blocks,
        selected
            .into_iter()
            .flat_map(|entry| &entry.blocks)
            .map(|block| NotesBlock {
                text: block.text.as_str().into(),
                heading: block.kind == BlockKind::Heading,
                code: block.kind == BlockKind::Code,
            })
            .collect(),
    );
    let failed = Source::ALL
        .into_iter()
        .filter(|&source| history.failed(source))
        .map(|source| component(lang, source))
        .collect::<Vec<_>>();
    let warning = if failed.is_empty() {
        String::new()
    } else {
        format!(
            "{} {}",
            lang.t("native.couldn_t_refresh_f1b405d307"),
            failed.join(", ")
        )
    };
    let empty = if history.busy() {
        lang.t("native.loading_release_notes_bc94670163")
    } else if history.filter.is_some_and(|src| history.failed(src))
        || history.filter.is_none() && !failed.is_empty()
    {
        lang.t("native.release_notes_are_unavailable_try_refres_afa20b985d")
    } else {
        lang.t("native.no_releases_found_d8feb500a5")
    };
    let (badge_label, highlight_badge) = selected.map(badge).unwrap_or_default();
    ui.set_release_notes(NotesView {
        title: lang.t("native.what_s_new_135e912e89").into(),
        subtitle: lang
            .t("native.release_notes_for_nexus_launcher_backend_facdb140c7")
            .into(),
        releases_label: lang.t("native.releases_1a6f7cae06").into(),
        settings_label: lang.t("ui.settings_74a883a").into(),
        refresh_label: lang.t("offline.refresh").into(),
        github_label: lang.t("native.view_on_github_20672423d7").into(),
        missing: lang
            .t("native.no_release_notes_were_published_for_this_058dc705de")
            .into(),
        truncated: if selected.is_some_and(|entry| entry.truncated) {
            lang.t("native.these_notes_were_shortened_open_github_t_5aa30596cc")
            .into()
        } else {
            Default::default()
        },
        empty: empty.into(),
        warning: warning.into(),
        busy: history.busy(),
        rows,
        filters,
        blocks,
        selected: key.into(),
        compact_detail: history.compact_detail,
        entry_title: selected.map(title).unwrap_or_default().into(),
        entry_component: selected
            .map(|entry| component(lang, entry.source))
            .unwrap_or_default()
            .into(),
        entry_date: selected.map(date).unwrap_or_default().into(),
        badge: badge_label.into(),
        highlight_badge,
    });
}
