use super::*;

const PIXEL: &str = "iVBORw0KGgo=";

#[test]
fn embedded_rasters_and_files_load_web_images_are_links_and_the_rest_is_alt_text() {
    let doc = "/repo/notes/week.md";
    for src in [
        format!("data:image/png;base64,{PIXEL}"),
        "data:image/png;base64,iVBORw0KGgo".to_owned(),
        format!("data:image/JPEG;base64,{PIXEL}"),
        format!("data:image/jpg;base64,{PIXEL}"),
        format!("data:image/gif;base64,{PIXEL}"),
        format!("data:image/webp;base64,{PIXEL}"),
    ] {
        assert_eq!(classify(doc, &src), Source::Embedded, "{src}");
        assert!(embedded_bytes(&src).is_some(), "{src}");
    }
    for (src, path) in [
        ("shots/a.png", "/repo/notes/shots/a.png"),
        // The host refuses a path that climbs.
        ("../img/b.png", "/repo/img/b.png"),
        ("./x/../../c.png", "/repo/c.png"),
        ("/a/./b/../c.png", "/a/c.png"),
        ("/home/me/c.png", "/home/me/c.png"),
        ("my%20shot.png", "/repo/notes/my shot.png"),
    ] {
        assert_eq!(classify(doc, src), Source::File(path.into()), "{src}");
    }
    for src in [
        "https://tracker.invalid/pixel.png",
        "http://tracker.invalid/pixel.png",
    ] {
        assert_eq!(classify(doc, src), Source::Web(src.into()));
    }
    for src in [
        "file:///etc/passwd",
        "//tracker.invalid/pixel.png",
        "mailto:a@b",
        "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=",
        "data:image/svg+xml,%3Csvg%3E%3C/svg%3E",
        "data:text/html;base64,PGI+",
        // A payload that stops being base64 can smuggle a second URL.
        "data:image/png;base64,AAAA(\"),url(\"https://example.invalid/x\")/*)",
        "data:image/png;base64,AAAA\"),url(\"https://tracker.invalid/pixel.png",
        "data:image/png;base64,AAAA\\evil",
        "data:image/png;base64,AAAA&#34;),url(https://tracker.invalid/pixel.png)",
        "data:image/png;base64,AAAA\n",
        "data:image/png;base64,***",
        "",
        "../../../x.png",
        "/../x.png",
    ] {
        assert_eq!(classify(doc, src), Source::Other, "{src}");
    }
}

#[test]
fn a_web_image_is_labelled_with_its_alt_text_and_domain() {
    assert_eq!(
        web_label("logo", "https://example.com/a.png?x=1"),
        "logo (example.com)"
    );
    assert_eq!(web_label(" ", "http://cdn.dev"), "Image (cdn.dev)");
}

#[test]
fn a_decoded_image_keeps_its_size_and_fits_the_column() {
    let encode = |w, h| -> Arc<[u8]> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(w, h)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner().into()
    };
    let small = decode(encode(40, 20), false).unwrap();
    assert_eq!((small.width, small.height), (40., 20.));
    assert_eq!(small.image.size(0).width.0, 40);
    let wide = decode(encode(3000, 1000), false).unwrap();
    assert_eq!((wide.width, wide.height), (3000., 1000.));
    assert_eq!(wide.image.size(0).width.0, IMAGE_MAX_WIDTH as i32);
    assert_eq!(wide.image.size(0).height.0, 480);
    assert!(decode(Arc::from(&b"not an image"[..]), false).is_none());
    let bmp = {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(3, 2)
            .write_to(&mut out, image::ImageFormat::Bmp)
            .unwrap();
        Arc::from(out.into_inner())
    };
    assert_eq!(decode(bmp, false).unwrap().width, 3.);
}

#[test]
fn a_tall_picture_is_cut_into_strips_gpui_can_hold() {
    let picture = html_picture::Picture {
        rgba: vec![255; 10 * (STRIP_HEIGHT as usize * 2 + 7) * 4],
        width: 10,
        height: STRIP_HEIGHT * 2 + 7,
        links: Vec::new(),
        missing: Vec::new(),
    };
    let drawn = strips(picture, 2.);
    assert!(!drawn.empty);
    let heights: Vec<_> = drawn.strips.iter().map(|s| s.size(0).height.0).collect();
    assert_eq!(heights, [STRIP_HEIGHT as i32, STRIP_HEIGHT as i32, 7]);
    assert_eq!(drawn.width, 5.);
}

#[test]
fn an_svg_draws_at_twice_its_size_and_never_reads_the_files_it_names() {
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="30" height="10">
        <rect width="30" height="10" fill="red"/>
        <image href="/etc/hostname" width="5" height="5"/>
        <image xlink:href="file:///etc/passwd" width="5" height="5"/>
    </svg>"#;
    let decoded = decode(Arc::from(&svg[..]), true).unwrap();
    assert_eq!((decoded.width, decoded.height), (30., 10.));
    assert_eq!(decoded.image.size(0).width.0, 60);
}

#[test]
fn only_files_the_host_serves_as_images_are_read() {
    for path in [
        "/a/b.png", "/a/B.JPG", "c.jpeg", "d.gif", "e.webp", "f.bmp", "g.svg",
    ] {
        assert!(is_image_path(path), "{path}");
    }
    for path in [
        "/var/log/server.log",
        "data.csv",
        "shot.pn",
        "noext",
        "/a.png/b",
    ] {
        assert!(!is_image_path(path), "{path}");
    }
}

#[test]
fn an_svg_file_draws_its_text() {
    // The app's own faces, so text draws even on a machine with no fonts.
    for family in [crate::fonts::SANS, crate::fonts::MONO] {
        assert!(
            SVG_FONTS
                .faces()
                .any(|face| face.families.iter().any(|(name, _)| name == family)),
            "{family}"
        );
    }
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 30"><text x="2" y="22" font-size="20">Layer 1</text></svg>"#;
    let (image, width, height) = rasterize_svg(svg).unwrap();
    assert_eq!((width, height), (120, 30));
    let inked = image.pixels().filter(|p| p[3] > 0).count();
    assert!(inked > 200, "{inked}");
}
