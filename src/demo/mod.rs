//! `colla demo`：在暫存資料夾裡啟動真正的 hub 與 node，再加上幾位虛構的同事和兩個模擬的 agent。
//!
//! 不需要安裝 hub、Podman 或任何 agent。家目錄也換成暫存的，所以不會讀寫使用者自己的檔案，
//! 只有選過的語言與配色會留到平常使用。

pub mod agent;

use std::fs;
use std::io::BufReader;
use std::net::SocketAddr;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::hub::core::Rules;
use crate::hub::{self, WebOptions};
use crate::lang::{self, tl, tlf, tr, trf, why};
use crate::node::cli;
use crate::node::config::{self, AgentConfig, Config, Paths, Taste};
use crate::node::{self, job};
use crate::proto::*;
use crate::{sys, tui, wire};

struct Actor {
    name: &'static str,
    species: &'static str,
    pet: String,
    scarf: u8,
    donate: Donate,
    cli: &'static str,
}

fn cast() -> [Actor; 4] {
    let give = |on, from, to, left| Donate { on, per_week: 5, from, to, left };
    [
        Actor {
            name: "amy",
            species: "leopardcat",
            pet: tl("麻糬"),
            scarf: 0,
            donate: give(true, 0, 0, 3),
            cli: "OpenCode",
        },
        Actor {
            name: "ben",
            species: "blackbear",
            pet: tl("阿熊"),
            scarf: 1,
            donate: give(true, 19, 8, 5),
            cli: "Grok Build",
        },
        Actor {
            name: "cathy",
            species: "bluemagpie",
            pet: tl("小藍"),
            scarf: 3,
            donate: give(false, 0, 0, 0),
            cli: "",
        },
        Actor {
            name: "dylan",
            species: "pangolin",
            pet: tl("鱗鱗"),
            scarf: 4,
            donate: give(true, 0, 0, 2),
            cli: "Cursor",
        },
    ]
}

/// 結束時刪除的暫存資料夾。
struct Stage(PathBuf);

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 終端機直接被關掉時，來不及刪除資料夾。下次執行時補刪沒有人在用的。
fn sweep(tmp: &Path) {
    for e in fs::read_dir(tmp).into_iter().flatten().flatten() {
        let mine = e.metadata().is_ok_and(|m| m.is_dir() && m.uid() == sys::uid());
        let named = e.file_name().to_string_lossy().starts_with("colla-demo-");
        if mine && named && UnixStream::connect(e.path().join("hub.sock")).is_err() {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

/// 示範用的檔案位置。
fn paths(dir: &Path) -> Paths {
    Paths { home: dir.into(), state: dir.join("node"), config: dir.join("none") }
}

/// 示範時換過的語言與配色，平常使用時也照用。
fn keep(mine: &Paths, before: Taste, after: Taste) {
    let mut t = Taste::load(mine);
    if after.lang != before.lang {
        t.lang = after.lang;
    }
    if after.theme != before.theme {
        t.theme = after.theme;
    }
    if after != before {
        t.save(mine);
    }
}

pub fn run(web: Option<SocketAddr>, headless: bool) -> Result<()> {
    sweep(&std::env::temp_dir());
    let stage = Stage(std::env::temp_dir().join(format!("colla-demo-{}", sys::hex(&sys::random::<4>()))));
    let dir = stage.0.clone();
    for d in ["jobs", "node"] {
        sys::private_dir(&dir.join(d))?;
    }
    let project = sample(&dir)?;
    let (paths, mine) = (paths(&dir), Paths::new()?);
    let theme = Taste::load(&mine).theme(&config::load(&mine).map(|c| c.ui).unwrap_or_default());
    let before = Taste { lang: Some(lang::now()), theme: Some(theme), ..Taste::default() };
    before.save(&paths);
    let me = sys::me().map_or_else(|_| "me".into(), |u| u.name);
    let mut everyone: Vec<String> = cast().iter().map(|a| a.name.into()).collect();
    everyone.push(me.clone());
    let repos = ["uart-fw", "boot-rom", "bsp"].map(|n| Repo { name: n.into(), members: everyone.clone() });

    let sock = dir.join("hub.sock");
    let opt = hub::Options {
        sock: sock.clone(),
        data: None,
        dept: Some(tl("韌體部")),
        rules: Rules { admins: vec![me.clone()], ..Rules::default() },
        web: web.map(|listen| WebOptions { listen, url: None, cert: None, key: None, wall: true }),
        usage_user: None,
        demo: Some(repos.to_vec()),
    };
    // 畫面開啟後，其他執行緒的訊息會弄亂畫面，所以先導到檔案
    if !headless {
        quiet_stderr(&dir.join("log"));
    }
    std::thread::spawn(move || {
        if let Err(e) = hub::run(opt) {
            eprintln!("{}", trf!("hub：{}", why(&e)));
        }
    });
    wait_for(&sock)?;

    let command = |kind: &str| -> Result<String> {
        let quote = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"));
        Ok(format!("{} demo-agent {kind} --within {}", quote(&std::env::current_exe()?), quote(&dir)))
    };
    let actor = |id: &str, name: String| -> Result<Agent> {
        let command = command(id)?;
        Ok(Agent { id: id.into(), name, prompt: "env".into(), usage: agent::USAGE.into(), command, ..Agent::default() })
    };
    let cfg = Config {
        hub: sock.clone(),
        jobs: dir.join("jobs"),
        skills: dir.join("skills"),
        agent: AgentConfig { command: command("quick")?, ..cli::of("").defaults() },
        agents: vec![actor("quick", tl("快手"))?, actor("careful", tl("細心"))?],
        ..Config::default()
    };
    let (c, p) = (cfg.clone(), paths.clone());
    let who = me.clone();
    std::thread::spawn(move || {
        if let Err(e) = node::run(c, p, Some(who)) {
            eprintln!("{}", trf!("node：{}", why(&e)));
        }
    });
    wait_for(&paths.sock())?;
    let mut c = wire::Client::new(UnixStream::connect(paths.sock())?)?;
    let share = Project { name: "uart-fw".into(), path: project.to_string_lossy().into(), notes: vec![] };
    c.send(&ToLocal::ShareProject(share))?;
    // 一打開就有兩個 agent 在做同一件事，可以看到完整的流程
    c.send(&ToLocal::Start(Start {
        agents: vec!["quick".into(), "careful".into()],
        dir: project.to_string_lossy().into(),
        task: tl("把 uart 的鮑率改成參數"),
        tree: true,
        rows: 32,
        cols: 94,
        ..Start::default()
    }))?;

    let cues: Vec<Sender<Cue>> = cast().into_iter().map(|a| act(a, &sock, &cfg)).collect::<Result<_>>()?;
    std::thread::spawn(move || direct(&cues, &me));

    if headless {
        c.send(&ToLocal::WebLink)?;
        while let Some(m) = c.recv::<ToUi>(Duration::from_secs(3600))? {
            if let ToUi::WebLink { url } = m {
                println!("{url}");
            }
        }
        return Ok(());
    }
    let done = tui::run(&paths, &project);
    keep(&mine, before, Taste::load(&paths));
    let _ = wire::Client::new(UnixStream::connect(paths.sock())?)?.send(&ToLocal::Quit);
    done
}

fn wait_for(sock: &Path) -> Result<()> {
    for _ in 0..100 {
        if UnixStream::connect(sock).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    anyhow::bail!(trf!("{} 沒有啟動", sock.display()))
}

fn quiet_stderr(log: &Path) {
    use std::os::fd::AsRawFd;
    if let Ok(f) = fs::File::create(log) {
        // SAFETY: 兩個都是有效的檔案描述子。
        unsafe { libc::dup2(f.as_raw_fd(), 2) };
    }
}

/// 一個小小的韌體專案，讓派工有東西可以帶。
fn sample(dir: &Path) -> Result<PathBuf> {
    let repo = dir.join("uart-fw");
    fs::create_dir_all(repo.join("src"))?;
    for (name, text) in [
        ("README.md", tr("# uart-fw\n\n示範用的小專案。\n")),
        ("src/uart.h", UART_H),
        ("src/uart.c", UART_C),
        ("src/main.c", MAIN_C),
    ] {
        fs::write(repo.join(name), text)?;
    }
    for (name, text) in [("misra-check", tl("檢查 MISRA C 規則")), ("timing-budget", tl("計算每個中斷的時間預算"))]
    {
        let at = dir.join("skills").join(name);
        fs::create_dir_all(&at)?;
        fs::write(at.join("SKILL.md"), format!("---\nname: {name}\ndescription: {text}\n---\n"))?;
    }
    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=demo", "-c", "user.email=demo@localhost"])
            .args(args)
            .output()
            .context(tr("示範需要 git"))?
            .status
            .success();
        anyhow::ensure!(ok, trf!("git {} 失敗", args.join(" ")));
        Ok(())
    };
    git(&["init", "-q", "-b", "main"])?;
    // 合併和 commit 需要名字。只寫在這個專案裡，不動使用者的設定
    git(&["config", "user.name", "colla demo"])?;
    git(&["config", "user.email", "demo@localhost"])?;
    git(&["add", "."])?;
    git(&["commit", "-q", "-m", "first"])?;
    Ok(repo)
}

const UART_H: &str = "\
#pragma once

typedef struct { unsigned cr1, brr, rto; } uart_t;

#define UART_CLK 48000000u
#define UART_CR1_RXNEIE (1u << 5)

void uart_init(uart_t *u);
";
const UART_C: &str = "\
#include \"uart.h\"

#define UART_RTO 32u

void uart_init(uart_t *u)
{
    u->brr = UART_CLK / 115200u;
    u->rto = UART_RTO;
    u->cr1 |= UART_CR1_RXNEIE;
}
";
const MAIN_C: &str = "\
#include \"uart.h\"

static uart_t console;

int main(void)
{
    uart_init(&console);
    for (;;) {
    }
}
";

// ------------------------------------------------------------------ 演員

enum Cue {
    Send(ToHub),
    Hub(ToNode),
}

/// 讓一位虛構同事上線，回傳用來下指示的管道。
fn act(a: Actor, hub: &Path, cfg: &Config) -> Result<Sender<Cue>> {
    let s = UnixStream::connect(hub)?;
    let out = wire::Out::new(&s)?;
    out.send(&ToHub::Hello {
        proto: PROTO,
        pet: Pet { species: a.species.into(), name: a.pet.clone(), scarf: a.scarf },
        donate: a.donate.clone(),
        skills: if a.name == "amy" { vec!["timing-check".into()] } else { vec![] },
        cli: a.cli.into(),
        tongues: true,
        running: vec![],
        demo_name: Some(a.name.into()),
    });
    let (tx, rx) = channel();
    let t = tx.clone();
    std::thread::spawn(move || {
        let mut r = BufReader::new(s);
        while let Ok(Some(m)) = wire::read::<ToNode>(&mut r) {
            if t.send(Cue::Hub(m)).is_err() {
                break;
            }
        }
    });
    let cfg = cfg.clone();
    std::thread::spawn(move || play(a, &out, &rx, &cfg));
    Ok(tx)
}

fn play(a: Actor, out: &wire::Out, rx: &Receiver<Cue>, cfg: &Config) {
    let mut left = a.donate.left;
    loop {
        let cue = match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(c) => c,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                out.send(&ToHub::Beat);
                continue;
            }
            Err(_) => return,
        };
        match cue {
            Cue::Send(m) => out.send(&m),
            Cue::Hub(ToNode::Offer(o)) => {
                let (job, attempt) = (o.job, o.attempt);
                if o.pool || o.mode == Mode::Ask {
                    out.send(&ToHub::Answer { job, attempt, answer: Answer::Accept });
                    continue;
                }
                // 改檔的工作要本人看過才會同意
                out.send(&ToHub::Answer { job, attempt, answer: Answer::Wait });
                out.send(&ToHub::Status { mood: Mood::Wait, doing: tlf!("有 {} 件等我核准", 1) });
                let out = out.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(9));
                    out.send(&ToHub::Answer { job, attempt, answer: Answer::Accept });
                });
            }
            Cue::Hub(ToNode::Deliver { job, attempt, .. }) => out.send(&ToHub::Delivered { job, attempt }),
            Cue::Hub(ToNode::Collect { job, .. }) => out.send(&ToHub::Collected { job }),
            Cue::Hub(ToNode::Start(o)) => {
                if o.pool {
                    left = left.saturating_sub(1);
                    out.send(&ToHub::Donate(Donate { left, ..a.donate.clone() }));
                }
                out.send(&ToHub::Status { mood: Mood::Work, doing: tlf!("幫 {} 跑 #{} {}", o.from, o.job, o.title) });
                let (out, cfg) = (out.clone(), cfg.clone());
                std::thread::spawn(move || {
                    let (job, attempt) = (o.job, o.attempt);
                    let outcome = pretend(&o, &cfg, &AtomicBool::new(false), &mut |line| {
                        out.send(&ToHub::Progress { job, attempt, line });
                    });
                    out.send(&ToHub::Finished { job, attempt, outcome });
                    out.send(&ToHub::Status { mood: Mood::Idle, doing: String::new() });
                });
            }
            Cue::Hub(_) => {}
        }
    }
}

/// 假裝執行 agent：慢慢回報進度，最後給出結果。
pub fn pretend(o: &Offer, cfg: &Config, stop: &AtomicBool, say: &mut dyn FnMut(String)) -> Outcome {
    let read = |p: &str| tlf!("讀 {}", p);
    let edit = |p: &str| tlf!("改 {}", p);
    let steps = match o.mode {
        Mode::Ask => vec![read("README.md"), tlf!("找 {}", "rto"), read("src/uart.c"), read("src/uart.h")],
        Mode::Edit => vec![
            read("README.md"),
            tlf!("找檔案 {}", "src/**/*.c"),
            read("src/uart.c"),
            edit("src/uart.c"),
            tlf!("跑 {}", "make test"),
            edit("README.md"),
            tlf!("跑 {}", "make test"),
        ],
    };
    for s in steps {
        for _ in 0..25 {
            if stop.load(Ordering::Relaxed) {
                return Outcome::Failed { reason: tl("已停止") };
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        say(s);
    }
    match o.mode {
        Mode::Ask if o.prompt.contains("kind: change") => Outcome::Answered {
            text: tl("---\nhandoff: 1\nbrief: 1.1\nstate: ready\n---\n## 我的理解\n照交接單做。\n## 做法\n改指定的檔。\n## 假設\n沒有。\n## 問題\n沒有。\n"),
        },
        Mode::Ask => Outcome::Answered { text: answer(&o.prompt) },
        Mode::Edit => match job::rehearse(cfg, o) {
            Ok(files) => Outcome::Changed {
                files,
                text: tl("---\nhandoff: 1\nbrief: 1.1\nresult: done\nrequirements: R1=met\n---\n## 改了什麼\n照說明改好了。\n## 證據\nR1 echo ok 看到 ok\n## 自己決定的事\n沒有。\n## 和交接單不同的地方\n沒有。\n## 還沒做\n沒有。\n## 人工驗收\n沒有。\n"),
            },
            Err(e) => Outcome::Failed { reason: format!("{e:#}") },
        },
    }
}

fn demo_brief(title: &str, project: &str) -> String {
    let body = tl("---\nkind: change\nproject: demo\nmay_change: [src, README.md]\nchecks:\n  - run: echo ok\n    expect: ok\n    proves: [R1]\n---\n## 目標\n完成這次修改\n## Requirement\n- R1 必須完成這次修改\n");
    format!("{title}\n{}", body.replace("project: demo", &format!("project: {project}")))
}

fn answer(prompt: &str) -> String {
    if prompt.contains("timeout") {
        tl("在 src/uart.c 的 uart_init()，UART_RTO 設成 32 個 bit time。\n鮑率 115200 時大約是 278 µs，之後沒收到新資料就會觸發。")
    } else if prompt.contains("CRC") {
        tl("用的是 CRC-32，多項式 0x04C11DB7，初始值全為 1，結果有反轉。\n計算範圍是映像標頭之後的全部內容。")
    } else {
        tl("我看過相關的檔案了，重點在 src/uart.c 的初始化順序。（這是示範模式的固定回答）")
    }
}

/// 照劇本進行，跑完就從中段重複，讓畫面一直有事情發生。
fn direct(cues: &[Sender<Cue>], me: &str) {
    let [amy, ben, cathy, dylan] = cues else { return };
    let say = |who: &Sender<Cue>, channel: &str, text: String| {
        let _ = who.send(Cue::Send(ToHub::Say { channel: channel.into(), text }));
    };
    let mood = |who: &Sender<Cue>, mood: Mood, doing: String| {
        let _ = who.send(Cue::Send(ToHub::Status { mood, doing }));
    };
    let ask = |who: &Sender<Cue>, channel: &str, to: Option<&str>, repo: &str, mode: Mode, prompt: String| {
        let spec = JobSpec {
            channel: channel.into(),
            to: to.map(Into::into),
            repo: Some(repo.into()),
            mode,
            prompt,
            skills: vec![],
            borrow: vec![],
            after: None,
        };
        let _ = who.send(Cue::Send(ToHub::New { ticket: 0, spec }));
    };
    let wait = |s: u64| std::thread::sleep(Duration::from_secs(s));

    let _ = amy.send(Cue::Send(ToHub::OpenChannel { channel: "uart".into() }));
    wait(1);
    say(amy, LOBBY, tl("早，我今天要把 uart 的 timeout 查完"));
    mood(amy, Mood::Work, tlf!("{} 個 agent 在跑", 2));
    wait(3);
    say(ben, LOBBY, tl("那個我之前也遇過，多半是 FIFO 水位的設定"));
    wait(2);
    ask(cathy, "uart", Some("ben"), "uart-fw", Mode::Ask, tl("RX timeout 是在哪裡設定的？"));
    wait(4);
    ask(dylan, LOBBY, None, "bsp", Mode::Edit, demo_brief(&tl("把 spi driver 裡的 magic number 換成巨集"), "bsp"));
    wait(5);
    ask(
        amy,
        LOBBY,
        Some(me),
        "boot-rom",
        Mode::Edit,
        demo_brief(
            &format!(
                "{}\n\n{}",
                tl("幫 CRC 檢查補上單元測試"),
                tl("至少包含空映像、最後一個位元組錯誤，以及長度不是 4 的倍數。")
            ),
            "boot-rom",
        ),
    );
    wait(3);
    say(amy, LOBBY, tlf!("@{} 我派了一件給你，方便的時候看一下", me));
    wait(25);
    let turns = [tl("RX timeout 的單位是什麼？"), tl("CRC 用的是哪一種多項式？")];
    for i in 0.. {
        if i % 2 == 0 {
            mood(amy, Mood::Idle, String::new());
        } else {
            mood(amy, Mood::Work, tlf!("{} 個 agent 在跑", 1));
        }
        ask(dylan, "uart", Some("cathy"), "uart-fw", Mode::Ask, turns[i % turns.len()].clone());
        wait(20);
        ask(cathy, LOBBY, Some("ben"), "bsp", Mode::Edit, demo_brief(&tl("整理 gpio 初始化，把重複的設定抽成表格"), "bsp"));
        wait(45);
        say(dylan, LOBBY, tl("收到，謝謝"));
        wait(30);
    }
}
