//! `muxflow-host mcp-delegate`: a stdio MCP server for a Claude Code chat.
//!
//! Claude Code spawns it from the `--mcp-config` the host gives a delegated
//! Claude child. The process inherits the pane's `TMUX_PANE`, which is how a
//! tool call names the chat that made it. Each call is forwarded to the
//! running daemon over its socket, as `muxflow-host chat delegate` does.

use std::io::{BufRead, Write};

use anyhow::{Context, bail};
use serde_json::{Value, json};
use tmux_agent_protocol::v1;

use crate::chat_cli::Daemon;
use crate::paths;

const PROTOCOL_VERSION: &str = "2024-11-05";

pub(crate) fn run() -> anyhow::Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut daemon: Option<Daemon> = None;
    for line in stdin.lock().lines() {
        let line = line.context("read an MCP request")?;
        if line.trim().is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(&line) {
            Ok(message) => message,
            Err(_) => continue,
        };
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            continue;
        };
        let id = message.get("id").cloned();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let response = match method {
            "initialize" => Some(ok(id, initialize(&params))),
            "notifications/initialized" => None,
            "ping" => id.map(|id| ok(Some(id), json!({}))),
            "tools/list" => id.map(|id| ok(Some(id), json!({ "tools": tools() }))),
            "tools/call" => id.map(|id| {
                let result = match call_tool(&params, &mut daemon) {
                    Ok(result) => result,
                    Err(error) => json!({
                        "content": [{ "type": "text", "text": error.to_string() }],
                        "isError": true,
                    }),
                };
                ok(Some(id), result)
            }),
            _ => id.map(|id| failure(Some(id), -32601, "Method not found")),
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut out, &response)?;
            out.write_all(b"\n")?;
            out.flush()?;
        }
    }
    Ok(())
}

fn ok(id: Option<Value>, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(Value::Null),
        "result": result,
    })
}

fn failure(id: Option<Value>, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(Value::Null),
        "error": { "code": code, "message": message },
    })
}

fn initialize(params: &Value) -> Value {
    let version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "muxflow", "version": env!("CARGO_PKG_VERSION") },
    })
}

fn tools() -> Value {
    json!([
        {
            "name": "delegate_task",
            "description": "Start a child Muxflow chat beside this chat with only `task` as its first message. Choose another model with `model`, another provider with `provider` (an adapter id such as opencode, claude-code, or codex), a separate checkout with `isolation:'worktree'`, and environment overrides with `env` (such as ANTHROPIC_BASE_URL and ANTHROPIC_AUTH_TOKEN for a Claude Code child). Keep `taskId` for `task_status` and `task_cancel`. The child's reply wakes this chat when it finishes. No secrets in `task`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "What the child is asked to do." },
                    "model": { "type": "string", "description": "Model id for the child; omit to inherit this chat's model." },
                    "title": { "type": "string", "description": "A short title for the child chat." },
                    "isolation": { "type": "string", "enum": ["shared", "worktree"], "description": "shared (default) or worktree for a separate checkout." },
                    "provider": { "type": "string", "description": "Adapter id for the child, such as opencode, claude-code, or codex." },
                    "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Environment variables set for the child's agent." }
                },
                "required": ["task"]
            }
        },
        {
            "name": "task_status",
            "description": "Read one delegated task you started: its status (working, waiting, done, failed, cancelled), its final reply once done, and its worktree and branch.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "taskId": { "type": "string", "description": "The task id `delegate_task` returned." }
                },
                "required": ["taskId"]
            }
        },
        {
            "name": "task_cancel",
            "description": "Stop one delegated task you started by `taskId`. A finished task keeps its result.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "taskId": { "type": "string", "description": "The task id `delegate_task` returned." }
                },
                "required": ["taskId"]
            }
        }
    ])
}

fn call_tool(params: &Value, daemon: &mut Option<Daemon>) -> anyhow::Result<Value> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .context("the tool call names no tool")?;
    let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
    let pane_id = std::env::var("TMUX_PANE").context("MCP delegation needs TMUX_PANE")?;
    if daemon.is_none() {
        *daemon = Some(Daemon::connect(&paths::default_socket_path())?);
    }
    let daemon = daemon.as_mut().expect("connected");
    let identity = daemon.chat_pane(&pane_id)?;
    let response = match name {
        "delegate_task" => {
            let task = string_field(&arguments, "task")?;
            let model = string_field(&arguments, "model").unwrap_or_default();
            let title = string_field(&arguments, "title").unwrap_or_default();
            let isolation = string_field(&arguments, "isolation").unwrap_or_default();
            let provider = string_field(&arguments, "provider").unwrap_or_default();
            let env = env_field(&arguments)?;
            daemon.chat_response(v1::ChatRequest {
                action: v1::ChatAction::Delegate.into(),
                pane_id: pane_id.clone(),
                expected_server_identity: identity,
                text: task.to_owned(),
                title: title.to_owned(),
                options: (!model.is_empty()).then(|| v1::ChatOptions {
                    model: model.to_owned(),
                    ..Default::default()
                }),
                isolation: isolation.to_owned(),
                target_adapter: provider.to_owned(),
                env,
                ..Default::default()
            })?
        }
        "task_status" | "task_cancel" => {
            let task_id = string_field(&arguments, "taskId")?;
            let action = if name == "task_status" {
                v1::ChatAction::TaskStatus
            } else {
                v1::ChatAction::TaskCancel
            };
            daemon.chat_response(v1::ChatRequest {
                action: action.into(),
                pane_id: pane_id.clone(),
                expected_server_identity: identity,
                task_id: task_id.to_owned(),
                ..Default::default()
            })?
        }
        other => bail!("unknown tool {other}"),
    };
    let result = json!({
        "taskId": response.task_id,
        "childPaneId": response.child_pane_id,
        "status": response.status,
        "summary": response.summary,
        "worktree": response.worktree,
        "branch": response.branch,
    });
    Ok(json!({
        "content": [{ "type": "text", "text": serde_json::to_string(&result)? }],
        "isError": false,
    }))
}

fn string_field<'a>(arguments: &'a Value, name: &str) -> anyhow::Result<&'a str> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .with_context(|| format!("the tool call needs `{name}`"))
}

fn env_field(arguments: &Value) -> anyhow::Result<std::collections::HashMap<String, String>> {
    let Some(env) = arguments.get("env") else {
        return Ok(Default::default());
    };
    if env.is_null() {
        return Ok(Default::default());
    }
    serde_json::from_value(env.clone()).context("`env` must map names to strings")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_answers_the_requested_protocol_and_lists_the_tools() {
        let init = initialize(&json!({ "protocolVersion": "2025-06-18" }));
        assert_eq!(init["protocolVersion"], "2025-06-18");
        assert_eq!(init["capabilities"]["tools"], json!({}));
        let listed = tools();
        let names: Vec<&str> = listed
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["delegate_task", "task_status", "task_cancel"]);
        let delegate = &listed[0];
        let properties = delegate["inputSchema"]["properties"].as_object().unwrap();
        for field in ["task", "model", "title", "isolation", "provider", "env"] {
            assert!(properties.contains_key(field), "{field}");
        }
    }
}
