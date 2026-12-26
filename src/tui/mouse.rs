//! 滑鼠。畫面上看得到的動作都點得到，拖曳可以選字複製。

use std::io::{stdout, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use base64::prelude::*;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};

use super::dialog::{Act, Popup};
use super::form::Spot;
use super::text::width;
use super::theme::Theme;
use super::{App, Tab};
use crate::lang::{tr, trf, Lang};
use crate::proto::*;
use crate::sys;

/// 點下去會做的事。
/// 問題出現不到這麼久，還來不及看清楚
const GLANCE: Duration = Duration::from_millis(400);

#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    // 到處都有
    Tab(Tab),
    /// 找指令
    Palette,
    /// 指令面板裡的第幾項
    Pick(usize),
    Dispatch,
    Web,
    Help,
    /// 選語言與配色
    Look,
    Speak(Lang),
    Wear(Theme),
    Leave,
    Go(Go),
    /// 可以拖曳選字的文字
    Text,
    /// 往下看一頁
    More,
    /// 放不下的清單，往上或往下捲幾個
    Scroll(List, isize),

    // 左側
    Session(u32),
    CloseSession(u32),
    NewSession,
    /// 自己的動物
    Mine,

    // 總覽
    /// 進去看完整的畫面
    Tile(u32),
    /// 在目前的資料夾，馬上開這一種 agent
    Launch(String),
    /// 替使用者對這個 agent 按鍵
    Press(u32, Press),
    /// 選它問的問題的一個答案
    Choose(u32, Choice),
    /// 重新執行。true 是接續上次的對話
    Again(u32, bool),
    /// 請同事的 agent 接著做
    HandOver(u32),

    /// 放大 agent 的畫面，或縮回來
    Wide,
    Rename,

    // 看改動
    Review(Work),
    File(usize),
    /// 對 agent 說話，可以附上差異裡的某一行
    Tell(Option<usize>),
    /// 合併。true 是順便收掉
    Merge(bool),
    /// 看過了，之後只算新的改動
    Seen,
    /// 請 agent 解決衝突
    Fix,
    /// 丟掉改動
    Drop,

    // agent 窗格
    Pane,
    /// 從往回看的地方回到最下面
    Live,
    /// 替使用者按下這個鍵
    Key(KeyCode, KeyModifiers),
    Paste,

    // 頻道
    Channel(String),
    NewChannel,
    /// 在訊息裡提到這個人
    Mention(String),
    Typing,
    Say,
    Newest,

    // 看板
    Column(usize),
    Card(usize, i64),

    // 核准
    Approval(usize),
    Approve,
    Decline,

    // 大家
    Person(usize),
    Animal(usize),
    Poke(Poke),
    Ask,
    Give,
    Pet,
    Donate,
    Project,
    Skills,
    /// 請這個 agent 顯示自己的剩餘量
    Gauge(String),
    /// 還沒選要看哪一個的剩餘量
    Gauges,

    // 視窗
    /// 視窗裡沒有作用的地方
    Popup,
    Close,
    /// 要先確認的事，選第幾個做法
    Choice(usize),
    Copy,
    /// 對這件工作做的事，和鍵盤的按鍵相同
    Job(char),
    Form(Spot, Rect),
    Species(usize),
    Scarf(u8),
    PetName,
    Hatch,
}

/// 可能放不下的清單。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum List {
    Tiles,
    Palette,
    Files,
    Sessions,
    Channels,
    Board(usize),
    Offers,
    Team,
}

/// 清單從第幾個開始顯示。
#[derive(Default)]
pub struct Scroll {
    from: usize,
    /// 上次畫的時候選到第幾個
    seen: usize,
}

impl Scroll {
    pub fn by(&mut self, n: isize) {
        self.from = self.from.saturating_add_signed(n);
    }

    /// 要顯示的範圍。選取改變時才捲到看得到它，所以點選看得到的項目時，清單不會跳動。
    pub fn view(&mut self, n: usize, fit: usize, at: usize) -> std::ops::Range<usize> {
        let fit = fit.max(1);
        if std::mem::replace(&mut self.seen, at) != at {
            self.from = self.from.clamp((at + 1).saturating_sub(fit), at);
        }
        self.from = self.from.min(n.saturating_sub(fit));
        self.from..(self.from + fit).min(n)
    }
}

/// 通知和 #編號 會帶人去的地方。
#[derive(Clone, Debug, PartialEq)]
pub enum Go {
    Approval(i64),
    Session(u32),
    Review(Work),
    HandOver(u32),
    Job(i64),
    Channel(String),
    /// 選語言與配色
    Look,
    /// 看完整的通知
    Note(String),
}

impl Hit {
    /// 滑鼠停在上面時的樣子，讓人知道這裡可以點。
    fn glow(&self) -> Option<Modifier> {
        match self {
            Hit::Text
            | Hit::Pane
            | Hit::Tile(_)
            | Hit::Typing
            | Hit::Mine
            | Hit::Animal(_)
            | Hit::Column(_)
            | Hit::Popup
            | Hit::PetName
            | Hit::Form(Spot::Field(_), _) => None,
            Hit::Tab(_)
            | Hit::Tell(Some(_))
            | Hit::Go(_)
            | Hit::Session(_)
            | Hit::Channel(_)
            | Hit::Mention(_)
            | Hit::Card(..)
            | Hit::Approval(_)
            | Hit::Person(_)
            | Hit::Wear(_)
            | Hit::Species(_) => Some(Modifier::UNDERLINED),
            _ => Some(Modifier::REVERSED),
        }
    }
}

/// 拖曳選取的範圍。
pub struct Mark {
    /// 只能在同一塊文字裡選
    area: Rect,
    from: Position,
    to: Position,
    /// 放開滑鼠的時間
    done: Option<Instant>,
    copied: bool,
    /// 按下去的地方是文字裡的連結。沒有拖曳就放開時，才算是點它
    tap: Option<Hit>,
    /// 連點兩下選到的字詞，畫的時候才知道有多長
    word: bool,
}

impl Mark {
    pub fn new(area: Rect, at: Position) -> Self {
        Self { area, from: at, to: at, done: None, copied: false, tap: None, word: false }
    }

    fn word(area: Rect, at: Position) -> Self {
        Self { word: true, done: Some(Instant::now()), ..Self::new(area, at) }
    }

    /// 依閱讀順序排好的頭尾。
    fn ends(&self) -> (Position, Position) {
        let key = |p: Position| (p.y, p.x);
        if key(self.from) <= key(self.to) {
            (self.from, self.to)
        } else {
            (self.to, self.from)
        }
    }

    /// 每一列選到哪幾格。
    fn rows(&self) -> impl Iterator<Item = (u16, std::ops::RangeInclusive<u16>)> + use<> {
        let ((a, b), area) = (self.ends(), self.area);
        (a.y..=b.y).map(move |y| {
            let from = if y == a.y { a.x } else { area.left() };
            let to = if y == b.y { b.x } else { area.right() - 1 };
            (y, from..=to)
        })
    }
}

/// 寫入使用者那一端的剪貼簿。多數終端機支援 OSC 52，經過 SSH 也有效。
pub fn copy(text: &str) {
    let set = |k| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    if set("TMUX") {
        // 也放進 tmux 自己的剪貼簿，在別的窗格才貼得出來
        tmux_copy(text);
    }
    let s = osc52(text, set("TMUX"), !set("TMUX") && set("STY"));
    let _ = stdout().write_all(s.as_bytes()).and_then(|()| stdout().flush());
}

fn tmux_copy(text: &str) {
    let mut cmd = Command::new("tmux");
    cmd.args(["load-buffer", "-w", "-"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else { return };
    // 寫完要關掉，它才知道結束了
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(text.as_bytes());
    }
    let _ = child.wait();
}

/// tmux 預設會擋下剪貼簿和桌面通知。只替 colla 自己這一格打開，離開時還原。
///
/// 裡面的 agent 碰不到：它們的輸出是 colla 重新畫的，不會原樣送出去。
pub fn through_tmux(on: bool) {
    let Some(pane) = std::env::var_os("TMUX").and_then(|_| std::env::var_os("TMUX_PANE")) else { return };
    let set = |how: &str, value: &[&str]| {
        let mut c = Command::new("tmux");
        c.args(["set", how, "-t"]).arg(&pane).arg("allow-passthrough").args(value);
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    };
    if on {
        // all 是切到別的視窗時也能通知，3.4 才有。更舊的版本本來就不擋
        let _ = set("-p", &["all"]) || set("-p", &["on"]);
    } else {
        set("-pu", &[]);
    }
}

fn osc52(text: &str, tmux: bool, screen: bool) -> String {
    let plain = format!("\x1b]52;c;{}\x07", BASE64_STANDARD.encode(text));
    if tmux {
        // tmux 自己寫的時候不會說是哪一種剪貼簿，xterm 會放到按中鍵貼的那一個。所以包起來，原樣交給外面的終端機
        return format!("\x1bPtmux;{}\x1b\\{plain}", plain.replace('\x1b', "\x1b\x1b"));
    }
    if screen {
        // screen 也會轉交，但舊版每一段不能超過 256 個字
        let part = |c: &[u8]| format!("\x1bP{}\x1b\\", String::from_utf8_lossy(c));
        return plain.as_bytes().chunks(250).map(part).collect();
    }
    plain
}

impl App {
    /// 這個位置最上層的東西。視窗打開時，後面的畫面點不到。
    fn hit(&self, at: Position) -> Option<(Rect, Hit)> {
        self.hits[self.under..].iter().rev().find(|(r, _)| r.contains(at)).cloned()
    }

    pub(super) fn mouse(&mut self, m: &MouseEvent) {
        let at = Position::new(m.column, m.row);
        self.at = Some(at);
        if self.drag(m.kind, at) {
            return;
        }
        let hit = self.hit(at);
        if self.pass_to_pane(m, hit.as_ref()) {
            return;
        }
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => self.click(at, hit),
            MouseEventKind::Down(_) => self.paste_at(at, hit),
            MouseEventKind::ScrollUp => self.wheel(false, hit),
            MouseEventKind::ScrollDown => self.wheel(true, hit),
            _ => {}
        }
    }

    /// 正在拖曳選字。回傳 true 代表這個事件用掉了。
    fn drag(&mut self, kind: MouseEventKind, at: Position) -> bool {
        let Some(m) = self.mark.as_mut().filter(|m| m.done.is_none()) else { return false };
        match kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                // 拖曳過就不是連點兩下
                self.tapped = None;
                m.to = Position::new(
                    at.x.clamp(m.area.left(), m.area.right() - 1),
                    at.y.clamp(m.area.top(), m.area.bottom() - 1),
                );
            }
            MouseEventKind::Up(MouseButton::Left) if m.from == m.to => {
                let tap = m.tap.take();
                self.mark = None;
                self.tap(tap);
            }
            MouseEventKind::Up(MouseButton::Left) => m.done = Some(Instant::now()),
            _ => return false,
        }
        true
    }

    /// 窗格裡的程式自己會處理滑鼠時，原樣轉給它。
    fn pass_to_pane(&mut self, m: &MouseEvent, hit: Option<&(Rect, Hit)>) -> bool {
        if self.popup.is_some() || self.tab != Tab::Agent {
            self.held = false;
            return false;
        }
        // 在窗格裡按住之後，就算拖到外面才放開，也要讓程式知道
        if !self.held && !matches!(hit, Some((_, Hit::Pane))) {
            return false;
        }
        let Some(v) = &self.view else { return false };
        let area = self.pane;
        let m = MouseEvent {
            column: m.column.clamp(area.left(), area.right().max(1) - 1),
            row: m.row.clamp(area.top(), area.bottom().max(1) - 1),
            ..*m
        };
        if let Some(b) = v.mouse(&m, area) {
            match m.kind {
                MouseEventKind::Down(_) => self.held = true,
                MouseEventKind::Up(_) => self.held = false,
                _ => {}
            }
            self.type_in(b);
            return true;
        }
        self.held = false;
        let up = match m.kind {
            MouseEventKind::ScrollUp => true,
            MouseEventKind::ScrollDown => false,
            _ => return false,
        };
        match v.wheel_keys(up) {
            Some(b) => self.type_in(b),
            None => {
                self.mark = None;
                self.scroll_pane(if up { 3 } else { -3 });
            }
        }
        true
    }

    fn wheel(&mut self, down: bool, hit: Option<(Rect, Hit)>) {
        self.mark = None;
        let by = if down { 1 } else { -1 };
        if let Some(p) = &mut self.popup {
            // 視窗裡的清單
            let list = match (&p, hit.map(|h| h.1)) {
                (Popup::Palette(_), _) => Some(List::Palette),
                (Popup::Review(_), Some(Hit::File(_) | Hit::Scroll(List::Files, _))) => Some(List::Files),
                _ => None,
            };
            match list {
                Some(l) => self.lists.entry(l).or_default().by(by * 2),
                None => p.wheel(down),
            }
            return;
        }
        let list = match (self.tab, hit.map(|h| h.1)) {
            (_, Some(Hit::Scroll(l, _))) => Some(l),
            (Tab::Home, Some(Hit::Tile(_) | Hit::Press(..) | Hit::Choose(..) | Hit::Review(_) | Hit::Again(..))) => {
                Some(List::Tiles)
            }
            (_, Some(Hit::Session(_) | Hit::CloseSession(_))) => Some(List::Sessions),
            (Tab::Talk, Some(Hit::Channel(_))) => Some(List::Channels),
            (Tab::Board, Some(Hit::Column(c) | Hit::Card(c, _))) => Some(List::Board(c)),
            (Tab::Approve, Some(Hit::Approval(_))) => Some(List::Offers),
            (Tab::People, _) => Some(List::Team),
            _ => None,
        };
        match (list, self.tab) {
            (Some(l), _) => self.lists.entry(l).or_default().by(by),
            (None, Tab::Talk) => self.scroll_talk(-by * 3),
            (None, Tab::Approve) => self.pick_back = self.pick_back.saturating_add_signed(by * 3),
            _ => {}
        }
    }

    /// 點了文字裡的連結。
    fn tap(&mut self, hit: Option<Hit>) {
        match hit {
            Some(Hit::Go(g)) => self.go(g),
            Some(Hit::Mention(n)) => {
                let gap = if self.input.word().is_empty() { "" } else { " " };
                self.input.insert(&format!("{gap}@{n} "));
            }
            Some(h @ Hit::Tell(_)) => self.review_action(h),
            _ => {}
        }
    }

    fn click(&mut self, at: Position, hit: Option<(Rect, Hit)>) {
        self.prefix = false;
        self.mark = None;
        let before = self.tapped.replace((Instant::now(), at));
        let twice = before.is_some_and(|(t, p)| p == at && t.elapsed() < Duration::from_millis(400));
        // 連點兩下時，第二下不能按到剛跳出來的視窗
        if self.popup.is_some() && self.opened.elapsed() < Duration::from_millis(250) {
            return;
        }
        // 文字裡的連結也可能是選字的起點，放開時才知道
        if let Some((_, link @ (Hit::Go(_) | Hit::Mention(_) | Hit::Tell(Some(_))))) = &hit {
            let text = self.hits[self.under..].iter().rev().find(|(r, h)| *h == Hit::Text && r.contains(at));
            if let Some((area, _)) = text {
                let new = Mark { tap: Some(link.clone()), ..Mark::new(*area, at) };
                self.mark = Some(if twice { Mark::word(*area, at) } else { new });
                return;
            }
        }
        if let Some((area, Hit::Text | Hit::Pane)) = hit {
            self.mark = Some(if twice { Mark::word(area, at) } else { Mark::new(area, at) });
            return;
        }
        if self.popup.is_some() {
            return self.popup_click(at, hit);
        }
        if let Some((area, hit)) = hit {
            self.act(hit, area, at);
        }
    }

    /// 做這件事。點按鈕、按快捷鍵和指令面板都會到這裡。
    pub(super) fn act(&mut self, hit: Hit, area: Rect, at: Position) {
        match hit {
            Hit::Tab(t) => self.tab = t,
            Hit::Palette => self.show_palette(),
            Hit::Dispatch => self.dispatch(None, Mode::Edit, ""),
            Hit::Web => self.out.send(&ToLocal::WebLink),
            Hit::Help => self.show(Popup::Help(0)),
            Hit::Look => self.show(Popup::Look { at: 0, first: false }),
            Hit::Speak(l) => self.speak(l),
            Hit::Wear(t) => self.wear(t),
            Hit::Leave => self.show(Popup::confirm(
                tr("要離開嗎？你的 agent 會繼續工作，再執行一次 colla 就能回來。"),
                tr("離開"),
                Act::Leave,
            )),
            Hit::Tile(id) => (self.cur, self.tab) = (Some(id), Tab::Agent),
            Hit::Launch(id) => self.launch(id),
            // 問題剛出現就按下去，多半是原本要按別的地方
            Hit::Press(id, _) | Hit::Choose(id, _) if self.posed.get(&id).is_some_and(|t| t.elapsed() < GLANCE) => {}
            Hit::Press(id, key) => self.out.send(&ToLocal::Press { id, key }),
            Hit::Choose(id, choice) => self.out.send(&ToLocal::Choose { id, choice }),
            Hit::Again(id, resume) => {
                self.cur = Some(id);
                self.out.send(&ToLocal::Again { id, resume });
            }
            Hit::HandOver(id) => self.hand_over(id),
            Hit::Review(of) => self.review(of),
            Hit::Wide => (self.wide, self.tab) = (!self.wide, Tab::Agent),
            Hit::Rename => {
                if let Some(t) = self.cur.and_then(|id| self.session(id)) {
                    self.show(Popup::rename(t.id, &t.name));
                }
            }
            Hit::Go(g) => self.go(g),
            Hit::Scroll(l, by) => self.lists.entry(l).or_default().by(by),
            Hit::More => self.pick_back += usize::from(self.pane.height / 2).max(4),

            Hit::Session(id) => (self.cur, self.tab) = (Some(id), Tab::Agent),
            Hit::CloseSession(id) => {
                self.cur = Some(id);
                self.ask_close();
            }
            Hit::NewSession => self.open_start(),
            Hit::Mine => {
                self.mine.react(Poke::Pat);
                self.chatter(sys::random::<1>()[0]);
            }
            Hit::Live => self.live(),
            Hit::Key(code, mods) => {
                if let Some(v) = &self.view {
                    let b = v.key(&KeyEvent::new(code, mods));
                    self.type_in(b);
                }
            }
            Hit::Paste => self.paste_last(),

            Hit::Channel(c) => (self.chan, self.tab) = (c, Tab::Talk),
            Hit::NewChannel => self.show(Popup::channel()),
            Hit::Typing => self.input.click((at.x - area.x).into(), (at.y - area.y).into()),
            Hit::Say => self.send(),
            Hit::Newest => {
                if let Some(log) = self.logs.get_mut(&self.chan) {
                    log.back = 0;
                }
            }

            Hit::Column(c) => self.col = c,
            Hit::Card(c, id) => {
                let row = self.columns()[c].iter().position(|j| j.id == id);
                (self.col, self.row[c]) = (c, row.unwrap_or(self.row[c]));
                self.open_job(id);
            }

            Hit::Approval(i) => self.read(i),
            Hit::Approve => self.approve(),
            Hit::Decline => self.decline(),

            Hit::Person(i) => self.who = i,
            Hit::Animal(i) => {
                self.who = i;
                self.poke(Poke::Pat);
            }
            Hit::Poke(p) => self.poke(p),
            Hit::Ask => self.dispatch_to_selected(Mode::Ask),
            Hit::Give => self.dispatch_to_selected(Mode::Edit),
            Hit::Pet => self.show(Popup::pet(self.s.pet.as_ref())),
            Hit::Donate => self.show(Popup::donate(&self.s.donate)),
            Hit::Project => self.show(Popup::project(&self.s, &self.home, None)),
            Hit::Skills => self.show(Popup::skills(&self.s)),
            Hit::Gauge(id) => self.gauge(&id),
            Hit::Gauges => self.show_gauges(),
            _ => {}
        }
    }

    /// 右鍵和中鍵：貼上剛才在這裡複製的文字。
    fn paste_at(&mut self, at: Position, hit: Option<(Rect, Hit)>) {
        self.mark = None;
        let fits = match (&self.popup, hit.as_ref().map(|h| &h.1)) {
            (Some(Popup::Form(f, _)), Some(Hit::Form(Spot::Field(i), _))) => f.takes_text(*i),
            (_, Some(Hit::Pane | Hit::Typing | Hit::PetName)) => true,
            _ => false,
        };
        if fits {
            if !matches!(hit, Some((_, Hit::Pane))) {
                // 和左鍵一樣，先把游標移過去
                self.click(at, hit);
            }
            self.paste_last();
        }
    }

    fn paste_last(&mut self) {
        if self.last.is_empty() {
            return self.toast(tr("還沒在 colla 裡複製過東西。要貼上別處複製的，按住 Shift 再按右鍵"));
        }
        let lines = self.last.lines().count();
        let agent = self.popup.is_none() && self.tab == Tab::Agent;
        // 不認得「貼上」的程式，會把內容當成一個一個按鍵
        if agent && lines > 1 && self.view.as_ref().is_some_and(|v| !v.brackets()) {
            let ask = trf!("要貼上 {} 行嗎？裡面的程式會把每次換行都當成按下 Enter。", lines);
            return self.show(Popup::confirm(ask, tr("貼上"), Act::Paste));
        }
        self.paste(&self.last.clone());
    }

    /// 打開通知說的那件事。
    pub(super) fn go(&mut self, g: Go) {
        match g {
            Go::Approval(job) => {
                if let Some(i) = self.s.approvals.iter().position(|o| o.job == job) {
                    self.read(i);
                }
                self.tab = Tab::Approve;
            }
            Go::Session(id) => (self.cur, self.tab) = (Some(id), Tab::Agent),
            Go::Review(of) => self.review(of),
            Go::HandOver(id) => self.hand_over(id),
            Go::Job(id) => self.open_job(id),
            Go::Channel(c) => (self.chan, self.tab) = (c, Tab::Talk),
            Go::Look => self.act(Hit::Look, Rect::default(), Position::default()),
            Go::Note(text) => self.show(Popup::Note(text)),
        }
        (self.toast, self.lead) = (None, None);
    }

    // ------------------------------------------------------------ 畫完之後加上的效果

    /// 滑鼠停著的地方，以及選取的文字。
    pub(super) fn finish(&mut self, buf: &mut Buffer) {
        if let Some(m) = self.mark.as_mut().filter(|m| m.word && !m.copied) {
            match word(buf, m.area, m.from) {
                Some((a, b)) => (m.from.x, m.to.x) = (a, b),
                None => self.mark = None,
            }
        }
        if let Some(m) = &self.mark {
            if m.from != m.to || m.word {
                self.paint_mark(buf);
            }
            return;
        }
        let Some((r, glow)) = self.at.and_then(|at| self.hit(at)).and_then(|(r, h)| Some((r, h.glow()?))) else {
            return;
        };
        for y in r.top()..r.bottom() {
            for x in r.left()..r.right() {
                let Some(c) = buf.cell_mut((x, y)) else { continue };
                // 底線只畫在字下面，空白的地方不畫
                if glow == Modifier::REVERSED || c.symbol() != " " {
                    c.set_style(Style::new().add_modifier(glow));
                }
            }
        }
    }

    fn paint_mark(&mut self, buf: &mut Buffer) {
        let Some(m) = &mut self.mark else { return };
        let fresh = m.done.is_some() && !std::mem::replace(&mut m.copied, m.done.is_some());
        let rows: Vec<_> = m.rows().collect();
        if fresh {
            let (a, b) = m.ends();
            let area = m.area;
            let rel = |p: Position| Position::new(p.x - area.x, p.y - area.y);
            let text = match &self.view {
                Some(v) if self.popup.is_none() && self.tab == Tab::Agent => v.text(rel(a), rel(b)),
                _ => self.read_back(buf, &rows, area.x),
            };
            let n = text.chars().filter(|c| !c.is_whitespace()).count();
            if n > 0 {
                self.copied(text, &trf!("已複製 {} 個字", n));
            }
        }
        for (y, xs) in rows {
            for x in xs {
                if let Some(c) = buf.cell_mut((x, y)) {
                    c.modifier.toggle(Modifier::REVERSED);
                }
            }
        }
    }

    /// 從畫面讀回文字。自己折行的地方接回同一行。
    fn read_back(&self, buf: &Buffer, rows: &[(u16, std::ops::RangeInclusive<u16>)], left: u16) -> String {
        let mut out = String::new();
        let mut gap = false;
        for (i, (y, xs)) in rows.iter().enumerate() {
            let (mut line, mut x) = (String::new(), *xs.start());
            while x <= *xs.end() {
                let s = buf.cell((x, *y)).map_or(" ", |c| c.symbol());
                line.push_str(s);
                x += width(s).max(1) as u16;
            }
            // agent 回答左邊的直線不是內容
            let line = if *xs.start() == left { line.strip_prefix("│ ").unwrap_or(&line) } else { &line };
            if i > 0 {
                if !self.joined.contains(y) {
                    out.push('\n');
                } else if gap
                    && line.starts_with(|c: char| c.is_ascii_graphic())
                    && out.ends_with(|c: char| c.is_ascii_graphic())
                {
                    // 英文在空白處折行，空白要補回來
                    out.push(' ');
                }
            }
            gap = line.ends_with(' ');
            out.push_str(line.trim_end());
        }
        out
    }

    /// 送進剪貼簿。終端機不支援時不會回報，所以第一次要說明另一種做法。
    pub(super) fn copied(&mut self, text: String, line: &str) {
        let hint = tr("。貼不出來的話，按住 Shift 再拖曳");
        let first = !std::mem::replace(&mut self.copy_told, true);
        self.toast(if first { format!("{line}{hint}") } else { line.into() });
        self.keep(text);
    }

    /// 等畫面畫完就寫進剪貼簿，並留一份給右鍵貼上。
    pub(super) fn keep(&mut self, text: String) {
        self.last.clone_from(&text);
        self.clip = Some(text);
    }

    /// 選取的顏色留一下，讓人看到複製了哪裡。
    pub(super) fn fade_mark(&mut self) {
        if self.mark.as_ref().and_then(|m| m.done).is_some_and(|t| t.elapsed() > Duration::from_millis(1500)) {
            self.mark = None;
        }
    }
}

/// 這個位置的字詞，從第幾欄到第幾欄。英數和路徑算一種，中文算另一種。
fn word(buf: &Buffer, area: Rect, at: Position) -> Option<(u16, u16)> {
    let kind = |s: &str| {
        let c = s.chars().next()?;
        let path = c.is_ascii_alphanumeric() || "_-./~:@%+=#?&".contains(c);
        if path {
            Some(true)
        } else {
            c.is_alphanumeric().then_some(false)
        }
    };
    let (mut cells, mut x) = (Vec::new(), area.left());
    while x < area.right() {
        let s = buf.cell((x, at.y))?.symbol();
        let w = width(s).max(1) as u16;
        cells.push((x, x + w - 1, kind(s)));
        x += w;
    }
    let i = cells.iter().position(|c| c.1 >= at.x)?;
    let same = |c: &&(u16, u16, Option<bool>)| c.2.is_some() && c.2 == cells[i].2;
    let from = i - cells[..i].iter().rev().take_while(same).count();
    let mut n = cells[i..].iter().take_while(same).count();
    // 句尾的標點不算在內
    while n > 1 && matches!(buf[(cells[i + n - 1].0, at.y)].symbol(), "." | ":" | "?") {
        n -= 1;
    }
    (n > 0).then(|| (cells[from].0, cells[i + n - 1].1))
}

/// 文字裡的 #編號：從第幾欄開始、多寬、幾號。
pub fn numbers(s: &str) -> Vec<(u16, u16, i64)> {
    let mut out = Vec::new();
    for (i, _) in s.match_indices('#') {
        let digits: String = s[i + 1..].chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse() {
            out.push((width(&s[..i]) as u16, digits.len() as u16 + 1, n));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_goes_through_multiplexers() {
        assert_eq!(osc52("hi", false, false), "\x1b]52;c;aGk=\x07");
        assert_eq!(osc52("hi", true, false), "\x1bPtmux;\x1b\x1b]52;c;aGk=\x07\x1b\\\x1b]52;c;aGk=\x07");
        // 每一段都夠短，接起來還是原本的內容
        let long = "韌體".repeat(200);
        let s = osc52(&long, false, true);
        let parts: Vec<&str> = s.split("\x1b\\").filter(|p| !p.is_empty()).collect();
        assert!(parts.len() > 3 && parts.iter().all(|p| p.starts_with("\x1bP") && p.len() <= 252));
        let whole: String = parts.iter().map(|p| &p[2..]).collect();
        assert_eq!(whole, osc52(&long, false, false));
    }
}
