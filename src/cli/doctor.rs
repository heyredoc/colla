//! `colla doctor`：檢查這台電腦和終端機的設定，直接說要怎麼修。

use std::io::IsTerminal;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::Result;
use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};

use crate::lang::{tr, trf, why};
use crate::node::agents::{self, SHELL};
use crate::node::config::{self, Paths};
use crate::node::moved;
use crate::sys;
use crate::tui::{colors, zoo};

/// 執行指令，回傳第一行輸出。
fn ask(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    out.status.success().then(|| text.lines().next().unwrap_or("").trim().to_string())
}

struct Report {
    bad: u32,
}

impl Report {
    fn ok(&self, what: &str) {
        println!("{}", trf!("  好    {}", what));
    }

    fn fix(&mut self, what: &str, how: &str) {
        self.bad += 1;
        println!("{}", trf!("  要改  {}\n        {}", what, how));
    }

    fn note(&self, what: &str) {
        println!("{}", trf!("  －    {}", what));
    }
}

pub fn run(paths: &Paths) -> Result<()> {
    let mut r = Report { bad: 0 };
    println!("{}", tr("設定檔"));
    let cfg = match config::load(paths) {
        Ok(c) => {
            r.ok(tr("讀得懂"));
            c
        }
        Err(e) => {
            r.fix(&why(&e), &trf!("請檢查 {}", paths.config.display()));
            config::Config::default()
        }
    };

    println!("\ngit");
    match ask("git", &["--version"]) {
        Some(v) => r.ok(&v),
        None => r.fix(tr("沒有 git"), tr("看改動、合併和派工都需要它")),
    }
    match ask("git", &["config", "user.email"]) {
        Some(e) if !e.is_empty() => r.ok(&trf!("合併時的身分是 {}", e)),
        _ => r.fix(
            tr("git 還不知道你是誰，沒辦法合併"),
            tr("git config --global user.name 名字，再設定 git config --global user.email 信箱"),
        ),
    }
    let here = std::env::current_dir().unwrap_or_default();
    if sys::in_repo(&here) {
        r.ok(tr("這個資料夾是 git repo，可以開獨立副本"));
    } else {
        r.note(tr("這個資料夾不是 git repo，agent 只能直接在裡面改"));
    }
    if let Some(why) = crate::handoff::agents_issue(&here) {
        r.fix(&why, tr("把 CLAUDE.md 改成只留一行 @AGENTS.md"));
    } else if here.join("AGENTS.md").is_file() {
        r.ok(tr("AGENTS.md 和 CLAUDE.md 沒有衝突"));
    }

    println!("\nagent");
    let found: Vec<_> = agents::find(&cfg.agents, &cfg.agent.command).into_iter().filter(|a| a.id != SHELL).collect();
    if found.is_empty() {
        r.fix(
            tr("沒有找到 agent CLI"),
            tr("裝好 Claude Code、Codex、Cursor 之類的 CLI 就會出現。自己的程式寫在設定檔的 [[agents]]"),
        );
    }
    for a in &found {
        r.ok(&trf!("{}（colla start {}）", a.name, a.id));
    }
    if moved::old_hooks(paths) {
        r.fix(
            tr("Claude Code 的設定裡還是改名前的 crew signal"),
            tr("把 ~/.claude/settings.json 裡的 crew signal 改成 colla signal"),
        );
    }

    println!("{}", tr("\n終端機"));
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    let term = var("TERM");
    if full_color() {
        r.ok(tr("全彩"));
    } else {
        r.note(tr("用 256 色，會選最接近的顏色。確定支援全彩的話，可以設定 export COLLA_COLOR=truecolor"));
    }
    if !var("TMUX").is_empty() {
        let get =
            |k: &str| ask("tmux", &["show", "-sv", k]).or_else(|| ask("tmux", &["show", "-gv", k])).unwrap_or_default();
        r.ok(tr("複製和桌面通知會穿過 tmux"));
        if get("focus-events") == "on" {
            r.ok(tr("tmux 會告訴 colla 你有沒有在看"));
        } else {
            r.fix(
                tr("tmux 不會告訴 colla 你有沒有在看，通知會比較晚"),
                tr("在 ~/.tmux.conf 加上 set -s focus-events on"),
            );
        }
    } else if term.starts_with("screen") {
        r.note(tr("GNU screen 不會轉送桌面通知，只會響鈴"));
    } else {
        r.note(&trf!("TERM 是 {}。桌面通知要終端機支援 OSC 9 或 OSC 777，不支援時只會響鈴", term));
    }

    println!("{}", tr("\n部門"));
    team(&mut r, &cfg.hub, paths);

    println!();
    if r.bad == 0 {
        println!("{}", tr("都沒問題"));
        return Ok(());
    }
    println!("{}", trf!("有 {} 項要改", r.bad));
    std::process::exit(1);
}

/// 和打開畫面時一樣，看不出來就直接問終端機。
fn full_color() -> bool {
    zoo::full_color().unwrap_or_else(|| {
        let raw = std::io::stdout().is_terminal() && enable_raw_mode().is_ok();
        let full = raw && colors::ask().full;
        if raw {
            let _ = disable_raw_mode();
            // 看不懂問題的終端機可能會把它印出來
            print!("\r\x1b[K");
        }
        full
    })
}

fn team(r: &mut Report, hub: &Path, paths: &Paths) {
    if !hub.exists() {
        return r.note(tr("這台電腦沒有 hub，colla 就是一個人用。要和同事共用，請管理員執行 deploy/install.sh"));
    }
    match UnixStream::connect(hub) {
        Ok(_) => r.ok(tr("連得到 hub")),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            r.fix(
                tr("沒有權限連到 hub"),
                tr("請管理員把你加進 colla 群組：sudo usermod -aG colla 你的帳號，再重新登入"),
            );
        }
        Err(e) => r.fix(&trf!("連不上 hub：{}", e), tr("請管理員看 systemctl status colla-hub")),
    }
    match ask("podman", &["--version"]) {
        Some(v) => r.ok(&v),
        None => r.note(tr("沒有 podman，不能替同事執行工作。自己的 agent 不受影響")),
    }
    let checked = std::fs::read(paths.state.join("state.json")).ok();
    let checked = checked.and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    match checked.and_then(|v| v["checked"]["passed"].as_bool()) {
        Some(true) => r.ok(tr("通過隔離測試，可以替同事執行工作")),
        _ => r.note(tr("還沒通過隔離測試，不會自動接同事的工作（colla setup，再 colla check）")),
    }
}
