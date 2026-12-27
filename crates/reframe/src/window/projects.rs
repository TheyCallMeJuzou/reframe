//! The Projects view: a card per project with its sessions, those that run first, in place of the
//! tiles (which run on underneath). A click opens a session as in the session list and brings the
//! tiles back; Shift+click and Ctrl+click select several, to open them together.

use std::collections::HashMap;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use reframe_core::i18n::{Locale, t};
use reframe_core::projects::{Inside, Mark, Order, Project, ProjectItem, Shown, filter};
use reframe_core::session_list::{ListItemRef, OpenMode, exact_time, short_time};
use reframe_core::session_logic::SessionStatus;

use super::{MenuEntry, Shell, sidebar};
use crate::app::{Places, ProjectsPage, local_time};
use crate::icons::Icon;
use crate::theme;

/// How many more past sessions are read at a time. In between, the session list and the opening
/// of sessions get their turn at the transcripts.
const PART: usize = 250;
/// How many sessions a card shows at first (more if more of them run), and how many more at a
/// time.
const ROWS: usize = 5;
const MORE_ROWS: usize = 100;
/// How many cards are shown at first, and how many more at a time.
const CARDS: usize = 60;
const CARD_WIDTH: f32 = 350.0;
const GAP: f32 = 12.0;
const PADDING: f32 = 16.0;

/// The view's state while it is open.
pub struct ProjectsView {
    search: Entity<InputState>,
    /// The language the search box's placeholder is in.
    search_locale: Locale,
    query: String,
    live_only: bool,
    with_hidden: bool,
    /// `None` until the first part is read.
    projects: Option<Vec<Project>>,
    wsl_stopped: Vec<String>,
    order: Order,
    places: Places,
    /// How many sessions a card shows, where it is not `ROWS`, by the project's key.
    rows: HashMap<String, usize>,
    cards: usize,
    /// The selected rows' keys, and where a Shift+click range starts.
    selected: Vec<String>,
    anchor: Option<String>,
    /// The whole history was read once.
    complete: bool,
    /// Something changed while it was being read.
    stale: bool,
    loading: Option<Task<()>>,
    _search: Subscription,
}

fn search_box(
    value: &str,
    locale: Locale,
    window: &mut Window,
    cx: &mut Context<Shell>,
) -> (Entity<InputState>, Subscription) {
    let placeholder = t(locale, "projects.search", &[]).unwrap_or_default();
    let search = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(value.to_owned())
    });
    let subscription = cx.subscribe(&search, |shell, search, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change) {
            let query = search.read(cx).value().to_string();
            if let Some(view) = &mut shell.projects {
                view.query = query;
                view.cards = CARDS;
            }
            cx.notify();
        }
    });
    (search, subscription)
}

impl ProjectsView {
    fn shown(&self) -> Vec<Shown<'_>> {
        let projects = self.projects.as_deref().unwrap_or_default();
        filter(projects, &self.query, self.live_only, self.with_hidden)
    }

    /// How many of its sessions a card shows: all that run, whatever the limit.
    fn rows_of(&self, shown: &Shown<'_>) -> usize {
        let live = shown.items.iter().filter(|item| item.mark.is_live()).count();
        let limit = self.rows.get(&shown.project.key).copied().unwrap_or(ROWS);
        limit.max(live).min(shown.items.len())
    }

    /// The rows on the cards, in order.
    fn visible_rows(&self) -> Vec<ListItemRef> {
        self.shown()
            .iter()
            .take(self.cards)
            .flat_map(|shown| shown.items[..self.rows_of(shown)].iter().map(|item| item.row.clone()))
            .collect()
    }

    /// The selected sessions that can be seen: what a search leaves out is not opened along with
    /// the rest.
    fn chosen(&self) -> Vec<ListItemRef> {
        let mut rows = self.visible_rows();
        rows.retain(|row| self.selected.contains(&row.key()));
        rows
    }
}

impl Shell {
    pub fn projects_open(&self) -> bool {
        self.projects.is_some()
    }

    /// The Projects view's state, for tests.
    pub fn projects_view(&self) -> Option<&ProjectsView> {
        self.projects.as_ref()
    }

    /// Shows the Projects view, its search box with the keyboard, or brings the tiles back.
    pub fn toggle_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.projects.is_some() {
            return self.close_projects(cx);
        }
        let locale = self.locale(cx);
        let (search, subscription) = search_box("", locale, window, cx);
        search.update(cx, |search, cx| search.focus(window, cx));
        self.close_find(cx);
        self.projects = Some(ProjectsView {
            search,
            search_locale: locale,
            query: String::new(),
            live_only: false,
            with_hidden: false,
            projects: None,
            wsl_stopped: Vec::new(),
            order: Order::default(),
            places: Places::default(),
            rows: HashMap::new(),
            cards: CARDS,
            selected: Vec::new(),
            anchor: None,
            complete: false,
            stale: false,
            loading: None,
            _search: subscription,
        });
        self.reload_projects(cx);
        cx.notify();
    }

    /// Brings the tiles back; the one that had the keyboard before gets it again.
    pub fn close_projects(&mut self, cx: &mut Context<Self>) {
        if self.projects.take().is_none() {
            return;
        }
        if self.focus_next.is_none() {
            self.focus_next = self.last_active.clone();
        }
        cx.notify();
    }

    /// Closes the view when these are all shown in other windows: opened, they come up there, and
    /// no tile here takes the keyboard (which closes it else).
    pub(super) fn close_projects_for(&mut self, rows: &[ListItemRef], cx: &mut Context<Self>) {
        let controller = self.controller.read(cx);
        let elsewhere = rows.iter().all(|row| match row {
            ListItemRef::App { session_id } => controller
                .window_of(session_id)
                .is_some_and(|window| window.id != self.window_id),
            _ => false,
        });
        if elsewhere {
            self.close_projects(cx);
        }
    }

    /// Escape: an empty search first, then nothing selected, then back to the tiles.
    pub(super) fn escape_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &mut self.projects else { return };
        if !view.query.is_empty() {
            return self.set_projects_search(String::new(), window, cx);
        }
        if !view.chosen().is_empty() {
            view.selected.clear();
            return cx.notify();
        }
        self.close_projects(cx);
    }

    /// Gives the search box the keyboard, when nothing else in the view has it.
    pub(super) fn focus_projects(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = &self.projects {
            view.search.update(cx, |search, cx| search.focus(window, cx));
        }
    }

    /// Reads the history part by part the first time, newest first, and all of it after that
    /// (what did not change is known already).
    pub(super) fn reload_projects(&mut self, cx: &mut Context<Self>) {
        let Some(view) = &mut self.projects else { return };
        if view.loading.is_some() {
            view.stale = true;
            return;
        }
        let places = view.places.clone();
        let mut limit = if view.complete { usize::MAX } else { PART };
        view.loading = Some(cx.spawn(async move |shell, cx| {
            loop {
                let Ok(page) = shell.update(cx, |shell, cx| {
                    shell
                        .controller
                        .update(cx, |controller, cx| controller.projects(limit, places.clone(), cx))
                }) else {
                    return;
                };
                let page = page.await;
                let more = page.has_more;
                match shell.update(cx, |shell, cx| shell.apply_projects(page, cx)) {
                    Ok(true) => limit = if more { limit.saturating_add(PART) } else { usize::MAX },
                    _ => return,
                }
            }
        }));
    }

    /// Takes what was read; whether to read on.
    fn apply_projects(&mut self, page: ProjectsPage, cx: &mut Context<Self>) -> bool {
        let Some(view) = &mut self.projects else { return false };
        let ProjectsPage {
            mut projects,
            has_more,
            wsl_stopped,
        } = page;
        view.order.arrange(&mut projects);
        if !has_more {
            view.complete = true;
            view.order.fix(&projects);
        }
        // Without hidden projects the button that shows them is gone: the next one to be hidden is
        // to go as well.
        if !has_more && !projects.iter().any(|project| project.hidden) {
            view.with_hidden = false;
        }
        view.projects = Some(projects);
        view.wsl_stopped = wsl_stopped;
        cx.notify();
        let again = has_more || std::mem::take(&mut view.stale);
        if !again {
            view.loading = None;
        }
        again
    }

    /// A click on a session: opens it; with Shift a range is selected, with Ctrl one more or
    /// less.
    pub fn click_project_row(&mut self, row: &ListItemRef, shift: bool, ctrl: bool, cx: &mut Context<Self>) {
        let Some(view) = &mut self.projects else { return };
        let rows: Vec<String> = view.visible_rows().iter().map(ListItemRef::key).collect();
        cx.notify();
        if !sidebar::select(&rows, &row.key(), shift, ctrl, &mut view.selected, &mut view.anchor) {
            return;
        }
        view.selected.clear();
        let window_id = self.window_id.clone();
        // Shown here, the view goes with the tile taking the keyboard (or stays, if a session is
        // not taken over after all).
        self.close_projects_for(std::slice::from_ref(row), cx);
        self.controller
            .update(cx, |controller, cx| controller.open_session(&window_id, row, None, cx));
    }

    /// A session's menu: open the selected ones (or this one), one after the other or as a group.
    pub fn project_row_menu(&mut self, row: &ListItemRef, cx: &mut Context<Self>) -> Vec<MenuEntry> {
        let Some(view) = &mut self.projects else {
            return Vec::new();
        };
        let key = row.key();
        if !view.selected.contains(&key) {
            view.selected = vec![key.clone()];
            view.anchor = Some(key);
        }
        let refs = view.chosen();
        cx.notify();
        self.open_entries(&refs, cx)
    }

    /// Opens a card's selected sessions, or else those that run, together in a new group.
    fn group_project(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(view) = &self.projects else { return };
        let shown = view.shown();
        let Some(shown) = shown.iter().find(|shown| shown.project.key == key) else {
            return;
        };
        let (refs, _) = to_group(view, shown);
        let window_id = self.window_id.clone();
        self.controller.update(cx, |controller, cx| {
            controller.open_sessions(&window_id, refs, OpenMode::Group, None, cx);
        });
    }

    /// Searches the view, as typing into its search box does.
    pub fn set_projects_search(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &mut self.projects else { return };
        view.query.clone_from(&text);
        view.cards = CARDS;
        view.search
            .clone()
            .update(cx, |search, cx| search.set_value(text, window, cx));
        cx.notify();
    }

    /// The session with that row key on one of the cards.
    pub fn project_row_of(&self, key: &str) -> Option<ListItemRef> {
        self.projects
            .as_ref()?
            .visible_rows()
            .into_iter()
            .find(|row| row.key() == key)
    }

    // ---------- drawing ----------

    fn project_row(&self, item: &ProjectItem, selected: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let locale = self.locale(cx);
        let text = |key: &str| t(locale, key, &[]).unwrap_or_default();
        let now = sidebar::now_ms();
        let mark = match item.mark {
            Mark::Session(status) => self.status_dot(status, cx).into_any_element(),
            Mark::Past => self.status_dot(SessionStatus::Ended, cx).into_any_element(),
            Mark::Elsewhere => sidebar::running_mark(),
        };
        let window = item
            .window_number
            .map(|n| t(locale, "list.window", &[("n", &n.to_string())]).unwrap_or_default());
        let elsewhere = (item.mark == Mark::Elsewhere).then(|| text("list.running"));
        let inside = item.inside.as_ref().map(|inside| match inside {
            Inside::Worktree(name) => t(locale, "projects.worktree", &[("name", name)]).unwrap_or_default(),
            Inside::Folder(folder) => folder.clone(),
        });
        let note = [window, elsewhere, inside]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        let mut tooltip = format!("{}\n{}", item.cwd, text("projects.openHint"));
        if let Some(used) = item.used {
            let exact = exact_time(used, locale, &local_time);
            tooltip = format!(
                "{tooltip}\n{}",
                t(locale, "list.usedAt", &[("when", &exact)]).unwrap_or_default()
            );
        }
        let (click, menu) = (item.row.clone(), item.row.clone());
        let line = |text: String| {
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(text)
        };
        div()
            .id(SharedString::from(format!("project-row-{}", item.row.key())))
            .role(Role::ListItem)
            .aria_label(item.title.clone())
            .aria_description(tooltip.clone())
            .aria_selected(selected)
            .flex()
            .items_center()
            .gap(px(8.0))
            .px(px(6.0))
            .py(px(4.0))
            .rounded(px(theme::RADIUS))
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::SURFACE_2)))
            .when(selected, |row| {
                row.bg(rgb(theme::ACCENT).opacity(0.18))
                    .border_color(rgb(theme::ACCENT).opacity(0.45))
            })
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                let modifiers = event.modifiers();
                this.click_project_row(&click, modifiers.shift, crate::keys::command(&modifiers), cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    let entries = this.project_row_menu(&menu, cx);
                    this.show_menu(entries, event.position, window, cx);
                }),
            )
            .child(mark)
            .child(line(item.title.clone()))
            .when(!note.is_empty(), |row| {
                row.child(
                    line(note)
                        .flex_none()
                        .max_w(px(150.0))
                        .text_size(px(12.0))
                        .text_color(rgb(theme::MUTED)),
                )
            })
            .child(div().flex_1())
            .when_some(item.used, |row, used| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(px(11.0))
                        .text_color(rgb(theme::MUTED))
                        .child(short_time(used, now, locale, &local_time)),
                )
            })
    }

    fn project_card(&self, view: &ProjectsView, shown: &Shown<'_>, cx: &mut Context<Self>) -> Stateful<Div> {
        let locale = self.locale(cx);
        let project = shown.project;
        let text = |key: &str, params: &[(&str, &str)]| t(locale, key, params).unwrap_or_default();
        let named = |key: &str| text(key, &[("name", &project.name)]);
        let live = project.live();
        let mut about = div()
            .flex()
            .gap(px(6.0))
            .px(px(6.0))
            .pb(px(6.0))
            .text_size(px(12.0))
            .text_color(rgb(theme::MUTED))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(self.controller.read(cx).folder_label(&project.folder)),
            );
        let mut note = |text: String, color: u32| {
            let line = std::mem::replace(&mut about, div());
            about = line
                .child(div().flex_none().child("·"))
                .child(div().flex_none().text_color(rgb(color)).child(text));
        };
        if project.gone {
            note(text("projects.gone", &[]), theme::MUTED);
        }
        if live > 0 {
            note(text("projects.liveCount", &[("count", &live.to_string())]), theme::OK);
        }
        if project.waits() {
            note(text("projects.waits", &[]), theme::WARN);
        }

        let (pinned, hidden) = (project.pinned, project.hidden);
        let pin = {
            let folder = project.folder.clone();
            let hint = named(if pinned { "projects.unpin" } else { "projects.pin" });
            self.icon_button("pin", Icon::Pin, hint, cx, move |this, _, cx| {
                this.controller
                    .update(cx, |controller, cx| controller.pin_project(&folder, !pinned, cx));
            })
            .when(pinned, |button| button.bg(rgb(theme::ACCENT).opacity(0.28)))
        };
        let hide = {
            let folder = project.folder.clone();
            let hint = named(if hidden { "projects.unhide" } else { "projects.hide" });
            let glyph = if hidden { Icon::Eye } else { Icon::EyeOff };
            self.icon_button("hide", glyph, hint, cx, move |this, _, cx| {
                this.controller
                    .update(cx, |controller, cx| controller.hide_project(&folder, !hidden, cx));
            })
        };

        let mut card = div()
            .id(SharedString::from(format!("project-{}", project.key)))
            .role(Role::Group)
            .aria_label(project.name.clone())
            .p(px(6.0))
            .flex()
            .flex_col()
            .rounded(px(8.0))
            .border_1()
            .border_color(rgb(theme::BORDER))
            .bg(rgb(theme::SURFACE))
            .when(hidden, |card| card.opacity(0.55))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .pl(px(6.0))
                    .pt(px(2.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(project.name.clone()),
                    )
                    .child(pin)
                    .child(hide),
            )
            .child(about);
        let (rows, total) = (view.rows_of(shown), shown.items.len());
        for item in &shown.items[..rows] {
            card = card.child(self.project_row(item, view.selected.contains(&item.row.key()), cx));
        }

        // The rest of its sessions, and back to the first few.
        let link = |id: &'static str, label: String| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label.clone())
                .cursor_pointer()
                .text_size(px(12.0))
                .text_color(rgb(theme::MUTED))
                .hover(|style| style.text_color(rgb(theme::TEXT)))
                .child(label)
        };
        let few = shown.items.iter().filter(|item| item.mark.is_live()).count().max(ROWS);
        let expanded = view.rows.contains_key(&project.key) && rows > few;
        if rows < total || expanded {
            let mut links = div().flex().gap(px(12.0)).pl(px(23.0)).py(px(4.0));
            if rows < total {
                let next = (rows + MORE_ROWS).min(total);
                let label = if next == total {
                    text("projects.showAll", &[("count", &total.to_string())])
                } else {
                    text("list.more", &[])
                };
                let key = project.key.clone();
                links = links.child(link("more", label).on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(view) = &mut this.projects {
                        view.rows.insert(key.clone(), next);
                    }
                    cx.notify();
                })));
            }
            if expanded {
                let key = project.key.clone();
                links = links.child(link("fewer", text("projects.showFewer", &[])).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(view) = &mut this.projects {
                            view.rows.remove(&key);
                        }
                        cx.notify();
                    },
                )));
            }
            card = card.child(links);
        }

        let (refs, selected) = to_group(view, shown);
        let mut buttons = div()
            .flex()
            .flex_wrap()
            .gap(px(6.0))
            .px(px(4.0))
            .pt(px(6.0))
            .pb(px(2.0));
        let small = |button: Stateful<Div>| button.px(px(8.0)).py(px(2.0)).text_size(px(12.0));
        if !project.gone {
            let folder = project.folder.clone();
            buttons = buttons.child(
                small(self.toolbar_button(
                    "new-session",
                    Icon::Plus,
                    text("toolbar.newSession", &[]),
                    false,
                    cx,
                    move |this, window, cx| this.open_new_session_in(Some(folder.clone()), window, cx),
                ))
                .aria_label(named("projects.newSession")),
            );
        }
        if refs.len() > 1 {
            let key = if selected {
                "projects.groupSelected"
            } else {
                "projects.groupLive"
            };
            let label = text(key, &[("count", &refs.len().to_string())]);
            let key = project.key.clone();
            buttons = buttons.child(small(self.toolbar_button(
                "group",
                Icon::Layers,
                label,
                false,
                cx,
                move |this, _, cx| this.group_project(&key, cx),
            )));
        }
        card.child(buttons)
    }

    /// The view, `width` pixels wide.
    pub(super) fn projects_area(&mut self, width: f32, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let locale = self.locale(cx);
        // The language changed: the search box's placeholder with it.
        if self.projects.as_ref().is_some_and(|view| view.search_locale != locale) {
            let value = self
                .projects
                .as_ref()
                .map(|view| view.query.clone())
                .unwrap_or_default();
            let (search, subscription) = search_box(&value, locale, window, cx);
            if let Some(view) = &mut self.projects {
                view.search = search;
                view._search = subscription;
                view.search_locale = locale;
            }
        }
        let text = |key: &str| t(locale, key, &[]).unwrap_or_default();
        let Some(view) = &self.projects else { return div() };
        let muted = |text: String| {
            div()
                .text_size(px(12.0))
                .text_color(rgb(theme::MUTED))
                .whitespace_nowrap()
                .child(text)
        };

        let hidden = view.projects.iter().flatten().filter(|project| project.hidden).count();
        let toggle =
            |id: &'static str, label: String, on: bool, cx: &mut Context<Self>, turn: fn(&mut ProjectsView)| {
                self.button(id, label, false, cx, move |this, _, cx| {
                    if let Some(view) = &mut this.projects {
                        turn(view);
                    }
                    cx.notify();
                })
                .flex_none()
                .when(on, |button| button.border_color(rgb(theme::ACCENT)))
            };
        let bar = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.0))
            .px(px(PADDING))
            .pt(px(12.0))
            .pb(px(8.0))
            .child(
                div().flex_1().min_w_0().max_w(px(420.0)).child(
                    theme::field(Input::new(&view.search))
                        .cleanable(true)
                        .aria_label(text("projects.search")),
                ),
            )
            .child(toggle("live", text("projects.live"), view.live_only, cx, |view| {
                view.live_only = !view.live_only;
            }))
            .when(hidden > 0, |bar| {
                let label = t(locale, "projects.hidden", &[("count", &hidden.to_string())]).unwrap_or_default();
                bar.child(toggle("hidden", label, view.with_hidden, cx, |view| {
                    view.with_hidden = !view.with_hidden;
                }))
            })
            .child(div().flex_1())
            .child(muted(text("projects.back")).flex_none());

        // Dealt out to columns one after the other: a card that grows moves only those below it.
        let inner = width - 2.0 * PADDING;
        let columns = (((inner + GAP) / (CARD_WIDTH + GAP)).floor() as usize).max(1);
        let column_width = (inner - GAP * (columns - 1) as f32) / columns as f32;
        let mut stacks: Vec<Div> = (0..columns)
            .map(|_| {
                div()
                    .w(px(column_width.max(0.0)))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(GAP))
            })
            .collect();
        let shown = view.shown();
        for (index, shown) in shown.iter().take(view.cards).enumerate() {
            let card = self.project_card(view, shown, cx);
            let stack = std::mem::replace(&mut stacks[index % columns], div());
            stacks[index % columns] = stack.child(card);
        }

        let mut scroll = div()
            .id("projects-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(PADDING))
            .pt(px(4.0))
            .pb(px(PADDING))
            .flex()
            .flex_col()
            .gap(px(GAP))
            .child(div().flex().items_start().gap(px(GAP)).children(stacks));
        if shown.len() > view.cards {
            scroll = scroll.child(div().flex().child(self.button(
                "more-projects",
                text("list.more"),
                false,
                cx,
                |this, _, cx| {
                    if let Some(view) = &mut this.projects {
                        view.cards += CARDS;
                    }
                    cx.notify();
                },
            )));
        }
        let state = if view.projects.is_none() {
            Some("projects.reading")
        } else if !view.complete {
            Some("projects.readingMore")
        } else if shown.is_empty() && view.query.trim().is_empty() && !view.live_only {
            Some("list.emptyApp")
        } else if shown.is_empty() {
            Some("list.emptyFound")
        } else {
            None
        };
        if let Some(state) = state {
            scroll = scroll.child(muted(text(state)));
        }
        for distro in &view.wsl_stopped {
            scroll = scroll.child(self.wsl_note(distro, cx));
        }
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(bar)
            .child(scroll)
    }
}

/// What a card's group button opens: its selected sessions if several can be seen, or else those
/// that run; and whether it is the selected ones.
fn to_group(view: &ProjectsView, shown: &Shown<'_>) -> (Vec<ListItemRef>, bool) {
    let selected: Vec<ListItemRef> = shown.items[..view.rows_of(shown)]
        .iter()
        .filter(|item| view.selected.contains(&item.row.key()))
        .map(|item| item.row.clone())
        .collect();
    if selected.len() > 1 {
        return (selected, true);
    }
    let live = shown
        .project
        .items
        .iter()
        .filter(|item| item.mark.is_live())
        .map(|item| item.row.clone())
        .collect();
    (live, false)
}

// ---------- for tests ----------

impl ProjectsView {
    pub fn is_complete(&self) -> bool {
        self.complete
    }

    pub fn selected(&self) -> &[String] {
        &self.selected
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// The cards as they are shown, each with the sessions on it.
    pub fn cards(&self) -> Vec<(&Project, Vec<&ProjectItem>)> {
        self.shown()
            .iter()
            .take(self.cards)
            .map(|shown| (shown.project, shown.items[..self.rows_of(shown)].to_vec()))
            .collect()
    }
}
