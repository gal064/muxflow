//! What a Markdown document's images and HTML blocks show, in Live and in
//! Preview: one cache per document, shared by both views so Split draws each
//! once.
//!
//! One rule decides what any image source loads, in Markdown or inside HTML
//! ([`classify`]): an embedded raster `data:` URL, or a file on the document's
//! host read over the document's own connection. A web address is never
//! fetched: it shows as a link that opens it in the browser. HTML is drawn by
//! the `html-picture` crate, which never loads anything but the image bytes
//! handed to it.
//!
//! Every picture shown is a `RenderImage` held here, so all of them, and the
//! bytes behind them, are let go when neither view of the document is drawn.

use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    rc::Rc,
    sync::{Arc, LazyLock},
    time::Duration,
};

use base64::Engine as _;
use gpui_kit::{
    AnyElement, App, AppContext, Bounds, ClickEvent, Context, ElementId, Entity, EntityId, Global,
    ImageSource, Img, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels,
    RenderImage, StatefulInteractiveElement, Styled, Task, WeakEntity, Window, canvas, div, img,
    px,
};
use live_markdown::projection::Media as Shown;
use regex::Regex;

use super::link;
use crate::{
    editor::{
        Document,
        io::{BinaryKind, Opened},
    },
    fonts,
};

/// How often a file read is checked for its answer, as the document's own.
const POLL: Duration = Duration::from_millis(16);
/// HTML is laid out at the column's full width and scaled down in a narrower
/// one, so a resize never draws it again.
pub(super) const HTML_WIDTH: f32 = 720.;
/// A decoded image is at most this many pixels across: twice the column.
const IMAGE_MAX_WIDTH: u32 = 1440;
/// Tallest single texture: GPUI's atlas may be no larger than 8192.
const STRIP_HEIGHT: u32 = 2048;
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

/// The look an HTML block is drawn in.
#[derive(Clone, PartialEq)]
pub(crate) struct Theme {
    pub dark: bool,
    pub background: [u8; 4],
    pub stylesheet: String,
}

impl Theme {
    pub(crate) fn of(cx: &App) -> Self {
        let (p, dark) = super::view::palette(cx);
        let hex = |c: gpui_kit::Rgba| {
            format!(
                "#{:02x}{:02x}{:02x}",
                (c.r * 255.).round() as u8,
                (c.g * 255.).round() as u8,
                (c.b * 255.).round() as u8
            )
        };
        let bg = p.chrome_bg;
        let stylesheet = format!(
            "html {{ color: {ink}; font-family: \"{sans}\", sans-serif; font-size: 16px; line-height: 1.65; }}
             body {{ margin: 0; }}
             a, a[href] {{ color: {accent}; }}
             code, kbd, pre, samp {{ font-family: \"{mono}\", monospace; font-size: 0.875em; }}
             kbd {{ border: 1px solid {hairline}; border-radius: 4px; padding: 0 4px; }}
             hr {{ border: none; border-top: 1px solid {hairline}; }}
             table[border] {{ border-collapse: collapse; }}
             table[border] td, table[border] th {{ border: 1px solid {hairline}; padding: 4px 8px; }}",
            ink = hex(p.chrome_ink),
            accent = hex(p.accent),
            hairline = hex(p.chrome_hairline),
            sans = fonts::SANS,
            mono = fonts::MONO,
        );
        Self {
            dark,
            background: [
                (bg.r * 255.).round() as u8,
                (bg.g * 255.).round() as u8,
                (bg.b * 255.).round() as u8,
                255,
            ],
            stylesheet,
        }
    }

    fn key(&self) -> u64 {
        hash(&(self.dark, self.background, &self.stylesheet))
    }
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
    /// The bytes, for an HTML block that shows the same file.
    bytes: Arc<[u8]>,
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

/// An HTML block drawn.
struct Drawn {
    strips: Vec<Arc<RenderImage>>,
    /// In CSS pixels.
    width: f32,
    /// Drew nothing to see: an opening or closing tag alone.
    empty: bool,
    links: Vec<html_picture::Link>,
    missing: Vec<String>,
}

#[derive(Default)]
struct Picture {
    html: String,
    drawn: Option<Rc<Drawn>>,
    failed: Option<String>,
    /// A draw in flight; `drawn`, if any, shows until it lands.
    drawing: Option<Task<()>>,
}

/// By HTML, scale and theme.
type PictureKey = (u64, u32, u64);

/// One document's images and HTML pictures.
pub(crate) struct Media {
    document: WeakEntity<Document>,
    /// By path, or by the `data:` URL itself.
    files: HashMap<String, Loaded>,
    pictures: HashMap<PictureKey, Picture>,
    /// Pictures drawn since the last sweep.
    used: HashSet<PictureKey>,
    sweep_due: bool,
    /// The picture last drawn where a block starts in the source, shown while
    /// an edited block draws again.
    last_at: HashMap<usize, PictureKey>,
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
            pictures: HashMap::new(),
            used: HashSet::new(),
            sweep_due: false,
            last_at: HashMap::new(),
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
/// being drawn, the document's pictures are let go.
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

/// Opens a link a picture holds.
pub(crate) type Follow = Rc<dyn Fn(&str, &mut App)>;

impl Media {
    /// Lets go of every picture and the bytes behind them, and returns their
    /// textures.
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
        for (_, picture) in self.pictures.drain() {
            images.extend(picture.drawn.iter().flat_map(|d| d.strips.iter().cloned()));
        }
        self.used.clear();
        self.last_at.clear();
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

    /// The element for a media block `width` wide, or as wide as its parent.
    /// `at` is where the block starts in the source, where the view knows it.
    pub(crate) fn element(
        &mut self,
        shown: &Shown,
        width: Option<Pixels>,
        at: Option<usize>,
        follow: Follow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match shown {
            Shown::Image { src, alt } => self.image_element(src, alt, width, follow, cx),
            Shown::Html(html) => self.html_element(html, width, at, follow, window, cx),
        }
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
        width: Option<Pixels>,
        follow: Follow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match self.image(src, cx) {
            Shows::Loading => dim_line("Loading image…", cx),
            Shows::Link(url) => link_line(web_label(alt, &url), url, follow, cx),
            Shows::Alt => dim_line(if alt.trim().is_empty() { src } else { alt }, cx),
            Shows::Ready(decoded) => {
                let ratio = decoded.width / decoded.height.max(1.);
                sized(
                    img(ImageSource::Render(decoded.image)),
                    decoded.width,
                    ratio,
                    width,
                )
            }
        }
    }

    fn html_element(
        &mut self,
        html: &str,
        width: Option<Pixels>,
        at: Option<usize>,
        follow: Follow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx);
        let scale = window.scale_factor();
        let key = (hash(&html), scale.to_bits(), theme.key());
        self.used.insert(key);
        // Drawn without an image that has come since: drawn again with it,
        // the old picture showing meanwhile.
        let stale = self.pictures.get(&key).is_some_and(|picture| {
            picture.drawing.is_none()
                && picture.drawn.as_ref().is_some_and(|drawn| {
                    drawn.missing.iter().any(|src| {
                        matches!(
                            self.files.get(&self.file_key(src, cx)),
                            Some(Loaded::Ready(_))
                        )
                    })
                })
        });
        let picture = self.pictures.entry(key).or_default();
        if stale
            || (picture.drawn.is_none() && picture.failed.is_none() && picture.drawing.is_none())
        {
            let task = self.draw(key, html.to_owned(), scale, theme, cx);
            let picture = self.pictures.entry(key).or_default();
            picture.html = html.to_owned();
            picture.drawing = Some(task);
            self.sweep_after_frame(key, window, cx);
        }
        let picture = &self.pictures[&key];
        if let Some(error) = &picture.failed {
            return raw_html(html, Some(error), cx);
        }
        let drawn = match &picture.drawn {
            Some(drawn) => {
                if let Some(at) = at {
                    self.last_at.insert(at, key);
                }
                drawn.clone()
            }
            // An edited block: the picture drawn there before, until this one lands.
            None => match at
                .and_then(|at| self.last_at.get(&at))
                .and_then(|old| Some((*old, self.pictures.get(old)?.drawn.clone()?)))
            {
                Some((old, drawn)) => {
                    self.used.insert(old);
                    drawn
                }
                None => return dim_line("Drawing HTML…", cx),
            },
        };
        // Stray tags, like a `<div align="center">` with its Markdown below:
        // nothing in Preview, as in a browser; the source in Live, which has
        // to show the block somehow.
        if drawn.empty {
            return match at {
                Some(_) => div().into_any_element(),
                None => raw_html(html, None, cx),
            };
        }
        // Images it lacks that may still come.
        for src in drawn.missing.clone() {
            let _ = self.image(&src, cx);
        }
        picture_element(&drawn, key.0, width, follow)
    }

    /// Where the bytes of the image `src` are kept.
    fn file_key(&self, src: &str, cx: &App) -> String {
        match classify(&self.document_path(cx), src) {
            Source::File(path) => path,
            _ => src.to_owned(),
        }
    }

    /// After the next frame, lets go of every picture it did not draw whose
    /// HTML has left the document (edited blocks leave one behind per
    /// keystroke) or that was drawn for another scale or theme than `drawn`.
    /// Off-screen blocks the frame did not draw stay.
    fn sweep_after_frame(
        &mut self,
        drawn: PictureKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::replace(&mut self.sweep_due, true) {
            return;
        }
        let this = cx.weak_entity();
        window.on_next_frame(move |_, cx| {
            this.update(cx, |this, cx| {
                this.sweep_due = false;
                let used = std::mem::take(&mut this.used);
                let text = this
                    .document
                    .upgrade()
                    .and_then(|document| document.read(cx).text())
                    .map(|text| text.to_string())
                    .unwrap_or_default();
                let mut images = Vec::new();
                this.pictures.retain(|key, picture| {
                    let keep = used.contains(key)
                        || ((key.1, key.2) == (drawn.1, drawn.2) && text.contains(&picture.html));
                    if !keep {
                        images.extend(picture.drawn.iter().flat_map(|d| d.strips.iter().cloned()));
                    }
                    keep
                });
                let pictures = &this.pictures;
                this.last_at.retain(|_, key| pictures.contains_key(key));
                release(images, cx);
            })
            .ok();
        });
    }

    /// Draws `html` off the UI thread with the images it has so far.
    fn draw(
        &mut self,
        key: PictureKey,
        html: String,
        scale: f32,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let path = self.document_path(cx);
        let images: HashMap<String, Arc<[u8]>> = self
            .files
            .iter()
            .filter_map(|(key, loaded)| match loaded {
                Loaded::Ready(decoded) => Some((key.clone(), decoded.bytes.clone())),
                _ => None,
            })
            .collect();
        cx.spawn(async move |this, cx| {
            let drawn = cx
                .background_spawn(async move {
                    // The HTML names images by `src`; the files are kept by path.
                    let by_src = |srcs: &[String]| -> HashMap<String, Arc<[u8]>> {
                        srcs.iter()
                            .filter_map(|src| {
                                let key = match classify(&path, src) {
                                    Source::File(file) => file,
                                    Source::Embedded => src.clone(),
                                    _ => return None,
                                };
                                Some((src.clone(), images.get(&key)?.clone()))
                            })
                            .collect()
                    };
                    let input = |images| html_picture::Input {
                        html: &html,
                        width: HTML_WIDTH,
                        scale,
                        dark: theme.dark,
                        background: theme.background,
                        stylesheet: &theme.stylesheet,
                        images,
                    };
                    let none = HashMap::new();
                    let first = html_picture::render(&input(&none))?;
                    let supplied = by_src(&first.missing);
                    let picture = if supplied.is_empty() {
                        first
                    } else {
                        html_picture::render(&input(&supplied))?
                    };
                    Ok::<_, html_picture::Error>(strips(picture, scale))
                })
                .await;
            this.update(cx, |this, cx| {
                // Swept while it drew: nobody shows it any more.
                let Some(picture) = this.pictures.get_mut(&key) else {
                    return;
                };
                picture.drawing = None;
                let old = match drawn {
                    Ok(drawn) => {
                        picture.failed = None;
                        picture.drawn.replace(Rc::new(drawn))
                    }
                    Err(error) => {
                        picture.failed = Some(format!("{error}"));
                        picture.drawn.take()
                    }
                };
                release(old.map_or_else(Vec::new, |d| d.strips.clone()), cx);
                cx.notify();
            })
            .ok();
        })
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
        let tallest = STRIP_HEIGHT * 4;
        if h > tallest {
            w = scaled(w, tallest, h);
            h = tallest;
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
            bytes: bytes.clone(),
        })
    })
    .ok()
    .flatten()
}

/// The fonts SVG text draws with, read once: the system's, and the app's own
/// faces for `sans-serif` and `monospace`, so text draws even where the
/// system has no fonts.
static SVG_FONTS: LazyLock<Arc<resvg::usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut fonts = resvg::usvg::fontdb::Database::new();
    fonts.load_system_fonts();
    for file in crate::fonts::FILES {
        fonts.load_font_data(file.to_vec());
    }
    fonts.set_sans_serif_family(crate::fonts::SANS);
    fonts.set_monospace_family(crate::fonts::MONO);
    Arc::new(fonts)
});

/// An SVG drawn at twice its size, with its size in CSS pixels. Its links to
/// other files are never followed.
fn rasterize_svg(bytes: &[u8]) -> Option<(image::RgbaImage, u32, u32)> {
    use resvg::{tiny_skia, usvg};
    let options = usvg::Options {
        fontdb: Arc::clone(&SVG_FONTS),
        // What SVG text that names no font draws in; usvg's default, Times
        // New Roman, a Linux desktop often lacks.
        font_family: crate::fonts::SANS.to_owned(),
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
        .min((STRIP_HEIGHT * 4) as f32 / height);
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

/// A picture as textures GPUI can hold, top to bottom.
fn strips(picture: html_picture::Picture, scale: f32) -> Drawn {
    let row = picture.width as usize * 4;
    let mut strips = Vec::new();
    let mut top = 0;
    while top < picture.height {
        let rows = STRIP_HEIGHT.min(picture.height - top);
        let pixels = picture.rgba[top as usize * row..(top + rows) as usize * row].to_vec();
        let mut buffer =
            image::RgbaImage::from_raw(picture.width, rows, pixels).expect("a strip is whole rows");
        // GPUI draws BGRA; the background leaves every pixel opaque.
        for pixel in buffer.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        strips.push(Arc::new(RenderImage::new([image::Frame::new(buffer)])));
        top += rows;
    }
    // Nothing but the background: an opening or closing tag alone.
    let empty = picture.height as f32 / scale < 2.;
    Drawn {
        strips,
        empty,
        width: picture.width as f32 / scale,
        links: picture.links,
        missing: picture.missing,
    }
}

/// The picture, scaled down to fit a narrower column, with its links.
/// `image` `natural` wide at most, keeping `ratio`. Where the column's width
/// is known (Live) the size is set outright: an image's own size would
/// otherwise set its height, leaving a gap around a narrower drawing.
fn sized(image: Img, natural: f32, ratio: f32, width: Option<Pixels>) -> AnyElement {
    match width {
        Some(width) => {
            let shown = natural.min(f32::from(width));
            image.w(px(shown)).h(px(shown / ratio)).into_any_element()
        }
        None => div()
            .w(px(natural))
            .max_w_full()
            .child(image.w_full().aspect_ratio(ratio))
            .into_any_element(),
    }
}

fn picture_element(
    drawn: &Rc<Drawn>,
    id: u64,
    width: Option<Pixels>,
    follow: Follow,
) -> AnyElement {
    let bounds = Rc::new(std::cell::Cell::new(Bounds::<Pixels>::default()));
    let measured = bounds.clone();
    let clicked = drawn.clone();
    let shown = width.map_or(drawn.width, |w| drawn.width.min(f32::from(w)));
    div()
        .id(ElementId::NamedInteger("markdown-html".into(), id))
        .relative()
        .w(px(shown))
        .max_w_full()
        .flex()
        .flex_col()
        .children(drawn.strips.iter().map(|strip| {
            let size = strip.size(0);
            let ratio = size.width.0 as f32 / (size.height.0 as f32).max(1.);
            sized(img(ImageSource::Render(strip.clone())), shown, ratio, width)
        }))
        .child(
            canvas(move |b, _, _| measured.set(b), |_, _, _, _| {})
                .absolute()
                .size_full(),
        )
        .on_click(move |event, _, cx| {
            let ClickEvent::Mouse(click) = event else {
                return;
            };
            let travelled = click.down.position - click.up.position;
            if click.up.button != MouseButton::Left
                || f32::from(travelled.x).hypot(f32::from(travelled.y)) > CLICK_SLOP
            {
                return;
            }
            let b = bounds.get();
            let factor = clicked.width / f32::from(b.size.width).max(1.);
            let x = f32::from(click.up.position.x - b.origin.x) * factor;
            let y = f32::from(click.up.position.y - b.origin.y) * factor;
            if let Some(link) = clicked
                .links
                .iter()
                .find(|l| x >= l.x && x <= l.x + l.width && y >= l.y && y <= l.y + l.height)
            {
                cx.stop_propagation();
                follow(&link.href, cx);
            }
        })
        .into_any_element()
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

/// HTML that could not be drawn, or drew nothing: its source, dim, in a box.
fn raw_html(html: &str, error: Option<&str>, cx: &App) -> AnyElement {
    let (p, _) = super::view::palette(cx);
    div()
        .px(px(12.))
        .py(px(8.))
        .border_1()
        .border_color(p.chrome_hairline)
        .rounded(px(8.))
        .text_color(p.chrome_dim)
        .text_size(px(14.))
        .font_family(fonts::MONO)
        .children(error.map(|error| div().child(error.to_owned())))
        .child(div().child(html.to_owned()))
        .into_any_element()
}

#[cfg(test)]
mod tests;
