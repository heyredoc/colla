//! 自己的 agent：開工、看狀態、說話、等待、看改動、合併。
//!
//! 這些指令也給 agent 使用，所以輸出固定、結束代碼有意義。
//! 替本人做決定的動作（回答問題、合併、丟掉）在 agent 裡執行時一律拒絕。

use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::{Args, ValueEnum};
use serde_json::json;

use super::connect;
use crate::lang::{list, tr, trf};
use crate::node::config::Paths;
use crate::proto::*;
use crate::sys;
use crate::tui::text::pad;
use crate::wire::Client;

#[derive(Args)]
pub struct Begin {
    /// 交給哪個 agent，例如 claude。用逗號分開就各做一份：claude,codex
    agents: String,
    /// 要做什麼。填 - 就從標準輸入讀取；不填就只打開 agent
    task: Vec<String>,
    /// 在哪個資料夾，預設是現在的位置
    #[arg(short = 'C', long, default_value = ".")]
    dir: PathBuf,
    /// 在獨立的 git worktree 裡改。交給好幾個 agent 時預設就是這樣
    #[arg(long, conflicts_with = "here")]
    copy: bool,
    /// 直接改這個資料夾
    #[arg(long)]
    here: bool,
    /// 顯示的名稱
    #[arg(short, long, default_value = "", hide_default_value = true)]
    name: String,
}

/// 怎麼回答 agent 的問題。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Press(Press),
    /// `colla ls` 列出來的編號
    Pick(String),
}

/// `y`、`n`、選項的編號，或是一個按鍵。
pub fn reply(s: &str) -> Result<Reply, String> {
    Ok(Reply::Press(match s.to_lowercase().as_str() {
        "y" | "yes" => Press::Yes,
        "n" | "no" => Press::No,
        "enter" => Press::Enter,
        "up" => Press::Up,
        "down" => Press::Down,
        "esc" => Press::Esc,
        n if n.parse::<u8>().is_ok() => return Ok(Reply::Pick(n.into())),
        _ => return Err(tr("可以填 y、n、選項的編號，或 enter、up、down、esc").into()),
    }))
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Told {
    Working,
    Waiting,
    Done,
}

/// 在 colla 的 agent 裡面執行。
pub fn inside() -> bool {
    std::env::var_os("COLLA").is_some()
}

/// 替本人做決定的動作。
pub fn only_person(what: &str) -> Result<()> {
    if inside() {
        bail!(trf!("{}要由本人決定。請他在 colla 的畫面上操作", what));
    }
    Ok(())
}

/// 目前的狀態。只看自己的 agent 時，不必等連上 hub。
fn local(c: &mut Client) -> Result<Local> {
    c.send(&ToLocal::Watch { proto: LOCAL })?;
    while let Some(m) = c.recv::<ToUi>(Duration::from_secs(4))? {
        match m {
            ToUi::State(l) => return Ok(*l),
            ToUi::Notice { text } => bail!(text),
            _ => {}
        }
    }
    bail!(tr("node 中斷了"))
}

fn find(l: &Local, id: u32) -> Result<&Session> {
    l.sessions.iter().find(|t| t.id == id).with_context(|| trf!("沒有編號 {} 的 agent。colla ls 可以看到全部", id))
}

pub fn state_word(p: Pane) -> &'static str {
    match p {
        Pane::Working => "working",
        Pane::NeedsYou => "waiting",
        Pane::Done => "done",
        Pane::Idle => "idle",
        Pane::Exited => "exited",
    }
}

pub fn ls(paths: &Paths, as_json: bool) -> Result<()> {
    let l = local(&mut connect(paths)?)?;
    if as_json {
        let one = |t: &Session| {
            json!({
                "id": t.id, "name": t.name, "agent": t.agent.id, "state": state_word(t.pane), "since": t.since,
                "dir": t.dir, "branch": t.tree.as_ref().map(|x| &x.branch), "changed": t.changed, "task": t.task,
                "choices": t.choices, "out_of_quota": t.spent,
            })
        };
        println!("{}", serde_json::to_string_pretty(&l.sessions.iter().map(one).collect::<Vec<_>>())?);
        return Ok(());
    }
    if l.sessions.is_empty() {
        println!("{}", tr("沒有 agent。用 colla start claude \"要做的事\" 開工，或執行 colla 打開畫面"));
    }
    for t in &l.sessions {
        let place = t.tree.as_ref().map_or_else(|| sys::short(t.dir.as_ref(), &paths.home), |x| x.branch.clone());
        let changed = if t.changed > 0 { trf!("改 {}  ", t.changed) } else { String::new() };
        let line = format!(
            "{:>3}  {} {} {} {changed}{place}",
            t.id,
            pad(t.pane.text(), 8),
            pad(&t.agent.name, 14),
            pad(t.about(), 30),
        );
        println!("{}", paint(&line, tint(t.pane)));
        if t.spent {
            println!("{}", tr("     額度用完了"));
        }
        options(t).iter().for_each(|o| println!("     {o}"));
    }
    Ok(())
}

/// agent 正在問的問題有哪些答案，一行一個。
fn options(t: &Session) -> Vec<String> {
    let one = |c: &Choice| {
        let short = match c.means {
            Means::Yes => tr("（y）"),
            Means::No => tr("（n）"),
            _ => "",
        };
        format!("{}  {}{short}", c.key, c.text)
    };
    t.choices.iter().map(one).collect()
}

fn tint(p: Pane) -> &'static str {
    match p {
        Pane::NeedsYou => "1;33",
        Pane::Done => "32",
        Pane::Working => "34",
        Pane::Idle => "",
        Pane::Exited => "2",
    }
}

/// 輸出到終端機時才上色。
fn paint(s: &str, code: &str) -> String {
    if code.is_empty() || !std::io::stdout().is_terminal() {
        s.into()
    } else {
        format!("\x1b[{code}m{s}\x1b[m")
    }
}

/// `-` 代表從標準輸入讀取。
pub fn words(text: &[String]) -> Result<String> {
    let mut s = text.join(" ");
    if s == "-" {
        s.clear();
        std::io::stdin().read_to_string(&mut s)?;
    }
    Ok(s.trim().into())
}

pub fn begin(paths: &Paths, b: Begin) -> Result<()> {
    let mut c = connect(paths)?;
    let mut l = local(&mut c)?;
    // 剛啟動的 node 還在找裝了哪些 agent
    let end = Instant::now() + Duration::from_secs(12);
    while l.agents.is_empty() && Instant::now() < end {
        if let Ok(Some(ToUi::State(new))) = c.recv(Duration::from_secs(1)) {
            l = *new;
        }
    }
    if l.agents.is_empty() {
        bail!(tr("還在找這台電腦上有哪些 agent（登入 shell 跑得比較久），請過一下再試一次"));
    }
    let ids: Vec<String> = b.agents.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    for id in &ids {
        if !l.agents.iter().any(|a| a.id == *id) {
            let known: Vec<&str> = l.agents.iter().map(|a| a.id.as_str()).collect();
            bail!(trf!("沒有 {}。這台電腦上可以用的是：{}", id, list(&known)));
        }
    }
    let dir = b.dir.canonicalize().with_context(|| trf!("沒有 {}", b.dir.display()))?;
    let task = words(&b.task)?;
    let tree = b.copy || !b.here && ids.len() > 1;
    let start = Start {
        ticket: 1,
        agents: ids,
        dir: dir.to_string_lossy().into(),
        name: b.name,
        task,
        tree,
        ..Start::default()
    };
    c.send(&ToLocal::Start(start))?;
    while let Some(m) = c.recv::<ToUi>(Duration::from_secs(120))? {
        match m {
            ToUi::Notice { text } => eprintln!("{text}"),
            ToUi::Started { ids, error, .. } => {
                for id in &ids {
                    println!("{id}");
                }
                if !error.is_empty() {
                    bail!(error);
                }
                return Ok(());
            }
            _ => {}
        }
    }
    bail!(tr("node 中斷了"))
}

pub fn peek(paths: &Paths, id: u32, lines: usize) -> Result<()> {
    let mut c = connect(paths)?;
    find(&local(&mut c)?, id)?;
    c.send(&ToLocal::Tail { id, lines })?;
    while let Some(m) = c.recv::<ToUi>(Duration::from_secs(5))? {
        if let ToUi::Tail { id: x, text } = m {
            if x == id {
                println!("{text}");
                return Ok(());
            }
        }
    }
    bail!(tr("node 中斷了"))
}

pub fn tell(paths: &Paths, id: u32, text: &[String]) -> Result<()> {
    let text = words(text)?;
    if text.is_empty() {
        bail!(tr("還沒寫要說什麼"));
    }
    let mut c = connect(paths)?;
    let l = local(&mut c)?;
    let t = find(&l, id)?;
    match t.pane {
        // 這時候打進去的字，會被當成答案
        Pane::NeedsYou => bail!(trf!("「{}」正在等人回答，先用 colla peek {} 看它在問什麼", t.name, id)),
        Pane::Exited => bail!(trf!("「{}」已經結束了", t.name)),
        _ => {}
    }
    c.send(&ToLocal::Tell { id, text })?;
    settle(&mut c)
}

pub fn answer(paths: &Paths, id: u32, how: Reply) -> Result<()> {
    only_person(tr("回答 agent 的問題"))?;
    let mut c = connect(paths)?;
    let l = local(&mut c)?;
    let t = find(&l, id)?;
    if t.pane != Pane::NeedsYou {
        bail!(trf!("「{}」現在沒有在問問題（{}）", t.name, t.pane.text()));
    }
    c.send(&match how {
        Reply::Press(key) => ToLocal::Press { id, key },
        Reply::Pick(n) => match t.choices.iter().find(|c| c.key == n) {
            Some(c) => ToLocal::Choose { id, choice: c.clone() },
            None if t.choices.is_empty() => bail!(trf!("它問的不是選擇題，先用 colla peek {} 看它在問什麼", id)),
            None => bail!(trf!("沒有 {} 這個選項。可以選的是：\n{}", n, options(t).join("\n"))),
        },
    })?;
    settle(&mut c)
}

/// 等 node 處理完前面的動作再離開。做不到的時候，它會說原因。
fn settle(c: &mut Client) -> Result<()> {
    c.send(&ToLocal::Watch { proto: LOCAL })?;
    while let Some(m) = c.recv::<ToUi>(Duration::from_secs(4))? {
        match m {
            ToUi::Notice { text } => bail!(text),
            ToUi::State(_) => break,
            _ => {}
        }
    }
    Ok(())
}

/// 等到全部停下來。有人在等回答時馬上結束，代碼是 3；時間到是 124。
pub fn wait(paths: &Paths, ids: &[u32], seconds: Option<u64>) -> Result<()> {
    let mut c = connect(paths)?;
    let mut l = local(&mut c)?;
    let end = seconds.map(|s| Instant::now() + Duration::from_secs(s));
    loop {
        let mut busy = false;
        for id in ids {
            let t = find(&l, *id)?;
            if t.pane == Pane::NeedsYou {
                eprintln!("{}", trf!("{} 「{}」在等人回答", t.id, t.name));
                options(t).iter().for_each(|o| eprintln!("  {o}"));
                std::process::exit(3);
            }
            // 剛開始的幾秒可能還沒有動靜
            busy |= t.pane == Pane::Working || t.counting || t.pane == Pane::Idle && sys::now() - t.since < 3;
        }
        if !busy {
            for t in ids.iter().filter_map(|id| l.sessions.iter().find(|t| t.id == *id)) {
                println!("{}", trf!("{} {} 改 {}", t.id, state_word(t.pane), t.changed));
            }
            return Ok(());
        }
        if end.is_some_and(|e| Instant::now() > e) {
            eprintln!("{}", tr("時間到了，還沒做完"));
            std::process::exit(124);
        }
        // 沒有新狀態時也要定期檢查
        if let Ok(Some(ToUi::State(new))) = c.recv::<ToUi>(Duration::from_secs(1)) {
            l = *new;
        }
    }
}

/// `3` 是自己的 agent，`#18` 是派工的結果。
pub fn work(s: &str) -> Result<Work, String> {
    match s.strip_prefix('#') {
        Some(n) => n.parse().map(Work::Job).map_err(|_| tr("工作編號要像 #18").into()),
        None => s.parse().map(Work::Session).map_err(|_| tr("填 colla ls 裡的編號，或派工的 #編號").into()),
    }
}

pub fn diff(paths: &Paths, of: Work, stat: bool) -> Result<()> {
    let mut c = connect(paths)?;
    let l = local(&mut c)?;
    if let Work::Session(id) = of {
        find(&l, id)?;
    }
    c.send(&ToLocal::Diff { of })?;
    while let Some(m) = c.recv::<ToUi>(Duration::from_secs(60))? {
        let ToUi::Diff { of: x, diff } = m else { continue };
        if x != of {
            continue;
        }
        if !diff.error.is_empty() {
            bail!(diff.error);
        }
        if stat {
            for f in &diff.files {
                println!("{:>5} {:>5}  {}", format!("+{}", f.add), format!("-{}", f.del), f.path);
            }
            return Ok(());
        }
        for line in diff.text.lines() {
            let code = match line.as_bytes().first() {
                _ if line.starts_with("diff --git") => "1",
                Some(b'+') => "32",
                Some(b'-') => "31",
                Some(b'@') => "36",
                _ => "",
            };
            println!("{}", paint(line, code));
        }
        if diff.more {
            eprintln!("{}", tr("後面還有，太長了沒有顯示"));
        }
        return Ok(());
    }
    bail!(tr("node 中斷了"))
}

pub fn merge(paths: &Paths, of: Work, keep: bool) -> Result<()> {
    only_person(tr("合併改動"))?;
    let mut c = connect(paths)?;
    let l = local(&mut c)?;
    if let Work::Session(id) = of {
        let t = find(&l, id)?;
        if t.pane == Pane::Working {
            bail!(trf!("「{}」還在做事。先用 colla wait {} 等它停下來", t.name, id));
        }
    }
    c.send(&ToLocal::Merge { of, close: !keep })?;
    while let Some(m) = c.recv::<ToUi>(Duration::from_secs(120))? {
        match m {
            ToUi::Merged { of: x, result } if x == of => {
                if result.ok {
                    println!("{}", result.text);
                    return Ok(());
                }
                bail!("{}{}", result.text, result.conflicts.iter().map(|f| format!("\n  {f}")).collect::<String>());
            }
            _ => {}
        }
    }
    bail!(tr("node 中斷了"))
}

pub fn close(paths: &Paths, id: u32, drop: bool) -> Result<()> {
    if drop {
        only_person(tr("丟掉改動"))?;
    }
    let mut c = connect(paths)?;
    let l = local(&mut c)?;
    let t = find(&l, id)?;
    let id = t.id;
    c.send(&ToLocal::Close { id, drop })?;
    while let Some(m) = c.recv::<ToUi>(Duration::from_secs(60))? {
        match m {
            ToUi::Closed { id: x, text } if x == id => {
                if !text.is_empty() {
                    println!("{text}");
                }
                return Ok(());
            }
            _ => {}
        }
    }
    bail!(tr("node 中斷了"))
}

/// 給 agent 的 hook 使用。不在 colla 裡、或 node 沒開時，安靜地結束，不能影響 agent。
pub fn signal(paths: &Paths, told: Told) {
    let Some(id) = std::env::var("COLLA_SESSION").ok().and_then(|s| s.parse().ok()) else { return };
    let pane = match told {
        Told::Working => Pane::Working,
        Told::Waiting => Pane::NeedsYou,
        Told::Done => Pane::Done,
    };
    if let Ok(s) = std::os::unix::net::UnixStream::connect(paths.sock()) {
        let _ = Client::new(s).and_then(|mut c| c.send(&ToLocal::Signal { id, pane }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_and_jobs_are_told_apart() {
        assert_eq!(work("3"), Ok(Work::Session(3)));
        assert_eq!(work("#18"), Ok(Work::Job(18)));
        assert!(work("x").is_err() && work("#").is_err());
    }
}
