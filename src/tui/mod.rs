//! 終端機畫面。agent 由 node 保管，關掉畫面後仍會繼續執行。

pub mod colors;
mod dialog;
mod form;
mod home;
mod mouse;
mod palette;
mod pane;
mod review;
#[cfg(test)]
mod tests;
pub mod text;
pub mod theme;
mod ui;
pub mod zoo;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{stdout, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use base64::prelude::*;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste, EnableFocusChange,
    EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Position, Rect};

use crate::lang::{self, tr, trf, Lang};
use crate::node::config::{self, Paths, Taste, UiConfig};
use crate::proto::*;
use crate::sprite::atlas;
use crate::wire::{self, Out};
use crate::{sprite, sys};
use dialog::{Act, Popup};
use mouse::{Go, Hit, List, Mark, Scroll};
use pane::{Peek, View};
use text::Input;
use theme::Theme;
use zoo::{Actor, Zoo, BEAT};

enum Ev {
    Term(Event),
    Node(Box<ToUi>),
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    /// 所有 agent 的總覽
    Home,
    Agent,
    Talk,
    Board,
    Approve,
    People,
    /// 還沒加入團隊時，說明怎麼加入
    Join,
}

impl Tab {
    fn text(self) -> &'static str {
        match self {
            Tab::Home => tr("總覽"),
            Tab::Join => tr("團隊"),
            Tab::Agent if lang::now() == Lang::Zh => "agent",
            Tab::Agent => "Agent",
            Tab::Talk => tr("頻道"),
            Tab::Board => tr("看板"),
            Tab::Approve => tr("核准"),
            Tab::People => tr("大家"),
        }
    }
}

/// 最下面一行的通知。
struct Toast {
    text: String,
    at: Instant,
    /// 點下去會帶人去的地方
    go: Option<Go>,
    /// 是別人的消息，不是自己剛才動作的結果
    news: bool,
}

/// 自己動作的結果，至少留這麼久才換成別的消息
const HOLD: Duration = Duration::from_secs(2);

/// 一個頻道的內容。
#[derive(Default)]
struct Log {
    list: Vec<Message>,
    more: bool,
    asked: bool,
    unread: usize,
    /// 有人提到我
    called: bool,
    /// 從最下面往回看幾行
    back: usize,
}

struct App {
    out: Out,
    cfg: UiConfig,
    /// 選過的語言與配色，以及要記在哪裡。測試時不記
    taste: Taste,
    paths: Option<Paths>,
    theme: Theme,
    /// 使用者的終端機原本的顏色。不會回答的終端機是 `None`
    native: Option<Colors>,
    /// 要用別的配色畫的範圍，也就是選配色時的樣本
    spare: Vec<(Rect, Theme)>,
    home: PathBuf,
    /// 執行 colla 的資料夾，也是開工的預設位置
    folder: String,
    full: bool,
    s: Local,
    tab: Tab,
    /// agent 窗格放大，收起左邊的清單
    wide: bool,
    prefix: bool,
    done: bool,

    cur: Option<u32>,
    view: Option<View>,
    /// 剛開工的窗格。還沒出現在狀態裡之前，先不要切到別的
    wanted: Option<u32>,
    peeks: HashMap<u32, Peek>,
    /// 每個 agent 現在的問題是什麼時候出現的
    posed: HashMap<u32, Instant>,
    /// 已經告訴 node 的事：正在收縮小畫面、正看著哪一個窗格
    peeking: bool,
    looking: Option<u32>,
    /// 終端機視窗有沒有在最前面。不會回報的終端機一直是 `None`
    focus: Option<bool>,
    /// 上次有鍵盤或滑鼠動作的時間
    touched: Instant,
    /// 整個畫面的範圍
    area: Rect,
    /// 還沒收到回覆的捲動要求，以及想捲到的位置
    scrolls: (usize, usize),
    pane: Rect,

    chan: String,
    logs: HashMap<String, Log>,
    input: Input,

    board_seen: bool,
    col: usize,
    row: [usize; 4],
    pick: usize,
    pick_back: usize,
    /// 正在看的核准請求，以及從什麼時候開始顯示
    reading: (i64, Instant),
    who: usize,

    popup: Option<Popup>,
    /// 被蓋住的視窗，關掉上面的之後會回來
    behind: Vec<Popup>,
    /// 視窗打開的時間
    opened: Instant,
    /// 已送出、等 hub 回覆的派工單。被拒絕時要還給使用者修改
    sent: BTreeMap<u64, Popup>,
    ticket: u64,
    toast: Option<Toast>,
    /// 等前一句看完再顯示的消息
    later: Option<Toast>,
    /// 自己的動物正在說的事，點泡泡會帶人過去
    lead: Option<Go>,

    zoo: Zoo,
    mine: Actor,
    beat: u32,
    last_beat: Instant,
    /// 下次閒聊的時間
    chat_at: Instant,

    /// 畫面上可以點的地方，後面的蓋在前面的上面
    hits: Vec<(Rect, Hit)>,
    /// 視窗的點擊區從第幾個開始
    under: usize,
    lists: BTreeMap<List, Scroll>,
    /// 滑鼠目前的位置
    at: Option<Position>,
    /// 滑鼠在窗格裡按住，放開時要通知裡面的程式
    held: bool,
    mark: Option<Mark>,
    /// 這幾列是上一列折行下來的
    joined: HashSet<u16>,
    /// 等畫面畫完就寫進剪貼簿
    clip: Option<String>,
    /// 已經說明過複製失敗時的做法
    copy_told: bool,
    /// 最近一次複製的內容
    last: String,
    /// 上一次點在哪裡，用來分辨連點兩下
    tapped: Option<(Instant, Position)>,
}

/// 打開畫面。`folder` 是使用者所在的資料夾。
pub fn run(paths: &Paths, folder: &Path) -> Result<()> {
    let cfg = config::load(paths)?.ui;
    let sock = UnixStream::connect(paths.sock()).context(tr("連不上 node"))?;
    let out = Out::new(&sock)?;
    let (tx, rx) = channel();
    let from_node = tx.clone();
    std::thread::spawn(move || {
        let mut r = BufReader::new(sock);
        while let Ok(Some(m)) = wire::read_shown(&mut r) {
            if from_node.send(Ev::Node(Box::new(m))).is_err() {
                return;
            }
        }
        let _ = from_node.send(Ev::Gone);
    });

    // 先確認 node 有回應，才切換到全螢幕。版本不合之類的訊息才看得到
    out.send(&ToLocal::Watch { proto: LOCAL });
    let first = loop {
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ev::Node(m)) => match *m {
                ToUi::State(s) => break *s,
                ToUi::Notice { text } => bail!(text),
                _ => {}
            },
            _ => bail!(tr("node 沒有回應。請執行 colla stop 後再試一次")),
        }
    };
    let old = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| {
        leave();
        old(i);
    }));
    let mut term = ratatui::init();
    let told = colors::ask();
    // 看不懂問題的終端機可能會把它印出來
    term.clear()?;
    std::thread::spawn(move || {
        while let Ok(e) = event::read() {
            if tx.send(Ev::Term(e)).is_err() {
                return;
            }
        }
        let _ = tx.send(Ev::Gone);
    });
    let _ = execute!(stdout(), EnableBracketedPaste, EnableFocusChange);
    mouse::through_tmux(true);
    if cfg.mouse {
        let _ = execute!(stdout(), EnableMouseCapture);
    }
    let mut app = App::new(out, cfg, paths.home.clone(), sys::short(folder, &paths.home), first);
    (app.taste, app.paths, app.native) = (Taste::load(paths), Some(paths.clone()), told.colors);
    app.full = zoo::full_color().unwrap_or(told.full);
    app.dress();
    let r = app.run(&mut term, &rx);
    leave();
    ratatui::restore();
    r
}

fn leave() {
    let _ = execute!(stdout(), DisableBracketedPaste, DisableFocusChange, DisableMouseCapture);
    colors::restore();
    mouse::through_tmux(false);
}

impl App {
    fn new(out: Out, cfg: UiConfig, home: PathBuf, folder: String, s: Local) -> Self {
        let mut a = Self {
            out,
            cfg,
            home,
            folder,
            full: zoo::full_color().unwrap_or(false),
            taste: Taste::default(),
            paths: None,
            theme: Theme::default(),
            native: None,
            spare: Vec::new(),
            tab: Tab::Home,
            wide: false,
            prefix: false,
            done: false,
            cur: s.sessions.first().map(|t| t.id),
            view: None,
            wanted: None,
            posed: HashMap::new(),
            peeks: HashMap::new(),
            peeking: false,
            looking: None,
            focus: None,
            touched: Instant::now(),
            area: Rect::default(),
            scrolls: (0, 0),
            pane: Rect::default(),
            chan: String::new(),
            logs: HashMap::new(),
            input: Input::new("", true),
            board_seen: false,
            col: 0,
            row: [0; 4],
            pick: 0,
            pick_back: 0,
            reading: (0, Instant::now()),
            who: 0,
            popup: None,
            behind: Vec::new(),
            opened: Instant::now(),
            sent: BTreeMap::new(),
            ticket: 0,
            toast: None,
            later: None,
            lead: None,
            zoo: Zoo::default(),
            mine: Actor::new(3.0),
            beat: 0,
            last_beat: Instant::now(),
            chat_at: Instant::now() + Duration::from_secs(90),
            hits: Vec::new(),
            under: 0,
            lists: BTreeMap::new(),
            at: None,
            held: false,
            mark: None,
            joined: HashSet::new(),
            clip: None,
            copy_told: false,
            last: String::new(),
            tapped: None,
            s,
        };
        if a.s.pet.is_none() {
            // 第一次打開：先選語言與配色，再選動物
            a.show(Popup::Look { at: 0, first: true });
        } else if let Some(o) = a.s.approvals.first() {
            let (n, go) = (a.s.approvals.len(), Go::Approval(o.job));
            a.mine.says(&trf!("有 {} 件事等你同意", n));
            a.lead = Some(go);
        }
        a
    }

    /// 換上選過的配色，並讓 node 用同一種語言。
    fn dress(&mut self) {
        self.theme = self.taste.theme(&self.cfg);
        self.out.send(&ToLocal::Lang(lang::now()));
        self.send_colors();
        if std::mem::take(&mut self.taste.renamed) {
            self.keep_taste();
            self.tell(tr("crew 改名為 colla 了，設定和紀錄都搬過來了").into(), None);
        } else if std::mem::take(&mut self.taste.news) {
            self.keep_taste();
            if self.s.pet.is_some() {
                let how = trf!("新增了五種配色和英文介面，按 Ctrl+{} 再按 t 換換看", self.cfg.prefix.to_uppercase());
                self.tell(how, Some(Go::Look));
            }
        }
    }

    /// 換配色，馬上看得到。
    fn wear(&mut self, t: Theme) {
        if self.theme != t {
            (self.theme, self.taste.theme) = (t, Some(t));
            self.keep_taste();
            self.send_colors();
        }
    }

    /// 換語言。已經收到的文字，用新的語言重新拿一次。
    fn speak(&mut self, l: Lang) {
        if lang::now() != l {
            lang::set(l);
            self.taste.lang = Some(l);
            self.out.send(&ToLocal::Lang(l));
            self.keep_taste();
            self.out.send(&ToLocal::Watch { proto: LOCAL });
            self.logs.clear();
            // 剛才說的話是另一種語言
            (self.toast, self.later) = (None, None);
            self.mine.hush();
        }
    }

    fn keep_taste(&self) {
        if let Some(p) = &self.paths {
            self.taste.save(p);
        }
    }

    /// 視窗邊緣和游標也要換，agent 也要知道現在是深色還是淺色。
    fn send_colors(&self) {
        let new = self.theme.colors(self.full);
        if let Some(c) = new.clone().or_else(|| self.native.clone()) {
            self.out.send(&ToLocal::Colors(c));
        }
        if let Some(old) = self.native.as_ref().filter(|_| !cfg!(test)) {
            colors::surround(new.as_ref(), old);
        }
    }

    fn show(&mut self, p: Popup) {
        (self.popup, self.opened, self.mark) = (Some(p), Instant::now(), None);
        self.behind.clear();
    }

    fn run(&mut self, term: &mut ratatui::DefaultTerminal, rx: &Receiver<Ev>) -> Result<()> {
        while !self.done {
            self.settle();
            term.draw(|f| self.draw(f))?;
            if let Some(text) = self.clip.take() {
                mouse::copy(&text);
            }
            self.fit();
            self.attend();
            let beat = Duration::from_millis(1000 / u64::from(BEAT));
            let mut wait = beat.saturating_sub(self.last_beat.elapsed());
            let from = Instant::now();
            loop {
                match rx.recv_timeout(wait) {
                    Ok(Ev::Term(e)) => self.term(e),
                    Ok(Ev::Node(m)) => self.node(*m),
                    Ok(Ev::Gone) => bail!(tr("node 已經停止。再執行一次 colla 就會重新啟動")),
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => bail!(tr("node 已經停止")),
                }
                // 輸出很多時合併成一次重畫
                if self.done || from.elapsed() > Duration::from_millis(30) {
                    break;
                }
                wait = Duration::ZERO;
            }
            if self.last_beat.elapsed() >= beat {
                self.last_beat = Instant::now();
                self.animate();
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ 狀態

    /// 讓各種選取的位置維持在有效範圍內。
    fn settle(&mut self) {
        if !self.s.hub.channels.contains(&self.chan) {
            if let Some(c) = self.s.hub.channels.first() {
                self.chan.clone_from(c);
            }
        }
        if self.tab == Tab::Talk && !self.chan.is_empty() && self.s.linked {
            let log = self.logs.entry(self.chan.clone()).or_default();
            if !log.asked {
                log.asked = true;
                self.out.send(&ToLocal::History { channel: self.chan.clone(), before: 0 });
            }
            (log.unread, log.called) = (0, false);
        }
        let sizes = self.columns().map(|c| c.len());
        for (row, n) in self.row.iter_mut().zip(sizes) {
            *row = (*row).min(n.saturating_sub(1));
        }
        // 第一次打開看板時，停在有工作的那一欄
        if self.tab == Tab::Board && !self.board_seen {
            self.board_seen = true;
            self.col = sizes.iter().position(|n| *n > 0).unwrap_or(0);
        }
        self.follow();
        self.who = self.who.min(self.s.hub.members.len().saturating_sub(1));
        if !self.tabs().contains(&self.tab) {
            // 剛連上團隊，或團隊的資料清掉了
            self.tab = if self.tab == Tab::Join { Tab::Talk } else { Tab::Home };
        }
        if self.wanted.is_some_and(|id| self.session(id).is_some()) {
            self.wanted = None;
        }
        if self.wanted.is_none() && self.cur.is_none_or(|id| self.session(id).is_none()) {
            self.cur = self.s.sessions.last().map(|t| t.id);
            self.view = None;
        }
        self.poll_job();
    }

    /// 核准名單變動時，仍然停在同一件上。那一件消失時才換到別件。
    fn follow(&mut self) {
        let list = &self.s.approvals;
        match list.iter().position(|o| o.job == self.reading.0) {
            Some(i) => self.pick = i,
            None => {
                self.pick = self.pick.min(list.len().saturating_sub(1));
                self.pick_back = 0;
                self.reading = (list.get(self.pick).map_or(0, |o| o.job), Instant::now());
            }
        }
    }

    fn read(&mut self, i: usize) {
        if let Some(o) = self.s.approvals.get(i) {
            (self.pick, self.pick_back, self.reading) = (i, 0, (o.job, Instant::now()));
        }
    }

    /// 窗格的大小或對象改變時，向 node 重新要一次畫面。
    fn fit(&mut self) {
        let Some(id) = self.cur.filter(|_| self.tab == Tab::Agent) else { return };
        let size = (self.pane.height, self.pane.width);
        if size.0 == 0 || size.1 == 0 {
            return;
        }
        match &mut self.view {
            Some(v) if v.id == id && v.size == size => return,
            Some(v) if v.id == id => v.size = size,
            _ => self.view = Some(View::new(id, size.0, size.1)),
        }
        self.live();
    }

    /// agent 窗格的大小。還沒打開過那一頁時，從整個畫面推算。
    fn room(&self) -> (u16, u16) {
        let side = if self.area.width >= 80 { 26 } else { 0 };
        // 上下各兩列，窄的畫面多一列切換用的標籤
        let rows = self.area.height.saturating_sub(4 + u16::from(side == 0));
        (rows, self.area.width.saturating_sub(side))
    }

    /// 本人在不在看。視窗在後面，或很久沒有動作，就當作不在。
    fn here(&self) -> bool {
        let quiet = self.touched.elapsed();
        match self.focus {
            Some(false) => false,
            Some(true) => quiet < Duration::from_secs(180),
            None => quiet < Duration::from_secs(60),
        }
    }

    /// 告訴 node 現在看著什麼，它才知道哪些事已經有人看到了。
    fn attend(&mut self) {
        let on = self.tab == Tab::Agent && self.popup.is_none() && self.here();
        let look = self.cur.filter(|_| on);
        if look != self.looking {
            self.looking = look;
            self.out.send(&ToLocal::Look { id: look });
        }
        let peek = self.tab == Tab::Home;
        if peek != self.peeking {
            self.peeking = peek;
            self.out.send(&ToLocal::Peek { on: peek });
        }
    }

    /// 回到目前的畫面。
    fn live(&mut self) {
        if let Some(v) = &self.view {
            self.scrolls = (0, 0);
            self.out.send(&ToLocal::Show { id: v.id, rows: v.size.0, cols: v.size.1 });
        }
    }

    fn animate(&mut self) {
        self.beat = self.beat.wrapping_add(1);
        let width = self.stage_width();
        self.zoo.step(&self.s.hub.members, width, self.cfg.quiet);
        let mood = self.mood();
        self.mine.wander(mood, 5.0, &[], self.cfg.quiet);
        if Instant::now() > self.chat_at {
            let r = sys::random::<2>();
            self.chat_at = Instant::now() + Duration::from_secs(240 + u64::from(r[0]) * 2);
            if !self.cfg.quiet && mood == Mood::Idle && self.popup.is_none() {
                self.chatter(r[1]);
            }
        }
        // 長的通知多留一會兒
        let stay = |t: &Toast| Duration::from_secs(if t.text.chars().count() > 30 { 14 } else { 7 });
        if self.toast.as_ref().is_some_and(|t| t.at.elapsed() > stay(t)) {
            self.toast = None;
        }
        if self.toast.as_ref().is_none_or(|t| t.at.elapsed() >= HOLD) {
            if let Some(new) = self.later.take() {
                self.toast = Some(Toast { at: Instant::now(), ..new });
            }
        }
        self.fade_mark();
    }

    fn chatter(&mut self, r: u8) {
        if let Some(p) = &self.s.pet {
            let say = &atlas().pet(&p.species).say;
            let line = lang::say(&say[usize::from(r) % say.len()]);
            self.say(&line);
        }
    }

    fn mood(&self) -> Mood {
        if !self.s.approvals.is_empty() {
            return Mood::Wait;
        }
        self.me().map_or(Mood::Idle, |m| if m.mood == Mood::Sleep { Mood::Idle } else { m.mood })
    }

    fn me(&self) -> Option<&Member> {
        self.member(&self.s.me)
    }

    fn member(&self, name: &str) -> Option<&Member> {
        self.s.hub.members.iter().find(|m| m.name == name)
    }

    fn say(&mut self, text: &str) {
        self.lead = None;
        self.mine.says(text);
        let me = self.s.me.clone();
        self.zoo.says(&me, text);
    }

    fn toast(&mut self, text: impl Into<String>) {
        let text = text.into();
        // 在說某一件工作時，點下去就打開它
        let id = mouse::numbers(&text).first().filter(|n| n.0 == 0).map(|n| n.2);
        let go = id.filter(|id| self.job(*id).is_some()).map(Go::Job);
        self.toast = Some(Toast { text, at: Instant::now(), go, news: false });
    }

    /// 值得知道的事：動物說一次、最下面也顯示一次，兩個都可以點。
    fn tell(&mut self, text: String, go: Option<Go>) {
        // 泡泡放不下太長的名稱，重點是發生什麼事
        let name = match go {
            Some(Go::Session(id) | Go::HandOver(id)) => self.session(id).map(|t| t.name.clone()),
            _ => None,
        };
        self.say(&name.map_or_else(|| text.clone(), |n| text.replace(&n, &fit(&n, 16))));
        self.lead.clone_from(&go);
        let new = Toast { text, at: Instant::now(), go, news: true };
        if self.toast.as_ref().is_some_and(|t| !t.news && t.at.elapsed() < HOLD) {
            self.later = Some(new);
        } else {
            self.toast = Some(new);
        }
    }

    /// 重要的事：本人沒在看時，請終端機跳出通知。
    fn ring(&self, text: &str) {
        let away = !self.here();
        let mut out = String::new();
        if self.cfg.notify && away {
            out = notice(text, &std::env::var("TERM").unwrap_or_default(), std::env::var_os("TMUX").is_some());
        }
        if self.cfg.bell || self.cfg.notify && away {
            out.push('\x07');
        }
        if !out.is_empty() && !cfg!(test) {
            let _ = stdout().write_all(out.as_bytes()).and_then(|()| stdout().flush());
        }
    }

    /// 看板四欄。完成的由新到舊，其餘由舊到新。
    fn columns(&self) -> [Vec<&Job>; 4] {
        Stage::ALL.map(|stage| {
            let mut v: Vec<&Job> = self.s.hub.jobs.iter().filter(|j| j.stage == stage).collect();
            if stage == Stage::Done {
                v.sort_by_key(|j| std::cmp::Reverse((j.ended, j.id)));
            } else {
                v.sort_by_key(|j| j.id);
            }
            v
        })
    }

    fn job(&self, id: i64) -> Option<&Job> {
        self.s.hub.jobs.iter().find(|j| j.id == id)
    }

    // ------------------------------------------------------------ node 送來的訊息

    fn node(&mut self, m: ToUi) {
        match m {
            ToUi::State(s) => self.update(*s),
            ToUi::History { channel, mut list, more } => {
                let log = self.logs.entry(channel).or_default();
                let first = log.list.first().map_or(i64::MAX, |m| m.id);
                list.retain(|m| m.id < first);
                list.append(&mut log.list);
                (log.list, log.more) = (list, more);
            }
            ToUi::Message(m) => self.heard(m),
            ToUi::Ticket { ticket, job, error } => {
                let back = self.sent.remove(&ticket);
                match job {
                    Some(id) => self.tell(trf!("#{} 派出去了", id), Some(Go::Job(id))),
                    None => match back {
                        Some(mut p) if self.popup.is_none() => {
                            p.complain(&error);
                            self.show(p);
                        }
                        _ => self.toast(error),
                    },
                }
            }
            ToUi::Log { job, lines } => {
                if let Some(Popup::Job(v)) = self.popup.as_mut().filter(|p| p.job() == Some(job)) {
                    v.lines = lines;
                }
            }
            ToUi::Result { job, text } => {
                if let Some(Popup::Job(v)) = self.popup.as_mut().filter(|p| p.job() == Some(job)) {
                    v.result = Some(text);
                }
            }
            ToUi::Screen { id, rows, cols, back, data } => {
                if let Some(v) = self.view.as_mut().filter(|v| v.id == id) {
                    v.repaint(rows, cols, back, &data);
                    self.scrolls.0 = self.scrolls.0.saturating_sub(1);
                    if self.scrolls.0 == 0 {
                        self.scrolls.1 = back;
                    }
                }
            }
            ToUi::Bytes { id, data } => {
                if let (Some(v), Ok(b)) = (self.view.as_mut().filter(|v| v.id == id), BASE64_STANDARD.decode(data)) {
                    v.feed(&b);
                }
            }
            ToUi::Poked { from, poke } => {
                self.mine.react(poke);
                let me = self.s.me.clone();
                self.zoo.visit(&from, &me, "", Some(poke));
                self.say(&match poke {
                    Poke::Pat => trf!("{} 摸摸我", from),
                    Poke::Snack => trf!("{} 給我點心", from),
                    Poke::Wave => trf!("{} 在打招呼", from),
                });
            }
            ToUi::WebLink { url } => {
                self.keep(url.clone());
                self.show(Popup::Link(url));
            }
            ToUi::Notice { text } => self.toast(text),
            ToUi::Started { ticket, ids, error } => self.started(ticket, &ids, &error),
            ToUi::Closed { text, .. } => {
                if !text.is_empty() {
                    self.toast(text);
                }
            }
            ToUi::Copied { text } => self.keep(text),
            ToUi::Peek { id, cols, lines } => {
                self.peeks.insert(id, Peek::new(cols, &lines));
            }
            ToUi::Tail { .. } => {}
            ToUi::Diff { of, diff } => self.got_diff(of, diff),
            ToUi::Merged { of, result } => self.got_merged(of, &result),
        }
    }

    fn heard(&mut self, m: Message) {
        let here = self.tab == Tab::Talk && self.chan == m.channel;
        let called = m.from != self.s.me && m.text.contains(&format!("@{}", self.s.me));
        if m.said == Said::Person && m.from != self.s.me {
            self.zoo.says(&m.from, &text::cut(&m.text, 24));
        }
        let log = self.logs.entry(m.channel.clone()).or_default();
        if !here && m.said != Said::Note && m.from != self.s.me {
            log.unread += 1;
            log.called |= called;
        }
        if called {
            let line = trf!("{} 在 #{} 叫你", m.from, channel_name(&m.channel));
            let go = Go::Channel(m.channel.clone());
            // 還沒讀過歷史的頻道，等打開時再一次取得
            if log.asked {
                log.list.push(m);
            }
            if !here || !self.here() {
                self.ring(&line);
                self.tell(line, Some(go));
            }
        } else if log.asked {
            log.list.push(m);
        }
    }

    /// 收到新的狀態。和舊的比較，把值得知道的變化告訴使用者。
    fn update(&mut self, new: Local) {
        let old = std::mem::replace(&mut self.s, new);
        // 內容、是否響鈴、點下去帶人去哪裡
        let mut news: Vec<(String, bool, Option<Go>)> = Vec::new();
        let mut visits: Vec<(String, String, &'static str)> = Vec::new();
        for a in &self.s.approvals {
            if !old.approvals.iter().any(|o| o.job == a.job && o.attempt == a.attempt) {
                news.push((trf!("{} 想請你幫忙：{}", a.from, a.title), true, Some(Go::Approval(a.job))));
            }
        }
        for t in self.s.sessions.iter().filter(|t| t.pane == Pane::NeedsYou) {
            let same = |o: &&Session| o.id == t.id && o.pane == t.pane && o.choices == t.choices;
            if !old.sessions.iter().any(|o| same(&o)) {
                self.posed.insert(t.id, Instant::now());
            }
        }
        for t in &self.s.sessions {
            let was = old.sessions.iter().find(|o| o.id == t.id).map(|o| o.pane);
            if was.is_none_or(|w| w == t.pane) || self.looking == Some(t.id) {
                continue;
            }
            // 只是看剩餘量，沒有做完不做完的問題
            if t.only_usage() && t.pane != Pane::NeedsYou {
                continue;
            }
            let go = Some(Go::Session(t.id));
            match t.pane {
                Pane::NeedsYou => news.push((trf!("「{}」在等你回答", t.name), true, go)),
                Pane::Done => {
                    // 同一件工作的每一份都好了，就可以比較了
                    let group: Vec<_> = self.s.sessions.iter().filter(|x| t.group > 0 && x.group == t.group).collect();
                    let busy = |x: &&&Session| matches!(x.pane, Pane::Working | Pane::NeedsYou);
                    if group.len() > 1 && !group.iter().any(|x| busy(&x)) {
                        let line = trf!("{} 份都做完了，點這裡比較", group.len());
                        news.push((line, true, Some(Go::Review(Work::Session(t.id)))));
                    } else {
                        news.push((trf!("「{}」做完了", t.name), true, go));
                    }
                }
                Pane::Exited => news.push((trf!("「{}」結束了", t.name), true, go)),
                _ => {}
            }
        }
        for t in self.s.sessions.iter().filter(|t| t.spent) {
            if old.sessions.iter().any(|o| o.id == t.id && !o.spent) {
                let (more, go) = if self.s.team {
                    (tr("，點這裡請同事接手"), Go::HandOver(t.id))
                } else {
                    ("", Go::Session(t.id))
                };
                news.push((trf!("「{}」的額度用完了{}", t.name, more), true, Some(go)));
            }
        }
        self.peeks.retain(|id, _| self.s.sessions.iter().any(|t| t.id == *id));
        // 正在看改動時，它停下來就換成最新的內容
        if let Some(Popup::Review(v)) = &self.popup {
            let at = |s: &Local| match v.of {
                Work::Session(id) => s.sessions.iter().find(|t| t.id == id).map(|t| (t.pane, t.changed)),
                Work::Job(_) => None,
            };
            let now = at(&self.s);
            if now != at(&old) && now.is_some_and(|n| n.0 != Pane::Working) {
                self.out.send(&ToLocal::Diff { of: v.of });
            }
        }
        for j in &self.s.hub.jobs {
            let Some(o) = old.hub.jobs.iter().find(|o| o.id == j.id) else { continue };
            if j.from == self.s.me {
                if o.stage != Stage::Done && j.stage == Stage::Done && j.label != Label::Cancelled {
                    let what = match j.label {
                        Label::Failed => tr("沒有完成"),
                        Label::Answered => tr("有回答了"),
                        _ => tr("做好了"),
                    };
                    news.push((format!("#{} {what}", j.id), true, Some(Go::Job(j.id))));
                } else if j.label == Label::Held && o.label != Label::Held && !j.note.is_empty() {
                    news.push((format!("#{} {}", j.id, j.note), true, Some(Go::Job(j.id))));
                }
            }
            if let Some(by) = &j.by {
                if o.stage != Stage::Running && j.stage == Stage::Running {
                    visits.push((j.from.clone(), by.clone(), "box"));
                } else if o.stage == Stage::Running && j.stage == Stage::Done {
                    visits.push((by.clone(), j.from.clone(), "note"));
                }
            }
        }
        for r in &self.s.running {
            if !old.running.iter().any(|o| o.job == r.job) {
                news.push((trf!("我們在幫 {} 跑 #{}", r.from, r.job), false, Some(Go::Job(r.job))));
            }
        }
        if old.linked && !self.s.linked && self.s.team {
            news.push((tr("和 hub 斷線了，正在重新連線").into(), false, None));
        }
        if !old.linked && self.s.linked {
            // 斷線期間的訊息要重新取得
            self.logs.clear();
        }
        for (from, to, carry) in visits {
            self.zoo.visit(&from, &to, carry, None);
        }
        if let Some((line, loud, go)) = news.pop() {
            if loud {
                self.ring(&line);
            }
            self.tell(line, go);
        }
    }

    // ------------------------------------------------------------ 鍵盤

    fn term(&mut self, e: Event) {
        match e {
            Event::FocusGained => self.focus = Some(true),
            Event::FocusLost => self.focus = Some(false),
            _ => {}
        }
        self.touched = Instant::now();
        match e {
            Event::Key(k) if k.kind != KeyEventKind::Release => self.key(&k),
            Event::Paste(s) => self.paste(&s),
            Event::Mouse(m) => self.mouse(&m),
            _ => {}
        }
    }

    fn paste(&mut self, s: &str) {
        match (&mut self.popup, self.tab) {
            (Some(p), _) => p.paste(s),
            (None, Tab::Agent) => {
                if let Some(v) = &self.view {
                    let b = v.paste(s);
                    self.type_in(b);
                }
            }
            (None, Tab::Talk) => self.input.insert(s),
            _ => {}
        }
    }

    fn type_in(&mut self, b: Vec<u8>) {
        let Some(id) = self.cur.filter(|_| !b.is_empty()) else { return };
        if self.scrolls.1 > 0 {
            self.live();
        }
        self.out.send(&ToLocal::Input { id, data: BASE64_STANDARD.encode(b) });
    }

    fn key(&mut self, k: &KeyEvent) {
        // 開始打字後，就不再標示滑鼠停著的地方
        (self.at, self.mark) = (None, None);
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if self.popup.is_some() {
            return self.popup_key(k);
        }
        if std::mem::take(&mut self.prefix) {
            return self.command(k);
        }
        if ctrl && k.code == KeyCode::Char(self.cfg.prefix) {
            self.prefix = true;
            return;
        }
        if k.modifiers.contains(KeyModifiers::ALT) && self.turn(k.code) {
            return;
        }
        match self.tab {
            Tab::Agent => self.agent_key(k),
            Tab::Talk => self.talk_key(k),
            _ => match k.code {
                KeyCode::Char('?') => self.show(Popup::Help(0)),
                KeyCode::Char(' ') if self.tab != Tab::Approve => self.show_palette(),
                KeyCode::Char('d') if self.s.team && self.tab != Tab::People => self.dispatch(None, Mode::Edit, ""),
                c if self.turn(c) => {}
                _ => match self.tab {
                    Tab::Home => self.home_key(k),
                    Tab::Board => self.board_key(k),
                    Tab::Approve => self.approve_key(k),
                    Tab::People => self.people_key(k),
                    _ => {}
                },
            },
        }
    }

    /// 數字鍵換頁。回傳是不是真的換了。
    fn turn(&mut self, code: KeyCode) -> bool {
        let KeyCode::Char(c @ '1'..='9') = code else { return false };
        let Some(t) = self.tabs().get(c as usize - '1' as usize) else { return false };
        self.tab = *t;
        true
    }

    /// 前置鍵之後的那個鍵。
    fn command(&mut self, k: &KeyEvent) {
        match k.code {
            KeyCode::Char(c) if k.modifiers.contains(KeyModifiers::CONTROL) && c == self.cfg.prefix => {
                // 連按兩次，把原本的按鍵送進窗格
                if let (Tab::Agent, Some(v)) = (self.tab, &self.view) {
                    let b = v.key(k);
                    self.type_in(b);
                }
            }
            KeyCode::Char(' ') => self.show_palette(),
            KeyCode::Char('c') => self.open_start(),
            KeyCode::Char('v') => {
                if let Some(id) = self.cur {
                    self.review(Work::Session(id));
                }
            }
            KeyCode::Char('z') => self.act(Hit::Wide, Rect::default(), Position::default()),
            KeyCode::Char(',') => self.act(Hit::Rename, Rect::default(), Position::default()),
            KeyCode::Char('n') | KeyCode::Right => self.cycle(1),
            KeyCode::Char('p') | KeyCode::Left => self.cycle(-1),
            KeyCode::Char('x') => self.ask_close(),
            KeyCode::Char('q') => self.done = true,
            KeyCode::Char('d') if self.s.team => self.dispatch(None, Mode::Edit, ""),
            KeyCode::Char('w') if self.s.team => self.out.send(&ToLocal::WebLink),
            KeyCode::Char('[') | KeyCode::PageUp => self.scroll_pane(i32::from(self.pane.height) / 2),
            KeyCode::Char('t') => self.act(Hit::Look, Rect::default(), Position::default()),
            KeyCode::Char('?') => self.show(Popup::Help(0)),
            c => drop(self.turn(c)),
        }
    }

    fn cycle(&mut self, by: isize) {
        let n = self.s.sessions.len();
        if n > 0 {
            let at = self.s.sessions.iter().position(|t| Some(t.id) == self.cur).unwrap_or(0);
            self.cur = Some(self.s.sessions[(at + n).wrapping_add_signed(by) % n].id);
            self.tab = Tab::Agent;
        }
    }

    fn ask_close(&mut self) {
        let Some(t) = self.cur.and_then(|id| self.session(id)) else { return };
        let (id, over) = (t.id, t.pane == Pane::Exited);
        let close = |drop| Act::Close { id, drop };
        if t.tree.is_some() && t.changed > 0 {
            let end = if over { "" } else { tr("裡面的程式會一起結束。") };
            let text = trf!("「{}」改了 {} 個檔案，還沒合併。{}", t.name, t.changed, end);
            let options = vec![
                (tr("收掉，改動留在 branch").into(), close(false)),
                (tr("看改動").into(), Act::Review(Work::Session(id))),
                (tr("丟掉改動").into(), close(true)),
            ];
            return self.show(Popup::Confirm { text, options, no: tr("不要") });
        }
        if over {
            return self.out.send(&ToLocal::Close { id, drop: false });
        }
        let text = trf!("要收掉「{}」嗎？裡面的程式會一起結束。", t.name);
        self.show(Popup::confirm(text, tr("收掉"), close(false)));
    }

    fn agent_key(&mut self, k: &KeyEvent) {
        let Some(t) = self.cur.and_then(|id| self.session(id)) else {
            match k.code {
                KeyCode::Enter | KeyCode::Char('c') => self.open_start(),
                KeyCode::Char(' ') => self.show_palette(),
                KeyCode::Char('?') => self.show(Popup::Help(0)),
                c => drop(self.turn(c)),
            }
            return;
        };
        if t.pane == Pane::Exited && self.scrolls.1 == 0 {
            let (id, resume) = (t.id, !t.agent.resume.is_empty());
            match k.code {
                KeyCode::Char('r') | KeyCode::Enter => self.out.send(&ToLocal::Again { id, resume }),
                KeyCode::Char('s') => self.out.send(&ToLocal::Again { id, resume: false }),
                KeyCode::Char('v') => self.review(Work::Session(id)),
                KeyCode::Char('x') => self.ask_close(),
                _ => {}
            }
            return;
        }
        if self.scrolls.1 > 0 {
            let page = i32::from(self.pane.height);
            match k.code {
                KeyCode::Up | KeyCode::Char('k') => return self.scroll_pane(1),
                KeyCode::Down | KeyCode::Char('j') => return self.scroll_pane(-1),
                KeyCode::PageUp => return self.scroll_pane(page),
                KeyCode::PageDown | KeyCode::Char(' ') => return self.scroll_pane(-page),
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => return self.live(),
                _ => {}
            }
        }
        if let Some(v) = &self.view {
            let b = v.key(k);
            self.type_in(b);
        }
    }

    fn scroll_pane(&mut self, by: i32) {
        let Some(id) = self.cur.filter(|_| self.tab == Tab::Agent) else { return };
        let to = self.scrolls.1.saturating_add_signed(by as isize);
        if to == 0 {
            if self.scrolls.1 > 0 {
                self.live();
            }
            return;
        }
        self.scrolls = (self.scrolls.0 + 1, to);
        self.out.send(&ToLocal::Scroll { id, back: to });
    }

    // ---- 頻道

    fn talk_key(&mut self, k: &KeyEvent) {
        match k.code {
            KeyCode::Enter if k.modifiers.is_empty() => self.send(),
            KeyCode::Tab => {
                let w = self.input.word();
                match w.strip_prefix('@') {
                    Some(part) => {
                        let hit = self.s.hub.members.iter().map(|m| &m.name).find(|n| n.starts_with(part));
                        if let Some(n) = hit.cloned() {
                            self.input.replace_word(&format!("@{n} "));
                        }
                    }
                    None => self.next_channel(1),
                }
            }
            KeyCode::BackTab => self.next_channel(-1),
            KeyCode::PageUp => self.scroll_talk(10),
            KeyCode::PageDown => self.scroll_talk(-10),
            KeyCode::Esc => self.input.clear(),
            _ => {
                // 輸入框只有一行時，上下鍵用來看之前的訊息
                if !self.input.key(k) {
                    match k.code {
                        KeyCode::Up => self.scroll_talk(1),
                        KeyCode::Down => self.scroll_talk(-1),
                        _ => {}
                    }
                }
            }
        }
    }

    fn next_channel(&mut self, by: isize) {
        let list = &self.s.hub.channels;
        if let Some(at) = list.iter().position(|c| *c == self.chan) {
            self.chan = list[(at + list.len()).wrapping_add_signed(by) % list.len()].clone();
        }
    }

    fn scroll_talk(&mut self, by: isize) {
        let Some(log) = self.logs.get_mut(&self.chan) else { return };
        // 上限由畫面決定，因為換行之後才知道有幾行
        log.back = log.back.saturating_add_signed(by);
    }

    fn send(&mut self) {
        let text = self.input.value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let Some(cmd) = text.strip_prefix('/') else {
            if !self.s.linked {
                return self.toast(tr("連不上 hub，訊息沒有送出"));
            }
            self.out.send(&ToLocal::Say { channel: self.chan.clone(), text });
            self.input.clear();
            if let Some(log) = self.logs.get_mut(&self.chan) {
                log.back = 0;
            }
            return;
        };
        let (word, rest) = cmd.split_once(char::is_whitespace).unwrap_or((cmd, ""));
        match word {
            "ask" | "do" => {
                let mode = if word == "ask" { Mode::Ask } else { Mode::Edit };
                let rest = rest.trim();
                let (to, prompt) = match rest.strip_prefix('@') {
                    Some(r) => {
                        let (n, p) = r.split_once(char::is_whitespace).unwrap_or((r, ""));
                        (Some(n.to_string()), p.trim().to_string())
                    }
                    None => (None, rest.to_string()),
                };
                self.dispatch(to.as_deref(), mode, &prompt);
            }
            "new" if good_name(rest.trim()) => {
                self.out.send(&ToLocal::OpenChannel { channel: rest.trim().into() });
            }
            "new" => self.show(Popup::channel()),
            "web" => self.out.send(&ToLocal::WebLink),
            "help" => self.show(Popup::Help(0)),
            _ => return self.toast(trf!("沒有 /{} 這個指令。可以用 /ask /do /new /web /help", word)),
        }
        self.input.clear();
    }

    // ---- 看板

    fn board_key(&mut self, k: &KeyEvent) {
        let n = self.columns()[self.col].len();
        let row = &mut self.row[self.col];
        match k.code {
            KeyCode::Left | KeyCode::Char('h') => self.col = self.col.saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l') => self.col = (self.col + 1).min(3),
            KeyCode::Up | KeyCode::Char('k') => *row = row.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => *row = (*row + 1).min(n.saturating_sub(1)),
            KeyCode::Enter => {
                if let Some(id) = self.columns()[self.col].get(self.row[self.col]).map(|j| j.id) {
                    self.open_job(id);
                }
            }
            _ => {}
        }
    }

    fn open_job(&mut self, id: i64) {
        self.out.send(&ToLocal::Log { job: id });
        if self.job(id).is_some_and(|j| j.stage == Stage::Done && j.from == self.s.me) {
            self.out.send(&ToLocal::Result { job: id });
        }
        self.show(Popup::job_view(id));
    }

    /// 工作還沒結束時，每兩秒更新一次紀錄。
    fn poll_job(&mut self) {
        let Some(id) = self.popup.as_ref().and_then(Popup::job) else { return };
        let (done, mine) = self.job(id).map_or((true, false), |j| (j.stage == Stage::Done, j.from == self.s.me));
        let Some(Popup::Job(v)) = &mut self.popup else { return };
        if v.asked.elapsed() < Duration::from_secs(2) || v.settled {
            return;
        }
        v.asked = Instant::now();
        v.settled = done && (!mine || v.result.as_ref().is_some_and(|r| !r.is_empty()));
        self.out.send(&ToLocal::Log { job: id });
        if done && mine {
            self.out.send(&ToLocal::Result { job: id });
        }
    }

    // ---- 核准

    fn approve_key(&mut self, k: &KeyEvent) {
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => self.read(self.pick.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.read(self.pick + 1),
            KeyCode::PageUp => self.pick_back = self.pick_back.saturating_sub(8),
            KeyCode::PageDown | KeyCode::Char(' ') => self.pick_back += 8,
            KeyCode::Char('a') => self.approve(),
            KeyCode::Char('r') => self.decline(),
            _ => {}
        }
    }

    fn approve(&mut self) {
        // 畫面剛換成另一件時，按下去的可能是為了前一件
        if self.reading.1.elapsed() < Duration::from_millis(500) {
            return;
        }
        if let Some(o) = self.s.approvals.get(self.pick) {
            let (job, text) = (o.job, trf!("同意 #{}，完成後會通知 {}", o.job, o.from));
            self.out.send(&ToLocal::Approve { job });
            self.toast(text);
        }
    }

    fn decline(&mut self) {
        if let Some(o) = self.s.approvals.get(self.pick) {
            let p = Popup::decline(o);
            self.show(p);
        }
    }

    // ---- 大家

    fn people_key(&mut self, k: &KeyEvent) {
        let last = self.s.hub.members.len().saturating_sub(1);
        match k.code {
            KeyCode::Up | KeyCode::Left | KeyCode::Char('k' | 'h') => self.who = self.who.saturating_sub(1),
            KeyCode::Down | KeyCode::Right | KeyCode::Char('j' | 'l') => self.who = (self.who + 1).min(last),
            KeyCode::Char('p') | KeyCode::Enter => self.poke(Poke::Pat),
            KeyCode::Char('s') => self.poke(Poke::Snack),
            KeyCode::Char('w') => self.poke(Poke::Wave),
            KeyCode::Char('a') => self.dispatch_to_selected(Mode::Ask),
            KeyCode::Char('d') => self.dispatch_to_selected(Mode::Edit),
            KeyCode::Char('u') => self.show_gauges(),
            KeyCode::Char('e') => self.show(Popup::pet(self.s.pet.as_ref())),
            KeyCode::Char('g') => self.show(Popup::donate(&self.s.donate)),
            KeyCode::Char('r') => self.show(Popup::project(&self.s, &self.home, None)),
            KeyCode::Char('v') => self.show(Popup::skills(&self.s)),
            _ => {}
        }
    }

    fn poke(&mut self, p: Poke) {
        let Some(to) = self.s.hub.members.get(self.who).map(|m| m.name.clone()) else { return };
        let me = self.s.me.clone();
        if to == me {
            self.zoo.react(&me, p);
            self.mine.react(p);
            self.chatter(sys::random::<1>()[0]);
        } else {
            self.zoo.visit(&me, &to, if p == Poke::Snack { "cookie" } else { "" }, Some(p));
            self.out.send(&ToLocal::Poke { to, poke: p });
        }
    }

    fn dispatch_to_selected(&mut self, mode: Mode) {
        let who = self.s.hub.members.get(self.who).map(|m| m.name.clone());
        self.dispatch(who.as_deref(), mode, "");
    }

    fn dispatch(&mut self, to: Option<&str>, mode: Mode, prompt: &str) {
        let to = to.filter(|n| *n != self.s.me);
        if let Some(n) = to.filter(|n| self.member(n).is_none()) {
            let line = trf!("找不到成員 {}", n);
            return self.toast(line);
        }
        let channel = if self.chan.is_empty() { LOBBY.into() } else { self.chan.clone() };
        self.show(Popup::dispatch(&self.s, channel, to, mode, prompt));
    }
}

/// 請終端機跳出桌面通知。不支援的終端機會忽略這些序列。
fn notice(text: &str, term: &str, tmux: bool) -> String {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    let s = if term.starts_with("rxvt") || term.starts_with("foot") {
        format!("\x1b]777;notify;colla;{}\x1b\\", text.replace(';', ","))
    } else {
        format!("\x1b]9;colla: {text}\x1b\\")
    };
    if tmux {
        // 包起來，原樣交給外面的終端機
        format!("\x1bPtmux;{}\x1b\\", s.replace('\x1b', "\x1b\x1b"))
    } else {
        s
    }
}

/// 成員名字的顏色，和圍巾一致。
fn tint(p: &Pet) -> ratatui::style::Color {
    use ratatui::style::Color as C;
    // 圍巾的黃用亮黃，才不會和「需要注意」的黃混在一起
    [C::Red, C::Green, C::Blue, C::LightYellow, C::Magenta, C::Cyan][p.scarf as usize % sprite::SCARVES.len()]
}
