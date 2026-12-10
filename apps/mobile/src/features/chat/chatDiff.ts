// Where an edit row leads, as on the desktop (apps/desktop-gpui/src/chat/open.rs
// and `git::open_file_diff`): a file Git shows uncommitted changes to opens
// its diff, the unstaged changes first, then the staged ones; any other file
// opens in the file viewer. Nothing here talks to a connection.

import { GitChangeKind, GitDiffTarget, type GitDiff, type GitStatusSnapshot } from "../../protocol/gen/envelope_pb";

/** One file's changes, as GIT_DIFF is asked for them. */
export interface DiffPlace {
  repositoryId: string;
  /** Relative to the worktree root. */
  path: string;
  target: GitDiffTarget;
}

/**
 * `path` as the agent named it, made absolute against the chat's folder. A
 * path under `~` has no absolute form here.
 */
export function absoluteEditPath(folder: string, path: string): string | undefined {
  if (path.startsWith("/")) return path;
  if (path.startsWith("~") || folder === "") return undefined;
  return `${folder.replace(/\/+$/, "")}/${path.replace(/^\.\//, "")}`;
}

const utf8 = new TextDecoder("utf-8");

/** The diff of the file at `absolute`, when the status shows it changed and not committed. */
export function diffPlace(status: GitStatusSnapshot | undefined, absolute: string): DiffPlace | undefined {
  const repository = status?.repository;
  if (!status || !repository?.repositoryId) return undefined;
  const root = repository.worktreeRoot.replace(/\/+$/, "");
  if (!absolute.startsWith(`${root}/`)) return undefined;
  const path = absolute.slice(root.length + 1);
  const entry = status.entries.find((candidate) => !candidate.ignored && utf8.decode(candidate.path) === path);
  if (!entry) return undefined;
  const target = entry.worktreeKind !== GitChangeKind.UNSPECIFIED ? GitDiffTarget.UNSTAGED
    : entry.indexKind !== GitChangeKind.UNSPECIFIED ? GitDiffTarget.STAGED
      : undefined;
  return target === undefined ? undefined : { repositoryId: repository.repositoryId, path, target };
}

/** The route's word for a target, and back. */
export function targetParam(target: GitDiffTarget): string {
  return target === GitDiffTarget.STAGED ? "staged" : "unstaged";
}

export function targetFromParam(param: string | undefined): GitDiffTarget {
  return param === "staged" ? GitDiffTarget.STAGED : GitDiffTarget.UNSTAGED;
}

/** One line of a diff as the phone draws it. */
export interface DiffLine {
  kind: "added" | "removed" | "context" | "hunk";
  text: string;
}

/** What the diff screen shows: the lines, or why there are none. */
export type DiffShown = { kind: "lines"; lines: DiffLine[] } | { kind: "message"; message: string };

export const DIFF_COPY = {
  // The desktop's words (apps/desktop-gpui/src/git/model.rs, diff_view.rs).
  binary: "Binary changes cannot be displayed or edited as text.",
  noChanges: (target: GitDiffTarget) => `This file no longer has ${targetParam(target)} changes.`,
  // The desktop reads a diff this large whole over its bulk lane; the phone does not.
  tooLarge: "This diff is too large to show here.",
  // A change with no lines: an empty new file, a mode change, a pure rename.
  // The desktop draws the whole file then; the phone says what Git says.
  noLines: "This change has no lines to show.",
  error: (displayMessage: string) => `Couldn't open this diff: ${displayMessage}`,
} as const;

/**
 * The lines of Git's patch from its first hunk on: the file header above it
 * says what the screen's title says already.
 */
export function diffShown(diff: GitDiff): DiffShown {
  if (diff.binary) return { kind: "message", message: DIFF_COPY.binary };
  if (diff.tooLarge || (diff.patch.length === 0 && diff.hunkCount > 0)) return { kind: "message", message: DIFF_COPY.tooLarge };
  const lines: DiffLine[] = [];
  let inHunk = false;
  for (const text of utf8.decode(diff.patch).replace(/\n$/, "").split("\n")) {
    if (text.startsWith("@@")) {
      inHunk = true;
      lines.push({ kind: "hunk", text });
    } else if (!inHunk) {
      continue;
    } else if (text.startsWith("+")) {
      lines.push({ kind: "added", text });
    } else if (text.startsWith("-")) {
      lines.push({ kind: "removed", text });
    } else if (text.startsWith("diff --git ")) {
      // A second file's header: a patch of one path names one file, but a type change is two.
      inHunk = false;
    } else {
      lines.push({ kind: "context", text });
    }
  }
  if (lines.length > 0) return { kind: "lines", lines };
  return { kind: "message", message: diff.patch.length > 0 ? DIFF_COPY.noLines : DIFF_COPY.noChanges(diff.target) };
}
