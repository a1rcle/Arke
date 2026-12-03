//! Settings › Search: the whole-PC search, its index, ranking, which drives and folders it
//! covers, and network locations.

use std::borrow::Cow;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{AnyElement, App, ClickEvent, Context, SharedString, div, prelude::*};
use rust_i18n::t;

use super::rows::{
    Ui, card, card_min_h, choice, group, group_with, needs, row, row_desc, row_icon, row_text, set,
    sub_row, switch, text_button,
};
use super::{Page, SettingsPanel};
use crate::assets::Icon;
use crate::settings::Settings;
use crate::theme;

pub(super) fn draw(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> Vec<AnyElement> {
    search_page(p.s, p.ui, cx)
}

/// "Rank by what you open": the switch, and a way to forget the history (only while there is
/// one, so pressing it visibly does something).
fn search_history_card(s: &Settings, cx: &mut App) -> AnyElement {
    let remembered = crate::search_history::SearchHistory::global(cx)
        .read(cx)
        .len();
    let clear = if remembered > 0 {
        text_button(
            "clear-search-history",
            t!("settings.search_history_clear"),
            |_: &ClickEvent, _, cx: &mut App| {
                let store = crate::search_history::SearchHistory::global(cx);
                store.update(cx, crate::search_history::SearchHistory::clear);
                // The settings page doesn't observe the history; redraw so the button goes away
                cx.refresh_windows();
            },
        )
    } else {
        div()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(t!("settings.search_history_none").to_string())
            .into_any_element()
    };
    card(
        Icon::Sort,
        t!("settings.search_history"),
        Some(t!("settings.search_history_desc")),
        div()
            .flex()
            .items_center()
            .gap(theme::s_12())
            .child(clear)
            .child(switch("search-history", s.search_history, |st| {
                st.search_history = !st.search_history;
            }))
            .into_any_element(),
    )
}

/// "Live updates" button: installs or removes the background service (UAC prompt); shows text only while waiting.
/// Same action as the lightning button in the search scope bar, placed here so it is easier to find.
fn service_control(cx: &App) -> AnyElement {
    let (installed, outdated, busy) = crate::global_search::GlobalSearch::global(cx)
        .map_or_default(|g| {
            let g = g.read(cx);
            (
                g.service_installed == Some(true),
                g.service_outdated.is_some(),
                g.service_busy,
            )
        });
    if busy {
        return div()
            .text_size(theme::fs_12())
            .text_color(theme::text_muted())
            .child(t!("search.service_busy").to_string())
            .into_any_element();
    }
    let toggle = text_button(
        "search-service",
        if installed {
            t!("settings.service_remove")
        } else {
            t!("settings.service_install")
        },
        move |_: &ClickEvent, _, cx: &mut App| {
            if let Some(global) = crate::global_search::GlobalSearch::global(cx) {
                global.update(cx, |g, cx| g.set_service(!installed, cx));
                cx.refresh_windows();
            }
        },
    );
    if !(installed && outdated) {
        return toggle;
    }
    // Installing again copies this Arke's program over the service's and keeps its settings.
    let update = text_button(
        "search-service-update",
        t!("settings.service_update"),
        |_: &ClickEvent, _, cx: &mut App| {
            if let Some(global) = crate::global_search::GlobalSearch::global(cx) {
                global.update(cx, |g, cx| g.set_service(true, cx));
                cx.refresh_windows();
            }
        },
    );
    div()
        .flex()
        .gap(theme::s_8())
        .child(update)
        .child(toggle)
        .into_any_element()
}

/// The service row's description: what it does, or that it's from another version of Arke.
fn service_desc(cx: &App) -> Cow<'static, str> {
    let outdated = crate::global_search::GlobalSearch::global(cx).and_then(|g| {
        let g = g.read(cx);
        (g.service_installed == Some(true))
            .then(|| g.service_outdated.clone())
            .flatten()
    });
    if outdated.is_some() {
        t!("settings.service_outdated")
    } else {
        t!("settings.service_desc")
    }
}

/// Above this many indexed items, suggest adding only frequently used subfolders.
const LARGE_NETWORK_INDEX: usize = 1_000_000;

/// Everything engine status description and action button for Settings › Search.
fn everything_card(cx: &App) -> AnyElement {
    use crate::platform::everything::EverythingState;

    let state = crate::global_search::GlobalSearch::global(cx)
        .map_or(EverythingState::Idle, |g| g.read(cx).everything_state);
    let desc = match state {
        EverythingState::Ready => t!("search.everything_ready"),
        EverythingState::Starting => t!("search.everything_starting"),
        EverythingState::DllMissing => t!("search.everything_dll_missing"),
        EverythingState::NotInstalled => t!("search.everything_not_installed"),
        EverythingState::Idle | EverythingState::NotRunning => t!("search.everything_not_running"),
    };
    let control = match state {
        EverythingState::Starting => div()
            .text_size(theme::fs_12())
            .text_color(theme::text_muted())
            .child(t!("search.everything_starting").to_string())
            .into_any_element(),
        EverythingState::Ready => text_button(
            "search-everything-rebuild",
            t!("settings.everything_rebuild"),
            |_: &ClickEvent, _, cx: &mut App| {
                if let Some(global) = crate::global_search::GlobalSearch::global(cx) {
                    global.read(cx).rebuild();
                }
            },
        ),
        EverythingState::Idle
        | EverythingState::DllMissing
        | EverythingState::NotInstalled
        | EverythingState::NotRunning => text_button(
            "search-everything-reconnect",
            t!("search.everything_reconnect"),
            |_: &ClickEvent, _, cx: &mut App| {
                if let Some(global) = crate::global_search::GlobalSearch::global(cx) {
                    global.update(cx, crate::global_search::GlobalSearch::ensure_everything);
                    cx.refresh_windows();
                }
            },
        ),
    };
    card(
        Icon::Bolt,
        t!("settings.everything_engine"),
        Some(desc),
        control,
    )
}

/// Settings › Search. The whole-PC switch comes first; everything else only matters while it is
/// on, so it is dimmed and can't be clicked otherwise.
fn search_page(s: &Settings, ui: &Ui, cx: &mut Context<SettingsPanel>) -> Vec<AnyElement> {
    use crate::explorer::scope::Scope;
    let on = s.global_search;
    let uses_everything = crate::global_search::GlobalSearch::global(cx)
        .is_some_and(|g| g.read(cx).uses_everything());
    let main = group(
        None,
        vec![
            div()
                .flex()
                .flex_col()
                .child(card(
                    Icon::Search,
                    t!("settings.global_search"),
                    Some(t!("settings.global_search_desc")),
                    switch("global-search", on, |st| {
                        st.global_search = !st.global_search;
                    }),
                ))
                // Where Ctrl+F searches (#513).
                .child(sub_row(
                    t!("settings.search_default"),
                    choice(
                        "search-default",
                        &[
                            (Scope::Here, Scope::Here.label()),
                            (Scope::Subfolders, Scope::Subfolders.label()),
                            (Scope::Computer, Scope::Computer.label()),
                        ],
                        s.search_default,
                        |st, v| st.search_default = v,
                        ui,
                    ),
                ))
                .into_any_element(),
        ],
    );
    let engine_card = if uses_everything {
        everything_card(cx)
    } else {
        needs(
            !crate::paths::is_portable(),
            card(
                Icon::Bolt,
                t!("settings.service"),
                Some(service_desc(cx)),
                service_control(cx),
            ),
        )
    };
    let index = group(
        Some(t!("settings.search_index")),
        vec![
            card(
                Icon::Subfolders,
                t!("settings.skip_build_dirs"),
                Some(t!("settings.skip_build_dirs_desc")),
                switch("search-skip-build", s.search_skip_build_dirs, |st| {
                    st.search_skip_build_dirs = !st.search_skip_build_dirs;
                }),
            ),
            engine_card,
        ],
    );
    let ranking = group(
        Some(t!("settings.search_ranking")),
        vec![search_history_card(s, cx)],
    );
    let scope = group_with(
        Some(t!("settings.search_scope")),
        Some(t!("settings.search_scope_desc")),
        search_scope_rows(s, crate::platform::sys::fixed_drive_roots()),
    );
    let mut sections = vec![index, ranking, scope];
    if !uses_everything {
        sections.push(group_with(
            Some(t!("settings.search_network")),
            Some(t!("settings.search_network_desc")),
            network_search_rows(s, cx),
        ));
    }
    let mut out = vec![main];
    out.extend(sections.into_iter().map(|section| needs(on, section)));
    out
}

/// Network locations: auto-add, then each searched or excluded location with its status.
/// Locations are added from the sidebar network context menu.
fn network_search_rows(s: &crate::settings::Settings, cx: &App) -> Vec<AnyElement> {
    let global = crate::global_search::GlobalSearch::global(cx);
    let drives = crate::platform::sys::network_drive_roots();
    let searched = s.searched_network(&drives);
    let state_of = |root: &PathBuf| -> Option<String> {
        let g = global.as_ref()?.read(cx);
        let n = g.net.iter().find(|n| n.root == *root)?;
        let count = n
            .status
            .count
            .map(|c| tn!("search.index_network_items", c).into_owned());
        Some(match (n.awake, count) {
            (false, Some(count)) => {
                format!(
                    "{count}{}{}",
                    t!("ops.separator"),
                    t!("search.index_network_dormant")
                )
            }
            (false, None) => t!("search.index_network_waiting").into_owned(),
            (true, None) => t!("search.index_network_building").into_owned(),
            (true, Some(count)) if n.offline => {
                format!("{count}{}", t!("search.index_network_unreachable"))
            }
            (true, Some(count)) => count,
        })
        .map(|text| {
            // Very large share: suggest excluding it and adding only common subfolders.
            if n.status.count.is_some_and(|c| c >= LARGE_NETWORK_INDEX) {
                format!(
                    "{text}{}{}",
                    t!("ops.separator"),
                    t!("search.index_network_large")
                )
            } else {
                text
            }
        })
    };
    let mut rows: Vec<AnyElement> = vec![card(
        Icon::NetDrive,
        t!("settings.search_network_auto"),
        None,
        switch("search-net-auto", s.search_network_auto, |st| {
            st.search_network_auto = !st.search_network_auto;
        }),
    )];
    for (ix, root) in searched.iter().enumerate() {
        let target = root.clone();
        rows.push(network_row(
            ("search-net-remove", ix),
            Icon::NetDrive,
            root,
            state_of(root),
            false,
            t!("settings.search_network_skip").into_owned(),
            move |st| {
                st.search_network.retain(|p| *p != target);
                // Auto-added locations go on the exclusion list, otherwise they come back next time.
                if st.search_network_auto && !st.search_network_excluded.contains(&target) {
                    st.search_network_excluded.push(target.clone());
                }
            },
        ));
    }
    for (ix, root) in s.search_network_excluded.iter().enumerate() {
        let target = root.clone();
        rows.push(network_row(
            ("search-net-readd", ix),
            Icon::NetDrive,
            root,
            Some(t!("settings.search_network_excluded").into_owned()),
            true,
            t!("settings.search_network_readd").into_owned(),
            move |st| {
                st.search_network_excluded.retain(|p| *p != target);
                if !st.search_network_auto && !st.search_network.contains(&target) {
                    st.search_network.push(target.clone());
                }
            },
        ));
    }
    if rows.len() == 1 {
        rows.push(row(
            Icon::NetDrive,
            SharedString::from(t!("settings.search_network_empty").into_owned()),
            None,
            div().into_any_element(),
        ));
    }
    rows
}

/// Element ids (must be `'static`), one per drive letter.
macro_rules! drive_ids {
    ($prefix:literal) => {
        [
            concat!($prefix, "A"),
            concat!($prefix, "B"),
            concat!($prefix, "C"),
            concat!($prefix, "D"),
            concat!($prefix, "E"),
            concat!($prefix, "F"),
            concat!($prefix, "G"),
            concat!($prefix, "H"),
            concat!($prefix, "I"),
            concat!($prefix, "J"),
            concat!($prefix, "K"),
            concat!($prefix, "L"),
            concat!($prefix, "M"),
            concat!($prefix, "N"),
            concat!($prefix, "O"),
            concat!($prefix, "P"),
            concat!($prefix, "Q"),
            concat!($prefix, "R"),
            concat!($prefix, "S"),
            concat!($prefix, "T"),
            concat!($prefix, "U"),
            concat!($prefix, "V"),
            concat!($prefix, "W"),
            concat!($prefix, "X"),
            concat!($prefix, "Y"),
            concat!($prefix, "Z"),
        ]
    };
}

/// Search scope switches, one per drive letter.
const DRIVE_SWITCH_IDS: [&str; 26] = drive_ids!("search-drive-");

/// The `'static` id for `root`'s drive letter from `ids`.
fn drive_id(ids: &[&'static str; 26], root: &std::path::Path) -> Option<&'static str> {
    let letter = root.to_string_lossy().chars().next()?.to_ascii_uppercase();
    letter
        .is_ascii_uppercase()
        .then(|| ids[(letter as u8 - b'A') as usize])
}

/// Search scope: a switch per local disk, plus excluded folders (added via the context menu) that can be restored.
fn search_scope_rows(s: &crate::settings::Settings, drives: Vec<PathBuf>) -> Vec<AnyElement> {
    use crate::global_search::same_path;
    let mut rows: Vec<AnyElement> = Vec::new();
    for root in drives {
        let Some(id) = drive_id(&DRIVE_SWITCH_IDS, &root) else {
            continue;
        };
        let on = !s.search_skipped_drives.iter().any(|d| same_path(d, &root));
        let target = root.clone();
        rows.push(row(
            Icon::Drive,
            SharedString::from(root.display().to_string()),
            None,
            switch(id, on, move |st| {
                let before = st.search_skipped_drives.len();
                st.search_skipped_drives.retain(|d| !same_path(d, &target));
                if st.search_skipped_drives.len() == before {
                    st.search_skipped_drives.push(target.clone());
                }
            }),
        ));
    }
    for (ix, folder) in s.search_excluded.iter().enumerate() {
        let target = folder.clone();
        rows.push(network_row(
            ("search-excluded-readd", ix),
            Icon::Folder,
            folder,
            Some(t!("settings.search_network_excluded").into_owned()),
            true,
            t!("settings.search_network_readd").into_owned(),
            move |st| st.search_excluded.retain(|p| !same_path(p, &target)),
        ));
    }
    rows
}

/// Location row in the settings row format: icon, path and status, and an action button (stop
/// searching / restore).
fn network_row(
    id: (&'static str, usize),
    icon: Icon,
    root: &std::path::Path,
    state: Option<String>,
    dimmed: bool,
    action: String,
    apply: impl Fn(&mut Settings) + 'static,
) -> AnyElement {
    let apply = std::rc::Rc::new(apply);
    // Like every settings button: a Tab stop, named with its row for a screen reader.
    let button = crate::components::Button::new(id, action)
        .in_row()
        .key_stop()
        .into_div()
        .on_click(move |_: &ClickEvent, _, cx: &mut App| {
            let apply = Rc::clone(&apply);
            set(cx, move |st| apply(st));
        });
    div()
        .min_h(card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .child(row_icon(
            icon,
            if dimmed {
                theme::text_disabled()
            } else {
                theme::text_muted()
            },
        ))
        .child(
            row_text(
                SharedString::from(root.display().to_string()),
                state.map(|text| row_desc(Cow::Owned(text))),
            )
            .when(dimmed, |d| d.text_color(theme::text_muted())),
        )
        .child(div().flex_none().child(button))
        .into_any_element()
}
