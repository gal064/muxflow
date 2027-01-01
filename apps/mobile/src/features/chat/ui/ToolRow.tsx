import { createContext, memo, useCallback, useContext, useEffect, useState } from "react";
import { Pressable, StyleSheet, Text, View, type StyleProp, type TextLayoutEvent, type TextStyle } from "react-native";

import { ChatItemKind, ChatToolKind, ChatToolStatus, type ChatItem, type ChatTool } from "../../../protocol/gen/chat_pb";
import { chatText, colors, fonts } from "../../../ui/tokens";
import { ChatFilesContext } from "../markdown/ChatMarkdown";
import type { ThoughtTime } from "../chatModel";
import { figures, startedAt, subagentLine, thoughtLabel, toolRowText, type ToolRowText } from "../steps";
import { ChevronDownIcon, ChevronRightIcon } from "./ChatIcons";
import { useHeldOpen } from "./timelineOpen";
import { useRan } from "./useRan";

/** The thoughts this phone watched stream, by item id: how long each took. */
export const ThoughtTimesContext = createContext<Readonly<Record<string, ThoughtTime>>>({});

/** How long the thought `id` took in milliseconds, when this phone watched it stream to its end. */
export function thoughtTook(times: Readonly<Record<string, ThoughtTime>>, id: string): number | undefined {
  const time = times[id];
  return time && "took" in time ? time.took : undefined;
}

/**
 * One step as a plain row (mobile-chat-mock.html, S2 and S4): a thought as
 * "Thought for 8s", or a tool call as verb, subject and outcome, a subagent with
 * a second line under it. An edit opens its file's diff, as on the desktop;
 * any other row is a button only when it has more to show.
 */
export const StepRow = memo(function StepRow({ item }: { item: ChatItem }) {
  if (item.kind === ChatItemKind.REASONING) return <ThoughtRow id={item.id} text={item.text} />;
  return item.tool ? <ToolRow item={item} tool={item.tool} /> : null;
});

const TONES: Record<ToolRowText["tone"], string> = { ok: colors.okInk, failed: colors.dangerInk, working: colors.workingInk };
// The line is slimmer than a touch target; the slop makes a row that opens 44 dp tall.
const ROW_HEIGHT = 30;
const ROW_SLOP = { bottom: (44 - ROW_HEIGHT) / 2, top: (44 - ROW_HEIGHT) / 2 } as const;

/**
 * Says whether `children`, drawn on one line across this box, is cut short
 * there. The same text is laid out unseen over the same width on up to two
 * lines, and needs the second exactly when one line cannot hold it all. The
 * drawn line cannot say so itself: it reports the text it was given, whole.
 */
function CutProbe({ children, style, onCut }: { children: string; style: StyleProp<TextStyle>; onCut: (cut: boolean) => void }) {
  const onTextLayout = useCallback((event: TextLayoutEvent) => onCut(event.nativeEvent.lines.length > 1), [onCut]);
  return (
    <Text accessibilityElementsHidden importantForAccessibility="no-hide-descendants" numberOfLines={2} onTextLayout={onTextLayout} style={[style, styles.probe]}>
      {children}
    </Text>
  );
}

export const ToolDetailsContext = createContext<((item: ChatItem) => Promise<void>) | undefined>(undefined);

/** Opens a delegated child chat by its pane id. */
export const ChatPaneOpenContext = createContext<((paneId: string) => void) | undefined>(undefined);

function ToolRow({ item, tool }: { item: ChatItem; tool: ChatTool }) {
  const row = toolRowText(tool);
  const subagent = tool.kind === ChatToolKind.SUBAGENT;
  const running = tool.status === ChatToolStatus.RUNNING;
  // The row shortened its subject itself (a file to its name, a command to its first line), or the screen cut it.
  const shortened = row.full !== row.subject;
  const [cut, onCut] = useState(false);
  const showFull = shortened || cut;
  const files = useContext(ChatFilesContext);
  const openPane = useContext(ChatPaneOpenContext);
  const edit = files !== undefined && tool.kind === ChatToolKind.EDIT && tool.path !== "";
  const opensPane = tool.childPaneId !== "" && openPane !== undefined;
  const expandable = !edit && !opensPane && (tool.detailsKey !== "" || tool.outputPreview !== "" || showFull);
  const [held, toggle] = useHeldOpen("rows", item.id, tool.detailsKey !== "");
  const open = held && expandable;
  const load = useContext(ToolDetailsContext);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    setFailed(false);
    if (!open || !tool.detailsKey || !load) return;
    let live = true;
    void load(item).catch(() => { if (live) setFailed(true); });
    return () => { live = false; };
  }, [open, tool.detailsKey, load, item]);
  // A subagent's time runs from when its row appeared. Nothing says when one ended, so a finished one shows no time.
  const ran = useRan(subagent && running ? startedAt(item.atUnixMillis) : undefined);
  const under = subagent ? (running ? subagentLine(tool, ran) : figures(tool)) : "";
  return (
    <View>
      <Pressable
        accessibilityHint={edit ? "Opens its changes" : opensPane ? "Opens the delegated chat" : expandable ? (open ? "Hides the rest" : "Shows the rest") : undefined}
        accessibilityLabel={`${row.verb} ${edit ? row.full : row.subject}, ${row.outcome}`}
        accessibilityRole={edit || expandable || opensPane ? "button" : "text"}
        accessibilityState={expandable ? { expanded: open } : undefined}
        disabled={!edit && !expandable && !opensPane}
        hitSlop={ROW_SLOP}
        onPress={edit ? () => files?.edit(tool.path) : opensPane ? () => openPane(tool.childPaneId) : toggle}
        style={({ pressed }) => [styles.row, pressed && styles.pressed]}
      >
        <View style={styles.line}>
          <Text numberOfLines={1} style={styles.verb}>{row.verb}</Text>
          <View style={styles.subjectBox}>
            <Text numberOfLines={1} style={styles.subject}>{row.subject}</Text>
            {shortened ? null : <CutProbe onCut={onCut} style={styles.subject}>{row.subject}</CutProbe>}
          </View>
          {row.lines ? (
            <Text numberOfLines={1} style={styles.outcome}>
              <Text style={styles.added}>+{row.lines.added}</Text> <Text style={styles.removed}>−{row.lines.removed}</Text>
            </Text>
          ) : (
            <Text numberOfLines={1} style={[styles.outcome, { color: TONES[row.tone] }]}>{row.outcome}</Text>
          )}
        </View>
        {/* Codex says only that its subagent runs, which the outcome has said already. */}
        {under && under !== row.outcome ? <Text numberOfLines={2} style={styles.under}>{under}</Text> : null}
      </Pressable>
      {open ? (
        <View style={styles.detail}>
          {tool.detailsKey ? <Text style={styles.note}>{failed ? "Couldn’t load details. Reopen to retry." : load ? "Loading details…" : "Waiting for the chat…"}</Text> : null}
          {showFull ? <Text selectable style={styles.full}>{row.full}</Text> : null}
          {tool.outputPreview ? <Text selectable style={styles.output}>{tool.outputPreview.replace(/\n+$/, "")}</Text> : null}
          {tool.outputTruncated ? <Text style={styles.note}>Output shortened.</Text> : null}
        </View>
      ) : null}
    </View>
  );
}

/**
 * A finished thought: one row, "Thought for 8s" when this phone watched it
 * stream, else "Thought", that opens on its text, as the desktop's does.
 */
function ThoughtRow({ id, text }: { id: string; text: string }) {
  const label = thoughtLabel(thoughtTook(useContext(ThoughtTimesContext), id));
  const [open, toggle] = useHeldOpen("rows", id);
  const Chevron = open ? ChevronDownIcon : ChevronRightIcon;
  return (
    <View>
      <Pressable
        accessibilityHint={open ? "Collapses it" : "Shows all of it"}
        accessibilityLabel={label}
        accessibilityRole="button"
        accessibilityState={{ expanded: open }}
        hitSlop={ROW_SLOP}
        onPress={toggle}
        style={({ pressed }) => [styles.row, styles.line, pressed && styles.pressed]}
      >
        <Text numberOfLines={1} style={styles.thought}>{label}</Text>
        <Chevron color={colors.chromeFaint} size={13} />
      </Pressable>
      {open ? (
        <View style={styles.detail}>
          <Text selectable style={styles.thoughtText}>{text.trim()}</Text>
        </View>
      ) : null}
    </View>
  );
}

const styles = StyleSheet.create({
  row: { justifyContent: "center", minHeight: ROW_HEIGHT },
  pressed: { opacity: 0.6 },
  line: { alignItems: "center", flexDirection: "row", gap: 8 },
  verb: { color: colors.chromeDim, flexShrink: 0, fontFamily: fonts.mono, fontSize: 13, lineHeight: 18 },
  subjectBox: { flex: 1, minWidth: 0 },
  subject: { color: colors.chromeInk, fontFamily: fonts.mono, fontSize: 13, lineHeight: 18 },
  // Over the subject, where it takes no room and is not seen.
  probe: { left: 0, opacity: 0, position: "absolute", right: 0, top: 0 },
  // A long result leaves the subject at least half the line.
  outcome: { flexShrink: 0, fontSize: chatText.meta, lineHeight: 18, maxWidth: "50%" },
  added: { color: colors.okInk },
  removed: { color: colors.dangerInk },
  under: { color: colors.chromeDim, fontSize: chatText.meta, lineHeight: 18, marginTop: -1, paddingBottom: 5 },
  detail: { gap: 6, paddingBottom: 8, paddingTop: 2 },
  full: { color: colors.chromeInk, fontFamily: fonts.mono, fontSize: 13, lineHeight: 18 },
  output: { backgroundColor: colors.chromeRaised, borderRadius: 5, color: colors.chromeInk, fontFamily: fonts.mono, fontSize: 11, lineHeight: 16, padding: 8 },
  note: { color: colors.chromeDim, fontSize: chatText.meta, fontStyle: "italic" },
  thought: { color: colors.chromeInk, flexShrink: 1, fontSize: chatText.secondary, lineHeight: 20 },
  thoughtText: { backgroundColor: colors.chromeRaised, borderRadius: 5, color: colors.chromeDim, fontSize: chatText.secondary, lineHeight: 20, paddingHorizontal: 8, paddingVertical: 6 },
});
