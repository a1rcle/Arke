//! The Windows menu under "Show more options": asked for from the menu host as the menu opens,
//! put in place when it comes, its commands pinned to the top, and its items run.

use std::sync::Arc;
use std::time::Instant;

use gpui::{Context, Pixels, Point, Window};
use rust_i18n::t;

use super::{
    ContextMenu, MenuCommand, MenuEntry, MenuItem, ShellMenuEvent, error_line, next_request,
    placeholder,
};
use crate::explorer::{AppEvent, Explorer, spawn_thread};
use crate::media::MenuIcon;
use crate::settings::SettingsStore;
use crate::shell::{ShellMenu, ShellMenuEntry};

impl ContextMenu {
    /// Places pinned Windows commands directly above "Show more options", in pin order, skipping
    /// ones
    /// not in this menu. Previously placed rows are removed first, so calling again after a pin
    /// change
    /// is enough. Open submenus and the highlighted row shift accordingly.
    /// Pinned rows drawn ahead (`coming`) whose source turned out not to have them: no longer
    /// drawn, and a click waiting on one is dropped.
    pub(super) fn drop_coming(&mut self, keys: &[String]) {
        self.coming.retain(|k| !keys.contains(k));
        if self.pending.as_ref().is_some_and(|p| keys.contains(p)) {
            self.pending = None;
        }
    }

    /// Puts the host's own "Send to" under "Show more options" in place of Windows', once both
    /// are in. Its rows run in their own menu (their session), like a pinned command's.
    pub(super) fn apply_send_to(&mut self) {
        let Some((label, targets)) = &self.send_to else {
            return;
        };
        let Some(MenuEntry::Submenu { children, .. }) =
            self.shell_slot.and_then(|ix| self.entries.get_mut(ix))
        else {
            return;
        };
        for entry in children.iter_mut() {
            if let MenuEntry::Submenu {
                label: l,
                children: c,
                lazy,
                ..
            } = entry
                && l == label
            {
                c.clone_from(targets);
                *lazy = None;
            }
        }
    }

    pub(super) fn sync_pinned(&mut self, pinned: &[String]) {
        let Some(slot) = self.shell_slot else {
            return;
        };
        let start = slot - self.pinned_rows;
        let whole_in = self.shell_session.is_some() && !self.whole_partial;
        let mut found: Vec<MenuEntry> = Vec::new();
        if let Some(MenuEntry::Submenu { children, .. }) = self.entries.get(slot) {
            // From the whole Windows menu once it's in, until then from the sources read on
            // their own, and for the ones known to be coming, their row ahead of them. A pinned
            // submenu comes whole, its rows filled the same way as under "More options" (#88).
            for key in pinned {
                if let Some(entry) = find_pinned(children, key).or_else(|| {
                    self.parts
                        .iter()
                        .find_map(|(_, entries)| find_pinned(entries, key))
                }) {
                    remember_pin(key, entry);
                    found.push(entry.clone());
                } else if !whole_in
                    && let Some(ix) = self.coming.iter().position(|k| k == key)
                    && let Some(row) = coming_row(key, ix)
                {
                    found.push(row);
                }
            }
        }
        // The pinned rows before, by key, so an open pinned submenu or the highlight stays on
        // its row.
        let before: Vec<Option<String>> = self.entries[start..slot]
            .iter()
            .map(|e| entry_pin(e).map(str::to_owned))
            .collect();
        let after: Vec<Option<String>> = found
            .iter()
            .map(|e| entry_pin(e).map(str::to_owned))
            .collect();
        let added = found.len();
        self.entries.splice(start..slot, found);
        let new_slot = start + added;
        // Where a row now is; `None` for a pinned row that went away.
        let shift = |ix: usize| {
            if ix >= slot {
                Some(ix + new_slot - slot)
            } else if ix >= start {
                let key = before.get(ix - start).cloned().flatten();
                key.and_then(|key| after.iter().position(|k| k.as_ref() == Some(&key)))
                    .map(|at| start + at)
            } else {
                Some(ix)
            }
        };
        if let Some(&first) = self.open.first() {
            if let Some(first) = shift(first) {
                self.open[0] = first;
            } else {
                // Its pinned submenu went away: closed.
                self.open.clear();
                self.highlighted = Some(start);
            }
        } else {
            // Highlight was on a pinned row that went away: on the first pinned row (or "Show
            // more options").
            self.highlighted = self.highlighted.map(|ix| shift(ix).unwrap_or(start));
        }
        self.shell_slot = Some(new_slot);
        self.pinned_rows = added;
        // The keyboard went into a pinned submenu while it still showed "Loading…": its first
        // row once it has one.
        if self.keyboard
            && self.highlighted.is_none()
            && self.open.len() == 1
            && (start..new_slot).contains(&self.open[0])
        {
            self.highlighted = self.level(1).iter().position(MenuEntry::selectable);
        }
    }
}

impl Explorer {
    /// Asks the menu process for the Windows context menu as soon as the menu opens; "Show more
    /// options"
    /// shows "Loading..." until then. If prefetch is off, it's read when the submenu is opened.
    pub(super) fn ensure_shell_menu(&mut self) {
        let Some(mut menu) = self.context_menu.open.take() else {
            return;
        };
        let opened = menu.shell_slot.is_some() && menu.open.first() == menu.shell_slot.as_ref();
        if opened && menu.shell_request.is_none() && menu.shell_session.is_none() {
            self.request_shell_menu(&mut menu);
        }
        self.context_menu.open = Some(menu);
    }

    /// Requests the menu for the selected items, or the folder background menu for empty space.
    pub(super) fn request_shell_menu(&self, menu: &mut ContextMenu) {
        let Some((paths, background)) = self.menu_paths(menu) else {
            return;
        };
        let extended = menu.extended;
        let request = next_request();
        menu.shell_request = Some(request);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("more-options", move || {
            let started = Instant::now();
            let result = shell.shell_menu(&paths, background, extended);
            // What a slow menu was waiting on can be named from the log (#278).
            if let Ok(menu) = &result {
                let names: Vec<&str> = menu.filling.iter().map(|(_, l)| l.as_str()).collect();
                log::info!(
                    "more options: {} ms{}{}",
                    started.elapsed().as_millis(),
                    if menu.partial { ", partly read" } else { "" },
                    if names.is_empty() {
                        String::new()
                    } else {
                        format!(", filling after: {}", names.join(", "))
                    }
                );
            }
            let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::Whole {
                request,
                result,
            }));
        });
    }

    /// Windows menu is ready: if it's still the same menu (not closed or replaced), put it under
    /// "Show
    /// more options"; otherwise release it.
    pub(in crate::explorer) fn handle_shell_menu(
        &mut self,
        request: u64,
        result: Result<ShellMenu, crate::shell::ShellError>,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self
            .context_menu
            .open
            .as_mut()
            .filter(|m| m.shell_request == Some(request))
        else {
            if let Ok(shell_menu) = result {
                self.services.shell.release_shell_menu(shell_menu.session);
            }
            return;
        };
        menu.shell_request = None;
        menu.whole_request = Some(request);
        let hint = !SettingsStore::global(cx).read(cx).settings.pin_hint_seen;
        let mut filling = Vec::new();
        let children = match result {
            Ok(shell_menu) => {
                filling = shell_menu.filling.iter().map(|(ix, _)| *ix).collect();
                menu.left_filling.clone_from(&filling);
                menu.shell_session = Some(shell_menu.session);
                menu.whole_partial = shell_menu.partial;
                let entries: Vec<MenuEntry> = without_duplicates(shell_menu.entries, &menu.entries)
                    .into_iter()
                    .map(|e| MenuEntry::from_shell_in(e, &[], None))
                    .collect();
                if entries.is_empty() {
                    vec![placeholder(t!("menu.no_more_options"))]
                } else if hint {
                    // Once: what the pins next to the commands do.
                    menu.pin_hint = true;
                    let mut entries = entries;
                    entries.extend([MenuEntry::Separator, placeholder(t!("menu.pin_hint"))]);
                    entries
                } else {
                    entries
                }
            }
            Err(e) => vec![error_line(t!("menu.load_failed", error = e))],
        };
        if let Some(MenuEntry::Submenu { children: c, .. }) =
            menu.shell_slot.and_then(|ix| menu.entries.get_mut(ix))
        {
            *c = children;
        }
        menu.apply_send_to();
        let pinned = SettingsStore::global(cx)
            .read(cx)
            .settings
            .menu_pinned
            .clone();
        menu.sync_pinned(&pinned);
        let slot = menu.shell_slot;
        self.run_pending_pin(cx);
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        // Keyboard already entered "Show more options" while it held only the disabled "Loading..."
        // row:
        // select the first item.
        if menu.open.len() == 1
            && menu.open.first() == slot.as_ref()
            && menu.highlighted.is_none()
            && menu.keyboard
        {
            menu.highlighted = menu.level(1).iter().position(MenuEntry::selectable);
        }
        cx.notify();
        if let Some(menu) = self.context_menu.open.as_ref() {
            self.learn_pin_owners(menu, request, cx);
        }
        self.fill_lazy_for_pins(cx);
        self.fill_left_filling(&filling);
    }

    /// A pinned row clicked before its source answered: runs it now that it is in, or forgets it
    /// once the whole Windows menu has come without it.
    pub(super) fn run_pending_pin(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let Some(key) = menu.pending.clone() else {
            return;
        };
        let real = menu.entries.iter().find_map(|e| match e {
            MenuEntry::Item(i)
                if i.pin.as_deref() == Some(key.as_str())
                    && !matches!(i.command, MenuCommand::PinPending(_)) =>
            {
                Some((i.command, i.enabled))
            }
            _ => None,
        });
        match real {
            Some((command, enabled)) => {
                menu.pending = None;
                let Some(owner) = menu.owner.filter(|_| enabled) else {
                    return;
                };
                let this = cx.entity();
                cx.defer(move |cx| {
                    let _ = owner.update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| this.run_menu_command(command, window, cx));
                    });
                });
            }
            None if menu.shell_request.is_none() && !menu.whole_partial => menu.pending = None,
            None => {}
        }
    }

    /// Pins or unpins a Windows command (pin icon on rows in "Show more options"); an open menu
    /// updates immediately.
    pub(crate) fn toggle_shell_pin(&mut self, key: &str, cx: &mut Context<Self>) {
        let key = key.to_string();
        let mut added = true;
        let pinned = SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    if let Some(at) = s.menu_pinned.iter().position(|k| *k == key) {
                        added = false;
                        s.menu_pinned.remove(at);
                        s.menu_pin_seen.remove(&key);
                        if let Some(owner) = s.menu_pin_owners.remove(&key)
                            && !s.menu_pin_owners.values().any(|o| *o == owner)
                        {
                            s.menu_pin_types.remove(&owner);
                        }
                    } else {
                        s.menu_pinned.push(key);
                    }
                },
                cx,
            );
            store.settings.menu_pinned.clone()
        });
        if let Some(menu) = self.context_menu.open.as_mut() {
            menu.sync_pinned(&pinned);
        }
        // Pinned from the whole Windows menu, which is in: where it comes from is learned now,
        // so it shows on its own from the very next menu, not the one after.
        if added
            && let Some(menu) = self.context_menu.open.as_ref()
            && let Some(request) = menu.whole_request
        {
            self.learn_pin_owners(menu, request, cx);
        }
        cx.notify();
    }

    /// Runs a Windows menu item on a background STA thread; some commands open windows.
    pub(super) fn invoke_shell_menu(
        &self,
        session: u64,
        id: u32,
        position: Point<Pixels>,
        window: &Window,
    ) {
        let scale = window.scale_factor();
        let client = (
            (f32::from(position.x) * scale).round() as i32,
            (f32::from(position.y) * scale).round() as i32,
        );
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let owner = self.owner;
        spawn_thread("shell-command", move || {
            if let Err(e) = shell.invoke_shell_menu(session, id, client, owner) {
                let _ = tx.send(AppEvent::Notice(Err(t!(
                    "error.system_menu_failed",
                    error = e
                )
                .into_owned())));
            }
        });
    }
}

/// Windows menu items that only File Explorer itself may run: from any other program Windows
/// answers "access denied" (#344). Files hides them too.
const EXPLORER_ONLY_VERBS: &[&str] = &["pintostartscreen", "unpinfromstartscreen"];

/// Drops items from "Show more options" that Arke's menu already has (open, cut, copy, delete,
/// ...), matched by standard Windows verbs like Files does, and the ones only File Explorer may
/// run. Only the top level is filtered.
fn without_duplicates(shell: Vec<ShellMenuEntry>, ours: &[MenuEntry]) -> Vec<ShellMenuEntry> {
    use MenuCommand as C;
    let verbs: Vec<&str> = ours
        .iter()
        // The icon button row holds Arke commands too.
        .flat_map(|e| match e {
            MenuEntry::Item(i) => vec![i.command],
            MenuEntry::Actions(items) => items.iter().map(|i| i.command).collect(),
            _ => Vec::new(),
        })
        .flat_map(|command| match command {
            C::Open => &["open", "explore"][..],
            C::OpenInNewTab => &["opennewtab"][..],
            C::Cut => &["cut"][..],
            C::Copy => &["copy"][..],
            C::Paste => &["paste"][..],
            C::Refresh => &["refresh"][..],
            C::Rename => &["rename"][..],
            C::Delete => &["delete"][..],
            C::CopyPath => &["copyaspath"][..],
            C::Properties => &["properties"][..],
            C::OpenInNewWindow => &["opennewwindow"][..],
            _ => &[][..],
        })
        .copied()
        .chain(EXPLORER_ONLY_VERBS.iter().copied())
        .collect();
    let kept = shell
        .into_iter()
        .filter(|e| match e {
            ShellMenuEntry::Item {
                verb: Some(verb), ..
            } => !verbs.iter().any(|v| v.eq_ignore_ascii_case(verb)),
            _ => true,
        })
        .collect();
    crate::shell::tidy_separators(kept)
}

/// Pin key of a Windows menu item: enclosing submenu names and its own, joined with " › ".
/// Quoted parts of a label (usually a file name, as in `Add to "photos.zip"`) become `…` so the
/// key still matches for other files.
pub(crate) fn pin_key(path: &[&str]) -> String {
    path.iter()
        .map(|label| {
            let mut out = String::with_capacity(label.len());
            let mut closing: Option<char> = None;
            for c in label.chars() {
                match closing {
                    Some(end) if c == end => {
                        out.push(c);
                        closing = None;
                    }
                    Some(_) => {}
                    None => {
                        out.push(c);
                        let end = match c {
                            '"' => Some('"'),
                            '“' => Some('”'),
                            // CJK corner brackets, used in localized labels on zh/ja systems.
                            '「' => Some('」'),
                            '『' => Some('』'),
                            _ => None,
                        };
                        if end.is_some() {
                            out.push('…');
                            closing = end;
                        }
                    }
                }
            }
            out.trim().to_string()
        })
        .collect::<Vec<_>>()
        .join(" › ")
}

/// Remembers how pinned row `key` looked, for drawing it ahead next time (`menu_pin_looks`).
fn remember_pin(key: &str, entry: &MenuEntry) {
    let (icon, submenu) = match entry {
        MenuEntry::Item(item) => (item.icon.as_ref().map(MenuIcon::original), false),
        MenuEntry::Submenu { icon, .. } => (icon.as_ref().map(MenuIcon::original), true),
        MenuEntry::Actions(_) | MenuEntry::Separator => return,
    };
    crate::menu_pin_looks::remember(key, icon, submenu);
}

/// Whether pinned row `key` was last seen as a whole submenu: drawn ahead as one
/// (`coming_row`), and in the settings preview.
pub(crate) fn pin_is_submenu(key: &str) -> bool {
    crate::menu_pin_looks::is_submenu(key)
}

/// The row of a pinned command known to show, before its source answers: its label from the
/// pin key (left out when the key shortened a quoted part), its icon as last seen. A pinned
/// submenu shows "Loading…" inside until it is in.
fn coming_row(key: &str, ix: usize) -> Option<MenuEntry> {
    let label = key.rsplit(" › ").next()?.trim();
    if label.is_empty() || label.contains('…') {
        return None;
    }
    let icon = crate::menu_pin_looks::icon(key).map(MenuIcon::new);
    if pin_is_submenu(key) {
        return Some(MenuEntry::Submenu {
            label: label.to_string().into(),
            access: None,
            enabled: true,
            icon,
            glyph: None,
            children: vec![placeholder(t!("menu.loading"))],
            shell: true,
            lazy: None,
            key: None,
            pin: Some(key.to_string()),
        });
    }
    Some(MenuEntry::Item(MenuItem {
        label: label.to_string().into(),
        access: None,
        shortcut: None,
        command: MenuCommand::PinPending(ix),
        enabled: true,
        icon,
        glyph: None,
        checked: false,
        bold: false,
        danger: false,
        pin: Some(key.to_string()),
        verb: None,
    }))
}

/// Pin key of a Windows menu row, an item's or a whole submenu's.
pub(super) fn entry_pin(entry: &MenuEntry) -> Option<&str> {
    match entry {
        MenuEntry::Item(item) => item.pin.as_deref(),
        MenuEntry::Submenu { pin, .. } => pin.as_deref(),
        MenuEntry::Actions(_) | MenuEntry::Separator => None,
    }
}

/// Finds the row with pin key `key` in a Windows menu, an item or a whole submenu, including
/// inside submenus.
pub(super) fn find_pinned<'a>(entries: &'a [MenuEntry], key: &str) -> Option<&'a MenuEntry> {
    entries.iter().find_map(|entry| {
        if entry_pin(entry) == Some(key) {
            return Some(entry);
        }
        match entry {
            MenuEntry::Submenu { children, .. } => find_pinned(children, key),
            _ => None,
        }
    })
}

#[cfg(test)]
mod submenu_tests {
    #[test]
    fn pin_keys_ignore_quoted_file_names() {
        use super::pin_key;
        assert_eq!(
            pin_key(&["7-Zip", "Add to \"photos.zip\""]),
            "7-Zip › Add to \"…\""
        );
        assert_eq!(
            pin_key(&["7-Zip", "Add to \"report.zip\""]),
            pin_key(&["7-Zip", "Add to \"photos.zip\""])
        );
        // zh-TW "Open with Notepad": CJK corner brackets quote the app name.
        assert_eq!(pin_key(&["以「記事本」開啟 "]), "以「…」開啟");
        // zh-CN quotes with curly double quotes: 7-Zip's "Add to photos.zip".
        assert_eq!(
            pin_key(&["7-Zip", "添加到“photos.zip”"]),
            pin_key(&["7-Zip", "添加到“report.zip”"])
        );
        assert_eq!(pin_key(&["添加到“photos.zip”"]), "添加到“…”");
        assert_eq!(pin_key(&["Send to", "Desktop"]), "Send to › Desktop");
    }
}
