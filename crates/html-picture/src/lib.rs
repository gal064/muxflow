//! An HTML fragment drawn as a picture: what a Markdown document's HTML block
//! shows in the desktop app's Live and Preview views.
//!
//! [Blitz](https://github.com/DioxusLabs/blitz) lays out and paints the HTML
//! with a real CSS engine (Stylo) and no script engine. Nothing here touches
//! the network or the file system: the only bytes a document can load are the
//! image bytes the caller hands in, so a block cannot make a request or read a
//! file whatever it holds. What a browser would load from elsewhere becomes a
//! link to it: an `<iframe>`, `<video>`, `<audio>`, `<object>` or `<embed>`,
//! and a web image.
//!
//! The HTML is untrusted (an agent may have written the file), and Blitz is a
//! beta that can panic or recurse deeply on hostile input, so every guard is
//! here: a size cap before parsing, a nesting cap before layout, a height cap
//! before painting, and a thread of its own with a large stack whose panic is
//! returned as an error. One function in, one picture out, so this can move to
//! a child process without its callers changing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use anyrender::{AntiAliasing, PaintScene as _, render_to_buffer};
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{
    Attribute, BaseDocument, DocumentConfig, FontContext, NodeId, QualName, UserAgentStylesheet,
    local_name, ns,
};
use blitz_html::HtmlDocument;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request, Url};
use blitz_traits::shell::{ColorScheme, Viewport};
use peniko::{Color, Fill, kurbo::Rect};

/// HTML longer than this is not drawn.
pub const MAX_HTML_BYTES: usize = 256 * 1024;
/// Elements nested deeper than this are not drawn: layout recurses per level,
/// and a stack overflow would end the process rather than unwind.
pub const MAX_DEPTH: usize = 128;
/// A picture taller than this, in device pixels, is not drawn.
pub const MAX_HEIGHT_PX: u32 = 16_384;
/// The render thread's stack, far more than `MAX_DEPTH` levels need.
const STACK_BYTES: usize = 64 << 20;
/// What relative sources resolve against. Never fetched: only a key, deep
/// enough that `x.png`, `../x.png` and `/x.png` stay three keys.
const BASE: &str = "muxflow-html://document/1/2/3/4/5/6/7/8/9/10/11/12/13/14/15/16/";

/// The app's own faces, so a block's text looks like the document around it.
pub struct Fonts {
    pub files: &'static [&'static [u8]],
    /// Family drawn for `sans-serif`, `serif` and `system-ui`.
    pub sans: &'static str,
    /// Family drawn for `monospace`.
    pub mono: &'static str,
}

static FONTS: OnceLock<Fonts> = OnceLock::new();
/// Built on the first render, so an app that never draws HTML never scans the
/// system's fonts.
static FONT_CONTEXT: OnceLock<Mutex<FontContext>> = OnceLock::new();

/// Sets the faces documents draw with. Only the first call counts; call it
/// before the first render.
pub fn use_fonts(fonts: Fonts) {
    let _ = FONTS.set(fonts);
}

/// What to draw.
pub struct Input<'a> {
    pub html: &'a str,
    /// The width to lay the HTML out at, in CSS pixels.
    pub width: f32,
    /// Device pixels per CSS pixel.
    pub scale: f32,
    /// Answers `prefers-color-scheme`.
    pub dark: bool,
    /// Painted under the HTML, as RGBA.
    pub background: [u8; 4],
    /// The host's CSS, after Blitz's defaults and before the document's own.
    pub stylesheet: &'a str,
    /// Image bytes by `src`, as written in the HTML.
    pub images: &'a HashMap<String, Arc<[u8]>>,
}

/// A link's box in the picture, in CSS pixels from its top left.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub href: String,
}

/// The drawn HTML.
#[derive(Clone, Debug)]
pub struct Picture {
    /// Straight RGBA, row by row.
    pub rgba: Vec<u8>,
    /// In device pixels.
    pub width: u32,
    pub height: u32,
    pub links: Vec<Link>,
    /// Sources of `<img>`s drawn as their alt text because no bytes were given
    /// for them, web images aside. Hand their bytes in to draw them.
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    TooLarge,
    TooDeep,
    TooTall,
    /// Blitz panicked.
    Failed,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::TooLarge => "The HTML is too large to draw.",
            Error::TooDeep => "The HTML is nested too deeply to draw.",
            Error::TooTall => "The HTML is too tall to draw.",
            Error::Failed => "The HTML could not be drawn.",
        })
    }
}

impl std::error::Error for Error {}

/// Draws `input`. Blocks while it does; call it off the UI thread.
pub fn render(input: &Input) -> Result<Picture, Error> {
    if input.html.len() > MAX_HTML_BYTES {
        return Err(Error::TooLarge);
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("html-picture".into())
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || draw(input))
            .map_err(|_| Error::Failed)?
            .join()
            .unwrap_or(Err(Error::Failed))
    })
}

fn font_context() -> FontContext {
    FONT_CONTEXT
        .get_or_init(|| Mutex::new(new_font_context()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn new_font_context() -> FontContext {
    use parley::fontique::{Blob, GenericFamily};
    let mut context = FontContext::default();
    let collection = &mut context.collection;
    // List bullets and the `<details>` marker come from this face.
    collection.register_fonts(Blob::new(Arc::new(blitz_dom::BULLET_FONT)), None);
    if let Some(fonts) = FONTS.get() {
        for file in fonts.files {
            collection.register_fonts(Blob::new(Arc::new(*file)), None);
        }
        let families = [
            (
                fonts.sans,
                &[
                    GenericFamily::SansSerif,
                    GenericFamily::Serif,
                    GenericFamily::SystemUi,
                    GenericFamily::UiSansSerif,
                    GenericFamily::UiSerif,
                ][..],
            ),
            (
                fonts.mono,
                &[GenericFamily::Monospace, GenericFamily::UiMonospace][..],
            ),
        ];
        for (name, generics) in families {
            if let Some(id) = collection.family_id(name) {
                for generic in generics {
                    collection.set_generic_families(*generic, [id].into_iter());
                }
            }
        }
    }
    context
}

/// Answers every request from the caller's bytes, and nothing else.
struct Supplied(HashMap<String, Bytes>);

impl NetProvider for Supplied {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let url = request.url.to_string();
        match self.0.get(&url) {
            Some(bytes) => handler.bytes(url, bytes.clone()),
            None => handler.error(url, "not supplied".into()),
        }
    }
}

fn draw(input: &Input) -> Result<Picture, Error> {
    let base = Url::parse(BASE).expect("the base is a valid URL");
    let supplied = input
        .images
        .iter()
        .filter_map(|(src, bytes)| {
            let url = base.join(src).ok()?;
            Some((url.to_string(), Bytes::copy_from_slice(bytes)))
        })
        .collect();
    let scheme = if input.dark {
        ColorScheme::Dark
    } else {
        ColorScheme::Light
    };
    let width = ((input.width * input.scale).ceil() as u32).max(1);
    let mut document = HtmlDocument::from_html(
        input.html,
        DocumentConfig {
            base_url: Some(BASE.into()),
            net_provider: Some(Arc::new(Supplied(supplied))),
            font_ctx: Some(font_context()),
            ua_stylesheets: vec![
                UserAgentStylesheet::default_sheet(),
                UserAgentStylesheet::parse(input.stylesheet),
            ],
            viewport: Some(Viewport::new(width, 1, input.scale, scheme)),
            // As deep as Blitz allows already: an `<iframe srcdoc>` builds no
            // document of its own, which the nesting cap would not see.
            subdocument_depth: usize::MAX / 2,
            ..Default::default()
        },
    );
    if depth(&document) > MAX_DEPTH {
        return Err(Error::TooDeep);
    }
    let missing = replace_what_is_not_drawn(&mut document, input.images);
    default_svg_font(&mut document);
    // The first pass applies the bytes delivered while parsing; the second
    // lays out with them.
    document.resolve(0.0);
    document.resolve(0.0);
    let css_height = document.root_element().final_layout().size.height;
    let height = ((css_height * input.scale).ceil() as u32).max(1);
    if height > MAX_HEIGHT_PX {
        return Err(Error::TooTall);
    }
    document.set_viewport(Viewport::new(width, height, input.scale, scheme));
    document.resolve(0.0);
    let links = links(&document);
    let [r, g, b, a] = input.background;
    let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| {
            scene.fill(
                Fill::NonZero,
                Default::default(),
                Color::from_rgba8(r, g, b, a),
                Default::default(),
                &Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
                AntiAliasing::Enabled,
            );
            blitz_paint::paint_scene(
                scene,
                &mut document,
                f64::from(input.scale),
                width,
                height,
                0,
                0,
            );
        },
        width,
        height,
    );
    Ok(Picture {
        rgba,
        width,
        height,
        links,
        missing,
    })
}

/// Every element, parents before children.
fn elements(document: &BaseDocument) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![document.root_node().id];
    while let Some(id) = stack.pop() {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        if node.is_element() {
            out.push(id);
        }
        stack.extend(node.children.iter().rev());
    }
    out
}

/// The deepest nesting, counted without recursing.
fn depth(document: &BaseDocument) -> usize {
    let mut deepest = 0;
    let mut stack = vec![(document.root_node().id, 0)];
    while let Some((id, level)) = stack.pop() {
        deepest = deepest.max(level);
        if level > MAX_DEPTH {
            break;
        }
        if let Some(node) = document.get_node(id) {
            stack.extend(node.children.iter().map(|child| (*child, level + 1)));
        }
    }
    deepest
}

/// The caller's rule for a web image (`http:` or `https:`), which is never
/// supplied and so is drawn as a link.
fn is_web(src: &str) -> bool {
    let lower = src.trim_start().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// `example.com` for `https://example.com/a.png`.
fn domain(src: &str) -> String {
    let rest = src.split_once("//").map_or(src, |(_, rest)| rest);
    rest.split(['/', '?', '#'])
        .next()
        .unwrap_or(rest)
        .to_owned()
}

enum Replacement {
    Link { href: String, text: String },
    Text(String),
}

/// Embeds and web images become links, and an image with no bytes its alt
/// text. Returns the sources of the images drawn as alt text.
fn replace_what_is_not_drawn(
    document: &mut HtmlDocument,
    images: &HashMap<String, Arc<[u8]>>,
) -> Vec<String> {
    let mut missing = Vec::new();
    let mut replacements = Vec::new();
    for id in elements(document) {
        let Some(element) = document.get_node(id).and_then(|node| node.element_data()) else {
            continue;
        };
        let name = &element.name.local;
        let replacement = if *name == local_name!("img") {
            let src = element.attr(local_name!("src")).unwrap_or_default().trim();
            if images.contains_key(src) {
                continue;
            }
            let alt = element.attr(local_name!("alt")).unwrap_or_default().trim();
            if is_web(src) {
                let label = if alt.is_empty() { "Image" } else { alt };
                Replacement::Link {
                    href: src.to_owned(),
                    text: format!("{label} ({})", domain(src)),
                }
            } else {
                if !src.is_empty() && !missing.iter().any(|m| m == src) {
                    missing.push(src.to_owned());
                }
                let name = src.rsplit('/').next().unwrap_or(src);
                Replacement::Text(if alt.is_empty() { name } else { alt }.to_owned())
            }
        } else if [
            local_name!("iframe"),
            local_name!("video"),
            local_name!("audio"),
            local_name!("object"),
            local_name!("embed"),
        ]
        .contains(name)
        {
            let src = element
                .attr(local_name!("src"))
                .or_else(|| element.attr(local_name!("data")))
                .map(str::trim)
                .filter(|src| !src.is_empty())
                .or_else(|| source_child(document, id));
            match src {
                Some(src) => Replacement::Link {
                    href: src.to_owned(),
                    text: src.to_owned(),
                },
                None => Replacement::Text(format!("[{name}]")),
            }
        } else {
            continue;
        };
        replacements.push((id, replacement));
    }
    let mut mutator = document.mutate();
    for (id, replacement) in replacements {
        let new = match replacement {
            Replacement::Link { href, text } => {
                let link = mutator.create_element(
                    QualName::new(None, ns!(html), local_name!("a")),
                    vec![Attribute {
                        name: QualName::new(None, ns!(), local_name!("href")),
                        value: href,
                    }],
                );
                let text = mutator.create_text_node(&text);
                mutator.append_children(link, &[text]);
                link
            }
            Replacement::Text(text) => mutator.create_text_node(&text),
        };
        mutator.replace_node_with(id, &[new]);
    }
    missing
}

/// Gives each outermost `<svg>` that names no font `sans-serif`, as its text
/// takes the page's sans face on the phone. Blitz draws SVG text with usvg's
/// defaults: the system's fonts only, never the app's, and Times New Roman,
/// which a Linux desktop often lacks and then draws as a symbol font's Greek.
/// An attribute, so a font the SVG names in its own CSS still wins.
fn default_svg_font(document: &mut HtmlDocument) {
    let is_svg = |id: Option<NodeId>| {
        id.and_then(|id| document.get_node(id))
            .and_then(|node| node.element_data())
            .is_some_and(|element| element.name.ns == ns!(svg))
    };
    let outermost: Vec<_> = elements(document)
        .into_iter()
        .filter(|&id| {
            let node = document.get_node(id).expect("listed nodes exist");
            node.element_data().is_some_and(|element| {
                element.name.ns == ns!(svg)
                    && element.name.local == local_name!("svg")
                    && element.attr(local_name!("font-family")).is_none()
            }) && !is_svg(node.parent)
        })
        .collect();
    let mut mutator = document.mutate();
    for id in outermost {
        mutator.set_attribute(
            id,
            QualName::new(None, ns!(), local_name!("font-family")),
            "sans-serif",
        );
    }
}

/// The `src` of a `<video>` or `<audio>`'s first `<source>`.
fn source_child(document: &BaseDocument, id: NodeId) -> Option<&str> {
    document
        .get_node(id)?
        .children
        .iter()
        .filter_map(|child| document.get_node(*child)?.element_data())
        .find(|element| element.name.local == local_name!("source"))?
        .attr(local_name!("src"))
        .map(str::trim)
        .filter(|src| !src.is_empty())
}

/// Every `<a href>`'s box.
fn links(document: &BaseDocument) -> Vec<Link> {
    elements(document)
        .into_iter()
        .filter_map(|id| {
            let element = document.get_node(id)?.element_data()?;
            if element.name.local != local_name!("a") {
                return None;
            }
            let href = element.attr(local_name!("href"))?.trim();
            if href.is_empty() {
                return None;
            }
            let rect = document.get_client_bounding_rect(id)?;
            Some(Link {
                x: rect.x as f32,
                y: rect.y as f32,
                width: rect.width as f32,
                height: rect.height as f32,
                href: href.to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
