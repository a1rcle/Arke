//! The pane row's controls: the search box the top bar places, and the context bar's folder and
//! selection actions, view switcher, Copy/Move to the other pane, what folds into "⋯", and the
//! info text about the folder or selection.

use rust_i18n::t;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use arke_core::format::format_count;
use arke_core::search::MAX_HITS;
use gpui::{
    AnyElement, App, ClickEvent, Context, MouseButton, MouseDownEvent, Pixels, SharedString,
    Window, div, prelude::*, px, svg,
};

use super::super::fold::{self, Info, RowLayout, RowParts, SelectionLayout, SelectionParts};
use super::super::layout;
use super::super::ops::DeletePermanently;
use super::super::toolbar::ToolbarStop as _;
use super::super::{
    CopyFiles, CutFiles, DeleteFiles, Explorer, ExplorerEvent, NewFolder, OpenSelected, PasteFiles,
    RenameFile, ViewColumns, ViewDetails, ViewMode,
};
use super::Tone;
use super::buttons::vertical_divider;
use super::cells::lists_shares;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// Below this pane width context bar buttons show icons only
fn compact_bar() -> gpui::Pixels {
    crate::theme::scaled_px(860.)
}
/// Below this pane width "Copy to/Move to the other side" show icons only (split view)
fn peer_labels_min() -> gpui::Pixels {
    crate::theme::scaled_px(600.)
}

impl Explorer {
    /// The search box at `width` (see [`super::super::top_bar`]). At the width of a button it
    /// shows only its magnifier until clicked (or Ctrl+F). Its conditions are tokens before the
    /// text, counted in one when the box is too narrow for them (`search_tokens.rs`).
    pub(in crate::explorer) fn render_filter_box(
        &mut self,
        state: layout::SearchBox,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let focused = state == layout::SearchBox::Typing;
        let active = !self.query.is_empty() || self.search.mode;
        let collapsed = width <= theme::h_ctl();
        // Not in use but holding text: it shows from its start and ends in "…"; the tooltip has
        // all of it.
        let summary = !focused && !collapsed && !self.query.is_empty();
        // The text after the tokens.
        let typed = SharedString::from(self.filter_input.read(cx).text().to_owned());
        let counted = !self.filter_terms.is_empty()
            && !self.tokens_fit(width, self.search_chrome_width(window), window, cx);
        let tokens = if collapsed {
            None
        } else {
            self.render_tokens(counted, cx)
        };
        let filter_box = div()
            .id("filter-box")
            .debug_selector(|| "filter-box".to_owned())
            .key_context("FilterBar")
            .on_action(cx.listener(Self::filter_to_list))
            // Backspace at the start of the text takes the last token.
            .capture_action(
                cx.listener(|this, _: &crate::text_input::Backspace, _, cx| {
                    if this.backspace_into_tokens(cx) {
                        cx.stop_propagation();
                    }
                }),
            )
            .w_full()
            .map(|d| Self::search_box_presses(d, collapsed, summary, cx))
            .overflow_hidden()
            .when(collapsed, |d| {
                d.tooltip_below(if self.query.is_empty() {
                    t!("filter.placeholder").into_owned()
                } else {
                    self.query.clone()
                })
            })
            .when(summary, |d| d.tooltip_below(self.query.clone()))
            .h(theme::h_ctl())
            .flex()
            .items_center()
            .gap(theme::s_6())
            .when(collapsed, gpui::Styled::justify_center)
            .when(!collapsed, |d| d.pl(theme::s_12()).pr(theme::s_4()))
            .rounded(theme::r_8())
            .border_1()
            .map(|d| {
                let (fill, line) = crate::components::search_field(focused, active);
                d.bg(fill).border_color(line)
            })
            .child(
                svg()
                    .path(Icon::Search.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(if active {
                        theme::text_muted()
                    } else {
                        theme::text_subtle()
                    }),
            )
            .children(tokens)
            // Clip overflowing text so it doesn't draw under the scope chip.
            .when(!collapsed, |d| {
                d.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .when(summary, |d| {
                            d.relative()
                                .truncate()
                                .text_color(theme::text())
                                .child(self.search_summary_measure())
                                .child(typed)
                        })
                        .when(!summary, |d| d.child(self.filter_input.clone())),
                )
            })
            .when(!self.query.is_empty() && !collapsed, |d| {
                d.child(Self::filter_clear(cx))
            })
            // Scope other than "this folder": show it on the right.
            .when(!collapsed, |d| d.children(self.render_scope_chip(focused, cx)));
        let filter_box = Self::bind_scope_actions(filter_box, cx);
        div()
            .relative()
            .flex_none()
            .w(width)
            .min_w(theme::h_ctl())
            .child(filter_box)
            // While the box has focus, the scope strip shows below (this folder / subfolders / this
            // PC). It collapses once typing starts so it doesn't cover the list (Tab or the scope
            // chip reopens it).
            // Not while the box's edit menu is open (right-click on the empty box): the menu is
            // what was asked for.
            .when(
                focused
                    && !self.panel.dismissed
                    && (self.query.is_empty() || self.panel.strip_open)
                    && !self.filter_input.read(cx).menu_open(),
                |d| d.child(self.render_scope_strip(width, window, cx)),
            )
    }

    /// The × in the filter box: clear the text and go back to "this folder".
    fn filter_clear(cx: &mut Context<Self>) -> impl IntoElement {
        crate::components::IconButton::new("filter-clear", Icon::Close, t!("a11y.clear_filter"))
            .size(crate::components::IconButtonSize::Small)
            .into_div()
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.reset_filter(cx);
                window.focus(&this.list_focus, cx);
                cx.notify();
            }))
    }

    // ───────────────────────── Context bar ─────────────────────────

    /// Shorter texts in the pane row (in split view or when the pane is narrow).
    pub(in crate::explorer) fn compact_bar(&self) -> bool {
        self.pane.split || self.measured.bar_width < compact_bar()
    }

    /// With nothing selected, the pane row's end before the view buttons: paste and new folder.
    /// The folder's item count is in the status row under the list (#528).
    pub(in crate::explorer) fn render_folder_actions(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .relative()
            .child(self.info_probe())
            .flex()
            .min_w_0()
            // Squeezed past its buttons (a small window at a large scale): cut off, rather than
            // drawn over the view buttons.
            .overflow_hidden()
            .items_center()
            .gap(theme::s_4())
            .child(self.render_folder_buttons(compact, cx))
            .into_any_element()
    }

    /// The folder's info that never folds: the comparison's chip, paste and new folder, measured
    /// for the row (#474).
    fn render_folder_buttons(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        // A server's share list takes no new items.
        let loaded = self.model.is_some() && !lists_shares(self.current_path());
        let can_paste = loaded && !self.search.mode && self.services.shell.clipboard_has_files();
        div()
            .relative()
            .child(slot_probe(&self.row_slots.rest))
            .flex()
            .min_w_0()
            .items_center()
            .gap(theme::s_4())
            .children(self.render_compare_chip(cx))
            .when(can_paste, |d| {
                d.child(action_button(
                    "paste",
                    Icon::Paste,
                    t!("ctx.paste"),
                    Tone::Normal,
                    compact,
                    cx.listener(|this, _: &ClickEvent, w, cx| this.paste_files(&PasteFiles, w, cx)),
                ))
            })
            // Regular button, not accent: new folder isn't common enough to be the loudest thing on
            // screen.
            .when(loaded && !self.search.mode, |d| {
                d.child(action_button(
                    "new-folder",
                    Icon::FolderPlus,
                    t!("ctx.new_folder"),
                    Tone::Normal,
                    compact,
                    cx.listener(|this, _: &ClickEvent, w, cx| this.new_folder(&NewFolder, w, cx)),
                ))
            })
    }

    /// View tools: sort, details/icons/columns with the view options flyout, preview pane, split.
    /// The first ones fold as `fold` says (#474): the switcher gives way to the view options
    /// button alone, Sort moves into "⋯" (the selection's, or one here with nothing selected).
    pub(in crate::explorer) fn render_view_controls(
        &self,
        fold: &RowLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // Split panes are half width: the switcher is always folded into the view options button
        // there (the flyout has the same choices), leaving room for Copy to/Move to.
        let switcher = fold.switcher() && !self.pane.split;
        let tools = div()
            .relative()
            .child(self.tools_probe())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .when(fold.tools_more(), |d| d.child(more_button("row-more", cx)))
            // Search results keep their own order (relevance, or their headers).
            .when(!self.search.mode && !fold.sort_folded(), |d| {
                d.child(self.render_sort_options(window, cx))
            })
            .when(switcher, |d| d.child(self.render_view_switcher(window, cx)))
            .when(!switcher, |d| {
                d.child(self.render_view_options(false, window, cx))
            })
            .when(self.pane.pair_toggles && !fold.toggles_folded(), |d| {
                d.child(self.render_dual_toggles(cx))
            });
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .child(tools)
            .child(preview_button(self.display.preview_pane, cx))
            .child(split_button(
                self.pane.split,
                cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ExplorerEvent::ToggleSplit)),
            ))
    }

    /// Details, Icons and Columns, with the view options flyout's chevron at the end.
    fn render_view_switcher(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The shared segmented control, as the search scope strip: a recessed track with the
        // current view raised in it.
        crate::components::Segmented::new()
            .into_div()
            .debug_selector(|| "view-switcher".to_owned())
            .flex_none()
            .items_center()
            .child(segment(
                "view-details",
                Icon::ViewList,
                self.view_mode == ViewMode::Details,
                t!("ctx.view_details"),
                cx.listener(|this, _: &ClickEvent, w, cx| {
                    this.view_details(&ViewDetails, w, cx);
                }),
            ))
            .child(segment(
                "view-icons",
                Icon::ViewGrid,
                self.view_mode == ViewMode::Icons,
                self.icons.size.tooltip(),
                cx.listener(|this, _: &ClickEvent, _, cx| this.show_icons(cx)),
            ))
            .child(segment(
                "view-columns",
                Icon::ViewColumns,
                self.view_mode == ViewMode::Columns,
                t!("ctx.view_columns"),
                cx.listener(|this, _: &ClickEvent, w, cx| {
                    this.view_columns(&ViewColumns, w, cx);
                }),
            ))
            .child(self.render_view_options(true, window, cx))
    }

    /// A click on a Delete button: Shift deletes permanently after asking, as in File Explorer.
    fn delete_clicked(&mut self, e: &ClickEvent, w: &mut Window, cx: &mut Context<Self>) {
        if e.modifiers().shift {
            self.delete_permanently(&DeletePermanently, w, cx);
        } else {
            self.delete_files(&DeleteFiles, w, cx);
        }
    }

    /// The selection's buttons in the pane row, drawn as `layout` says (see [`Self::row_layout`]).
    /// How many are selected and their size are in the status row under the list (#528).
    pub(in crate::explorer) fn render_selection_actions(
        &self,
        layout: SelectionLayout,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = self.selection.len();
        // Split view with both sides on different folders: Copy to/Move to take the room of the
        // regular buttons. Same folder: they'd copy items onto themselves, so they're left out and
        // the regular buttons come back.
        let order = hide_order(self.peer_target().is_some(), count);
        if layout.folded() {
            return self.render_folded_selection(cx);
        }
        let shows = |act: Act| {
            order
                .iter()
                .position(|a| *a == act)
                .is_some_and(|ix| layout.shows(ix))
        };
        let peer_actions = self.render_peer_actions(
            layout.labels,
            shows(Act::CopyToPeer),
            shows(Act::MoveToPeer),
            cx,
        );
        let row = div()
            .debug_selector(|| "selection-actions".to_owned())
            .relative()
            .child(self.info_probe())
            .flex()
            .min_w_0()
            .items_center()
            .gap(theme::s_4())
            .overflow_hidden()
            .children(peer_actions);
        Self::add_selection_buttons(row, shows, cx)
            // The buttons that didn't fit, in the selection's menu.
            .when(layout.more(), |d| d.child(more_button("sel-more", cx)))
            .into_any_element()
    }

    /// Adds to the selection's `row` the regular buttons that `shows` keeps there, in drawing
    /// order: Open, Cut, Copy, Rename and Delete.
    fn add_selection_buttons(
        row: gpui::Div,
        shows: impl Fn(Act) -> bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        // Action buttons are always icon-only to keep the bar uncluttered.
        let compact = true;
        row
            // Next to Copy to/Move to there are no Open, Cut, Copy and Rename buttons: Enter,
            // Ctrl+X, Ctrl+C, F2 and the context menu still work.
            .when(shows(Act::Open), |d| {
                d.child(action_button(
                    "sel-open",
                    Icon::ArrowRight,
                    t!("sel.open"),
                    Tone::Normal,
                    compact,
                    cx.listener(|this, _: &ClickEvent, w, cx| {
                        this.open_selected(&OpenSelected, w, cx);
                    }),
                ))
            })
            .when(shows(Act::Cut), |d| {
                d.child(action_button(
                    "sel-cut",
                    Icon::Cut,
                    t!("sel.cut"),
                    Tone::Normal,
                    compact,
                    cx.listener(|this, _: &ClickEvent, w, cx| this.cut_files(&CutFiles, w, cx)),
                ))
            })
            .when(shows(Act::Copy), |d| {
                d.child(action_button(
                    "sel-copy",
                    Icon::Copy,
                    t!("sel.copy"),
                    Tone::Normal,
                    compact,
                    cx.listener(|this, _: &ClickEvent, w, cx| this.copy_files(&CopyFiles, w, cx)),
                ))
            })
            .when(shows(Act::Rename), |d| {
                d.child(action_button(
                    "sel-rename",
                    Icon::Rename,
                    t!("sel.rename"),
                    Tone::Normal,
                    compact,
                    cx.listener(|this, _: &ClickEvent, w, cx| {
                        this.rename_file(&RenameFile, w, cx);
                    }),
                ))
            })
            .when(shows(Act::Delete), |d| {
                d.child(action_button(
                    "sel-delete",
                    Icon::Trash,
                    t!("sel.delete"),
                    Tone::Danger,
                    compact,
                    cx.listener(Self::delete_clicked),
                ))
            })
    }

    /// The widths the selection's layouts are made of (see [`fold`]), from the tokens they are
    /// drawn with: the buttons in `order` and, in split view (`peer`), what Copy to/Move to's
    /// labels add.
    fn selection_parts(
        &self,
        order: &[Act],
        peer: Option<&Path>,
        window: &Window,
    ) -> SelectionParts {
        let divider = px(1.) + theme::s_4() * 2.;
        let icon_button = theme::s_6() * 2. + theme::icon();
        // Outlined: a 1 px border on each side.
        let outlined = theme::s_8() * 2. + theme::icon() + px(2.);
        let buttons = order
            .iter()
            .map(|act| {
                let w = match act {
                    Act::MoveToPeer => outlined,
                    // With the divider that ends Copy to/Move to, 4 px after them.
                    Act::CopyToPeer => outlined + theme::s_4() + divider,
                    _ => icon_button,
                };
                f32::from(w)
            })
            .collect();
        let labels = peer
            .filter(|_| self.measured.paper_width >= peer_labels_min())
            .map_or(px(0.), |peer| {
                let name = peer_name(peer);
                [
                    t!("sel.copy_to", name = name),
                    t!("sel.move_to", name = name),
                ]
                .iter()
                .map(|label| {
                    let text = super::super::top_bar::text_width(
                        label,
                        theme::fs_12(),
                        gpui::FontWeight::NORMAL,
                        window,
                    )
                    .ceil();
                    // The gap between the icon and the label.
                    theme::s_6() + text
                })
                .fold(px(0.), |sum, w| sum + w)
            });
        SelectionParts {
            buttons,
            labels: f32::from(labels),
            more: f32::from(theme::h_ctl_sm()),
            gap: f32::from(theme::s_4()),
        }
    }

    /// How the pane row fits next to the path bar's share of it (#388, #474, #528): the view
    /// switcher gives way to the view options button, Sort moves into "⋯", the selection's
    /// buttons move into "⋯" one at a time (see [`fold`]). The share comes from the pane's width
    /// alone ([`Self::path_bar_share`]), so the folder shown, deep or not, changes nothing here;
    /// the path bar collapses levels in whatever box it gets. The room is what the path bar, the
    /// row's info (the folder's buttons or the selection's) and the view tools that fold took on
    /// the last frame: their sum doesn't change with what they show, so the choice settles at
    /// once. With nothing selected the info stays as wide as it was drawn. Before the row was
    /// laid out, the pane's width decides between everything and everything folded.
    pub(in crate::explorer) fn row_layout(&self, selecting: bool, window: &Window) -> RowLayout {
        let info = if selecting {
            let count = self.selection.len();
            let peer = self.peer_target();
            let order = hide_order(peer.is_some(), count);
            Info::Selection(self.selection_parts(order, peer, window))
        } else {
            Info::Folder {
                rest: f32::from(self.row_slots.rest.get()),
            }
        };
        // Synchronized browsing and compare (the last pane of a split tab): 28 px each, 4 apart,
        // and the gap before them. A pinned tab has no synchronized browsing.
        let toggles = if self.pane.pair_toggles {
            let n = if self.locked { 1. } else { 2. };
            (theme::s_6() * 2. + theme::icon()) * n + theme::s_4() * n
        } else {
            px(0.)
        };
        // The view options button: padding, the view's icon, a gap and the chevron.
        let view = theme::s_6() * 2. + theme::icon() + theme::s_2() + theme::icon_sm();
        let parts = RowParts {
            // Padding, Details, Icons and Columns, the chevron, 2 px apart.
            switcher: f32::from(if self.pane.split {
                view
            } else {
                theme::s_2() * 2. + theme::scaled_px(28.) * 3. + theme::s_20() + theme::s_2() * 3.
            }),
            view: f32::from(view),
            // As wide as the view options button, and a gap.
            sort: if self.search.mode {
                0.
            } else {
                f32::from(view + theme::s_4())
            },
            toggles: f32::from(toggles),
            more: f32::from(theme::h_ctl_sm() + theme::s_4()),
            info,
        };
        let path = self.path_bar.slot.get();
        if path <= px(0.) {
            let needs = if self.pane.split { 600. } else { 720. };
            let room = if selecting && self.measured.paper_width < theme::scaled_px(needs) {
                0.
            } else {
                f32::INFINITY
            };
            return fold::row_layout(room, 0., &parts);
        }
        let (info, tools) = (self.row_slots.info.get(), self.row_slots.tools.get());
        let [path, info, tools] = [path, info, tools].map(f32::from);
        let room = path + info + tools;
        let share = self.path_bar_share();
        let layout = fold::row_layout(room, share, &parts);
        // Once per change: the row draws on every hover.
        let seen = (path, info, tools, share, layout);
        if log::log_enabled!(target: "arke::fold", log::Level::Debug)
            && self.row_slots.logged.replace(Some(seen)) != Some(seen)
        {
            let (info_width, tools_width) = parts.widths(&layout);
            log::debug!(
                target: "arke::fold",
                "room {room} = path slot {path} + info {info} + tools {tools}; path bar's share \
                 {share}, info {info_width} and tools {tools_width} wide: {layout:?}",
            );
        }
        layout
    }

    /// The width the path bar keeps in this pane's row, whatever folder it shows (#528): see
    /// [`fold::path_bar_width`], from the pane's width with the preview pane it spans.
    pub(super) fn path_bar_share(&self) -> f32 {
        fold::path_bar_width(
            f32::from(self.measured.bar_width),
            f32::from(theme::scaled_px(1.)),
        )
    }

    /// Tests: the width the path bar keeps in this pane's row.
    #[cfg(test)]
    pub(crate) fn path_bar_share_for_test(&self) -> Pixels {
        px(self.path_bar_share())
    }

    /// Tests: "⋯" pressed, wherever it is.
    #[cfg(test)]
    pub(crate) fn open_more_menu_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let size = window.viewport_size();
        self.open_more_menu(gpui::point(size.width / 2., size.height / 3.), window, cx);
    }

    /// Tests: the pane row's slots and what its layout was decided from, to say why a row came
    /// out as it did.
    #[cfg(test)]
    pub(crate) fn row_debug_for_test(&self) -> String {
        format!(
            "path slot {:?}, info {:?}, tools {:?}; {:?}",
            self.path_bar.slot.get(),
            self.row_slots.info.get(),
            self.row_slots.tools.get(),
            self.row_fold,
        )
    }

    /// Records the width of the pane row's info (the folder's or the selection's buttons) for
    /// [`Self::row_layout`], drawing once more when it changed, as the path bar's slot does
    /// (they change together, so this adds no frame of its own).
    fn info_probe(&self) -> impl IntoElement + use<> {
        slot_probe(&self.row_slots.info)
    }

    /// Records the width of the view tools that fold ("⋯", Sort, the view switcher or button) for
    /// [`Self::row_layout`], as [`Self::info_probe`] does.
    fn tools_probe(&self) -> impl IntoElement + use<> {
        slot_probe(&self.row_slots.tools)
    }

    /// The selection's "⋯" or the view tools' was pressed: the menu it opens has what the row
    /// folded into it. The selection's menu gets "Sort by" while Sort is folded (#474); the
    /// folder's background menu has it anyway.
    pub(super) fn open_more_menu(
        &mut self,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_early_menu();
        self.row_fold.menu_from_more = true;
        self.open_context_menu(position, window, cx);
        self.row_fold.menu_from_more = false;
    }

    /// The selection in a narrow pane: "⋯" alone, which opens the selection's context menu under
    /// it: open, cut, copy, rename, delete, copy or move to the other side are all there.
    fn render_folded_selection(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .debug_selector(|| "selection-actions".to_owned())
            .relative()
            .child(self.info_probe())
            .flex()
            .flex_none()
            .items_center()
            .child(more_button("sel-more", cx))
            .into_any_element()
    }

    /// The other pane's folder, when copying or moving there makes sense: split view with the other
    /// side somewhere else. Both sides on the same folder would copy items onto themselves.
    fn peer_target(&self) -> Option<&Path> {
        let peer = self.pane.peer.as_deref()?;
        (self.current_path() != Some(peer)).then_some(peer)
    }

    /// Split view: "Copy to/Move to the other side", naming the destination, as far as they are
    /// drawn (`copy`, `moves`; the rest is in "⋯"). In a narrow pane they show only their icons
    /// (the tooltip still names the destination), since a label cut down to "…" says nothing.
    fn render_peer_actions(
        &self,
        labels: bool,
        copy: bool,
        moves: bool,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let name = peer_name(self.peer_target().filter(|_| copy || moves)?);
        Some(
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap(theme::s_4())
                .when(copy, |d| {
                    d.child(peer_button(
                        "sel-copy-peer",
                        Icon::Copy,
                        t!("sel.copy_to", name = name),
                        "Alt+C",
                        labels,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.transfer_to_peer(false, cx);
                        }),
                    ))
                })
                .when(moves, |d| {
                    d.child(peer_button(
                        "sel-move-peer",
                        Icon::Cut,
                        t!("sel.move_to", name = name),
                        "Alt+M",
                        labels,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.transfer_to_peer(true, cx);
                        }),
                    ))
                })
                .child(vertical_divider()),
        )
    }

    /// Where a drop on item `ix` goes, and whether the item itself is that target (drawn as
    /// one). A folder takes drops itself. A file inside a folder expanded in the list passes them
    /// to that folder, which is where it sits (#260): dropped on the folder's own file, a file
    /// stays put instead of moving up a level. Other files take none (the list's folder does).
    pub(in crate::explorer) fn drop_dir(&self, ix: usize) -> Option<(PathBuf, bool)> {
        if self.search.mode {
            return None;
        }
        let model = self.model.as_ref()?;
        let entry = self.view()?.get(ix)?.clone();
        if entry.is_dir_like() {
            return Some((model.path.join(&*entry.name), true));
        }
        arke_core::tree::parent(&entry.name).map(|parent| (model.path.join(parent), false))
    }

    /// The program, batch script or shortcut item `ix` is, which opens files dropped on it
    /// (#458), as a place to drop on; `None` for any other item, and in search results.
    pub(super) fn drop_program(&self, ix: usize) -> Option<PathBuf> {
        if self.search.mode {
            return None;
        }
        let model = self.model.as_ref()?;
        let view = self.view()?;
        let entry = view.get(ix)?;
        (!entry.is_dir_like() && super::super::dnd::runs_dropped_files(&entry.name))
            .then(|| model.path.join(&*entry.name))
    }

    /// Total size of the selection: its files, and its folders whose size is known. Skipped
    /// when too many are selected (see [`Self::selection_totals`]).
    pub(crate) fn selected_size(&self) -> Option<u64> {
        self.selection_totals()?.size
    }

    /// What the status row under the list says about the folder or the search: the item
    /// count and the like (`explorer/status_chip.rs`).
    pub(crate) fn info_parts(&self, cx: &App) -> Vec<String> {
        let mut parts: Vec<String> = Vec::new();
        if self.search.global {
            return self.computer_info(cx);
        }
        if self.search.mode {
            if let Some(r) = &self.search.results {
                let mut s = tn!("info.matched", r.matched as usize).into_owned();
                if r.matched as usize > MAX_HITS {
                    s.push_str(&t!("info.showing_first", count = format_count(MAX_HITS)));
                }
                parts.push(s);
                let scanned = if r.contents {
                    tn!("info.content_read", r.read as usize).into_owned()
                } else {
                    t!("info.scanned", count = format_count(r.scanned as usize)).into_owned()
                };
                parts.push(if r.searching {
                    t!("info.searching", scanned = scanned).into_owned()
                } else {
                    scanned
                });
                if r.truncated {
                    parts.push(t!("info.truncated").into_owned());
                }
                if r.errors > 0 {
                    parts.push(tn!("info.unreadable", r.errors as usize).into_owned());
                }
            }
            return parts;
        }
        // Once the list says "Loading", the old folder's counts would read as the new one's.
        if let Some(model) = self.model.as_ref().filter(|_| !self.show_loading) {
            let total = format_count(model.entries.len());
            parts.push(if self.is_filtering() {
                let shown = self.view().map_or(0, |v| v.len());
                t!("info.filtered", shown = format_count(shown), total = total).into_owned()
            } else {
                tn!("info.items", model.entries.len()).into_owned()
            });
            if self.is_filtering() {
                parts.extend(self.content_info());
            }
            if self.hidden_count > 0 {
                let count = format_count(self.hidden_count);
                parts.push(if self.compact_bar() {
                    t!("info.hidden_short", count = count).into_owned()
                } else {
                    t!("info.hidden", count = count).into_owned()
                });
            }
            // Cached contents of a network folder: fresh data still loading or server unreachable.
            if self.showing_cached {
                parts.push(if self.error.is_some() {
                    t!("info.cached_offline").into_owned()
                } else {
                    t!("info.cached_refreshing").into_owned()
                });
            }
        }
        if self.pending.is_some() {
            parts.push(t!("info.loading").into_owned());
        }
        parts
    }
}

/// The other pane's folder as Copy to/Move to name it.
fn peer_name(peer: &Path) -> String {
    peer.file_name().map_or_else(
        || peer.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The selection's buttons, as [`hide_order`] lists them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    Open,
    Rename,
    Cut,
    Copy,
    MoveToPeer,
    CopyToPeer,
    Delete,
}

/// The selection's buttons in the order they move into "⋯" as the pane row narrows (#528), the
/// least used first: Open (Enter and a double click do it), Rename (F2), Cut, Copy, and Delete
/// last. In split view Copy to/Move to the other side take the place of Open, Cut, Copy and
/// Rename; Move to goes before Copy to, as Cut goes before Copy.
const fn hide_order(peer: bool, count: usize) -> &'static [Act] {
    match (peer, count) {
        (true, _) => &[Act::MoveToPeer, Act::CopyToPeer, Act::Delete],
        (false, 1) => &[Act::Open, Act::Rename, Act::Cut, Act::Copy, Act::Delete],
        (false, _) => &[Act::Open, Act::Cut, Act::Copy, Act::Delete],
    }
}

/// "⋯", for what the pane row has no room for (`id`: the selection's, or the view tools' with
/// nothing selected): it opens the selection's context menu under it, or the folder's, which
/// have them all (see [`Explorer::open_more_menu`]).
fn more_button(id: &'static str, cx: &mut Context<Explorer>) -> impl IntoElement + use<> {
    crate::components::IconButton::new(id, Icon::More, t!("sel.more"))
        .size(crate::components::IconButtonSize::Medium)
        .quiet()
        .into_div()
        .tooltip_below(t!("sel.more").to_string())
        // A screen reader's Enter and the keyboard in the pane row: opens where Shift+F10 would
        // (#322).
        .a11y_on_click(open_selection_menu(cx.entity().downgrade()))
        .toolbar_menu(id, open_selection_menu(cx.entity().downgrade()))
        // Opens on press, like the other menus.
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.open_more_menu(event.position, window, cx);
            }),
        )
}

/// Opens "⋯"'s menu where Shift+F10 would: "⋯" pressed by a screen reader or from the keyboard.
fn open_selection_menu(
    this: gpui::WeakEntity<Explorer>,
) -> impl Fn(&mut Window, &mut App) + 'static {
    move |window, cx| {
        let size = window.viewport_size();
        let at = gpui::point(size.width / 2., size.height / 3.);
        let _ = this.update(cx, |this, cx| {
            this.open_more_menu(at, window, cx);
        });
    }
}

/// Records the width of the element it's drawn in into `slot`, drawing once more on the next
/// frame when it changed: a refresh while drawing is dropped (#528).
fn slot_probe(slot: &super::super::path_bar::SlotWidth) -> impl IntoElement + use<> {
    let slot = Rc::clone(slot);
    gpui::canvas(
        move |b, window, _| {
            if slot.replace(b.size.width) != b.size.width {
                window.on_next_frame(|window, _| window.refresh());
            }
        },
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Context bar action: icon plus label.
fn action_button(
    id: &'static str,
    icon: Icon,
    label: impl std::fmt::Display,
    tone: Tone,
    compact: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    use crate::components::{Button, ButtonVariant, IconButton, IconButtonSize};
    // Destructive actions look like the others until pointed at (`ButtonVariant::QuietDanger`).
    let danger = tone == Tone::Danger;
    let label = SharedString::from(label.to_string());
    // At half width keep only the icon and move the label to the tooltip.
    let button = if compact {
        IconButton::new(id, icon, label.clone())
            .size(IconButtonSize::Medium)
            .quiet()
            .danger(danger)
            .into_div()
            .tooltip_below(label)
    } else {
        Button::new(id, label)
            .icon(icon)
            .variant(if danger {
                ButtonVariant::QuietDanger
            } else {
                ButtonVariant::Quiet
            })
            .into_div()
    };
    button.toolbar_button(id, on_click)
}

/// Toggle the side preview pane (setting shared by all tabs).
fn preview_button(on: bool, cx: &mut Context<Explorer>) -> impl IntoElement + use<> {
    use crate::settings::SettingsStore;
    crate::components::Toggle::new("toggle-preview", Icon::Preview, t!("ctx.preview"), on)
        .into_div()
        .toolbar_button(
            "toggle-preview",
            cx.listener(move |_, _: &ClickEvent, _, cx| {
                SettingsStore::global(cx)
                    .update(cx, |s, cx| s.update(|st| st.preview_pane = !on, cx));
            }),
        )
        .tooltip_below(t!("ctx.preview"))
}

/// Split / unsplit.
fn split_button(
    split: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let label = if split {
        t!("ctx.split_off")
    } else {
        t!("ctx.split_on")
    };
    crate::components::Toggle::new(
        // Different ids per state so the old tooltip ("Split into two panes") doesn't linger
        // after the click.
        if split { "toggle-split-off" } else { "toggle-split" },
        Icon::Split,
        label.clone(),
        split,
    )
    .into_div()
    // One id in both states, so the keyboard stays on it.
    .toolbar_button("toggle-split", on_click)
    .tooltip_below(label)
}

/// Split view "Copy to/Move to the other side": thin accent outline naming the destination.
fn peer_button(
    id: &'static str,
    icon: Icon,
    label: impl std::fmt::Display,
    key: &'static str,
    show_label: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .h(theme::h_ctl_sm())
        .px(theme::s_8())
        .flex()
        // Truncate the folder name when space is short so the button isn't squeezed out.
        .when(show_label, |d| d.flex_shrink(1.).min_w(theme::s_32()))
        .when(!show_label, gpui::Styled::flex_none)
        .items_center()
        .gap(theme::s_6())
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::signal_line())
        .cursor_pointer()
        .text_size(theme::fs_12())
        .text_color(theme::text())
        .hover(|s| s.bg(theme::signal_wash()))
        .child(
            svg()
                .path(icon.path())
                .size(theme::icon())
                .flex_none()
                .text_color(theme::signal()),
        )
        .when(show_label, |d| {
            d.child(div().min_w_0().truncate().child(label.to_string()))
        })
        .a11y_lazy(gpui::Role::Button, || label.to_string())
        .aria_keyshortcuts(key)
        .tooltip_below(format!("{label} ({key})"))
        .toolbar_button(id, on_click)
}

/// One segment of a segmented toggle.
fn segment(
    id: &'static str,
    icon: Icon,
    active: bool,
    tip: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(crate::theme::scaled_px(28.))
        .h(super::super::viewopts::segment_h())
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .map(|d| crate::components::segment(d, active, theme::text_subtle()))
        .toolbar_button(id, on_click)
        .child(
            svg()
                .path(icon.path())
                .size(theme::icon())
                .text_color(if active {
                    theme::text()
                } else {
                    theme::text_subtle()
                }),
        )
        .a11y_lazy(gpui::Role::RadioButton, || tip.to_string())
        .aria_toggled(crate::a11y::toggled(active))
        .tooltip_below(tip.to_string())
}
