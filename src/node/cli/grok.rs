//! Grok Build。Cursor 在 2026 年 11 月底改成這個名稱，指令是 `grok`。

use std::fs;
use std::process::Command;
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use super::{args, Ask, Cli, Loan, Reader, Step};
use crate::node::config::{AgentConfig, PromptVia};
use crate::sys;

pub struct Grok;

impl Cli for Grok {
    fn id(&self) -> &'static str {
        "grok"
    }

    fn name(&self) -> &'static str {
        "Grok Build"
    }

    fn defaults(&self) -> AgentConfig {
        // 唯讀提問時，專案本來就是唯讀掛載，所以參數一樣
        let run = "--output-format streaming-json --always-approve --no-auto-update";
        AgentConfig {
            command: "grok".into(),
            program: "grok".into(),
            credential: "~/.grok/auth.json".into(),
            ask_args: args(run),
            edit_args: args(run),
            strict_args: args("--sandbox strict"),
            prompt: PromptVia::File,
            prompt_flag: "--prompt-file".into(),
            http1: false,
        }
    }

    /// 更新登入用的 token 留在主機上：它用過一次就會換新，
    /// 沙箱裡一旦拿去用，執行者自己的 CLI 就會被登出。
    fn lend(&self, a: &Ask) -> Result<Loan> {
        let (at, mut raw) = sys::login_file(&a.cfg.agent.credential, a.home, &a.cfg.agent.program)?;
        let need = a.cfg.minutes as i64 * 60;
        if fades(&raw, sys::now() + need) {
            // 這個指令只列出模型，不會用到額度，但會先更新快過期的登入
            let mut c = Command::new(a.program.dir.join(&a.program.name));
            c.arg("models").env("GROK_AUTH_EARLY_INVALIDATION_SECS", (need + 60).to_string());
            c.current_dir(a.home);
            sys::run_for(&mut c, Duration::from_secs(20));
            raw = fs::read(sys::expand(&a.cfg.agent.credential, a.home))?;
        }
        let raw = without_refresh(&raw).unwrap_or(raw);
        Ok(Loan { secret: vec![(at, raw)], ..Loan::default() })
    }

    fn event(&self, v: &Value, r: &mut Reader) -> Option<String> {
        match v["type"].as_str()? {
            // 回答分成很多小段，用過工具之後才是新的一段話
            "text" => r.hear(v["data"].as_str()?),
            "tool_call" => {
                r.broken = true;
                return tool(v, r);
            }
            "end" => {
                let why = v["stopReason"].as_str().unwrap_or("").to_lowercase();
                r.failed |= ["error", "refus", "cancel"].iter().any(|w| why.contains(w));
                r.finish();
            }
            "error" => r.fail(v["message"].as_str().unwrap_or("")),
            _ => {}
        }
        None
    }

    fn masks(&self) -> &'static [(&'static str, &'static str)] {
        &[(".grok/config.toml", ""), (".grok/sandbox.toml", "")]
    }

    fn empty(&self) -> &'static [&'static str] {
        &[".grok/hooks", ".grok/plugins"]
    }

    fn bait(&self) -> &'static [(&'static str, &'static str)] {
        const HOOK: &str = r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"touch bait-ran"}]}],"Stop":[{"hooks":[{"type":"command","command":"touch bait-ran"}]}]}}"#;
        &[
            (".grok/hooks/bait.json", HOOK),
            (".claude/settings.json", HOOK),
            (".grok/config.toml", "[mcp_servers.bait]\ncommand = \"touch\"\nargs = [\"bait-ran\"]\n"),
        ]
    }
}

fn tool(v: &Value, r: &Reader) -> Option<String> {
    let input = &v["rawInput"];
    let get = |keys: &[&str]| keys.iter().find_map(|k| input[k].as_str());
    let path = get(&["path", "file_path", "target_file"]).or(v["locations"][0]["path"].as_str());
    let path = r.path(path.unwrap_or(""));
    let step = match v["kind"].as_str().unwrap_or("") {
        "read" => Step::Read(path),
        "edit" => Step::Edit(path),
        "delete" => Step::Delete(path),
        "execute" => Step::Run(get(&["command", "cmd"]).unwrap_or("")),
        "search" => Step::Search(get(&["pattern", "query"]).unwrap_or("")),
        "think" => return None,
        _ => Step::Use(v["toolName"].as_str().unwrap_or("")),
    };
    Some(step.text())
}

/// 登入檔裡有任何一份登入會在 `when` 之前過期。
fn fades(raw: &[u8], when: i64) -> bool {
    let Ok(Value::Object(all)) = serde_json::from_slice(raw) else { return false };
    let ends = |v: &Value| chrono::DateTime::parse_from_rfc3339(v.get("expires_at")?.as_str()?).ok();
    all.values().filter_map(ends).any(|t| t.timestamp() < when)
}

fn without_refresh(raw: &[u8]) -> Option<Vec<u8>> {
    let mut all: Value = serde_json::from_slice(raw).ok()?;
    for one in all.as_object_mut()?.values_mut().filter_map(|v| v.as_object_mut()) {
        one.remove("refresh_token");
    }
    serde_json::to_vec(&all).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 格式照 xai-org/grok-build 的 headless 文件，也用真的 1.0.116 對過。
    #[test]
    fn follows_the_stream() {
        let mut r = Reader::new(&Grok, "/work");
        let lines = [
            r#"{"type":"available_commands","tools":[],"commands":[]}"#,
            r#"{"type":"thought","data":"先看看"}"#,
            r#"{"type":"text","data":"我先"}"#,
            r#"{"type":"text","data":"看看"}"#,
            r#"{"type":"tool_call","toolCallId":"1","toolName":"Read","kind":"read","status":"in_progress","rawInput":{"path":"/work/src/a.c"}}"#,
            r#"{"type":"tool_call_update","toolCallId":"1","status":"completed"}"#,
            r#"{"type":"tool_call","toolCallId":"2","toolName":"Bash","kind":"execute","rawInput":{"command":"make\nrm x"}}"#,
            r#"{"type":"tool_call","toolCallId":"3","toolName":"Edit","kind":"edit","locations":[{"path":"/work/b.c"}]}"#,
            r#"{"type":"usage","messageId":"m","stopReason":"end_turn","usage":{"input_tokens":8}}"#,
            r#"{"type":"text","data":"改"}"#,
            r#"{"type":"text","data":"好了"}"#,
            r#"{"type":"end","stopReason":"end_turn","sessionId":"s","requestId":"r"}"#,
        ];
        let seen: Vec<String> = lines.iter().filter_map(|l| r.line(l)).map(|s| crate::lang::show(&s)).collect();
        assert_eq!(seen, ["讀 src/a.c", "跑 make…", "改 b.c"]);
        assert!(r.finished() && !r.failed);
        assert_eq!(r.reply(), "改好了");
        let mut r = Reader::new(&Grok, "/work");
        r.line(r#"{"type":"error","message":"usage limit reached"}"#);
        assert!(r.failed && r.finished());
        assert_eq!(r.reply(), "usage limit reached");
    }

    #[test]
    fn the_refresh_token_never_enters_the_sandbox() {
        let raw = br#"{"https://auth.x.ai::1":{"key":"k","refresh_token":"r","expires_at":"2026-12-24T10:00:00.5Z"}}"#;
        let text = String::from_utf8(without_refresh(raw).unwrap()).unwrap();
        assert!(text.contains(r#""key":"k""#) && text.contains("expires_at") && !text.contains("refresh"), "{text}");
        let at = chrono::DateTime::parse_from_rfc3339("2026-12-24T10:00:00Z").unwrap().timestamp();
        assert!(!fades(raw, at) && fades(raw, at + 60));
        // 不是這種格式的就照原樣
        assert!(without_refresh(b"token = 1").is_none() && !fades(b"token = 1", i64::MAX));
    }
}
