//! The desktop's settings, through the XDG desktop portal's Settings interface: GNOME's and KDE's
//! portals both answer it, each under the names of its own settings.

use zbus::blocking::Connection;
use zbus::zvariant::{OwnedValue, Value};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SETTINGS: &str = "org.freedesktop.portal.Settings";

/// The desktop's UI and monospace font families; `None` for one the desktop doesn't name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fonts {
    /// The font the desktop's own interface is drawn in.
    pub ui: Option<String>,
    /// Its monospace font.
    pub mono: Option<String>,
}

/// The desktop's fonts as fontconfig draws them: the families its settings name ([`named_fonts`]),
/// or what fontconfig puts in their place where they aren't installed, and fontconfig's own
/// `sans-serif` and `monospace` without a desktop that names any. Asks the session bus and runs
/// `fc-match`: not for the UI thread.
pub fn fonts() -> Fonts {
    let named = named_fonts();
    let drawn = |name: Option<String>, generic: &str| {
        fontconfig_family(name.as_deref().unwrap_or(generic)).or(name)
    };
    Fonts {
        ui: drawn(named.ui, "sans-serif"),
        mono: drawn(named.mono, "monospace"),
    }
}

/// Fontconfig's own `sans-serif` and `monospace`, which don't wait for the desktop's settings
/// (whose portal may be slow to start). Runs `fc-match`: not for the UI thread.
pub fn fontconfig_fonts() -> Fonts {
    Fonts {
        ui: fontconfig_family("sans-serif"),
        mono: fontconfig_family("monospace"),
    }
}

/// The family fontconfig draws `family` in (`fc-match`): `family` itself where it is installed,
/// else its substitute. `None` without fontconfig's tools.
fn fontconfig_family(family: &str) -> Option<String> {
    let output = std::process::Command::new("fc-match")
        .args(["-f", "%{family[0]}", "--", &fontconfig_pattern(family)])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let found = String::from_utf8(output.stdout).ok()?;
    let found = found.trim();
    (output.status.success() && !found.is_empty()).then(|| found.to_owned())
}

/// `family` as a fontconfig pattern: its `-`, `:`, `,` and `\` escaped, which would otherwise
/// start the size, the properties or the next family.
fn fontconfig_pattern(family: &str) -> String {
    let mut pattern = String::with_capacity(family.len());
    for c in family.chars() {
        if matches!(c, '-' | ':' | ',' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

/// The fonts the desktop's settings name: GNOME's (and every desktop built on its settings:
/// Cinnamon, Budgie...), else KDE's.
fn named_fonts() -> Fonts {
    let Ok(bus) = Connection::session() else {
        return Fonts::default();
    };
    let text = |namespace: &str, key: &str| read_text(&bus, namespace, key);
    let gnome = Fonts {
        ui: text("org.gnome.desktop.interface", "font-name").and_then(|f| pango_family(&f)),
        mono: text("org.gnome.desktop.interface", "monospace-font-name")
            .and_then(|f| pango_family(&f)),
    };
    if gnome.ui.is_some() {
        return gnome;
    }
    Fonts {
        ui: text("org.kde.kdeglobals.General", "font").and_then(|f| qt_family(&f)),
        mono: text("org.kde.kdeglobals.General", "fixed").and_then(|f| qt_family(&f)),
    }
}

/// One text setting, `None` when there is no portal or it doesn't have the key.
pub(super) fn read_text(bus: &Connection, namespace: &str, key: &str) -> Option<String> {
    let call = |method: &str| {
        bus.call_method(
            Some(PORTAL),
            PORTAL_PATH,
            Some(SETTINGS),
            method,
            &(namespace, key),
        )
    };
    // `ReadOne` (portal version 2) answers the value; the older `Read` wraps it once more.
    let value = match call("ReadOne") {
        Ok(reply) => reply.body().deserialize::<OwnedValue>().ok()?,
        Err(_) => call("Read").ok()?.body().deserialize::<OwnedValue>().ok()?,
    };
    match &*value {
        Value::Str(text) => Some(text.to_string()),
        Value::Value(inner) => match &**inner {
            Value::Str(text) => Some(text.to_string()),
            _ => None,
        },
        _ => None,
    }
}

/// The family of a Pango font description (`Ubuntu Sans 11`, `Noto Sans CJK TC Bold 10`,
/// `Cantarell, Sans 11`): the first family, without the style words and the size after it.
fn pango_family(description: &str) -> Option<String> {
    const STYLES: [&str; 22] = [
        "Thin",
        "Ultra-Light",
        "Extra-Light",
        "Light",
        "Semi-Light",
        "Book",
        "Regular",
        "Normal",
        "Medium",
        "Semi-Bold",
        "Bold",
        "Ultra-Bold",
        "Extra-Bold",
        "Heavy",
        "Ultra-Heavy",
        "Italic",
        "Oblique",
        "Small-Caps",
        "Condensed",
        "Semi-Condensed",
        "Expanded",
        "Semi-Expanded",
    ];
    let mut words: Vec<&str> = description.split_whitespace().collect();
    if words
        .last()
        .is_some_and(|w| w.trim_end_matches("px").parse::<f32>().is_ok())
    {
        words.pop();
    }
    while words
        .last()
        .is_some_and(|w| STYLES.iter().any(|s| s.eq_ignore_ascii_case(w)))
    {
        words.pop();
    }
    let family = words.join(" ");
    let first = family.split(',').next().unwrap_or_default().trim();
    (!first.is_empty()).then(|| first.to_owned())
}

/// The family of a Qt font string (`Noto Sans,10,-1,5,50,0,0,0,0,0`): its first field.
fn qt_family(font: &str) -> Option<String> {
    let family = font.split(',').next().unwrap_or_default().trim();
    (!family.is_empty()).then(|| family.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{fontconfig_pattern, pango_family, qt_family};

    #[test]
    fn family_names_are_escaped_for_fontconfig() {
        assert_eq!(fontconfig_pattern("Ubuntu Sans"), "Ubuntu Sans");
        assert_eq!(
            fontconfig_pattern("Segoe UI Variable Text"),
            "Segoe UI Variable Text"
        );
        assert_eq!(fontconfig_pattern("M+ 1p-light"), r"M+ 1p\-light");
        assert_eq!(fontconfig_pattern(r"a:b,c\d"), r"a\:b\,c\\d");
    }

    #[test]
    fn pango_descriptions_give_their_family() {
        for (description, family) in [
            ("Ubuntu Sans 11", Some("Ubuntu Sans")),
            ("Cantarell 11", Some("Cantarell")),
            ("Noto Sans CJK TC Bold 10", Some("Noto Sans CJK TC")),
            (
                "Source Code Pro Semi-Bold Italic 10.5",
                Some("Source Code Pro"),
            ),
            ("Cantarell, Sans 11", Some("Cantarell")),
            ("Inter 14px", Some("Inter")),
            ("Monospace", Some("Monospace")),
            ("11", None),
            ("", None),
        ] {
            assert_eq!(
                pango_family(description).as_deref(),
                family,
                "{description}"
            );
        }
    }

    #[test]
    fn qt_fonts_give_their_family() {
        assert_eq!(
            qt_family("Noto Sans,10,-1,5,50,0,0,0,0,0").as_deref(),
            Some("Noto Sans")
        );
        assert_eq!(qt_family("Hack,9").as_deref(), Some("Hack"));
        assert_eq!(qt_family(""), None);
    }
}
