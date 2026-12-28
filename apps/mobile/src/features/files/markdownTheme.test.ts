// @vitest-environment jsdom

import { expect, it } from "vitest";

it("switches the Markdown page between dark and Black without rerendering", async () => {
  document.body.innerHTML = '<article id="content">unchanged</article>';
  await import("../../../webview/markdown/entry");
  const send = (message: unknown) => window.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(message) }));

  send({ t: "theme", theme: "black" });
  expect(document.documentElement.dataset.theme).toBe("black");
  expect(document.getElementById("content")?.textContent).toBe("unchanged");

  send({ t: "theme", theme: "invalid" });
  expect(document.documentElement.dataset.theme).toBe("black");

  send({ t: "theme", theme: "dark" });
  expect(document.documentElement.dataset.theme).toBe("dark");
});
