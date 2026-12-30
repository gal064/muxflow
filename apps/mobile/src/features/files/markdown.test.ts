// @vitest-environment jsdom
//
// `renderSafeMarkdown` is the desktop's function, verbatim (D4). It needs a
// DOM — `DOMParser`, `document` — which is what the WebView gives it on the
// phone and what jsdom gives it here.

import { describe, expect, it, vi } from "vitest";
import { renderSafeMarkdown } from "./markdown";

describe("what the sanitiser strips (§10.3, D4)", () => {
  it("removes scripts, iframes and inline event handlers", () => {
    const html = renderSafeMarkdown(
      ["<script>window.stolen = 1</script>", "<iframe src=\"https://evil.example\"></iframe>", "<img src=x onerror=\"alert(1)\">"].join("\n\n"),
    );
    expect(html).not.toContain("<script");
    expect(html).not.toContain("<iframe");
    expect(html).not.toContain("onerror");
  });

  it("removes style, form and button elements and style attributes", () => {
    const html = renderSafeMarkdown('<style>body{display:none}</style>\n\n<form><button>go</button></form>\n\n<p style="color:red">x</p>');
    expect(html).not.toContain("<style");
    expect(html).not.toContain("<form");
    expect(html).not.toContain("<button");
    expect(html).not.toContain("style=");
  });

  it("drops a javascript: href but keeps the link text", () => {
    const html = renderSafeMarkdown("[click](javascript:alert(1))");
    expect(html).not.toContain("javascript:");
    expect(html).toContain("click");
  });

  it("never leaves a web image to load: it is a link, or inside a link its label", () => {
    const remote = renderSafeMarkdown('![x](https://evil.example/pixel.png)\n\n<img src="http://evil.example/b.png">');
    expect(remote).not.toContain("<img");
    expect(remote).toContain('<a href="https://evil.example/pixel.png" rel="noopener noreferrer">x (evil.example)</a>');
    expect(remote).toContain(">Image (evil.example)</a>");
    const badge = renderSafeMarkdown("[![build](https://ci.dev/b.svg)](https://ci.dev/run)");
    expect(badge).toBe('<p><a href="https://ci.dev/run" rel="noopener noreferrer">build (ci.dev)</a></p>\n');
  });

  it("keeps an embedded image and marks a file image for the app to read", () => {
    const embedded = renderSafeMarkdown("![x](data:image/png;base64,iVBORw0KGgo=)");
    expect(embedded).toContain('src="data:image/png;base64,iVBORw0KGgo="');
    const forged = renderSafeMarkdown('<img src="data:image/png;base64,iVBORw0KGgo=" data-muxflow-src="../.env">');
    expect(forged).not.toContain("data-muxflow-src");
    const file = renderSafeMarkdown('![shot](img/a.png)\n\n<img src="../b.svg" width="20">');
    expect(file).not.toContain(" src=");
    expect(file).toContain('data-muxflow-src="img/a.png"');
    expect(file).toContain('data-muxflow-src="../b.svg"');
    const picture = renderSafeMarkdown('<picture><source srcset="dark.png"><img src="logo.png" srcset="logo-2x.png 2x"></picture>');
    expect(picture).not.toContain("srcset");
    expect(picture).toContain('data-muxflow-src="logo.png"');
  });

  it("draws any other image as its alt text", () => {
    const html = renderSafeMarkdown('![log](server.log) ![](file:///etc/passwd) ![svg](data:image/svg+xml,%3Csvg%3E)');
    expect(html).not.toContain("<img");
    expect(html).toContain("log");
    expect(html).toContain("svg");
  });
});

describe("what the sanitiser keeps (§9.7 acceptance)", () => {
  it("keeps http(s) and mailto links and marks them noopener", () => {
    const html = renderSafeMarkdown("[docs](https://example.com/a) and [mail](mailto:dev@example.com)");
    expect(html).toContain('href="https://example.com/a"');
    expect(html).toContain('href="mailto:dev@example.com"');
    expect(html).toContain('rel="noopener noreferrer"');
  });

  it("keeps relative links, which RN then declines to open", () => {
    expect(renderSafeMarkdown("[plan](./docs/plan.md)")).toContain('href="./docs/plan.md"');
  });

  it("renders headings, lists, fenced code and GFM tables", () => {
    const html = renderSafeMarkdown(
      [
        "# Title",
        "## Section",
        "- one",
        "- two",
        "```rust",
        "fn main() {}",
        "```",
        "| a | b |",
        "| --- | --- |",
        "| 1 | 2 |",
      ].join("\n"),
    );
    expect(html).toContain("<h1");
    expect(html).toContain("<h2");
    expect(html).toContain("<ul>");
    expect(html).toContain("<pre>");
    expect(html).toContain("language-rust");
    expect(html).toContain("<table>");
    expect(html).toContain("<td>1</td>");
  });

  it("drops the checkbox of a task list, because the shared config forbids <input>", () => {
    // The desktop behaves identically; §9.7's acceptance note reads better than
    // the sanitiser it shares. The list item and its text survive.
    const html = renderSafeMarkdown("- [x] done\n- [ ] todo");
    expect(html).not.toContain("<input");
    expect(html).toContain("done");
    expect(html).toContain("todo");
  });
});

it("requests nearby file images serially and skips images scrolled past", async () => {
  document.body.innerHTML = '<article id="content"></article>';
  const sent: (string | null)[] = [];
  window.ReactNativeWebView = { postMessage: (raw) => {
    const message = JSON.parse(raw);
    if (message.t === "image") sent.push(message.src);
  } };
  let move!: (image: Element, visible: boolean) => void;
  vi.stubGlobal("scrollTo", vi.fn());
  vi.stubGlobal("IntersectionObserver", class {
    constructor(cb: (entries: unknown[], observer: unknown) => void) {
      move = (target, isIntersecting) => cb([{ target, isIntersecting }], this);
    }
    observe() {}
    unobserve() {}
    disconnect() {}
  });
  try {
    await import("../../../webview/markdown/entry");
    const send = (message: unknown) => window.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(message) }));
    send({ t: "render", source: "![one](one.png) ![two](two.png) ![three](three.png)" });
    const images = [...document.images];
    expect(sent).toEqual([]);
    move(images[0]!, true);
    move(images[1]!, true);
    move(images[2]!, true);
    expect(sent).toEqual(["one.png"]);
    move(images[1]!, false);
    move(images[0]!, false);
    expect(sent).toEqual(["one.png", "three.png"]);
    send({ t: "image", src: "one.png", url: null });
    expect(sent).toEqual(["one.png", "three.png"]);
    move(images[2]!, false);
    expect(sent.at(-1)).toBeNull();
    move(images[2]!, true);
    expect(sent.at(-1)).toBe("three.png");
  } finally {
    delete window.ReactNativeWebView;
    vi.unstubAllGlobals();
  }
});
