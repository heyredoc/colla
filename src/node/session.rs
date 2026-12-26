//! 自己的 agent 窗格。由 node 保管，TUI 關掉後仍繼續執行。

use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::Path;
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};

use super::screen::{self, How, Look};
use super::trees::Mark;
use super::{agents, Ev};
use crate::lang::{show, tl, tlf};
use crate::proto::*;
use crate::sys;

const SCROLLBACK: usize = 5000;
/// 多久沒有輸出就不算在工作
const QUIET: Duration = Duration::from_millis(1500);
/// 剛按過鍵的輸出是回顯，不算在工作
const ECHO: Duration = Duration::from_millis(400);
/// 換大小或配色之後，程式會把畫面重畫一次，這段時間的輸出不代表它在做事
const REDRAW: Duration = Duration::from_secs(1);
/// 工作不到這麼久就停下來，不值得特別通知
const BRIEF: Duration = Duration::from_secs(3);

/// 還有輸出時，問題要停在畫面上這麼久才算數。等人核准的時候，有些 CLI 的圖示會一直動
const SETTLE: Duration = Duration::from_millis(700);
/// 交代的工作最久多久會出現在畫面上。有些 CLI 會先放一段開場動畫，或先連線更新
const WARM: Duration = Duration::from_secs(30);
/// 畫面寫著「按 Esc 中斷」，就算這麼久沒有輸出也還在做
const STUCK: Duration = Duration::from_secs(60);
/// 開場的工作最晚等這麼久就打進去，有些程式的畫面永遠不會停
const PATIENCE: Duration = Duration::from_secs(10);

/// 記在 state.json 裡的部分。node 重新啟動後，靠它找回原本的 agent 和副本。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Saved {
    pub id: u32,
    pub name: String,
    /// 沒有取名、也沒有寫工作，所以名稱跟著 agent 自己設定的視窗標題
    #[serde(default)]
    pub unnamed: bool,
    pub dir: String,
    pub agent: Agent,
    pub task: String,
    pub group: u32,
    pub tree: Option<Tree>,
    /// 直接改資料夾時，從這裡開始計算改動
    #[serde(default)]
    pub mark: Option<Mark>,
}

pub struct Term {
    pub meta: Saved,
    pub pane: Pane,
    /// 從什麼時候開始是這個狀態
    pub since: i64,
    pub changed: u32,
    /// 正在另一個執行緒計算改動
    pub counting: bool,
    /// 額度用完了
    pub spent: bool,
    /// 正在問的問題有哪些答案
    pub choices: Vec<Choice>,
    /// 等著送給 TUI 的輸出
    pub fresh: Vec<u8>,
    /// 正在看這個窗格的 TUI
    pub viewers: Vec<u64>,
    /// 縮小畫面需要重送
    pub moved: bool,
    /// 第幾次執行。前一次留下來的事件要忽略
    pub run: u32,
    screen: vt100::Parser<Replies>,
    proc: Option<Proc>,
    last_out: Instant,
    last_in: Instant,
    /// 最後一次讓程式重畫的時間
    nudged: Instant,
    entered: Instant,
    /// 上次看過之後，畫面有沒有變
    stale: bool,
    look: Look,
    /// 從什麼時候開始問同一個問題
    asked: Option<(Instant, Vec<Choice>)>,
    /// 從什麼時候開始停在「額度用完了」
    stalled: Option<Instant>,
    /// 沒有編號的選單：游標移到這個答案才按 Enter
    aim: Option<(Instant, Choice)>,
    /// agent 自己回報的狀態
    told: Option<Pane>,
    /// 等程式準備好之後才打進去的開場白
    opening: Option<String>,
    /// 一開始就交代的工作，還沒出現在畫面上
    unseen: Option<Instant>,
    /// agent 設定的標題，通常是正在談的事情
    title: String,
}

struct Proc {
    master: Box<dyn MasterPty + Send>,
    input: Sender<Key>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

enum Key {
    Bytes(Vec<u8>),
    /// 停一下再繼續。貼上之後馬上按 Enter，有些程式會當成貼上的一部分
    Rest(Duration),
}

/// 回答程式對終端機的詢問。少了這些，有些 TUI 會停在開頭等待。
#[derive(Default)]
struct Replies {
    /// 畫面的字色與底色。agent 靠它決定用深色還是淺色的配色
    colors: Colors,
    /// 程式要求配色改變時通知它（模式 2031）
    watches: bool,
    out: Vec<u8>,
    /// 程式要寫入剪貼簿的內容
    clip: Option<Vec<u8>>,
    /// 響鈴或桌面通知，代表它想引起注意
    called: bool,
    /// 視窗標題
    title: Option<String>,
}

impl Replies {
    /// 告訴程式現在是深色還是淺色。
    fn shade(&self) -> &'static [u8] {
        // 看每個顏色最前面兩位的平均
        let part = |s: &str| u32::from_str_radix(s.get(..2).unwrap_or(s), 16).unwrap_or(0);
        let sum: u32 = self.colors.back.trim_start_matches("rgb:").split('/').map(part).sum();
        if sum > 3 * 128 {
            b"\x1b[?997;2n"
        } else {
            b"\x1b[?997;1n"
        }
    }
}

impl vt100::Callbacks for Replies {
    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.called = true;
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.title = Some(String::from_utf8_lossy(title).into_owned());
    }

    fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, _: &[u8], data: &[u8]) {
        self.clip = Some(data.to_vec());
    }

    fn unhandled_csi(&mut self, s: &mut vt100::Screen, i1: Option<u8>, i2: Option<u8>, p: &[&[u16]], c: char) {
        let first = p.first().and_then(|x| x.first()).copied().unwrap_or(0);
        match (i1, i2, c, first) {
            (None, None, 'n', 6) => {
                let (row, col) = s.cursor_position();
                self.out.extend(format!("\x1b[{};{}R", row + 1, col + 1).bytes());
            }
            (None, None, 'n', 5) => self.out.extend(b"\x1b[0n"),
            (None, None, 'c', _) => self.out.extend(b"\x1b[?62;22c"),
            (Some(b'>'), None, 'c', _) => self.out.extend(b"\x1b[>0;0;0c"),
            (Some(b'?'), None, 'h' | 'l', 2031) => self.watches = c == 'h',
            (Some(b'?'), None, 'n', 996) => self.out.extend(self.shade()),
            (Some(b'?'), Some(b'$'), 'p', 2031) => self.out.extend(b"\x1b[?2031;2$y"),
            (Some(b'?'), Some(b'$'), 'p', mode) => self.out.extend(format!("\x1b[?{mode};0$y").bytes()),
            _ => {}
        }
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, p: &[&[u8]]) {
        match p {
            [b"10", b"?"] => self.out.extend(format!("\x1b]10;{}\x1b\\", self.colors.text).bytes()),
            [b"11", b"?"] => self.out.extend(format!("\x1b]11;{}\x1b\\", self.colors.back).bytes()),
            // 9;4 是進度，不是通知
            [b"9", kind, ..] if *kind != b"4" => self.called = true,
            [b"777", ..] => self.called = true,
            // 帶著 p=? 的只是在問終端機支不支援
            [b"99", how, ..] if !how.ends_with(b"p=?") => self.called = true,
            _ => {}
        }
    }
}

fn at_least_one(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

fn blank(rows: u16, cols: u16, colors: &Colors) -> vt100::Parser<Replies> {
    let r = Replies { colors: colors.clone(), ..Replies::default() };
    vt100::Parser::new_with_callbacks(at_least_one(rows), at_least_one(cols), SCROLLBACK, r)
}

impl Term {
    /// 還沒有執行任何程式的窗格。
    pub fn new(meta: Saved) -> Self {
        let now = Instant::now();
        Self {
            meta,
            pane: Pane::Exited,
            since: sys::now(),
            changed: 0,
            counting: false,
            spent: false,
            choices: Vec::new(),
            fresh: Vec::new(),
            viewers: Vec::new(),
            moved: true,
            run: 0,
            screen: blank(30, 100, &Colors::default()),
            proc: None,
            last_out: now,
            last_in: now.checked_sub(QUIET * 2).unwrap_or(now),
            nudged: now.checked_sub(REDRAW * 2).unwrap_or(now),
            entered: now,
            stale: true,
            look: Look::default(),
            asked: None,
            stalled: None,
            aim: None,
            told: None,
            opening: None,
            unseen: None,
            title: String::new(),
        }
    }

    /// 開始執行。`resume` 是接續上次的對話。
    pub fn start(&mut self, resume: bool, rows: u16, cols: u16, colors: &Colors, tx: &Sender<Ev>) -> Result<()> {
        let dir = Path::new(&self.meta.dir);
        anyhow::ensure!(dir.is_dir(), tlf!("沒有 {} 這個資料夾", dir.display()));
        let task = self.meta.task.trim();
        let (command, typed) = if resume && !self.meta.agent.resume.is_empty() {
            (self.meta.agent.resume.clone(), false)
        } else {
            agents::line(&self.meta.agent, !task.is_empty())
        };
        let (rows, cols) = if rows == 0 || cols == 0 { (30, 100) } else { (rows.max(2), cols.max(10)) };
        let size = PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };
        let pair = native_pty_system().openpty(size).context(tl("無法建立終端機"))?;
        // 透過登入 shell 執行，才能使用參數與 PATH 設定
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let mut c = CommandBuilder::new(&shell);
        // 直接換成那個程式，少一層 shell。自己寫的複雜指令則照原樣執行
        let first = command.split_whitespace().next().unwrap_or("");
        let plain = !first.contains('=') && !command.contains(['&', '|', ';', '\n']);
        c.args(["-lc", &if plain { format!("exec {command}") } else { command.clone() }]);
        c.cwd(dir);
        c.env("TERM", "xterm-256color");
        c.env("COLORTERM", "truecolor");
        c.env("COLLA", "1");
        c.env("COLLA_SESSION", self.meta.id.to_string());
        c.env(agents::TASK, task);
        // 外層的 tmux 與 screen 管不到這裡，留著會讓程式用錯方法
        c.env_remove("TMUX");
        c.env_remove("STY");
        let mut child = pair.slave.spawn_command(c).with_context(|| tlf!("無法執行 {}", command))?;
        drop(pair.slave);
        let killer = child.clone_killer();

        self.run += 1;
        let (id, run) = (self.meta.id, self.run);
        let mut r = pair.master.try_clone_reader()?;
        let out = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0; 16 * 1024];
            while let Ok(n @ 1..) = r.read(&mut buf) {
                if out.send(Ev::Output(id, run, buf[..n].to_vec())).is_err() {
                    break;
                }
            }
            let _ = child.wait();
            let _ = out.send(Ev::Exited(id, run));
        });
        // 寫入可能因為程式沒在讀而卡住，所以交給另一個執行緒
        let mut w = pair.master.take_writer()?;
        let (input, rx) = channel::<Key>();
        std::thread::spawn(move || {
            while let Ok(k) = rx.recv() {
                match k {
                    Key::Bytes(b) => {
                        if w.write_all(&b).and_then(|()| w.flush()).is_err() {
                            break;
                        }
                    }
                    Key::Rest(d) => std::thread::sleep(d),
                }
            }
        });
        let now = Instant::now();
        (self.screen, self.moved) = (blank(rows, cols, colors), true);
        self.proc = Some(Proc { master: pair.master, input, killer });
        (self.last_out, self.entered, self.told) = (now, now, None);
        (self.stale, self.asked, self.aim) = (true, None, None);
        self.last_in = now.checked_sub(QUIET * 2).unwrap_or(now);
        self.opening = typed.then(|| task.to_string());
        self.unseen = (!typed && !resume && !task.is_empty()).then_some(now);
        self.enter(Pane::Idle);
        Ok(())
    }

    /// 使用者換了配色。有訂閱的程式會馬上跟著換，其他的下次詢問時才知道。
    pub fn recolor(&mut self, c: &Colors) {
        let r = self.screen.callbacks_mut();
        if r.colors == *c {
            return;
        }
        r.colors = c.clone();
        if r.watches {
            let b = r.shade().to_vec();
            self.send(Key::Bytes(b));
            self.nudge();
        }
    }

    /// 程式接下來會重畫。做完了、在等人的狀態不能因此消失。
    pub fn nudge(&mut self) {
        self.nudged = Instant::now();
    }

    fn redrawing(&self) -> bool {
        self.pane != Pane::Working && self.nudged.elapsed() < REDRAW
    }

    fn send(&self, k: Key) {
        if let Some(p) = &self.proc {
            let _ = p.input.send(k);
        }
    }

    /// 處理輸出。回傳程式要放進剪貼簿的內容。
    pub fn output(&mut self, b: &[u8]) -> Option<String> {
        self.screen.process(b);
        (self.moved, self.stale) = (true, true);
        let seen = self.screen.callbacks_mut();
        let (reply, clip, title) = (std::mem::take(&mut seen.out), seen.clip.take(), seen.title.take());
        if let Some(t) = title.and_then(|t| topic(&t, &self.meta.agent)) {
            self.title = t;
        }
        if !reply.is_empty() {
            self.send(Key::Bytes(reply));
        }
        if self.last_in.elapsed() > ECHO && !self.redrawing() {
            self.last_out = Instant::now();
        }
        if !self.viewers.is_empty() {
            self.fresh.extend_from_slice(b);
        }
        let text = super::from_base64(&clip?)?;
        (!text.is_empty()).then_some(text)
    }

    /// 顯示的名稱。
    pub fn name(&self) -> String {
        if self.meta.unnamed && !self.title.is_empty() {
            self.title.clone()
        } else {
            self.meta.name.clone()
        }
    }

    pub fn exited(&mut self) {
        self.proc = None;
        (self.asked, self.aim) = (None, None);
        self.choices.clear();
        self.enter(Pane::Exited);
    }

    pub fn type_in(&mut self, b: Vec<u8>) {
        (self.told, self.unseen) = (None, None);
        // 移動游標還不算回答
        let moving = b.len() > 1 && b[0] == b'\x1b';
        if self.pane == Pane::NeedsYou && !moving || b.contains(&b'\r') {
            self.stir();
        }
        self.last_in = Instant::now();
        self.send(Key::Bytes(b));
    }

    /// 回答了問題或送出一句話，它就會開始做事，不必等到有輸出。
    fn stir(&mut self) {
        self.asked = None;
        self.choices.clear();
        if self.proc.is_some() {
            self.last_out = Instant::now();
            self.enter(Pane::Working);
        }
    }

    /// 說一段話，並按下 Enter。
    pub fn say(&mut self, text: &str) {
        let mut text = text.replace("\r\n", "\n").replace('\n', "\r");
        if text.starts_with('/') && !text.contains(char::is_whitespace) {
            text.push_str(agents::after_slash(&self.meta.agent));
        }
        let whole = if self.screen.screen().bracketed_paste() {
            format!("\x1b[200~{}\x1b[201~", text.replace("\x1b[201~", ""))
        } else {
            text
        };
        self.type_in(whole.into_bytes());
        self.send(Key::Rest(Duration::from_millis(200)));
        self.send(Key::Bytes(b"\r".to_vec()));
        self.stir();
    }

    /// 按一個鍵。「是」和「否」會換成畫面上那個選項的按鍵。
    pub fn press(&mut self, k: Press) -> Result<()> {
        let app = self.screen.screen().application_cursor();
        let b: &[u8] = match k {
            Press::Yes => return self.reply(Means::Yes, "y"),
            Press::No => return self.reply(Means::No, "n"),
            Press::Enter => b"\r",
            Press::Esc => b"\x1b",
            Press::Up if app => b"\x1bOA",
            Press::Up => b"\x1b[A",
            Press::Down if app => b"\x1bOB",
            Press::Down => b"\x1b[B",
        };
        self.type_in(b.to_vec());
        Ok(())
    }

    fn reply(&mut self, means: Means, raw: &str) -> Result<()> {
        let picks = self.read().picks;
        if let Some(p) = picks.iter().find(|p| p.choice.means == means) {
            let c = p.choice.clone();
            return self.choose(&c);
        }
        if !picks.is_empty() {
            let word = if means == Means::Yes { tl("只同意這一次") } else { tl("拒絕") };
            anyhow::bail!(tlf!("「{}」這次沒有「{}」的選項，請直接點要選的那一個", self.name(), word));
        }
        // 沒有選單，就是「(y/n)」這種。用一般方式讀一行的程式，還要按 Enter 才算送出
        let enter = if self.reads_lines() { "\r" } else { "" };
        self.type_in(format!("{raw}{enter}").into_bytes());
        self.stir();
        Ok(())
    }

    /// 選畫面上的一個答案。
    pub fn choose(&mut self, c: &Choice) -> Result<()> {
        let look = self.read();
        let same = look.picks.iter().find(|p| p.choice == *c);
        let Some(pick) = same else {
            anyhow::bail!(tlf!("「{}」的畫面已經變了，請再看一次它在問什麼", self.name()))
        };
        match pick.how {
            How::Key(k) => self.type_in(k.to_string().into_bytes()),
            How::Move(n) | How::Side(n) => {
                let key = match (pick.how, n < 0) {
                    (How::Side(_), true) => 'D',
                    (How::Side(_), false) => 'C',
                    (_, true) => 'A',
                    (_, false) => 'B',
                };
                let app = self.screen.screen().application_cursor();
                let arrow = format!("\x1b{}{key}", if app { 'O' } else { '[' });
                for _ in 0..n.unsigned_abs() {
                    self.type_in(arrow.clone().into_bytes());
                    self.send(Key::Rest(Duration::from_millis(40)));
                }
                self.aim = Some((Instant::now(), c.clone()));
                self.steer();
            }
        }
        self.stir();
        Ok(())
    }

    /// 游標真的停在要選的答案上，才按 Enter。
    pub fn steer(&mut self) {
        let Some((since, c)) = self.aim.clone() else { return };
        let there = self.read().picks.iter().any(|p| p.here && p.choice == c);
        if there {
            self.aim = None;
            self.type_in(b"\r".to_vec());
        } else if since.elapsed() > Duration::from_secs(2) {
            self.aim = None;
        }
    }

    /// 程式一次讀一行，而不是每按一個鍵就反應。
    fn reads_lines(&self) -> bool {
        let Some(fd) = self.proc.as_ref().and_then(|p| p.master.as_raw_fd()) else { return false };
        // SAFETY: termios 是單純的資料，全部是 0 也合法；fd 在 self.proc 還在的時候有效
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            libc::tcgetattr(fd, &mut t) == 0 && t.c_lflag & libc::ICANON != 0
        }
    }

    pub fn size(&self) -> (u16, u16) {
        let (r, c) = self.screen.screen().size();
        (r.get(), c.get())
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let (rows, cols) = (rows.max(2), cols.max(10));
        let (r, c) = self.screen.screen().size();
        if (r.get(), c.get()) != (rows, cols) {
            self.screen.set_size(at_least_one(rows), at_least_one(cols));
            if let Some(p) = &self.proc {
                let _ = p.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
            }
            self.nudge();
        }
    }

    /// 重畫整個畫面所需的內容。`back` 是往回看的行數，會自動限制在有的範圍內。
    pub fn snapshot(&mut self, back: usize) -> (u16, u16, usize, String) {
        let s = self.screen.screen_mut();
        s.set_scrollback(back);
        let real = s.scrollback();
        let text = s.state_formatted();
        s.set_scrollback(0);
        let (r, c) = s.size();
        (r.get(), c.get(), real, text)
    }

    /// 縮小顯示用的最後幾行。空白列和只有框線的列省略，小小的畫面才放得下內容。
    pub fn peek(&self, most: usize) -> Vec<String> {
        let s = self.screen.screen();
        let cols = s.size().1.get();
        let ink = |c: char| !c.is_whitespace() && !('\u{2500}'..='\u{257f}').contains(&c);
        let keep: Vec<bool> = s.rows(0, cols).map(|l| l.chars().any(ink)).collect();
        let rich = s.rows_formatted(0, cols).zip(keep).filter(|(_, k)| *k);
        let mut out: Vec<String> = rich.map(|(r, _)| r).collect();
        out.split_off(out.len().saturating_sub(most))
    }

    /// 最後幾行的純文字，包含已經捲上去的部分。
    pub fn tail(&mut self, lines: usize) -> String {
        let s = self.screen.screen_mut();
        let cols = s.size().1.get();
        s.set_scrollback(lines);
        let mut all: Vec<String> = Vec::new();
        for back in (1..=s.scrollback()).rev() {
            s.set_scrollback(back);
            all.extend(s.rows(0, cols).next());
        }
        s.set_scrollback(0);
        all.extend(s.rows(0, cols));
        while all.last().is_some_and(|l| l.trim().is_empty()) {
            all.pop();
        }
        all.split_off(all.len().saturating_sub(lines)).join("\n")
    }

    fn enter(&mut self, new: Pane) -> bool {
        if self.pane == new {
            return false;
        }
        (self.pane, self.since, self.entered, self.moved) = (new, sys::now(), Instant::now(), true);
        true
    }

    /// 現在的畫面在說什麼。
    fn read(&mut self) -> Look {
        if std::mem::take(&mut self.stale) {
            self.look = screen::look(self.screen.screen());
        }
        self.look.clone()
    }

    /// 依照輸出與畫面判斷狀態，回傳是否改變。`seen` 是本人正看著這個窗格。
    pub fn judge(&mut self, seen: bool) -> bool {
        if self.pane == Pane::Exited || self.redrawing() {
            return false;
        }
        let (still, look) = (self.last_out.elapsed(), self.read());
        let quiet = still >= QUIET;
        let choices: Vec<Choice> = look.picks.into_iter().map(|p| p.choice).collect();
        if !look.asking {
            self.asked = None;
        } else if self.asked.as_ref().is_none_or(|(_, c)| *c != choices) {
            self.asked = Some((Instant::now(), choices.clone()));
        }
        let asking = self.asked.as_ref().is_some_and(|(at, _)| quiet || at.elapsed() >= SETTLE);
        // 還在輸出的時候先不判斷，除非字一直停在最下面；已經說過用完的，字還在就算
        self.stalled = look.stalled.then(|| self.stalled.unwrap_or_else(Instant::now));
        let stuck = self.stalled.is_some_and(|t| t.elapsed() >= QUIET * 2);
        // 看剩餘量的畫面本來就會提到額度
        let working = self.meta.agent.id != agents::SHELL && !self.meta.agent.is_usage(&self.meta.task);
        let spent = working && look.spent && (quiet || stuck || self.spent);
        let choices = if asking { choices } else { Vec::new() };
        let news = (spent, &choices) != (self.spent, &self.choices);
        (self.spent, self.choices) = (spent, choices);
        // 程式開好了，現在可以交代工作。什麼都還沒畫的時候，打進去的字會掉在別的地方
        if !look.asking && self.entered.elapsed() > if quiet && !look.bare { QUIET } else { PATIENCE } {
            if let Some(text) = self.opening.take() {
                self.say(&text);
                return false;
            }
        }
        if self.unseen.is_some_and(|t| t.elapsed() > WARM) || self.unseen.is_some() && self.mentions_task() {
            self.unseen = None;
        }
        let called = quiet && std::mem::take(&mut self.screen.callbacks_mut().called);
        let long = self.pane == Pane::Working && self.entered.elapsed() > BRIEF + QUIET;
        let new = match self.told {
            _ if asking => Pane::NeedsYou,
            Some(Pane::Done) if seen => Pane::Idle,
            Some(p) => p,
            // 什麼都還沒畫，或還沒開始做交代的工作，就是還在啟動
            None if self.unseen.is_some() => Pane::Working,
            None if look.bare && self.entered.elapsed() < STUCK => Pane::Working,
            None if !quiet || look.busy && still < STUCK => Pane::Working,
            None if seen => Pane::Idle,
            None if long || called || self.pane == Pane::Done => Pane::Done,
            None => Pane::Idle,
        };
        if seen && self.told == Some(Pane::Done) {
            self.told = None;
        }
        self.enter(new) || news
    }

    /// 交代的工作有沒有出現在畫面上。只看開頭幾個字，後面可能折行了。
    fn mentions_task(&self) -> bool {
        let task = show(&self.meta.task);
        let start = fit(task.trim().lines().next().unwrap_or(""), 10);
        self.screen.screen().contents().contains(start.trim_end_matches('…'))
    }

    /// agent 自己回報的狀態。下次有人對它打字時失效。
    pub fn signal(&mut self, pane: Pane) {
        if self.proc.is_some() {
            self.told = Some(pane);
        }
    }

    pub fn kill(&mut self) {
        if let Some(p) = &mut self.proc {
            let _ = p.killer.kill();
        }
    }
}

/// 視窗標題裡在談的事。前面轉圈的符號不要，只寫程式名稱或路徑的也不算。
fn topic(title: &str, a: &Agent) -> Option<String> {
    let t: String = title.trim_start_matches(|c: char| !c.is_alphanumeric()).trim_end().chars().take(60).collect();
    let low = t.to_lowercase();
    let bin = a.command.split_whitespace().next().unwrap_or("").rsplit('/').next().unwrap_or("");
    let plain = [a.name.to_lowercase(), a.id.to_lowercase(), bin.to_lowercase()];
    let dull = plain.iter().any(|p| low == *p || low == format!("{p} agent") || low == format!("{p} cli"));
    let place = low.contains('@') && low.contains(':') || title.trim_start().starts_with(['/', '~']);
    (!t.is_empty() && !dull && !place).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn saved(dir: &str, command: &str, prompt: &str, task: &str) -> Saved {
        let agent = Agent { command: command.into(), prompt: prompt.into(), ..Agent::default() };
        let (name, dir, task) = ("測試".into(), dir.into(), task.into());
        Saved { id: 1, name, unnamed: true, dir, agent, task, group: 0, tree: None, mark: None }
    }

    /// 執行到結束，回傳畫面上的字。
    fn finish(t: &mut Term, rx: &std::sync::mpsc::Receiver<Ev>) -> String {
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Ev::Output(_, _, b)) => {
                    t.output(&b);
                }
                Ok(Ev::Exited(..)) => break,
                _ => {
                    t.judge(true);
                    assert!(t.entered.elapsed() < Duration::from_secs(15), "程式應該會結束：{}", t.tail(20));
                }
            }
        }
        t.tail(50)
    }

    #[test]
    fn runs_a_program_and_answers_terminal_questions() {
        let (tx, rx) = channel();
        // 詢問游標位置，再把收到的回答印出來
        let cmd = r#"sh -c 'printf "ab\033[6n"; stty raw -echo; dd bs=1 count=6 2>/dev/null | od -An -c; stty sane; echo 完成'"#;
        let mut t = Term::new(saved("/", cmd, "arg", ""));
        t.start(false, 10, 40, &Colors::default(), &tx).unwrap();
        let text = finish(&mut t, &rx);
        assert!(text.contains("1   ;   3   R"), "{text}");
        assert!(text.contains("完成"));
        let (r, c, back, data) = t.snapshot(100);
        assert_eq!((r, c, back), (10, 40, 0));
        assert!(data.contains("完成"));
        assert_eq!(t.peek(1).len(), 1);
    }

    #[test]
    fn the_opening_task_arrives_whole() {
        let task = "修正 \"timeout\" 和 $HOME，別忘了 `x`\n第二行 it's";
        for (cmd, prompt) in
            [("printf '[%s]\\n'", "arg"), ("sh -c 'echo ready; read a; read b; echo \"[$a|$b]\"'", "type")]
        {
            let (tx, rx) = channel();
            let mut t = Term::new(saved("/", cmd, prompt, task));
            t.start(false, 20, 80, &Colors::default(), &tx).unwrap();
            let text = finish(&mut t, &rx);
            assert!(text.contains("\"timeout\" 和 $HOME，別忘了 `x`") && text.contains("it's"), "{prompt}：{text}");
        }
    }

    #[test]
    fn nothing_is_typed_before_the_program_shows_up() {
        let (tx, rx) = channel();
        let mut t = Term::new(saved("/", "sh -c 'sleep 2.5; echo ready; read a; echo \"[$a]\"'", "type", "/usage"));
        t.start(false, 20, 80, &Colors::default(), &tx).unwrap();
        let from = Instant::now();
        while from.elapsed() < Duration::from_secs(2) {
            t.judge(false);
            assert!(t.opening.is_some(), "畫面還是空的就打字了");
            std::thread::sleep(Duration::from_millis(50));
        }
        let text = finish(&mut t, &rx);
        assert!(text.contains("[/usage]"), "{text}");
    }

    #[test]
    fn finished_work_waits_to_be_seen() {
        let (tx, _rx) = channel();
        let mut t = Term::new(saved("/", "sleep 30", "arg", ""));
        t.start(false, 10, 40, &Colors::default(), &tx).unwrap();
        let ago = |s| Instant::now().checked_sub(Duration::from_secs(s)).unwrap();
        // 工作了一陣子才停下來：做完了，直到有人看過
        t.output(b"ok\r\n");
        t.judge(false);
        assert_eq!(t.pane, Pane::Working);
        (t.entered, t.last_out) = (ago(9), ago(2));
        t.judge(false);
        assert_eq!(t.pane, Pane::Done);
        t.judge(false);
        assert_eq!(t.pane, Pane::Done);
        t.judge(true);
        assert_eq!(t.pane, Pane::Idle);
        // 響鈴代表想引起注意
        t.output(b"\x07");
        t.last_out = ago(2);
        t.judge(false);
        assert_eq!(t.pane, Pane::Done);
        t.judge(true);
        t.say("再改一下");
        assert_eq!(t.pane, Pane::Working, "交代之後就算在做事");
        // agent 自己說的算數，直到有人打字
        t.signal(Pane::Working);
        t.judge(false);
        assert_eq!(t.pane, Pane::Working, "很久沒輸出也還在做");
        t.signal(Pane::NeedsYou);
        t.judge(true);
        assert_eq!(t.pane, Pane::NeedsYou);
        t.press(Press::Yes).unwrap();
        t.judge(true);
        assert_eq!(t.pane, Pane::Working, "回答之後就會繼續做");
        t.last_out = ago(2);
        t.judge(true);
        assert_eq!(t.pane, Pane::Idle);
        t.kill();
    }

    #[test]
    fn a_slow_start_is_not_finished_work() {
        let (tx, _rx) = channel();
        let mut t = Term::new(saved("/", "sleep 30", "arg", "修好 uart 的 timeout，再補測試"));
        t.start(false, 10, 40, &Colors::default(), &tx).unwrap();
        let ago = |s| Instant::now().checked_sub(Duration::from_secs(s)).unwrap();
        // 開場動畫停下來了，但是還沒開始做交代的工作
        t.output("歡迎\r\n> ".as_bytes());
        t.judge(false);
        (t.entered, t.last_out) = (ago(9), ago(2));
        t.judge(false);
        assert_eq!(t.pane, Pane::Working);
        // 工作出現在畫面上之後，停下來就是做完了
        t.output("> 修好 uart 的 timeout，\r\n再補測試\r\n好了".as_bytes());
        (t.entered, t.last_out) = (ago(9), ago(2));
        t.judge(false);
        assert_eq!(t.pane, Pane::Done);
        t.kill();
        // 有的程式不會把工作印出來，等一陣子就照常判斷
        let mut t = Term::new(saved("/", "sleep 30", "arg", "修好它"));
        t.start(false, 10, 40, &Colors::default(), &tx).unwrap();
        t.output(b"ok");
        t.judge(false);
        (t.entered, t.last_out, t.unseen) = (ago(40), ago(2), Some(ago(31)));
        t.judge(false);
        assert_eq!(t.pane, Pane::Done);
        t.kill();
    }

    #[test]
    fn a_redraw_is_not_work() {
        let (tx, _rx) = channel();
        let mut t = Term::new(saved("/", "sleep 30", "arg", ""));
        t.start(false, 10, 40, &Colors::default(), &tx).unwrap();
        let ago = |s| Instant::now().checked_sub(Duration::from_secs(s)).unwrap();
        t.output(b"\x1b[?2031hok\r\n");
        t.judge(false);
        (t.entered, t.last_out) = (ago(9), ago(2));
        t.judge(false);
        assert_eq!(t.pane, Pane::Done);
        // 換配色或大小，程式清掉畫面重畫
        let light = Colors { back: "rgb:ffff/ffff/ffff".into(), ..Colors::default() };
        t.recolor(&light);
        t.output(b"\x1b[2J");
        t.judge(false);
        t.output(b"\x1b[Hok\r\n");
        t.judge(false);
        assert_eq!(t.pane, Pane::Done);
        t.nudged = ago(2);
        t.judge(false);
        assert_eq!(t.pane, Pane::Done, "還是做完了，等人來看");
        t.resize(20, 60);
        assert!(t.redrawing());
        // 真的在做事的時候，照常判斷
        t.say("再改一下");
        assert!(!t.redrawing());
        t.output(b"working\r\n");
        t.judge(false);
        assert_eq!(t.pane, Pane::Working);
        t.kill();
    }

    #[test]
    fn running_out_of_quota_is_noticed() {
        let mut t = Term::new(saved("/", "x", "arg", ""));
        t.pane = Pane::Idle;
        let ago = Instant::now().checked_sub(QUIET * 2).unwrap();
        t.output("■ You've hit your usage limit. Try again in 3 days.\r\n\r\n› ".as_bytes());
        t.judge(true);
        assert!(!t.spent, "還在輸出的時候先不判斷");
        t.last_out = ago;
        assert!(t.judge(true) && t.spent);
        t.output("\x1b[2J\x1b[H繼續做事\r\n".as_bytes());
        t.judge(true);
        assert!(!t.spent, "又開始動了就不算");
    }

    #[test]
    fn small_views_skip_empty_and_frame_rows() {
        let mut t = Term::new(saved("/", "", "arg", ""));
        t.output("第一行\r\n\r\n╭────╮\r\n│ \x1b[31m紅\x1b[m │\r\n╰────╯\r\n最後".as_bytes());
        let p = t.peek(9);
        assert_eq!(p.len(), 3);
        assert!(p[1].contains("紅") && p[1].contains("31"));
        assert_eq!(t.peek(1).len(), 1);
        // 程式要求複製的內容（base64 的「hi」）
        assert_eq!(t.output(b"\x1b]52;c;aGk=\x07").as_deref(), Some("hi"));
    }

    #[test]
    fn unnamed_agents_take_the_topic_from_the_title() {
        let mut m = saved("/", "claude", "arg", "");
        (m.agent.name, m.agent.id) = ("Claude Code".into(), "claude".into());
        let mut t = Term::new(m);
        for dull in ["✳ Claude Code", "me@host: ~/uart", "~/uart", "claude", ""] {
            t.output(format!("\x1b]0;{dull}\x07").as_bytes());
            assert_eq!(t.name(), "測試", "{dull}");
        }
        t.output("\x1b]2;⠂ 修 RX timeout\x07".as_bytes());
        assert_eq!(t.name(), "修 RX timeout");
        t.meta.unnamed = false;
        assert_eq!(t.name(), "測試");
    }

    #[test]
    fn tail_reaches_into_the_scrollback() {
        let mut t = Term::new(saved("/", "", "arg", ""));
        let text: Vec<String> = (1..=80).map(|i| format!("第 {i} 行")).collect();
        t.output(text.join("\r\n").as_bytes());
        assert_eq!(t.tail(40), text[40..].join("\n"));
        assert_eq!(t.tail(500), text.join("\n"));
    }
}
