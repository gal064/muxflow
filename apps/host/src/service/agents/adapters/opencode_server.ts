// muxflow-managed owner=__MUXFLOW_MANAGED_OWNER__ adapter=opencode
// The server half of the muxflow plugin. It registers the delegation tools
// an OpenCode session in a Muxflow chat can call, and forwards each call to
// the Muxflow helper over its own socket. A session that is not a Muxflow
// chat is refused by the helper, so the tools do nothing outside Muxflow.
//
// OpenCode discovers a plugin directory as one plugin and lets the terminal load
// the terminal part of any plugin the server loaded. This server part also
// registers the tools, which the terminal and `opencode acp` chats share.
// Remove it from muxflow, or with `muxflow-host hook uninstall --adapter opencode`.
import { spawn } from "node:child_process";
import { Schema } from "effect";
import { Plugin } from "@opencode/plugin";

const HELPER = __MUXFLOW_HELPER__;
const TIMEOUT_MS = 30_000;

function host(verb: string, payload: unknown): Promise<any> {
  return new Promise((resolve, reject) => {
    let out = "";
    let err = "";
    let done = false;
    const child = spawn(HELPER, ["chat", verb], { stdio: ["pipe", "pipe", "pipe"] });
    const finish = (fn: () => void) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      fn();
    };
    const timer = setTimeout(() => {
      child.kill();
      finish(() => reject(new Error("muxflow helper timed out")));
    }, TIMEOUT_MS);
    child.stdout?.on("data", (chunk) => {
      out += String(chunk);
    });
    child.stderr?.on("data", (chunk) => {
      err += String(chunk);
    });
    child.on("error", (error) => finish(() => reject(error)));
    child.on("close", (code) => {
      finish(() => {
        if (code !== 0) {
          reject(new Error(err.trim() || `muxflow helper exited ${code}`));
          return;
        }
        try {
          resolve(JSON.parse(out));
        } catch {
          reject(new Error(`muxflow helper returned invalid JSON: ${out}`));
        }
      });
    });
    child.stdin?.on("error", () => {});
    child.stdin?.end(JSON.stringify(payload));
  });
}

const DelegateOutput = Schema.Struct({
  taskId: Schema.String,
  childPaneId: Schema.String,
  status: Schema.String,
  worktree: Schema.String,
  branch: Schema.String,
});

const TaskOutput = Schema.Struct({
  taskId: Schema.String,
  childPaneId: Schema.String,
  status: Schema.String,
  summary: Schema.String,
  worktree: Schema.String,
  branch: Schema.String,
});

export default Plugin.define({
  id: "muxflow.agent-status",
  async setup(ctx: any) {
    await ctx.tool.transform((tools: any) => {
      tools.add({
        name: "delegate_task",
        options: { codemode: false },
        description:
          "Start a child Muxflow chat beside this chat with only `task` as its first message. Choose another model with `model` (an id from this chat's catalog) and another provider with `provider` (an adapter id such as opencode, claude-code, or codex). Set `isolation:'worktree'` for a separate checkout from this chat's commit. Set `env` for environment overrides on the child's agent, such as ANTHROPIC_BASE_URL and ANTHROPIC_AUTH_TOKEN for a Claude Code child. The child is listed in this chat's background tasks. Keep `taskId` for `task_status` and `task_cancel`. The child's reply wakes this chat when it finishes. No secrets in `task`.",
        input: Schema.Struct({
          task: Schema.String.annotate({ description: "What the child is asked to do." }),
          model: Schema.optional(Schema.String).annotate({
            description: "Model id for the child; omit to inherit this chat's model.",
          }),
          title: Schema.optional(Schema.String).annotate({
            description: "A short title for the child chat.",
          }),
          isolation: Schema.optional(Schema.Literals(["shared", "worktree"])).annotate({
            description: "shared (default) or worktree for a separate checkout.",
          }),
          provider: Schema.optional(Schema.String).annotate({
            description: "Adapter id for the child, such as opencode, claude-code, or codex.",
          }),
          env: Schema.optional(Schema.Record(Schema.String, Schema.String)).annotate({
            description: "Environment variables set for the child's agent.",
          }),
        }),
        output: DelegateOutput,
        execute: async (input: any, context: any) => {
          const result = await host("delegate", {
            session_id: context.sessionID,
            task: input.task,
            model: input.model ?? "",
            title: input.title ?? "",
            isolation: input.isolation ?? "",
            provider: input.provider ?? "",
            env: input.env ?? {},
          });
          return { output: result, content: JSON.stringify(result) };
        },
      });
      tools.add({
        name: "task_status",
        options: { codemode: false },
        description:
          "Read one delegated task you started: its status (working, waiting, done, failed, cancelled) and, once done, its final reply. Reading a finished task marks it delivered.",
        input: Schema.Struct({
          taskId: Schema.String.annotate({ description: "The task id `delegate_task` returned." }),
        }),
        output: TaskOutput,
        execute: async (input: any, context: any) => {
          const result = await host("task-status", {
            session_id: context.sessionID,
            task_id: input.taskId,
          });
          return { output: result, content: JSON.stringify(result) };
        },
      });
      tools.add({
        name: "task_cancel",
        options: { codemode: false },
        description:
          "Stop one delegated task you started by `taskId`. A finished task keeps its result.",
        input: Schema.Struct({
          taskId: Schema.String.annotate({ description: "The task id `delegate_task` returned." }),
        }),
        output: TaskOutput,
        execute: async (input: any, context: any) => {
          const result = await host("task-cancel", {
            session_id: context.sessionID,
            task_id: input.taskId,
          });
          return { output: result, content: JSON.stringify(result) };
        },
      });
    });
  },
});
