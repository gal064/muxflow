// muxflow-managed owner=__MUXFLOW_MANAGED_OWNER__ adapter=dsh
// Reports this DeepSeek Harness process's session lifecycle to muxflow and
// writes each session's committed events for the chat's history replay.
// muxflow injects this file with --patch when it starts a dsh chat pane.
//
// Only lifecycle names, the session id and the session's committed events
// are sent. Prompts and tool output never leave the host except as the
// history snapshot the chat itself shows.
import { spawn } from "node:child_process";
import { mkdirSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const HELPER = __MUXFLOW_HELPER__;
const HISTORY_DIR = __MUXFLOW_HISTORY_DIR__;
const ARGS = [
  "hook", "ingest", "--adapter", "dsh",
  "--managed-owner", "__MUXFLOW_MANAGED_OWNER__",
  "--managed-version", "__MUXFLOW_MANAGED_VERSION__",
];
// A dsh started inside this pane (for example by its bash tool) inherits the
// pane's TMUX_PANE. This names the one dsh process that reports for it.
const OWNER = "MUXFLOW_DSH_OWNER";
const SEND_TIMEOUT_MS = 5000;
const MAX_HISTORY_BYTES = 64 * 1024 * 1024;

function send(report) {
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

function sessionId(session) {
  const id = session?.header?.id ?? session?.id ?? "";
  return typeof id === "string" ? id : "";
}

function isRoot(session) {
  return session?.header?.origin !== "subagent";
}

// Writes one session's current committed events atomically. Writes for the
// same session are serialized so an older snapshot never replaces a newer one.
const writing = new Map();

function writeHistory(session) {
  const id = sessionId(session);
  if (!id || !/^[A-Za-z0-9._-]+$/.test(id) || !isRoot(session)) return;
  const previous = writing.get(id) ?? Promise.resolve();
  const next = previous.then(async () => {
    try {
      const events = await session.readEvents();
      const payload = JSON.stringify({ session_id: id, events });
      if (Buffer.byteLength(payload) > MAX_HISTORY_BYTES) return;
      mkdirSync(HISTORY_DIR, { recursive: true, mode: 0o700 });
      const temporary = join(HISTORY_DIR, `.${id}.${process.pid}.${Date.now()}.tmp`);
      writeFileSync(temporary, payload, { mode: 0o600 });
      renameSync(temporary, join(HISTORY_DIR, `${id}.json`));
    } catch {
      // A history snapshot is best effort; the live ACP link still carries
      // the conversation.
    }
  });
  writing.set(id, next);
  next.finally(() => {
    if (writing.get(id) === next) writing.delete(id);
  });
}

export const name = "muxflow-dsh-agent-status";
export const inject = [];

export function apply(ctx) {
  // Only report inside a tmux pane; a dsh with no pane has nothing to bind to.
  if (!process.env.TMUX_PANE) return;
  const owner = process.env[OWNER];
  if (owner && owner !== String(process.pid)) {
    // A chat pane converted from a terminal dsh inherits the owner variable of
    // the process it replaced. Claim the pane when that process is gone.
    let alive = false;
    try {
      process.kill(Number(owner), 0);
      alive = true;
    } catch {
      alive = false;
    }
    if (alive) return;
  }
  process.env[OWNER] = String(process.pid);

  // The last lifecycle name sent for each session, so a redundant edge is
  // reported once.
  const lastSent = new Map();

  function report(session, event, extra = {}, always = false) {
    const id = sessionId(session);
    if (!id || !isRoot(session)) return;
    if (!always && lastSent.get(id) === event) return;
    lastSent.set(id, event);
    void send({ hook_event_name: event, session_id: id, ...extra });
  }

  ctx.on("agent/created", ({ agent, source }) => {
    const session = agent?.session;
    if (!session) return;
    report(session, "SessionStart", { source: source || "startup" }, true);
    writeHistory(session);
  });

  ctx.on("session/event", (session, event) => {
    if (!session || !event) return;
    if (event.type === "turn/start") {
      report(session, "UserPromptSubmit");
    } else if (event.type === "turn/end") {
      const reason = event.data?.reason?.kind;
      report(session, reason === "error" ? "StopFailure" : "Stop");
      writeHistory(session);
    }
  });

  ctx.on("agent/paused", ({ agent }) => {
    report(agent?.session, "PermissionRequest");
  });

  ctx.on("agent/resumed", ({ agent }) => {
    if (agent?.status === "running") report(agent?.session, "PostToolUse");
    else report(agent?.session, "Stop");
  });

  ctx.on("session/disposed", (session) => {
    report(session, "SessionEnd", {}, true);
  });
}
