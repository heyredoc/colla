//! 這台電腦上有哪些 agent，以及怎麼啟動它們。

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::lang::tl;
use crate::proto::Agent;

/// 不是 agent，只開一個終端機。
pub const SHELL: &str = "shell";
/// 開場的工作放在這個環境變數裡，不必處理各種 shell 的引號。
pub const TASK: &str = "COLLA_TASK";

fn agent(id: &str, name: &str, command: &str, prompt: &str, resume: &str, usage: &str) -> Agent {
    let resume = if resume.is_empty() { String::new() } else { format!("{command} {resume}") };
    let [id, name, command, prompt, usage] = [id, name, command, prompt, usage].map(Into::into);
    Agent { id, name, command, prompt, resume, usage }
}

/// 認得的 agent，依照列出來的順序顯示。
fn known() -> Vec<Agent> {
    vec![
        agent("cursor", "Cursor", "cursor-agent", "arg", "resume", "/usage"),
        // Cursor 改名之後的指令
        agent("grok", "Grok Build", "grok", "arg", "--continue", "/usage"),
        agent("claude", "Claude Code", "claude", "arg", "--continue", "/usage"),
        agent("codex", "Codex", "codex", "arg", "resume --last", "/status"),
        agent("gemini", "Gemini", "gemini", "-i", "--resume latest", "/stats"),
        agent("copilot", "Copilot", "copilot", "-i", "--continue", "/usage"),
        agent("opencode", "OpenCode", "opencode", "--prompt", "--continue", ""),
        agent("amp", "Amp", "amp", "type", "", ""),
        agent("aider", "Aider", "aider", "type", "", ""),
    ]
}

/// 登入 shell 的 PATH。agent 是透過登入 shell 執行的，用同一份才不會找得到卻開不起來。
fn login_path() -> String {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let out = Command::new(shell).args(["-lc", "env"]).stdin(Stdio::null()).stderr(Stdio::null()).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let path = text.lines().rev().find_map(|l| l.strip_prefix("PATH="));
    path.map_or_else(|| std::env::var("PATH").unwrap_or_default(), Into::into)
}

fn runs(dir: &Path, name: &str) -> bool {
    dir.join(name).metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// 這幾個指令裡，第一個裝好的。只看目前的 PATH 和 `~/.local/bin`，不另外開 shell。
pub fn installed(names: &[&'static str]) -> Option<&'static str> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/bin"));
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).chain(home).collect();
    names.iter().copied().find(|n| dirs.iter().any(|d| runs(d, n)))
}

/// 找出裝好的 agent。設定檔裡自訂的排在最前面，最後一定有一個終端機。
///
/// `default` 是設定檔裡預設的指令，可能是公司自己的程式。
pub fn find(custom: &[Agent], default: &str) -> Vec<Agent> {
    let path = login_path();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let mut seen = HashSet::new();
    let mut out: Vec<Agent> = custom.iter().cloned().map(complete).filter(|a| seen.insert(a.id.clone())).collect();
    let mine = from_command(default);
    if !known().iter().any(|a| a.id == mine.id) && dirs.iter().any(|d| runs(d, &mine.command)) {
        out.extend(Some(mine).filter(|a| seen.insert(a.id.clone())));
    }
    out.extend(known().into_iter().filter(|a| seen.insert(a.id.clone()) && dirs.iter().any(|d| runs(d, &a.command))));
    out.push(shell());
    out
}

/// 示範時只有設定檔裡的假 agent。
pub fn only(custom: &[Agent]) -> Vec<Agent> {
    custom.iter().cloned().map(complete).chain([shell()]).collect()
}

fn shell() -> Agent {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    agent(SHELL, &tl("終端機"), &shell, "type", "", "")
}

/// 設定檔裡只寫了指令時，其他欄位照著補上。
fn complete(a: Agent) -> Agent {
    let base = from_command(&a.command);
    let or = |x: String, y: String| if x.is_empty() { y } else { x };
    Agent {
        id: or(a.id, base.id),
        name: or(a.name, base.name),
        prompt: or(a.prompt, base.prompt),
        usage: or(a.usage, base.usage),
        ..a
    }
}

/// 自己填的指令。認得的就沿用它的名稱與用法。
pub fn from_command(command: &str) -> Agent {
    let first = command.split_whitespace().next().unwrap_or("");
    let bin = first.rsplit('/').next().unwrap_or(first).to_string();
    let base = known().into_iter().find(|a| a.command == bin).map(|a| Agent { resume: String::new(), ..a });
    let base = base.unwrap_or_else(|| Agent { id: bin.clone(), name: bin, prompt: "type".into(), ..Agent::default() });
    Agent { command: command.into(), ..base }
}

/// 改成開好之後就看剩餘量，用的是它自己的指令。回傳要打進去的字。
pub fn ask_usage(a: &mut Agent) -> Option<String> {
    a.prompt = "type".into();
    a.resume.clear();
    Some(a.usage.clone()).filter(|u| !u.is_empty())
}

/// 斜線指令後面還要打什麼，按一次 Enter 才會執行。
///
/// Grok Build 的選單會用掉第一個 Enter，多一個空白選單就先收起來。OpenCode 相反，多了空白會變成一般的話。
pub fn after_slash(a: &Agent) -> &'static str {
    let first = a.command.split_whitespace().next().unwrap_or("");
    if first.rsplit('/').next() == Some("grok") {
        " "
    } else {
        ""
    }
}

/// 實際執行的指令，以及開場的工作是不是要等它開好之後再打進去。
pub fn line(a: &Agent, task: bool) -> (String, bool) {
    match a.prompt.as_str() {
        _ if !task => (a.command.clone(), false),
        // 程式自己會讀環境變數
        "env" => (a.command.clone(), false),
        "arg" => (format!("{} \"${TASK}\"", a.command), false),
        "type" | "" => (a.command.clone(), true),
        flag => (format!("{} {flag} \"${TASK}\"", a.command), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_task_is_passed_the_way_each_agent_wants() {
        let all = known();
        let cmd = |id: &str| line(all.iter().find(|a| a.id == id).unwrap(), true);
        assert_eq!(cmd("claude"), ("claude \"$COLLA_TASK\"".into(), false));
        assert_eq!(cmd("gemini"), ("gemini -i \"$COLLA_TASK\"".into(), false));
        assert_eq!(cmd("aider"), ("aider".into(), true));
        assert_eq!(line(&all[0], false), ("cursor-agent".into(), false));
    }

    #[test]
    fn typed_commands_are_recognised() {
        let a = from_command("/opt/bin/claude --model opus");
        assert_eq!((a.id.as_str(), a.name.as_str(), a.prompt.as_str()), ("claude", "Claude Code", "arg"));
        assert_eq!(a.command, "/opt/bin/claude --model opus");
        let b = from_command("./my-agent.sh");
        assert_eq!((b.id.as_str(), b.prompt.as_str()), ("my-agent.sh", "type"));
    }

    #[test]
    fn usage_is_asked_in_the_agents_own_words() {
        let mut a = from_command("claude --model opus");
        assert_eq!(ask_usage(&mut a).as_deref(), Some("/usage"));
        assert_eq!(line(&a, true), ("claude --model opus".into(), true), "要打進去，不能當成要做的工作");
        assert_eq!(ask_usage(&mut from_command("./my-agent.sh")), None);
        let own = complete(Agent { command: "./my-agent.sh".into(), usage: "/quota".into(), ..Agent::default() });
        assert_eq!(own.usage, "/quota");
    }

    #[test]
    fn one_enter_is_enough_for_slash_commands() {
        assert_eq!(after_slash(&from_command("/opt/bin/grok --foo")), " ");
        assert_eq!(after_slash(&from_command("opencode")), "", "多了空白就會被當成一般的話");
        assert_eq!(after_slash(&from_command("claude")), "");
    }

    #[test]
    fn there_is_always_a_terminal() {
        let mine = Agent { id: "x".into(), name: "自訂".into(), command: "x".into(), ..Agent::default() };
        let all = find(&[mine], "cursor-agent");
        assert_eq!((all[0].id.as_str(), all.last().unwrap().id.as_str()), ("x", SHELL));
    }
}
