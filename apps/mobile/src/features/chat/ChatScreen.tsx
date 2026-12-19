import type { MessageInitShape } from "@bufbuild/protobuf";
import { useFocusEffect, useIsFocused, useRouter } from "expo-router";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { StyleSheet } from "react-native";
import Animated from "react-native-reanimated";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { useStore } from "zustand";

import { ChatConnection, ChatTurnState, type ChatCommand, type ChatItem, type ChatOptionsSchema } from "../../protocol/gen/chat_pb";
import { paneIsTerminal } from "../../navigation/paneRoute";
import { toRouteParam } from "../../navigation/routeParams";
import { toast } from "../../session/connectionManager";
import { colors } from "../../ui/tokens";
import { useSession } from "../../ui/hooks";
import { useKeyboardPadding } from "../../ui/useKeyboardPadding";
import { markState } from "../agents/agentListModel";
import { agentForPane, agentTitle } from "../agents/agentViews";
import { ConnectionStrip } from "../hosts/ConnectionStrip";
import { notificationAttention } from "../notifications/attention";
import { waitForPane } from "../terminal/WorkspaceActionsSheet";
import { attachDeps, chatImages } from "./attach/attachRuntime";
import { filesRefusal, filesState, waitingSend, waitingSendNow, type WaitingSend } from "./attach/attachState";
import { ChatImagesContext } from "./attach/chatImages";
import { targetParam } from "./chatDiff";
import { chatFileLinks } from "./chatFileLinks";
import { ChatFilesContext } from "./markdown/ChatMarkdown";
import { sendWithFiles, useAttachments } from "./attach/useAttachments";
import { EDIT_STARTING, sideQuestion, slashMatches, stopAction, turnOf, withDictation, withPickedCommand } from "./chatModel";
import { chatClient, chatStore, setVoiceMode } from "./chatRuntime";
import { refusalText } from "./refusals";
import { ChatView } from "./ui/ChatView";
import type { PendingAnswer } from "./ui/PendingCard";
import { useChatVoice } from "./useChatVoice";
import { useFork } from "./useFork";
import { useGitDetails } from "./useGitDetails";
import { usePaneActions } from "../agents/ui/PaneActions";
import { useReplyDraft } from "./useReplyDraft";

const FORK_PANE_WAIT_MS = 3_000;
/** A Stop the host has not answered, with the turn still working, is Stop again after this long. */
const STOP_WAIT_MS = 10_000;
/** After Send now, Stop stays off this long once the message is read: a double tap does not stop the turn. */
const SEND_NOW_SETTLE_MS = 1_000;

export interface ChatScreenProps {
  paneId: string;
  sessionId: string;
  /** Opened from an agent's Talk: start in voice mode. */
  startInVoice?: boolean;
}

/** A chat pane on the phone (docs/design/chat-plan.md §5 F). */
export function ChatScreen({ paneId, sessionId, startInVoice }: ChatScreenProps) {
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const keyboardPadding = useKeyboardPadding(paneId);
  useLayoutEffect(() => chatClient.acquire(paneId), [paneId]);
  useEffect(() => {
    if (startInVoice) setVoiceMode(paneId, true);
  }, [paneId, startInVoice]);

  const pane = useStore(chatStore, (s) => s.panes[paneId]) ?? chatClient.preview(paneId);
  const voiceMode = useStore(chatStore, (s) => s.voiceMode[paneId] === true);
  const connected = useSession((s) => s.connection.state === "connected");
  const serverIdentity = useSession((s) => s.serverIdentity);
  const hostLabel = useSession((s) => s.connection.host?.label || s.connection.host?.host || "");
  const folder = useSession((s) => s.panes[paneId]?.currentPath ?? "");
  const fileLinks = useMemo(() => chatFileLinks(serverIdentity, paneId, folder, (resolved) => router.push({
    pathname: "/file/[paneId]",
    params: { paneId: toRouteParam(paneId), path: toRouteParam(resolved.path), name: toRouteParam(resolved.name) },
  }), (place) => router.push({
    pathname: "/diff/[paneId]",
    params: { paneId: toRouteParam(paneId), repo: toRouteParam(place.repositoryId), path: toRouteParam(place.path), target: toRouteParam(targetParam(place.target)) },
  })), [folder, paneId, router, serverIdentity]);
  useEffect(() => {
    fileLinks.show();
    return () => fileLinks.hide();
  }, [fileLinks]);
  useEffect(() => {
    if (connected) fileLinks.resume();
  }, [connected, fileLinks]);
  const agent = useSession((s) => agentForPane(s, paneId));
  const windows = useSession((s) => s.windows);
  const adapters = useSession((s) => s.adapters);
  const windowName = useSession((s) => s.windows[s.panes[paneId]?.windowId ?? ""]?.name ?? "");
  const title = agent ? agentTitle({ windows, adapters }, agent) : windowName || "Chat";

  // The reply field: this chat's draft, kept while the app runs, or the message being edited.
  const { draft, setDraft, editing, edit, cancelEdit, keepReplacement, replacement, sentEdit } = useReplyDraft(serverIdentity, paneId);
  // The files on the reply field (S7). Leaving the chat stops their uploads.
  const files = useAttachments(paneId, attachDeps);
  const images = useMemo(() => chatImages(paneId), [paneId]);
  // An edited message's files come back with its text, as they are on the
  // host, in place of what was on the field; cancelling takes them off again.
  // An image the agent's record holds inline has no file to send again.
  const { replace: replaceFiles, clear: clearFiles } = files;
  const editWithFiles = useCallback((item: ChatItem) => {
    replaceFiles(item.attachments.flatMap((file) => (file.path === "" ? [] : [{ path: file.path, name: file.name, mediaType: file.mediaType, sizeBytes: Number(file.sizeBytes) }])));
    edit(item);
  }, [edit, replaceFiles]);
  const cancelEditWithFiles = useCallback(() => {
    if (editing) clearFiles();
    cancelEdit();
  }, [cancelEdit, clearFiles, editing]);
  const [busy, setBusy] = useState(false);
  const [sendWhenReady, setSendWhenReady] = useState<WaitingSend | undefined>();
  const [detailsOpen, setDetailsOpen] = useState(false);
  const commands = useMemo(() => slashMatches(pane?.catalog, draft), [draft, pane?.catalog]);
  const closeDetails = useCallback(() => setDetailsOpen(false), []);
  const actions = usePaneActions({ paneId, title, closeDetails });
  const git = useGitDetails({ paneId, serverIdentity, folder, turn: turnOf(pane), open: detailsOpen, connected });

  const focused = useIsFocused();
  const agentId = agent?.id;
  useFocusEffect(useCallback(() => (agentId ? notificationAttention.focusAgent(agentId) : undefined), [agentId]));

  const run = useCallback(async (work: () => Promise<void>) => {
    setBusy(true);
    try {
      await work();
    } catch (error) {
      toast(refusalText(error));
    } finally {
      setBusy(false);
    }
  }, []);

  /** Sends `text` as the message, with the files on the reply field; the draft is cleared. Settles when it has gone or been refused. */
  const sendText = useCallback((text: string): Promise<void> => {
    const target = editing;
    const question = target || text === replacement ? undefined : sideQuestion(pane?.catalog, text);
    // A side question goes alone: the files wait for the next message.
    const waiting = question === undefined ? filesState(files.entries) : "none";
    if (!text && waiting === "none") return Promise.resolve();
    // Sent while a file uploads, it goes once the last is up (the effect below).
    if (waiting === "uploading") {
      setSendWhenReady(waitingSend(text, files.entries));
      return Promise.resolve();
    }
    // Send is off after a file failed; said here too, should a send get past that.
    const held = filesRefusal(waiting);
    if (held !== undefined) {
      toast(held);
      return Promise.resolve();
    }
    // An edit rewinds first, which waits for the agent to be ready.
    if (target && pane?.state?.connection === ChatConnection.CONNECTING) {
      toast(EDIT_STARTING);
      return Promise.resolve();
    }
    return run(async () => {
      if (target) {
        await sendWithFiles(files, (attached) => chatClient.rewindAndSend(paneId, target.id, text, attached, () => keepReplacement(target, text)));
        sentEdit(target);
        return;
      }
      if (text === replacement) {
        await sendWithFiles(files, (attached) => chatClient.send(paneId, text, attached));
        setDraft("");
        return;
      }
      if (question !== undefined) {
        const forked = await chatClient.sideFork(paneId, question);
        setDraft("");
        if (!forked) return;
        // Opened before the topology names the fork, the chat would read as closed.
        await waitForPane(forked, FORK_PANE_WAIT_MS);
        router.push({ pathname: "/chat/[paneId]", params: { paneId: toRouteParam(forked) } });
        return;
      }
      // The message shows at once, with its files; the draft and the files come back if it was refused.
      setDraft("");
      try {
        await sendWithFiles(files, (attached) => chatClient.send(paneId, text, attached));
      } catch (error) {
        setDraft((current) => current || text);
        throw error;
      }
    });
  }, [editing, files, pane?.catalog, pane?.state?.connection, paneId, keepReplacement, replacement, router, run, setDraft, sentEdit]);
  const send = useCallback(() => void sendText(draft.trim()), [draft, sendText]);
  // A Send that waits for the files goes once they are up, and is dropped by any change to the draft or its files.
  useEffect(() => {
    if (!sendWhenReady) return;
    const now = waitingSendNow(sendWhenReady, draft, files.entries);
    if (now === "wait") return;
    setSendWhenReady(undefined);
    if (now === "send") void sendText(sendWhenReady.text);
  }, [draft, files.entries, sendText, sendWhenReady]);
  const cancelQueued = useCallback(() => setSendWhenReady(undefined), []);
  // A dictation is what was typed with what was said after it, sent as Send
  // sends it. While a file uploads it waits in the field until the file is up,
  // and after one failed it stays there.
  const dictate = useCallback(async (spoken: string) => {
    const text = withDictation(draft, spoken);
    // As in sendText: a side question goes alone, so only other messages wait for the files.
    const question = editing || text === replacement ? undefined : sideQuestion(pane?.catalog, text);
    const waiting = question === undefined ? filesState(files.entries) : "none";
    const held = filesRefusal(waiting);
    if (held !== undefined) {
      setDraft(text);
      toast(held);
      return;
    }
    if (editing || waiting === "uploading") setDraft(text);
    await sendText(text);
  }, [draft, editing, files.entries, pane?.catalog, replacement, sendText, setDraft]);

  const answer = useCallback((given: PendingAnswer) => {
    const requestId = pane?.state?.pending?.requestId;
    if (!requestId) return;
    void run(() => chatClient.answer(paneId, requestId,
      given.kind === "permission" ? { allow: given.allow } : given.kind === "skip" ? { skipped: true } : { answers: given.answers }));
  }, [pane?.state?.pending?.requestId, paneId, run]);

  const setOptions = useCallback((options: MessageInitShape<typeof ChatOptionsSchema>) => {
    void run(() => chatClient.setOptions(paneId, options));
  }, [paneId, run]);

  const pickCommand = useCallback((command: ChatCommand) => setDraft((current) => withPickedCommand(current, command)), [setDraft]);
  const retry = useCallback(() => chatClient.retry(paneId), [paneId]);

  // The swap changes the pane's kind under its own id: the host ends the chat
  // and the next topology snapshot says so. Navigation follows that snapshot,
  // not the swap's reply. The host swaps the pane as it takes the request, so
  // a reply lost on the phone's connection can no longer strand the screen on
  // an ended chat; a swap started elsewhere (the desktop, the agent exiting)
  // is followed the same way. (paneRoute.ts describes this reactivity.)
  const followedSwap = useRef(false);
  const isTerminal = useSession((s) => paneIsTerminal(s, paneId));
  useEffect(() => {
    if (isTerminal && !followedSwap.current) {
      followedSwap.current = true;
      router.replace({ pathname: "/terminal/[paneId]", params: { paneId: toRouteParam(paneId), sessionId: toRouteParam(sessionId) } });
    }
  }, [isTerminal, paneId, router, sessionId]);

  // Swap this chat's pane to its terminal: the host ends the chat and starts
  // the agent's own interactive program in the pane, resumed on the
  // conversation. A host without the action refuses, and the refusal toasts.
  // A host that takes the swap navigates through the effect above, even if the
  // answer to this request is lost, so the toast waits on that effect.
  const openTerminal = useCallback(() => {
    void chatClient.toTerminal(paneId).catch((error: unknown) => {
      if (!followedSwap.current) toast(refusalText(error));
    });
  }, [chatClient, paneId]);

  // Stop shows at once, until the turn stops working, the host refuses, the
  // connection goes, or no answer comes. A turn that ends while a message
  // waits behind it leaves the agent working, on that message's turn: the
  // count of ended turns says the stopped one is over.
  const [stopping, setStopping] = useState(false);
  const working = turnOf(pane) === ChatTurnState.WORKING;
  const turnsEnded = pane?.state?.turnsEnded ?? 0n;
  useEffect(() => {
    if (!working || !connected) setStopping(false);
  }, [connected, working]);
  useEffect(() => {
    setStopping(false);
  }, [turnsEnded]);
  useEffect(() => {
    if (!stopping) return undefined;
    const timer = setTimeout(() => setStopping(false), STOP_WAIT_MS);
    return () => clearTimeout(timer);
  }, [stopping]);
  // With a message queued, Stop has it answered now and the turn goes on:
  // nothing is stopping. Send now is off until the message is read, the host
  // refuses, or no answer comes: on Codex a second one would stop the turn
  // that answers it.
  const action = stopAction(pane, stopping);
  const sendsNow = action === "sendNow";
  const [sendingNow, setSendingNow] = useState(false);
  useEffect(() => {
    if (sendsNow || !sendingNow) return undefined;
    // Read: Stop comes back where Send now was, so it stays off a moment
    // longer and the second tap of a double tap does not stop the turn.
    const timer = setTimeout(() => setSendingNow(false), SEND_NOW_SETTLE_MS);
    return () => clearTimeout(timer);
  }, [sendingNow, sendsNow]);
  useEffect(() => {
    if (!sendingNow) return undefined;
    const timer = setTimeout(() => setSendingNow(false), STOP_WAIT_MS);
    return () => clearTimeout(timer);
  }, [sendingNow]);
  const stop = useCallback(() => {
    // A press the host has not answered yet is not sent twice.
    if (action === "none" || sendingNow) return;
    if (action === "sendNow") {
      setSendingNow(true);
      void run(async () => {
        try {
          await chatClient.sendNow(paneId);
        } catch (error) {
          setSendingNow(false);
          throw error;
        }
      });
      return;
    }
    setStopping(true);
    void run(async () => {
      try {
        await chatClient.interrupt(paneId);
      } catch (error) {
        setStopping(false);
        throw error;
      }
    });
  }, [action, paneId, run, sendingNow]);

  const leaveVoiceMode = useCallback(() => setVoiceMode(paneId, false), [paneId]);
  const parkVoice = useCallback((spoken: string) => setDraft((current) => withDictation(current, spoken)), [setDraft]);
  const voice = useChatVoice({ paneId, sessionId, serverIdentity, pane, focused, voiceMode, connected, stopping: stopping || sendingNow, sendsNow, onStop: stop, onKeyboard: leaveVoiceMode, dictate, park: parkVoice });

  // A refusal is said as a toast, and passed on so the task's row can be stopped again.
  const stopTask = useCallback(async (taskId: string) => {
    try {
      await chatClient.stopTask(paneId, taskId);
    } catch (error) {
      toast(refusalText(error));
      throw error;
    }
  }, [paneId]);

  // Fork from here: the fork opens as a side question's does. A refusal is said as a toast.
  const { forking, fork } = useFork({
    fork: (itemId) => chatClient.fork(paneId, itemId),
    wait: (forked) => waitForPane(forked, FORK_PANE_WAIT_MS),
    open: (forked) => router.push({ pathname: "/chat/[paneId]", params: { paneId: toRouteParam(forked) } }),
    say: toast,
  });

  // Earlier messages load by themselves, so a failure is said in the
  // conversation, where Retry is, and as a toast only when Retry was pressed.
  // A fresh snapshot starts over.
  const [olderFailed, setOlderFailed] = useState(false);
  const snapshotSeq = pane?.snapshotSeq;
  useEffect(() => setOlderFailed(false), [paneId, snapshotSeq]);
  const loadOlder = useCallback((asked: boolean) => {
    setOlderFailed(false);
    chatClient.loadOlder(paneId).catch((error: unknown) => {
      setOlderFailed(true);
      if (asked) toast(refusalText(error));
    });
  }, [paneId]);
  const loadOlderOnReach = useCallback(() => loadOlder(false), [loadOlder]);
  const retryOlder = useCallback(() => loadOlder(true), [loadOlder]);

  return (
    <Animated.View style={[styles.root, { paddingTop: insets.top }, keyboardPadding]}>
      <ConnectionStrip />
      <ChatImagesContext.Provider value={images}>
        <ChatFilesContext.Provider value={fileLinks}>
        <ChatView
          actions={actions}
          attach={files}
          busy={busy}
          commands={commands}
          connected={connected}
          detailsOpen={detailsOpen}
          draft={draft}
          editing={editing}
          retryingReplacement={replacement === draft.trim()}
          folder={folder}
          forking={forking}
          git={git}
          hostLabel={hostLabel}
          onAnswer={answer}
          onBack={() => router.back()}
          onCancelEdit={cancelEditWithFiles}
          onCancelQueued={sendWhenReady ? cancelQueued : undefined}
          onDetails={setDetailsOpen}
          onDraft={setDraft}
          onEdit={editWithFiles}
          onFork={fork}
          olderFailed={olderFailed}
          onLoadOlder={loadOlderOnReach}
          onPickCommand={pickCommand}
          onRetry={retry}
          onRetryOlder={retryOlder}
          onSend={send}
          onSetOptions={setOptions}
          onStop={stop}
          onStopTask={stopTask}
          onVoiceMode={(on) => setVoiceMode(paneId, on)}
          pane={pane}
          sendsNow={sendsNow}
          sendingNow={sendingNow}
          stopping={stopping}
          title={title}
          agent={agent ? { adapterId: agent.adapterId, finished: markState(agent) === "done" } : undefined}
          onFiles={() => router.push({ pathname: "/files/[paneId]", params: { paneId: toRouteParam(paneId) } })}
          onTerminal={openTerminal}
          voice={voice}
          voiceMode={voiceMode}
          focused={focused}
        />
        </ChatFilesContext.Provider>
      </ChatImagesContext.Provider>
    </Animated.View>
  );
}

const styles = StyleSheet.create({
  root: { backgroundColor: colors.chromeBg, flex: 1 },
});
