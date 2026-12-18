import DOMPurify from "dompurify";
import { marked, type Token, type Tokens } from "marked";

const SAFE_LINK_URL = /^(?:https?:|mailto:|#)/i;
const SAFE_EMBEDDED_IMAGE = /^data:image\/(?:png|gif|jpe?g|webp);base64,[a-z\d+/]+={0,2}$/i;
const WEB_URL = /^https?:/i;
/** The files the host serves as images, by extension. */
const IMAGE_FILE = /\.(?:png|jpe?g|gif|webp|bmp|svg)$/i;
/** What a browser would load from elsewhere: each becomes a link to it. */
const EMBEDS = ["iframe", "video", "audio", "object", "embed"];

/**
 * Marks an image the page cannot load itself: a file on the host, which the
 * app reads and hands back as a `data:` URL (the page's CSP allows no other).
 */
export const FILE_IMAGE_ATTRIBUTE = "data-muxflow-src";

/** Embedded raster images only; the whole payload must stay base64. */
export function isEmbeddedMarkdownImage(src: string): boolean {
  return SAFE_EMBEDDED_IMAGE.test(src);
}

/** `example.com` for `https://example.com/a.png`. */
export function urlDomain(url: string): string {
  const rest = url.includes("//") ? url.slice(url.indexOf("//") + 2) : url;
  return rest.split(/[/?#]/)[0] ?? rest;
}

/** Whether `src` names a file the host serves as an image. */
export function isMarkdownFileImage(src: string): boolean {
  return isMarkdownFileLink(src) && IMAGE_FILE.test(src.split(/[?#]/)[0] ?? "");
}

/** File paths are inert links; schemes and network-path references are not. */
export function isMarkdownFileLink(href: string): boolean {
  return href.length > 0 && href.trim() === href
    && !/^(?:[a-z][a-z\d+.-]*:|\/\/|[?#])/i.test(href)
    && !/[\u0000-\u001f\u007f\\]/.test(href);
}

/** How many `<svg>` elements `html` opens and does not close. */
export function openSvgs(html: string): number {
  let open = 0;
  for (const match of html.matchAll(/<(\/?)svg(?=[\s>/]|$)([^>]*)/gi)) {
    if (match[1]) open -= 1;
    else if (!(match[2] ?? "").trimEnd().endsWith("/")) open += 1;
  }
  return open;
}

/**
 * Inline SVG with blank lines inside, drawn whole as a browser would draw the
 * HTML. CommonMark ends an HTML block at the first blank line, so the lines
 * after one parse as paragraphs (or indented code) and the SVG falls apart: a
 * `<p>` inside an `<svg>` closes it. So a top-level HTML block that leaves an
 * `<svg>` open takes the blocks after it, up to the one that closes it; one
 * never closed stays as CommonMark reads it. The desktop does the same
 * (`crates/live-markdown/src/svg.rs`).
 */
function joinSvgs(tokens: Token[]): void {
  for (let i = 0; i < tokens.length; i += 1) {
    const first = tokens[i];
    if (first?.type !== "html") continue;
    let open = openSvgs(first.raw);
    let j = i;
    while (open > 0 && j + 1 < tokens.length) {
      const next = tokens[j + 1]!;
      const indentedCode = next.type === "code" && (next as Tokens.Code).codeBlockStyle === "indented";
      if (!["html", "paragraph", "space"].includes(next.type) && !indentedCode) break;
      j += 1;
      open += openSvgs(next.raw);
    }
    if (j > i && open <= 0) {
      const raw = tokens.slice(i, j + 1).map((token) => token.raw).join("");
      tokens.splice(i, j - i + 1, { type: "html", block: true, pre: false, raw, text: raw });
    }
  }
}

export function renderSafeMarkdown(source: string): string {
  const options = { async: false, gfm: true, breaks: false } as const;
  const tokens = marked.lexer(source, options);
  joinSvgs(tokens);
  const parsed = marked.parser(tokens, options);
  // The sanitiser drops embeds whole; where they had an address, it stays as a link.
  // "<body>" first keeps a leading `<style>` in the body, not the head.
  const raw = new DOMParser().parseFromString(`<body>${parsed}`, "text/html");
  for (const element of raw.querySelectorAll(EMBEDS.join(","))) {
    const src = (element.getAttribute("src") ?? element.getAttribute("data")
      ?? element.querySelector("source[src]")?.getAttribute("src") ?? "").trim();
    element.replaceWith(src ? anchor(raw, src, src) : raw.createTextNode(`[${element.tagName.toLowerCase()}]`));
  }
  // Styles and inline SVG draw as in Obsidian; the page's CSP keeps any URL
  // they name from loading.
  const clean = DOMPurify.sanitize(raw.body.innerHTML, {
    USE_PROFILES: { html: true, svg: true, svgFilters: true },
    FORBID_TAGS: [...EMBEDS, "form", "input", "button", "select", "textarea", "math"],
    // A `srcset` would win over the file image the app reads.
    FORBID_ATTR: ["srcdoc", "srcset"],
    // A `<style>` at the start of a fragment is dropped otherwise.
    FORCE_BODY: true,
  });
  const document = new DOMParser().parseFromString(`<body>${clean}`, "text/html");
  // An embedded image draws; a file image is read by the app; a web image is
  // a link to it (its label alone inside another link); anything else is its
  // alt text.
  for (const image of document.querySelectorAll("img")) {
    const src = image.getAttribute("src")?.trim() ?? "";
    const alt = image.getAttribute("alt")?.trim() ?? "";
    image.removeAttribute(FILE_IMAGE_ATTRIBUTE);
    if (isEmbeddedMarkdownImage(src)) continue;
    if (isMarkdownFileImage(src)) {
      image.setAttribute(FILE_IMAGE_ATTRIBUTE, src);
      image.removeAttribute("src");
      continue;
    }
    if (!WEB_URL.test(src)) {
      image.replaceWith(document.createTextNode(alt));
      continue;
    }
    const label = `${alt || "Image"} (${urlDomain(src)})`;
    image.replaceWith(image.closest("a") ? document.createTextNode(label) : anchor(document, src, label));
  }
  for (const element of document.querySelectorAll<HTMLElement>("[href], [src]")) {
    for (const attribute of ["href", "src"] as const) {
      const value = element.getAttribute(attribute);
      if (value && !(attribute === "href"
        ? SAFE_LINK_URL.test(value) || isMarkdownFileLink(value)
        : isEmbeddedMarkdownImage(value))) element.removeAttribute(attribute);
    }
    if (element.tagName === "A" && element.hasAttribute("href")) {
      element.setAttribute("rel", "noopener noreferrer");
    }
  }
  // WebKitGTK's AT-SPI effectiveRoleName aborts on implicitly inferred table
  // headers. Explicit roles preserve the same semantics and avoid that path.
  for (const table of document.querySelectorAll("table")) {
    let occupiedUntil: number[] = [];
    let group: HTMLElement | null = null;
    for (const row of table.rows) {
      // A rowspan cannot extend into another row group; rowspan=0 means the
      // rest of this group. cellIndex alone ignores cells spanning from above.
      if (row.parentElement !== group) { occupiedUntil = []; group = row.parentElement; }
      let column = 0;
      for (const cell of row.cells) {
        while ((occupiedUntil[column] ?? 0) > row.rowIndex) column += 1;
        const firstColumn = column === 0;
        const end = column + cell.colSpan;
        for (; column < end; column += 1) occupiedUntil[column] = cell.rowSpan ? row.rowIndex + cell.rowSpan : Infinity;
        if (cell.tagName !== "TH" || cell.hasAttribute("role")) continue;
        const scope = cell.getAttribute("scope")?.toLowerCase();
        const rowScope = scope === "row" || scope === "rowgroup";
        const columnScope = scope === "col" || scope === "colgroup";
        const automatic = !rowScope && !columnScope;
        // Match WebKit's implicit orientation: thead/first row are columns;
        // first-column body/footer headers are rows. Other th cells stay cells.
        const isColumn = columnScope || (automatic
          && (group?.tagName === "THEAD" || (group?.tagName !== "TFOOT" && row.rowIndex === 0)));
        const isRow = rowScope || (automatic && firstColumn);
        cell.setAttribute("role", isColumn ? "columnheader" : isRow ? "rowheader" : "cell");
      }
    }
  }
  return document.body.innerHTML;
}

function anchor(document: Document, href: string, text: string): HTMLAnchorElement {
  const link = document.createElement("a");
  link.setAttribute("href", href);
  link.textContent = text;
  return link;
}
