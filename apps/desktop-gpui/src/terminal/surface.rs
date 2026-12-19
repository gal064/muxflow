//! The tiled area that holds a window's panes, measures itself and tells tmux
//! how big a client that is worth. Port of `app/TerminalWorkspaceSurface.tsx`.

use std::collections::HashSet;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::{
    AnyElement, AnyView, App, AppContext, Bounds, ClickEvent, Context, CursorStyle, DispatchPhase,
    Entity, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render, Role,
    SharedString, Size, StatefulInteractiveElement, StyleRefinement, Styled, Subscription, Task,
    WeakEntity, Window, accesskit::Orientation, canvas, component::WindowExt as _, div,
    prelude::FluentBuilder, px, relative,
};
use serde_json::json;
use terminal_engine::GridSize;
use tmux_control::{Pane, TmuxSnapshot, Window as TmuxWindow};

use crate::{
    chat::{self, ChatPane},
    connection_ui::{
        connection_reducer::ConnectionPhase, controller::ConnectionController, host_links::HostLink,
    },
    fonts,
    theme::{self, metrics::ui},
};

use super::cell_metrics::{self, BoxChrome, CellMetrics, PixelBox, cells_for_box};
use super::client_size::{
    CLIENT_RESIZE_DEBOUNCE, ClientResize, ResizeContext, ResizeOutcome, RetryDecision,
    window_cell_size,
};
use super::integration::{
    self,
    frames::{
        AFTER_GRAB_QUIET, Axis, DRAG_THRESHOLD_PX, HOVER_FOCUS_DELAY, KEY_RESIZE_CELLS, PaneEdge,
        divider_key, pane_edge_at, resize_action, resize_cells_from_pixels,
    },
};
use super::layout::{PaneRect, WindowGrid, mounted_panes, pane_rect, separators, window_grid};
use super::link::{TerminalLink, lock};
use super::pane::TerminalPane;
use super::reading::is_link_activation;

/// What fills a pane's box: its terminal, or the chat of the agent running
/// in it. A pane is one or the other for its whole life.
enum Mount {
    Terminal(Entity<TerminalPane>),
    Chat(Entity<ChatPane>),
}

impl Mount {
    /// What takes the keyboard when the pane does: a chat's composer.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            Self::Terminal(pane) => pane.read(cx).focus_handle(cx),
            Self::Chat(pane) => pane.read(cx).input_focus(cx),
        }
    }

    /// Whether the keyboard is in the pane. A chat has more than one place
    /// for it: its composer, a question's field, a button.
    fn holds_focus(&self, window: &Window, cx: &App) -> bool {
        match self {
            Self::Terminal(pane) => pane.read(cx).focus_handle(cx).is_focused(window),
            Self::Chat(pane) => pane.read(cx).root_focus().contains_focused(window, cx),
        }
    }

    fn view(&self) -> AnyView {
        match self {
            Self::Terminal(pane) => AnyView::from(pane.clone()),
            Self::Chat(pane) => AnyView::from(pane.clone()),
        }
    }
}

/// A pane's box and grid, the last time tmux described it.
struct Mounted {
    id: SharedString,
    pane: Mount,
    geometry: Pane,
    /// The right and bottom dividers, which take arrow keys.
    dividers: [FocusHandle; 2],
    /// A chat this window kept open came back, rather than one opened cold.
    kept: bool,
    _focused: Subscription,
}

#[derive(Clone, PartialEq)]
struct SurfaceTarget {
    profile_id: String,
    client_id: Option<String>,
    session_id: Option<String>,
    window_id: Option<String>,
    window_name: Option<String>,
    zoomed: bool,
    can_mutate: bool,
    server_identity: Option<String>,
}

fn active_window<'a>(snapshot: &'a TmuxSnapshot, link: &HostLink) -> Option<&'a TmuxWindow> {
    let session = link
        .active_session_id
        .as_deref()
        .or_else(|| snapshot.sessions.first().map(|session| session.id.as_str()))?;
    let in_session = || {
        snapshot
            .windows
            .iter()
            .filter(move |window| window.session_id == session)
    };
    link.active_window_id
        .as_deref()
        .and_then(|id| in_session().find(|window| window.id == id))
        .or_else(|| in_session().find(|window| window.active))
        .or_else(|| in_session().next())
}

fn box_chrome(metrics: &CellMetrics) -> BoxChrome {
    BoxChrome {
        horizontal: 0.,
        vertical: 0.,
        scrollbar: f32::from(metrics.scrollbar_width),
    }
}

/// A usable grid: what tmux says if it says something a terminal can show,
/// otherwise the box's own measurement, as `reconcilePaneGrid` falls back to.
pub fn reconcile_pane_grid(tmux: GridSize, measured: Option<GridSize>) -> Option<GridSize> {
    if tmux.columns >= 2 && tmux.rows >= 2 {
        Some(tmux)
    } else {
        measured.filter(|size| size.columns >= 2 && size.rows >= 2)
    }
}

pub struct TerminalSurface {
    this: WeakEntity<Self>,
    controller: Entity<ConnectionController>,
    link: Option<Entity<TerminalLink>>,
    panes: Vec<Mounted>,
    /// The chats this window holds open, on screen or not. Held here, with
    /// the window, so they go when it closes; a chat that leaves the screen
    /// comes back as it was left instead of being opened cold.
    chats: chat::KeptChats,
    target: Option<SurfaceTarget>,
    grid: WindowGrid,
    actual: Option<GridSize>,
    metrics: Option<Rc<CellMetrics>>,
    surface: Option<Size<Pixels>>,
    resize: ClientResize,
    font_size: f32,
    /// Runs after a change settles or a retry waits. Replaced, not stacked.
    resize_timer: Option<Task<()>>,
    take_timer: Option<Task<()>>,
    pending_focus: bool,
    active_pane: Option<String>,
    /// The panes of the host on screen that are chats, as last synced.
    chat_panes: HashSet<String>,
    terminal_visible: bool,
    /// Where the surface's top-left corner is in the window, for hit-testing
    /// a grabbed pane's drop.
    origin: Point<Pixels>,
    /// A divider being dragged. It resizes once, when released.
    divider: Option<DividerGrab>,
    /// The pane the pointer rests on, and the timer that focuses it.
    hover: Option<(SharedString, Task<()>)>,
    _subscriptions: Vec<Subscription>,
}

struct DividerGrab {
    pane_id: String,
    axis: Axis,
    origin: Point<Pixels>,
    /// The pane's length and cells along the axis, to turn pixels into cells.
    pane_pixels: f32,
    pane_cells: u16,
}

fn focus_follows_mouse(cx: &App) -> bool {
    crate::settings::get(cx).focus_follows_mouse
}

impl TerminalSurface {
    pub fn new(
        controller: Entity<ConnectionController>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let saved = f32::from(crate::settings::get(cx).terminal_font_size);
        cx.new(|cx: &mut Context<Self>| {
            let observe = cx.observe_in(&controller, window, |surface, _, window, cx| {
                surface.sync(window, cx);
            });
            // A key anywhere in the app may take the client size back. Intercepted
            // ahead of dispatch: a pane's key handler stops propagation.
            let keys = {
                let this = cx.entity().downgrade();
                cx.intercept_keystrokes(move |_, _, cx| {
                    this.update(cx, |surface, cx| surface.request_take(cx)).ok();
                })
            };
            let uploads = cx.observe_global::<integration::upload::Uploads>(|_, cx| cx.notify());
            // Focus left on nothing, or on something no longer drawn (a list
            // in a closed sidebar, a menu gone with its dialog), comes back to
            // the terminal rather than leaving the keyboard dead.
            let lost = cx.on_focus_lost(window, |surface, window, cx| {
                if surface.terminal_visible && !window.has_active_dialog(cx) {
                    surface.pending_focus = true;
                    if let Some(mounted) = surface
                        .panes
                        .iter()
                        .find(|mounted| mounted.geometry.active)
                        .or_else(|| surface.panes.first())
                    {
                        window.focus(&mounted.pane.focus_handle(cx), cx);
                        // GPUI draws nothing after a focus-lost listener moves
                        // focus, so the pane would not paint as focused nor
                        // take typed text until something else redrew.
                        window.defer(cx, |window, _| window.refresh());
                    }
                }
            });
            // The font size applies to every open terminal at once; the next
            // render measures the new cell and the panes follow.
            let settings = cx.observe_global::<crate::settings::Settings>(|surface, cx| {
                surface.font_size = f32::from(crate::settings::get(cx).terminal_font_size);
                cx.notify();
            });
            let mut surface = Self {
                this: cx.entity().downgrade(),
                controller,
                link: None,
                panes: Vec::new(),
                chats: chat::KeptChats::default(),
                target: None,
                grid: WindowGrid {
                    width: 1,
                    height: 1,
                },
                actual: None,
                metrics: None,
                surface: None,
                resize: ClientResize::default(),
                font_size: saved,
                resize_timer: None,
                take_timer: None,
                pending_focus: false,
                active_pane: None,
                chat_panes: HashSet::new(),
                terminal_visible: true,
                origin: Point::default(),
                divider: None,
                hover: None,
                _subscriptions: vec![observe, keys, uploads, lost, settings],
            };
            surface.sync(window, cx);
            surface
        })
    }

    /// Follows the controller: the host, session and window on screen, and the
    /// panes in that window.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let controller = self.controller.read(cx);
        let active = controller.active_link().cloned();
        let link_entity = active
            .as_ref()
            .and_then(|link| controller.terminal_link(&link.profile_id));
        let (target, wanted): (Option<SurfaceTarget>, Vec<Pane>) = match active.as_ref() {
            Some(link) => {
                let snapshot = &link.host_state.snapshot;
                let shown = active_window(snapshot, link);
                let panes = shown.map_or_else(Vec::new, |window| {
                    mounted_panes(&snapshot.panes, window, link.optimistic_pane(&window.id))
                });
                self.actual =
                    shown.and_then(|window| window_cell_size(&snapshot.panes, &window.id));
                self.grid = window_grid(&panes.iter().collect::<Vec<_>>());
                (
                    Some(SurfaceTarget {
                        profile_id: link.profile_id.clone(),
                        client_id: link.client_id.clone(),
                        session_id: shown.map(|w| w.session_id.clone()),
                        window_id: shown.map(|w| w.id.clone()),
                        window_name: shown.map(|w| w.name.clone()),
                        zoomed: shown.is_some_and(|w| w.zoomed),
                        can_mutate: link.host_state.can_mutate,
                        server_identity: link.host_state.server_identity.clone(),
                    }),
                    panes,
                )
            }
            None => (None, Vec::new()),
        };
        let chat_panes: HashSet<String> = active.as_ref().map_or_else(HashSet::new, |link| {
            link.host_state
                .snapshot
                .panes
                .iter()
                .filter(|pane| chat::is_chat(pane))
                .map(|pane| pane.id.clone())
                .collect()
        });
        let unchanged_link = self.link.as_ref().map(Entity::entity_id)
            == link_entity.as_ref().map(Entity::entity_id);
        if !unchanged_link {
            self.unmount_all(window, cx);
            self.link = link_entity;
        }
        let target_changed = self.target != target;
        if self.target.as_ref().and_then(|t| t.client_id.as_ref())
            != target.as_ref().and_then(|t| t.client_id.as_ref())
        {
            self.resize.reset_for_new_client();
        }
        self.target = target;
        let active_pane = wanted
            .iter()
            .find(|pane| pane.active)
            .map(|pane| pane.id.clone());
        if self.active_pane != active_pane {
            self.active_pane = active_pane;
            self.pending_focus = true;
        }
        self.apply_panes(wanted, window, cx);
        self.forget_new_chats(&chat_panes, !unchanged_link, cx);
        self.keep_chats(cx);
        if target_changed {
            self.schedule_resize(cx);
        }
        cx.notify();
    }

    /// A pane that has become a chat had its process replaced, and tmux says
    /// nothing of the screen the new one starts with: a screen kept from when
    /// it was a terminal must not come back when it is one again. Forgotten
    /// once, after the unmount that keeps it, and in the same order on the
    /// engine's channel.
    fn forget_new_chats(
        &mut self,
        chat_panes: &HashSet<String>,
        new_link: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(link) = self.link.clone() {
            link.update(cx, |link, _| {
                for pane_id in chat_panes {
                    if new_link || !self.chat_panes.contains(pane_id) {
                        link.forget(pane_id);
                    }
                }
            });
        }
        self.chat_panes.clone_from(chat_panes);
    }

    /// An app tab covers the terminal, or stops covering it. Coming back is a
    /// new claim on the client size.
    pub fn set_terminal_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.terminal_visible == visible {
            return;
        }
        self.terminal_visible = visible;
        cx.set_global(crate::terminal::integration::agents::TerminalVisibility(
            visible,
        ));
        // A chat on the surface is on screen only while the surface is: one
        // under an app tab ticks nothing and has nothing seen. The kept ones
        // off the surface are off screen already.
        for mounted in &self.panes {
            if let Mount::Chat(pane) = &mounted.pane {
                pane.update(cx, |pane, cx| pane.set_shown(visible, cx));
            }
        }
        if visible {
            self.schedule_resize(cx);
        } else {
            self.resize.take();
            self.resize_timer = None;
            self.take_timer = None;
        }
    }

    /// The command palette swapped this window's pane from its chat to its
    /// terminal. The pane's chat runs the request; the host's topology
    /// answers with the swap and [`Self::apply_panes`] remounts. False when
    /// the pane's chat is not mounted here.
    pub fn swap_pane_to_terminal(&self, pane_id: &str, cx: &mut App) -> bool {
        for mounted in &self.panes {
            if let Mount::Chat(pane) = &mounted.pane
                && mounted.id.as_ref() == pane_id
            {
                pane.update(cx, |pane, cx| pane.to_terminal(cx));
                return true;
            }
        }
        false
    }

    fn unmount_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = self.link.clone() else {
            return;
        };
        for mounted in std::mem::take(&mut self.panes) {
            self.take_off(mounted, &link, window, cx);
        }
    }

    /// Takes a pane off the surface.
    fn unmount(
        &mut self,
        index: usize,
        link: &Entity<TerminalLink>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let gone = self.panes.remove(index);
        self.take_off(gone, link, window, cx);
    }

    /// A terminal goes off the engine. A chat stays open among the window's
    /// kept chats, without the keyboard; [`Self::keep_chats`] decides
    /// whether it is let go.
    fn take_off(
        &mut self,
        gone: Mounted,
        link: &Entity<TerminalLink>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &gone.pane {
            Mount::Terminal(_) => link.update(cx, |link, _| link.unmount(gone.id.as_ref())),
            Mount::Chat(pane) => {
                if gone.pane.holds_focus(window, cx) {
                    // Typing goes to the pane on screen, not to one kept
                    // off it: render hands the keyboard to the active pane.
                    window.blur(cx);
                    self.pending_focus = true;
                }
                pane.update(cx, |pane, cx| pane.set_shown(false, cx));
            }
        }
    }

    /// Lets go of the kept chats that are gone: their tmux pane closed or is
    /// no longer a chat, their host's tmux server is another one, or their
    /// host left the app. Then of the least recently shown, beyond
    /// [`chat::KEPT_CHATS`]. Each one let go closes its chat at the host.
    fn keep_chats(&mut self, cx: &mut Context<Self>) {
        let on_screen: Vec<chat::ChatKey> = self
            .panes
            .iter()
            .filter_map(|mounted| match &mounted.pane {
                Mount::Chat(pane) => Some(pane.read(cx).key()),
                Mount::Terminal(_) => None,
            })
            .collect();
        let controller = self.controller.read(cx);
        let mut moved = Vec::new();
        let mut failures = Vec::new();
        self.chats.retain(|key, pane| {
            if on_screen.contains(key) {
                return true;
            }
            let (profile_id, server, pane_id) = key;
            let Some(link) = controller.link(profile_id) else {
                return false;
            };
            // The last topology stays while the link is down: a kept chat
            // waits for the link as the one on screen does.
            let state = &link.host_state;
            if state.server_identity.as_deref() != Some(server.as_str()) {
                return false;
            }
            match state.snapshot.panes.iter().find(|tmux| tmux.id == *pane_id) {
                Some(tmux) if chat::is_chat(tmux) => {
                    moved.push((pane.clone(), tmux.clone()));
                    true
                }
                _ => {
                    // The inline error disappears with the chat when its
                    // pane becomes a terminal. Keep the reason in the window.
                    if let Some(reason) = pane.read(cx).failure() {
                        failures.push(reason.to_owned());
                    }
                    false
                }
            }
        });
        // Its folder, for its links and its details card when it is back.
        for (pane, tmux) in moved {
            pane.update(cx, |pane, cx| pane.set_tmux_pane(&tmux, cx));
        }
        if !failures.is_empty() {
            self.controller.update(cx, |controller, cx| {
                controller.report_status(failures.join("\n"), cx)
            });
        }
        self.chats.trim(|key| on_screen.contains(key));
    }

    /// Mounts the chat of the agent in `geometry`'s pane, or tells the one
    /// mounted what tmux now says about its pane.
    fn apply_chat(&mut self, geometry: Pane, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(existing) = self
            .panes
            .iter_mut()
            .find(|mounted| mounted.id.as_ref() == geometry.id)
        {
            if let Mount::Chat(pane) = &existing.pane {
                pane.update(cx, |pane, cx| pane.set_tmux_pane(&geometry, cx));
            }
            existing.geometry = geometry;
            return;
        }
        // A chat is of one tmux server; without one there is nothing to open.
        let Some((profile_id, server)) = self
            .target
            .as_ref()
            .and_then(|target| Some((target.profile_id.clone(), target.server_identity.clone()?)))
        else {
            return;
        };
        let id: SharedString = geometry.id.clone().into();
        let key = (profile_id.clone(), server.clone(), geometry.id.clone());
        // A chat this window kept comes back as it was left, with no `OPEN`.
        // Mounted under an app tab, it is on screen once the tab goes.
        let shown = self.terminal_visible;
        let kept = self.chats.show(&key);
        let was_kept = kept.is_some();
        let pane = match kept {
            Some(pane) => {
                pane.update(cx, |pane, cx| {
                    pane.set_tmux_pane(&geometry, cx);
                    pane.set_shown(shown, cx);
                });
                pane
            }
            None => {
                let controller = self.controller.clone();
                let tmux = geometry.clone();
                let pane =
                    cx.new(|cx| ChatPane::new(profile_id, server, tmux, controller, window, cx));
                if !shown {
                    pane.update(cx, |pane, cx| pane.set_shown(false, cx));
                }
                self.chats.insert(key, pane.clone());
                pane
            }
        };
        self.pending_focus = true;
        let focused = {
            let id = id.clone();
            let handle = pane.read(cx).root_focus().clone();
            // Anywhere in the chat: its composer, a card's field, a button.
            cx.on_focus_in(&handle, window, move |surface, _, cx| {
                surface.pane_focused(&id, cx);
            })
        };
        self.panes.push(Mounted {
            id,
            pane: Mount::Chat(pane),
            geometry,
            dividers: [
                cx.focus_handle().tab_stop(true),
                cx.focus_handle().tab_stop(true),
            ],
            kept: was_kept,
            _focused: focused,
        });
    }

    /// Mounts what tmux added, unmounts what it took away, and passes each
    /// pane tmux's grid: the box only ever decides the client size.
    fn apply_panes(&mut self, wanted: Vec<Pane>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = self.link.clone() else {
            return;
        };
        let metrics = self.metrics_or_default(window);
        let measured = self.pane_measurements();
        let surface = self.surface_box();
        let grid = self.grid;
        let zoomed = self.target.as_ref().is_some_and(|t| t.zoomed);
        let previous_ids: Vec<SharedString> = self
            .panes
            .iter()
            .map(|mounted| mounted.id.clone())
            .collect();
        let wanted_ids: Vec<&str> = wanted.iter().map(|pane| pane.id.as_str()).collect();
        for gone in previous_ids
            .iter()
            .filter(|id| !wanted_ids.contains(&id.as_ref()))
        {
            if let Some(index) = self.panes.iter().position(|mounted| mounted.id == *gone) {
                self.unmount(index, &link, window, cx);
            }
        }
        let server = self
            .target
            .as_ref()
            .and_then(|target| target.server_identity.clone());
        let probes = link.read(cx).probes();
        let now = Instant::now();
        for geometry in wanted {
            // The wire's truth: a swap the person asked for lands here as a
            // pane that changed kind, and takes the stale-swap path below.
            let is_chat = chat::is_chat(&geometry);
            // What is mounted under this id is of another kind, or a chat of
            // another tmux server whose pane ids happen to match: it goes
            // before the pane is mounted as what it is now.
            if let Some(index) = self
                .panes
                .iter()
                .position(|mounted| mounted.id.as_ref() == geometry.id)
            {
                let stale = match &self.panes[index].pane {
                    Mount::Terminal(_) => is_chat,
                    Mount::Chat(pane) => {
                        !is_chat || Some(pane.read(cx).server_identity()) != server.as_deref()
                    }
                };
                if stale {
                    self.unmount(index, &link, window, cx);
                }
            }
            if is_chat {
                // No grid to reconcile: a chat is laid out in pixels.
                lock(&probes).mismatch.clear(&geometry.id);
                self.apply_chat(geometry, window, cx);
                continue;
            }
            let tmux = GridSize {
                columns: usize::from(geometry.width),
                rows: usize::from(geometry.height),
            };
            let measured_size = measured(&geometry, grid, surface, zoomed);
            let grid_size = reconcile_pane_grid(tmux, measured_size);
            if grid_size == Some(tmux) {
                lock(&probes)
                    .mismatch
                    .note_grids(&geometry.id, tmux, measured_size, now);
            } else {
                lock(&probes).mismatch.clear(&geometry.id);
            }
            if let Some(existing) = self
                .panes
                .iter_mut()
                .find(|mounted| mounted.id.as_ref() == geometry.id)
            {
                existing.geometry = geometry;
                if let Some(size) = grid_size {
                    link.read(cx).set_grid(existing.id.as_ref(), size);
                }
                continue;
            }
            let Some(size) = grid_size else {
                continue;
            };
            let id: SharedString = geometry.id.clone().into();
            let pane_metrics = metrics.clone();
            let pane_link = link.clone();
            let pane_probes = probes.clone();
            let pane = cx.new(|cx| {
                TerminalPane::new(id.clone(), pane_link, pane_metrics, pane_probes, window, cx)
            });
            link.update(cx, |link, cx| link.mount(&id, &pane, size, cx));
            self.pending_focus = true;
            let focused = {
                let id = id.clone();
                let handle = pane.read(cx).focus_handle(cx);
                cx.on_focus(&handle, window, move |surface, _, cx| {
                    surface.pane_focused(&id, cx);
                })
            };
            self.panes.push(Mounted {
                id,
                pane: Mount::Terminal(pane),
                geometry,
                dividers: [
                    cx.focus_handle().tab_stop(true),
                    cx.focus_handle().tab_stop(true),
                ],
                kept: false,
                _focused: focused,
            });
        }
    }

    fn pane_measurements(
        &self,
    ) -> impl Fn(&Pane, WindowGrid, Option<PixelBox>, bool) -> Option<GridSize> + use<> {
        let metrics = self.metrics.clone();
        move |geometry, grid, surface, zoomed| {
            let surface = surface?;
            let metrics = metrics.as_ref()?;
            let rect = pane_rect(geometry, grid, surface, zoomed);
            cells_for_box(
                PixelBox {
                    width: rect.width,
                    height: rect.height,
                },
                metrics.cell(),
                box_chrome(metrics),
            )
        }
    }

    fn surface_box(&self) -> Option<PixelBox> {
        self.surface.map(|surface| PixelBox {
            width: f32::from(surface.width),
            height: f32::from(surface.height),
        })
    }

    fn metrics_or_default(&mut self, window: &mut Window) -> Rc<CellMetrics> {
        if self.metrics.is_none() {
            self.metrics = Some(Rc::new(self.measure(window)));
        }
        self.metrics.clone().expect("just set")
    }

    fn measure(&self, window: &mut Window) -> CellMetrics {
        let font_size = ui(self.font_size).to_pixels(window.rem_size());
        cell_metrics::measure(window, fonts::MONO, font_size)
    }

    fn measured_surface(
        &mut self,
        measured: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.surface == Some(measured) {
            return;
        }
        self.surface = Some(measured);
        self.apply_panes_for_new_box(window, cx);
        self.schedule_resize(cx);
        cx.notify();
    }

    /// The box moved: every pane's measured size is a new fact for the probe.
    fn apply_panes_for_new_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted: Vec<Pane> = self
            .panes
            .iter()
            .map(|mounted| mounted.geometry.clone())
            .collect();
        self.apply_panes(wanted, window, cx);
    }

    fn resize_context(&self) -> ResizeContext {
        let actual = self.actual;
        let target = self.target.as_ref();
        ResizeContext {
            client_id: target.and_then(|t| t.client_id.clone()),
            session_id: target.and_then(|t| t.session_id.clone()),
            window_id: target.and_then(|t| t.window_id.clone()),
            can_mutate: target.is_some_and(|t| t.can_mutate),
            surface: self.surface_box(),
            cell: self.metrics.as_ref().map(|metrics| metrics.cell()),
            chrome: self
                .metrics
                .as_deref()
                .map_or_else(BoxChrome::default, box_chrome),
            actual,
            terminal_visible: self.terminal_visible,
        }
    }

    fn schedule_resize(&mut self, cx: &mut Context<Self>) {
        let timer = cx.background_executor().timer(CLIENT_RESIZE_DEBOUNCE);
        self.resize_timer = Some(cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| this.send_resize(cx)).ok();
        }));
    }

    fn send_resize(&mut self, cx: &mut Context<Self>) {
        let context = self.resize_context();
        match self.resize.evaluate(&context, Instant::now()) {
            ResizeOutcome::Nothing => {}
            ResizeOutcome::Report(message) => self.report(message, cx),
            ResizeOutcome::Send(request) => {
                let Some(link) = self.link.clone() else {
                    return;
                };
                let answer = link.read(cx).backend().resize_client(
                    request.client_id.clone(),
                    request.size.columns as u16,
                    request.size.rows as u16,
                    request.session_id.clone(),
                    request.window_id.clone(),
                );
                cx.spawn(async move |this, cx| {
                    let outcome = answer.await;
                    this.update(cx, |this, cx| match outcome {
                        Ok(()) => this.resize.landed(),
                        Err(error) => this.resize_failed(request, error, cx),
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    fn resize_failed(
        &mut self,
        request: super::client_size::ResizeRequest,
        error: String,
        cx: &mut Context<Self>,
    ) {
        let context = self.resize_context();
        match self.resize.failed(&request, &context, error) {
            RetryDecision::RetryAfter(delay) => {
                let timer = cx.background_executor().timer(delay);
                self.resize_timer = Some(cx.spawn(async move |this, cx| {
                    timer.await;
                    this.update(cx, |this, cx| this.send_resize(cx)).ok();
                }));
            }
            RetryDecision::Report(message) => self.report(message, cx),
            RetryDecision::Nothing => {}
        }
    }

    fn request_take(&mut self, cx: &mut Context<Self>) {
        if self.take_timer.is_some() {
            return;
        }
        let context = self.resize_context();
        if !self.resize.take_due(&context, Instant::now()) {
            return;
        }
        let timer = cx.background_executor().timer(CLIENT_RESIZE_DEBOUNCE);
        self.take_timer = Some(cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                this.take_timer = None;
                let context = this.resize_context();
                if this.resize.take_due(&context, Instant::now()) {
                    this.resize.take();
                    this.send_resize(cx);
                }
            })
            .ok();
        }));
    }

    fn report(&mut self, message: String, cx: &mut Context<Self>) {
        self.controller
            .update(cx, |controller, cx| controller.report_status(message, cx));
    }

    /// Sends one tmux action for the window on screen, reporting a refusal
    /// unless `quiet`. Nothing is sent while the host cannot be changed.
    ///
    /// Guarded by the server alone, with no topology generation: a focus or a
    /// resize names its pane, which is the whole of what it needs to be right,
    /// and a generation that moves under a dragged divider is no reason to
    /// refuse it.
    fn tmux_action(&mut self, mut action: serde_json::Value, quiet: bool, cx: &mut Context<Self>) {
        let (Some(link), Some(target)) = (self.link.clone(), self.target.as_ref()) else {
            return;
        };
        if !target.can_mutate {
            return;
        }
        let (Some(client_id), Some(server)) =
            (target.client_id.clone(), target.server_identity.clone())
        else {
            return;
        };
        action["expected_server_identity"] = server.into();
        let answer = link.read(cx).backend().tmux_action(client_id, action);
        cx.spawn(async move |this, cx| {
            if let Err(error) = answer.await
                && !quiet
            {
                this.update(cx, |this, cx| this.report(error, cx)).ok();
            }
        })
        .detach();
    }

    /// Hands the keyboard to the active pane, once it is mounted: a workspace
    /// or tab chosen from the sidebar or the strip is chosen to type in, as
    /// the Tauri app focuses the pane it mounts.
    pub fn focus_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.blur(cx);
        self.pending_focus = true;
        cx.notify();
    }

    /// A pane took the keyboard: a click, hover or a keyboard move. tmux's
    /// active pane follows, as it does when the Tauri app's pane is focused.
    fn pane_focused(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        let Some(mounted) = self.panes.iter().find(|mounted| mounted.id == pane_id) else {
            return;
        };
        if mounted.geometry.active {
            return;
        }
        let action = json!({
            "kind": "focusPaneInPlace",
            "session_id": mounted.geometry.session_id,
            "window_id": mounted.geometry.window_id,
            "pane_id": pane_id,
        });
        // A delayed hover must leave another client's newer tab selection alone.
        self.tmux_action(action, true, cx);
    }

    fn begin_divider_drag(&mut self, pane_id: &str, axis: Axis, origin: Point<Pixels>) {
        if !self.target.as_ref().is_some_and(|target| target.can_mutate) {
            return;
        }
        let Some((mounted, surface)) = self
            .panes
            .iter()
            .find(|mounted| mounted.id == pane_id)
            .zip(self.surface_box())
        else {
            return;
        };
        let zoomed = self.target.as_ref().is_some_and(|target| target.zoomed);
        let rect = pane_rect(&mounted.geometry, self.grid, surface, zoomed);
        let (pane_pixels, pane_cells) = match axis {
            Axis::Horizontal => (rect.width, mounted.geometry.width),
            Axis::Vertical => (rect.height, mounted.geometry.height),
        };
        self.divider = Some(DividerGrab {
            pane_id: pane_id.to_owned(),
            axis,
            origin,
            pane_pixels,
            pane_cells,
        });
    }

    fn end_divider_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(grab) = self.divider.take() else {
            return;
        };
        let delta = f32::from(match grab.axis {
            Axis::Horizontal => position.x - grab.origin.x,
            Axis::Vertical => position.y - grab.origin.y,
        });
        if delta.abs() < DRAG_THRESHOLD_PX {
            return;
        }
        let cells = resize_cells_from_pixels(delta, grab.pane_pixels, grab.pane_cells);
        self.tmux_action(
            resize_action(&grab.pane_id, grab.axis, delta >= 0., cells),
            false,
            cx,
        );
    }

    /// Arrow keys along a focused divider's axis move it two cells.
    fn divider_key(&mut self, pane_id: &str, axis: Axis, key: &str, cx: &mut Context<Self>) {
        let Some(forward) = divider_key(axis, key) else {
            return;
        };
        cx.stop_propagation();
        self.tmux_action(
            resize_action(pane_id, axis, forward, KEY_RESIZE_CELLS),
            false,
            cx,
        );
    }

    /// A press with the link modifier grabs the pane, unless it is on a link,
    /// which that modifier opens: a terminal's at once, a chat's on release. Claimed before the pane sees it, so no
    /// selection starts and a program reading the mouse gets no click. The
    /// grab does not focus the pane. It is a drag like any other once the
    /// pointer travels: nothing moves until it is dropped.
    fn press_frame(
        &mut self,
        pane_id: &SharedString,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left
            || !is_link_activation(&event.modifiers)
            || !self.target.as_ref().is_some_and(|target| target.can_mutate)
        {
            return;
        }
        let Some(mounted) = self.panes.iter().find(|mounted| mounted.id == *pane_id) else {
            return;
        };
        match &mounted.pane {
            Mount::Terminal(pane) if integration::link_at(pane.read(cx), event.position) => {
                return;
            }
            // A chat's link opens on this press as on a plain one, as a
            // terminal's does: the chat is told where it began, so a release
            // that has not travelled opens the link under it. One that has is
            // the grab's.
            Mount::Chat(chat) => chat.read(cx).note_press(event.position),
            Mount::Terminal(_) => {}
        }
        cx.stop_propagation();
        self.hover = None;
        let payload = self.target.as_ref().and_then(|target| {
            crate::workspaces::current(cx)?.read(cx).pane_payload(
                &target.profile_id,
                pane_id,
                None,
                cx,
            )
        });
        crate::dragdrop::press(payload, event.position, cx);
    }

    /// A divider release this window never saw: no later click may resize.
    fn move_frame(&mut self, event: &MouseMoveEvent) {
        if event.pressed_button.is_none() {
            self.divider = None;
        }
    }

    /// Offers the pane edge under a drag's pointer as a place to drop.
    fn offer_pane_edge(&self, position: Point<Pixels>, cx: &mut App) {
        if let Some((pane_id, edge)) = self.drop_target(position) {
            crate::dragdrop::offer(
                crate::dragdrop::DropTarget::Pane {
                    pane_id: pane_id.to_string(),
                    edge,
                },
                cx,
            );
        }
    }

    /// The pane edge under a window position.
    fn drop_target(&self, position: Point<Pixels>) -> Option<(SharedString, PaneEdge)> {
        let surface = self.surface_box()?;
        let zoomed = self.target.as_ref().is_some_and(|target| target.zoomed);
        let x = f32::from(position.x - self.origin.x);
        let y = f32::from(position.y - self.origin.y);
        self.panes.iter().find_map(|mounted| {
            let rect = pane_rect(&mounted.geometry, self.grid, surface, zoomed);
            // Half-open, so a split boundary belongs to one pane.
            let inside = x >= rect.left
                && x < rect.left + rect.width
                && y >= rect.top
                && y < rect.top + rect.height;
            let edge = inside
                .then(|| pane_edge_at((x - rect.left) / rect.width, (y - rect.top) / rect.height))
                .flatten()?;
            Some((mounted.id.clone(), edge))
        })
    }

    /// Port of `usePaneHoverFocus`. Every check is repeated when the timer
    /// fires, because the delay is exactly when a dialog can open.
    fn hover_moved(
        &mut self,
        pane_id: &SharedString,
        pressed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Decided once per entry into a pane, as a pointer enter would be.
        if self.hover.as_ref().is_some_and(|(id, _)| id == pane_id) {
            return;
        }
        // A held button is a selection or a drag crossing panes, and the
        // pane a grab was just dropped beside is no hover either: such an
        // entry focuses nothing until the pointer leaves and comes back.
        let after_grab =
            crate::dragdrop::ended_at(cx).is_some_and(|ended| ended.elapsed() < AFTER_GRAB_QUIET);
        let task = if pressed || self.divider.is_some() || crate::dragdrop::active(cx) || after_grab
        {
            Task::ready(())
        } else {
            let timer = cx.background_executor().timer(HOVER_FOCUS_DELAY);
            let id = pane_id.clone();
            cx.spawn_in(window, async move |this, cx| {
                timer.await;
                let _ = this.update_in(cx, |surface, window, cx| {
                    surface.hover_rested(&id, window, cx);
                });
            })
        };
        self.hover = Some((pane_id.clone(), task));
    }

    fn hover_rested(
        &mut self,
        pane_id: &SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A docked document is one more pane to come back from.
        let docked = crate::editor::docked_id(cx).is_some();
        if !self.hover.as_ref().is_some_and(|(id, _)| id == pane_id)
            || (self.panes.len() < 2 && !docked)
            || !window.is_window_active()
            || !focus_follows_mouse(cx)
        {
            return;
        }
        let handles: Vec<FocusHandle> = self
            .panes
            .iter()
            .map(|mounted| mounted.pane.focus_handle(cx))
            .collect();
        let Some(target) = self
            .panes
            .iter()
            .position(|mounted| mounted.id == *pane_id)
            .map(|index| handles[index].clone())
        else {
            return;
        };
        // Never taken from anything but another pane or a divider between
        // them: a field, a dialog or a menu keeps the keyboard while the
        // pointer drifts over a split.
        let ours = |focused: &FocusHandle| {
            handles.contains(focused)
                || self
                    .panes
                    .iter()
                    .any(|mounted| mounted.dividers.contains(focused))
        };
        let elsewhere = window.focused(cx).is_some_and(|focused| !ours(&focused))
            && !crate::editor::dock_input_focused(window, cx);
        if target.is_focused(window) || elsewhere {
            return;
        }
        window.focus(&target, cx);
    }

    fn hover_left(&mut self, pane_id: &SharedString) {
        if self.hover.as_ref().is_some_and(|(id, _)| id == pane_id) {
            self.hover = None;
        }
    }

    fn refresh_metrics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fresh = Rc::new(self.measure(window));
        if self.metrics.as_ref() == Some(&fresh) {
            return;
        }
        self.metrics = Some(fresh.clone());
        for mounted in &self.panes {
            if let Mount::Terminal(pane) = &mounted.pane {
                pane.update(cx, |pane, cx| pane.set_metrics(fresh.clone(), cx));
            }
        }
        self.schedule_resize(cx);
    }
}

impl Render for TerminalSurface {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_metrics(window, cx);
        // Focus moves between panes with tmux's active pane, but is not taken
        // from anything else that holds it.
        let surface_holds_focus = self
            .panes
            .iter()
            .any(|mounted| mounted.pane.holds_focus(window, cx));
        // With nothing focused the terminal takes the keyboard back: a dialog
        // opened from a menu returns focus to that menu, which is gone.
        let unowned =
            self.terminal_visible && window.focused(cx).is_none() && !window.has_active_dialog(cx);
        if (self.pending_focus && surface_holds_focus) || unowned {
            let active = self
                .panes
                .iter()
                .find(|mounted| mounted.geometry.active)
                .or_else(|| self.panes.first());
            if let Some(mounted) = active {
                // Not taken from a field of the chat that already has it.
                if !mounted.pane.holds_focus(window, cx) {
                    window.focus(&mounted.pane.focus_handle(cx), cx);
                }
                self.pending_focus = false;
            }
        }
        // An agent switch to a chat ends on this frame; a terminal's ends
        // where its screen paints.
        if self.terminal_visible
            && crate::perf::agent_switch_pending()
            && let Some(target) = &self.target
        {
            for mounted in &self.panes {
                if let Mount::Chat(_) = &mounted.pane {
                    crate::perf::agent_switch_shown(
                        &target.profile_id,
                        &mounted.id,
                        "chat",
                        mounted.kept,
                        window,
                    );
                }
            }
        }
        let palette = theme::palette(cx);
        let label: SharedString = self
            .target
            .as_ref()
            .and_then(|target| target.window_name.clone())
            .map_or_else(
                || "Terminal".to_owned(),
                |name| {
                    // The agent CLI's own status ticker is a second report of
                    // a state the app draws itself; screen readers skip it too.
                    let name = crate::agents::labels::strip_agent_status_glyphs(&name);
                    format!("Terminal tab {name}")
                },
            )
            .into();
        let surface = self.surface_box();
        let zoomed = self.target.as_ref().is_some_and(|target| target.zoomed);
        let grid = self.grid;
        let drop_pane = match crate::dragdrop::marker(cx) {
            Some((_, crate::dragdrop::DropTarget::Pane { pane_id, edge })) => {
                Some((pane_id.clone(), *edge))
            }
            _ => None,
        };
        let drop_edge = |id: &SharedString| {
            drop_pane
                .as_ref()
                .filter(|(target, _)| target.as_str() == id.as_ref())
                .map(|(_, edge)| *edge)
        };
        let frames: Vec<_> = surface.map_or(Vec::new(), |surface| {
            self.panes
                .iter()
                .map(|mounted| {
                    let PaneRect {
                        left,
                        top,
                        width,
                        height,
                    } = pane_rect(&mounted.geometry, grid, surface, zoomed);
                    let (right, bottom) =
                        separators(&mounted.geometry, grid, self.panes.len() > 1, zoomed);
                    let id = mounted.id.clone();
                    // Measured pixels of this surface, already scaled.
                    div()
                        .id(SharedString::from(format!("pane-frame-{id}")))
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(width))
                        .h(px(height))
                        .on_mouse_move(cx.listener({
                            let id = id.clone();
                            move |surface, event: &MouseMoveEvent, window, cx| {
                                let pressed = event.pressed_button.is_some();
                                surface.hover_moved(&id, pressed, window, cx);
                            }
                        }))
                        // Leaving the pane, wherever to, ends its entry.
                        .on_hover(cx.listener({
                            let id = id.clone();
                            move |surface, hovered: &bool, _, _| {
                                if !*hovered {
                                    surface.hover_left(&id);
                                }
                            }
                        }))
                        .child(
                            div()
                                .id("pane-grip")
                                .size_full()
                                .overflow_hidden()
                                .capture_any_mouse_down(cx.listener({
                                    let id = id.clone();
                                    move |surface, event: &MouseDownEvent, _, cx| {
                                        surface.press_frame(&id, event, cx);
                                    }
                                }))
                                .child(
                                    mounted
                                        .pane
                                        .view()
                                        .cached(StyleRefinement::default().size_full()),
                                ),
                        )
                        .when_some(drop_edge(&id), |frame, edge| {
                            frame.child(drop_hint(edge, cx))
                        })
                        .when(right, |frame| {
                            frame.child(self.divider_handle(mounted, Axis::Horizontal, cx))
                        })
                        .when(bottom, |frame| {
                            frame.child(self.divider_handle(mounted, Axis::Vertical, cx))
                        })
                        .when_some(
                            view_toggle(mounted, self.target.as_ref(), cx),
                            |frame, pill| frame.child(pill),
                        )
                })
                .collect()
        });
        let measure = {
            let this = self.this.clone();
            canvas(
                move |bounds: Bounds<Pixels>, window, cx| {
                    let this = this.clone();
                    let handle = window.window_handle();
                    // Layout is under way; the measurement may change state.
                    cx.defer(move |cx| {
                        let _ = handle.update(cx, |_, window, cx| {
                            this.update(cx, |surface, cx| {
                                surface.origin = bounds.origin;
                                surface.measured_surface(bounds.size, window, cx)
                            })
                            .ok();
                        });
                    });
                },
                // Anywhere in the window, as a press outside the surface may
                // take the client size back too.
                {
                    let this = self.this.clone();
                    move |_, _, window, _| {
                        let pressed = this.clone();
                        window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture {
                                pressed
                                    .update(cx, |surface, cx| surface.request_take(cx))
                                    .ok();
                            }
                        });
                        // A divider is released wherever the pointer is by then.
                        let released = this.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture {
                                released
                                    .update(cx, |surface, cx| {
                                        surface.end_divider_drag(event.position, cx)
                                    })
                                    .ok();
                            }
                        });
                        // A drag offers the pane edge under it as a place to
                        // drop; the window's drag listeners, painted first,
                        // have already seen this move.
                        let moved = this.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            moved
                                .update(cx, |surface, cx| {
                                    surface.move_frame(event);
                                    if crate::dragdrop::active(cx) {
                                        surface.offer_pane_edge(event.position, cx);
                                    }
                                })
                                .ok();
                        });
                    }
                },
            )
            .absolute()
            .left_0()
            .top_0()
            .size_full()
        };
        // With no workspace at all it is the first thing a new install shows.
        // Only a connected host that has none: while the app is still loading,
        // or a new workspace's panes are mounting, an empty frame is not news.
        let empty = self.panes.is_empty()
            && self.target.as_ref().is_some_and(|target| {
                !crate::workspaces::current(cx)
                    .is_some_and(|workspaces| workspaces.read(cx).creating_on(&target.profile_id))
            })
            && self
                .controller
                .read(cx)
                .active_host_state()
                .is_some_and(|host| {
                    host.phase == ConnectionPhase::Connected && host.snapshot.sessions.is_empty()
                });
        div()
            .id("terminal-surface")
            .role(Role::Group)
            .aria_label(label)
            .size_full()
            .bg(palette.term_bg)
            .child(
                div()
                    .id("terminal-window")
                    .relative()
                    .size_full()
                    .child(measure)
                    .children(frames)
                    .when(empty, |window| {
                        window.child(
                            div()
                                .px(ui(12.))
                                .py(ui(10.))
                                .text_size(ui(theme::metrics::TYPE_SECONDARY))
                                .text_color(palette.chrome_faint)
                                .child("No tmux panes in this terminal window."),
                        )
                    })
                    .children(integration::upload_list(cx)),
            )
    }
}

/// The pill that swaps a pane between its chat and its terminal, on both
/// faces of a pane that runs an agent the host can make a chat. Over a
/// terminal at its top right corner, which nothing else draws there; over a
/// chat at its top left, because the Details card owns that face's top right.
/// The plain toolbar tone, so it reads as chrome rather than as content.
fn view_toggle(
    mounted: &Mounted,
    target: Option<&SurfaceTarget>,
    cx: &mut Context<TerminalSurface>,
) -> Option<AnyElement> {
    let profile_id = target.map(|target| target.profile_id.clone())?;
    let pane_id = mounted.id.to_string();
    let (label, left, chat) = match &mounted.pane {
        Mount::Chat(pane) => ("Terminal", true, Some(pane.clone())),
        Mount::Terminal(_) if !chat::agent_can_chat_in_pane(&profile_id, &pane_id, cx) => {
            return None;
        }
        Mount::Terminal(_) => ("Chat", false, None),
    };
    let server = target.and_then(|target| target.server_identity.clone())?;
    let palette = theme::palette(cx);
    let pill = div()
        .id(SharedString::from(format!("pane-view-toggle-{pane_id}")))
        .absolute()
        .top(ui(8.))
        .when(left, |pill| pill.left(ui(8.)))
        .when(!left, |pill| pill.right(ui(8.)))
        .px(ui(8.))
        .py(ui(3.))
        .rounded(ui(6.))
        .cursor_pointer()
        .bg(palette.chrome_raised)
        .border_1()
        .border_color(palette.chrome_border)
        .text_color(palette.chrome_dim)
        .text_size(ui(theme::metrics::TYPE_META))
        .child(label)
        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| match &chat {
            Some(pane) => pane.update(cx, |pane, cx| pane.to_terminal(cx)),
            None => chat::to_chat(&profile_id, &server, &pane_id, cx),
        }));
    Some(pill.into_any_element())
}

/// The half of a pane a grabbed pane would fill: `.pane-drop-hint`.
fn drop_hint(edge: PaneEdge, cx: &App) -> AnyElement {
    let palette = theme::palette(cx);
    let hint = div()
        .absolute()
        .top(ui(6.))
        .bottom(ui(6.))
        .left(ui(6.))
        .right(ui(6.))
        .border_2()
        .border_dashed()
        .border_color(palette.accent)
        .rounded(ui(6.))
        .bg(palette.accent_wash);
    match edge {
        PaneEdge::Left => hint.right(relative(0.5)),
        PaneEdge::Right => hint.left(relative(0.5)),
        PaneEdge::Top => hint.bottom(relative(0.5)),
        PaneEdge::Bottom => hint.top(relative(0.5)),
    }
    .into_any_element()
}

impl TerminalSurface {
    /// Port of the `divider-handle` in `TerminalWorkspaceSurface.tsx`: the
    /// hairline on a pane's right or bottom edge, dragged or moved by arrow keys.
    fn divider_handle(&self, mounted: &Mounted, axis: Axis, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let id = mounted.id.clone();
        let (focus, name, orientation, cursor, share) = match axis {
            Axis::Horizontal => (
                &mounted.dividers[0],
                "horizontally",
                Orientation::Vertical,
                CursorStyle::ResizeLeftRight,
                f64::from(mounted.geometry.width) / self.grid.width.max(1) as f64,
            ),
            Axis::Vertical => (
                &mounted.dividers[1],
                "vertically",
                Orientation::Horizontal,
                CursorStyle::ResizeUpDown,
                f64::from(mounted.geometry.height) / self.grid.height.max(1) as f64,
            ),
        };
        let line = div().absolute().bg(palette.chrome_hairline);
        let line = match axis {
            Axis::Horizontal => line.top_0().left_0().h_full().w(ui(1.)),
            Axis::Vertical => line.bottom_0().left_0().w_full().h(ui(1.)),
        };
        let handle = div()
            .id(SharedString::from(format!("divider-{name}-{id}")))
            .role(Role::Splitter)
            .aria_label(SharedString::from(format!("Resize {id} {name}")))
            .aria_orientation(orientation)
            .aria_numeric_value((share * 100.).round())
            .track_focus(focus)
            .focus_visible(move |style| style.bg(palette.accent_wash))
            .absolute()
            // The grip over the pane's edge is the divider's alone: a press
            // there is neither a selection nor a pane grab.
            .occlude()
            .cursor(cursor)
            .child(line)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener({
                    let id = id.clone();
                    move |surface, event: &MouseDownEvent, _, cx| {
                        surface.begin_divider_drag(&id, axis, event.position);
                        // The pane under the grip must not start a selection.
                        cx.stop_propagation();
                    }
                }),
            )
            .on_key_down(cx.listener(move |surface, event: &KeyDownEvent, _, cx| {
                surface.divider_key(&id, axis, &event.keystroke.key, cx);
            }));
        match axis {
            // The separator cell tmux leaves between panes keeps the grip
            // clear of the scrollbar, even on a narrow split.
            Axis::Horizontal => handle.top_0().left(relative(1.)).h_full().w(ui(4.)),
            Axis::Vertical => handle.bottom_0().left_0().w_full().h(ui(4.)),
        }
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(columns: usize, rows: usize) -> GridSize {
        GridSize { columns, rows }
    }

    #[test]
    fn tmux_grid_wins_over_what_the_box_measured() {
        assert_eq!(
            reconcile_pane_grid(grid(49, 14), Some(grid(50, 15))),
            Some(grid(49, 14)),
        );
    }

    #[test]
    fn the_box_counts_only_when_tmux_reports_no_usable_grid() {
        assert_eq!(
            reconcile_pane_grid(grid(0, 0), Some(grid(50, 15))),
            Some(grid(50, 15)),
        );
        assert_eq!(reconcile_pane_grid(grid(0, 0), Some(grid(1, 15))), None);
        assert_eq!(reconcile_pane_grid(grid(0, 0), None), None);
    }
}
