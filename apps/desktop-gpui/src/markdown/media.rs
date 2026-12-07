//! What a Markdown document's images show, in Live and in Preview: one cache
//! per document, shared by both views so Split decodes each once.
//!
//! One rule decides what an image source loads ([`classify`]): an embedded
//! raster `data:` URL, or a file on the document's host read over the
//! document's own connection. A web address is never fetched: it shows as a
//! link that opens it in the browser.
//!
//! Every image shown is a `RenderImage` held here, so all of them are let go
//! when neither view of the document is drawn.

use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    rc::Rc,
    sync::{Arc, LazyLock},
    time::Duration,
};

use base64::Engine as _;
use gpui_kit::{
    AnyElement, App, AppContext, ClickEvent, Context, ElementId, Entity, EntityId, Global,
    ImageSource, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, RenderImage,
    StatefulInteractiveElement, Styled, Task, WeakEntity, Window, div, img, px,
};
use live_markdown::projection::Media as Shown;
use regex::Regex;

use super::link;
use crate::editor::{
    Document,
    io::{BinaryKind, Opened},
};

/// How often a file read is checked for its answer, as the document's own.
const POLL: Duration = Duration::from_millis(16);
/// A decoded image is at most this many pixels across: twice the column.
const IMAGE_MAX_WIDTH: u32 = 1440;
/// A decoded image is at most this many pixels tall: GPUI's atlas may be no
/// larger than 8192.
const IMAGE_MAX_HEIGHT: u32 = 8192;
/// A click that travels further than this is a drag.
const CLICK_SLOP: f32 = 4.;

/// Embedded raster images only; the whole payload must stay base64. SVG is not
/// among them, as in Tauri's `isEmbeddedMarkdownImage`.
static EMBEDDED_IMAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^data:image/(png|gif|jpe?g|webp);base64,([a-z\d+/]+={0,2})$")
        .expect("a valid pattern")
});

/// Where an image's pixels come from.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// An embedded raster `data:` URL: the bytes are its payload.
    Embedded,
    /// A file on the document's host, by path.
    File(String),
    /// A web address: never fetched, shown as a link.
    Web(String),
    /// Anything else: its alt text.
    Other,
}

/// The one rule for what an image source in a document at `document_path`
/// may load.
pub(crate) fn classify(document_path: &str, src: &str) -> Source {
    if EMBEDDED_IMAGE.is_match(src) {
        return Source::Embedded;
    }
    match link::target(document_path, src) {
        link::Target::External(url) => Source::Web(url),
        link::Target::File(path) => without_dots(&path).map_or(Source::Other, Source::File),
        link::Target::Status(_) => Source::Other,
    }
}

/// `path` with its `.` and `..` taken out, as the host refuses a path that
/// climbs; `None` if it climbs above the root.
fn without_dots(path: &str) -> Option<String> {
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "." => {}
            ".." if segments.len() <= 1 => return None,
            ".." => {
                segments.pop();
            }
            _ => segments.push(segment),
        }
    }
    Some(segments.join("/"))
}

/// An embedded image's bytes.
fn embedded_bytes(src: &str) -> Option<Vec<u8>> {
    let captures = EMBEDDED_IMAGE.captures(src)?;
    // A browser decodes a data URL leniently, so a missing pad is not an error.
    let engine = base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
    );
    engine.decode(&captures[2]).ok()
}

/// The files the host serves as images, by extension, as its `image_mime`:
/// anything else would be read only to be thrown away.
fn is_image_path(path: &str) -> bool {
    let extension = path.rsplit_once('.').map_or("", |(_, e)| e);
    ["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg"]
        .iter()
        .any(|image| extension.eq_ignore_ascii_case(image))
}

/// `example.com` for `https://example.com/a.png`.
pub(crate) fn domain(url: &str) -> &str {
    let rest = url.split_once("//").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// What a web image shows: its alt text and where it lives.
pub(crate) fn web_label(alt: &str, url: &str) -> String {
    let alt = alt.trim();
    format!(
        "{} ({})",
        if alt.is_empty() { "Image" } else { alt },
        domain(url)
    )
}

fn hash(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// A decoded image.
#[derive(Clone)]
struct Decoded {
    image: Arc<RenderImage>,
    /// The file's own size in pixels, which is its size in CSS pixels.
    width: f32,
    height: f32,
}

enum Loaded {
    Loading(#[allow(dead_code)] Task<()>),
    Ready(Decoded),
    Failed,
}

/// What an image source shows.
enum Shows {
    Loading,
    Ready(Decoded),
    Link(String),
    Alt,
}

/// One document's images.
pub(crate) struct Media {
    document: WeakEntity<Document>,
    /// By path, or by the `data:` URL itself.
    files: HashMap<String, Loaded>,
    /// Images that could not be shown, so Preview draws their alt text.
    failures: usize,
    /// Views of the document being drawn.
    shown: usize,
}

#[derive(Default)]
struct Medias(HashMap<EntityId, Entity<Media>>);

impl Global for Medias {}

/// The document's media cache, made the first time a view asks.
pub(crate) fn of(document: &Entity<Document>, cx: &mut App) -> Entity<Media> {
    let id = document.entity_id();
    if let Some(media) = cx.try_global::<Medias>().and_then(|all| all.0.get(&id)) {
        return media.clone();
    }
    let media = cx.new(|cx| {
        // However it goes, its textures go with it.
        cx.on_release(|media: &mut Media, cx| release(media.take_images(), cx))
            .detach();
        Media {
            document: document.downgrade(),
            files: HashMap::new(),
            failures: 0,
            shown: 0,
        }
    });
    cx.observe_release(document, move |_, cx| {
        cx.default_global::<Medias>().0.remove(&id);
    })
    .detach();
    cx.default_global::<Medias>().0.insert(id, media.clone());
    media
}

/// Gives the textures of `images` back, once the window being drawn, if any,
/// is back in the app's set.
fn release(images: Vec<Arc<RenderImage>>, cx: &mut App) {
    if images.is_empty() {
        return;
    }
    cx.defer(move |cx| {
        for image in images {
            cx.drop_image(image, None);
        }
    });
}

/// Kept by a view while it is drawn: when the last view of a document stops
/// being drawn, the document's images are let go.
struct Drawing;

/// Marks `media` as drawn by the view `key` names this frame.
pub(crate) fn drawn(media: &Entity<Media>, key: &'static str, window: &mut Window, cx: &mut App) {
    let id = ElementId::NamedInteger(key.into(), media.entity_id().as_u64());
    window.use_keyed_state(id, cx, |_, cx| {
        media.update(cx, |media, _| media.shown += 1);
        let media = media.downgrade();
        cx.on_release(move |_, cx| {
            media
                .update(cx, |media, cx| {
                    media.shown = media.shown.saturating_sub(1);
                    if media.shown == 0 {
                        release(media.take_images(), cx);
                    }
                })
                .ok();
        })
        .detach();
        Drawing
    });
}

/// Opens a web image's link.
pub(crate) type Follow = Rc<dyn Fn(&str, &mut App)>;

impl Media {
    /// Lets go of every image and returns their textures.
    fn take_images(&mut self) -> Vec<Arc<RenderImage>> {
        let mut images = Vec::new();
        for (_, loaded) in self.files.drain() {
            match loaded {
                Loaded::Ready(decoded) => images.push(decoded.image),
                // Tried again when next shown.
                Loaded::Failed => self.failures += 1,
                Loaded::Loading(_) => {}
            }
        }
        images
    }

    /// Changes whenever which images could not be shown does.
    pub(crate) fn failures(&self) -> usize {
        self.failures
    }

    /// Whether the image `src` names could not be shown.
    pub(crate) fn failed(&self, document_path: &str, src: &str) -> bool {
        let key = match classify(document_path, src) {
            Source::Embedded => src.to_owned(),
            Source::File(path) if is_image_path(&path) => path,
            Source::Web(_) => return false,
            Source::File(_) | Source::Other => return true,
        };
        matches!(self.files.get(&key), Some(Loaded::Failed))
    }

    /// The element for a media block `width` wide.
    pub(crate) fn element(
        &mut self,
        shown: &Shown,
        width: Pixels,
        follow: Follow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Shown::Image { src, alt } = shown;
        self.image_element(src, alt, width, follow, cx)
    }

    fn document_path(&self, cx: &App) -> String {
        self.document
            .upgrade()
            .map(|document| document.read(cx).resource.clone())
            .unwrap_or_default()
    }

    /// What `src` shows, starting its load the first time it is asked for.
    fn image(&mut self, src: &str, cx: &mut Context<Self>) -> Shows {
        // Keyed by the source itself: a `data:` URL, or an absolute path.
        if let Some(loaded) = self.files.get(src) {
            return shows(loaded);
        }
        let (key, embedded) = match classify(&self.document_path(cx), src) {
            Source::Embedded => (src.to_owned(), true),
            Source::File(path) if is_image_path(&path) => (path, false),
            Source::Web(url) => return Shows::Link(url),
            Source::File(_) | Source::Other => return Shows::Alt,
        };
        if let Some(loaded) = self.files.get(&key) {
            return shows(loaded);
        }
        let task = self.load(key.clone(), embedded, cx);
        self.files.insert(key, Loaded::Loading(task));
        Shows::Loading
    }

    fn load(&mut self, key: String, embedded: bool, cx: &mut Context<Self>) -> Task<()> {
        let reply = (!embedded)
            .then(|| self.document.upgrade())
            .flatten()
            .and_then(|document| document.read(cx).read_beside(&key, cx));
        let svg = key.to_ascii_lowercase().ends_with(".svg");
        cx.spawn(async move |this, cx| {
            let bytes: Option<Arc<[u8]>> = match reply {
                _ if embedded => embedded_bytes(&key).map(Arc::from),
                Some(mut reply) => {
                    let result = loop {
                        if let Some(result) = reply.take() {
                            break result;
                        }
                        cx.background_executor().timer(POLL).await;
                    };
                    match result {
                        Ok(Opened::Binary(file)) if file.kind == BinaryKind::Image => file.preview,
                        _ => None,
                    }
                }
                None => None,
            };
            let decoded = match bytes {
                Some(bytes) => cx.background_spawn(async move { decode(bytes, svg) }).await,
                None => None,
            };
            this.update(cx, |this, cx| {
                // Also with no connection: tried again when next shown.
                if decoded.is_none() {
                    this.failures += 1;
                }
                this.files
                    .insert(key, decoded.map_or(Loaded::Failed, Loaded::Ready));
                cx.notify();
            })
            .ok();
        })
    }

    fn image_element(
        &mut self,
        src: &str,
        alt: &str,
        width: Pixels,
        follow: Follow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match self.image(src, cx) {
            Shows::Loading => dim_line("Loading image…", cx),
            Shows::Link(url) => link_line(web_label(alt, &url), url, follow, cx),
            Shows::Alt => dim_line(if alt.trim().is_empty() { src } else { alt }, cx),
            Shows::Ready(decoded) => {
                // Sized outright: an image's own size would otherwise set its
                // height, leaving a gap around a narrower drawing.
                let shown = decoded.width.min(f32::from(width));
                img(ImageSource::Render(decoded.image))
                    .w(px(shown))
                    .h(px(shown * decoded.height / decoded.width.max(1.)))
                    .into_any_element()
            }
        }
    }

    /// The image `src` names for Preview's text view: `None` while it loads.
    pub(crate) fn preview_image(
        &mut self,
        src: &str,
        cx: &mut Context<Self>,
    ) -> Option<Result<Arc<RenderImage>, gpui_kit::ImageCacheError>> {
        match self.image(src, cx) {
            Shows::Loading => None,
            Shows::Ready(decoded) => Some(Ok(decoded.image)),
            Shows::Link(_) | Shows::Alt => Some(Err(gpui_kit::ImageCacheError::Asset(
                "image not shown".into(),
            ))),
        }
    }
}

fn shows(loaded: &Loaded) -> Shows {
    match loaded {
        Loaded::Loading(_) => Shows::Loading,
        Loaded::Ready(decoded) => Shows::Ready(decoded.clone()),
        Loaded::Failed => Shows::Alt,
    }
}

/// A file's bytes as an image GPUI draws, no wider than the column needs.
fn decode(bytes: Arc<[u8]>, svg: bool) -> Option<Decoded> {
    std::panic::catch_unwind(|| {
        let (buffer, width, height) = if svg {
            // usvg recurses once per nesting level, deeper than a worker's
            // stack allows.
            std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .stack_size(64 << 20)
                    .spawn_scoped(scope, || rasterize_svg(&bytes))
                    .ok()?
                    .join()
                    .ok()?
            })?
        } else {
            let mut reader = image::ImageReader::new(std::io::Cursor::new(&bytes[..]))
                .with_guessed_format()
                .ok()?;
            // A small file can claim a huge picture.
            let mut limits = image::Limits::default();
            limits.max_alloc = Some(256 << 20);
            reader.limits(limits);
            use image::ImageDecoder as _;
            let mut decoder = reader.into_decoder().ok()?;
            // Phone photos are stored sideways with a note saying so.
            let orientation = decoder.orientation().ok();
            let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
            if let Some(orientation) = orientation {
                image.apply_orientation(orientation);
            }
            let (width, height) = (image.width().max(1), image.height().max(1));
            (image.into_rgba8(), width, height)
        };
        let (mut w, mut h) = (buffer.width(), buffer.height());
        if w > IMAGE_MAX_WIDTH {
            h = scaled(h, IMAGE_MAX_WIDTH, w);
            w = IMAGE_MAX_WIDTH;
        }
        // A very tall image is drawn narrower, so it stays one texture.
        if h > IMAGE_MAX_HEIGHT {
            w = scaled(w, IMAGE_MAX_HEIGHT, h);
            h = IMAGE_MAX_HEIGHT;
        }
        let mut buffer = if (w, h) == buffer.dimensions() {
            buffer
        } else {
            image::imageops::resize(&buffer, w, h, image::imageops::FilterType::Triangle)
        };
        for pixel in buffer.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Some(Decoded {
            image: Arc::new(RenderImage::new([image::Frame::new(buffer)])),
            width: width as f32,
            height: height as f32,
        })
    })
    .ok()
    .flatten()
}

/// An SVG drawn at twice its size, with its size in CSS pixels. Its links to
/// other files are never followed.
fn rasterize_svg(bytes: &[u8]) -> Option<(image::RgbaImage, u32, u32)> {
    use resvg::{tiny_skia, usvg};
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
            resolve_string: Box::new(|_, _| None),
        },
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_data(bytes, &options).ok()?;
    let size = tree.size();
    let (width, height) = (size.width().ceil().max(1.), size.height().ceil().max(1.));
    let scale = 2f32
        .min(IMAGE_MAX_WIDTH as f32 / width)
        .min(IMAGE_MAX_HEIGHT as f32 / height);
    let (w, h) = (
        (width * scale).ceil().max(1.) as u32,
        (height * scale).ceil().max(1.) as u32,
    );
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let c = pixel.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    Some((
        image::RgbaImage::from_raw(w, h, rgba)?,
        width as u32,
        height as u32,
    ))
}

/// `value * num / den`, at least 1.
fn scaled(value: u32, num: u32, den: u32) -> u32 {
    (u64::from(value) * u64::from(num) / u64::from(den.max(1))).max(1) as u32
}

fn dim_line(text: &str, cx: &App) -> AnyElement {
    let (p, _) = super::view::palette(cx);
    div()
        .text_color(p.chrome_dim)
        .child(text.to_owned())
        .into_any_element()
}

/// A web image or embed: a link that opens it in the browser.
fn link_line(text: String, url: String, follow: Follow, cx: &App) -> AnyElement {
    let (p, _) = super::view::palette(cx);
    let id = hash(&url);
    div()
        .id(ElementId::NamedInteger("markdown-media-link".into(), id))
        .text_color(p.accent)
        .underline()
        .cursor_pointer()
        .child(text)
        .on_click(move |event, _, cx| {
            if let ClickEvent::Mouse(click) = event {
                let travelled = click.down.position - click.up.position;
                if click.up.button != MouseButton::Left
                    || f32::from(travelled.x).hypot(f32::from(travelled.y)) > CLICK_SLOP
                {
                    return;
                }
            }
            cx.stop_propagation();
            follow(&url, cx);
        })
        .into_any_element()
}

#[cfg(test)]
mod tests;
