import { useCallback, useEffect, useRef, useState, type SetStateAction } from "react";

import type { ChatItem } from "../../protocol/gen/chat_pb";
import { readDraft, writeDraft } from "./drafts";

export interface ReplyDraft {
  /** What the reply field holds. */
  draft: string;
  setDraft: (text: SetStateAction<string>) => void;
  /** Your message being edited, when one is. */
  editing: ChatItem | undefined;
  /** Starts editing `item`: the field takes its text. */
  edit: (item: ChatItem) => void;
  /** Leaves the edit, and puts back what the field held before it. */
  cancelEdit: () => void;
  /** The host removed the target. A refused replacement can be retried as a regular draft. */
  keepReplacement: (target: ChatItem, text: string) => void;
  /** A replacement the host refused after rewinding. Retrying it sends the text literally. */
  replacement: string | undefined;
  /** The edit was sent: the field goes back to the draft from before it. */
  sentEdit: (target: ChatItem) => void;
}

/**
 * The reply field of one chat screen (mobile-chat-mock.html, S5). What is
 * typed is the chat's draft: it is kept while the app runs (`drafts.ts`), so
 * the screen shows it again when it is opened next. Editing an earlier
 * message borrows the field: the draft from before stays the kept one, and
 * comes back when the edit is cancelled.
 *
 * `paneId` is fixed for a screen (the route keys the screen by it).
 */
export function useReplyDraft(serverIdentity: string, paneId: string): ReplyDraft {
  const [draft, setDraft] = useState(() => readDraft(serverIdentity, paneId));
  const [editing, setEditing] = useState<ChatItem | undefined>(undefined);
  const [replacement, setReplacement] = useState<string>();
  const now = useRef({ draft, editing });
  now.current = { draft, editing };
  // What the field held when the edit began.
  const before = useRef("");
  // The tmux server whose chat this screen shows. A screen opened before the
  // phone has connected learns it later; from then on it stays, because a
  // server that replaces it has other chats behind the same pane ids.
  const server = useRef(serverIdentity);
  useEffect(() => {
    if (server.current || !serverIdentity) return;
    server.current = serverIdentity;
    const kept = readDraft(serverIdentity, paneId);
    if (!kept) return;
    // What was typed meanwhile stays; an empty field takes the chat's draft.
    if (now.current.editing) before.current ||= kept;
    else setDraft((current) => current || kept);
  }, [paneId, serverIdentity]);

  // An edit in progress is not a draft.
  useEffect(() => {
    if (!editing) writeDraft(server.current, paneId, draft);
  }, [draft, editing, paneId, serverIdentity]);

  useEffect(() => {
    if (replacement !== undefined && draft.trim() !== replacement) setReplacement(undefined);
  }, [draft, replacement]);

  const edit = useCallback((item: ChatItem) => {
    // Going from one edit to another keeps the draft from before the first.
    if (!now.current.editing) before.current = now.current.draft;
    setReplacement(undefined);
    setEditing(item);
    setDraft(item.text);
  }, []);

  const cancelEdit = useCallback(() => {
    if (!now.current.editing) return;
    setEditing(undefined);
    setDraft(before.current);
    before.current = "";
  }, []);

  const keepReplacement = useCallback((target: ChatItem, text: string) => {
    if (now.current.editing !== target) return;
    setReplacement(text);
    setEditing(undefined);
  }, []);

  const sentEdit = useCallback((target: ChatItem) => {
    if (now.current.editing !== target) return;
    setEditing(undefined);
    setDraft(before.current);
    before.current = "";
  }, []);

  return { draft, setDraft, editing, edit, cancelEdit, keepReplacement, replacement, sentEdit };
}
