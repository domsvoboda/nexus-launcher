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
        Source::Standard => lang.text_cs("Standard Runtime", "Standardní runtime"),
        Source::Cachy => lang.text_cs("CachyOS Runtime", "Runtime CachyOS"),
    }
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
            (lang.text_cs("Installed", "Nainstalováno"), true)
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
            (lang.text_cs("Available", "Dostupné"), true)
        } else if entry.prerelease {
            (lang.text_cs("Pre-release", "Předběžné vydání"), false)
        } else {
            (String::new(), false)
        }
    };
    let date = |entry: &Release| {
        if lang.code() == "cs" {
            entry.date.format("%-d. %-m. %Y").to_string()
        } else {
            entry.date.format("%b %-d, %Y").to_string()
        }
    };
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
                    None => lang.text_cs("All", "Vše"),
                    Some(Source::Launcher) => lang.text_cs("Launcher", "Launcher"),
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
            lang.text_cs("Couldn't refresh:", "Nepodařilo se obnovit:"),
            failed.join(", ")
        )
    };
    let empty = if history.busy() {
        lang.text_cs(
            "Loading release notes...",
            "Načítají se poznámky k vydáním…",
        )
    } else if history.filter.is_some_and(|src| history.failed(src))
        || history.filter.is_none() && !failed.is_empty()
    {
        lang.text_cs(
            "Release notes are unavailable. Try refreshing.",
            "Poznámky k vydáním nejsou dostupné. Zkus je obnovit.",
        )
    } else {
        lang.text_cs("No releases found.", "Žádná vydání nebyla nalezena.")
    };
    let (badge_label, highlight_badge) = selected.map(badge).unwrap_or_default();
    ui.set_release_notes(NotesView {
        title: lang.text_cs("What's new", "Co je nového").into(),
        subtitle: lang
            .text_cs(
                "Release notes for Nexus Launcher, Backend, and Runtime.",
                "Poznámky k vydáním launcheru, backendu a runtime Nexus.",
            )
            .into(),
        releases_label: lang.text_cs("Releases", "Vydání").into(),
        settings_label: lang.t("ui.settings_74a883a").into(),
        refresh_label: lang.text_cs("Refresh", "Obnovit").into(),
        github_label: lang.text_cs("View on GitHub", "Zobrazit na GitHubu").into(),
        missing: lang
            .text_cs(
                "No release notes were published for this version.",
                "Pro tuto verzi nebyly zveřejněny poznámky k vydání.",
            )
            .into(),
        truncated: if selected.is_some_and(|entry| entry.truncated) {
            lang.text_cs(
                "These notes were shortened. Open GitHub to read the full text.",
                "Tyto poznámky byly zkráceny. Celý text najdeš na GitHubu.",
            )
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
