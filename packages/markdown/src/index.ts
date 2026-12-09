import DOMPurify from "dompurify";
import { marked } from "marked";

const SAFE_LINK_URL = /^(?:https?:|mailto:|#)/i;
const SAFE_EMBEDDED_IMAGE = /^data:image\/(?:png|gif|jpe?g|webp);base64,[a-z\d+/]+={0,2}$/i;
const WEB_URL = /^https?:/i;
/** The files the host serves as images, by extension. */
const IMAGE_FILE = /\.(?:png|jpe?g|gif|webp|bmp|svg)$/i;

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

export function renderSafeMarkdown(source: string): string {
  const parsed = marked.parse(source, { async: false, gfm: true, breaks: false }) as string;
  const clean = DOMPurify.sanitize(parsed, {
    USE_PROFILES: { html: true },
    FORBID_TAGS: ["style", "iframe", "object", "embed", "form", "input", "button", "svg", "math"],
    // A `srcset` would win over the file image the app reads.
    FORBID_ATTR: ["style", "srcdoc", "srcset"],
  });
  const document = new DOMParser().parseFromString(clean, "text/html");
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
