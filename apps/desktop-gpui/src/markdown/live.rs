//! A Markdown tab's Live view: the `live-markdown` crate's view over the tab's
//! document buffer. Port of `features/files/LiveMarkdownEditor.tsx`.
//!
//! The buffer stays the document's, so autosave, dirty state, changes on disk
//! and reconnects are handled where the source editor's are. The view takes
//! the buffer's text when it changes from anywhere else, and each of its edits
//! goes into the buffer as one replacement of the span it changed. An IME
//! preedit is never handed over until it is committed.

use std::{collections::HashMap, ops::Range, rc::Rc};

use gpui_kit::{
    AnyView, App, AppContext, Context, Entity, EntityId, Focusable, Global, IntoElement, Render,
    StyleRefinement, Styled, Subscription, WeakEntity, Window,
};
use live_markdown::{
    doc::minimal_change,
    view::{LiveEvent, LiveStyle, LiveView},
};

use crate::{
    editor::{Document, LiveFind, LiveMarkdown, LiveShown},
    fonts,
};

/// Each document's Live view, kept while the document lives, so its caret,
/// scroll and undo outlast a tab switch as the source editor's do.
#[derive(Default)]
struct Surfaces(HashMap<EntityId, Entity<Surface>>);

impl Global for Surfaces {}

/// The seam the editor draws Live through.
pub fn live_markdown() -> LiveMarkdown {
    LiveMarkdown {
        surface: Rc::new(surface),
        limit_bytes: live_markdown::LIMIT_BYTES,
    }
}

/// The Live view of `document` and the handle that takes its keyboard.
fn surface(
    record: &desktop_core::app_state::AppTabRecord,
    document: &Entity<Document>,
    window: &mut Window,
    cx: &mut App,
) -> LiveShown {
    let surface = kept(document, window, cx);
    let media = surface.read(cx).media.clone();
    super::media::drawn(&media, "markdown-media-live", window, cx);
    // The tab record is replaced as the tab is moved; links resolve against its session.
    surface.update(cx, |surface, _| {
        surface.session_id = record.session_id.clone()
    });
    let (focus, find) = {
        let surface = surface.read(cx);
        (surface.view.focus_handle(cx), surface.find.clone())
    };
    LiveShown {
        element: surface.into_any_element(),
        focus,
        find,
    }
}

/// The document's Live surface, made the first time it is shown.
fn kept(document: &Entity<Document>, window: &mut Window, cx: &mut App) -> Entity<Surface> {
    let id = document.entity_id();
    if let Some(surface) = cx
        .try_global::<Surfaces>()
        .and_then(|surfaces| surfaces.0.get(&id))
    {
        return surface.clone();
    }
    let surface = cx.new(|cx| Surface::new(document, window, cx));
    cx.observe_release(document, move |_, cx| {
        cx.default_global::<Surfaces>().0.remove(&id);
    })
    .detach();
    cx.default_global::<Surfaces>()
        .0
        .insert(id, surface.clone());
    surface
}

/// The buffer as the view holds it: line breaks are `\n` whatever the file
/// uses, and autosave writes the file's own back.
fn normalized(buffer: &str) -> String {
    buffer.replace("\r\n", "\n").replace('\r', "\n")
}

fn style(cx: &App) -> LiveStyle {
    let (p, dark) = super::view::palette(cx);
    LiveStyle {
        sans: fonts::SANS.into(),
        mono: fonts::MONO.into(),
        background: p.chrome_bg.into(),
        ink: p.chrome_ink.into(),
        ink_strong: p.chrome_ink_strong.into(),
        dim: p.chrome_dim.into(),
        accent: p.accent.into(),
        selection: p.accent_wash.into(),
        raised: p.chrome_raised.into(),
        hairline: p.chrome_hairline.into(),
        border: p.chrome_border.into(),
        dark,
    }
}

struct Surface {
    /// Weak: the surface is kept until the document is released.
    document: WeakEntity<Document>,
    view: Entity<LiveView>,
    /// The document's images and HTML pictures, shared with Preview.
    media: Entity<super::media::Media>,
    find: Rc<dyn LiveFind>,
    /// The document revision the view shows.
    synced: u64,
    /// The tab's session, which a followed link must still be in.
    session_id: String,
    /// The buffer has CR line breaks, which the view does not: its offsets
    /// are not the buffer's.
    crlf: bool,
    _subscriptions: Vec<Subscription>,
}

impl Surface {
    fn new(document: &Entity<Document>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let buffer = document.read(cx).text().map(|text| text.to_string());
        let buffer = buffer.unwrap_or_default();
        let text = normalized(&buffer);
        let style = style(cx);
        let view = cx.new(|cx| LiveView::new(&text, style, window, cx));
        let media = super::media::of(document, cx);
        let surface = cx.weak_entity();
        let follow: super::media::Follow = Rc::new(move |href, cx| {
            surface.update(cx, |this, cx| this.follow(href, cx)).ok();
        });
        let drawing = media.clone();
        view.update(cx, |view, _| {
            view.set_media(Rc::new(move |shown, width, window, cx| {
                drawing.update(cx, |media, cx| {
                    media.element(shown, Some(width), None, follow.clone(), window, cx)
                })
            }))
        });
        let subscriptions = vec![
            // A picture arrived.
            cx.observe(&media, |this, _, cx| {
                this.view.update(cx, |_, cx| cx.notify())
            }),
            cx.observe(document, |this, _, cx| this.sync(cx)),
            cx.subscribe_in(
                &view,
                window,
                |this, _, event: &LiveEvent, _window, cx| match event {
                    LiveEvent::Edited => this.push(cx),
                    LiveEvent::Link(href) => this.follow(href, cx),
                },
            ),
        ];
        Self {
            synced: document.read(cx).revision(),
            session_id: String::new(),
            crlf: buffer.contains('\r'),
            document: document.downgrade(),
            find: Rc::new(Find(view.clone())),
            view,
            media,
            _subscriptions: subscriptions,
        }
    }

    /// The buffer changed: on disk, after a reconnect, or in the source
    /// editor. The view takes the text and keeps its caret.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some(document) = self.document.upgrade() else {
            return;
        };
        let document = document.read(cx);
        if document.revision() == self.synced {
            return;
        }
        // A file read past the limit shows as source: the kept view waits
        // for it to come back under rather than take its text on every key.
        if document
            .read_bytes()
            .is_some_and(|bytes| bytes > live_markdown::LIMIT_BYTES)
        {
            return;
        }
        self.synced = document.revision();
        let Some(buffer) = document.text() else {
            return;
        };
        let buffer = buffer.to_string();
        self.crlf = buffer.contains('\r');
        let text = normalized(&buffer);
        self.view.update(cx, |view, cx| view.set_text(&text, cx));
    }

    /// A ⌘-clicked link (Ctrl on Linux), opened as the preview opens one.
    fn follow(&mut self, href: &str, cx: &mut Context<Self>) {
        let Some(document) = self.document.upgrade() else {
            return;
        };
        let document = document.read(cx);
        let origin = super::view::Origin {
            resource: document.resource.clone(),
            host: document.host.clone(),
            server: document.server.clone(),
            session_id: self.session_id.clone(),
        };
        super::view::follow(&origin, href, cx);
    }

    /// The view's edits, into the buffer: the span the view changed since it
    /// last pushed, as the buffer holds the view's text from before it. A
    /// composition typed and cancelled is no edit. A CRLF buffer differs from
    /// the view at every line break, so its first edit writes the view's text
    /// whole and autosave restores the CRLFs; so does a buffer that changed
    /// since the view took it.
    fn push(&mut self, cx: &mut Context<Self>) {
        let Some(change) = self.view.update(cx, |view, _| view.take_edited()) else {
            return;
        };
        let Some(document) = self.document.upgrade() else {
            return;
        };
        let Some(buffer) = document.read(cx).text() else {
            return;
        };
        let text = self.view.read(cx).text();
        let whole = self.crlf || document.read(cx).revision() != self.synced;
        let (range, new) = if whole {
            let buffer = buffer.to_string();
            if normalized(&buffer) == text {
                return;
            }
            let (start, old_end, new_end) = minimal_change(&buffer, text);
            (start..old_end, text[start..new_end].to_owned())
        } else {
            let new = &text[change.start..change.new_end];
            if buffer.slice(change.start..change.old_end) == new {
                return;
            }
            (change.start..change.old_end, new.to_owned())
        };
        let revision = document.read(cx).revision();
        document.update(cx, |document, cx| document.replace(range, &new, cx));
        self.synced = document.read(cx).revision();
        if self.synced == revision {
            // Refused (read-only since the view last drew): the view shows
            // the buffer again rather than text that will never be saved.
            let buffer = normalized(&buffer.to_string());
            self.view.update(cx, |view, cx| view.set_text(&buffer, cx));
        } else {
            self.crlf = false;
        }
    }
}

/// The view as the tab's find bar drives it.
struct Find(Entity<LiveView>);

impl LiveFind for Find {
    fn text(&self, cx: &App) -> String {
        self.0.read(cx).text().to_owned()
    }

    fn revision(&self, cx: &App) -> u64 {
        self.0.read(cx).revision()
    }

    fn selection(&self, cx: &App) -> Range<usize> {
        self.0.read(cx).selection().range()
    }

    fn select(&self, range: Range<usize>, cx: &mut App) {
        self.0.update(cx, |view, cx| view.select_match(range, cx));
    }

    fn replace(&self, range: Range<usize>, with: &str, cx: &mut App) {
        self.0.update(cx, |view, cx| view.replace(range, with, cx));
    }

    fn replace_all(&self, text: &str, cx: &mut App) {
        self.0.update(cx, |view, cx| view.replace_all(text, cx));
    }

    fn highlight(&self, matcher: Option<regex::Regex>, cx: &mut App) {
        self.0.update(cx, |view, cx| view.set_find(matcher, cx));
    }

    fn set_top_inset(&self, inset: gpui_kit::Pixels, cx: &mut App) {
        self.0.update(cx, |view, cx| view.set_top_inset(inset, cx));
    }

    fn observe(&self, changed: Box<dyn Fn(&mut App)>, cx: &mut App) -> Subscription {
        cx.observe(&self.0, move |_, cx| changed(cx))
    }
}

impl Render for Surface {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let read_only = !self
            .document
            .upgrade()
            .is_some_and(|document| document.read(cx).can_write(cx));
        let style = style(cx);
        self.view.update(cx, |view, cx| {
            view.set_read_only(read_only, cx);
            view.set_style(style, cx);
        });
        // Cached: the rest of the window redrawing (a terminal's output, a
        // blink) does not lay the document out again.
        AnyView::from(self.view.clone()).cached(StyleRefinement::default().size_full())
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
