// What a chat reply's Markdown is made of, as the phone draws it: blocks
// (paragraph, heading, code, table, list, quote, rule) holding runs of styled
// text. `marked` reads the source; nothing outside this file sees its tokens.

import { Lexer, type MarkedToken, type Token } from "marked";

import { externalLinkTarget } from "../../../ui/externalLinks";

/**
 * One run of text with the styles that apply to it. `href` is set only for a
 * link the phone may open (see `externalLinkTarget`); `file` for a Markdown
 * link to a path on the host, relative to the agent's directory unless
 * absolute; `path` for inline code or a bare `/abs` or `~/` path in the
 * text that could name a file, which is a link once the host says the file
 * is there. Inline code that is a web address alone links to it. Any other
 * link is its label as plain text.
 */
export type ChatInline = {
  text: string;
  strong?: true;
  emphasis?: true;
  strike?: true;
  code?: true;
  href?: string;
  file?: string;
  path?: string;
};

export type ChatAlign = "left" | "center" | "right";

/** `checked` is set for a task item (`- [ ]`, `- [x]`) and absent for any other. */
export type ChatListItem = { checked?: boolean; blocks: ChatBlock[] };

export type ChatCodeBlock = {
  kind: "code";
  /** The first word after the opening fence, or "". */
  language: string;
  text: string;
  /** False for a fence with no closing line yet: a reply still being written. */
  closed: boolean;
};

export type ChatTableBlock = {
  kind: "table";
  align: ChatAlign[];
  /** Per column, the length of its longest cell in characters (see `columnWidth`). */
  chars: number[];
  header: ChatInline[][];
  rows: ChatInline[][][];
};

export type ChatBlock =
  | { kind: "paragraph"; content: ChatInline[] }
  | { kind: "heading"; level: number; content: ChatInline[] }
  | ChatCodeBlock
  | ChatTableBlock
  | { kind: "list"; ordered: boolean; start: number; items: ChatListItem[] }
  | { kind: "quote"; blocks: ChatBlock[] }
  | { kind: "rule" };

type Marks = Omit<ChatInline, "text">;

const NO_MARKS: Marks = {};

// marked leaves character references for an HTML renderer to resolve. These
// are the ones replies use; any other name stays as written.
const ENTITIES = new Map<string, string>([
  ["amp", "&"], ["lt", "<"], ["gt", ">"], ["quot", "\""], ["apos", "'"], ["nbsp", " "],
  ["copy", "©"], ["reg", "®"], ["trade", "™"], ["hellip", "…"], ["mdash", "—"], ["ndash", "–"],
  ["lsquo", "‘"], ["rsquo", "’"], ["ldquo", "“"], ["rdquo", "”"], ["bull", "•"], ["middot", "·"],
  ["larr", "←"], ["rarr", "→"], ["uarr", "↑"], ["darr", "↓"], ["times", "×"], ["deg", "°"],
]);

function decodeEntities(text: string): string {
  if (!text.includes("&")) return text;
  return text.replace(/&(?:#(\d{1,7})|#[xX]([0-9a-fA-F]{1,6})|([a-zA-Z][a-zA-Z0-9]{1,31}));/gu, (whole: string, decimal?: string, hex?: string, name?: string) => {
    if (name !== undefined) return ENTITIES.get(name) ?? whole;
    const code = decimal !== undefined ? Number(decimal) : parseInt(hex!, 16);
    return code > 0 && code <= 0x10ffff && (code < 0xd800 || code > 0xdfff) ? String.fromCodePoint(code) : "�";
  });
}

function sameMarks(a: Marks, b: Marks): boolean {
  return a.strong === b.strong && a.emphasis === b.emphasis && a.strike === b.strike && a.code === b.code && a.href === b.href
    && a.file === b.file && a.path === b.path;
}

function push(out: ChatInline[], text: string, marks: Marks): void {
  if (!text) return;
  const previous = out.at(-1);
  // Each path stays its own run, even next to the same path.
  if (previous && previous.path === undefined && sameMarks(previous, marks)) previous.text += text;
  else out.push({ text, ...marks });
}

/**
 * A bare path where a word starts: `/abs/dir/file` or `~/file`, as an agent
 * writes one in its prose, with any `:line:column`. Not the `/b` of `a/b` or
 * of a URL.
 */
const BARE_PATH = /(^|[\s("'*])((?:~\/|\/)[\p{L}\p{N}/._\-~+@,:]+)/gu;

/** `text` in runs, each bare path that could name a file its own `path` run. */
function pushText(out: ChatInline[], text: string, marks: Marks): void {
  let from = 0;
  for (const match of text.matchAll(BARE_PATH)) {
    // The punctuation that ends a sentence is not the path's.
    const path = match[2]!.replace(/[.,:]+$/u, "");
    const [file] = splitPosition(path);
    // `/tmp` or `/api` alone is no file worth asking about.
    const deep = file.startsWith("~/") || file.slice(1).includes("/");
    if (!deep || !pathLike(path)) continue;
    const start = match.index + match[1]!.length;
    push(out, text.slice(from, start), marks);
    push(out, path, { ...marks, path });
    from = start + path.length;
  }
  push(out, text.slice(from), marks);
}

/** `<br>`, `<br/>`, `<br />`: the one piece of raw HTML replies use, mostly to break a line inside a table cell. */
const LINE_BREAK_TAG = /^<br\s*\/?>$/iu;

/**
 * Flattens marked's nested inline tokens into runs, each carrying every style
 * around it. In a link's or an image's `label`, a path goes where the link
 * does: it is never a path of its own.
 */
function inlines(tokens: Token[] | undefined, marks: Marks = NO_MARKS, out: ChatInline[] = [], label = false): ChatInline[] {
  // A `<br>` at the end of a source line: the line's own end is not a second break.
  let broke = false;
  for (const token of (tokens ?? []) as MarkedToken[]) {
    const afterBreak = broke;
    broke = false;
    switch (token.type) {
      case "strong":
        inlines(token.tokens, { ...marks, strong: true }, out, label);
        break;
      case "em":
        inlines(token.tokens, { ...marks, emphasis: true }, out, label);
        break;
      case "del":
        inlines(token.tokens, { ...marks, strike: true }, out, label);
        break;
      case "codespan": {
        const { text } = token;
        // Only code in single backticks is a link, as on the desktop.
        const single = !label && !token.raw.startsWith("``");
        const href = single && webUrl(text) ? text : undefined;
        const path = single && !href && pathLike(text);
        push(out, text, href ? { ...marks, code: true, href } : path ? { ...marks, code: true, path: text } : { ...marks, code: true });
        break;
      }
      case "br":
        push(out, "\n", marks);
        break;
      case "link":
      case "image": {
        const target = fileTarget(token);
        if (target !== undefined) {
          const file = splitPosition(target)[0];
          const label = token.tokens.map((inner) => inner.raw).join("").trim();
          // A label that is the path itself is shown as the file's name.
          if (!label || label === token.href || label === target || label === file) push(out, fileName(target), { ...marks, file });
          else inlines(token.tokens, { ...marks, file }, out, true);
          break;
        }
        // An image is never loaded: its alt text stands in, as a link to it.
        const href = externalLinkTarget(token.href);
        const inner = href ? { ...marks, href } : marks;
        if (token.tokens.length > 0) inlines(token.tokens, inner, out, true);
        else push(out, token.href, inner);
        break;
      }
      case "escape":
        push(out, token.text, marks);
        break;
      case "text":
        if (token.tokens) {
          inlines(token.tokens, marks, out, label);
        } else {
          const text = token.escaped ? token.text : decodeEntities(token.text);
          const shown = afterBreak && text.startsWith("\n") ? text.slice(1) : text;
          if (label) push(out, shown, marks);
          else pushText(out, shown, marks);
        }
        break;
      case "checkbox":
        break;
      case "html":
        if (LINE_BREAK_TAG.test(token.raw.trim())) {
          push(out, "\n", marks);
          broke = true;
          break;
        }
        // Any other raw HTML is shown as it was written.
        push(out, token.raw, marks);
        break;
      default:
        // Anything marked adds later is shown as it was written.
        push(out, token.raw, marks);
    }
  }
  return out;
}

/** Splits `path:line` or `path:line:column` into the path and that suffix. */
export function splitPosition(path: string): [path: string, position: string] {
  const match = /^(.*?)((?::\d+){1,2})$/su.exec(path);
  return match && match[1] ? [match[1], match[2]!] : [path, ""];
}

/** The file's name, and the line it points at if it does: `a/b/c.rs:12` is `c.rs:12`. */
export function fileName(path: string): string {
  const [file, position] = splitPosition(path);
  return `${file.slice(file.lastIndexOf("/") + 1)}${position}`;
}

/**
 * Inline code that could name a file: one word with a separator in it. The
 * host says whether it does. The same rule as the desktop app's.
 */
export function pathLike(code: string): boolean {
  const [path] = splitPosition(code);
  return path.length <= 512
    && path.includes("/")
    && !path.endsWith("/")
    && !path.includes("//")
    && /\p{L}/u.test(path)
    && /^[\p{L}\p{N}/._\-~+@,]+$/u.test(path);
}

/** Inline code that is a web address and nothing else: the same rule as the desktop app's. */
function webUrl(code: string): boolean {
  return /^https?:\/\/[^\s\p{Cc}<>\\]+$/iu.test(code);
}

/**
 * A Markdown link's target that is a path, without the `#L42` or `?query` a
 * web view would read: no scheme, not an anchor, and a separator or a dot in
 * it, so `src/a.rs`, `Cargo.toml:12`, but not `localhost:3000`.
 */
function fileTarget(token: Token): string | undefined {
  if (token.type !== "link") return undefined;
  const href: string = token.href;
  if (/^file:\/\//iu.test(href)) return fileUrl(href);
  const colon = href.indexOf(":");
  const scheme = colon > 1
    && /^[A-Za-z0-9+.-]+$/u.test(href.slice(0, colon))
    && !/^[\d:]*(?:[#?].*)?$/su.test(href.slice(colon + 1));
  if (scheme || href.startsWith("#") || href.startsWith("//") || /[\u0000-\u001f\u007f]/u.test(href)) return undefined;
  const target = href.replace(/[#?].*$/su, "");
  const [path] = splitPosition(target);
  return path && (path.includes("/") || path.includes(".")) ? target : undefined;
}

/**
 * The local path of a `file:` URL, `file:///abs/path` or
 * `file://localhost/abs/path`, without its `#` or `?`: the same rule as the
 * desktop app's. A file on another machine is no path here.
 */
function fileUrl(href: string): string | undefined {
  const rest = href.slice("file://".length);
  const encoded = (rest.startsWith("localhost") ? rest.slice("localhost".length) : rest).replace(/[#?].*$/su, "");
  let path: string;
  try {
    // A `%` that starts no escape stays as it is.
    path = decodeURIComponent(encoded.replace(/%(?![0-9A-Fa-f]{2})/gu, "%25"));
  } catch {
    return undefined;
  }
  return path.startsWith("/") && path.length > 1 && !/[\u0000-\u001f\u007f]/u.test(path) ? path : undefined;
}

/** The length of a cell's longest line, for sizing its column; a wide character (CJK, emoji) counts as two. */
function cellChars(cell: ChatInline[]): number {
  let longest = 0;
  let count = 0;
  for (const run of cell) {
    for (const character of run.text) {
      count = character === "\n" ? 0 : count + (character.codePointAt(0)! >= 0x2e80 ? 2 : 1);
      longest = Math.max(longest, count);
    }
  }
  return longest;
}

function fenceClosed(raw: string): boolean {
  const open = /^ {0,3}(`{3,}|~{3,})/u.exec(raw)?.[1];
  if (!open) return true;
  const lines = raw.replace(/\n+$/u, "").split("\n");
  const last = lines.at(-1)!.trim();
  return lines.length > 1 && last.startsWith(open) && /^[`~]*$/u.test(last);
}

function paragraph(content: ChatInline[]): ChatBlock | undefined {
  return content.length > 0 ? { kind: "paragraph", content } : undefined;
}

/**
 * Lists and quotes nest this deep at most. A phone has no width left for
 * more, and a view tree hundreds deep does not survive layout; what lies
 * deeper is shown as the text it was written as.
 */
const NESTING_LIMIT = 8;

function block(token: MarkedToken, depth: number): ChatBlock | undefined {
  if ((token.type === "list" || token.type === "blockquote") && depth >= NESTING_LIMIT) {
    return paragraph([{ text: token.raw.replace(/\n+$/u, "") }]);
  }
  switch (token.type) {
    case "space":
    case "def":
    case "checkbox":
      return undefined;
    case "paragraph":
      return paragraph(inlines(token.tokens));
    case "heading":
      return { kind: "heading", level: token.depth, content: inlines(token.tokens) };
    case "code":
      return {
        kind: "code",
        language: token.lang?.trim().split(/\s+/u)[0] ?? "",
        text: token.text,
        closed: token.codeBlockStyle === "indented" || fenceClosed(token.raw),
      };
    case "table": {
      const header = token.header.map((cell) => inlines(cell.tokens));
      const rows = token.rows.map((row) => row.map((cell) => inlines(cell.tokens)));
      return {
        kind: "table",
        align: token.align.map((align) => align ?? "left"),
        chars: header.map((cell, column) => rows.reduce((longest, row) => Math.max(longest, cellChars(row[column] ?? [])), cellChars(cell))),
        header,
        rows,
      };
    }
    case "list":
      return {
        kind: "list",
        ordered: token.ordered,
        start: token.ordered && typeof token.start === "number" ? token.start : 1,
        items: token.items.map((item) => ({ ...(item.task ? { checked: item.checked === true } : {}), blocks: blocks(item.tokens, depth + 1) })),
      };
    case "blockquote":
      return { kind: "quote", blocks: blocks(token.tokens, depth + 1) };
    case "hr":
      return { kind: "rule" };
    case "html": {
      const text = token.text.replace(/\n+$/u, "");
      // Line breaks standing alone between two blocks have no line to break.
      if (/^(?:<br\s*\/?>\s*)+$/iu.test(text)) return undefined;
      return paragraph(text ? [{ text }] : []);
    }
    default:
      // A list item's own line arrives as inline tokens with no paragraph around them.
      return paragraph(inlines([token]));
  }
}

function blocks(tokens: Token[], depth: number): ChatBlock[] {
  const out: ChatBlock[] = [];
  for (const token of tokens as MarkedToken[]) {
    const next = block(token, depth);
    if (next) out.push(next);
  }
  return out;
}

/** One parsed reply, with what each top-level block was read from. */
type Parsed = { blocks: ChatBlock[]; types: string[]; raws: string[]; definitions: string };

/**
 * Reads `source`. The leading top-level blocks whose source is the same as in
 * `earlier` are those same objects again, so a reply that grew by a line
 * re-renders only its last block. Link definitions (`[name]: url`) reach
 * every block, so nothing is kept across a change in them.
 */
function read(source: string, earlier: Parsed | undefined): Parsed {
  try {
    const tokens = Lexer.lex(source, { gfm: true, breaks: false });
    const definitions = JSON.stringify(tokens.links);
    let kept = earlier?.definitions === definitions ? earlier : undefined;
    const parsed: Parsed = { blocks: [], types: [], raws: [], definitions };
    for (const token of tokens as MarkedToken[]) {
      if (token.type === "space" || token.type === "def") continue;
      const at = parsed.blocks.length;
      if (kept && (kept.types[at] !== token.type || kept.raws[at] !== token.raw)) kept = undefined;
      const next = kept ? kept.blocks[at] : block(token, 0);
      if (!next) continue;
      parsed.blocks.push(next);
      parsed.types.push(token.type);
      parsed.raws.push(token.raw);
    }
    return parsed;
  } catch {
    // marked gives up on some input, nesting thousands deep for one. The reply is still shown, as plain text.
    return { blocks: [{ kind: "paragraph", content: [{ text: source }] }], types: [], raws: [], definitions: "" };
  }
}

/** Replies kept parsed, least recently used first. A row scrolled back into view does not parse again. */
const PARSED_LIMIT = 128;
const parsedBySource = new Map<string, Parsed>();
let lastRead: string | undefined;

/**
 * The blocks of a reply. The same `source` returns the same array, and the
 * blocks are shared between calls: treat them as read-only.
 */
export function parseChatMarkdown(source: string): ChatBlock[] {
  const hit = parsedBySource.get(source);
  if (hit) {
    parsedBySource.delete(source);
    parsedBySource.set(source, hit);
    return hit.blocks;
  }
  // A reply being written arrives as its earlier text plus more. The earlier
  // text is not drawn again, so it gives its place to the longer one.
  const earlier = lastRead !== undefined && source.startsWith(lastRead) ? parsedBySource.get(lastRead) : undefined;
  if (earlier) parsedBySource.delete(lastRead!);
  const parsed = read(source, earlier);
  parsedBySource.set(source, parsed);
  lastRead = source;
  if (parsedBySource.size > PARSED_LIMIT) parsedBySource.delete(parsedBySource.keys().next().value!);
  return parsed.blocks;
}

/**
 * The code to draw for a block at the end of a reply that is still being
 * written. The first characters of the closing fence arrive as a last line of
 * code before the fence is complete; that line is left out.
 */
export function streamingCodeText(code: ChatCodeBlock): string {
  return code.closed ? code.text : code.text.replace(/(?:^|\n) {0,3}(?:`+|~+)$/u, "");
}

// Fences an agent puts prose in: a draft message, a commit message, notes.
const PROSE_LANGUAGES = new Set(["", "text", "txt", "plain", "plaintext", "markdown", "md"]);

// A tree or a diagram drawn with box lines: wrapping would break its shape.
const BOX_DRAWING = /[\u2500-\u257F]/u;

/**
 * Whether a code block holds prose, whose lines wrap. Code, and a tree or
 * diagram in a prose fence, keeps each line whole and scrolls sideways.
 */
export function codeWraps(code: ChatCodeBlock): boolean {
  return PROSE_LANGUAGES.has(code.language.toLowerCase()) && !BOX_DRAWING.test(code.text);
}

/** The space on each side of a table cell's text, in dp. */
export const TABLE_CELL_PADDING = 10;
// An average character of the 13 sp table text, with room to spare.
const CHARACTER_WIDTH = 7.5;
const COLUMN_MIN = 56;
const COLUMN_MAX = 220;

/**
 * A table column's width in dp from its longest cell, so every row lines up
 * without measuring text. A cell longer than the widest column wraps.
 */
export function columnWidth(chars: number, fontScale = 1): number {
  return Math.min(COLUMN_MAX, Math.max(COLUMN_MIN, Math.ceil(chars * CHARACTER_WIDTH * fontScale) + 2 * TABLE_CELL_PADDING));
}
