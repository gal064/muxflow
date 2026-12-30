// The images a Markdown page shows from files on the host (design doc §10.3).
//
// The page cannot load them: its CSP allows only `data:` images, so nothing it
// draws can make a request. It names the file images it shows, as written in
// the document; each is read here over the bulk lane, as the viewer reads the
// document, and handed back as a `data:` URL. Web images never get this far:
// the page draws them as links.

import { getConnection, openBulkConnection } from "../../session/connectionManager";
import { toBase64 } from "../terminal/bytes";
import { rooted, type ResolvedRoot } from "./activeRoot";
import { readFile } from "./fileStream";
import { filesStore } from "./filesStore";

/**
 * Larger images are their alt text: the bytes cross the bridge as base64. The
 * host applies this limit before streaming. Check it again before encoding.
 */
export const MAX_MARKDOWN_IMAGE_BYTES = 8 * 1024 * 1024;

const MIME: Record<string, string> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp",
  bmp: "image/bmp",
  svg: "image/svg+xml",
};

/**
 * The path `src` names, against the document at `documentPath`: decoded,
 * without its query or fragment, as the desktop resolves a link, with `.` and
 * `..` taken out, since the host refuses a path that climbs. `null` for
 * anything that is not a plain path, or that climbs above `/`.
 */
export function imagePath(documentPath: string, src: string): string | null {
  if (!src || /^(?:[a-z][a-z\d+.-]*:|\/\/|[?#])/i.test(src)) return null;
  let path: string;
  try {
    path = decodeURIComponent(src.split(/[?#]/)[0] ?? "");
  } catch {
    return null;
  }
  if (!path || /[\u0000-\u001f\u007f]/.test(path)) return null;
  const joined = path.startsWith("/") ? path : documentPath.slice(0, documentPath.lastIndexOf("/") + 1) + path;
  const segments: string[] = [];
  for (const segment of joined.split("/")) {
    if (segment === "..") {
      if (segments.length <= 1) return null;
      segments.pop();
    } else if (segment !== ".") {
      segments.push(segment);
    }
  }
  return segments.join("/");
}

/** An image file's bytes as the `data:` URL the page may draw. */
export function imageDataUrl(path: string, bytes: Uint8Array): string | null {
  const mime = MIME[path.slice(path.lastIndexOf(".") + 1).toLowerCase()];
  return mime ? `data:${mime};base64,${toBase64(bytes)}` : null;
}

/**
 * The image `src` names, read from the host, or `null` to show its alt text.
 * A document opened from a terminal link carries a root for that one file, so
 * its images are read against the pane's own root when the app has one.
 */
export async function readMarkdownImage(
  root: ResolvedRoot,
  documentPath: string,
  src: string,
  signal: AbortSignal,
): Promise<string | null> {
  const path = imagePath(documentPath, src);
  const connection = getConnection();
  if (!path || !connection) return null;
  try {
    const bulk = await openBulkConnection();
    if (signal.aborted) return null;
    const readable = filesStore.getState().roots[root.paneId] ?? root;
    const body = await readFile(bulk.request.bind(bulk), rooted(readable, path), connection.serverIdentity, { maxPreviewBytes: MAX_MARKDOWN_IMAGE_BYTES, signal });
    if (body.kind !== "image" || !body.bytes || body.bytes.byteLength > MAX_MARKDOWN_IMAGE_BYTES) return null;
    return imageDataUrl(path, body.bytes);
  } catch {
    return null;
  }
}
