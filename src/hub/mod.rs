//! 部門共用的 hub：接受各人 node 的連線，並提供網頁。

pub mod core;
pub mod db;
pub mod web;

use std::collections::HashMap;
use std::fs;
use std::io::BufReader;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use self::core::{Core, Hello, Rules};
use self::db::Db;
use crate::lang::{show_line, tl, tlf, trf, why};
use crate::proto::*;
use crate::{sys, wire};

pub struct Options {
    pub sock: PathBuf,
    /// 資料夾。`None` 代表全部放在記憶體（只有示範用）
    pub data: Option<PathBuf>,
    pub dept: Option<String>,
    pub rules: Rules,
    pub web: Option<WebOptions>,
    /// 可以寫入用量的帳號
    pub usage_user: Option<String>,
    /// 示範模式：允許同一個帳號扮演多位成員，並先放好這些 repo
    pub demo: Option<Vec<Repo>>,
}

pub struct WebOptions {
    pub listen: SocketAddr,
    /// 一次性連結使用的網址，例如 https://dept-linux:8443
    pub url: Option<String>,
    pub cert: Option<PathBuf>,
    pub key: Option<PathBuf>,
    /// 是否開放不用登入的辦公室螢幕頁
    pub wall: bool,
}

pub enum Ev {
    Join { id: u64, conn: Conn, hello: Hello },
    Msg { conn: u64, msg: ToHub },
    Usage(Vec<UsageRow>),
    Gone { conn: u64 },
    WebPoke { from: String, to: String, poke: Poke },
}

pub struct Conn {
    who: String,
    out: wire::Out,
    /// 對方不會自己換語言，要先換好才送
    plain: bool,
}

impl Conn {
    fn send(&self, m: &ToNode) {
        self.send_raw(&wire::line(m));
    }

    fn send_raw(&self, line: &Arc<[u8]>) {
        self.out.send_raw(if self.plain { show_line(line.to_vec()).into() } else { line.clone() });
    }
}

pub fn run(opt: Options) -> Result<()> {
    let demo = opt.demo.is_some();
    let listener = bind(&opt.sock, if demo { 0o600 } else { 0o660 })?;
    let db_path = opt.data.as_ref().map(|d| {
        sys::private_dir(d).with_context(|| tlf!("無法建立 {}", d.display()))?;
        anyhow::Ok(d.join("hub.db"))
    });
    let db = Db::open(db_path.transpose()?.as_deref()).context(tl("無法開啟資料庫"))?;
    for r in opt.demo.iter().flatten() {
        db.set_repo(&r.name, &r.members)?;
    }
    let mut core = Core::new(db, opt.rules, opt.dept)?;
    core.demo = demo;
    let (tx, rx) = channel();

    let web = match &opt.web {
        Some(w) => Some(web::start(w, opt.data.as_deref(), &core, tx.clone())?),
        None => None,
    };
    let usage_uid = match &opt.usage_user {
        Some(n) => Some(sys::user_by_name(n).with_context(|| tlf!("找不到帳號 {}", n))?.uid),
        None => None,
    };
    std::thread::spawn(move || {
        for (conn, s) in (1u64..).zip(listener.incoming().flatten()) {
            let tx = tx.clone();
            std::thread::spawn(move || {
                if let Err(e) = serve(conn, &s, demo, usage_uid, &tx) {
                    eprintln!("{}", trf!("連線 {}：{}", conn, why(&e)));
                }
                let _ = s.shutdown(std::net::Shutdown::Both);
                let _ = tx.send(Ev::Gone { conn });
            });
        }
    });
    eprintln!("{}", trf!("hub 已啟動：{}", opt.sock.display()));
    Loop { core, conns: HashMap::new(), web }.run(&rx)
}

/// 綁定 socket。舊檔案若還有人在聽就拒絕啟動，避免兩個程式互搶。
pub fn bind(path: &Path, mode: u32) -> Result<UnixListener> {
    if path.exists() {
        if UnixStream::connect(path).is_ok() {
            bail!(tlf!("{} 已經有程式在使用", path.display()));
        }
        fs::remove_file(path).with_context(|| tlf!("無法移除舊的 {}", path.display()))?;
    }
    let l = UnixListener::bind(path).with_context(|| tlf!("無法建立 {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(l)
}

/// 讀取一條連線。身分以系統回報的 uid 為準，不相信訊息裡寫的名字。
fn serve(conn: u64, s: &UnixStream, demo: bool, usage_uid: Option<u32>, tx: &Sender<Ev>) -> Result<()> {
    let uid = wire::peer_uid(s)?;
    let mut r = BufReader::new(s.try_clone()?);
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    let out = wire::Out::new(s)?;
    let who = match wire::read::<ToHub>(&mut r)? {
        None => return Ok(()),
        Some(ToHub::Usage { rows }) => {
            if uid != sys::uid() && Some(uid) != usage_uid {
                bail!(tlf!("uid {} 不能寫入用量", uid));
            }
            let _ = tx.send(Ev::Usage(rows));
            out.send(&ToNode::Notice { text: tl("已更新用量") });
            std::thread::sleep(Duration::from_millis(200));
            return Ok(());
        }
        Some(ToHub::Hello { proto, .. }) if proto != PROTO => {
            out.send(&ToNode::Refused {
                reason: tlf!("版本不同（hub 是 {}，你的是 {}），請更新 colla", PROTO, proto)
            });
            std::thread::sleep(Duration::from_millis(200));
            return Ok(());
        }
        Some(ToHub::Hello { pet, donate, skills, cli, tongues, running, demo_name, .. }) => {
            let who = match demo_name {
                Some(n) if demo && uid == sys::uid() => n,
                Some(_) => bail!(tl("只有示範模式可以指定名字")),
                None => sys::user_by_uid(uid).with_context(|| tlf!("查不到 uid {}", uid))?.name,
            };
            let hello = Hello { pet, donate, skills, cli, running };
            let link = Conn { who: who.clone(), out, plain: !tongues };
            let _ = tx.send(Ev::Join { id: conn, conn: link, hello });
            who
        }
        Some(_) => bail!(tl("第一則訊息必須是 hello")),
    };
    // node 每 10 秒會送一次訊號，40 秒沒動靜就當作斷線
    s.set_read_timeout(Some(Duration::from_secs(40)))?;
    while let Some(msg) = wire::read::<ToHub>(&mut r).with_context(|| who.clone())? {
        if tx.send(Ev::Msg { conn, msg }).is_err() {
            break;
        }
    }
    Ok(())
}

struct Loop {
    core: Core,
    conns: HashMap<u64, Conn>,
    web: Option<web::Web>,
}

impl Loop {
    fn run(mut self, rx: &Receiver<Ev>) -> Result<()> {
        let mut machine = Machine::default();
        let mut tick = Instant::now();
        let mut pushed = Instant::now();
        loop {
            let wait = if self.core.dirty { 60 } else { 250 };
            match rx.recv_timeout(Duration::from_millis(wait)) {
                Ok(ev) => {
                    self.core.at(sys::now(), sys::hour());
                    self.event(ev);
                    // 一次處理完已經排隊的事件，再一起送出狀態
                    while let Ok(ev) = rx.try_recv() {
                        self.event(ev);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            if tick.elapsed() >= Duration::from_secs(1) {
                tick = Instant::now();
                self.core.at(sys::now(), sys::hour());
                if let Err(e) = self.core.tick() {
                    eprintln!("{}", trf!("定期檢查失敗：{}", why(&e)));
                }
                if machine.sample() {
                    self.core.dirty = true;
                }
            }
            self.deliver();
            if self.core.dirty && pushed.elapsed() >= Duration::from_millis(50) {
                pushed = Instant::now();
                self.push(&machine);
            }
        }
    }

    fn event(&mut self, ev: Ev) {
        let result = match ev {
            Ev::Join { id, conn, hello } => {
                let who = conn.who.clone();
                // 同一個人只留最新的連線
                let old: Vec<u64> = self.conns.iter().filter(|(_, c)| c.who == who).map(|(id, _)| *id).collect();
                for id in old {
                    if let Some(c) = self.conns.remove(&id) {
                        c.send(&ToNode::Refused { reason: tl("你在別的地方開了新的 node") });
                    }
                }
                conn.send(&ToNode::Welcome { me: who.clone(), admin: self.core.is_admin(&who) });
                self.conns.insert(id, conn);
                self.core.join(&who, hello)
            }
            Ev::Msg { conn, msg } => {
                let Some(c) = self.conns.get(&conn) else { return };
                let who = c.who.clone();
                if matches!(msg, ToHub::WebLink) {
                    let reply = match &self.web {
                        Some(w) => ToNode::WebLink { url: w.link(&who) },
                        None => ToNode::Notice { text: tl("這個 hub 沒有開啟網頁（啟動時要加 --web）") },
                    };
                    c.send(&reply);
                    return;
                }
                self.core.handle(&who, msg)
            }
            Ev::Usage(rows) => self.core.set_usage(&rows),
            Ev::Gone { conn } => match self.conns.remove(&conn) {
                Some(c) if !self.conns.values().any(|o| o.who == c.who) => self.core.leave(&c.who),
                _ => Ok(()),
            },
            Ev::WebPoke { from, to, poke } => self.core.poke(&from, &to, poke),
        };
        if let Err(e) = result {
            eprintln!("{}", trf!("處理訊息失敗：{}", why(&e)));
        }
    }

    fn deliver(&mut self) {
        for (who, msg) in self.core.out.drain(..) {
            for c in self.conns.values().filter(|c| c.who == who) {
                c.send(&msg);
            }
        }
        for m in self.core.said.drain(..) {
            let buf = wire::line(&ToNode::Message(m));
            for c in self.conns.values() {
                c.send_raw(&buf);
            }
        }
        for (from, to, poke) in self.core.pokes.drain(..) {
            if let Some(w) = &self.web {
                w.poke(&from, &to, poke);
            }
        }
    }

    fn push(&mut self, machine: &Machine) {
        self.core.dirty = false;
        let state = self.core.state();
        for c in self.conns.values() {
            let mut s = state.clone();
            s.usage = self.core.usage_of(&c.who);
            c.send(&ToNode::State(Box::new(s)));
        }
        if let Some(w) = &self.web {
            let usage = state.members.iter().filter_map(|m| Some((m.name.clone(), self.core.usage_of(&m.name)?)));
            w.publish(&state, usage.collect(), machine, self.core.running(), self.core.slots());
        }
    }
}

/// 這台機器的忙碌程度，每五秒取樣一次。
#[derive(Default)]
pub struct Machine {
    pub cpu: u8,
    /// 已用與全部記憶體，單位 MB
    pub mem: (u64, u64),
    last: (u64, u64),
    count: u32,
}

impl Machine {
    /// 回傳數值是否有明顯變化。
    fn sample(&mut self) -> bool {
        self.count += 1;
        if self.count % 5 != 1 {
            return false;
        }
        let old = (self.cpu / 5, self.mem.0 / 256);
        if let Ok(s) = fs::read_to_string("/proc/stat") {
            let n: Vec<u64> =
                s.lines().next().unwrap_or("").split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
            let total: u64 = n.iter().take(8).sum();
            let idle = n.get(3).unwrap_or(&0) + n.get(4).unwrap_or(&0);
            let (dt, di) = (total.saturating_sub(self.last.0), idle.saturating_sub(self.last.1));
            if self.last.0 > 0 && dt > 0 {
                self.cpu = (100 * dt.saturating_sub(di) / dt) as u8;
            }
            self.last = (total, idle);
        }
        if let Ok(s) = fs::read_to_string("/proc/meminfo") {
            let get = |key: &str| {
                s.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0)
                    / 1024
            };
            let total = get("MemTotal:");
            self.mem = (total.saturating_sub(get("MemAvailable:")), total);
        }
        old != (self.cpu / 5, self.mem.0 / 256)
    }
}
