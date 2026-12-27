//! 每個人自己的 node：保管 agent 窗格、決定要不要接派工、執行沙箱。
//!
//! 所有狀態都由一個迴圈處理，其他執行緒只負責等待輸入並送來事件。

pub mod agent;
pub mod agents;
pub mod cli;
pub mod config;
pub mod job;
pub mod moved;
pub mod policy;
pub mod proxy;
pub mod sandbox;
pub mod screen;
pub mod session;
pub mod skills;
pub mod store;
pub mod trees;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;

use self::agent::Program;
use self::config::{Config, Paths, Taste};
use self::policy::{decide, Facts, Verdict};
use self::sandbox::Shop;
use self::session::{Saved, Term};
use self::store::Store;
use self::trees::Mark;
use crate::lang::{self, list_later, tl, tlf, trf};
use crate::proto::*;
use crate::{sprite, sys, wire};

pub enum Ev {
    HubUp(wire::Out),
    HubDown,
    Hub(ToNode),
    UiNew(u64, wire::Out),
    Ui(u64, ToLocal),
    UiGone(u64),
    /// 窗格編號、第幾次執行
    Output(u32, u32, Vec<u8>),
    Exited(u32, u32),
    Agents(Vec<Agent>),
    /// 開工前的準備做完了
    Ready {
        ui: u64,
        start: Start,
        list: Vec<(Agent, Option<Tree>, PathBuf)>,
        mark: Option<Mark>,
    },
    /// 重新記下從哪裡開始算改動
    Marked(u32, Option<Mark>),
    Counted {
        id: u32,
        changed: Option<u32>,
    },
    Merged {
        ui: u64,
        of: Work,
        close: bool,
        result: Merged,
    },
    Reply(u64, ToUi),
    Note(String),
    Closed(u32, String),
    Packed {
        ui: u64,
        draft: Draft,
        key: String,
        result: Result<job::Packed, String>,
    },
    Handed {
        job: i64,
        attempt: u32,
        result: Result<(), String>,
    },
    Progress {
        job: i64,
        attempt: u32,
        line: String,
    },
    Done {
        job: i64,
        attempt: u32,
        outcome: Outcome,
    },
    Fetched {
        job: i64,
        result: Result<String, String>,
    },
    Probed {
        ready: bool,
        limits: bool,
    },
}

/// 離開座位多久後，小動物就去睡覺。node 仍在線上，照樣接工作。
const AWAY: Duration = Duration::from_secs(15 * 60);

struct Ui {
    out: wire::Out,
    watching: bool,
    /// 正看著哪一個窗格
    look: Option<u32>,
    /// 正在看總覽
    peek: bool,
}

struct Run {
    info: RunningJob,
    attempt: u32,
    pool: bool,
    stop: Arc<AtomicBool>,
}

/// 等 hub 給編號的派工
struct Sent {
    ui: u64,
    draft: Draft,
    key: String,
    left_out: Vec<String>,
}

struct Node {
    cfg: Config,
    paths: Paths,
    store: Store,
    me: String,
    admin: bool,
    hub: State,
    link: Option<wire::Out>,
    uis: HashMap<u64, Ui>,
    terms: BTreeMap<u32, Term>,
    approvals: Vec<Offer>,
    running: HashMap<i64, Run>,
    sent: HashMap<u64, Sent>,
    /// 要求登入連結的人，依序回覆。連結不能出現在其他畫面上
    asked: VecDeque<u64>,
    next: u64,
    skills: Vec<String>,
    agents: Vec<Agent>,
    colors: Colors,
    searched: Instant,
    /// 上次告訴 hub 的狀態
    told: (Mood, String),
    seen: Instant,
    ready: bool,
    limits: bool,
    demo: Option<String>,
    dirty: bool,
    tx: Sender<Ev>,
}

/// 執行 node。`demo` 有值時扮演指定的成員，而且不使用真正的沙箱。
pub fn run(cfg: Config, paths: Paths, demo: Option<String>) -> Result<()> {
    sys::private_dir(&paths.state)?;
    let listener = crate::hub::bind(&paths.sock(), 0o600)?;
    Taste::welcome(&paths);
    let store = Store::open(paths.state.join("state.json"))?;
    let (tx, rx) = channel();

    let t = tx.clone();
    std::thread::spawn(move || {
        for (id, s) in (1u64..).zip(listener.incoming().flatten()) {
            // 只接受自己的行程
            if wire::peer_uid(&s).ok() != Some(sys::uid()) {
                continue;
            }
            let t = t.clone();
            std::thread::spawn(move || {
                let _ = serve(id, &s, &t);
                let _ = t.send(Ev::UiGone(id));
            });
        }
    });
    let (t, sock, image) = (tx.clone(), cfg.hub.clone(), cfg.image.clone());
    let (work, real) = (paths.state.join("work"), demo.is_none());
    std::thread::spawn(move || {
        if real {
            // 上次異常結束時可能留下容器與副本。Podman 要一秒左右才有回應，所以不讓畫面等它
            sandbox::sweep();
            sandbox::wipe(&work);
            let ready = sandbox::has_image(&image);
            let _ = t.send(Ev::Probed { ready, limits: false });
            let t = t.clone();
            std::thread::spawn(move || {
                let limits = ready && sandbox::supports_limits(&image);
                let _ = t.send(Ev::Probed { ready, limits });
            });
        }
        // 知道自己能不能接工作之後，才告訴 hub 我在線上
        keep_linked(&sock, &t);
    });
    let me = match &demo {
        Some(n) => n.clone(),
        None => sys::me()?.name,
    };
    eprintln!("{}", trf!("node 已啟動：{}", paths.sock().display()));
    let terms = store.data.sessions.iter().map(|m| (m.id, Term::new(m.clone()))).collect();
    let mut node = Node {
        // 找齊之前先空著，才不會有人以為只有終端機可以用
        agents: if demo.is_some() { agents::only(&cfg.agents) } else { Vec::new() },
        colors: Colors::default(),
        searched: Instant::now(),
        skills: skills::list(&paths.home, &cfg.skills),
        cfg,
        paths,
        store,
        me,
        admin: false,
        hub: State::default(),
        link: None,
        uis: HashMap::new(),
        terms,
        approvals: Vec::new(),
        running: HashMap::new(),
        sent: HashMap::new(),
        asked: VecDeque::new(),
        next: 1,
        told: (Mood::Sleep, String::new()),
        seen: Instant::now(),
        ready: demo.is_some(),
        limits: false,
        demo,
        dirty: true,
        tx,
    };
    node.search();
    for id in node.terms.keys().copied().collect::<Vec<_>>() {
        node.count(id);
    }
    node.run(&rx)
}

pub fn from_base64(b: &[u8]) -> Option<String> {
    use base64::prelude::*;
    String::from_utf8(BASE64_STANDARD.decode(b).ok()?).ok()
}

/// 替 agent 的改動寫 commit 訊息。
fn message(m: &Saved) -> String {
    let title = if m.task.is_empty() { m.name.clone() } else { title_of(&m.task) };
    // 寫進 git 的是看得懂的文字
    lang::show(&trf!("{}\n\n由 {} 完成（colla）", title, m.agent.name))
}

fn serve(id: u64, s: &UnixStream, tx: &Sender<Ev>) -> Result<()> {
    let _ = tx.send(Ev::UiNew(id, wire::Out::new(s)?));
    let mut r = BufReader::new(s.try_clone()?);
    while let Some(m) = wire::read::<ToLocal>(&mut r)? {
        if tx.send(Ev::Ui(id, m)).is_err() {
            break;
        }
    }
    Ok(())
}

/// 保持與 hub 的連線，斷了就每兩秒重試。
fn keep_linked(sock: &Path, tx: &Sender<Ev>) {
    loop {
        if let Ok(s) = UnixStream::connect(sock) {
            if let Ok(out) = wire::Out::new(&s) {
                let _ = tx.send(Ev::HubUp(out));
                let mut r = BufReader::new(s);
                while let Ok(Some(m)) = wire::read::<ToNode>(&mut r) {
                    // 被拒絕就不要一直重試，隔久一點再說
                    let refused = matches!(m, ToNode::Refused { .. });
                    if tx.send(Ev::Hub(m)).is_err() {
                        return;
                    }
                    if refused {
                        std::thread::sleep(Duration::from_secs(30));
                    }
                }
                if tx.send(Ev::HubDown).is_err() {
                    return;
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

impl Node {
    fn run(mut self, rx: &Receiver<Ev>) -> Result<()> {
        let (mut tick, mut slow, mut pushed) = (Instant::now(), Instant::now(), Instant::now());
        let mut peeked = Instant::now();
        loop {
            let wait = if self.dirty || self.terms.values().any(|t| !t.fresh.is_empty()) { 20 } else { 200 };
            match rx.recv_timeout(Duration::from_millis(wait)) {
                Ok(ev) => {
                    if self.event(ev) {
                        return Ok(());
                    }
                    for _ in 0..200 {
                        let Ok(ev) = rx.try_recv() else { break };
                        if self.event(ev) {
                            return Ok(());
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            self.terms.values_mut().for_each(Term::steer);
            self.flush();
            if tick.elapsed() >= Duration::from_millis(400) {
                tick = Instant::now();
                self.judge();
                self.report();
            }
            if peeked.elapsed() >= Duration::from_millis(250) {
                peeked = Instant::now();
                self.peek();
            }
            if slow.elapsed() >= Duration::from_secs(10) {
                slow = Instant::now();
                self.tell(&ToHub::Beat);
                let skills = skills::list(&self.paths.home, &self.cfg.skills);
                self.dirty |= skills != self.skills;
                self.skills = skills;
            }
            if self.dirty && pushed.elapsed() >= Duration::from_millis(50) {
                pushed = Instant::now();
                self.dirty = false;
                let line = wire::line(&ToUi::State(Box::new(self.local())));
                for u in self.uis.values().filter(|u| u.watching) {
                    u.out.send_raw(line.clone());
                }
            }
        }
    }

    // ------------------------------------------------------------ 送出

    fn tell(&self, m: &ToHub) -> bool {
        match &self.link {
            Some(l) => {
                l.send(m);
                true
            }
            None => false,
        }
    }

    fn show(&self, m: &ToUi) {
        let line = wire::line(m);
        for u in self.uis.values() {
            u.out.send_raw(line.clone());
        }
    }

    fn reply(&self, ui: u64, m: &ToUi) {
        if let Some(u) = self.uis.get(&ui) {
            u.out.send(m);
        }
    }

    /// 用哪一個 CLI 幫同事執行。還沒通過隔離測試就是空的。
    fn helper(&self) -> &'static str {
        let ready = self.demo.is_some() || self.store.data.checked.as_ref().is_some_and(|c| c.passed);
        if ready {
            cli::of(&self.cfg.agent.program).name()
        } else {
            ""
        }
    }

    /// 回答了 agent 的問題。選不到的時候，告訴按的人為什麼。
    fn answered(&mut self, ui: u64, done: Result<()>) {
        self.dirty = true;
        if let Err(e) = done {
            self.reply(ui, &ToUi::Notice { text: format!("{e:#}") });
        }
    }

    fn notice(&self, text: impl Into<String>) {
        self.show(&ToUi::Notice { text: text.into() });
    }

    fn save(&mut self) {
        self.dirty = true;
        if let Err(e) = self.store.save() {
            self.notice(format!("{e:#}"));
        }
    }

    fn local(&self) -> Local {
        let mut running: Vec<RunningJob> = self.running.values().map(|r| r.info.clone()).collect();
        running.sort_by_key(|r| r.since);
        Local {
            me: self.me.clone(),
            admin: self.admin,
            linked: self.link.is_some(),
            hub: self.hub.clone(),
            sessions: self
                .terms
                .iter()
                .map(|(id, t)| Session {
                    id: *id,
                    name: t.name(),
                    dir: t.meta.dir.clone(),
                    agent: t.meta.agent.clone(),
                    pane: t.pane,
                    since: t.since,
                    task: t.meta.task.clone(),
                    group: t.meta.group,
                    tree: t.meta.tree.clone(),
                    changed: t.changed,
                    counting: t.counting,
                    spent: t.spent,
                    choices: t.choices.clone(),
                })
                .collect(),
            approvals: self.approvals.clone(),
            running,
            projects: self.store.data.projects.clone(),
            skills: self.skills.clone(),
            shared: self.store.data.shared.clone(),
            pet: self.store.data.pet.clone(),
            donate: self.store.donate(sys::now()),
            checked: self.store.data.checked.clone(),
            command: self.cfg.agent.command.clone(),
            ready: self.ready,
            demo: self.demo.is_some(),
            agents: self.agents.clone(),
            team: self.store.data.team || self.demo.is_some(),
            merged: self.store.data.merged.clone(),
        }
    }

    // ------------------------------------------------------------ 自己的 agent

    /// 找找看裝了哪些 agent。登入 shell 可能要跑一陣子，所以在背景做。
    fn search(&mut self) {
        if self.demo.is_some() {
            return;
        }
        self.searched = Instant::now();
        let (tx, custom, default) = (self.tx.clone(), self.cfg.agents.clone(), self.cfg.agent.command.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Ev::Agents(agents::find(&custom, &default)));
        });
    }

    fn judge(&mut self) {
        let mut stopped = Vec::new();
        for (id, t) in &mut self.terms {
            let seen = self.uis.values().any(|u| u.look == Some(*id));
            if t.judge(seen) {
                self.dirty = true;
                if t.pane != Pane::Working {
                    stopped.push(*id);
                }
            }
        }
        // 停下來的時候才算改了哪些檔案，大型 repo 才不會一直掃描
        for id in stopped {
            self.count(id);
        }
    }

    fn count(&mut self, id: u32) {
        let Some(t) = self.terms.get_mut(&id).filter(|t| !t.counting) else { return };
        if t.meta.mark.is_none() && t.meta.tree.is_none() {
            return;
        }
        t.counting = true;
        let (meta, tx) = (t.meta.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let changed = trees::count(Path::new(&meta.dir), meta.mark.as_ref(), meta.tree.as_ref()).ok();
            let _ = tx.send(Ev::Counted { id, changed });
        });
    }

    /// 把有變動的縮小畫面送給正在看總覽的人。
    fn peek(&mut self) {
        if !self.uis.values().any(|u| u.peek) {
            return;
        }
        for (id, t) in self.terms.iter_mut().filter(|(_, t)| t.moved) {
            t.moved = false;
            let line = wire::line(&ToUi::Peek { id: *id, cols: t.size().1, lines: t.peek(40) });
            for u in self.uis.values().filter(|u| u.peek) {
                u.out.send_raw(line.clone());
            }
        }
    }

    fn remember(&mut self) {
        // 看剩餘量的不用留著，下次再看就是新的數字
        let keep = self.terms.values().map(|t| &t.meta).filter(|m| !m.agent.is_usage(&m.task));
        self.store.data.sessions = keep.cloned().collect();
        self.save();
    }

    /// 開工。開獨立副本可能要一點時間，所以在背景準備。
    fn begin(&mut self, ui: u64, mut s: Start) {
        let command = s.command.trim();
        let mut picks: Vec<Agent> = if command.is_empty() {
            s.agents.iter().filter_map(|id| self.agents.iter().find(|a| a.id == *id).cloned()).collect()
        } else {
            vec![agents::from_command(command)]
        };
        let fail = |error: String| ToUi::Started { ticket: s.ticket, ids: Vec::new(), error };
        if picks.is_empty() {
            return self.reply(ui, &fail(tl("還沒選要用哪個 agent")));
        }
        if s.usage {
            s.task = picks.iter_mut().find_map(agents::ask_usage).unwrap_or_default();
        }
        if s.task.len() > 100_000 {
            return self.reply(ui, &fail(tl("工作內容太長。先存成檔案，再請 agent 讀那個檔案")));
        }
        let dir = match sys::folder(&s.dir, &self.paths.home) {
            Ok(d) => d,
            Err(e) => return self.reply(ui, &fail(e)),
        };
        let (tx, spare) = (self.tx.clone(), self.paths.state.join("trees"));
        std::thread::spawn(move || {
            let about = if s.task.trim().is_empty() { &s.name } else { &s.task };
            let mut list: Vec<(Agent, Option<Tree>, PathBuf)> = Vec::new();
            for a in &picks {
                if !s.tree {
                    list.push((a.clone(), None, dir.clone()));
                    continue;
                }
                match trees::create(&dir, &trees::slug(about, &a.id, picks.len() > 1), &spare) {
                    Ok((tree, at, notes)) => {
                        if list.is_empty() {
                            notes.into_iter().for_each(|n| drop(tx.send(Ev::Note(n))));
                        }
                        list.push((a.clone(), Some(tree), at));
                    }
                    Err(e) => {
                        for t in list.iter().filter_map(|l| l.1.as_ref()) {
                            let _ = trees::remove(t, true);
                        }
                        let error = format!("{e:#}");
                        let _ = tx.send(Ev::Reply(ui, ToUi::Started { ticket: s.ticket, ids: Vec::new(), error }));
                        return;
                    }
                }
            }
            let mark = if s.tree { None } else { trees::mark(&dir) };
            let _ = tx.send(Ev::Ready { ui, start: s, list, mark });
        });
    }

    fn ready(&mut self, ui: u64, s: &Start, list: Vec<(Agent, Option<Tree>, PathBuf)>, mark: Option<&Mark>) {
        let many = list.len() > 1;
        let group = if many { self.terms.values().map(|t| t.meta.group).max().unwrap_or(0) + 1 } else { 0 };
        let title = fit(&title_of(&s.task), 40);
        let (mut ids, mut error) = (Vec::new(), String::new());
        // 編號一直往上加，太長了才從頭開始
        if self.terms.is_empty() && self.store.data.last >= 99 {
            self.store.data.last = 0;
        }
        for (agent, tree, at) in list {
            self.store.data.last += 1;
            let id = self.store.data.last;
            let unnamed = s.name.trim().is_empty() && s.task.trim().is_empty();
            let about = match (s.name.trim(), s.task.trim()) {
                ("", _) => title.clone(),
                (n, _) => n.into(),
            };
            let name = match (unnamed, many) {
                (true, _) => self.unused(&agent.name),
                (_, true) => tlf!("{}：{}", agent.name, about),
                _ => about,
            };
            let meta = Saved {
                id,
                name,
                unnamed: unnamed && agent.id != agents::SHELL,
                dir: at.to_string_lossy().into(),
                agent,
                task: s.task.trim().into(),
                group,
                tree,
                mark: mark.cloned(),
            };
            let mut t = Term::new(meta);
            if let Err(e) = t.start(false, s.rows, s.cols, &self.colors, &self.tx) {
                error = format!("{e:#}");
            }
            self.terms.insert(id, t);
            ids.push(id);
        }
        self.remember();
        self.reply(ui, &ToUi::Started { ticket: s.ticket, ids, error });
    }

    /// 還沒有人用的名稱：Codex、Codex 2、Codex 3…
    fn unused(&self, name: &str) -> String {
        let free = |s: &String| !self.terms.values().any(|t| t.meta.name == *s);
        let more = (2..).map(|n| format!("{name} {n}"));
        [name.to_string()].into_iter().chain(more).find(free).unwrap_or_default()
    }

    /// 收掉一個窗格。`merged` 代表改動已經合併了。
    fn put_away(&mut self, id: u32, drop: bool, merged: bool) {
        let Some(mut t) = self.terms.remove(&id) else { return };
        t.kill();
        self.remember();
        let Some(tree) = t.meta.tree.take() else {
            return self.show(&ToUi::Closed { id, text: String::new() });
        };
        let (tx, message) = (self.tx.clone(), message(&t.meta));
        std::thread::spawn(move || {
            // 等程式真的結束，才動它的資料夾
            std::thread::sleep(Duration::from_millis(300));
            let done = if drop || merged {
                trees::remove(&tree, drop).map(|()| None)
            } else {
                trees::put_away(&tree, &message)
            };
            let text = match done {
                Ok(None) => String::new(),
                Ok(Some(b)) => tlf!("改動留在 branch {}，之後可以用 git merge {} 合併", b, b),
                Err(e) => tlf!("副本還留在 {}：{}", tree.path, format_args!("{:#}", e)),
            };
            let _ = tx.send(Ev::Closed(id, text));
        });
    }

    /// 派工結果所在的 repo 和 branch。
    fn result_of(&self, job: i64) -> std::result::Result<(PathBuf, String, Duration), String> {
        let j = self.hub.jobs.iter().find(|j| j.id == job).ok_or(tlf!("找不到 #{}", job))?;
        let repo = j.repo.as_ref().ok_or(tlf!("#{} 沒有帶專案", job))?;
        if j.stage != Stage::Done {
            return Err(tlf!("#{} 還沒做完", job));
        }
        if matches!(j.label, Label::Answered | Label::NoChange | Label::Failed | Label::Cancelled) {
            return Err(tlf!("#{} 沒有留下改動", job));
        }
        let p = self.store.data.projects.iter().find(|p| p.name == *repo);
        // 同名的 branch 已經存在時，結果會放在別的名稱
        let saved = std::fs::read_to_string(self.paths.result(job).with_extension("branch"));
        let branch = saved.unwrap_or_else(|_| format!("colla/{job}"));
        // 剛做完的工作，結果可能還在搬過來
        let fresh = j.label == Label::Review && j.ended.is_some_and(|t| sys::now() - t < 60);
        let wait = Duration::from_secs(if fresh { 15 } else { 0 });
        Ok((p.ok_or(tlf!("你還沒登記專案 {}", repo))?.path.clone().into(), branch, wait))
    }

    fn diff(&mut self, ui: u64, of: Work) {
        let tx = self.tx.clone();
        let look: Box<dyn FnOnce() -> Result<Diff> + Send> = match of {
            Work::Session(id) => {
                let Some(m) = self.terms.get(&id).map(|t| t.meta.clone()) else { return };
                Box::new(move || trees::diff(Path::new(&m.dir), m.mark.as_ref(), m.tree.as_ref()))
            }
            Work::Job(id) => match self.result_of(id) {
                Ok((root, branch, wait)) => Box::new(move || {
                    trees::arrive(&root, &branch, wait);
                    trees::branch_diff(&root, &branch)
                }),
                Err(error) => {
                    return self.reply(ui, &ToUi::Diff { of, diff: Diff { error, ..Diff::default() } });
                }
            },
        };
        std::thread::spawn(move || {
            let diff = look().unwrap_or_else(|e| Diff { error: format!("{e:#}"), ..Diff::default() });
            let _ = tx.send(Ev::Reply(ui, ToUi::Diff { of, diff }));
        });
    }

    fn merge(&mut self, ui: u64, of: Work, close: bool) {
        let tx = self.tx.clone();
        let fail = |text: String| ToUi::Merged { of, result: Merged { text, ..Merged::default() } };
        let work: Box<dyn FnOnce() -> Result<Merged> + Send> = match of {
            Work::Session(id) => {
                let Some(m) = self.terms.get(&id).map(|t| t.meta.clone()) else { return };
                let Some(tree) = m.tree.clone() else {
                    return self.reply(ui, &fail(tl("它直接改在原本的資料夾裡，不需要合併")));
                };
                Box::new(move || {
                    trees::commit(&tree, &message(&m))?;
                    trees::merge(Path::new(&tree.root), &tree.branch, Some(&tree.onto))
                })
            }
            Work::Job(id) => match self.result_of(id) {
                Ok((root, branch, wait)) => Box::new(move || {
                    trees::arrive(&root, &branch, wait);
                    trees::merge(&root, &branch, None)
                }),
                Err(e) => return self.reply(ui, &fail(e)),
            },
        };
        std::thread::spawn(move || {
            let result = work().unwrap_or_else(|e| Merged { text: format!("{e:#}"), ..Merged::default() });
            let _ = tx.send(Ev::Merged { ui, of, close, result });
        });
    }

    /// 把窗格的新輸出送給正在看的 TUI。輸出太多時改送整個畫面。
    fn flush(&mut self) {
        use base64::prelude::*;
        for (id, t) in &mut self.terms {
            if t.fresh.is_empty() {
                continue;
            }
            let bytes = std::mem::take(&mut t.fresh);
            let m = if bytes.len() > 256 * 1024 {
                let (rows, cols, back, data) = t.snapshot(0);
                ToUi::Screen { id: *id, rows, cols, back, data }
            } else {
                ToUi::Bytes { id: *id, data: BASE64_STANDARD.encode(bytes) }
            };
            let line = wire::line(&m);
            for v in &t.viewers {
                if let Some(u) = self.uis.get(v) {
                    u.out.send_raw(line.clone());
                }
            }
        }
    }

    /// 告訴 hub 我現在在做什麼。小動物的動作就是依照這個決定的。
    fn report(&mut self) {
        let busy = self.terms.values().filter(|t| t.pane == Pane::Working).count();
        let asked = self.terms.values().filter(|t| t.pane == Pane::NeedsYou).count();
        let watched = self.uis.values().any(|u| u.watching);
        if watched {
            self.seen = Instant::now();
        }
        let now = if !self.approvals.is_empty() {
            (Mood::Wait, tlf!("有 {} 件等我核准", self.approvals.len()))
        } else if let Some(r) = self.running.values().next() {
            (Mood::Work, tlf!("幫 {} 跑 #{} {}", r.info.from, r.info.job, r.info.title))
        } else if asked > 0 {
            (Mood::Wait, tl("agent 在等我回答"))
        } else if busy > 0 {
            (Mood::Work, tlf!("{} 個 agent 在跑", busy))
        } else if self.seen.elapsed() > AWAY {
            (Mood::Sleep, tl("不在座位"))
        } else {
            (Mood::Idle, String::new())
        };
        if now != self.told && self.tell(&ToHub::Status { mood: now.0, doing: now.1.clone() }) {
            self.told = now;
        }
    }

    // ------------------------------------------------------------ 事件

    /// 回傳 true 代表要結束。
    fn event(&mut self, ev: Ev) -> bool {
        match ev {
            Ev::HubUp(out) => {
                let pet = self.store.data.pet.clone().unwrap_or_else(|| Pet {
                    species: sprite::atlas().all[0].id.clone(),
                    name: String::new(),
                    scarf: 0,
                });
                out.send(&ToHub::Hello {
                    proto: PROTO,
                    pet,
                    donate: self.store.donate(sys::now()),
                    skills: self.store.data.shared.clone(),
                    cli: self.helper().into(),
                    tongues: true,
                    running: self.running.values().map(|r| (r.info.job, r.attempt)).collect(),
                    demo_name: self.demo.clone(),
                });
                self.link = Some(out);
                // 還有效的請求，hub 會重新送來
                self.approvals.clear();
                self.told = (Mood::Sleep, String::new());
                self.dirty = true;
            }
            Ev::HubDown => {
                self.link = None;
                self.asked.clear();
                self.dirty = true;
                for (_, s) in std::mem::take(&mut self.sent) {
                    self.reply(
                        s.ui,
                        &ToUi::Ticket { ticket: s.draft.ticket, job: None, error: tl("和 hub 的連線中斷了") },
                    );
                    job::tidy(&self.cfg, &self.paths, &s.key);
                }
            }
            Ev::Hub(m) => self.hub_says(m),
            Ev::UiNew(id, out) => {
                self.uis.insert(id, Ui { out, watching: false, look: None, peek: false });
            }
            Ev::UiGone(id) => {
                self.uis.remove(&id);
                for t in self.terms.values_mut() {
                    t.viewers.retain(|v| *v != id);
                }
            }
            Ev::Ui(id, m) => return self.ui_says(id, m),
            Ev::Output(id, run, b) => {
                if let Some(t) = self.terms.get_mut(&id).filter(|t| t.run == run) {
                    let was = t.name();
                    let copied = t.output(&b);
                    self.dirty |= t.name() != was;
                    if let Some(text) = copied {
                        for u in t.viewers.iter().filter_map(|v| self.uis.get(v)) {
                            u.out.send(&ToUi::Copied { text: text.clone() });
                        }
                    }
                }
            }
            Ev::Exited(id, run) => {
                if let Some(t) = self.terms.get_mut(&id).filter(|t| t.run == run) {
                    t.exited();
                    self.dirty = true;
                    self.count(id);
                }
            }
            Ev::Agents(list) => {
                self.dirty |= list != self.agents;
                self.agents = list;
            }
            Ev::Ready { ui, start, list, mark } => self.ready(ui, &start, list, mark.as_ref()),
            Ev::Marked(id, mark) => {
                if let Some(t) = self.terms.get_mut(&id) {
                    (t.meta.mark, t.changed) = (mark, 0);
                    self.remember();
                }
            }
            Ev::Counted { id, changed } => {
                if let Some(t) = self.terms.get_mut(&id) {
                    t.counting = false;
                    t.changed = changed.unwrap_or(t.changed);
                    self.dirty = true;
                }
            }
            Ev::Merged { ui, of, close, result } => {
                if result.ok {
                    match of {
                        Work::Session(id) if close => self.put_away(id, false, true),
                        Work::Session(_) => {}
                        Work::Job(id) => {
                            let done = &mut self.store.data.merged;
                            done.retain(|x| *x != id);
                            done.push(id);
                            let old = done.len().saturating_sub(500);
                            done.drain(..old);
                            self.save();
                        }
                    }
                    // 別的副本可能也包含剛合併的內容，重新算一次還差多少
                    for id in self.terms.keys().copied().collect::<Vec<_>>() {
                        self.count(id);
                    }
                }
                self.reply(ui, &ToUi::Merged { of, result });
            }
            Ev::Reply(ui, m) => self.reply(ui, &m),
            Ev::Note(text) => self.notice(text),
            Ev::Closed(id, text) => self.show(&ToUi::Closed { id, text }),
            Ev::Packed { ui, draft, key, result } => self.packed(ui, draft, key, result),
            Ev::Handed { job, attempt, result } => {
                self.tell(&match result {
                    Ok(()) => ToHub::Delivered { job, attempt },
                    Err(reason) => ToHub::DeliverFailed { job, attempt, reason },
                });
            }
            Ev::Progress { job, attempt, line } => {
                if let Some(r) = self.running.get_mut(&job) {
                    r.info.last.clone_from(&line);
                    self.dirty = true;
                }
                self.tell(&ToHub::Progress { job, attempt, line });
            }
            Ev::Done { job, attempt, outcome } => {
                self.running.remove(&job);
                self.dirty = true;
                self.tell(&ToHub::Finished { job, attempt, outcome });
                self.tell(&ToHub::Donate(self.store.donate(sys::now())));
            }
            Ev::Fetched { job, result } => {
                let text = result.unwrap_or_else(|e| tlf!("#{} 的結果取不回來：{}", job, e));
                self.tell(&ToHub::Collected { job });
                self.notice(text);
            }
            Ev::Probed { ready, limits } => {
                (self.ready, self.limits) = (ready, limits);
                self.dirty = true;
            }
        }
        false
    }

    fn packed(&mut self, ui: u64, draft: Draft, key: String, result: Result<job::Packed, String>) {
        let fail = |n: &Self, error: String| {
            n.reply(ui, &ToUi::Ticket { ticket: draft.ticket, job: None, error });
            job::tidy(&n.cfg, &n.paths, &key);
        };
        let p = match result {
            Ok(p) => p,
            Err(e) => return fail(self, e),
        };
        self.next += 1;
        let ticket = self.next;
        let skills = p.skills.len() + draft.borrow.len();
        if let Err(e) = crate::handoff::validate(&p.prompt, draft.mode, skills) {
            return fail(self, format!("{e:#}"));
        }
        if let Err(e) = job::precheck(&self.paths, &key, &p.prompt, draft.mode) {
            return fail(self, format!("{e:#}"));
        }
        let spec = JobSpec {
            channel: draft.channel.clone(),
            to: draft.to.clone(),
            repo: draft.project.clone(),
            mode: draft.mode,
            prompt: p.prompt.clone(),
            skills: p.skills,
            borrow: draft.borrow.clone(),
            after: draft.after,
        };
        if !self.tell(&ToHub::New { ticket, spec }) {
            return fail(self, tl("連不上 hub，等連線恢復後再試"));
        }
        self.sent.insert(ticket, Sent { ui, draft, key, left_out: p.left_out });
    }

    fn hub_says(&mut self, m: ToNode) {
        match m {
            ToNode::Welcome { me, admin } => {
                (self.me, self.admin) = (me, admin);
                self.store.data.team = true;
                self.save();
            }
            ToNode::Refused { reason } => self.notice(reason),
            ToNode::State(s) => {
                // 被取消的派工不會再有結果，順便清掉打包的內容
                for id in job::pending(&self.paths) {
                    if s.jobs.iter().any(|j| j.id == id && j.label == Label::Cancelled) {
                        job::tidy(&self.cfg, &self.paths, &id.to_string());
                    }
                }
                self.hub = *s;
                self.dirty = true;
            }
            ToNode::History { channel, list, more } => self.show(&ToUi::History { channel, list, more }),
            ToNode::Message(m) => self.show(&ToUi::Message(m)),
            ToNode::Ticket { ticket, job, error } => {
                let Some(s) = self.sent.remove(&ticket) else { return };
                match job {
                    Some(id) => {
                        if let Err(e) = job::rename(&self.paths, &s.key, &id.to_string()) {
                            self.notice(tlf!("#{} 準備失敗：{}", id, format_args!("{:#}", e)));
                        }
                        if !s.left_out.is_empty() {
                            let some: Vec<&str> = s.left_out.iter().take(5).map(String::as_str).collect();
                            self.notice(tlf!(
                                "#{}：有 {} 個未追蹤的檔案沒有帶出去：{}（需要的話先 git add）",
                                id,
                                s.left_out.len(),
                                list_later(&some)
                            ));
                        }
                    }
                    None => job::tidy(&self.cfg, &self.paths, &s.key),
                }
                self.reply(s.ui, &ToUi::Ticket { ticket: s.draft.ticket, job, error });
            }
            ToNode::Offer(o) => self.offered(o),
            ToNode::Withdrawn { job } => {
                self.approvals.retain(|a| a.job != job);
                self.dirty = true;
            }
            ToNode::Deliver { job, attempt, by } => {
                let (cfg, paths, tx) = (self.cfg.clone(), self.paths.clone(), self.tx.clone());
                let prompt = self.hub.jobs.iter().find(|j| j.id == job).map(|j| j.title.clone()).unwrap_or_default();
                let stored = fs::read_to_string(self.paths.result(job).with_extension("prompt")).unwrap_or(prompt);
                std::thread::spawn(move || {
                    let packed = if paths.state.join("outbox").join(job.to_string()).is_dir() {
                        Ok(())
                    } else {
                        job::pack_return(&paths, job, &stored)
                    };
                    let result = packed.and_then(|()| job::handover(&cfg, &paths, job, attempt, &by)).map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Ev::Handed { job, attempt, result });
                });
            }
            ToNode::Start(o) => self.start(o),
            ToNode::Stop { job, attempt } => {
                if let Some(r) = self.running.get(&job).filter(|r| r.attempt == attempt) {
                    r.stop.store(true, Ordering::Relaxed);
                }
            }
            ToNode::Collect { job, attempt, outcome, keep, .. } => {
                let (cfg, paths, tx) = (self.cfg.clone(), self.paths.clone(), self.tx.clone());
                std::thread::spawn(move || {
                    let result = job::collect(&cfg, &paths, job, attempt, &outcome, keep).map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Ev::Fetched { job, result });
                });
            }
            ToNode::Log { job, lines } => self.show(&ToUi::Log { job, lines }),
            ToNode::Poked { from, poke } => self.show(&ToUi::Poked { from, poke }),
            ToNode::WebLink { url } => {
                if let Some(ui) = self.asked.pop_front() {
                    self.reply(ui, &ToUi::WebLink { url });
                }
            }
            ToNode::Notice { text } => self.notice(text),
        }
    }

    // ------------------------------------------------------------ 接工作

    fn keep(&self) -> PathBuf {
        self.paths.state.join("agent")
    }

    fn verified(&self) -> bool {
        self.demo.is_some() || Program::pinned(&self.keep()).is_some_and(|p| self.store.verified(&p.version))
    }

    fn facts(&self) -> Facts {
        Facts {
            verified: self.verified(),
            allow_unverified: self.cfg.allow_unverified,
            donate: self.store.donate(sys::now()),
            hour: sys::hour(),
            busy: self.running.values().any(|r| r.pool),
        }
    }

    fn offered(&mut self, o: Offer) {
        let answer = if !self.ready {
            Answer::Decline(tl("我的沙箱還沒準備好（colla setup）"))
        } else if self.store.is_approved(&o) {
            Answer::Accept
        } else {
            match decide(&o, &self.facts()) {
                Verdict::Go => Answer::Accept,
                Verdict::Ask => Answer::Wait,
                Verdict::No(why) => Answer::Decline(why),
            }
        };
        self.tell(&ToHub::Answer { job: o.job, attempt: o.attempt, answer: answer.clone() });
        self.approvals.retain(|a| a.job != o.job);
        if matches!(answer, Answer::Wait) {
            self.approvals.push(o);
        }
        self.dirty = true;
    }

    /// hub 說可以開始了。再確認一次自己真的同意過這個內容。
    fn start(&mut self, o: Offer) {
        if self.running.contains_key(&o.job) {
            return;
        }
        let agreed = (!o.pool && self.store.is_approved(&o)) || decide(&o, &self.facts()) == Verdict::Go;
        let (job, attempt) = (o.job, o.attempt);
        let fail = |n: &Self, reason: String| {
            n.tell(&ToHub::Finished { job, attempt, outcome: Outcome::Failed { reason } });
        };
        if !agreed {
            return fail(self, tl("內容和核准時不同，或現在不接工作"));
        }
        let shop = match self.shop() {
            Ok(s) => s,
            Err(e) => return fail(self, format!("{e:#}")),
        };
        if o.pool {
            self.store.take(sys::now());
            self.save();
            self.tell(&ToHub::Donate(self.store.donate(sys::now())));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let info =
            RunningJob { job, from: o.from.clone(), title: o.title.clone(), since: sys::now(), last: tl("準備中") };
        self.running.insert(job, Run { info, attempt, pool: o.pool, stop: stop.clone() });
        self.dirty = true;
        let notes: Vec<PathBuf> = self
            .store
            .data
            .projects
            .iter()
            .filter(|p| Some(&p.name) == o.repo.as_ref())
            .flat_map(|p| p.notes.iter().map(|n| sys::expand(n, &self.paths.home)))
            .collect();
        let (tx, demo) = (self.tx.clone(), self.demo.is_some());
        std::thread::spawn(move || {
            let mut say = |line: String| {
                let _ = tx.send(Ev::Progress { job, attempt, line });
            };
            let outcome = if demo {
                crate::demo::pretend(&o, &shop.cfg, &stop, &mut say)
            } else {
                job::execute(&shop, &o, &notes, false, &stop, &mut say)
                    .unwrap_or_else(|e| Outcome::Failed { reason: format!("{e:#}") })
            };
            let _ = tx.send(Ev::Done { job, attempt, outcome });
        });
    }

    fn shop(&self) -> Result<Shop> {
        let program = match Program::pinned(&self.keep()).filter(|p| self.store.verified(&p.version)) {
            Some(p) => p,
            None if self.demo.is_some() => Program { dir: "/".into(), name: String::new(), version: String::new() },
            None => Program::installed(&self.cfg, &self.paths.home)?,
        };
        Ok(Shop {
            cfg: self.cfg.clone(),
            paths: self.paths.clone(),
            program,
            via: self.store.prompt_via(self.cfg.agent.prompt),
            http1: self.cfg.agent.http1 || self.store.data.http1,
            login: if self.store.data.login_stays { cli::Login::Stay } else { cli::Login::Vanish },
            limits: self.limits,
        })
    }

    // ------------------------------------------------------------ TUI 與指令列

    fn ui_says(&mut self, ui: u64, m: ToLocal) -> bool {
        use base64::prelude::*;
        let to_hub = match m {
            ToLocal::Watch { proto } => {
                if proto != LOCAL {
                    self.reply(ui, &ToUi::Notice { text: tl("node 的版本不同，請執行 colla stop 後再開一次") });
                } else if let Some(u) = self.uis.get_mut(&ui) {
                    u.watching = true;
                    self.reply(ui, &ToUi::State(Box::new(self.local())));
                    // 可能剛裝了新的 agent
                    if self.searched.elapsed() > Duration::from_secs(20) {
                        self.search();
                    }
                }
                return false;
            }
            ToLocal::Quit => {
                for t in self.terms.values_mut() {
                    t.kill();
                }
                for r in self.running.values() {
                    sandbox::kill(&format!("colla-{}-{}", r.info.job, r.attempt));
                }
                let _ = std::fs::remove_file(self.paths.sock());
                return true;
            }
            ToLocal::SetPet(pet) => {
                self.store.data.pet = Some(pet.clone());
                self.save();
                ToHub::Pet(pet)
            }
            ToLocal::SetDonate { on, per_week, from, to } => {
                let d = &mut self.store.data;
                (d.donate_on, d.per_week, d.from, d.to) = (on, per_week.min(999), from % 24, to % 24);
                self.save();
                if on && !self.verified() {
                    self.notice(tl("已儲存。通過隔離測試（colla check）之後，才會開始接捐贈池的工作"));
                }
                ToHub::Donate(self.store.donate(sys::now()))
            }
            ToLocal::Say { channel, text } => ToHub::Say { channel, text },
            ToLocal::OpenChannel { channel } => ToHub::OpenChannel { channel },
            ToLocal::History { channel, before } => ToHub::History { channel, before },
            ToLocal::Release { job } => ToHub::Release { job },
            ToLocal::Return { job, reason } => ToHub::Return { job, reason },
            ToLocal::Reassign { job, to } => ToHub::Reassign { job, to },
            ToLocal::Cancel { job } => ToHub::Cancel { job },
            ToLocal::Log { job } => ToHub::Log { job },
            ToLocal::Poke { to, poke } => ToHub::Poke { to, poke },
            ToLocal::WebLink => {
                if self.link.is_some() {
                    self.asked.push_back(ui);
                }
                ToHub::WebLink
            }
            ToLocal::Admin(m) => *m,
            ToLocal::Dispatch(d) => {
                self.dispatch(ui, d);
                return false;
            }
            ToLocal::Approve { job } => {
                let Some(o) = self.approvals.iter().find(|a| a.job == job).cloned() else {
                    self.reply(ui, &ToUi::Notice { text: tlf!("#{} 已經不需要核准了", job) });
                    return false;
                };
                if self.link.is_some() {
                    self.store.approve(&o);
                    self.save();
                    self.approvals.retain(|a| a.job != job);
                }
                ToHub::Answer { job, attempt: o.attempt, answer: Answer::Accept }
            }
            ToLocal::Decline { job, reason } => {
                let Some(i) = self.approvals.iter().position(|a| a.job == job) else {
                    self.reply(ui, &ToUi::Notice { text: tlf!("#{} 已經不需要回覆了", job) });
                    return false;
                };
                let o = self.approvals.remove(i);
                self.dirty = true;
                ToHub::Answer { job, attempt: o.attempt, answer: Answer::Decline(reason) }
            }
            ToLocal::Result { job } => {
                let text = std::fs::read_to_string(self.paths.result(job)).unwrap_or_default();
                self.reply(ui, &ToUi::Result { job, text });
                return false;
            }
            ToLocal::ShareProject(p) => {
                self.share_project(ui, p);
                return false;
            }
            ToLocal::UnshareProject { name } => {
                self.store.data.projects.retain(|p| p.name != name);
                self.save();
                self.reply(ui, &ToUi::Notice { text: tlf!("已移除專案 {}", name) });
                return false;
            }
            ToLocal::ShareSkill { name, on } => {
                if on {
                    if let Err(e) = skills::find(&name, &self.paths.home, &self.cfg.skills) {
                        self.reply(ui, &ToUi::Notice { text: format!("{e:#}") });
                        return false;
                    }
                }
                let list = &mut self.store.data.shared;
                list.retain(|s| *s != name);
                if on {
                    list.push(name.clone());
                }
                self.save();
                let text = if on {
                    tlf!("同事派工給你時，可以指定用「{}」", name)
                } else {
                    tlf!("「{}」不再公開", name)
                };
                self.reply(ui, &ToUi::Notice { text });
                ToHub::Skills(self.store.data.shared.clone())
            }
            ToLocal::Checked { checked, prompt_arg, http1, login_stays } => {
                let d = &mut self.store.data;
                (d.checked, d.prompt_arg, d.http1, d.login_stays) = (Some(checked), prompt_arg, http1, login_stays);
                self.save();
                // 測試的可能是另一個 CLI，之後就用它
                match config::load(&self.paths) {
                    Ok(c) => self.cfg.agent = c.agent,
                    Err(e) => self.reply(ui, &ToUi::Notice { text: format!("{e:#}") }),
                }
                if let Some(l) = &self.link {
                    l.send(&ToHub::Cli(self.helper().into()));
                }
                let (t, image) = (self.tx.clone(), self.cfg.image.clone());
                std::thread::spawn(move || {
                    let ready = sandbox::has_image(&image);
                    let _ = t.send(Ev::Probed { ready, limits: ready && sandbox::supports_limits(&image) });
                });
                return false;
            }
            ToLocal::Start(s) => {
                self.begin(ui, s);
                return false;
            }
            ToLocal::Again { id, resume } => {
                if let Some(t) = self.terms.get_mut(&id).filter(|t| t.pane == Pane::Exited) {
                    let (rows, cols) = t.size();
                    if let Err(e) = t.start(resume, rows, cols, &self.colors, &self.tx) {
                        self.reply(ui, &ToUi::Notice { text: format!("{e:#}") });
                    } else {
                        // 正在看的人要換成新的畫面
                        self.repaint(id);
                    }
                    self.dirty = true;
                }
                return false;
            }
            ToLocal::Close { id, drop } => {
                self.put_away(id, drop, false);
                return false;
            }
            ToLocal::Rename { id, name } => {
                if let Some(t) = self.terms.get_mut(&id).filter(|_| !name.trim().is_empty()) {
                    (t.meta.name, t.meta.unnamed) = (name.trim().chars().take(60).collect(), false);
                    self.remember();
                }
                return false;
            }
            ToLocal::Seen { id } => {
                if let Some(t) = self.terms.get(&id).filter(|t| t.meta.tree.is_none()) {
                    let (tx, dir) = (self.tx.clone(), PathBuf::from(&t.meta.dir));
                    std::thread::spawn(move || {
                        let _ = tx.send(Ev::Marked(id, trees::mark(&dir)));
                    });
                }
                return false;
            }
            ToLocal::Colors(c) => {
                self.terms.values_mut().for_each(|t| t.recolor(&c));
                self.colors = c;
                return false;
            }
            ToLocal::Lang(l) => {
                self.terms.values_mut().for_each(Term::nudge);
                lang::set(l);
                return false;
            }
            ToLocal::Look { id } => {
                if let Some(u) = self.uis.get_mut(&ui) {
                    u.look = id;
                }
                self.judge();
                return false;
            }
            ToLocal::Peek { on } => {
                if let Some(u) = self.uis.get_mut(&ui) {
                    u.peek = on;
                }
                self.terms.values_mut().for_each(|t| t.moved |= on);
                self.peek();
                return false;
            }
            ToLocal::Press { id, key } => {
                let done = self.terms.get_mut(&id).map_or(Ok(()), |t| t.press(key));
                self.answered(ui, done);
                return false;
            }
            ToLocal::Choose { id, choice } => {
                let done = self.terms.get_mut(&id).map_or(Ok(()), |t| t.choose(&choice));
                self.answered(ui, done);
                return false;
            }
            ToLocal::Tell { id, text } => {
                if let Some(t) = self.terms.get_mut(&id) {
                    t.say(&text);
                    self.dirty = true;
                }
                return false;
            }
            ToLocal::Tail { id, lines } => {
                if let Some(t) = self.terms.get_mut(&id) {
                    let text = t.tail(lines);
                    self.reply(ui, &ToUi::Tail { id, text });
                }
                return false;
            }
            ToLocal::Signal { id, pane } => {
                if let Some(t) = self.terms.get_mut(&id) {
                    t.signal(pane);
                }
                return false;
            }
            ToLocal::Diff { of } => {
                self.diff(ui, of);
                return false;
            }
            ToLocal::Merge { of, close } => {
                self.merge(ui, of, close);
                return false;
            }
            ToLocal::Show { id, rows, cols } => {
                // 先送完舊的輸出，之後的內容才不會和整個畫面重複
                self.flush();
                for t in self.terms.values_mut() {
                    t.viewers.retain(|v| *v != ui);
                }
                if let Some(t) = self.terms.get_mut(&id) {
                    t.viewers.push(ui);
                    t.resize(rows, cols);
                    // 大小由最後打開的人決定，其他正在看的畫面也要跟著換
                    self.repaint(id);
                }
                return false;
            }
            ToLocal::Scroll { id, back } => {
                if let Some(t) = self.terms.get_mut(&id) {
                    let (rows, cols, back, data) = t.snapshot(back);
                    self.reply(ui, &ToUi::Screen { id, rows, cols, back, data });
                }
                return false;
            }
            ToLocal::Input { id, data } => {
                if let (Some(t), Ok(b)) = (self.terms.get_mut(&id), BASE64_STANDARD.decode(data)) {
                    let was = t.pane;
                    t.type_in(b);
                    self.dirty |= t.pane != was;
                }
                return false;
            }
        };
        // 自己的設定已經存好，連上之後會再告訴 hub
        let saved = matches!(to_hub, ToHub::Pet(_) | ToHub::Donate(_) | ToHub::Skills(_));
        if !self.tell(&to_hub) && !saved {
            self.reply(ui, &ToUi::Notice { text: tl("連不上 hub，這個動作沒有送出") });
        }
        false
    }

    /// 重送整個畫面給正在看的人。
    fn repaint(&mut self, id: u32) {
        let Some(t) = self.terms.get_mut(&id) else { return };
        t.fresh.clear();
        let (rows, cols, back, data) = t.snapshot(0);
        let m = ToUi::Screen { id, rows, cols, back, data };
        for u in t.viewers.iter().filter_map(|v| self.uis.get(v)) {
            u.out.send(&m);
        }
    }

    fn share_project(&mut self, ui: u64, p: Project) {
        let home = &self.paths.home;
        let checked = sys::repo(&p.path, home).and_then(|path| {
            if !good_name(&p.name) {
                return Err(tl("專案名稱只能用文字、數字、. _ -"));
            }
            match p.notes.iter().find(|n| !sys::expand(n, home).is_file()) {
                Some(n) => Err(tlf!("找不到筆記 {}", n)),
                None => Ok(path),
            }
        });
        let text = match checked {
            Ok(path) => {
                let list = &mut self.store.data.projects;
                list.retain(|x| x.name != p.name);
                let known = self.hub.repos.iter().any(|r| r.name == p.name);
                list.push(Project { path: path.to_string_lossy().into(), ..p.clone() });
                list.sort_by(|a, b| a.name.cmp(&b.name));
                self.save();
                if known {
                    tlf!("已登記專案 {}", p.name)
                } else {
                    tlf!("已登記專案 {0}。要派工給別人，還需要管理員執行：colla admin repo {0} 成員…", p.name)
                }
            }
            Err(e) => e,
        };
        self.reply(ui, &ToUi::Notice { text });
    }

    fn dispatch(&mut self, ui: u64, draft: Draft) {
        let project = match &draft.project {
            None => None,
            Some(n) => match self.store.data.projects.iter().find(|p| p.name == *n) {
                Some(p) => Some(p.clone()),
                None => {
                    let error = tlf!("你還沒登記專案 {}：colla share project {} 路徑", n, n);
                    return self.reply(ui, &ToUi::Ticket { ticket: draft.ticket, job: None, error });
                }
            },
        };
        // 接手時，帶過去的是那個 agent 的副本
        let half = draft.session.and_then(|id| self.terms.get(&id)).map(|t| t.meta.clone());
        let half = half.and_then(|m| m.tree.clone().map(|t| (t, message(&m))));
        self.next += 1;
        let key = format!("t{}-{}", std::process::id(), self.next);
        let (cfg, paths, tx) = (self.cfg.clone(), self.paths.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let pack = || {
                let mut copy = None;
                if let (Some((tree, message)), Some(p)) = (&half, &project) {
                    let real = |p: &str| Path::new(p).canonicalize().ok();
                    anyhow::ensure!(real(&tree.root) == real(&p.path), tlf!("這個 agent 做的不是 {} 這個專案", p.name));
                    // 新增的檔案也要帶過去，所以先 commit
                    trees::commit(tree, message)?;
                    copy = Some(Path::new(&tree.path));
                }
                job::pack(&cfg, &paths, project.as_ref(), copy, &draft, &key)
            };
            let result = pack().map_err(|e| format!("{e:#}"));
            let _ = tx.send(Ev::Packed { ui, draft, key, result });
        });
    }
}
