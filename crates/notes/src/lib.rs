//! arke-notes: release notes in English, Traditional and Simplified Chinese, the changeset format
//! and the `CHANGELOG*.md` files. Shared by xtask (which writes them) and Arke's What's new page
//! (`crates/app/src/whats_new.rs`, which reads them), so both agree on the format.
//!
//! A changeset is English first, then a block per translation:
//!
//! ```md
//! ---
//! default: minor
//! ---
//!
//! Tabs can be reordered by dragging
//!
//! <!-- zh-TW -->
//! 分頁可以拖曳排序
//!
//! <!-- zh-CN -->
//! 标签页可以拖动排序
//! ```
//!
//! A change can be one of its version's highlights, a card at the top of What's new: the front
//! matter gives its place (`highlight: 1` to `4`) and, optionally, its picture (`media: name`, the
//! files `.changeset/media/<name>.webp` and `<name>-dark.webp`), and each language block starts
//! with the card's title as a `# Title` line. The title is the card's only; the changelog keeps the text alone,
//! plus a `### Highlights` section at the top of the version ([`section`]).

use std::fmt::Write as _;

/// Languages of the notes. English is the source and the fallback.
pub const LANGS: [&str; 3] = ["en", "zh-TW", "zh-CN"];

/// How big a change is, as in semver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bump {
    /// A fix.
    Patch,
    /// A feature.
    Minor,
    /// A breaking change.
    Major,
}

impl Bump {
    /// Reads `patch`, `minor` or `major`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "patch" => Some(Self::Patch),
            "minor" => Some(Self::Minor),
            "major" => Some(Self::Major),
            _ => None,
        }
    }

    /// The word [`Self::parse`] reads.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Patch => "patch",
            Self::Minor => "minor",
            Self::Major => "major",
        }
    }

    /// Changelog heading for this kind of change.
    pub fn heading(self, lang: &str) -> &'static str {
        match (self, lang) {
            (Self::Major, "zh-TW") => "重大變更",
            (Self::Major, "zh-CN") => "重大变更",
            (Self::Major, _) => "Breaking changes",
            (Self::Minor, "zh-TW" | "zh-CN") => "新功能",
            (Self::Minor, _) => "Features",
            (Self::Patch, "zh-TW") => "修正",
            (Self::Patch, "zh-CN") => "修复",
            (Self::Patch, _) => "Fixes",
        }
    }
}

/// Front matter key of a highlight's place among its version's cards (`highlight: 1`).
pub const HIGHLIGHT_KEY: &str = "highlight";
/// Front matter key of a highlight's picture (`media: top-layout`).
pub const MEDIA_KEY: &str = "media";
/// The most highlights a version has.
pub const MAX_HIGHLIGHTS: u8 = 4;

/// One changeset: its bump and its text in each language it was written in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeText {
    /// How big the change is.
    pub bump: Bump,
    /// Its place among the version's highlights (1 first), or `None` for an ordinary change.
    pub highlight: Option<u8>,
    /// The name of its picture (`.changeset/media/<name>.webp`, `<name>-dark.webp`), if any.
    pub media: Option<String>,
    /// `(language, text)`, English first.
    texts: Vec<(String, String)>,
    /// `(language, card title)`: the `# Title` lines.
    titles: Vec<(String, String)>,
}

impl ChangeText {
    /// Reads `---\ndefault: minor\n---\ntext`; with several packages the largest bump wins.
    /// `highlight` and `media` in the front matter aren't packages: they never bump a version.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
        let rest = text.strip_prefix("---\n")?;
        let (front, body) = rest.split_once("\n---")?;
        let mut bump = None;
        let mut highlight = None;
        let mut media = None;
        for (key, value) in front.lines().filter_map(|l| l.split_once(':')) {
            // A `#` starts a comment, as in YAML.
            let value = value.split('#').next().unwrap_or_default().trim();
            let value = value.trim_matches(['"', '\'']);
            match key.trim() {
                HIGHLIGHT_KEY => highlight = value.parse::<u8>().ok(),
                MEDIA_KEY => media = (!value.is_empty()).then(|| value.to_string()),
                _ => bump = bump.max(Bump::parse(value)),
            }
        }
        let bump = bump?;
        let mut texts: Vec<(String, String)> = vec![("en".into(), String::new())];
        for line in body.trim_start_matches('-').lines() {
            if let Some(lang) = marker(line) {
                texts.push((lang.into(), String::new()));
            } else if let Some((_, text)) = texts.last_mut() {
                text.push_str(line);
                text.push('\n');
            }
        }
        let mut titles = Vec::new();
        for (lang, text) in &mut texts {
            let trimmed = text.trim();
            *text = match trimmed.strip_prefix("# ") {
                Some(after_hash) => {
                    let (title, rest) = after_hash.split_once('\n').unwrap_or((after_hash, ""));
                    if !title.trim().is_empty() {
                        titles.push((lang.clone(), title.trim().to_string()));
                    }
                    rest.trim().to_string()
                }
                None => trimmed.to_string(),
            };
        }
        texts.retain(|(lang, text)| lang == "en" || !text.is_empty());
        Some(Self {
            bump,
            highlight,
            media,
            texts,
            titles,
        })
    }

    /// The card title in `lang`, or the English one when it wasn't translated; `None` without
    /// any.
    pub fn title(&self, lang: &str) -> Option<&str> {
        self.titles
            .iter()
            .find(|(l, _)| l == lang)
            .or_else(|| self.titles.iter().find(|(l, _)| l == "en"))
            .map(|(_, t)| t.as_str())
    }

    /// Whether the card title was written in `lang`.
    pub fn has_title(&self, lang: &str) -> bool {
        self.titles.iter().any(|(l, _)| l == lang)
    }

    /// The text in `lang`, or the English one when it wasn't translated.
    pub fn text(&self, lang: &str) -> &str {
        self.texts
            .iter()
            .find(|(l, _)| l == lang)
            .or_else(|| self.texts.first())
            .map_or("", |(_, t)| t.as_str())
    }

    /// Whether the change was written in `lang`.
    pub fn has(&self, lang: &str) -> bool {
        self.texts.iter().any(|(l, t)| l == lang && !t.is_empty())
    }

    /// The changeset file's contents.
    pub fn to_file(bump: Bump, texts: &[(&str, &str)]) -> String {
        Self::to_file_highlighted(bump, None, None, texts)
    }

    /// The changeset file's contents for a change that may be one of the highlights, at place
    /// `highlight`, with the picture named `media`.
    pub fn to_file_highlighted(
        bump: Bump,
        highlight: Option<u8>,
        media: Option<&str>,
        texts: &[(&str, &str)],
    ) -> String {
        let mut out = format!("---\ndefault: {}\n", bump.name());
        if let Some(place) = highlight {
            let _ = writeln!(out, "{HIGHLIGHT_KEY}: {place}");
        }
        if let Some(media) = media {
            let _ = writeln!(out, "{MEDIA_KEY}: {media}");
        }
        out.push_str("---\n");
        for (lang, text) in texts {
            if *lang != "en" {
                let _ = write!(out, "\n<!-- {lang} -->");
            }
            let _ = write!(out, "\n{}\n", text.trim());
        }
        out
    }
}

/// `<!-- zh-TW -->` starts the Traditional Chinese text.
fn marker(line: &str) -> Option<&'static str> {
    let inner = line
        .trim()
        .strip_prefix("<!--")?
        .strip_suffix("-->")?
        .trim();
    LANGS[1..].iter().copied().find(|l| *l == inner)
}

/// File name of the changelog in `lang`.
pub fn changelog_file(lang: &str) -> &'static str {
    match lang {
        "zh-TW" => "CHANGELOG.zh-TW.md",
        "zh-CN" => "CHANGELOG.zh-CN.md",
        _ => "CHANGELOG.md",
    }
}

/// What a new changelog in `lang` starts with.
pub fn changelog_header(lang: &str) -> &'static str {
    match lang {
        "zh-TW" => {
            "# 更新紀錄\n\n由 `cargo xtask version` 從 `.changeset/` 的檔案產生；英文版是 [CHANGELOG.md](CHANGELOG.md)。\n\n"
        }
        "zh-CN" => {
            "# 更新日志\n\n由 `cargo xtask version` 根据 `.changeset/` 中的文件生成；英文版是 [CHANGELOG.md](CHANGELOG.md)。\n\n"
        }
        _ => {
            "# Changelog\n\nGenerated by `cargo xtask version` from the files in `.changeset/`.\n\n"
        }
    }
}

/// The heading of a version's highlights in `lang`.
pub fn highlights_heading(lang: &str) -> &'static str {
    match lang {
        "zh-TW" => "重點",
        "zh-CN" => "重点",
        _ => "Highlights",
    }
}

/// Whether `heading` is the highlights' heading, in any language (the GitHub release is English
/// whatever language Arke shows).
pub fn is_highlights_heading(heading: &str) -> bool {
    LANGS
        .iter()
        .any(|l| highlights_heading(l) == heading.trim())
}

/// What goes between a highlight's title and its text in `lang`.
fn title_separator(lang: &str) -> &'static str {
    match lang {
        "zh-TW" | "zh-CN" => "：",
        _ => ": ",
    }
}

/// A highlight's line in the changelog: `- **Title**: text`, wrapped lines indented, and its
/// picture named at the end in a comment the web page doesn't show (`<!-- media: name -->`).
fn highlight_line(change: &ChangeText, lang: &str) -> String {
    let mut lines = change.text(lang).lines();
    let first = lines.next().unwrap_or_default();
    let mut out = match change.title(lang) {
        Some(title) => format!("- **{title}**{}{first}", title_separator(lang)),
        None => format!("- {first}"),
    };
    for line in lines {
        let _ = write!(out, "\n  {line}");
    }
    if let Some(media) = &change.media {
        let _ = write!(out, " <!-- {MEDIA_KEY}: {media} -->");
    }
    out.push('\n');
    out
}

/// `changes` grouped by major, minor and patch, in `lang`, after the highlights (in their order)
/// when there are any. A highlight is listed in its group too: the changelog stays complete
/// without the cards.
pub fn section(changes: &[&ChangeText], lang: &str) -> String {
    let mut out = String::new();
    let mut highlights: Vec<&&ChangeText> =
        changes.iter().filter(|c| c.highlight.is_some()).collect();
    // Stable: two at the same place keep the order of their files.
    highlights.sort_by_key(|c| c.highlight);
    if !highlights.is_empty() {
        let _ = write!(out, "### {}\n\n", highlights_heading(lang));
        for c in highlights {
            out.push_str(&highlight_line(c, lang));
        }
        out.push('\n');
    }
    for bump in [Bump::Major, Bump::Minor, Bump::Patch] {
        let items: Vec<&&ChangeText> = changes.iter().filter(|c| c.bump == bump).collect();
        if items.is_empty() {
            continue;
        }
        let _ = write!(out, "### {}\n\n", bump.heading(lang));
        for c in items {
            let mut lines = c.text(lang).lines();
            let _ = writeln!(out, "- {}", lines.next().unwrap_or_default());
            for line in lines {
                let _ = writeln!(out, "  {line}");
            }
        }
        out.push('\n');
    }
    out.trim_end().to_string()
}

/// One version in a changelog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Its version, as in the heading (`0.10.2`).
    pub version: String,
    /// Its release date, if the heading has one.
    pub date: Option<String>,
    /// Its notes.
    pub blocks: Vec<Block>,
}

/// A piece of a version's notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// `### Features`
    Heading(String),
    /// `- item`, continuation lines joined
    Item(String),
    /// Any other paragraph
    Text(String),
}

/// The versions in a changelog, newest first as written: `## 0.3.0 (2026-11-13)` sections.
pub fn parse_changelog(md: &str) -> Vec<Release> {
    let md = md.replace("\r\n", "\n");
    let mut out = Vec::new();
    for part in md.split("\n## ").skip(1) {
        let (head, body) = part.split_once('\n').unwrap_or((part, ""));
        let (version, date) = match head.split_once(" (") {
            Some((v, d)) => (v.trim(), Some(d.trim_end_matches(')').trim().to_string())),
            None => (head.trim(), None),
        };
        out.push(Release {
            version: version.to_string(),
            date,
            blocks: parse_blocks(body),
        });
    }
    out
}

/// Headings, items and paragraphs of a notes body (a changelog section or a GitHub release).
pub fn parse_blocks(body: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    // Whether the last block can take a continuation line.
    let mut open = false;
    for line in body.replace("\r\n", "\n").lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            open = false;
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("### ") {
            out.push(Block::Heading(h.trim().to_string()));
            open = false;
        } else if let Some(item) = trimmed.strip_prefix("- ") {
            out.push(Block::Item(item.trim().to_string()));
            open = true;
        } else if open && let Some(Block::Item(text) | Block::Text(text)) = out.last_mut() {
            join(text, trimmed);
        } else {
            out.push(Block::Text(trimmed.to_string()));
            open = true;
        }
    }
    out
}

/// Appends a wrapped line: a space between words, nothing between CJK characters.
fn join(text: &mut String, line: &str) {
    let ascii_edge = text.chars().last().is_some_and(|c| c.is_ascii())
        || line.starts_with(|c: char| c.is_ascii());
    if ascii_edge {
        text.push(' ');
    }
    text.push_str(line);
}

/// One of a version's highlights, read back from its changelog line (see [`section`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Highlight {
    /// The card's title (empty when the line has none).
    pub title: String,
    /// What it says, as the change's own line in the changelog says it.
    pub text: String,
    /// The name of its picture, if it has one.
    pub media: Option<String>,
}

/// `text` without its HTML comments (trimmed when it had any), and what each comment said.
fn without_comments(text: &str) -> (String, Vec<&str>) {
    if !text.contains("<!--") {
        return (text.to_string(), Vec::new());
    }
    let mut out = String::with_capacity(text.len());
    let mut said = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find("<!--") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 4..];
        let Some(close) = after.find("-->") else {
            // Not closed: not a comment.
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        said.push(after[..close].trim());
        rest = &after[close + 3..];
    }
    out.push_str(rest);
    (out.trim().to_string(), said)
}

/// A highlight's changelog item (`**Title**: text <!-- media: name -->`, the `- ` taken off).
pub fn parse_highlight(item: &str) -> Highlight {
    let (item, said) = without_comments(item);
    let media = said
        .iter()
        .find_map(|c| c.strip_prefix(MEDIA_KEY)?.strip_prefix(':'))
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty());
    let item = item.trim();
    if let Some(titled) = item.strip_prefix("**")
        && let Some((title, text)) = titled.split_once("**")
    {
        return Highlight {
            title: title.trim().to_string(),
            text: text.trim_start_matches([':', '：']).trim().to_string(),
            media,
        };
    }
    Highlight {
        title: String::new(),
        text: item.to_string(),
        media,
    }
}

/// A version's notes taken apart for What's new: its highlights, in order, and the rest without
/// the highlights' section.
pub fn split_highlights(blocks: &[Block]) -> (Vec<Highlight>, Vec<Block>) {
    let mut highlights = Vec::new();
    let mut rest = Vec::new();
    let mut inside = false;
    for block in blocks {
        match block {
            Block::Heading(heading) => {
                inside = is_highlights_heading(heading);
                if !inside {
                    rest.push(block.clone());
                }
            }
            Block::Item(item) if inside => highlights.push(parse_highlight(item)),
            Block::Text(_) if inside => {}
            _ => rest.push(block.clone()),
        }
    }
    (highlights, rest)
}

/// `rest` (see [`split_highlights`]) without the items a highlight already says, and without a
/// heading whose items were all highlights: what What's new lists under the cards.
pub fn without_highlighted(rest: &[Block], highlights: &[Highlight]) -> Vec<Block> {
    /// Drops the group's heading when it had items and none is left.
    fn close(out: &mut Vec<Block>, group: Option<(usize, bool, bool)>) {
        if let Some((at, had, has)) = group
            && had
            && !has
        {
            out.remove(at);
        }
    }
    let said = |item: &str| highlights.iter().any(|h| h.text == item.trim());
    let mut out: Vec<Block> = Vec::new();
    // Where the current heading is in `out`, and whether its group had items and still has.
    let mut group: Option<(usize, bool, bool)> = None;
    for block in rest {
        match block {
            Block::Heading(_) => {
                close(&mut out, group.take());
                group = Some((out.len(), false, false));
                out.push(block.clone());
            }
            Block::Item(item) => {
                let kept = !said(item);
                if let Some((_, had, has)) = &mut group {
                    *had = true;
                    *has |= kept;
                }
                if kept {
                    out.push(block.clone());
                }
            }
            Block::Text(_) => {
                if let Some((_, _, has)) = &mut group {
                    *has = true;
                }
                out.push(block.clone());
            }
        }
    }
    close(&mut out, group);
    out
}

/// Markdown inline markup dropped for display: `**bold**`, `` `code` `` and `[text](url)`, and
/// HTML comments (a highlight's `<!-- media: name -->`).
pub fn plain(text: &str) -> String {
    let (text, _) = without_comments(text);
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after
            .split_once("](")
            .and_then(|(label, tail)| tail.find(')').map(|close| (label, &tail[close + 1..])))
        {
            Some((label, tail)) if !label.contains('[') => {
                out.push_str(label);
                rest = tail;
            }
            _ => {
                out.push('[');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out.replace("**", "").replace('`', "")
}

/// `0.3.0`, `0.4.0-rc.1` -> `((0, 3, 0), stable?)`.
pub fn triple(version: &str) -> Option<((u64, u64, u64), bool)> {
    let (base, pre) = match version.split_once('-') {
        Some((b, _)) => (b, true),
        None => (version, false),
    };
    let mut parts = base.trim().split('.').map(|p| p.parse::<u64>().ok());
    let t = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some((t, !pre))
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::*;

    #[test]
    fn reads_changesets_like_knope() {
        let c =
            ChangeText::parse("---\ndefault: minor\n---\n\nTabs can be reordered by dragging\n")
                .unwrap();
        assert_eq!(c.bump, Bump::Minor);
        assert_eq!(c.text("en"), "Tabs can be reordered by dragging");
        assert!(ChangeText::parse("no front matter").is_none());
        // Windows line endings; with several packages the largest bump wins.
        let c = ChangeText::parse("---\r\na: patch\r\nb: major\r\n---\r\nx\r\n").unwrap();
        assert_eq!(c.bump, Bump::Major);
    }

    #[test]
    fn changesets_carry_translations_and_fall_back_to_english() {
        let file = ChangeText::to_file(
            Bump::Patch,
            &[
                ("en", "Fixed it"),
                ("zh-TW", "修好了"),
                ("zh-CN", "修好了 "),
            ],
        );
        let c = ChangeText::parse(&file).unwrap();
        assert_eq!(c.bump, Bump::Patch);
        assert_eq!(c.text("en"), "Fixed it");
        assert_eq!(c.text("zh-TW"), "修好了");
        assert_eq!(c.text("zh-CN"), "修好了");
        let only_en = ChangeText::parse("---\ndefault: patch\n---\n\nFixed it\n").unwrap();
        assert!(!only_en.has("zh-TW"));
        assert_eq!(only_en.text("zh-TW"), "Fixed it");
        // An empty translation block counts as missing.
        let empty = ChangeText::parse("---\ndefault: patch\n---\nA\n\n<!-- zh-CN -->\n\n").unwrap();
        assert!(!empty.has("zh-CN"));
    }

    #[test]
    fn sections_are_grouped_and_localized() {
        let fix =
            ChangeText::parse("---\ndefault: patch\n---\nA fix\n<!-- zh-TW -->\n修正一項").unwrap();
        let feat = ChangeText::parse("---\ndefault: minor\n---\nA feature").unwrap();
        assert_eq!(
            section(&[&fix, &feat], "en"),
            "### Features\n\n- A feature\n\n### Fixes\n\n- A fix"
        );
        assert_eq!(
            section(&[&fix, &feat], "zh-TW"),
            "### 新功能\n\n- A feature\n\n### 修正\n\n- 修正一項"
        );
    }

    #[test]
    fn changelogs_read_back_as_versions_and_blocks() {
        let md = "# Changelog\n\nIntro.\n\n## 0.3.0 (2026-11-13)\n\n### Features\n\n- One\n- Two\n  wrapped\n\n## 0.1.0\n\nFirst release.\n\n- **Bold** item\n";
        let releases = parse_changelog(md);
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].version, "0.3.0");
        assert_eq!(releases[0].date.as_deref(), Some("2026-11-13"));
        assert_eq!(
            releases[0].blocks,
            [
                Block::Heading("Features".into()),
                Block::Item("One".into()),
                Block::Item("Two wrapped".into()),
            ]
        );
        assert_eq!(releases[1].date, None);
        assert_eq!(
            releases[1].blocks,
            [
                Block::Text("First release.".into()),
                Block::Item("**Bold** item".into()),
            ]
        );
    }

    #[test]
    fn wrapped_chinese_lines_join_without_a_space() {
        let blocks = parse_blocks("- 第一行\n  第二行\n- word\n  next");
        assert_eq!(
            blocks,
            [
                Block::Item("第一行第二行".into()),
                Block::Item("word next".into())
            ]
        );
    }

    #[test]
    fn markup_is_dropped_for_display() {
        assert_eq!(
            plain("**Never freezes.** Run `arke --uninstall`"),
            "Never freezes. Run arke --uninstall"
        );
        assert_eq!(
            plain("[arke.exe](https://example.com/x) · [b](u)"),
            "arke.exe · b"
        );
        assert_eq!(plain("a [bracket] stays"), "a [bracket] stays");
    }

    #[test]
    fn versions_compare_by_triple_and_prerelease() {
        assert_eq!(triple("0.3.0"), Some(((0, 3, 0), true)));
        assert_eq!(triple("0.4.0-rc.1"), Some(((0, 4, 0), false)));
        assert_eq!(triple("0.4"), None);
        assert_eq!(triple("x.y.z"), None);
    }

    const HIGHLIGHTED: &str = "---\ndefault: minor\nhighlight: 2\nmedia: top-layout # beside it\n---\n\n# Top layouts\nChoose how the top of the window looks (#388)\n\n<!-- zh-TW -->\n# 三種頂部版面\n視窗頂部可以選三種排法 (#388)\n\n<!-- zh-CN -->\n# 三种顶部布局\n窗口顶部可以选三种排法 (#388)\n";

    #[test]
    fn highlight_keys_never_bump_the_version() {
        let c = ChangeText::parse(HIGHLIGHTED).unwrap();
        assert_eq!(c.bump, Bump::Minor);
        assert_eq!(c.highlight, Some(2));
        assert_eq!(c.media.as_deref(), Some("top-layout"));
        let fix =
            ChangeText::parse("---\ndefault: patch\nhighlight: 1\nmedia: major\n---\nA fix\n")
                .unwrap();
        assert_eq!(
            fix.bump,
            Bump::Patch,
            "a picture named like a bump is still a picture"
        );
        assert_eq!(fix.media.as_deref(), Some("major"));
        assert!(
            ChangeText::parse("---\nhighlight: 1\nmedia: x\n---\nNo bump\n").is_none(),
            "only a highlight's keys: no package to bump"
        );
        let plain = ChangeText::parse("---\ndefault: patch\n---\nA fix\n").unwrap();
        assert_eq!((plain.highlight, plain.media), (None, None));
    }

    #[test]
    fn card_titles_are_the_cards_only() {
        let c = ChangeText::parse(HIGHLIGHTED).unwrap();
        assert_eq!(c.title("en"), Some("Top layouts"));
        assert_eq!(c.title("zh-TW"), Some("三種頂部版面"));
        assert_eq!(
            c.text("en"),
            "Choose how the top of the window looks (#388)"
        );
        assert_eq!(c.text("zh-CN"), "窗口顶部可以选三种排法 (#388)");
        assert!(c.has_title("zh-CN"));
        let untitled = ChangeText::parse(
            "---\ndefault: minor\nhighlight: 1\n---\nA thing\n<!-- zh-TW -->\n# 標題\n一件事\n",
        )
        .unwrap();
        assert!(!untitled.has_title("en") && untitled.has_title("zh-TW"));
        assert_eq!(untitled.text("zh-TW"), "一件事");
        assert_eq!(
            untitled.title("zh-CN"),
            None,
            "no English title to fall back on"
        );
        // A `#123` at the start is no title.
        let issue = ChangeText::parse("---\ndefault: patch\n---\n#123 is fixed\n").unwrap();
        assert_eq!(
            (issue.title("en"), issue.text("en")),
            (None, "#123 is fixed")
        );
        // Written by xtask and read again.
        let file = ChangeText::to_file_highlighted(
            Bump::Minor,
            Some(1),
            Some("cards"),
            &[("en", "# Cards\nWhat's new has cards")],
        );
        let again = ChangeText::parse(&file).unwrap();
        assert_eq!(
            (
                again.highlight,
                again.media.as_deref(),
                again.title("en"),
                again.text("en")
            ),
            (
                Some(1),
                Some("cards"),
                Some("Cards"),
                "What's new has cards"
            )
        );
    }

    #[test]
    fn highlights_lead_the_section_and_stay_in_their_group() {
        let first = ChangeText::parse(
            "---\ndefault: minor\nhighlight: 1\n---\n# Cards\nWhat's new has cards\nwrapped\n<!-- zh-TW -->\n# 卡片\n新功能頁有卡片\n",
        )
        .unwrap();
        let second = ChangeText::parse(HIGHLIGHTED).unwrap();
        let fix = ChangeText::parse("---\ndefault: patch\n---\nA fix").unwrap();
        assert_eq!(
            section(&[&fix, &second, &first], "en"),
            "### Highlights\n\n- **Cards**: What's new has cards\n  wrapped\n- **Top layouts**: Choose how the top of the window looks (#388) <!-- media: top-layout -->\n\n### Features\n\n- Choose how the top of the window looks (#388)\n- What's new has cards\n  wrapped\n\n### Fixes\n\n- A fix"
        );
        assert!(section(&[&second], "zh-TW").starts_with(
            "### 重點\n\n- **三種頂部版面**：視窗頂部可以選三種排法 (#388) <!-- media: top-layout -->\n"
        ));
        assert!(!section(&[&fix], "en").contains("Highlights"));
    }

    #[test]
    fn the_highlights_read_back_from_a_changelog() {
        let first = ChangeText::parse(
            "---\ndefault: minor\nhighlight: 1\n---\n# Cards\nWhat's new has cards\nwrapped\n",
        )
        .unwrap();
        let second = ChangeText::parse(HIGHLIGHTED).unwrap();
        let fix = ChangeText::parse("---\ndefault: patch\n---\nA fix").unwrap();
        let other = ChangeText::parse("---\ndefault: minor\n---\nAnother feature").unwrap();
        let md = format!(
            "# Changelog\n\n## 0.12.0 (2026-12-10)\n\n{}\n",
            section(&[&fix, &second, &first, &other], "en")
        );
        let release = &parse_changelog(&md)[0];
        let (highlights, rest) = split_highlights(&release.blocks);
        assert_eq!(
            highlights,
            [
                Highlight {
                    title: "Cards".into(),
                    text: "What's new has cards wrapped".into(),
                    media: None,
                },
                Highlight {
                    title: "Top layouts".into(),
                    text: "Choose how the top of the window looks (#388)".into(),
                    media: Some("top-layout".into()),
                },
            ]
        );
        // The rest is the changelog as before; under the cards, without what they say.
        assert_eq!(rest[0], Block::Heading("Features".into()));
        assert_eq!(rest.len(), 6);
        assert_eq!(
            without_highlighted(&rest, &highlights),
            [
                Block::Heading("Features".into()),
                Block::Item("Another feature".into()),
                Block::Heading("Fixes".into()),
                Block::Item("A fix".into()),
            ]
        );
        // A group that was all highlights goes with them.
        let only = without_highlighted(
            &[
                Block::Heading("Features".into()),
                Block::Item("What's new has cards wrapped".into()),
                Block::Heading("Fixes".into()),
                Block::Item("A fix".into()),
            ],
            &highlights,
        );
        assert_eq!(
            only,
            [Block::Heading("Fixes".into()), Block::Item("A fix".into())]
        );
        // Without highlights, nothing is taken.
        let (none, same) = split_highlights(&rest);
        assert!(none.is_empty());
        assert_eq!(same, rest);
    }

    #[test]
    fn a_highlight_line_without_a_title_or_picture_reads_as_text() {
        assert_eq!(
            parse_highlight("Just text"),
            Highlight {
                title: String::new(),
                text: "Just text".into(),
                media: None
            }
        );
        assert_eq!(
            parse_highlight("**標題**：說明 <!-- media: a-b -->"),
            Highlight {
                title: "標題".into(),
                text: "說明".into(),
                media: Some("a-b".into())
            }
        );
        assert!(is_highlights_heading("重点") && !is_highlights_heading("Features"));
    }

    #[test]
    fn comments_are_dropped_for_display() {
        assert_eq!(
            plain("**Top layouts**: Pick one (#388) <!-- media: top-layout -->"),
            "Top layouts: Pick one (#388)"
        );
        assert_eq!(plain("a <!-- open"), "a <!-- open");
    }

    /// The changelogs in the repo parse, every version is in all three, and the Chinese ones use
    /// their own headings.
    #[test]
    fn the_changelogs_in_the_repo_match() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |lang: &str| {
            parse_changelog(&std::fs::read_to_string(root.join(changelog_file(lang))).unwrap())
        };
        let en = read("en");
        assert!(!en.is_empty());
        for lang in &LANGS[1..] {
            let other = read(lang);
            let versions = |r: &[Release]| r.iter().map(|r| r.version.clone()).collect::<Vec<_>>();
            assert_eq!(versions(&other), versions(&en), "{lang}");
            for (a, b) in en.iter().zip(&other) {
                let shape = |r: &Release| {
                    r.blocks
                        .iter()
                        .map(|b| matches!(b, Block::Item(_)))
                        .collect::<Vec<_>>()
                };
                assert_eq!(shape(b), shape(a), "{lang} {}: same items", a.version);
                for block in &b.blocks {
                    if let Block::Heading(h) = block {
                        assert!(
                            highlights_heading(lang) == h
                                || [Bump::Major, Bump::Minor, Bump::Patch]
                                    .iter()
                                    .any(|k| k.heading(lang) == h),
                            "{lang} {}: heading {h}",
                            a.version
                        );
                    }
                }
            }
        }
    }
}
