use super::*;

fn input<'a>(html: &'a str, images: &'a HashMap<String, Arc<[u8]>>) -> Input<'a> {
    Input {
        html,
        width: 400.,
        scale: 2.,
        dark: false,
        background: [255, 255, 255, 255],
        stylesheet: "",
        images,
    }
}

fn png() -> Arc<[u8]> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(4, 2, image::Rgba([200, 20, 20, 255]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner().into()
}

#[test]
fn draws_at_the_width_and_scale_it_is_given_and_as_tall_as_the_html() {
    let images = HashMap::new();
    let short = render(&input("<p>one</p>", &images)).unwrap();
    let tall = render(&input("<p>one</p><p>two</p><p>three</p>", &images)).unwrap();
    assert_eq!(short.width, 800);
    assert_eq!(short.rgba.len(), (short.width * short.height * 4) as usize);
    assert!(short.height > 0);
    assert!(tall.height > short.height);
}

#[test]
fn an_embed_becomes_a_link_to_its_address() {
    let images = HashMap::new();
    let picture = render(&input(
        r#"<iframe src="https://www.youtube.com/embed/x"></iframe>
           <video><source src="clip.mp4"></video>"#,
        &images,
    ))
    .unwrap();
    let hrefs: Vec<_> = picture.links.iter().map(|l| l.href.as_str()).collect();
    assert_eq!(hrefs, ["https://www.youtube.com/embed/x", "clip.mp4"]);
    assert!(picture.links.iter().all(|l| l.width > 0. && l.height > 0.));
}

#[test]
fn a_web_image_becomes_a_link_and_a_local_one_without_bytes_is_missing() {
    let images = HashMap::new();
    let picture = render(&input(
        r#"<img src="https://example.com/a.png" alt="logo"><img src="shots/b.png" alt="b">"#,
        &images,
    ))
    .unwrap();
    assert_eq!(picture.links.len(), 1);
    assert_eq!(picture.links[0].href, "https://example.com/a.png");
    assert_eq!(picture.missing, ["shots/b.png"]);
}

#[test]
fn an_image_drawn_from_the_bytes_it_is_given_takes_its_size() {
    let html = r#"<img src="../shots/b.png" width="100" height="50">"#;
    let none = HashMap::new();
    let images = HashMap::from([("../shots/b.png".to_owned(), png())]);
    let without = render(&input(html, &none)).unwrap();
    let with = render(&input(html, &images)).unwrap();
    assert!(with.missing.is_empty());
    assert!(with.height >= 100, "{}", with.height);
    assert!(with.height > without.height);
}

#[test]
fn hostile_html_is_an_error_not_a_crash() {
    let images = HashMap::new();
    let deep = "<div>".repeat(20_000);
    assert_eq!(render(&input(&deep, &images)).unwrap_err(), Error::TooDeep);
    let large = "x".repeat(MAX_HTML_BYTES + 1);
    assert_eq!(
        render(&input(&large, &images)).unwrap_err(),
        Error::TooLarge
    );
    let tall = r#"<div style="height: 20000px"></div>"#;
    assert_eq!(render(&input(tall, &images)).unwrap_err(), Error::TooTall);
}

#[test]
fn nothing_is_requested_but_the_images_it_is_given() {
    // A stylesheet, a font, a background and a script source all come back
    // "not supplied"; the picture still draws.
    let images = HashMap::new();
    let picture = render(&input(
        r#"<link rel="stylesheet" href="https://example.com/a.css">
           <style>@import url(https://example.com/b.css);
           @font-face { font-family: x; src: url(https://example.com/x.woff2) }</style>
           <div style="background: url(/etc/passwd)">text</div>
           <script src="https://example.com/x.js"></script>"#,
        &images,
    ))
    .unwrap();
    assert!(picture.height > 0);
    assert!(picture.missing.is_empty());
}

#[test]
fn sources_that_differ_stay_apart_and_an_iframe_srcdoc_draws_nothing() {
    let images = HashMap::from([("x.png".to_owned(), png())]);
    let picture = render(&input(
        r#"<img src="x.png" width="10"><img src="../x.png" alt="up"><img src="/x.png" alt="root">"#,
        &images,
    ))
    .unwrap();
    assert_eq!(picture.missing, ["../x.png", "/x.png"]);
    let nested = format!(
        r#"<iframe srcdoc="{}"></iframe>"#,
        "&lt;iframe srcdoc=&quot;x&quot;&gt;&lt;/iframe&gt;".repeat(50)
    );
    assert!(render(&input(&nested, &HashMap::new())).is_ok());
}

#[test]
fn inline_svg_draws_at_the_width_of_its_box_with_its_markers() {
    // As agents write diagrams: a styled box, an SVG at 100% of it with blank
    // lines inside, and an arrowhead drawn by a marker.
    let html = r##"<div style="background:#f4f6fa;padding:16px">
<svg viewBox="0 0 200 100" width="100%">
  <defs>
    <marker id="head" markerWidth="10" markerHeight="10" refX="8" refY="3" orient="auto">
      <path d="M0,0 L8,3 L0,6 Z" fill="#ff0000"/>
    </marker>
  </defs>

  <rect x="100" y="0" width="100" height="100" fill="#0000ff"/>

  <line x1="10" y1="50" x2="60" y2="50" stroke="#00ff00" stroke-width="2" marker-end="url(#head)"/>
</svg>
</div>"##;
    let picture = render(&input(html, &HashMap::new())).unwrap();
    // 368 CSS pixels wide inside the padding, so 184 tall and 216 with the
    // padding, at scale 2.
    assert!((420..=460).contains(&picture.height), "{}", picture.height);
    let count = |rgb: [u8; 3]| picture.rgba.chunks(4).filter(|p| p[..3] == rgb).count();
    let blue = count([0, 0, 255]);
    // The rect is half the SVG: about 368 by 368 device pixels.
    assert!(blue > 100_000, "{blue}");
    assert!(count([0, 255, 0]) > 0);
    assert!(count([255, 0, 0]) > 0, "the marker draws");
}

#[test]
fn svg_text_with_no_font_draws_in_sans_serif() {
    let svg = |font: &str| {
        format!(
            r#"<div><svg viewBox="0 0 200 40" width="100%"{font}><text x="4" y="30" font-size="24">Layer 1</text></svg></div>"#
        )
    };
    let images = HashMap::new();
    let draw = |html: String| render(&input(&html, &images)).unwrap().rgba;
    // Only that: which faces differ depends on the fonts the machine has.
    assert_eq!(draw(svg("")), draw(svg(r#" font-family="sans-serif""#)));
}
