//! GPUI tests: checks over the source: design tokens, UI text and which layer code is in.

use super::*;

/// Design system check: outside `theme.rs` (arke-ui), no literal colors or ad hoc radii, shadows,
/// font sizes or Tailwind-style spacing shortcuts, in the app or the widgets. Everything goes
/// through `theme` tokens. Test code (`tests.rs`, `tests/`) is exempt.
#[test]
fn ui_code_uses_theme_tokens() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let sources = rust_sources(&crates.join("app").join("src"))
        .into_iter()
        .filter(|(name, _)| name != "tests.rs" && !name.starts_with("tests/"))
        .map(|(name, path)| (format!("app/{name}"), path))
        .chain(
            rust_sources(&crates.join("ui").join("src"))
                .into_iter()
                .filter(|(name, _)| name != "theme.rs")
                .map(|(name, path)| (format!("ui/{name}"), path)),
        );
    let forbidden = [
        ("rgb(0x", "literal color: use a theme semantic color"),
        ("rgba(0x", "literal color: use a theme semantic color"),
        ("hsla(", "literal color: use a theme semantic color"),
        (".rounded_", "radius: use .rounded(theme::R_*)"),
        (".shadow_sm(", "shadow: use theme::elev_*"),
        (".shadow_md(", "shadow: use theme::elev_*"),
        (".shadow_lg(", "shadow: use theme::elev_*"),
        ("text_size(px(", "font size: use theme::FS_*"),
    ];
    let spacing = [
        "gap_", "px_", "py_", "pl_", "pr_", "pt_", "pb_", "mx_", "my_", "ml_", "mr_", "mt_", "mb_",
        "p_", "m_",
    ];
    let mut problems = Vec::new();
    for (name, path) in sources {
        let source = std::fs::read_to_string(&path).unwrap();
        for (no, line) in source.lines().enumerate() {
            for (pattern, why) in forbidden {
                if line.contains(pattern) {
                    problems.push(format!("{name}:{} {why}: {}", no + 1, line.trim()));
                }
            }
            // Shortcuts like `.gap_2()`: an underscore followed by a digit.
            for prefix in spacing {
                let needle = format!(".{prefix}");
                if let Some(at) = line.find(&needle)
                    && line[at + needle.len()..].starts_with(|c: char| c.is_ascii_digit())
                {
                    problems.push(format!(
                        "{name}:{} spacing: use theme::S_*: {}",
                        no + 1,
                        line.trim()
                    ));
                }
            }
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// i18n checks:
/// 1. No hard-coded UI text (string literals with CJK characters); it belongs in `locales/*.yml`.
///    Developer-facing text (comments, logs, assertions, panic messages) and tests are exempt.
/// 2. Every locale key used in code, tests in `tests/` included, exists in the yml for every
///    language.
#[test]
#[expect(clippy::too_many_lines, reason = "checks every locale key in one pass")]
fn ui_text_comes_from_locales() {
    use std::collections::{BTreeMap, BTreeSet};
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let is_cjk = |c: char| matches!(c, '\u{3000}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}');
    let dev_only = [
        "log::",
        "debug_assert",
        "assert!",
        "assert_eq!",
        "panic!",
        "expect(",
    ];
    let mut hardcoded = Vec::new();
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut defined: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for krate in ["app", "core", "formats", "platform", "ui"] {
        let dir = crates.join(krate);
        for (name, path) in rust_sources(&dir.join("src")) {
            if name == "tests.rs" {
                continue;
            }
            // Test code may spell out the text it expects; its keys must still exist.
            let test_code = name.starts_with("tests/");
            let source = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = source.lines().collect();
            let mut in_dev_macro = false;
            // `tn!(` ended the previous line, so the key is this line's first literal.
            let mut counted_key_next = false;
            for (no, line) in lines.iter().enumerate() {
                let trimmed = line.trim_start();
                // A trailing `#[cfg(test)] mod tests` counts as test code.
                if trimmed.starts_with("#[cfg(")
                    && trimmed.contains("test")
                    && lines
                        .get(no + 1)
                        .is_some_and(|l| l.trim_start().starts_with("mod "))
                {
                    break;
                }
                if trimmed.starts_with("//") {
                    continue;
                }
                if dev_only.iter().any(|m| line.contains(m)) {
                    in_dev_macro = !line.trim_end().ends_with(';');
                    continue;
                }
                if in_dev_macro {
                    in_dev_macro = !line.trim_end().ends_with(';');
                    continue;
                }
                let code = line.split(" // ").next().unwrap_or(line);
                // String literals.
                let mut rest = code;
                while let Some(start) = rest.find('"') {
                    let after = &rest[start + 1..];
                    let Some(end) = after.find('"') else { break };
                    let literal = &after[..end];
                    if !test_code && literal.chars().any(is_cjk) {
                        hardcoded.push(format!("{krate}/{name}:{} {literal}", no + 1));
                    }
                    // A key prefix ("op.", to match keys by) is no key.
                    let key_like = literal.contains('.')
                        && !literal.ends_with('.')
                        && !literal.contains(['/', ' ', '{'])
                        && literal.chars().all(|c| {
                            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.'
                        });
                    let before = rest[..start].trim_end();
                    // Counted messages (`tn!`) need both forms.
                    let counted = before.ends_with("tn!(")
                        || (counted_key_next && before.is_empty() && rest.len() == code.len());
                    let in_t = before.ends_with("t!(");
                    let dynamic = ["op.", "type.", "place.", "drive."]
                        .iter()
                        .any(|p| literal.starts_with(p));
                    if key_like && counted {
                        used.insert(format!("{literal}_one"));
                        used.insert(format!("{literal}_other"));
                    } else if key_like && (in_t || dynamic) {
                        used.insert(literal.to_owned());
                    }
                    rest = &after[end + 1..];
                }
                counted_key_next = code.trim_end().ends_with("tn!(");
            }
        }
        // arke-ui and arke-platform have no strings of their own: the app hands them the few
        // they show, and words the platform's errors itself.
        if dir.join("locales").is_dir() {
            read_locale_keys(&dir.join("locales"), &mut defined);
        }
    }
    assert!(
        hardcoded.is_empty(),
        "UI text hard-coded in source:\n{}",
        hardcoded.join("\n")
    );
    let languages: BTreeSet<String> = ["en", "zh-TW", "zh-CN", "ja", "de", "es", "pt-BR"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let missing: Vec<String> = used
        .iter()
        .filter(|k| {
            defined
                .get(*k)
                .is_none_or(|langs| !languages.is_subset(langs))
        })
        .cloned()
        .collect();
    assert!(
        missing.is_empty(),
        "keys missing from the locale files (or missing a language): {missing:?}"
    );
    let incomplete: Vec<&String> = defined
        .iter()
        .filter(|(_, langs)| !languages.is_subset(langs))
        .map(|(k, _)| k)
        .collect();
    assert!(
        incomplete.is_empty(),
        "keys missing a language: {incomplete:?}"
    );
}

/// Layer checks over every crate's source (`crates/*/src`, `tools/*/src`):
/// 1. The app reaches the operating system through `arke-platform` or its own `platform/` glue:
///    elsewhere it names neither the `windows` crate nor `platform::windows`, so a port to another
///    system has one place to look. Modules that only exist on Windows are listed as exceptions.
/// 2. Modules are `foo.rs` beside `foo/`: no `#[path]` (`mod_module_files` rules out `mod.rs`).
/// 3. NUL-terminated UTF-16 for the Windows API comes from `arke_core::wide`, not another copy.
/// 4. Nothing starts PowerShell but "Open in Terminal": it is slow to start, and some antivirus
///    blocks it, which failed tests that used it to hold a file open.
#[test]
fn code_stays_in_its_layer() {
    // Declared under `#[cfg(windows)]` (or testing Windows behavior) and calling the Windows layer
    // directly by nature: the uninstaller, the legacy tools, the conversion of the windows crate's
    // error, and tests of the Windows code.
    const WINDOWS_ONLY: &[&str] = &[
        "app/legacy_tools.rs",
        "app/uninstall.rs",
        "app/shell.rs",
        "app/tests/live_preview_save.rs",
        "app/tests/live_recycle.rs",
        "app/tests/virtual_drop.rs",
    ];
    // "Open in Terminal" starts the user's PowerShell; that is the feature, not a helper.
    const STARTS_POWERSHELL: &str = "app/platform/windows.rs";
    let sources = workspace_sources();
    let mut problems = Vec::new();
    for (name, path) in &sources {
        // This file spells out the patterns it looks for.
        if name == "app/tests/source_checks.rs" {
            continue;
        }
        let source = std::fs::read_to_string(path).unwrap();
        let shared_app = name.starts_with("app/")
            && !name.starts_with("app/platform")
            && !WINDOWS_ONLY.contains(&name.as_str());
        let lines: Vec<&str> = source.lines().collect();
        let mut utf16_before = false;
        for (no, line) in lines.iter().enumerate() {
            let code = line.split("//").next().unwrap_or(line);
            let mut problem = |why: &str| {
                problems.push(format!("{name}:{} {why}: {}", no + 1, line.trim()));
            };
            if shared_app && names_windows_crate(code) {
                problem("the windows crate outside platform/: call arke-platform");
            }
            if shared_app && code.contains("platform::windows::") {
                problem("platform::windows outside platform/: add a neutral facade");
            }
            if code.trim_start().starts_with("#[path") {
                problem("#[path]: name the file after its module");
            }
            if (code.contains("Command::new(\"powershell") || code.contains("Command::new(\"pwsh"))
                && name != STARTS_POWERSHELL
            {
                problem("PowerShell: use another process");
            }
            let utf16 = code.contains("encode_wide()") || code.contains("encode_utf16()");
            let nul = ["once(0)", "chain([0])", "chain(Some(0))", "chain([0u16])"]
                .iter()
                .any(|n| code.contains(n));
            let collected = code.contains(".collect")
                || lines
                    .get(no + 1)
                    .is_some_and(|next| next.trim_start().starts_with(".collect"));
            let copy = nul && collected && (utf16 || utf16_before);
            if name != "core/wide.rs"
                && (copy || (code.contains("fn wide(") && code.contains("Vec<u16>")))
            {
                problem("a copy of wide(): use arke_core::wide");
            }
            utf16_before = utf16;
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// Arke's code isn't written for one third party: no source, tests included, names a particular
/// sync client or office suite, let alone checks for one by name (a sync provider's name, a
/// ProgID). What a fix does for one program it does for every program that behaves the same way
/// (#319). The names are spelled in pieces so that this file doesn't name them either.
#[test]
fn no_code_is_written_for_one_third_party() {
    // A word that starts with the one (`C:\Name`, `Name.Docx.6`, `NameCloudProvider`), the other
    // anywhere.
    let (prefix, anywhere) = (["w", "ps"].concat(), ["king", "soft"].concat());
    let mut problems = Vec::new();
    for (name, path) in workspace_sources() {
        let source = std::fs::read_to_string(&path).unwrap();
        for (no, line) in source.lines().enumerate() {
            let lower = line.to_lowercase();
            let named = lower.contains(anywhere.as_str())
                || lower
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| word.starts_with(prefix.as_str()));
            if named {
                problems.push(format!(
                    "{name}:{} names one third party: {}",
                    no + 1,
                    line.trim()
                ));
            }
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// Every crate's and tool's Rust source (`crates/*/src`, `tools/*/src`), named `crate/path`.
fn workspace_sources() -> Vec<(String, PathBuf)> {
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut sources = Vec::new();
    for group in ["crates", "tools"] {
        for entry in std::fs::read_dir(workspace.join(group)).unwrap() {
            let dir = entry.unwrap().path();
            let src = dir.join("src");
            if src.is_dir() {
                let krate = dir.file_name().unwrap().to_string_lossy().into_owned();
                sources.extend(
                    rust_sources(&src)
                        .into_iter()
                        .map(|(name, path)| (format!("{krate}/{name}"), path)),
                );
            }
        }
    }
    sources
}

/// Whether `code` names the `windows` or `windows_core` crate (`windows::Win32::...`,
/// `::windows::core::...`), not a module of that name (`platform::windows::...`) or another
/// crate ending in it (`gpui_windows::...`).
fn names_windows_crate(code: &str) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    ["windows::", "windows_core::"].iter().any(|needle| {
        code.match_indices(needle).any(|(at, _)| {
            let before = &code[..at];
            match before.strip_suffix("::") {
                Some(path) => !path.ends_with(ident),
                None => !before.ends_with(|c: char| ident(c) || c == ':'),
            }
        })
    })
}
