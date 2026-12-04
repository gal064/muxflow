// muxflow-managed owner=__MUXFLOW_MANAGED_OWNER__ adapter=opencode
// Reports this OpenCode session's lifecycle (working, blocked, idle) to muxflow.
// muxflow installs and updates this file and overwrites edits to it. Remove it
// from muxflow, or with `muxflow-host hook uninstall --adapter opencode`.
//
// Only lifecycle names, the session id, the final assistant message of a run
// and two yes/no facts are sent: whether a background shell's result started
// the run, and whether a background shell is still running when it ends.
// Prompts, tool input and tool output never leave OpenCode.
//
// WHY A TUI PLUGIN AND NOT A SERVER PLUGIN
// OpenCode runs one shared `opencode serve` process for every terminal, so a
// server plugin cannot tell which tmux pane a session belongs to. This plugin
// runs inside the TUI process instead, which lives in a pane and inherits its
// TMUX_PANE, exactly like the pi extension. The shared server still streams
// every session's events to every TUI, so this file forwards only the sessions
// the terminal it runs in is actually showing (its focused session) or already
// reported, and it folds subagent sessions onto their root. Open tabs do not
// count: the server shares one tab list across every terminal.
//
// THE TUI EVENT BUS
// ctx.data.listen delivers every event as {details}: `details.type` is the
// event's type and the payload sits under `details.data`. The bus hands each
// event to listeners two to five times, so every handled event dedups on its
// id. A run begins at session.execution.started and ends at
// session.execution.succeeded, .failed or .interrupted; lifecycle is read off
// those execution events.
import { spawn } from "node:child_process";
import { Plugin } from "@opencode/plugin/tui";

const HELPER = __MUXFLOW_HELPER__;
const ARGS = [
  "hook", "ingest", "--adapter", "opencode",
  "--managed-owner", "__MUXFLOW_MANAGED_OWNER__",
  "--managed-version", "__MUXFLOW_MANAGED_VERSION__",
];
// An OpenCode started inside this pane (for example by the bash tool) inherits
// the pane's TMUX_PANE. This names the one TUI process that reports for it.
const OWNER = "MUXFLOW_OPENCODE_OWNER";
// Long enough for the helper to give up on the daemon and write its durable
// fallback mailbox instead; the same allowance the other adapters' hooks get.
const SEND_TIMEOUT_MS = 5000;
// The 32 KiB bound muxflow applies to the final message, applied here first so
// a huge answer never becomes a huge spawn payload.
const MESSAGE_CAP = 32 * 1024;

// The bus events this plugin acts on; every other event is ignored unread.
const HANDLED = new Set([
  "session.execution.started",
  "session.execution.succeeded",
  "session.execution.interrupted",
  "session.execution.failed",
  "session.created",
  "session.deleted",
  "permission.asked",
  "permission.replied",
  "form.created",
  "form.replied",
  "form.cancelled",
]);

type Report = {
  hook_event_name: string;
  session_id: string;
  last_assistant_message?: string;
  is_task_wakeup?: boolean;
  has_background_work?: boolean;
};

function send(report: Report): Promise<void> {
  return new Promise((resolve) => {
    try {
      const child = spawn(HELPER, ARGS, { stdio: ["pipe", "ignore", "ignore"] });
      const timer = setTimeout(() => child.kill(), SEND_TIMEOUT_MS);
      const done = () => {
        clearTimeout(timer);
        resolve();
      };
      child.on("error", done);
      child.on("close", done);
      child.stdin?.on("error", () => {});
      child.stdin?.end(JSON.stringify(report));
    } catch {
      resolve();
    }
  });
}

export default Plugin.define({
  id: "muxflow.agent-status",
  setup(ctx: any) {
    // Only report inside a tmux pane; a TUI with no pane has nothing to bind to.
    if (!process.env.TMUX_PANE) return () => {};
    const owner = process.env[OWNER];
    if (owner && owner !== String(process.pid)) return () => {};
    process.env[OWNER] = String(process.pid);

    const data = ctx.data;
    // The lifecycle name last sent for each root session, so a redundant edge
    // is reported once.
    const lastSent = new Map<string, string>();
    // The bus re-delivers events; this remembers the ids already acted on.
    const seen = new Set<string>();
    // Serialized so the daemon sees events in order; nothing waits on it.
    let queue: Promise<void> = Promise.resolve();

    const once = (id: unknown): boolean => {
      if (typeof id !== "string") return true;
      if (seen.has(id)) return false;
      seen.add(id);
      if (seen.size > 2048) {
        seen.clear();
        seen.add(id);
      }
      return true;
    };

    // Fold a session onto the root its pane owns. The fold API is not present
    // on every OpenCode version; without it a subagent simply never matches
    // the owned-roots filter below, which is the correct outcome anyway.
    const rootOf = (sessionID: string): string => {
      try {
        return data?.session?.root?.(sessionID) ?? sessionID;
      } catch {
        return sessionID;
      }
    };

    // The root this terminal is showing: its focused session. The route is per
    // terminal; the tab list is the server's, shared by every terminal, so it
    // would claim other panes' sessions.
    const ownedRoots = (): Set<string> => {
      const roots = new Set<string>();
      try {
        const route = ctx.ui?.router?.current?.();
        if (route?.type === "session" && route.sessionID) {
          roots.add(rootOf(route.sessionID));
        }
      } catch {
        // A UI query that throws must not stop reporting; fall back to whatever
        // roots we already know.
      }
      return roots;
    };

    // The final assistant text of a root session, for voice mode and automations.
    const lastAssistantText = (root: string): string | undefined => {
      try {
        const messages: readonly any[] = data?.session?.message?.list?.(root) ?? [];
        for (let index = messages.length - 1; index >= 0; index -= 1) {
          const message = messages[index];
          // Nothing said since the user's last message: a run interrupted
          // before any text has no answer, not the previous turn's.
          if (message?.type === "user") break;
          if (message?.type !== "assistant") continue;
          const parts = Array.isArray(message.content) ? message.content : [];
          const text = parts
            .filter((part: any) => part?.type === "text" && typeof part.text === "string")
            .map((part: any) => part.text)
            .join("");
          if (!text.trim()) continue;
          return text.length > MESSAGE_CAP ? text.slice(0, MESSAGE_CAP) : text;
        }
      } catch {
        // Best effort only; a Stop without a message is still a Stop.
      }
      return undefined;
    };

    // A run a background shell's result started rather than the user: the
    // newest prompt is OpenCode's synthetic `<background-result>` for a shell.
    // A result delivered while a run is going joins that run and starts none.
    const startedByShellResult = (root: string): boolean => {
      try {
        const messages: readonly any[] = data?.session?.message?.list?.(root) ?? [];
        for (let index = messages.length - 1; index >= 0; index -= 1) {
          const message = messages[index];
          if (message?.type === "user") return false;
          if (message?.type === "synthetic") return message?.metadata?.source === "shell";
        }
      } catch {
        // Unknown reads as the user's run, which only notifies.
      }
      return false;
    };

    // The user typed into the run that just ended. A prompt sent while a run is
    // going joins it instead of starting one, so the run became the user's.
    // Runs are delimited by OpenCode's `idle` marker, which the ending run has
    // already added. Unknown reads as yes, which only notifies.
    const userSpokeThisRun = (root: string): boolean => {
      try {
        const messages: readonly any[] = data?.session?.message?.list?.(root) ?? [];
        let index = messages.length - 1;
        while (index >= 0 && messages[index]?.type === "idle") index -= 1;
        for (; index >= 0; index -= 1) {
          const type = messages[index]?.type;
          if (type === "idle") return false;
          if (type === "user") return true;
        }
        return false;
      } catch {
        return true;
      }
    };

    // A background shell of this session still running, such as a server.
    const shellRunning = (root: string): boolean => {
      try {
        return (data?.shell?.listBySession?.(root) ?? []).some(
          (shell: any) => shell?.status === "running",
        );
      } catch {
        return false;
      }
    };

    const report = (hook_event_name: string, root: string, withMessage = false) => {
      const body: Report = { hook_event_name, session_id: root };
      if (withMessage) {
        const message = lastAssistantText(root);
        if (message) body.last_assistant_message = message;
      }
      if (hook_event_name === "UserPromptSubmit" && startedByShellResult(root)) {
        body.is_task_wakeup = true;
      }
      if (hook_event_name === "Stop" && shellRunning(root) && !userSpokeThisRun(root)) {
        body.has_background_work = true;
      }
      queue = queue.then(() => send(body));
    };

    // A root this terminal reports for: the one it shows now, or one whose run
    // it reported starting and has not seen end, so a run the user navigated
    // away from still sends its Stop. Once that run ends, a session this
    // terminal no longer shows is another pane's to report.
    const IN_PROGRESS = new Set(["UserPromptSubmit", "PermissionRequest", "PostToolUse"]);
    const reportsFor = (root: string): boolean =>
      IN_PROGRESS.has(lastSent.get(root) ?? "") || ownedRoots().has(root);

    // Report a lifecycle edge for a root this terminal reports for, and only
    // when it differs from what we last sent for that root.
    const transition = (hook_event_name: string, rawSessionID: string | undefined, withMessage = false) => {
      if (!rawSessionID) return;
      const root = rootOf(rawSessionID);
      if (!reportsFor(root)) return;
      if (lastSent.get(root) === hook_event_name) return;
      lastSent.set(root, hook_event_name);
      report(hook_event_name, root, withMessage);
    };

    // A permission or question was answered: back to working unless the
    // session is verifiably idle; a status we cannot read must not park a
    // running agent.
    const answered = (sessionID: string | undefined) => {
      if (!sessionID) return;
      const root = rootOf(sessionID);
      if (!reportsFor(root)) return;
      let idle = false;
      try {
        idle = data?.session?.status?.(root) === "idle";
      } catch {
        idle = false;
      }
      if (idle) {
        lastSent.set(root, "Stop");
        report("Stop", root, true);
      } else {
        lastSent.set(root, "PostToolUse");
        report("PostToolUse", root);
      }
    };

    // A direct child still running, as OpenCode's own notifier asks: a
    // background subagent's report wakes its parent again, so the parent's
    // turn is not over yet.
    const hasRunningChild = (sessionID: string): boolean => {
      try {
        return (data?.session?.family?.(sessionID) ?? []).some(
          (child: string) =>
            child !== sessionID &&
            data.session.get?.(child)?.parentID === sessionID &&
            data.session.status?.(child) === "running",
        );
      } catch {
        return false;
      }
    };

    // The end of a run. A subagent's run ending is not its root's: the root
    // is still working and ends with its own event.
    const ended = (hook_event_name: string, sessionID: string | undefined, withMessage: boolean) => {
      if (!sessionID || rootOf(sessionID) !== sessionID) return;
      transition(hook_event_name, sessionID, withMessage);
    };

    const off = data?.listen?.((event: any) => {
      const details = event?.details ?? {};
      const name = details?.type ?? event?.name;
      if (!HANDLED.has(name) || !once(details?.id)) return;
      const sessionID: string | undefined = details?.data?.sessionID;

      if (name === "session.execution.started") {
        // A run is running. The generic working edge ingest understands.
        transition("UserPromptSubmit", sessionID);
      } else if (name === "session.execution.succeeded") {
        // The clean end of a successful run; carries the final message.
        if (sessionID && hasRunningChild(sessionID)) return;
        ended("Stop", sessionID, true);
      } else if (name === "session.execution.interrupted") {
        // Esc, shutdown or a superseding prompt: the run is over.
        ended("Stop", sessionID, true);
      } else if (name === "session.execution.failed") {
        ended("StopFailure", sessionID, false);
      } else if (name === "session.created" || name === "session.deleted") {
        // A child session starting or ending is not a new pane agent.
        if (details?.data?.parentID) return;
        if (!sessionID) return;
        const root = rootOf(sessionID);
        if (name === "session.created") {
          if (!ownedRoots().has(root)) return;
          lastSent.set(root, "SessionStart");
          report("SessionStart", root);
        } else {
          // Every terminal hears every session's deletion; only the one that
          // reported this session ends it.
          if (!lastSent.has(root)) return;
          lastSent.delete(root);
          report("SessionEnd", root);
        }
      } else if (name === "permission.asked") {
        // A permission request waits on the human.
        transition("PermissionRequest", sessionID);
      } else if (name === "form.created") {
        // A question the agent asks waits on the human too.
        transition("PermissionRequest", details?.data?.form?.sessionID);
      } else if (name === "permission.replied" || name === "form.replied" || name === "form.cancelled") {
        answered(sessionID);
      }
    });

    return typeof off === "function" ? off : () => {};
  },
});
