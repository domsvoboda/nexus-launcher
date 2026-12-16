//! Read-only release history. No release notes or links participate in update selection.
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use serde_json::Value;
use std::{
    io,
    sync::{atomic::AtomicBool, mpsc},
    thread,
};

const HISTORY_LIMIT: usize = 20;
const BODY_LIMIT: usize = 64 * 1024;
const METADATA_LIMIT: u64 = 2 * 1024 * 1024;
const BLOCK_LIMIT: usize = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Source {
    Launcher,
    Backend,
    Standard,
    Cachy,
}

impl Source {
    pub(crate) const ALL: [Self; 4] = [Self::Launcher, Self::Backend, Self::Standard, Self::Cachy];

    pub(crate) fn component(self) -> &'static str {
        match self {
            Self::Launcher => "launcher",
            Self::Backend => "backend",
            Self::Standard => "runtime-nexus",
            Self::Cachy => "runtime-nexus-cachyos",
        }
    }

    fn repository(self) -> &'static str {
        match self {
            Self::Launcher => "domsvoboda/nexus-launcher",
            Self::Backend => "domsvoboda/nexus-backend",
            Self::Standard => "domsvoboda/nexus-runtime",
            Self::Cachy => "domsvoboda/nexus-runtime-cachyos",
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Launcher => "native-v",
            Self::Backend => "nexus-backend-v",
            Self::Standard => "runtime-",
            Self::Cachy => "runtime-cachyos-",
        }
    }

    fn version(self, tag: &str) -> Option<&str> {
        let version = tag.strip_prefix(self.prefix())?;
        if tag.len() > 128
            || !version.starts_with(|c: char| c.is_ascii_digit())
            || !version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return None;
        }
        Some(version)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BlockKind {
    Text,
    Heading,
    Code,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Block {
    pub kind: BlockKind,
    pub text: String,
}

fn clean(s: &str) -> String {
    s.chars().filter(|&ch| (!ch.is_control() || matches!(ch, '\n' | '\t'))
        && !matches!(ch, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).collect()
}

fn markdown(body: &str) -> (Vec<Block>, bool) {
    fn flush(blocks: &mut Vec<Block>, buffer: &mut String, kind: BlockKind) {
        let text = clean(buffer.trim());
        if !text.trim().is_empty() {
            blocks.push(Block { kind, text });
        }
        buffer.clear();
    }
    let mut buffer = String::new();
    let mut blocks = Vec::new();
    let mut kind = BlockKind::Text;
    let mut lists = Vec::new();
    let end = body.floor_char_boundary(BODY_LIMIT.min(body.len()));
    let mut truncated = end < body.len();
    for event in Parser::new_ext(&body[..end], Options::ENABLE_GFM) {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                flush(&mut blocks, &mut buffer, kind);
                kind = BlockKind::Heading;
            }
            Event::Start(Tag::CodeBlock(_)) => {
                flush(&mut blocks, &mut buffer, kind);
                kind = BlockKind::Code;
            }
            Event::Start(Tag::List(number)) => {
                flush(&mut blocks, &mut buffer, kind);
                lists.push(number);
            }
            Event::Start(Tag::Item) => {
                flush(&mut blocks, &mut buffer, kind);
                match lists.last_mut() {
                    Some(Some(n)) => {
                        buffer.push_str(&format!("{n}. "));
                        *n = n.saturating_add(1);
                    }
                    _ => buffer.push_str("• "),
                }
            }
            Event::Text(text) | Event::Code(text) => buffer.push_str(&text),
            Event::SoftBreak => buffer.push(' '),
            Event::HardBreak => buffer.push('\n'),
            Event::End(TagEnd::Paragraph | TagEnd::Item) => flush(&mut blocks, &mut buffer, kind),
            Event::End(TagEnd::Heading(_) | TagEnd::CodeBlock) => {
                flush(&mut blocks, &mut buffer, kind);
                kind = BlockKind::Text;
            }
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            // Link labels and image alt text are just text; destinations and HTML are never used.
            _ => {}
        }
        if blocks.len() >= BLOCK_LIMIT {
            truncated = true;
            break;
        }
    }
    if blocks.len() < BLOCK_LIMIT {
        flush(&mut blocks, &mut buffer, kind);
    }
    (blocks, truncated)
}

#[derive(Debug)]
pub(crate) struct Release {
    pub source: Source,
    pub tag: String,
    pub version: String,
    pub date: chrono::DateTime<chrono::FixedOffset>,
    pub prerelease: bool,
    pub blocks: Vec<Block>,
    pub truncated: bool,
}

impl Release {
    pub(crate) fn key(&self) -> String {
        format!("{}:{}", self.source.component(), self.tag)
    }
    pub(crate) fn public_url(&self) -> String {
        format!(
            "https://github.com/{}/releases/tag/{}",
            self.source.repository(),
            self.tag
        )
    }
}

fn parse(source: Source, bytes: &[u8]) -> io::Result<Vec<Release>> {
    let values: Value = serde_json::from_slice(bytes)?;
    let rows = values
        .as_array()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Expected a list of releases"))?;
    let mut seen = std::collections::HashSet::new();
    let mut entries: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            if row["draft"].as_bool() != Some(false) {
                return None;
            }
            let prerelease = row["prerelease"].as_bool()?;
            let tag = row["tag_name"].as_str()?;
            let version = source.version(tag)?;
            let date = chrono::DateTime::parse_from_rfc3339(row["published_at"].as_str()?).ok()?;
            if !seen.insert(tag) {
                return None;
            }
            let (blocks, truncated) = markdown(row["body"].as_str().unwrap_or_default());
            Some(Release {
                source,
                tag: tag.into(),
                version: version.into(),
                date,
                prerelease,
                blocks,
                truncated,
            })
        })
        .collect();
    entries.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.tag.cmp(&b.tag)));
    entries.truncate(HISTORY_LIMIT);
    Ok(entries)
}

type FeedResult = (Source, io::Result<Vec<Release>>);

#[derive(Default)]
pub(crate) struct History {
    entries: Vec<Release>,
    failed: Vec<Source>,
    request: Option<mpsc::Receiver<FeedResult>>,
    pending: Vec<Source>,
    started: bool,
    pub filter: Option<Source>,
    pub selection: String,
    pub compact_detail: bool,
}

impl History {
    pub(crate) fn refresh(&mut self, force: bool) {
        if self.request.is_some() || self.started && !force {
            return;
        }
        self.started = true;
        self.failed.clear();
        let (send, receive) = mpsc::channel();
        self.request = Some(receive);
        self.pending.clear();
        for source in Source::ALL {
            let send = send.clone();
            let spawn = thread::Builder::new()
                .name("nexus-release-notes".into())
                .spawn(move || {
                    let url = format!(
                        "https://api.github.com/repos/{}/releases?per_page=30",
                        source.repository()
                    );
                    let result = crate::core_components::fetch(
                        &url,
                        METADATA_LIMIT,
                        &AtomicBool::new(false),
                    )
                    .and_then(|bytes| parse(source, &bytes));
                    let _ = send.send((source, result));
                });
            match spawn {
                Ok(_) => self.pending.push(source),
                Err(_) => self.failed.push(source),
            }
        }
        if self.pending.is_empty() {
            self.request = None;
        }
    }

    pub(crate) fn poll(&mut self) -> bool {
        let Some(rx) = &self.request else {
            return false;
        };
        let mut results = Vec::new();
        let disconnected = loop {
            match rx.try_recv() {
                Ok(result) => results.push(result),
                Err(mpsc::TryRecvError::Disconnected) => break true,
                Err(mpsc::TryRecvError::Empty) => break false,
            }
        };
        let changed = !results.is_empty() || disconnected;
        for (source, result) in results {
            self.pending.retain(|pending| *pending != source);
            self.accept(source, result);
        }
        if disconnected {
            self.failed.append(&mut self.pending);
        }
        if self.pending.is_empty() {
            self.request = None;
        }
        changed
    }

    fn accept(&mut self, source: Source, result: io::Result<Vec<Release>>) {
        match result {
            Ok(entries) => {
                self.entries.retain(|entry| entry.source != source);
                self.entries.extend(entries);
                self.entries
                    .sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.tag.cmp(&b.tag)));
            }
            Err(_) => self.failed.push(source),
        }
    }

    pub(crate) fn busy(&self) -> bool {
        self.request.is_some()
    }
    pub(crate) fn failed(&self, source: Source) -> bool {
        self.failed.contains(&source)
    }
    pub(crate) fn visible(&self) -> impl Iterator<Item = &Release> {
        self.entries
            .iter()
            .filter(|entry| self.filter.is_none_or(|source| entry.source == source))
    }
    pub(crate) fn selected(&self) -> Option<&Release> {
        self.visible()
            .find(|entry| entry.key() == self.selection)
            .or_else(|| self.visible().next())
    }
    pub(crate) fn select(&mut self, key: &str) {
        if self.visible().any(|entry| entry.key() == key) {
            self.selection = key.into();
            self.compact_detail = true;
        }
    }
    pub(crate) fn set_filter(&mut self, key: &str) {
        let next = if key == "all" {
            None
        } else if let Some(source) = Source::ALL.into_iter().find(|s| s.component() == key) {
            Some(source)
        } else {
            return;
        };
        self.filter = next;
        self.selection.clear();
        self.compact_detail = false;
    }
    #[cfg(test)]
    pub(crate) fn fixture(&mut self, source: Source, bytes: &[u8]) {
        self.started = true;
        self.accept(source, parse(source, bytes));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(tag: &str, body: &str) -> Value {
        json!({"tag_name":tag,"draft":false,"prerelease":false,"published_at":"2026-12-14T18:53:02Z","body":body,
            "html_url":"https://unrelated.invalid/replacement"})
    }

    #[test]
    fn exact_feeds_keep_only_public_nexus_tags_and_construct_links() {
        let mut draft = row("native-v9.0.0", "Draft");
        draft["draft"] = true.into();
        let mut preview = row("native-v0.7.0-rc1", "Preview");
        preview["prerelease"] = true.into();
        let bytes = serde_json::to_vec(&json!([
            draft,
            preview,
            row("v0.5.1", "Electron"),
            row("native-v0.7/extra", "Bad path"),
            row("native-v0.6.1", "Hello"),
            row("native-v0.6.1", "Duplicate")
        ]))
        .unwrap();
        let rows = parse(Source::Launcher, &bytes).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].public_url(),
            "https://github.com/domsvoboda/nexus-launcher/releases/tag/native-v0.6.1"
        );
        assert!(rows[1].prerelease);
        assert!(Source::Standard
            .version("runtime-cachyos-11.0-g123")
            .is_none());
        assert!(Source::Cachy.version("runtime-11.0-g123").is_none());
        assert!(Source::Backend.version("backend-v0.2.21").is_none());
    }

    #[test]
    fn markdown_uses_native_blocks_but_never_html_or_destinations() {
        let (blocks, truncated) = markdown("## Fixed\n\n- **Startup** on Linux\n- [A link](https://ignored.invalid/)\n\n<div>Do not display</div>\n\n```sh\nexample\n```");
        assert!(!truncated);
        assert_eq!(
            blocks,
            vec![
                Block {
                    kind: BlockKind::Heading,
                    text: "Fixed".into()
                },
                Block {
                    kind: BlockKind::Text,
                    text: "• Startup on Linux".into()
                },
                Block {
                    kind: BlockKind::Text,
                    text: "• A link".into()
                },
                Block {
                    kind: BlockKind::Code,
                    text: "example".into()
                }
            ]
        );
        assert!(markdown(&"🟢".repeat(BODY_LIMIT)).1);
        assert!(markdown(&"- note\n".repeat(BLOCK_LIMIT + 10)).1);
    }

    #[test]
    fn a_failed_refresh_keeps_the_last_successful_feed_and_filter() {
        let mut view = History::default();
        view.fixture(
            Source::Backend,
            &serde_json::to_vec(&json!([row("nexus-backend-v0.2.21", "Backend")])).unwrap(),
        );
        view.fixture(
            Source::Launcher,
            &serde_json::to_vec(&json!([row("native-v0.6.1", "Launcher")])).unwrap(),
        );
        view.set_filter("backend");
        view.select("backend:nexus-backend-v0.2.21");
        view.accept(Source::Backend, Err(io::ErrorKind::TimedOut.into()));
        assert!(view.failed(Source::Backend));
        assert_eq!(view.selected().unwrap().tag, "nexus-backend-v0.2.21");
        view.set_filter("runtime-nexus-cachyos");
        assert!(view.selected().is_none());
        assert!(!view.compact_detail);
    }

    #[test]
    #[ignore = "uses the public GitHub release endpoints"]
    fn public_release_notes_feeds_load() {
        let mut history = History::default();
        history.refresh(false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
        while history.busy() && std::time::Instant::now() < deadline {
            history.poll();
            thread::sleep(std::time::Duration::from_millis(40));
        }
        assert!(
            !history.busy() && history.failed.is_empty(),
            "failed: {:?}",
            history.failed
        );
        for source in Source::ALL {
            assert!(
                history
                    .entries
                    .iter()
                    .any(|entry| entry.source == source && !entry.blocks.is_empty()),
                "missing {source:?}"
            );
        }
    }
}
