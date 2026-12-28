import { expect, it } from "vitest";

import { markdownDocument } from "./markdownDocument";

it("puts the selected theme in the initial Markdown document", () => {
  expect(markdownDocument("dark")).toContain('<html lang="en" data-theme="dark">');
  const black = markdownDocument("black");
  expect(black).toContain('<html lang="en" data-theme="black">');
  expect(black).not.toContain('data-theme="dark"');
});
