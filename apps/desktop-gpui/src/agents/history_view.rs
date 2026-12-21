//! The History overlay, the Woke section at the top of the Agents list,
//! and the Snooze menu (docs/design/chat-mock.html, "History" and
//! "Snooze"). The overlay follows Quick Open: a search field, rows in groups,
//! arrows and Enter.

use std::cmp::Reverse;

use chrono::{DateTime, Local, TimeZone};
use desktop_core::connection::history::HistoryEntry;
use gpui_kit::{
    AnyElement, App, AppContext, Context, Entity, Focusable, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Subscription, TestSupportExt, Window,
    component::{
        Icon, Sizable, WindowExt, h_flex,
        input::{Input, InputEvent, InputState, MoveDown, MoveUp},
        menu::DropdownMenu,
        v_flex,
    },
    div,
    prelude::FluentBuilder,
    transparent_black,
};

use crate::{
    commands::{
        dialogs::{
            TextPromptRequest, escape_ends_composition, is_composing, open_overlay,
            open_text_prompt,
        },
        quick_open::quick_open_score,
    },
    context_menu::{Entry, Item, fill},
    theme::{
        self,
        metrics::{
            RADIUS_CONTROL, RADIUS_PANEL, TYPE_LABEL, TYPE_MENU, TYPE_META, TYPE_ROW,
            TYPE_SECONDARY, WEIGHT_ROW, ui,
        },
    },
    ui::icons::Glyph,
};

use super::{
    Agents,
    history::{self, History, HostHistory, entry_title},
    labels::adapter_fallback,
    model::{AgentRecord, DisplayState, Lifecycle, display_state},
    open_pane, report,
    snooze::{self, WakeTime},
    view::{agent_mark, row_action},
};

const WIDTH: f32 = 680.;
const LIST_MAX_HEIGHT: f32 = 448.;
const VIEWPORT_LIMIT: f32 = 0.55;
const MAX_QUERY_LENGTH: usize = 256;

/// The overlay's groups, in drawing order.
#[derive(Default)]
pub struct Groups<'a> {
    pub snoozed: Vec<&'a HistoryEntry>,
    pub running: Vec<&'a HistoryEntry>,
    pub recent: Vec<&'a HistoryEntry>,
}

impl<'a> Groups<'a> {
    fn rows(&self) -> impl Iterator<Item = &'a HistoryEntry> + '_ {
        self.snoozed
            .iter()
            .chain(&self.running)
            .chain(&self.recent)
            .copied()
    }

    /// The scrolled child that draws `row`: rows count the headings above
    /// them, one per non-empty group.
    fn child_index(&self, row: usize) -> usize {
        let mut start = 0;
        let mut headings = 0;
        for group in [&self.snoozed, &self.running, &self.recent] {
            if group.is_empty() {
                continue;
            }
            headings += 1;
            start += group.len();
            if row < start {
                break;
            }
        }
        row + headings
    }

    /// The child to scroll to for `row`: moving up onto the first row of a
    /// group shows its heading too.
    fn scroll_target(&self, row: usize, up: bool) -> usize {
        let child = self.child_index(row);
        let starts_group = row == 0 || child - self.child_index(row - 1) == 2;
        if up && starts_group { child - 1 } else { child }
    }
}

/// The overlay's three groups, after search: snoozed sessions by wake time,
/// then running ones, then the rest, both newest first. A search ranks within
/// each group.
pub fn grouped<'a>(entries: &'a [HistoryEntry], query: &str) -> Groups<'a> {
    let query = query.trim();
    let mut scored: Vec<(i64, &HistoryEntry)> = entries
        .iter()
        .filter_map(|entry| {
            if query.is_empty() {
                return Some((0, entry));
            }
            let detail = format!(
                "{} {}",
                entry.workspace_name,
                adapter_fallback(&entry.adapter_id)
            );
            quick_open_score(&entry_title(entry), &detail, query).map(|score| (score, entry))
        })
        .collect();
    // Stable: equal scores keep the host's newest-first order.
    scored.sort_by_key(|(score, _)| Reverse(*score));
    let mut groups = Groups::default();
    for (_, entry) in scored {
        if entry.snoozed_until_unix_millis != 0 {
            groups.snoozed.push(entry);
        } else if entry.running {
            groups.running.push(entry);
        } else {
            groups.recent.push(entry);
        }
    }
    if query.is_empty() {
        groups
            .snoozed
            .sort_by_key(|entry| entry.snoozed_until_unix_millis);
    }
    groups
}

/// "running", "woke", "14:05", "yesterday", "Mon", "12 Oct" or "12 Oct 2025".
pub fn when<Tz: TimeZone>(entry: &HistoryEntry, now: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    if entry.running {
        return "running".into();
    }
    if entry.woke {
        return "woke".into();
    }
    let Some(at) = now
        .timezone()
        .timestamp_millis_opt(entry.last_active_at_unix_millis)
        .single()
    else {
        return String::new();
    };
    let days = (now.date_naive() - at.date_naive()).num_days();
    match days {
        0 => at.format("%H:%M").to_string(),
        1 => "yesterday".into(),
        2..=6 => at.format("%a").to_string(),
        _ if at.format("%Y").to_string() == now.format("%Y").to_string() => {
            at.format("%-d %b").to_string()
        }
        _ => at.format("%-d %b %Y").to_string(),
    }
}

fn meta(entry: &HistoryEntry, now: &DateTime<Local>) -> String {
    // Running rows sit under their own heading, so they need no word.
    let when = if entry.snoozed_until_unix_millis != 0 {
        snooze::wake_label(entry.snoozed_until_unix_millis, now)
    } else if entry.running {
        String::new()
    } else {
        when(entry, now)
    };
    [entry.workspace_name.as_str(), when.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// A row's label for screen readers: focus stays in the search field, so the
/// group heading is not read with the row. A running one says so, and a
/// snoozed one says that opening it wakes it.
fn spoken(entry: &HistoryEntry, now: &DateTime<Local>) -> String {
    let meta = meta(entry, now);
    let state = if entry.running {
        "running"
    } else if entry.snoozed_until_unix_millis != 0 {
        "snoozed, opening wakes and resumes it"
    } else {
        ""
    };
    [entry_title(entry).as_str(), meta.as_str(), state]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The live agent behind a running entry.
fn live_agent<'a>(profile_id: &str, entry: &HistoryEntry, cx: &'a App) -> Option<&'a AgentRecord> {
    if !entry.running {
        return None;
    }
    let agents = cx.try_global::<Agents>()?;
    agents
        .runtime
        .read(cx)
        .agents(profile_id)
        .into_iter()
        .find(|agent| {
            agent.id == entry.agent_id
                || agent.adapter_id == entry.adapter_id
                    && agent.native_session_id == entry.native_session_id
        })
}

/// Enter on a session: its tab if it runs, else a resume.
fn open_entry(profile_id: &str, entry: &HistoryEntry, window: &mut Window, cx: &mut App) {
    if entry.running {
        let pane = live_agent(profile_id, entry, cx).map(|agent| agent.pane_id.clone());
        match pane.filter(|pane| !pane.is_empty()) {
            Some(pane) => {
                if let Err(reason) = open_pane(profile_id, &pane, cx) {
                    report(
                        cx,
                        format!("{}'s pane is not available: {reason}.", entry_title(entry)),
                    );
                } else if let Some(workspaces) = crate::workspaces::current(cx) {
                    crate::workspaces::focus_terminal(&workspaces, window, cx);
                }
            }
            None => report(
                cx,
                format!(
                    "{} is running, but its pane is not known here.",
                    entry_title(entry)
                ),
            ),
        }
        return;
    }
    history::resume(profile_id, entry, cx);
}

pub struct HistoryOverlay {
    input: Entity<InputState>,
    scroll: ScrollHandle,
    /// The host it lists: the one on screen when it opened.
    profile_id: String,
    /// The selected row, by session, so it stays put while the list changes.
    selected: Option<(String, String)>,
    _subscriptions: Vec<Subscription>,
}

impl HistoryOverlay {
    fn new(profile_id: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search sessions…")
                .validate(|value, _| value.chars().count() <= MAX_QUERY_LENGTH)
        });
        let mut subscriptions = vec![cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.selected = None;
                this.scroll.scroll_to_item(0);
                cx.notify();
            }
        })];
        if let Some(history) = cx.try_global::<History>().map(|history| history.0.clone()) {
            subscriptions.push(cx.observe(&history, |_, _, cx| cx.notify()));
            // Clients list on open (chat-plan §4).
            history.update(cx, |history, cx| history.refresh(&profile_id, cx));
        }
        Self {
            input,
            scroll: ScrollHandle::new(),
            profile_id,
            selected: None,
            _subscriptions: subscriptions,
        }
    }

    fn entries(&self, cx: &App) -> (bool, Vec<HistoryEntry>) {
        self.host(cx)
            .map_or((false, Vec::new()), |host| (host.loaded, host.entries))
    }

    fn host(&self, cx: &App) -> Option<HostHistory> {
        cx.try_global::<History>()
            .and_then(|history| history.0.read(cx).host(&self.profile_id))
            .cloned()
    }

    /// The rows in drawing order.
    fn ordered(&self, cx: &App) -> Vec<HistoryEntry> {
        let (_, entries) = self.entries(cx);
        let query = self.input.read(cx).value().to_string();
        grouped(&entries, &query).rows().cloned().collect()
    }

    fn active_index(&self, rows: &[HistoryEntry]) -> Option<usize> {
        match &self.selected {
            Some((adapter, session)) => rows
                .iter()
                .position(|entry| {
                    entry.adapter_id == *adapter && entry.native_session_id == *session
                })
                .or_else(|| (!rows.is_empty()).then_some(0)),
            None => (!rows.is_empty()).then_some(0),
        }
    }

    fn step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if is_composing(&self.input, window, cx) {
            return;
        }
        cx.stop_propagation();
        let (_, entries) = self.entries(cx);
        let query = self.input.read(cx).value().to_string();
        let groups = grouped(&entries, &query);
        let rows: Vec<HistoryEntry> = groups.rows().cloned().collect();
        let Some(index) = self.active_index(&rows) else {
            return;
        };
        let next = index
            .saturating_add_signed(delta)
            .min(rows.len().saturating_sub(1));
        self.selected = Some((
            rows[next].adapter_id.clone(),
            rows[next].native_session_id.clone(),
        ));
        self.scroll
            .scroll_to_item(groups.scroll_target(next, delta < 0));
        cx.notify();
    }

    fn choose(&mut self, entry: HistoryEntry, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
        open_entry(&self.profile_id, &entry, window, cx);
    }

    fn choose_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_composing(&self.input, window, cx) {
            return;
        }
        let rows = self.ordered(cx);
        if let Some(entry) = self.active_index(&rows).map(|index| rows[index].clone()) {
            self.choose(entry, window, cx);
        }
    }

    fn render_row(
        &self,
        entry: &HistoryEntry,
        selected: bool,
        query: &str,
        now: &DateTime<Local>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = theme::palette(cx);
        let glyphs = crate::settings::get(cx).agent_state_glyphs;
        let state =
            live_agent(&self.profile_id, entry, cx).map_or(DisplayState::Idle, display_state);
        let title = entry_title(entry);
        let key = format!("{}-{}", entry.adapter_id, entry.native_session_id);
        let chosen = entry.clone();
        let hovered = (entry.adapter_id.clone(), entry.native_session_id.clone());
        h_flex()
            .id(SharedString::from(format!("history-row-{key}")))
            .role(Role::ListBoxOption)
            .aria_label(SharedString::from(spoken(entry, now)))
            .aria_selected(selected)
            .flex_none()
            .min_h(ui(32.))
            .px(ui(9.))
            .gap(ui(9.))
            .rounded(ui(RADIUS_CONTROL))
            .border_1()
            .border_color(transparent_black())
            .when(selected, |row| {
                row.bg(colors.accent_wash)
                    .text_color(colors.chrome_ink_strong)
                    .border_color(colors.accent)
            })
            .when(!selected, |row| {
                row.hover(|row| row.bg(colors.chrome_hover))
            })
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.selected.as_ref() != Some(&hovered) {
                    this.selected = Some(hovered.clone());
                    cx.notify();
                }
            }))
            .on_click(
                cx.listener(move |this, _, window, cx| this.choose(chosen.clone(), window, cx)),
            )
            .child(agent_mark(
                &entry.adapter_id,
                state,
                glyphs,
                colors.chrome_dim,
                if selected {
                    colors.accent_wash
                } else {
                    colors.chrome_bg
                },
                selected,
                cx,
            ))
            .child(div().flex_none().max_w_1_2().truncate().child(
                crate::commands::quick_open::highlighted(&title, query, colors.accent),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(colors.chrome_dim)
                    .text_size(ui(TYPE_SECONDARY))
                    .child(meta(entry, now)),
            )
            .test_support()
            .into_any_element()
    }
}

/// Opens History on the host on screen. The palette's, the shortcut's and
/// the Agents header's way in.
pub fn open(window: &mut Window, cx: &mut App) {
    let Some(profile_id) = cx
        .try_global::<Agents>()
        .map(|agents| agents.controller.read(cx).active_profile_id())
    else {
        return;
    };
    let overlay = cx.new(|cx| HistoryOverlay::new(profile_id, window, cx));
    let focus = overlay.read(cx).input.focus_handle(cx);
    let view = overlay.clone();
    open_overlay(
        overlay,
        WIDTH,
        focus,
        true,
        move |window, cx| view.update(cx, |this, cx| this.choose_active(window, cx)),
        window,
        cx,
    );
}

impl Render for HistoryOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::palette(cx);
        let now = Local::now();
        let query = self.input.read(cx).value().trim().to_owned();
        let (loaded, entries) = self.entries(cx);
        let groups = grouped(&entries, &query);
        let ordered: Vec<HistoryEntry> = groups.rows().cloned().collect();
        let active = self.active_index(&ordered);
        let max_height = ui(LIST_MAX_HEIGHT)
            .to_pixels(window.rem_size())
            .min(window.viewport_size().height * VIEWPORT_LIMIT);
        let label = |id: &'static str, text: &'static str| {
            div()
                .id(id)
                .role(Role::Heading)
                .aria_label(text)
                .px(ui(9.))
                .pt(ui(8.))
                .pb(ui(2.))
                .text_size(ui(TYPE_LABEL))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.chrome_faint)
                .child(text.to_uppercase())
                .into_any_element()
        };
        let mut body: Vec<AnyElement> = Vec::new();
        let mut index = 0;
        for (id, text, group) in [
            ("history-snoozed", "Snoozed", &groups.snoozed),
            ("history-running", "Running", &groups.running),
            ("history-recent", "Recent", &groups.recent),
        ] {
            if group.is_empty() {
                continue;
            }
            body.push(label(id, text));
            for entry in group {
                body.push(self.render_row(entry, Some(index) == active, &query, &now, cx));
                index += 1;
            }
        }
        let empty: SharedString = match self.host(cx) {
            None => "This host is not connected.".into(),
            Some(HostHistory {
                failed: Some(error),
                loaded: false,
                ..
            }) => format!("History could not be listed: {error}").into(),
            Some(_) if !loaded => "Loading sessions…".into(),
            Some(_) if entries.is_empty() => "No sessions recorded on this host yet.".into(),
            Some(_) => "No matching sessions.".into(),
        };
        let hint = |text: &'static str| div().child(text);
        v_flex()
            .id("history")
            .role(Role::Group)
            .aria_label("History")
            .capture_action(escape_ends_composition)
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| this.step(1, window, cx)))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| this.step(-1, window, cx)))
            .child(
                div().p(ui(9.)).child(
                    h_flex()
                        .h(ui(36.))
                        .px(ui(11.))
                        .gap(ui(9.))
                        .border_1()
                        .border_color(colors.accent)
                        .rounded(ui(RADIUS_CONTROL))
                        .bg(colors.chrome_bg)
                        .child(
                            Icon::new(Glyph::Search)
                                .xsmall()
                                .text_color(colors.chrome_dim),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.input)
                                    .id("history-input")
                                    .role(Role::EditableComboBox)
                                    .aria_label("Search sessions by title, workspace or provider")
                                    .appearance(false)
                                    .xsmall()
                                    .p_0()
                                    .text_size(ui(TYPE_MENU)),
                            ),
                        ),
                ),
            )
            .child(if body.is_empty() {
                div()
                    .id("history-empty")
                    .aria_label(empty.clone())
                    .test_support()
                    .px(ui(14.))
                    .py(ui(12.))
                    .text_color(colors.chrome_dim)
                    .child(empty)
                    .into_any_element()
            } else {
                v_flex()
                    .id("history-results")
                    .role(Role::ListBox)
                    .aria_label("Sessions")
                    .max_h(max_height)
                    .px(ui(5.))
                    .pb(ui(5.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(body)
                    .test_support()
                    .into_any_element()
            })
            .child(
                h_flex()
                    .gap(ui(14.))
                    .px(ui(14.))
                    .py(ui(8.))
                    .border_t_1()
                    .border_color(colors.chrome_hairline)
                    .bg(colors.chrome_bg)
                    .rounded_b(ui(RADIUS_PANEL))
                    .text_size(ui(TYPE_META))
                    .text_color(colors.chrome_dim)
                    .child(hint("↵ Open or resume"))
                    .child(hint("Esc Close")),
            )
    }
}

/// The Agents list's Woke section rows: one per session whose snooze ended on
/// a shown host. Clicking one resumes it; its bell snoozes it again.
pub fn woke_rows(cx: &App) -> Vec<AnyElement> {
    let (Some(history), Some(agents)) = (cx.try_global::<History>(), cx.try_global::<Agents>())
    else {
        return Vec::new();
    };
    let shown = agents.runtime.read(cx).inputs.shown.clone();
    let colors = theme::palette(cx);
    let glyphs = crate::settings::get(cx).agent_state_glyphs;
    history
        .0
        .read(cx)
        .woke(&shown)
        .into_iter()
        .map(|(profile, entry)| {
            let title = entry_title(entry);
            let key = format!("{profile}-{}-{}", entry.adapter_id, entry.native_session_id);
            let (resumed, target) = (profile.to_owned(), entry.clone());
            let snoozed = SnoozeTarget::Woke(profile.to_owned(), entry.clone());
            let row = h_flex()
                .id(SharedString::from(format!("agent-woke-{key}")))
                .test_support()
                .role(Role::Button)
                .aria_label(SharedString::from(format!(
                    "{title}, woke, click to resume"
                )))
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(ui(6.))
                .p(ui(7.))
                .rounded(ui(RADIUS_CONTROL))
                .text_size(ui(TYPE_ROW))
                .font_weight(FontWeight(WEIGHT_ROW))
                .text_color(colors.chrome_ink)
                .cursor_pointer()
                .hover(|style| style.bg(colors.chrome_hover))
                .on_click(move |_, _, cx| history::resume(&resumed, &target, cx))
                .child(agent_mark(
                    &entry.adapter_id,
                    DisplayState::Idle,
                    glyphs,
                    colors.chrome_dim,
                    colors.chrome_bg,
                    false,
                    cx,
                ))
                .child(div().flex_1().min_w_0().truncate().child(title))
                .child(
                    div()
                        .flex_none()
                        .text_size(ui(12.))
                        .text_color(colors.accent)
                        .child("click to resume"),
                );
            h_flex()
                .id(SharedString::from(format!("agent-woke-item-{key}")))
                .role(Role::ListItem)
                .w_full()
                .mb(ui(1.))
                .items_center()
                .child(row)
                .child(
                    row_action(
                        format!("agent-woke-snooze-{key}").into(),
                        Glyph::Snooze.svg(),
                        "Snooze",
                        false,
                        colors.chrome_dim,
                    )
                    .dropdown_menu(move |menu, window, cx| {
                        fill(menu, &snooze_times(&snoozed, cx), window, cx)
                    }),
                )
                .into_any_element()
        })
        .collect()
}

/// Whether the agent can be snoozed now: it has a session to come back to,
/// is not mid-turn or waiting on a person, and its host is connected.
pub fn can_snooze(agent: &AgentRecord, cx: &App) -> bool {
    !agent.native_session_id.trim().is_empty()
        && !matches!(agent.lifecycle, Lifecycle::Working | Lifecycle::Blocked)
        && cx.try_global::<Agents>().is_some_and(|agents| {
            agents
                .runtime
                .read(cx)
                .scope(&agent.host_profile_id)
                .is_some_and(|scope| scope.server_identity == agent.server_identity)
        })
}

/// What a Snooze menu acts on: a running agent, whose pane closes, or a woke
/// session on a host, which only gets a new wake time.
#[derive(Clone)]
enum SnoozeTarget {
    Agent(AgentRecord),
    Woke(String, HistoryEntry),
}

impl SnoozeTarget {
    fn snooze(&self, time: WakeTime, cx: &mut App) {
        let (until, label) = (snooze::wake_from_now(time), snooze::label(time));
        match self {
            Self::Agent(agent) => history::snooze(agent, until, label, cx),
            Self::Woke(profile, entry) => history::snooze_woke(profile, entry, until, label, cx),
        }
    }
}

/// The Snooze menu's items: the wake times Settings lists, then a time typed
/// in.
fn snooze_times(target: &SnoozeTarget, cx: &App) -> Vec<Entry> {
    let mut entries: Vec<Entry> = snooze::menu_times(&crate::settings::get(cx).snooze_times)
        .into_iter()
        .map(|time| {
            let target = target.clone();
            Item::new(snooze::label(time), move |_, cx| target.snooze(time, cx)).into()
        })
        .collect();
    let target = target.clone();
    entries.push(Entry::Separator);
    entries.push(
        Item::new("Pick a time…", move |window, cx| {
            pick_time(&target, window, cx)
        })
        .into(),
    );
    entries
}

/// The Snooze submenu for an agent.
pub fn snooze_entry(agent: &AgentRecord, cx: &App) -> Entry {
    Entry::submenu(
        "Snooze",
        snooze_times(&SnoozeTarget::Agent(agent.clone()), cx),
        !can_snooze(agent, cx),
    )
}

/// The Snooze submenu for a terminal tab's agent, when the tab holds exactly
/// one: a split with two agents has no single session to close.
pub fn snooze_entry_for_window(profile_id: &str, window_id: &str, cx: &App) -> Option<Entry> {
    let agents = cx.try_global::<Agents>()?;
    let runtime = agents.runtime.read(cx);
    let mut in_window = runtime
        .agents(profile_id)
        .into_iter()
        .filter(|agent| agent.window_id == window_id);
    let agent = in_window.next()?.clone();
    in_window.next().is_none().then(|| snooze_entry(&agent, cx))
}

fn pick_time(target: &SnoozeTarget, window: &mut Window, cx: &mut App) {
    let target = target.clone();
    open_text_prompt(
        TextPromptRequest {
            title: "Snooze until".into(),
            label: "A time such as 18:30, 45m, tomorrow 09:00 or fri 14:00".into(),
            initial_value: String::new(),
            submit: std::rc::Rc::new(move |text, _, cx| match snooze::parse(&text) {
                Some(time) => target.snooze(time, cx),
                None => report(
                    cx,
                    format!(
                        "\"{text}\" is not a time Snooze understands; try 18:30, 45m or tomorrow 09:00."
                    ),
                ),
            }),
        },
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, NaiveDate};

    fn entry(title: &str, workspace: &str, last_active: i64, snoozed: i64) -> HistoryEntry {
        HistoryEntry {
            adapter_id: "claude-code".into(),
            native_session_id: title.into(),
            title: title.into(),
            workspace_name: workspace.into(),
            last_active_at_unix_millis: last_active,
            snoozed_until_unix_millis: snoozed,
            ..HistoryEntry::default()
        }
    }

    fn titles(group: &[&HistoryEntry]) -> Vec<String> {
        group.iter().map(|entry| entry.title.clone()).collect()
    }

    fn running(title: &str, workspace: &str, last_active: i64) -> HistoryEntry {
        HistoryEntry {
            running: true,
            ..entry(title, workspace, last_active, 0)
        }
    }

    #[test]
    fn snoozed_then_running_then_recent() {
        let entries = [
            running("Pitch deck", "personal", 40),
            entry("Wrapped link bug", "muxflow", 30, 0),
            entry("Docs link checker", "site", 20, 900),
            running("Reconnect lag", "muxflow", 15),
            HistoryEntry {
                woke: true,
                ..entry("Woke placeholder", "muxflow", 12, 0)
            },
            entry("Release notes", "muxflow", 10, 0),
            entry("Voice cleanup", "muxflow", 5, 100),
        ];
        let groups = grouped(&entries, "");
        assert_eq!(
            titles(&groups.snoozed),
            ["Voice cleanup", "Docs link checker"]
        );
        assert_eq!(titles(&groups.running), ["Pitch deck", "Reconnect lag"]);
        assert_eq!(
            titles(&groups.recent),
            ["Wrapped link bug", "Woke placeholder", "Release notes"]
        );
        let rows: Vec<_> = groups.rows().map(|entry| entry.title.as_str()).collect();
        assert_eq!(
            rows,
            [
                "Voice cleanup",
                "Docs link checker",
                "Pitch deck",
                "Reconnect lag",
                "Wrapped link bug",
                "Woke placeholder",
                "Release notes",
            ]
        );
    }

    #[test]
    fn a_row_scrolls_to_its_child_past_the_headings() {
        let entries = [
            running("Pitch deck", "personal", 40),
            entry("Wrapped link bug", "muxflow", 30, 0),
            entry("Voice cleanup", "muxflow", 5, 100),
        ];
        let groups = grouped(&entries, "");
        // Snoozed heading, Voice cleanup, Running heading, Pitch deck,
        // Recent heading, Wrapped link bug.
        assert_eq!(
            (0..3)
                .map(|row| groups.child_index(row))
                .collect::<Vec<_>>(),
            [1, 3, 5]
        );
        // Up onto a group's first row shows its heading; down, or within a
        // group, scrolls to the row itself.
        assert_eq!(groups.scroll_target(0, true), 0);
        assert_eq!(groups.scroll_target(1, true), 2);
        assert_eq!(groups.scroll_target(1, false), 3);
        let recent_only = [entry("Release notes", "muxflow", 10, 0)];
        assert_eq!(grouped(&recent_only, "").child_index(0), 1);
        let two_recent = [
            entry("Release notes", "muxflow", 10, 0),
            entry("Wrapped link bug", "muxflow", 5, 0),
        ];
        assert_eq!(grouped(&two_recent, "").scroll_target(1, true), 2);
    }

    #[test]
    fn a_search_keeps_running_sessions_in_their_group() {
        let entries = [
            entry("Reconnect notes", "muxflow", 30, 0),
            running("Reconnect lag", "muxflow", 20),
        ];
        let groups = grouped(&entries, "reconnect");
        assert_eq!(titles(&groups.running), ["Reconnect lag"]);
        assert_eq!(titles(&groups.recent), ["Reconnect notes"]);
        assert!(groups.snoozed.is_empty());
    }

    #[test]
    fn a_running_row_names_only_its_workspace() {
        assert_eq!(meta(&running("x", "muxflow", 0), &Local::now()), "muxflow");
        assert_eq!(meta(&running("x", "", 0), &Local::now()), "");
    }

    #[test]
    fn a_running_row_still_says_running_to_screen_readers() {
        let now = Local::now();
        assert_eq!(
            spoken(&running("Pitch deck", "personal", 0), &now),
            "Pitch deck, personal, running"
        );
        assert_eq!(
            spoken(&running("Pitch deck", "", 0), &now),
            "Pitch deck, running"
        );
    }

    #[test]
    fn search_matches_title_workspace_and_provider() {
        let entries = [
            entry("Wrapped link bug", "muxflow", 30, 0),
            entry("Release notes", "site", 20, 0),
            HistoryEntry {
                adapter_id: "codex".into(),
                ..entry("Git panel hunks", "muxflow", 10, 0)
            },
        ];
        let recent = |query: &str| titles(&grouped(&entries, query).recent);
        assert_eq!(recent("link"), ["Wrapped link bug"]);
        assert_eq!(recent("site"), ["Release notes"]);
        assert_eq!(recent("codex"), ["Git panel hunks"]);
        assert!(recent("zzz").is_empty());
    }

    #[test]
    fn a_session_says_when_it_last_ran() {
        let zone = FixedOffset::east_opt(0).unwrap();
        let at = |month, day, hour| {
            zone.from_local_datetime(
                &NaiveDate::from_ymd_opt(2026, month, day)
                    .unwrap()
                    .and_hms_opt(hour, 5, 0)
                    .unwrap(),
            )
            .unwrap()
            .timestamp_millis()
        };
        let now = zone.timestamp_millis_opt(at(11, 13, 15)).unwrap();
        let when_at = |millis| when(&entry("x", "", millis, 0), &now);
        assert_eq!(when_at(at(11, 13, 9)), "09:05");
        assert_eq!(when_at(at(11, 12, 9)), "yesterday");
        assert_eq!(when_at(at(11, 9, 9)), "Mon");
        assert_eq!(when_at(at(10, 12, 9)), "12 Oct");
        let running = HistoryEntry {
            running: true,
            ..entry("x", "", 0, 0)
        };
        assert_eq!(when(&running, &now), "running");
    }
}
