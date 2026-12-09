import { describe, expect, it } from "vitest";
import { imageDataUrl, imagePath } from "./markdownImages";

describe("the file a Markdown image names (§10.3)", () => {
  it("resolves against the document, as the desktop does", () => {
    expect(imagePath("/repo/notes/week.md", "shots/a.png")).toBe("/repo/notes/shots/a.png");
    expect(imagePath("/repo/notes/week.md", "../img/b.png")).toBe("/repo/img/b.png");
    expect(imagePath("/repo/notes/week.md", "./x/../../c.png")).toBe("/repo/c.png");
    expect(imagePath("/repo/notes/week.md", "/a/./b/../c.png")).toBe("/a/c.png");
    expect(imagePath("/repo/notes/week.md", "/home/me/c.png")).toBe("/home/me/c.png");
    expect(imagePath("/repo/notes/week.md", "my%20shot.png?raw=1#x")).toBe("/repo/notes/my shot.png");
  });

  it("names no file for an address or a malformed path", () => {
    for (const src of ["https://example.com/a.png", "//example.com/a.png", "file:///etc/passwd", "data:image/png;base64,AA", "#x", "", "bad%E9.png", "a%00.png", "../../../x.png", "/../x.png"]) {
      expect(imagePath("/repo/week.md", src)).toBeNull();
    }
  });

  it("hands an image back as a data URL of its type, and nothing else", () => {
    expect(imageDataUrl("/a/b.PNG", new Uint8Array([1, 2, 3]))).toBe("data:image/png;base64,AQID");
    expect(imageDataUrl("/a/b.svg", new Uint8Array([60]))).toBe("data:image/svg+xml;base64,PA==");
    expect(imageDataUrl("/a/b.txt", new Uint8Array([1]))).toBeNull();
  });
});
