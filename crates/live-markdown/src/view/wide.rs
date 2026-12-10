//! A table is drawn as wide as its text, out past the column to the page's
//! gutters, so a table with many columns wraps its cells no more than the
//! page makes it. It is never narrower than the column, and is centred on it.
//!
//! A table wider than the page wraps its cells to fit it. One too wide for
//! the page even at gpui-base's floors scrolls sideways, as Tauri's does
//! (`overflow-x: auto`). gpui-base wraps a table's columns down to a floor of
//! `min(content, 4rem)` each and clips what is left over. Live draws a table
//! that would be clipped at the width of those floors and moves it sideways
//! inside the page. gpui-base's own scrolling table is not used: it keeps
//! its scroll position to itself, so the caret's cell could not be kept in
//! view, and it starts to scroll at 160 px columns.
//!
//! A scrolled table's columns stay as wide as their longest word, as Tauri's
//! do: gpui-base grows every column alike from its floor, so the table is
//! drawn just wide enough for the column with the longest word to reach it.
//!
//! Each table's scroll is kept in `LiveDoc`, by where the table starts.

use gpui_kit::*;

use crate::projection::{Leaf, Projection, Style};

/// gpui-base's table metrics (`render_table`): the least width it measures
/// a cell at, a cell's horizontal padding, the divider after every column
/// but the last, and the frame's border on either side.
const CELL_MIN: f32 = 48.;
const CELL_PAD: f32 = 24.;
const DIVIDER: f32 = 1.;
const BORDER: f32 = 1.;

/// How a table is drawn.
pub(super) struct Measured {
    /// Its frame's width: as wide as its text, within `column..=page`.
    pub(super) width: Pixels,
    /// Set when the table is too wide for the page even at its floors.
    pub(super) wide: Option<Wide>,
}

/// A table drawn wider than its frame, which scrolls it.
pub(super) struct Wide {
    /// Where the table is drawn: its frame's whole width.
    pub(super) track: Pixels,
    /// Each column from the line before it to the line after it, from the
    /// frame's left edge.
    pub(super) columns: Vec<(Pixels, Pixels)>,
}

/// The table with these rows of leaves, drawn in a column `column` wide on
/// a page `page` wide: as wide as its text within those, and scrolled when
/// its columns' floors, as gpui-base lays them out, are wider than the page.
pub(super) fn measure(
    p: &Projection,
    rows: &[Vec<usize>],
    column: Pixels,
    page: Pixels,
    window: &mut Window,
    cx: &App,
) -> Measured {
    let Some(count) = rows.iter().map(Vec::len).max() else {
        return Measured {
            width: column,
            wide: None,
        };
    };
    let rem = window.rem_size();
    let floor = f32::from(rems(4.).to_pixels(rem));
    let divider = |col: usize| if col + 1 < count { DIVIDER } else { 0. };
    // As gpui-base's `TableTextStyles`: the header row in the head's weight.
    let body = window.text_style();
    let mut head = body.clone();
    head.font_weight = FontWeight::SEMIBOLD;
    // gpui-base draws a table a step denser than the body.
    let size = px(super::FONT_SIZE * 14. / 15.);
    let mono = base::Theme::global(cx).tokens.typography.mono;
    let style = |row: usize| if row == 0 { &head } else { &body };
    let mut widths = vec![CELL_MIN; count];
    for (row, leaves) in rows.iter().enumerate() {
        for (col, &leaf) in leaves.iter().enumerate() {
            let text = text_width(&p.leaves[leaf], style(row), size, &mono, window, false);
            widths[col] = widths[col].max(text + CELL_PAD + divider(col));
        }
    }
    // Rounded up to device pixels, as gpui-base rounds them.
    let scale = window.scale_factor();
    let ceil = |w: f32| (w * scale).ceil() / scale;
    // Every column at its widest, where gpui-base wraps none of its text.
    let natural = BORDER * 2.
        + (widths.iter().enumerate())
            .map(|(col, &w)| ceil(w - divider(col)) + divider(col))
            .sum::<f32>();
    let avail = px(natural).min(page).max(column);
    // No floor is wider than 4rem: a table whose floors fit is squeezed.
    if count as f32 * floor + 2. * BORDER <= f32::from(avail) {
        return Measured {
            width: avail,
            wide: None,
        };
    }
    let mut word = 0f32;
    for (row, leaves) in rows.iter().enumerate() {
        for &leaf in leaves {
            let longest = text_width(&p.leaves[leaf], style(row), size, &mono, window, true);
            word = word.max(longest + CELL_PAD);
        }
    }
    // And the space after the word, which would otherwise start the next
    // line rather than end this one.
    let space = window
        .text_system()
        .layout_line(" ", size, &[body.to_run(1)], None);
    let word = ceil(word + f32::from(space.width));
    let mut x = BORDER;
    let mut columns = Vec::with_capacity(count);
    for (col, &w) in widths.iter().enumerate() {
        let max = ceil(w - divider(col));
        let cell = word.clamp(ceil(w.min(floor) - divider(col)).min(max), max);
        columns.push((px(x - 1.), px(x + cell + 1.)));
        x += cell + divider(col);
    }
    let track = px(x + BORDER);
    Measured {
        width: avail,
        wide: (track > avail).then_some(Wide { track, columns }),
    }
}

/// The widest line of a cell, trimmed, as gpui-base measures it: bold and
/// italic runs in their faces, inline code in the mono face at 7/8 of the
/// size with 4px either side. With `words`, the widest word.
fn text_width(
    leaf: &Leaf,
    style: &TextStyle,
    size: Pixels,
    mono: &SharedString,
    window: &Window,
    words: bool,
) -> f32 {
    let has = |run: &[usize], what: fn(&Style) -> bool| {
        (leaf.marks.iter()).any(|(r, s)| what(s) && r.start <= run[0] && r.end >= run[1])
    };
    let mut widest = 0f32;
    let mut start = 0;
    for line in (leaf.text).split(|c| c == '\n' || (words && (c == ' ' || c == '\t'))) {
        let from = start + (line.len() - line.trim_start().len());
        start += line.len() + 1;
        let to = from + line.trim().len();
        let mut cuts = vec![from, to];
        cuts.extend(
            (leaf.marks.iter())
                .flat_map(|(r, _)| [r.start, r.end])
                .filter(|&at| at > from && at < to),
        );
        cuts.sort_unstable();
        cuts.dedup();
        // A stretch of code, or of the rest, at a time: each has its size.
        let runs: Vec<&[usize]> = cuts.windows(2).collect();
        let mut width = 0f32;
        let mut i = 0;
        while i < runs.len() {
            let code = has(runs[i], |s| s.code);
            let n = (runs[i..].iter())
                .take_while(|run| has(run, |s| s.code) == code)
                .count();
            let stretch = &runs[i..i + n];
            i += n;
            let text = &leaf.text[stretch[0][0]..stretch[n - 1][1]];
            let shaped: Vec<TextRun> = (stretch.iter())
                .map(|run| {
                    let mut out = style.to_run(run[1] - run[0]);
                    if has(run, |s| s.bold) {
                        out.font.weight = FontWeight::BOLD;
                    }
                    if has(run, |s| s.italic) {
                        out.font.style = FontStyle::Italic;
                    }
                    if code {
                        out.font.family = mono.clone();
                    }
                    out
                })
                .collect();
            let (size, pad) = if code { (size * 0.875, 8.) } else { (size, 0.) };
            let line = window.text_system().layout_line(text, size, &shaped, None);
            width += pad + f32::from(line.width);
        }
        widest = widest.max(width);
    }
    widest
}
