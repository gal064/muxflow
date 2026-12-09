// @vitest-environment jsdom
//
// `renderSafeMarkdown` is the desktop's function, verbatim (D4). It needs a
// DOM — `DOMParser`, `document` — which is what the WebView gives it on the
// phone and what jsdom gives it here.

import { describe, expect, it } from "vitest";
import { renderSafeMarkdown } from "./markdown";

describe("what the sanitiser strips (§10.3, D4)", () => {
  it("removes scripts and inline event handlers, and turns an embed into a link to it", () => {
    const html = renderSafeMarkdown(
      [
        "<script>window.stolen = 1</script>",
        "<iframe src=\"https://evil.example\" srcdoc=\"<script>x</script>\"></iframe>",
        "<video><source src=\"clip.mp4\"></video>",
        "<object data=\"https://evil.example/o\"></object>",
        "<img src=x onerror=\"alert(1)\">",
      ].join("\n\n"),
    );
    expect(html).not.toContain("<script");
    expect(html).not.toContain("<iframe");
    expect(html).not.toContain("<video");
    expect(html).not.toContain("<object");
    expect(html).not.toContain("srcdoc");
    expect(html).not.toContain("onerror");
    expect(html).toContain('<a href="https://evil.example" rel="noopener noreferrer">https://evil.example</a>');
    expect(html).toContain('href="clip.mp4"');
    expect(html).toContain('href="https://evil.example/o"');
  });

  it("keeps styles and inline SVG, and removes form controls", () => {
    const html = renderSafeMarkdown(
      '<style>.card{color:red}</style>\n\n<div class="card" style="display:flex">x</div>\n\n<svg width="10" height="10"><circle r="4"/></svg>\n\n<form><button>go</button><select></select><textarea></textarea></form>',
    );
    expect(html).toContain("<style>.card{color:red}</style>");
    expect(html).toContain('style="display:flex"');
    expect(html).toContain("<circle");
    expect(html).not.toContain("<form");
    expect(html).not.toContain("<button");
    expect(html).not.toContain("<select");
    expect(html).not.toContain("<textarea");
  });

  it("draws an inline SVG with blank lines inside whole, with its markers", () => {
    const svg = [
      '<div style="padding:4px">',
      '<svg viewBox="0 0 9 9">',
      '  <defs><marker id="tip"><path d="M0,0 L8,3 Z"/></marker></defs>',
      '  <rect x="1"/>',
      "",
      '  <text x="2">−</text>',
      "",
      '      <g id="deep"/>',
      "",
      '  <line marker-end="url(#tip)"/>',
      "</svg>",
      "</div>",
    ].join("\n");
    const page = (markdown: string) =>
      new DOMParser().parseFromString(`<body>${renderSafeMarkdown(markdown)}`, "text/html");
    const whole = page(`Intro\n\n${svg}\n\nAfter`);
    const drawn = whole.querySelector("svg");
    for (const part of ["marker#tip", "rect", "text", "g#deep", 'line[marker-end="url(#tip)"]']) {
      expect(drawn?.querySelector(part), part).not.toBeNull();
    }
    expect(drawn?.querySelector("p, pre")).toBeNull();
    expect([...whole.querySelectorAll("p")].map((p) => p.textContent)).toEqual(["Intro", "After"]);
    // Never closed, or closed only inside a fence: as CommonMark reads it.
    expect(page("<svg>\n\n<text>a</text>").querySelector("svg text")).toBeNull();
    expect(page("<svg>\n\n```\n</svg>\n```").querySelector("pre")).not.toBeNull();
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
