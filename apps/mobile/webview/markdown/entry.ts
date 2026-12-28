// The Markdown WebView page (design doc §10.3).
//
// This file is bundled by `scripts/build-webview.mjs` (esbuild, IIFE) together
// with `marked` and `DOMPurify`, inlined into `index.html`, and emitted as a
// TypeScript module the app imports. It never loads anything over the network:
// the WebView is handed the whole document as a string.
//
// Message contract, JSON over `postMessage`:
//
//   RN → page   { t: "render", source }   render Markdown into the body
//   RN → page   { t: "theme", theme }     switch between dark and Black
//   page → RN   { t: "ready" }            the page is listening
//   page → RN   { t: "link", href }       a link was tapped; RN decides
//   page → RN   { t: "image", src }       first nearby file, or null to cancel
//   RN → page   { t: "image", src, url }  one of them as a `data:` URL, or
//                                         `null` to show its alt text

import { FILE_IMAGE_ATTRIBUTE, renderSafeMarkdown } from "../../src/features/files/markdown";

declare global {
  interface Window {
    ReactNativeWebView?: { postMessage(message: string): void };
  }
}

type Outbound = { t: "ready" } | { t: "link"; href: string } | { t: "image"; src: string | null };

function post(message: Outbound): void {
  window.ReactNativeWebView?.postMessage(JSON.stringify(message));
}

// The app sends the document more than once, in case one is lost; drawing it
// again would read its images again.
let shown: string | undefined;
let observer: IntersectionObserver | undefined;
const nearby = new Set<Element>();
let loading: string | undefined;

// Keep one request while any copy of that image is nearby. A new source
// replaces the previous read, and an empty viewport cancels it.
function readNext(): void {
  let next: string | undefined;
  for (const image of nearby) {
    const src = image.getAttribute(FILE_IMAGE_ATTRIBUTE);
    if (!src) continue;
    if (src === loading) return;
    next ??= src;
  }
  if (next === loading) return;
  loading = next;
  post({ t: "image", src: next ?? null });
}

function applyTheme(theme: unknown): void {
  if (theme !== "dark" && theme !== "black") return;
  document.documentElement.dataset.theme = theme;
}

function render(source: string): void {
  const article = document.getElementById("content");
  if (!article || source === shown) return;
  shown = source;
  article.innerHTML = renderSafeMarkdown(source);
  window.scrollTo(0, 0);
  observer?.disconnect();
  nearby.clear();
  loading = undefined;
  observer = new IntersectionObserver((entries, current) => {
    if (current !== observer) return;
    for (const entry of entries) {
      if (entry.isIntersecting) nearby.add(entry.target);
      else nearby.delete(entry.target);
    }
    readNext();
  }, { rootMargin: "240px 0px" });
  for (const image of fileImages()) observer.observe(image);
}

function fileImages(): HTMLImageElement[] {
  return [...document.querySelectorAll<HTMLImageElement>(`img[${FILE_IMAGE_ATTRIBUTE}]`)];
}

/** Only an image `data:` URL may stand in; the CSP refuses any other. */
function showImage(src: string, url: unknown): void {
  for (const image of fileImages()) {
    if (image.getAttribute(FILE_IMAGE_ATTRIBUTE) !== src) continue;
    observer?.unobserve(image);
    nearby.delete(image);
    image.removeAttribute(FILE_IMAGE_ATTRIBUTE);
    if (typeof url === "string" && url.startsWith("data:image/")) image.src = url;
    else image.replaceWith(document.createTextNode(image.getAttribute("alt") ?? ""));
  }
  if (loading === src) {
    loading = undefined;
    readNext();
  }
}

function handle(data: unknown): void {
  if (typeof data !== "string") return;
  let message: { t?: unknown; source?: unknown; src?: unknown; url?: unknown; theme?: unknown };
  try {
    message = JSON.parse(data) as typeof message;
  } catch {
    return;
  }
  if (message.t === "theme") applyTheme(message.theme);
  if (message.t === "render" && typeof message.source === "string") render(message.source);
  if (message.t === "image" && typeof message.src === "string") showImage(message.src, message.url);
}

// react-native-webview delivers `postMessage` on `document` on Android and on
// `window` on iOS; listening on both is the documented way to be portable.
document.addEventListener("message", (event) => handle((event as MessageEvent).data));
window.addEventListener("message", (event) => handle(event.data));

// Every link is decided by RN (§10.3): http(s) and mailto open in the system
// browser, everything else — including relative links into the repository —
// does nothing.
document.addEventListener("click", (event) => {
  const target = event.target;
  const anchor = target instanceof Element ? target.closest("a[href]") : null;
  if (!anchor) return;
  event.preventDefault();
  post({ t: "link", href: anchor.getAttribute("href") ?? "" });
});

post({ t: "ready" });
