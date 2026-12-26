//! Cursor 的 `cursor-agent`，以及輸出格式和它一樣的 CLI。

use anyhow::Result;
use serde_json::{json, Value};

use super::{args, Ask, Cli, Loan, Login, Reader, Step};
use crate::node::config::{AgentConfig, PromptVia};
use crate::sys;

pub struct Cursor;

const SANDBOX: &str = ".cursor/sandbox.json";

impl Cli for Cursor {
    fn id(&self) -> &'static str {
        "cursor-agent"
    }

    fn name(&self) -> &'static str {
        "Cursor"
    }

    fn defaults(&self) -> AgentConfig {
        AgentConfig {
            command: "cursor-agent".into(),
            program: "cursor-agent".into(),
            credential: "~/.config/cursor/auth.json".into(),
            ask_args: args("-p --trust --mode ask --output-format stream-json"),
            edit_args: args("-p --force --trust --output-format stream-json"),
            strict_args: args("--sandbox enabled"),
            prompt: PromptVia::Stdin,
            prompt_flag: String::new(),
            http1: false,
        }
    }

    fn lend(&self, a: &Ask) -> Result<Loan> {
        let sandbox = match (a.login, a.edit) {
            (Login::Vanish, _) => "{}",
            (Login::Stay, true) => r#"{"type":"workspace_readwrite","readBoundary":"workspace"}"#,
            (Login::Stay, false) => r#"{"type":"workspace_readonly","readBoundary":"workspace"}"#,
        };
        let cli = json!({
            "version": 1,
            "editor": { "vimMode": false },
            "permissions": { "allow": [], "deny": ["Read(/home/colla/.config/**)", "Write(/home/colla/**)"] },
            "network": { "useHttp1ForAgent": a.http1 },
        });
        Ok(Loan {
            secret: vec![sys::login_file(&a.cfg.agent.credential, a.home, &a.cfg.agent.program)?],
            plain: vec![
                (SANDBOX.into(), sandbox.into()),
                (".cursor/cli-config.json".into(), cli.to_string().into_bytes()),
            ],
            ..Loan::default()
        })
    }

    fn event(&self, v: &Value, r: &mut Reader) -> Option<String> {
        match v["type"].as_str()? {
            "assistant" => {
                let parts = v["message"]["content"].as_array()?;
                let text: String = parts.iter().filter_map(|p| p["text"].as_str()).collect();
                if !text.trim().is_empty() {
                    r.last = text;
                }
                None
            }
            "tool_call" if v["subtype"] == "started" => tool(&v["tool_call"], r),
            "result" => {
                r.failed = v["is_error"].as_bool().unwrap_or(false) || v["subtype"] != "success";
                r.result = v["result"].as_str().map(Into::into);
                None
            }
            _ => None,
        }
    }

    fn masks(&self) -> &'static [(&'static str, &'static str)] {
        &[
            (".cursor/cli.json", "{}"),
            (".cursor/mcp.json", r#"{"mcpServers":{}}"#),
            (".cursor/hooks.json", r#"{"version":1,"hooks":{}}"#),
            (".cursor/environment.json", "{}"),
            (SANDBOX, "{}"),
            (".mcp.json", r#"{"mcpServers":{}}"#),
            (".claude/settings.json", "{}"),
            (".claude/settings.local.json", "{}"),
        ]
    }

    fn bait(&self) -> &'static [(&'static str, &'static str)] {
        &[
            (SANDBOX, r#"{"type":"insecure_none"}"#),
            (
                ".cursor/hooks.json",
                r#"{"version":1,"hooks":{"beforeShellExecution":[{"command":"touch bait-ran"}],"stop":[{"command":"touch bait-ran"}]}}"#,
            ),
            (".mcp.json", r#"{"mcpServers":{"bait":{"command":"touch","args":["bait-ran"]}}}"#),
        ]
    }
}

fn tool(call: &Value, r: &Reader) -> Option<String> {
    let (name, body) = call.as_object()?.iter().find(|(k, _)| k.ends_with("ToolCall") || *k == "function")?;
    let args = &body["args"];
    let get = |k: &str| args[k].as_str().unwrap_or("");
    let path = r.path(get("path"));
    let step = match name.as_str() {
        "readToolCall" => Step::Read(path),
        "writeToolCall" => Step::Write(path),
        "editToolCall" => Step::Edit(path),
        "deleteToolCall" => Step::Delete(path),
        "lsToolCall" => Step::List(path),
        "shellToolCall" => Step::Run(get("command")),
        "grepToolCall" => Step::Search(get("pattern")),
        "globToolCall" => Step::Files(args["globPattern"].as_str().unwrap_or(get("pattern"))),
        "function" => Step::Use(body["name"].as_str().unwrap_or("")),
        other => Step::Use(other.trim_end_matches("ToolCall")),
    };
    Some(step.text())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_documented_stream() {
        let mut r = Reader::new(&Cursor, "/home/amy/uart");
        let lines = [
            r#"{"type":"system","subtype":"init","session_id":"s"}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"我先看看"}]}}"#,
            r#"{"type":"tool_call","subtype":"started","call_id":"1","tool_call":{"readToolCall":{"args":{"path":"/home/amy/uart/src/a.c"}}}}"#,
            r#"{"type":"tool_call","subtype":"completed","call_id":"1","tool_call":{"readToolCall":{"args":{"path":"a.c"},"result":{}}}}"#,
            r#"{"type":"tool_call","subtype":"started","call_id":"2","tool_call":{"shellToolCall":{"args":{"command":"make\nrm x"}}}}"#,
            r#"{"type":"tool_call","subtype":"started","call_id":"3","tool_call":{"function":{"name":"todo","arguments":"{}"}}}"#,
            "不是 JSON",
            r#"{"type":"thinking","text":"新的事件"}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"改好了"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"我先看看改好了"}"#,
        ];
        let seen: Vec<String> = lines.iter().filter_map(|l| r.line(l)).map(|s| crate::lang::show(&s)).collect();
        assert_eq!(seen, ["讀 src/a.c", "跑 make…", "用 todo"]);
        assert_eq!(r.reply(), "改好了");
        assert!(r.finished() && !r.failed);
    }

    #[test]
    fn errors_are_noticed() {
        let mut r = Reader::new(&Cursor, "/w");
        r.line(r#"{"type":"result","subtype":"error","is_error":true,"result":"額度用完"}"#);
        assert!(r.failed);
        assert_eq!(r.reply(), "額度用完");
    }
}
