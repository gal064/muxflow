//! How a chat is drawn: one column of the conversation over the composer.
//! The measures are the design's (`docs/design/chat-mock.html`), in CSS
//! pixels at 100% UI scale.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
    sync::Arc,
};

use desktop_core::connection::chat::{
    ChatConnection, ChatItem, ChatItemKind, ChatTool, ChatToolKind, ChatToolStatus, ChatTurnState,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::{
    AnyElement, App, Bounds, ClickEvent, ClipboardItem, Context, Div, ExternalPaths, FontWeight,
    HighlightStyle, Hsla, ImageCacheError, ImageSource, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Pixels, Render, Role, SharedString, StatefulInteractiveElement,
    StyleRefinement, Styled, WeakEntity, Window,
    base::{TextView, TextViewStyle, text::CodeBlock},
    canvas,
    component::{
        Icon, h_flex, menu::ContextMenuExt, message_scroller::MessageScroller,
        scroll::ScrollableElement, tooltip::Tooltip, v_flex,
    },
    div,
    prelude::FluentBuilder,
    px, relative, rems,
};

use crate::{
    context_menu::{self, Entry, Item},
    fonts,
    markdown::is_click,
    terminal::integration::{agents::note_activity, transfers::InternalPathDrag},
    theme::{self, Palette, metrics::ui},
    ui::{
        dialog::{self, Action},
        motion::WorkingIcon,
    },
};

use super::{
    DETAILS_ROOM, DetailsContext, cards, details_card,
    icon::{IconName, icon},
    open,
    pane::{ChatPane, Row},
    timeline::{self, Entry as Laid},
};

/// `.tl { width: min(736px, 100%) }`: 46rem, as T3 Code's chat.
const COLUMN: f32 = 736.;
/// The least space between the column and the pane's edge.
const GUTTER: f32 = 16.;
/// `.chat.wide`: what the details card takes on the right, and the least
/// margin left of the column beside it.
const CARD_ROOM: f32 = 252.;
const CARD_MARGIN: f32 = 24.;
/// `.dcard { top: 14px; right: 14px; width: 238px }`.
const CARD_INSET: f32 = 14.;
const CARD_WIDTH: f32 = 238.;
/// The Details button's height over a narrow chat: 13px text at the Kit
/// button's 1.25 line height, 3px above and below, and its border.
const DETAILS_TOGGLE: f32 = 25.;
/// `.tl { gap: 14px }`.
const ROW_GAP: f32 = 14.;
/// The tallest a tool's output is shown before it scrolls.
const OUTPUT_HEIGHT: f32 = 260.;
/// How the host's notice of a compaction starts, whichever agent it was.
const COMPACTED: &str = "Context compacted";

/// The space left and right of the column in a pane `width` wide, in pixels
/// at `rem`. With the details card on show and room for both, the column
/// moves left: `max(24px, (100% - 252px - 736px) / 2)`.
pub(super) fn column(width: Pixels, card: bool, rem: Pixels) -> (Pixels, Pixels) {
    let scaled = |css: f32| ui(css).to_pixels(rem);
    if card && width >= scaled(DETAILS_ROOM) {
        let left = ((width - scaled(CARD_ROOM) - scaled(COLUMN)) / 2.).max(scaled(CARD_MARGIN));
        return (left, (width - left - scaled(COLUMN)).max(px(0.)));
    }
    let side = ((width - scaled(COLUMN)) / 2.).max(scaled(GUTTER));
    (side, side)
}

/// A code block's top padding: room for its corner over the first line.
const CODE_TOP: f32 = 32.;

/// The id of the Copy of the code block `code` in the message `item`. Two
/// blocks of one message with the same code share it, and copy the same.
pub(super) fn code_copy_id(item: &str, code: &str) -> String {
    let mut hasher = DefaultHasher::new();
    code.hash(&mut hasher);
    format!("chat-code-copy-{item}-{:016x}", hasher.finish())
}

/// A code block's corner: its language, and Copy, which shows while the
/// pointer or the keyboard is on the reply, as the reply's own buttons do.
fn code_corner(
    block: &CodeBlock,
    item: &str,
    copied: Option<&str>,
    group: &SharedString,
    p: &Palette,
    pane: WeakEntity<ChatPane>,
) -> AnyElement {
    let code = block.code();
    let key = code_copy_id(item, &code);
    let done = copied == Some(key.as_str());
    let (name, glyph, ink) = if done {
        ("Copied", IconName::Check, p.ok.into())
    } else {
        ("Copy code", IconName::Copy, p.chrome_faint.into())
    };
    let language = block.lang().filter(|lang| !lang.is_empty()).map(|lang| {
        div()
            .font_family(fonts::SANS)
            .text_size(ui(12.))
            .text_color(p.chrome_dim)
            .child(lang)
    });
    h_flex()
        .items_center()
        .gap(ui(6.))
        .children(language)
        .child(message_button(
            key.clone(),
            name,
            glyph,
            ink,
            (!done).then(|| group.clone()),
            p,
            move |_, _, cx| {
                pane.update(cx, |pane, cx| pane.copy_code(key.clone(), &code, cx))
                    .ok();
            },
        ))
        .into_any_element()
}

/// The agent's Markdown, in the chat's own type.
fn markdown_style(p: &Palette, dark: bool) -> TextViewStyle {
    let rounded = StyleRefinement::default().rounded(px(7.));
    let strong = p.chrome_ink_strong;
    TextViewStyle::default()
        .with_foreground(p.chrome_ink.into())
        .with_muted_foreground(p.chrome_dim.into())
        .with_link(p.link_ink.into())
        .with_selection(p.accent_wash.into())
        .with_code_background(p.chrome_raised.into())
        .with_border(p.chrome_border.into())
        // `.a p + p { margin-top: 8px }`.
        .with_paragraph_gap(rems(0.5))
        .with_heading(move |level| {
            let size = match level {
                1 => 1.35,
                2 => 1.2,
                3 => 1.08,
                _ => 1.,
            };
            StyleRefinement::default()
                .text_size(rems(size * 14.5 / 16.))
                .text_color(strong)
                .font_weight(FontWeight::SEMIBOLD)
        })
        // The top padding clears the block's corner, its language and Copy,
        // which sit 8px in and are 24px tall.
        .with_code_block(
            rounded
                .clone()
                .border_1()
                .border_color(p.chrome_hairline)
                .pt(ui(CODE_TOP)),
        )
        .with_table(rounded.bg(p.chrome_bg))
        .with_table_head(
            StyleRefinement::default()
                .bg(p.chrome_raised)
                .text_color(strong)
                .font_weight(FontWeight::SEMIBOLD),
        )
        .with_inline_code(HighlightStyle {
            background_color: Some(p.chrome_raised.into()),
            ..Default::default()
        })
        .with_dark(dark)
}

/// `.u`: one of the user's messages, its files' chips above its text.
fn bubble(text: SharedString, chips: Option<AnyElement>, palette: &Palette) -> Div {
    div()
        .max_w(relative(0.82))
        .min_w_0()
        .bg(palette.chrome_raised)
        .border_1()
        .border_color(palette.chrome_hairline)
        .rounded_tl(ui(12.))
        .rounded_tr(ui(12.))
        .rounded_bl(ui(12.))
        .rounded_br(ui(3.))
        .px(ui(12.))
        .py(ui(8.))
        .text_color(palette.chrome_ink_strong)
        .children(chips)
        .when(!text.is_empty(), |bubble| bubble.child(text))
}

/// A right click on `element` offers to copy each of `texts` under its label.
/// Only the agent's own prose can be selected; the rest is copied whole.
pub(super) fn copyable<E>(element: E, texts: Vec<(&'static str, SharedString)>) -> AnyElement
where
    E: ContextMenuExt + IntoElement + 'static,
{
    let entries: Rc<Vec<Entry>> = Rc::new(
        texts
            .into_iter()
            .map(|(label, text)| {
                Entry::from(Item::new(label, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                }))
            })
            .collect(),
    );
    element
        .context_menu(move |menu, window, cx| context_menu::fill(menu, &entries, window, cx))
        .into_any_element()
}

/// `.mb`: one of a message's icon buttons, faint until pointed at. A hidden
/// one keeps its room, so nothing moves when the row shows on hover or focus.
fn message_button(
    id: String,
    name: &'static str,
    glyph: IconName,
    ink: Hsla,
    // The message's hover group, while the button shows only on hover.
    hidden_in: Option<SharedString>,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let (hover, wash) = (p.chrome_hover, p.accent_wash);
    // Faint turns strong under the pointer; a button in a state keeps its colour.
    let pointed = if ink == Hsla::from(p.chrome_faint) {
        p.chrome_ink_strong.into()
    } else {
        ink
    };
    div()
        .id(SharedString::from(id))
        .test_support()
        .role(Role::Button)
        .aria_label(name)
        .flex_none()
        .size(ui(24.))
        .rounded(ui(6.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .tab_index(0)
        .text_color(ink)
        .hover(move |style| style.bg(hover).text_color(pointed))
        .focus_visible(move |style| style.opacity(1.).bg(wash).text_color(pointed))
        .when_some(hidden_in, |button, group| {
            button
                .opacity(0.)
                .group_hover(group, |style| style.opacity(1.))
        })
        .tooltip(move |window, cx| Tooltip::new(name).build(window, cx))
        // Drawn in the button's colour, which hover changes.
        .child(Icon::new(glyph).size(ui(14.)))
        .on_click(on_click)
        .into_any_element()
}

/// `.mrow`: a message's buttons, 24px tall whether shown or not.
fn message_buttons(buttons: Vec<AnyElement>) -> Div {
    h_flex().h(ui(24.)).gap(ui(2.)).children(buttons)
}

/// `+120 −14`: what edits added and removed, in the text inks of green and
/// red (S8, C1): the fills are too light or too dark to read this small.
fn line_counts(added: u32, removed: u32, palette: &Palette) -> Div {
    h_flex()
        .flex_none()
        .gap(ui(5.))
        .child(div().text_color(palette.ok_ink).child(format!("+{added}")))
        .child(
            div()
                .text_color(palette.danger_ink)
                // A minus sign, as wide as the plus.
                .child(format!("\u{2212}{removed}")),
        )
}

/// A tool row's leading icon, by its kind.
fn tool_icon(tool: &ChatTool) -> IconName {
    match ChatToolKind::try_from(tool.kind).unwrap_or_default() {
        ChatToolKind::Command => IconName::SquareTerminal,
        ChatToolKind::Read => IconName::FileText,
        ChatToolKind::Edit => IconName::FilePenLine,
        ChatToolKind::Search => IconName::Search,
        ChatToolKind::Web => IconName::Globe,
        ChatToolKind::Subagent => IconName::Bot,
        ChatToolKind::Mcp | ChatToolKind::Other | ChatToolKind::Unspecified => IconName::Wrench,
    }
}

/// The row's verb when the provider gave none.
fn verb(tool: &ChatTool) -> SharedString {
    if !tool.title.is_empty() {
        return tool.title.clone().into();
    }
    match ChatToolKind::try_from(tool.kind).unwrap_or_default() {
        ChatToolKind::Command => "run",
        ChatToolKind::Read => "read",
        ChatToolKind::Edit => "edit",
        ChatToolKind::Search => "search",
        ChatToolKind::Web => "web",
        ChatToolKind::Mcp => "mcp",
        ChatToolKind::Subagent => "agent",
        ChatToolKind::Other | ChatToolKind::Unspecified => "tool",
    }
    .into()
}

/// A finished subagent's row as it reads: "Explore: Find where uploads are
/// staged · 12 tools · 61k tokens".
fn subagent_title(tool: &ChatTool) -> SharedString {
    let (kind, asked) = timeline::subagent_name(tool);
    let figures = timeline::figures(tool);
    if figures.is_empty() {
        format!("{kind}: {asked}").into()
    } else {
        format!("{kind}: {asked} · {figures}").into()
    }
}

/// `.tool .r`: the row's outcome, or its line counts for an edit that made any.
fn outcome(tool: &ChatTool, palette: &Palette) -> AnyElement {
    let status = ChatToolStatus::try_from(tool.status).unwrap_or_default();
    let edit = tool.kind == i32::from(ChatToolKind::Edit);
    if edit && status != ChatToolStatus::Failed && (tool.added > 0 || tool.removed > 0) {
        return line_counts(tool.added, tool.removed, palette).into_any_element();
    }
    if status == ChatToolStatus::Running && tool.result_summary.is_empty() {
        // The still working mark: what runs is said by the working line.
        return WorkingIcon::new(10., palette.state_working).into_any_element();
    }
    // The marks keep the state colours; words take their text inks (S8, C1).
    let (fallback, color) = match status {
        ChatToolStatus::Running => ("running", palette.working_ink),
        ChatToolStatus::Failed => ("failed", palette.danger_ink),
        ChatToolStatus::Ok | ChatToolStatus::Unspecified => ("done", palette.ok_ink),
    };
    let text: SharedString = if tool.result_summary.is_empty() {
        fallback.into()
    } else {
        tool.result_summary.clone().into()
    };
    div().text_color(color).child(text).into_any_element()
}

impl ChatPane {
    pub(super) fn render_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        match self.row(index) {
            Some(Row::Header) => self.header_row(&palette, cx),
            Some(Row::Entry(entry)) => match self.entries.get(entry).copied() {
                Some(Laid::Item { index, reply_end }) => {
                    self.item_row(index, reply_end, &palette, cx)
                }
                Some(group @ Laid::Group { .. }) => self.group_row(group, &palette, cx),
                None => div().into_any_element(),
            },
            Some(Row::Working) => self.working_row(&palette, cx),
            Some(Row::Sending(sending)) => {
                let sending = &self.sending[sending];
                let text = sending.text.clone();
                let sent: Vec<_> = sending
                    .attachments
                    .iter()
                    .filter_map(super::attach::Attachment::wire)
                    .collect();
                let chips = self.message_chips(&sending.id, &sent, &palette);
                // Dimmed until the host has it.
                h_flex()
                    .w_full()
                    .justify_end()
                    .child(
                        bubble(text.clone(), chips, &palette)
                            .opacity(0.6)
                            .id(SharedString::from(format!("chat-sending-{}", sending.id)))
                            .test_support()
                            .aria_label(text),
                    )
                    .into_any_element()
            }
            Some(Row::Request) => cards::request(self, &palette, window, cx),
            None => div().into_any_element(),
        }
    }

    /// What is above the oldest item held: more to load, or that there was
    /// more and it is gone.
    fn header_row(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        // These notes are read, not decoration: the dim ink (S8, C1).
        let note = |text: &'static str| {
            div()
                .w_full()
                .text_center()
                .text_size(ui(12.5))
                .text_color(palette.chrome_dim)
                .child(text)
        };
        if !self.chat.is_held() {
            return div().into_any_element();
        }
        if self.chat.older_cursor.is_empty() {
            return if self.chat.state.history_complete {
                div().into_any_element()
            } else {
                note("Earlier messages are not available").into_any_element()
            };
        }
        if self.loading_older {
            return note("Loading earlier messages…").into_any_element();
        }
        if !self.older_failed && self.is_live() {
            // The list is mutably borrowed while rendering this row.
            // A short page can reveal the header without a scroll.
            let this = cx.entity().downgrade();
            cx.defer(move |cx| {
                this.update(cx, |this, cx| {
                    if !this.list.read(cx).is_following_tail() {
                        this.load_older(cx);
                    }
                })
                .ok();
            });
        }
        let wash = palette.accent_wash;
        h_flex()
            .w_full()
            .justify_center()
            .child(
                div()
                    .id("chat-load-older")
                    .test_support()
                    .role(Role::Button)
                    .aria_label("Load earlier messages")
                    .cursor_pointer()
                    .tab_index(0)
                    .px(ui(6.))
                    .rounded(ui(4.))
                    .focus_visible(move |style| style.bg(wash))
                    .text_size(ui(12.5))
                    .text_color(palette.link_ink)
                    .child("Load earlier messages")
                    .on_click(cx.listener(|this, _, _, cx| this.load_older(cx))),
            )
            .into_any_element()
    }

    fn item_row(
        &mut self,
        index: usize,
        reply_end: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(kind) = self.chat.items.get(index).map(|item| item.kind) else {
            return div().into_any_element();
        };
        match ChatItemKind::try_from(kind).unwrap_or_default() {
            ChatItemKind::User => self.user_row(index, palette, cx),
            ChatItemKind::Assistant => self.assistant_row(index, reply_end, palette, cx),
            ChatItemKind::Tool => self.tool_row(index, palette, cx),
            ChatItemKind::Reasoning => self.thought_row(index, palette, cx),
            ChatItemKind::Notice | ChatItemKind::Unspecified => {
                let text: SharedString = self.chat.items[index].text.clone().into();
                // A notice carries no kind: a compaction's is known by what
                // the host words it as, and has its mark (S9).
                let compacted = text.starts_with(COMPACTED);
                h_flex()
                    .w_full()
                    .justify_center()
                    .gap(ui(6.))
                    .text_size(ui(12.5))
                    .text_color(palette.chrome_dim)
                    .when(compacted, |notice| {
                        notice.child(icon(IconName::Shrink, 12., palette.chrome_faint))
                    })
                    .child(div().min_w_0().text_center().child(text))
                    .into_any_element()
            }
        }
    }

    /// A message's Copy: a check for a second once it has copied.
    fn copy_button(
        &self,
        index: usize,
        shown: bool,
        group: &SharedString,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = &self.chat.items[index].id;
        let copied = self.copied_key() == Some(id.as_str());
        let (name, glyph, ink) = if copied {
            ("Copied", IconName::Check, palette.ok.into())
        } else {
            ("Copy", IconName::Copy, palette.chrome_faint.into())
        };
        message_button(
            format!("chat-copy-{id}"),
            name,
            glyph,
            ink,
            (!shown && !copied).then(|| group.clone()),
            palette,
            cx.listener(move |this, _, _, cx| this.copy_message(index, cx)),
        )
    }

    /// `.msg.me`: the bubble, and under it at the right Copy and Edit, shown
    /// while the pointer or the keyboard is on the message, and while it is
    /// the one being edited.
    fn user_row(&self, index: usize, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let item: &ChatItem = &self.chat.items[index];
        let id = item.id.clone();
        let text: SharedString = item.text.clone().into();
        let chips = self.message_chips(&id, &item.attachments, palette);
        let editing = self.editing.as_deref() == Some(id.as_str());
        let group = SharedString::from(format!("chat-user-{id}"));
        let name = SharedString::from(format!("chat-item-{id}"));
        let queued = item.queued;
        let mut buttons = vec![self.copy_button(index, editing, &group, palette, cx)];
        if self.editable(item) {
            let ink = if editing {
                palette.accent
            } else {
                palette.chrome_faint
            };
            buttons.push(message_button(
                format!("chat-edit-{id}"),
                "Edit and resend",
                IconName::Pencil,
                ink.into(),
                (!editing).then(|| group.clone()),
                palette,
                cx.listener(move |this, _, window, cx| this.edit(&id, window, cx)),
            ));
        }
        v_flex()
            .group(group)
            .w_full()
            .items_end()
            .gap(ui(3.))
            .child(copyable(
                bubble(text.clone(), chips, palette)
                    .when(editing, |bubble| bubble.border_color(palette.accent))
                    .id(name)
                    .test_support()
                    .aria_label(text.clone()),
                vec![("Copy message", text)],
            ))
            .child(
                h_flex()
                    .gap(ui(6.))
                    // Sent while a step runs: the agent reads it when the step
                    // ends, and until then the message says so.
                    .when(queued, |row| {
                        row.child(
                            div()
                                .id(SharedString::from(format!("chat-queued-{}", item.id)))
                                .test_support()
                                .aria_label("Queued until the current step ends")
                                .text_size(ui(12.))
                                .text_color(palette.chrome_faint)
                                .child("Queued · read after the current step"),
                        )
                    })
                    .child(message_buttons(buttons)),
            )
            .into_any_element()
    }

    /// The agent's text. The last text of a finished reply has the reply's
    /// buttons under it, at the left: Copy, and Fork from here.
    fn assistant_row(
        &mut self,
        index: usize,
        reply_end: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let text = self.text_state(index, cx);
        let id = self.chat.items[index].id.clone();
        let dark = cx.global::<theme::Appearance>().is_dark;
        let pane_id = self.pane_id.clone();
        let pressed = self.pressed.clone();
        let group = SharedString::from(format!("chat-reply-{id}"));
        let corner = {
            let (id, group, palette) = (id.clone(), group.clone(), *palette);
            let copied = self.copied_key().map(str::to_owned);
            let pane = cx.entity().downgrade();
            move |block: &CodeBlock, _: &mut Window, _: &mut App| {
                code_corner(
                    block,
                    &id,
                    copied.as_deref(),
                    &group,
                    &palette,
                    pane.clone(),
                )
            }
        };
        let buttons = reply_end.then(|| {
            let mut buttons = vec![self.copy_button(index, false, &group, palette, cx)];
            if self.capabilities().fork && timeline::ends_turn(&self.chat.items, index) {
                let id = id.clone();
                // On its way: stays on, in the accent colour, and still, until
                // the host answers.
                let forking = self.forking(&id);
                let ink = if forking {
                    palette.accent
                } else {
                    palette.chrome_faint
                };
                buttons.push(message_button(
                    format!("chat-fork-{id}"),
                    "Fork from here",
                    IconName::GitFork,
                    ink.into(),
                    (!forking).then(|| group.clone()),
                    palette,
                    cx.listener(move |this, _, _, cx| this.fork_reply(&id, cx)),
                ));
            }
            message_buttons(buttons)
        });
        v_flex()
            .id(SharedString::from(format!("chat-item-{id}")))
            .test_support()
            .group(group.clone())
            .w_full()
            .min_w_0()
            .gap(ui(3.))
            .child(
                TextView::new(&text)
                    .style(markdown_style(palette, dark))
                    .selectable(true)
                    .code_block_actions(corner)
                    // An agent's text never fetches anything: an image is
                    // shown as its alt text instead.
                    .image_source(|_| {
                        ImageSource::Custom(Arc::new(|_, _| {
                            Some(Err(ImageCacheError::Asset("image not allowed".into())))
                        }))
                    })
                    .on_link_click(
                        move |href: &SharedString, event: &ClickEvent, _window, cx| {
                            // A press is one click's at most: a release
                            // after a press the chat never saw opens nothing.
                            let pressed =
                                pressed.lock().expect("the press is never poisoned").take();
                            if is_click(event, pressed) {
                                open::link(&pane_id, href, cx);
                            }
                        },
                    ),
            )
            .children(buttons)
            .into_any_element()
    }

    /// `.tool`: one row for a tool call. An edit opens its file's diff; any
    /// other row with output opens to show it.
    fn tool_row(&self, index: usize, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let item = &self.chat.items[index];
        let tool = item.tool.clone().unwrap_or_default();
        let id = item.id.clone();
        let edit = tool.kind == i32::from(ChatToolKind::Edit) && !tool.path.is_empty();
        let delegated = !tool.child_pane_id.is_empty();
        let expandable = !edit
            && !delegated
            && (!tool.details_key.is_empty()
                || !tool.output_preview.is_empty()
                || tool.detail.len() > 256);
        let expanded = expandable && self.expanded.contains(&id);
        let verb = verb(&tool);
        let detail: SharedString = if tool.detail.is_empty() {
            tool.path.clone().into()
        } else {
            tool.detail.clone().into()
        };
        let subagent = tool.kind == i32::from(ChatToolKind::Subagent);
        let name = if subagent {
            subagent_title(&tool)
        } else {
            SharedString::from(format!("{verb} {detail}"))
        };
        let copy = |label, output| {
            let pane = cx.entity().downgrade();
            let id = id.clone();
            let key = tool.details_key.clone();
            Entry::from(Item::new(label, move |_, cx| {
                pane.update(cx, |this, cx| {
                    this.fetch_tool(id.clone(), key.clone(), Some(output), cx)
                })
                .ok();
            }))
        };
        let mut copies = vec![copy("Copy", false)];
        if tool.has_output || !tool.output_preview.is_empty() {
            copies.push(copy("Copy output", true));
        }
        let copies = Rc::new(copies);
        let menu =
            move |menu,
                  window: &mut Window,
                  cx: &mut Context<gpui_kit::component::menu::PopupMenu>| {
                context_menu::fill(menu, &copies, window, cx)
            };
        if expanded
            && (tool.has_output || tool.detail_truncated)
            && self.is_live()
            && !self.updating
        {
            let pane = cx.entity().downgrade();
            let id = id.clone();
            let key = tool.details_key.clone();
            cx.defer(move |cx| {
                pane.update(cx, |this, cx| this.fetch_tool(id, key, None, cx))
                    .ok();
            });
        }
        // A subagent's row says who it was and what it was asked, in prose,
        // with its figures quieter after it (S9), in the dim ink (S8, C1).
        let what = if subagent {
            let (kind, asked) = timeline::subagent_name(&tool);
            let figures = timeline::figures(&tool);
            h_flex()
                .flex_1()
                .min_w_0()
                .text_size(ui(13.))
                .text_color(palette.chrome_ink)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(SharedString::from(format!("{kind}: {asked}"))),
                )
                .when(!figures.is_empty(), |what| {
                    what.child(
                        div()
                            .flex_none()
                            .text_color(palette.chrome_dim)
                            .child(SharedString::from(format!(" · {figures}"))),
                    )
                })
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(fonts::MONO)
                .text_size(ui(13.))
                .text_color(palette.chrome_ink)
                .child(detail)
                .into_any_element()
        };
        let head = h_flex()
            .gap(ui(8.))
            .px(ui(9.))
            .py(ui(5.))
            .text_size(ui(13.5))
            .text_color(palette.chrome_dim)
            .child(icon(tool_icon(&tool), 14., palette.chrome_faint))
            .when(!subagent, |head| {
                head.child(
                    div()
                        .flex_none()
                        .font_family(fonts::MONO)
                        .text_size(ui(12.))
                        .text_color(palette.chrome_dim)
                        .child(verb),
                )
            })
            .child(what)
            .child(
                div()
                    .flex_none()
                    .text_size(ui(12.))
                    .child(outcome(&tool, palette)),
            );
        let row = v_flex()
            .id(SharedString::from(format!("chat-tool-{id}")))
            .test_support()
            .when(subagent, |row| row.aria_label(name.clone()))
            .w_full()
            .min_w_0()
            .border_1()
            .border_color(palette.chrome_hairline)
            .rounded(ui(7.))
            .bg(palette.chrome_bg)
            .overflow_hidden();
        if !edit && !expandable && !delegated {
            return row.child(head).context_menu(menu).into_any_element();
        }
        let (hover, wash) = (palette.chrome_hover, palette.accent_wash);
        let head = div()
            .id(SharedString::from(format!("chat-tool-open-{id}")))
            .test_support()
            .role(Role::Button)
            .aria_label(name)
            .when(expandable, |head| head.aria_expanded(expanded))
            .cursor_pointer()
            .tab_index(0)
            .hover(move |style| style.bg(hover))
            .focus_visible(move |style| style.bg(wash))
            .child(head)
            .on_click(cx.listener(move |this, _, _, cx| {
                if edit {
                    let path = tool.path.clone();
                    this.open_edit(&path, cx);
                    return;
                }
                if delegated {
                    let pane = tool.child_pane_id.clone();
                    if let Err(reason) = crate::agents::open_pane(&this.profile_id, &pane, cx) {
                        this.refused(&reason, cx);
                    }
                    return;
                }
                if !this.expanded.remove(&id) {
                    this.expanded.insert(id.clone());
                }
                this.remeasure_item(index, cx);
            }));
        let item = &self.chat.items[index];
        let output = expanded.then(|| {
            let tool = item.tool.as_ref();
            let text: SharedString = tool
                .map(|tool| {
                    if tool.has_output || tool.detail_truncated {
                        "Loading details…".to_owned()
                    } else if tool.detail.len() > 256 {
                        format!("{}\n{}", tool.detail, tool.output_preview)
                    } else {
                        tool.output_preview.clone()
                    }
                })
                .unwrap_or_default()
                .into();
            let truncated = tool.is_some_and(|tool| tool.output_truncated);
            v_flex()
                .border_t_1()
                .border_color(palette.chrome_hairline)
                .bg(palette.chrome_raised)
                .child(
                    div()
                        .id(SharedString::from(format!("chat-tool-output-{}", item.id)))
                        .test_support()
                        .child(
                            // The Kit's scroll area, not a plain overflow: the
                            // wheel over it is its own, and the conversation
                            // under it stays where it is.
                            div()
                                .max_h(ui(OUTPUT_HEIGHT))
                                .px(ui(10.))
                                .py(ui(6.))
                                .font_family(fonts::MONO)
                                .text_size(ui(12.5))
                                .line_height(relative(1.55))
                                .text_color(palette.chrome_ink)
                                .child(text)
                                .overflow_y_scrollbar()
                                .id(SharedString::from(format!("chat-tool-scroll-{}", item.id))),
                        ),
                )
                .when(truncated, |output| {
                    output.child(
                        div()
                            .px(ui(10.))
                            .pb(ui(6.))
                            .text_size(ui(12.))
                            .text_color(palette.chrome_dim)
                            .child("The rest of the output is not shown."),
                    )
                })
        });
        row.child(head)
            .children(output)
            .context_menu(menu)
            .into_any_element()
    }

    /// A finished thought: one row, "Thought for 8s" when this pane watched
    /// it stream, that opens to its text in the box tool output uses.
    fn thought_row(&self, index: usize, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let item = &self.chat.items[index];
        let id = item.id.clone();
        let text: SharedString = item.text.clone().into();
        let open = self.expanded.contains(&id);
        let label: SharedString = match self.thought_took(&id) {
            Some(took) => format!(
                "Thought for {}",
                timeline::elapsed(took.max(std::time::Duration::from_secs(1)))
            )
            .into(),
            None => "Thought".into(),
        };
        let (hover, wash) = (palette.chrome_hover, palette.accent_wash);
        let chevron = if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let head = h_flex()
            .id(SharedString::from(format!("chat-thought-open-{id}")))
            .test_support()
            .role(Role::Button)
            .aria_label(label.clone())
            .aria_expanded(open)
            .cursor_pointer()
            .tab_index(0)
            .hover(move |style| style.bg(hover))
            .focus_visible(move |style| style.bg(wash))
            .gap(ui(8.))
            .px(ui(9.))
            .py(ui(5.))
            .text_size(ui(13.5))
            .child(icon(IconName::Brain, 14., palette.chrome_faint))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(palette.chrome_ink)
                    .child(label),
            )
            .child(icon(chevron, 12., palette.chrome_faint))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.expanded.remove(&id) {
                    this.expanded.insert(id.clone());
                }
                this.remeasure_item(index, cx);
            }));
        let body = open.then(|| {
            div()
                .id(SharedString::from(format!("chat-thought-text-{}", item.id)))
                .test_support()
                .border_t_1()
                .border_color(palette.chrome_hairline)
                .bg(palette.chrome_raised)
                .px(ui(10.))
                .py(ui(6.))
                .text_size(ui(13.5))
                .line_height(relative(1.5))
                .text_color(palette.chrome_dim)
                .child(text.clone())
        });
        copyable(
            v_flex()
                .id(SharedString::from(format!("chat-thought-{}", item.id)))
                .test_support()
                .w_full()
                .min_w_0()
                .border_1()
                .border_color(palette.chrome_hairline)
                .rounded(ui(7.))
                .bg(palette.chrome_bg)
                .overflow_hidden()
                .child(head)
                .children(body),
            vec![("Copy", text)],
        )
    }

    /// A run of steps as one line, its rows under it while it is open. The
    /// run a working turn adds to reads "N steps so far" and says nothing of
    /// its kinds: the working line under it says what runs.
    fn group_row(&self, group: Laid, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Laid::Group {
            first,
            end,
            steps,
            live,
        } = group
        else {
            return div().into_any_element();
        };
        let turn = self.turn();
        let items = &self.chat.items;
        let key = items[first].id.clone();
        let open = self.open_groups.contains(&key);
        let drawn: Vec<usize> = (first..end)
            .filter(|index| timeline::is_drawn(&items[*index], turn))
            .collect();
        let summary = timeline::summary(drawn.iter().map(|index| &items[*index]), |item| {
            self.thought_took(&item.id)
        });
        let title = timeline::steps_label(steps, live);
        let failed = (summary.failed > 0).then(|| format!("{} failed", summary.failed));
        let counts = if live { String::new() } else { summary.counts };
        let name: SharedString = [Some(title.clone()), failed.clone(), Some(counts.clone())]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
            .into();
        // Closed, the edited files stay in sight, each opening its diff.
        let chips = (!open).then(|| {
            let (names, rest) = timeline::chips(&summary.files);
            let chip = |id: String, label: String| {
                let (accent, ring) = (palette.accent, palette.accent);
                div()
                    .id(SharedString::from(id))
                    .test_support()
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .flex_none()
                    .cursor_pointer()
                    .tab_index(0)
                    .font_family(fonts::MONO)
                    .text_size(ui(12.))
                    .line_height(relative(1.6))
                    .text_color(palette.chrome_ink)
                    .border_1()
                    .border_color(palette.chrome_hairline)
                    .bg(palette.chrome_raised)
                    .rounded(ui(4.))
                    .px(ui(5.))
                    .hover(move |style| style.border_color(accent).text_color(accent))
                    .focus_visible(move |style| style.border_color(ring))
                    .child(label)
            };
            let mut chips: Vec<AnyElement> = names
                .iter()
                .zip(&summary.files)
                .enumerate()
                .map(|(at, (label, path))| {
                    let path = path.clone();
                    let tip = SharedString::from(path.clone());
                    chip(format!("chat-group-file-{key}-{at}"), (*label).to_owned())
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            // The file's diff, not the group's line under it.
                            cx.stop_propagation();
                            this.open_edit(&path, cx);
                        }))
                        .into_any_element()
                })
                .collect();
            if let Some(rest) = rest {
                let key = key.clone();
                chips.push(
                    chip(format!("chat-group-more-{key}"), format!("+{rest}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_group(&key, cx);
                        }))
                        .into_any_element(),
                );
            }
            chips
        });
        let lines = (summary.added > 0 || summary.removed > 0).then(|| {
            line_counts(summary.added, summary.removed, palette)
                .text_size(ui(12.))
                .into_any_element()
        });
        let (hover, wash) = (palette.chrome_hover, palette.accent_wash);
        let chevron = if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let toggle = key.clone();
        let head = h_flex()
            .id(SharedString::from(format!("chat-group-{key}")))
            .test_support()
            .role(Role::Button)
            .aria_label(name)
            .aria_expanded(open)
            .cursor_pointer()
            .tab_index(0)
            .gap(ui(8.))
            .px(ui(6.))
            .mx(ui(-6.))
            .py(ui(3.))
            .rounded(ui(6.))
            .min_w_0()
            .text_size(ui(13.5))
            .text_color(palette.chrome_dim)
            .hover(move |style| style.bg(hover))
            .focus_visible(move |style| style.bg(wash))
            .child(icon(chevron, 14., palette.chrome_faint))
            .child(
                div()
                    .flex_none()
                    .text_color(palette.chrome_ink)
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .children(failed.map(|failed| {
                div()
                    .flex_none()
                    .text_color(palette.danger_ink)
                    .font_weight(FontWeight::MEDIUM)
                    .child(failed)
            }))
            // Cut first when the line is short of room; the chips and counts stay.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(palette.chrome_dim)
                    .child(counts),
            )
            .children(chips.into_iter().flatten())
            .children(lines)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(&toggle, cx)));
        let body = open.then(|| {
            v_flex()
                .gap(ui(6.))
                .pl(ui(22.))
                .children(drawn.iter().map(|index| {
                    if items[*index].tool.is_some() {
                        self.tool_row(*index, palette, cx)
                    } else {
                        self.thought_row(*index, palette, cx)
                    }
                }))
        });
        v_flex()
            .w_full()
            .min_w_0()
            .gap(ui(6.))
            .child(head)
            .children(body)
            .into_any_element()
    }

    /// `.stl`: the one line that says the turn works, under the conversation.
    /// Its mark holds still; only the seconds change, once a second. Stop,
    /// once pressed, says so here until the turn ends.
    fn working_row(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let said = |label: &str| timeline::Doing {
            label: label.into(),
            preview: None,
        };
        let doing = if self.stopping.is_some() {
            said("Stopping…")
        } else if self.compacting() {
            // Whatever else the turn is doing.
            said("Compacting context…")
        } else {
            timeline::doing(&self.chat.items)
        };
        let label: SharedString = doing.label.into();
        let escape = (self.stoppable() && self.stopping.is_none()).then(|| {
            if self.escape_sends_now() {
                "Esc to send now"
            } else {
                "Esc to stop"
            }
        });
        let time = timeline::elapsed(self.elapsed(cx));
        v_flex()
            .id("chat-working")
            .test_support()
            .role(Role::Status)
            .aria_label(label.clone())
            .min_w_0()
            .gap(ui(2.))
            .child(
                h_flex()
                    .gap(ui(8.))
                    .px(ui(1.))
                    .min_w_0()
                    .text_size(ui(13.5))
                    .text_color(palette.chrome_dim)
                    .child(
                        // `.stl .mk`.
                        h_flex()
                            .flex_none()
                            .w(ui(14.))
                            .justify_center()
                            .child(WorkingIcon::new(10., palette.state_working)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(palette.chrome_ink)
                            .child(label),
                    )
                    // "Stopping…" alone, with no time (S7).
                    .when(self.stopping.is_none() && self.agent_working(), |line| {
                        line.child(
                            div()
                                .id("chat-working-time")
                                .test_support()
                                .aria_label(SharedString::from(time.clone()))
                                .flex_none()
                                .text_color(palette.chrome_faint)
                                .child(time),
                        )
                    })
                    .when_some(escape, |line, escape| {
                        line.child(
                            div()
                                .id("chat-working-escape")
                                .test_support()
                                .flex_none()
                                .text_color(palette.chrome_faint)
                                .aria_label(escape)
                                .child(format!("· {escape}")),
                        )
                    }),
            )
            // The seconds and "Esc to stop" are decoration and stay faint; the
            // thinking's sentence is read, so it is dim (S8, C1).
            .children(doing.preview.map(|preview| {
                // `.prev`: the latest sentence of the thinking, one quiet line.
                div()
                    .id("chat-working-preview")
                    .test_support()
                    .aria_label(SharedString::from(preview.clone()))
                    .pl(ui(23.))
                    .min_w_0()
                    .truncate()
                    .text_size(ui(13.))
                    .text_color(palette.chrome_dim)
                    .child(preview)
            }))
            .children(self.subagent_rows(palette))
            .into_any_element()
    }

    /// `.subs`: a row for each subagent that runs while the turn works,
    /// under the working line and outside any group (D16), in the order
    /// they started.
    fn subagent_rows(&self, palette: &Palette) -> Option<AnyElement> {
        if self.turn() != ChatTurnState::Working {
            return None;
        }
        let rows: Vec<AnyElement> = timeline::running_subagents(&self.chat.items)
            .filter_map(|item| {
                let tool = item.tool.as_ref()?;
                let (kind, asked) = timeline::subagent_name(tool);
                let line =
                    timeline::subagent_line(tool, Self::since_unix_millis(item.at_unix_millis));
                let name = SharedString::from(format!("{kind} {asked}"));
                Some(
                    h_flex()
                        .id(SharedString::from(format!("chat-subagent-{}", item.id)))
                        .test_support()
                        .role(Role::Status)
                        .aria_label(name)
                        .items_start()
                        .gap(ui(8.))
                        .min_w_0()
                        .text_size(ui(12.5))
                        .child(
                            // `.sub .mk`: the mark, on the first line.
                            h_flex()
                                .flex_none()
                                .w(ui(14.))
                                .h(ui(18.))
                                .justify_center()
                                .child(WorkingIcon::new(10., palette.state_working)),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(ui(1.))
                                .child(
                                    h_flex()
                                        .gap(ui(7.))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .flex_none()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.chrome_ink_strong)
                                                .child(SharedString::from(kind.to_owned())),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(palette.chrome_ink)
                                                .child(SharedString::from(asked.to_owned())),
                                        ),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "chat-subagent-line-{}",
                                            item.id
                                        )))
                                        .test_support()
                                        .aria_label(SharedString::from(line.clone()))
                                        .min_w_0()
                                        .truncate()
                                        .text_size(ui(12.))
                                        .text_color(palette.chrome_dim)
                                        .child(line),
                                ),
                        )
                        .into_any_element(),
                )
            })
            .collect();
        (!rows.is_empty()).then(|| {
            v_flex()
                .gap(ui(8.))
                .pl(ui(22.))
                .pt(ui(6.))
                .min_w_0()
                .children(rows)
                .into_any_element()
        })
    }

    fn retry_button(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        dialog::button(
            gpui_kit::component::button::Button::new("chat-open-retry")
                .label("Try again")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_error = None;
                    this.open(cx);
                    cx.notify();
                })),
            Action::Plain,
            false,
            palette,
        )
        .into_any_element()
    }

    /// `.top-note` over a conversation shown from what was held while the
    /// host sends it again: a chat come back to after its link dropped, or
    /// after a change to it was lost.
    fn updating(&self, left: Pixels, right: Pixels, palette: &Palette) -> Option<AnyElement> {
        (self.updating && self.chat.is_held()).then(|| {
            div()
                .id("chat-updating")
                .test_support()
                .role(Role::Status)
                .aria_label("Updating…")
                .flex_none()
                .pl(left)
                .pr(right)
                .pt(ui(8.))
                .text_center()
                .text_size(ui(12.5))
                .text_color(palette.chrome_dim)
                .child("Updating…")
                .into_any_element()
        })
    }

    /// Said under a conversation the host would not send again after a
    /// change to it was lost: what is shown may be behind what the host holds.
    fn stale(
        &self,
        left: Pixels,
        right: Pixels,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let error = self.open_error.clone().filter(|_| self.chat.is_held())?;
        let said: SharedString = format!("This conversation may be out of date. {error}").into();
        Some(
            h_flex()
                .flex_none()
                .pl(left)
                .pr(right)
                .pb(ui(8.))
                .gap(ui(10.))
                .child(
                    div()
                        .id("chat-open-error")
                        .test_support()
                        .role(Role::Alert)
                        .aria_label(said.clone())
                        .flex_1()
                        .min_w_0()
                        .text_size(ui(13.))
                        .text_color(palette.danger_ink)
                        .child(said),
                )
                .child(self.retry_button(palette, cx))
                .into_any_element(),
        )
    }

    /// What fills the pane before there is a conversation to show.
    fn opening(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let body =
            match self.open_error.clone() {
                Some(error) => v_flex()
                    .items_center()
                    .gap(ui(10.))
                    .child(
                        div()
                            .id("chat-open-error")
                            .test_support()
                            .role(Role::Alert)
                            .aria_label(error.clone())
                            .text_color(palette.chrome_ink)
                            .child(error),
                    )
                    .child(self.retry_button(palette, cx)),
                None => v_flex().child(div().text_color(palette.chrome_dim).child(
                    if self.is_live() {
                        "Opening the chat…"
                    } else {
                        "Waiting for the host to reconnect…"
                    },
                )),
            };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .px(ui(GUTTER))
            .child(body)
            .into_any_element()
    }

    pub(crate) fn failure(&self) -> Option<&str> {
        (self.connection() == ChatConnection::Failed).then(|| {
            if self.chat.state.failure.is_empty() {
                "The agent could not be started."
            } else {
                &self.chat.state.failure
            }
        })
    }

    /// Why the agent is not there to talk to, when it is not.
    pub(super) fn agent_status(&self) -> Option<SharedString> {
        if !self.chat.is_held() {
            return None;
        }
        match self.connection() {
            ChatConnection::Ended => Some("The agent has exited.".into()),
            _ => self.failure().map(|reason| reason.to_owned().into()),
        }
    }
}

impl Render for ChatPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(text) = self.restore.take() {
            // What was typed since stays, under the text that came back.
            let typed = self.composer.read(cx).value().to_string();
            let text = if typed.trim().is_empty() {
                text
            } else {
                format!("{text}\n{typed}")
            };
            self.set_composer(&text, window, cx);
        }
        if let Some(text) = self.withdraw.take()
            && self.composer.read(cx).value().trim() == text
        {
            self.set_composer("", window, cx);
            self.notice = None;
        }
        let palette = theme::palette(cx);
        let rem = window.rem_size();
        let width = self.width.get();
        let card = width.and_then(|width| {
            let context = DetailsContext {
                profile_id: self.profile_id.clone(),
                server_identity: self.server_identity.clone(),
                pane: self.tmux_pane().clone(),
                usage: self.chat.state.usage,
                width,
            };
            details_card(cx).and_then(|card| card(&context, window, cx))
        });
        let (left, right) = width.map_or((ui(GUTTER).to_pixels(rem), ui(GUTTER).to_pixels(rem)), {
            let card = card.is_some();
            move |width| column(width, card, rem)
        });
        // Over a narrow chat the card is a Details button at the top right:
        // the conversation starts under it, so no first row is hidden by it.
        // `.tl { padding: 18px 0 12px }`, less the header row's gap.
        let toggle =
            card.is_some() && width.is_some_and(|width| width < ui(DETAILS_ROOM).to_pixels(rem));
        let top = if toggle {
            CARD_INSET + DETAILS_TOGGLE
        } else {
            18. - ROW_GAP
        };
        let measured = self.width.clone();
        let press = self.pressed.clone();
        let (profile_id, pane_id) = (self.profile_id.clone(), self.pane_id.clone());
        let timeline = if self.chat.is_held() {
            let this = cx.entity().downgrade();
            div()
                .flex_1()
                .min_h_0()
                .child(
                    MessageScroller::new(
                        "chat-timeline",
                        self.list.clone(),
                        move |index, window, cx| {
                            this.update(cx, |pane, cx| pane.render_row(index, window, cx))
                                .unwrap_or_else(|_| div().into_any_element())
                        },
                    )
                    .with_jump_button_label("Jump to latest")
                    .with_list_style(StyleRefinement::default().pt(ui(top)).pb(ui(12.)))
                    .with_row_style(
                        StyleRefinement::default()
                            .pl(left)
                            .pr(right)
                            .pb(ui(ROW_GAP)),
                    )
                    .size_full(),
                )
                .into_any_element()
        } else {
            self.opening(&palette, cx)
        };
        div()
            .id(SharedString::from(format!("chat-{}", self.pane_id)))
            .test_support()
            .role(Role::Group)
            .aria_label("Chat")
            .track_focus(&self.focus)
            .key_context(super::CONTEXT)
            // Files dropped anywhere on the chat are attached (S6).
            .group(super::attach::DROP_GROUP)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.dropped(paths, window, cx);
            }))
            .on_drop(cx.listener(|this, drag: &InternalPathDrag, window, cx| {
                this.dropped_from_app(drag, window, cx);
            }))
            // Escape that nothing inside the chat took.
            .on_action(cx.listener(|this, _: &super::Escape, window, cx| this.escape(window, cx)))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(palette.chrome_bg)
            .text_color(palette.chrome_ink)
            .text_size(ui(14.5))
            .line_height(relative(1.45))
            // Captured: Kit's text view takes the press itself. Any button,
            // as in a terminal pane, says the agent's call has been seen.
            .capture_any_mouse_down(move |event, _, cx| {
                if event.button == MouseButton::Left {
                    *press.lock().expect("the press is never poisoned") = Some(event.position);
                }
                note_activity(&profile_id, &pane_id, cx);
            })
            // A press outside the chat, a drag from elsewhere, is none of its
            // links' clicks wherever it is let go.
            .on_mouse_down_out({
                let press = self.pressed.clone();
                move |_, _, _| *press.lock().expect("the press is never poisoned") = None
            })
            .child(
                canvas(
                    move |bounds: Bounds<Pixels>, window, _| {
                        if measured.replace(Some(bounds.size.width)) != Some(bounds.size.width) {
                            window.request_animation_frame();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children(self.updating(left, right, &palette))
            .child(timeline)
            .children(self.stale(left, right, &palette, cx))
            .child(self.composer_area(left, right, &palette, window, cx))
            .when_some(card, |chat, card| {
                chat.child(
                    div()
                        .absolute()
                        .top(ui(CARD_INSET))
                        .right(ui(CARD_INSET))
                        .w(ui(CARD_WIDTH))
                        .child(card),
                )
            })
            // Last, over everything, while files are dragged over the pane.
            .child(super::attach::drop_hint(&palette))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::Rgba;

    use super::*;

    #[test]
    fn the_column_is_centred_and_keeps_a_gutter() {
        let rem = px(16.);
        assert_eq!(column(px(1000.), false, rem), (px(132.), px(132.)));
        assert_eq!(column(px(736.), false, rem), (px(16.), px(16.)));
        assert_eq!(column(px(300.), false, rem), (px(16.), px(16.)));
    }

    #[test]
    fn the_column_moves_left_of_the_details_card_when_both_fit() {
        let rem = px(16.);
        // `max(24px, (100% - 252px - 736px) / 2)`.
        assert_eq!(column(px(1200.), true, rem), (px(106.), px(358.)));
        assert_eq!(column(px(1036.), true, rem), (px(24.), px(276.)));
        // Too narrow for both: the column stays centred under the card.
        assert_eq!(column(px(900.), true, rem), (px(82.), px(82.)));
    }

    #[test]
    fn the_column_follows_the_ui_scale() {
        assert_eq!(column(px(1200.), false, px(20.)), (px(140.), px(140.)));
    }

    /// One of the chat's small texts: the ink it is drawn in, on the surface
    /// under it.
    struct Text {
        role: &'static str,
        ink: fn(&Palette) -> Rgba,
        ground: fn(&Palette) -> Rgba,
    }

    const fn text(
        role: &'static str,
        ink: fn(&Palette) -> Rgba,
        ground: fn(&Palette) -> Rgba,
    ) -> Text {
        Text { role, ink, ground }
    }

    fn pane(p: &Palette) -> Rgba {
        p.chrome_bg
    }

    fn raised(p: &Palette) -> Rgba {
        p.chrome_raised
    }

    /// The permission card's head and a failed chip: the red wash over the pane.
    fn danger_wash(p: &Palette) -> Rgba {
        over(p.danger_wash, p.chrome_bg)
    }

    /// A picked option in a question card: the accent wash over the pane.
    fn accent_wash(p: &Palette) -> Rgba {
        over(p.accent_wash, p.chrome_bg)
    }

    fn dim(p: &Palette) -> Rgba {
        p.chrome_dim
    }

    fn faint(p: &Palette) -> Rgba {
        p.chrome_faint
    }

    /// A translucent `top` flattened onto `ground`, as CSS composites it.
    fn over(top: Rgba, ground: Rgba) -> Rgba {
        let mix = |a: f32, b: f32| a * top.a + b * (1. - top.a);
        Rgba {
            r: mix(top.r, ground.r),
            g: mix(top.g, ground.g),
            b: mix(top.b, ground.b),
            a: 1.,
        }
    }

    /// WCAG 2's contrast ratio between two opaque colours.
    fn contrast(a: Rgba, b: Rgba) -> f64 {
        let luminance = |color: Rgba| {
            let channel = |value: f32| {
                let value = f64::from(value);
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// S8, C1: in the chat, text that has to be read is in an ink that reads
    /// at 4.5:1 on what it sits on, in both themes. Hover and focus fills are
    /// left out: they last while the pointer is there.
    const READ: &[Text] = &[
        text("tool verb", dim, pane),
        text("tool outcome, done", |p| p.ok_ink, pane),
        text("tool outcome, running", |p| p.working_ink, pane),
        text("tool outcome, failed", |p| p.danger_ink, pane),
        text("lines added", |p| p.ok_ink, pane),
        text("lines removed", |p| p.danger_ink, pane),
        text("finished subagent's figures", dim, pane),
        text("running subagent's figures", dim, pane),
        text("steps line's summary", dim, pane),
        text("steps line's failed count", |p| p.danger_ink, pane),
        text("notice: Interrupted, Context compacted", dim, pane),
        text("Loading earlier messages, not available", dim, pane),
        text("Load earlier messages", |p| p.link_ink, pane),
        text("link in the agent's text", |p| p.link_ink, pane),
        text("thinking's sentence on the working line", dim, pane),
        text("Updating", dim, pane),
        text("Opening the chat, waiting for the host", dim, pane),
        text("conversation out of date", |p| p.danger_ink, pane),
        text("composer notice", |p| p.danger_ink, pane),
        text("agent status", dim, pane),
        text("context meter", dim, pane),
        text("sent attachment's size", dim, pane),
        text("Upload failed", |p| p.danger_ink, danger_wash),
        text("Drop to attach", |p| p.link_ink, pane),
        text("question card's 1 of 3", dim, pane),
        text("details: trailing figures and none", dim, pane),
        text("details: Context", dim, pane),
        text("details: vs main", dim, pane),
        text("details: a changes row with none", dim, pane),
        text("details: lines added", |p| p.ok_ink, pane),
        text("details: lines removed", |p| p.danger_ink, pane),
        text("details: why the switch failed", |p| p.danger_ink, pane),
        text("details: Details, open", |p| p.link_ink, pane),
    ];

    /// Read, in the ink C1 gives them, and still under 4.5:1 in the light
    /// theme: the dim ink is 4.4 on a raised surface and under 4 on either
    /// wash. C1 changes no surface and no shared ink, so these are held where
    /// they measure, and pass in the dark theme. Remove and the last three
    /// were dim before C1.
    const SHORT_IN_LIGHT: &[(Text, f64)] = &[
        (
            text("the rest of the output is not shown", dim, raised),
            4.39,
        ),
        (text("composer attachment's size", dim, raised), 4.39),
        (text("command's argument hint", dim, raised), 4.39),
        (text("details: branch menu notes", dim, raised), 4.39),
        (
            text("permission card's waiting for you", dim, danger_wash),
            3.76,
        ),
        (
            text("failed attachment's Retry", |p| p.link_ink, danger_wash),
            4.03,
        ),
        (text("failed attachment's Remove", dim, danger_wash), 3.76),
        (text("a thought's text", dim, raised), 4.39),
        (text("command's description", dim, raised), 4.39),
        (text("picked option's description", dim, accent_wash), 3.94),
    ];

    /// Decoration, which C1 leaves faint: it says nothing that is not said
    /// elsewhere. Faint still reads at 3:1, the floor for large text.
    const DECORATION: &[Text] = &[
        text("working line's seconds", faint, pane),
        text("Esc to stop", faint, pane),
        text("background task's time", faint, raised),
        text("command list's section heading", faint, raised),
    ];

    #[test]
    fn the_chats_text_that_must_be_read_reaches_4_5_to_1() {
        for (theme, p) in [("dark", theme::dark()), ("light", theme::light())] {
            for text in READ {
                let ratio = contrast((text.ink)(&p), (text.ground)(&p));
                assert!(ratio >= 4.5, "{theme}: {} is {ratio:.2}:1", text.role);
            }
            for (text, light) in SHORT_IN_LIGHT {
                let ratio = contrast((text.ink)(&p), (text.ground)(&p));
                let floor = if theme == "dark" { 4.5 } else { *light };
                assert!(ratio >= floor, "{theme}: {} is {ratio:.2}:1", text.role);
            }
            for text in DECORATION {
                let ratio = contrast((text.ink)(&p), (text.ground)(&p));
                assert!(ratio >= 3., "{theme}: {} is {ratio:.2}:1", text.role);
            }
        }
    }

    /// The values S8 measured, so a change to the palette is seen here.
    #[test]
    fn the_text_inks_read_as_s8_measured_them() {
        let (dark, light) = (theme::dark(), theme::light());
        let on_pane = |p: &Palette, ink: Rgba| (contrast(ink, p.chrome_bg) * 100.).round() / 100.;
        assert_eq!(on_pane(&dark, dark.chrome_faint), 3.86);
        assert_eq!(on_pane(&light, light.chrome_faint), 3.50);
        assert_eq!(on_pane(&dark, dark.danger_ink), 6.09);
        assert_eq!(on_pane(&light, light.ok_ink), 4.81);
        assert_eq!(on_pane(&light, light.working_ink), 4.81);
        assert_eq!(on_pane(&light, light.link_ink), 4.95);
        // Light's accent as text was 4.49999:1, a hair short.
        assert!(contrast(light.accent, light.chrome_bg) < 4.5);
    }
}
