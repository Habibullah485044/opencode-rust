//! `--mcp-serve`: opencode-rust as an MCP server on stdin/stdout, so other
//! agents (Claude Desktop, Cursor, another opencode-rust) can hand it work.
//!
//! Idea from bitrina.ru (2026-11-14): one engine, sold three ways — a
//! widget, a REST API and an MCP server — under "he will ask an AI anyway;
//! let him ask you". The HTTP API already exists here; this is the MCP door.
//!
//! Tools:
//! - `run_task`: the agent works on a task in this folder and reports;
//! - `ask`: the same in plan mode (read-only): an answer about the code;
//! - `repo_map`: the project map for a request (files and their parts).
//!
//! Nobody can answer an approval prompt here, so risky tool calls are
//! denied, as in `--headless`, unless OPENCODE_RUST_AUTO_APPROVE=1 (and
//! OPENCODE_RUST_AUTO_DENY=1 always wins). stdout carries only JSON-RPC.

use crate::agents::AgentMode;
use crate::server::{ServerEvent, Shared};
use anyhow::Result;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

/// The MCP version this server speaks (the client's is echoed when given).
const PROTOCOL: &str = "2025-06-18";

/// Serve MCP on stdin/stdout until stdin closes.
pub async fn serve_stdio(st: Shared) -> Result<()> {
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(line) {
            Ok(req) => handle(&st, &req).await,
            Err(e) => Some(error(Value::Null, -32700, &format!("parse error: {e}"))),
        };
        if let Some(r) = reply {
            out.write_all(format!("{r}\n").as_bytes()).await?;
            out.flush().await?;
        }
    }
    Ok(())
}

/// Answer one JSON-RPC message. `None` for a notification (no `id`).
pub async fn handle(st: &Shared, req: &Value) -> Option<Value> {
    let id = req.get("id").cloned()?;
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(Value::Null);
    Some(match method {
        "initialize" => {
            let version = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL);
            ok(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "opencode-rust", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": format!(
                        "A coding agent working in {}. run_task changes code and runs commands there; \
                         ask only reads; repo_map lists the files that matter for a request.",
                        st.workspace.display()
                    ),
                }),
            )
        }
        "ping" => ok(id, json!({})),
        "tools/list" => ok(id, json!({ "tools": tools() })),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match call(st, name, &args).await {
                Ok(text) => ok(id, json!({ "content": [{ "type": "text", "text": text }], "isError": false })),
                Err(e) => ok(id, json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true })),
            }
        }
        _ => error(id, -32601, &format!("method not found: {method}")),
    })
}

fn tools() -> Value {
    json!([
        {
            "name": "run_task",
            "description": "Give the opencode-rust agent a coding task in its project folder: it reads, edits files and \
                            runs commands, checks its work, and reports what it did. Risky actions are denied unless \
                            the server was started with OPENCODE_RUST_AUTO_APPROVE=1.",
            "inputSchema": {
                "type": "object",
                "properties": { "task": { "type": "string", "description": "What to do, in plain words." } },
                "required": ["task"]
            }
        },
        {
            "name": "ask",
            "description": "Ask the agent about the code in its project folder. Read-only (plan mode): it looks at \
                            the files and answers, changing nothing.",
            "inputSchema": {
                "type": "object",
                "properties": { "question": { "type": "string" } },
                "required": ["question"]
            }
        },
        {
            "name": "repo_map",
            "description": "The project's files and their main parts (functions, types), most relevant to the request \
                            first. Fast: no model call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "request": { "type": "string", "description": "What you are about to work on (ranks the files)." }
                }
            }
        }
    ])
}

async fn call(st: &Shared, name: &str, args: &Value) -> Result<String> {
    let text =
        |k: &str| args.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    match name {
        "run_task" => {
            run(st, &text("task").ok_or_else(|| anyhow::anyhow!("`task` is required"))?, AgentMode::Build).await
        }
        "ask" => {
            run(st, &text("question").ok_or_else(|| anyhow::anyhow!("`question` is required"))?, AgentMode::Plan).await
        }
        "repo_map" => {
            let request = text("request").unwrap_or_default();
            let (ws, sd) = (st.workspace.clone(), st.state_dir.clone());
            let map = tokio::task::spawn_blocking(move || {
                let entries = crate::repomap::scan(&ws, &sd);
                crate::repomap::render(&entries, &request, &[], 2_000)
            })
            .await?;
            Ok(if map.trim().is_empty() { "The project has no files to map.".into() } else { map.trim().to_string() })
        }
        _ => anyhow::bail!("unknown tool `{name}` (run_task, ask, repo_map)"),
    }
}

/// May an approval prompt be answered "yes" here? Same rule as `--headless`.
fn auto_approve() -> bool {
    let set = |k: &str| std::env::var(k).ok().is_some_and(|v| v.trim() == "1");
    !set("OPENCODE_RUST_AUTO_DENY") && set("OPENCODE_RUST_AUTO_APPROVE")
}

/// One run in a chat of its own; the reply text when it ends.
async fn run(st: &Shared, task: &str, mode: AgentMode) -> Result<String> {
    let title = format!("mcp: {}", task.chars().take(60).collect::<String>());
    let session = st.db.run(move |db| db.create_session(&title, None)).await?;
    st.set_mode(&session.id, mode);
    let mut rx = st.events.subscribe();
    st.kick_run(session.id.clone(), task.to_string()).await;
    let approve = auto_approve();
    let mut denied = Vec::new();
    let mut notes = Vec::new();
    let finished = loop {
        match rx.recv().await {
            Ok(ServerEvent::ApprovalNeeded { session_id, approval_id, tool, detail, .. })
                if session_id == session.id =>
            {
                if !approve {
                    denied.push(format!("{tool}: {}", detail.chars().take(120).collect::<String>()));
                }
                st.decide(&approval_id, approve, false);
            }
            Ok(ServerEvent::Note { session_id, text }) if session_id == session.id => notes.push(text),
            Ok(ServerEvent::RunFinished { session_id, ok, message }) if session_id == session.id => {
                break (ok, message)
            }
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                for ev in st.pending_approvals() {
                    if let ServerEvent::ApprovalNeeded { approval_id, .. } = ev {
                        st.decide(&approval_id, approve, false);
                    }
                }
            }
            Err(_) => break (false, Some("the agent stopped".into())),
        }
    };
    let sid = session.id.clone();
    let msgs = st.db.run(move |db| db.messages(&sid)).await?;
    let reply = msgs.iter().rev().find(|m| m.role == "assistant").map(crate::sessions::flatten_msg).unwrap_or_default();
    let mut out = reply.trim().to_string();
    if !finished.0 {
        out.push_str(&format!("\n\n[the run did not finish: {}]", finished.1.unwrap_or_default()));
    }
    if !denied.is_empty() {
        out.push_str(&format!(
            "\n\n[denied, nobody to approve them (start with OPENCODE_RUST_AUTO_APPROVE=1 to allow): {}]",
            denied.join("; ")
        ));
    }
    // The co-change hint is worth passing on; the rest of the notes are chatter.
    if let Some(n) = notes.iter().find(|n| n.starts_with("Usually changed together")) {
        out.push_str(&format!("\n\n{n}"));
    }
    out.push_str(&format!("\n\n(chat {} in opencode-rust)", session.id));
    if !finished.0 {
        anyhow::bail!("{out}");
    }
    Ok(out)
}

fn ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn speaks_mcp_and_runs_a_task() {
        use axum::{routing::post, Router};
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    "data: {\"choices\":[{\"delta\":{\"content\":\"done: added the test\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let ws = std::env::temp_dir().join(format!("ocrs-mcp-serve-{}", std::process::id()));
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::write(ws.join("src/cart.rs"), "pub fn total() -> u32 { 0 }\n").unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.provider.base_url = format!("http://{addr}/v1");
        cfg.provider.model = "m".into();
        cfg.decision.enabled = false;
        let st = crate::server::build_state_ephemeral(cfg, ws.clone()).await;

        let init = handle(
            &st,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
        )
        .await
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "opencode-rust");
        assert!(handle(&st, &json!({"jsonrpc":"2.0","method":"notifications/initialized"})).await.is_none());
        let list = handle(&st, &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).await.unwrap();
        let names: Vec<&str> =
            list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["run_task", "ask", "repo_map"]);

        let map = handle(
            &st,
            &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"repo_map","arguments":{"request":"cart total"}}}),
        )
        .await
        .unwrap();
        assert!(map["result"]["content"][0]["text"].as_str().unwrap().contains("src/cart.rs"), "{map}");

        let run = handle(
            &st,
            &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"run_task","arguments":{"task":"add a test"}}}),
        )
        .await
        .unwrap();
        assert_eq!(run["result"]["isError"], false, "{run}");
        assert!(run["result"]["content"][0]["text"].as_str().unwrap().starts_with("done: added the test"), "{run}");

        let bad =
            handle(&st, &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ask","arguments":{}}}))
                .await
                .unwrap();
        assert_eq!(bad["result"]["isError"], true);
        let unknown = handle(&st, &json!({"jsonrpc":"2.0","id":6,"method":"nope"})).await.unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
        let _ = std::fs::remove_dir_all(&ws);
    }
}
