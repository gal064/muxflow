import { create } from "@bufbuild/protobuf";
import { describe, expect, it, vi } from "vitest";

import {
  GitChangeKind,
  GitDiffSchema,
  GitDiffTarget,
  GitStatusSnapshotSchema,
  Operation,
  ResponseSchema,
  type Request,
} from "../../protocol/gen/envelope_pb";
import { absoluteEditPath, DIFF_COPY, diffPlace, diffShown, targetFromParam, targetParam } from "./chatDiff";
import { readDiff } from "./useGitDiff";

const bytes = (text: string) => new TextEncoder().encode(text);

function status(entries: { path: string; index?: GitChangeKind; worktree?: GitChangeKind; ignored?: boolean }[]) {
  return create(GitStatusSnapshotSchema, {
    repository: { repositoryId: "repo-1", worktreeRoot: "/work/repo/" },
    entries: entries.map((entry) => ({ path: bytes(entry.path), indexKind: entry.index ?? GitChangeKind.UNSPECIFIED, worktreeKind: entry.worktree ?? GitChangeKind.UNSPECIFIED, ignored: entry.ignored ?? false })),
    authoritative: true,
  });
}

// The desktop's rules (apps/desktop-gpui/src/chat/open.rs, git/mod.rs `open_file_diff`).
describe("where an edit leads", () => {
  it("makes an edited path absolute against the chat's folder", () => {
    expect(absoluteEditPath("/work/repo/", "/etc/hosts")).toBe("/etc/hosts");
    expect(absoluteEditPath("/work/repo/", "src/lib.rs")).toBe("/work/repo/src/lib.rs");
    expect(absoluteEditPath("/work/repo", "./src/lib.rs")).toBe("/work/repo/src/lib.rs");
    expect(absoluteEditPath("/work/repo", "~/notes.md")).toBeUndefined();
    expect(absoluteEditPath("", "src/lib.rs")).toBeUndefined();
  });

  it("opens the unstaged changes first, then the staged ones, and no diff for a file Git shows unchanged", () => {
    const snapshot = status([
      { path: "src/both.rs", index: GitChangeKind.MODIFIED, worktree: GitChangeKind.MODIFIED },
      { path: "src/staged.rs", index: GitChangeKind.ADDED },
      { path: "src/new.rs", worktree: GitChangeKind.UNTRACKED },
      { path: "build/out.rs", worktree: GitChangeKind.IGNORED, ignored: true },
    ]);
    expect(diffPlace(snapshot, "/work/repo/src/both.rs")).toEqual({ repositoryId: "repo-1", path: "src/both.rs", target: GitDiffTarget.UNSTAGED });
    expect(diffPlace(snapshot, "/work/repo/src/staged.rs")).toEqual({ repositoryId: "repo-1", path: "src/staged.rs", target: GitDiffTarget.STAGED });
    expect(diffPlace(snapshot, "/work/repo/src/new.rs")).toEqual({ repositoryId: "repo-1", path: "src/new.rs", target: GitDiffTarget.UNSTAGED });
    expect(diffPlace(snapshot, "/work/repo/build/out.rs")).toBeUndefined();
    expect(diffPlace(snapshot, "/work/repo/src/clean.rs")).toBeUndefined();
    expect(diffPlace(snapshot, "/elsewhere/src/both.rs")).toBeUndefined();
    expect(diffPlace(undefined, "/work/repo/src/both.rs")).toBeUndefined();
  });

  it("carries its side through the route", () => {
    for (const target of [GitDiffTarget.UNSTAGED, GitDiffTarget.STAGED]) expect(targetFromParam(targetParam(target))).toBe(target);
    expect(targetFromParam(undefined)).toBe(GitDiffTarget.UNSTAGED);
  });
});

describe("a diff as the phone draws it", () => {
  const patch = [
    "diff --git a/src/a.rs b/src/a.rs",
    "index 1111111..2222222 100644",
    "--- a/src/a.rs",
    "+++ b/src/a.rs",
    "@@ -1,3 +1,3 @@ fn main() {",
    " let a = 1;",
    "-let b = 2;",
    "+let b = 3;",
    "\\ No newline at end of file",
    "",
  ].join("\n");

  it("shows the hunks with each line's kind, and not the file header above them", () => {
    expect(diffShown(create(GitDiffSchema, { patch: bytes(patch), hunkCount: 1 }))).toEqual({
      kind: "lines",
      lines: [
        { kind: "hunk", text: "@@ -1,3 +1,3 @@ fn main() {" },
        { kind: "context", text: " let a = 1;" },
        { kind: "removed", text: "-let b = 2;" },
        { kind: "added", text: "+let b = 3;" },
        { kind: "context", text: "\\ No newline at end of file" },
      ],
    });
  });

  it("says why there is nothing to show", () => {
    expect(diffShown(create(GitDiffSchema, { binary: true }))).toEqual({ kind: "message", message: DIFF_COPY.binary });
    expect(diffShown(create(GitDiffSchema, { tooLarge: true }))).toEqual({ kind: "message", message: DIFF_COPY.tooLarge });
    // A patch over what the control lane carries is withheld, its hunks still counted.
    expect(diffShown(create(GitDiffSchema, { hunkCount: 3 }))).toEqual({ kind: "message", message: DIFF_COPY.tooLarge });
    expect(diffShown(create(GitDiffSchema, { target: GitDiffTarget.STAGED }))).toEqual({ kind: "message", message: "This file no longer has staged changes." });
    // Git shows a change, with no lines in it: a mode change.
    const modeOnly = "diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n";
    expect(diffShown(create(GitDiffSchema, { patch: bytes(modeOnly) }))).toEqual({ kind: "message", message: DIFF_COPY.noLines });
  });

  it("reads the diff under the pane's root, in the repository and on the side the row named", async () => {
    const sent: Request[] = [];
    const connection = {
      serverIdentity: "server-a",
      request: vi.fn(async (request: Request) => {
        sent.push(request);
        if (request.operation === Operation.RESOLVE_ACTIVE_ROOT) {
          return create(ResponseSchema, { file: { activeRoot: { root: "/work/repo", rootToken: "file-v2:root", gitWorktree: true } } });
        }
        return create(ResponseSchema, { git: { diff: { patch: bytes(patch), hunkCount: 1 } } });
      }),
    };
    const read = await readDiff(connection, "%7", undefined, { repositoryId: "repo-1", path: "src/a.rs", target: GitDiffTarget.STAGED });
    expect(read.root.root).toBe("/work/repo");
    expect(read.shown.kind).toBe("lines");
    expect(sent.map((request) => request.operation)).toEqual([Operation.RESOLVE_ACTIVE_ROOT, Operation.GIT_DIFF]);
    expect(sent[1]!.git).toMatchObject({ root: "/work/repo", rootToken: "file-v2:root", expectedServerIdentity: "server-a", repositoryId: "repo-1", path: bytes("src/a.rs"), diffTarget: GitDiffTarget.STAGED });
  });
});
