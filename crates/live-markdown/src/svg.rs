//! Inline SVG with blank lines inside, drawn whole as a browser would draw the
//! HTML. CommonMark ends an HTML block at the first blank line, so the lines
//! after one parse as paragraphs (or indented code) and the SVG falls apart:
//! a `<p>` inside an `<svg>` closes it. Agents space their SVG out this way,
//! so a top-level HTML block that leaves an `<svg>` open takes the blocks
//! after it, up to the one that closes it. The phone's Markdown view does the
//! same (`packages/markdown`).

use markdown::mdast::{Html, Node};
use markdown::unist::Position;

/// How many `<svg>` elements `html` opens and does not close.
pub(crate) fn open_svgs(html: &str) -> isize {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let ends_name = |at: usize| {
        bytes
            .get(at)
            .is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'))
    };
    let mut open = 0;
    for (at, _) in lower.match_indices("<svg") {
        if !ends_name(at + 4) {
            continue;
        }
        let tag = &lower[at..lower[at..].find('>').map_or(lower.len(), |end| at + end)];
        if !tag.ends_with('/') {
            open += 1;
        }
    }
    for (at, _) in lower.match_indices("</svg") {
        if ends_name(at + 5) {
            open -= 1;
        }
    }
    open
}

/// A top-level HTML block that leaves an `<svg>` open: what [`join`] could not
/// close.
pub(crate) fn opens(node: &Node) -> bool {
    matches!(node, Node::Html(html) if open_svgs(&html.value) > 0)
}

/// Whether [`join`] may take `node`, whose source is `text`: what an SVG's
/// lines parse as (HTML, paragraphs, indented code), never a fence.
pub(crate) fn joins(node: &Node, text: &str) -> bool {
    let fenced = text.trim_start().starts_with("```") || text.trim_start().starts_with("~~~");
    matches!(node, Node::Html(_) | Node::Paragraph(_)) || matches!(node, Node::Code(_)) && !fenced
}

/// Joins each top-level HTML block that leaves an `<svg>` open with the
/// blocks after it that it [`joins`], up to the one that closes it. An SVG
/// never closed stays as CommonMark reads it.
pub(crate) fn join(ast: &mut Node, src: &str) {
    let Some(nodes) = ast.children_mut() else {
        return;
    };
    let span = |node: &Node| {
        let p = node
            .position()
            .expect("parser positions are always present");
        p.start.offset..p.end.offset
    };
    let mut i = 0;
    while i < nodes.len() {
        let Node::Html(html) = &nodes[i] else {
            i += 1;
            continue;
        };
        let mut open = open_svgs(&html.value);
        let mut j = i;
        while open > 0 && j + 1 < nodes.len() {
            j += 1;
            let text = &src[span(&nodes[j])];
            if !joins(&nodes[j], text) {
                break;
            }
            open += open_svgs(text);
        }
        if j > i && open <= 0 {
            let start = nodes[i].position().expect("positioned").start.clone();
            let end = nodes[j].position().expect("positioned").end.clone();
            let joined = Node::Html(Html {
                value: src[start.offset..end.offset].to_string(),
                position: Some(Position { start, end }),
            });
            nodes.splice(i..=j, [joined]);
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::parse;

    fn kinds(src: &str) -> Vec<String> {
        parse(src)
            .children()
            .unwrap()
            .iter()
            .map(|n| match n {
                Node::Html(h) => format!("html:{}", h.value),
                Node::Paragraph(_) => "p".into(),
                Node::Code(_) => "code".into(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn counts_svgs_left_open() {
        assert_eq!(open_svgs("<div>\n<SVG viewBox=\"0 0 1 1\">"), 1);
        assert_eq!(open_svgs("<svg><svg></svg>"), 1);
        assert_eq!(open_svgs("<svg>\n</svg>"), 0);
        assert_eq!(open_svgs("<svg width=\"1\"/>"), 0);
        assert_eq!(open_svgs("<svgx> </svgy>"), 0);
        assert_eq!(open_svgs("</svg>"), -1);
    }

    #[test]
    fn an_svg_with_blank_lines_is_one_html_block() {
        let svg = "<div style=\"padding:4px\">\n<svg viewBox=\"0 0 9 9\">\n  <rect/>\n\n  \
            <text x=\"1\">−</text>\n\n      <g/>\n\n  <rect/>\n</svg>\n</div>";
        let src = format!("Intro\n\n{svg}\n\nAfter\n");
        assert_eq!(
            kinds(&src),
            ["p".to_string(), format!("html:{svg}"), "p".into()]
        );
        let at = src.find("<div").unwrap();
        let p = parse(&src).children().unwrap()[1]
            .position()
            .unwrap()
            .clone();
        assert_eq!((p.start.offset, p.end.offset), (at, at + svg.len()));
        assert_eq!((p.start.line, p.end.line), (3, 13));
    }

    #[test]
    fn an_svg_never_closed_or_closed_past_a_fence_parses_as_commonmark() {
        assert_eq!(kinds("<svg>\n\n<text>a</text>\n"), ["html:<svg>", "p"]);
        assert_eq!(kinds("<svg>\n\n```\n</svg>\n```\n"), ["html:<svg>", "code"]);
        assert_eq!(kinds("<svg/>\n\n<text>a</text>\n"), ["html:<svg/>", "p"]);
        // Not at the top level: as a list item or a quote draws it today.
        assert_eq!(kinds("> <svg>\n>\n> </svg>\n").len(), 1);
    }
}
