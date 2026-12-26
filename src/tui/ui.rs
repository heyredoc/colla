//! 畫面。選取用反白、狀態用終端機本身的顏色，深淺色主題都看得清楚。
//!
//! 可以點的東西一律畫成 [按鈕] 或綠色的字，並在 `hits` 登記位置。

use std::collections::VecDeque;
use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::Frame;

use super::dialog::{JobView, Picker, Popup, PER_ROW};
use super::mouse::{numbers, Go, Hit, List};
use super::pane::View;
use super::text::{cut, pad, width, wrap};
use super::theme::{Theme, LINE};
use super::zoo::{Actor, Canvas, TALL, WIDE};
use super::{tint, App, Tab};
use crate::lang::{self, tr, trf, Lang};
use crate::proto::*;
use crate::sprite::{atlas, SCARVES};
use crate::sys;

const SIDE: u16 = 26;

pub(super) fn plain() -> Style {
    Style::new()
}
pub(super) fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}
pub(super) fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}
pub(super) fn chosen() -> Style {
    Style::new().add_modifier(Modifier::REVERSED)
}
fn rule() -> Style {
    Style::new().fg(LINE)
}
/// 按鈕的顏色
pub(super) fn go() -> Style {
    bold().fg(Color::Green)
}
pub(super) fn stop() -> Style {
    bold().fg(Color::Red)
}

/// 一行文字，以及它是不是上一行折下來的。
pub(super) struct Line {
    pub cells: Vec<(String, Style)>,
    pub more: bool,
    /// 點第一段會提到的人
    pub who: Option<String>,
}

/// 依寬度折行。
pub(super) fn flow(s: &str, wide: usize, style: Style) -> impl Iterator<Item = Line> {
    let one = move |(i, l)| Line { cells: vec![(l, style)], more: i > 0, who: None };
    wrap(s, wide).into_iter().enumerate().map(one)
}

/// 寫一行字，超出寬度就截斷。回傳結束的 x。
pub(super) fn put(buf: &mut Buffer, x: u16, y: u16, s: &str, max: u16, style: Style) -> u16 {
    if !buf.area.contains(Position::new(x, y)) || max == 0 {
        return x;
    }
    let max = max.min(buf.area.right() - x);
    buf.set_string(x, y, cut(s, max as usize), style);
    x + width(&cut(s, max as usize)) as u16
}

pub(super) fn hline(buf: &mut Buffer, x: u16, y: u16, w: u16) {
    for x in x..x + w {
        if let Some(c) = buf.cell_mut((x, y)) {
            c.set_symbol("─").set_style(rule());
        }
    }
}

pub(super) fn vline(buf: &mut Buffer, x: u16, y: u16, h: u16) {
    for y in y..y + h {
        if let Some(c) = buf.cell_mut((x, y)) {
            c.set_symbol("│").set_style(rule());
        }
    }
}

/// 清空一塊區域。左邊若有半個寬字，也一併清掉。
fn clear(buf: &mut Buffer, r: Rect) {
    for y in r.top()..r.bottom() {
        if let Some(c) = r.x.checked_sub(1).and_then(|x| buf.cell_mut((x, y))) {
            if width(c.symbol()) > 1 {
                c.set_symbol(" ");
            }
        }
        for x in r.left()..r.right() {
            if let Some(c) = buf.cell_mut((x, y)) {
                c.reset();
            }
        }
    }
}

fn money(cents: i64) -> String {
    format!("${}.{:02}", cents / 100, cents % 100)
}

fn hours(d: &Donate) -> String {
    if d.from == d.to {
        tr("全天").into()
    } else {
        trf!("{}–{} 點", d.from, d.to)
    }
}

/// 名單上顯示的狀態。
pub fn mood_text(m: &Member) -> (&'static str, Style) {
    match m.mood {
        _ if !m.online => (tr("不在"), dim()),
        Mood::Sleep => (tr("暫離"), dim()),
        Mood::Idle => (tr("有空"), plain()),
        Mood::Work => (tr("在忙"), plain().fg(Color::Blue)),
        Mood::Wait => (tr("等他"), plain().fg(Color::Yellow)),
    }
}

impl App {
    /// 舞台的寬度。動物只在這個範圍內走動。
    pub(super) fn stage_width(&self) -> u16 {
        self.pane.width
    }

    /// 畫一個按鈕，回傳下一個按鈕的位置。放不下就不畫。
    pub(super) fn button(&mut self, buf: &mut Buffer, x: u16, y: u16, text: &str, style: Style, hit: Hit) -> u16 {
        let w = width(text) as u16 + 2;
        if x + w > buf.area.right() || y >= buf.area.bottom() {
            return x;
        }
        put(buf, x, y, &format!("[{text}]"), w, style);
        self.hits.push((Rect::new(x, y, w, 1), hit));
        x + w + 1
    }

    /// 一列按鈕。夠寬才寫快捷鍵，放不下的不畫。回傳最後一個按鈕後面的位置。
    pub(super) fn row(&mut self, buf: &mut Buffer, r: Rect, list: &[(char, &str, Style, Hit)]) -> u16 {
        let need: usize = list.iter().map(|b| width(b.1) + 3 + if b.0 == '\0' { 0 } else { 2 }).sum();
        let keys = need <= usize::from(r.width) + 1;
        let mut x = r.x;
        for (k, text, style, hit) in list {
            let text = if keys && *k != '\0' { format!("{k} {text}") } else { (*text).into() };
            if x + width(&text) as u16 + 2 <= r.right() {
                x = self.button(buf, x, r.y, &text, *style, hit.clone());
            }
        }
        x
    }

    /// 直的清單。放不下時，上下各用一列寫還有幾個，可以點。回傳從第幾列開始、顯示哪幾個。
    pub(super) fn list(
        &mut self,
        buf: &mut Buffer,
        r: Rect,
        which: List,
        n: usize,
        at: usize,
        tall: u16,
    ) -> (u16, Range<usize>) {
        let scroll = self.lists.entry(which).or_default();
        if n * usize::from(tall) <= r.height.into() {
            return (r.y, scroll.view(n, n, at));
        }
        let fit = usize::from(r.height.saturating_sub(2) / tall).max(1);
        let show = scroll.view(n, fit, at);
        let end = r.y + 1 + (show.len() as u16) * tall;
        self.more(buf, Rect { height: 1, ..r }, which, "▲", show.start, -(fit as isize));
        self.more(buf, Rect { y: end, height: 1, ..r }, which, "▼", n - show.end, fit as isize);
        (r.y + 1, show)
    }

    /// 清單沒畫出來的部分還有幾個，點下去就捲過去。
    pub(super) fn more(&mut self, buf: &mut Buffer, r: Rect, which: List, mark: &str, n: usize, by: isize) {
        if n > 0 && r.y < buf.area.bottom() {
            let to = put(
                buf,
                r.x + 1,
                r.y,
                &trf!("{} 還有 {} 個", mark, n),
                r.width.saturating_sub(1),
                plain().fg(Color::Green),
            );
            self.hits.push((Rect::new(r.x + 1, r.y, to - r.x - 1, 1), Hit::Scroll(which, by)));
        }
    }

    /// 視窗窄、沒有左側清單時，改成一列標籤。放不下的用 < > 換過去。
    pub(super) fn strip(&mut self, buf: &mut Buffer, r: Rect, items: &[(String, Style, Hit)], now: usize) {
        let wide = |i: usize| width(&items[i].0) as u16 + 1;
        let room = r.width.saturating_sub(4);
        let mut from = 0;
        while from < now && (from..=now).map(wide).sum::<u16>() > room {
            from += 1;
        }
        if from > 0 {
            put(buf, r.x, r.y, "<", 1, go());
            self.hits.push((Rect::new(r.x, r.y, 2, 1), items[from - 1].2.clone()));
        }
        let mut x = r.x + 2;
        for (i, (text, style, hit)) in items.iter().enumerate().skip(from) {
            if x + wide(i) > r.right() - 2 && i > now {
                put(buf, r.right() - 1, r.y, ">", 1, go());
                self.hits.push((Rect::new(r.right() - 2, r.y, 2, 1), hit.clone()));
                break;
            }
            let to = put(buf, x, r.y, text, (r.right() - 2).saturating_sub(x), *style);
            self.hits.push((Rect::new(x, r.y, to - x, 1), hit.clone()));
            x = to + 1;
        }
    }

    /// 畫一段可以選取的文字，從第 `back` 行開始。文字裡的 #編號 可以點。
    pub(super) fn text(&mut self, buf: &mut Buffer, r: Rect, lines: &[Line], back: usize, this: i64) {
        self.hits.push((r, Hit::Text));
        for (i, l) in lines.iter().skip(back).take(r.height as usize).enumerate() {
            let y = r.y + i as u16;
            if l.more {
                self.joined.insert(y);
            }
            let mut x = r.x;
            for (k, (s, style)) in l.cells.iter().enumerate() {
                let to = put(buf, x, y, s, r.right() - x, *style);
                if let Some(who) = l.who.as_ref().filter(|_| k == 0) {
                    self.hits.push((Rect::new(x, y, to - x, 1), Hit::Mention(who.clone())));
                }
                for (dx, w, id) in numbers(s) {
                    let at = Rect::new(x + dx, y, w, 1);
                    if id != this && at.right() <= to && self.job(id).is_some() {
                        buf.set_style(at, plain().fg(Color::Green).add_modifier(Modifier::UNDERLINED));
                        self.hits.push((at, Hit::Go(Go::Job(id))));
                    }
                }
                x = to;
            }
        }
    }

    pub(super) fn draw(&mut self, f: &mut Frame) {
        self.hits.clear();
        self.joined.clear();
        self.spare.clear();
        self.under = 0;
        self.area = f.area();
        let cursor = self.compose(f.buffer_mut(), self.area);
        self.theme.paint(f.buffer_mut(), self.full, &self.spare, self.native.as_ref());
        if let Some(p) = cursor {
            f.set_cursor_position(p);
        }
    }

    fn compose(&mut self, buf: &mut Buffer, all: Rect) -> Option<Position> {
        if all.width < 50 || all.height < 16 {
            put(buf, 0, 0, tr("視窗太小了，至少要 50×16"), all.width, plain());
            return None;
        }
        self.top(buf, Rect { height: 1, ..all });
        hline(buf, 0, 1, all.width);
        let mut body = Rect { y: 2, height: all.height - 3, ..all };
        // 視窗窄的時候，把寬度留給主要內容
        if all.width >= 80 && !(self.wide && self.tab == Tab::Agent) {
            let side = Rect { width: SIDE - 1, ..body };
            vline(buf, SIDE - 1, body.y, body.height);
            if let Some(c) = buf.cell_mut((SIDE - 1, 1)) {
                c.set_symbol("┬");
            }
            self.side(buf, side);
            body = Rect { x: SIDE, width: all.width - SIDE, ..body };
        }
        self.pane = body;
        let mut cursor = match self.tab {
            Tab::Home => self.home(buf, body),
            Tab::Join => self.join(buf, body),
            Tab::Agent => self.agent(buf, body),
            Tab::Talk => self.talk(buf, body),
            Tab::Board => self.board(buf, body),
            Tab::Approve => self.approvals(buf, body),
            Tab::People => self.people(buf, body),
        };
        self.foot(buf, Rect { y: all.bottom() - 1, height: 1, ..all });
        if self.popup.is_some() {
            self.under = self.hits.len();
            cursor = self.draw_popup(buf, all);
        }
        self.finish(buf);
        cursor
    }

    fn top(&mut self, buf: &mut Buffer, r: Rect) {
        // 很窄的時候省略名稱和數字，每一個頁籤都要看得到
        let slim = r.width < 72;
        let who = if self.s.team && !self.s.hub.dept.is_empty() { self.s.hub.dept.clone() } else { "colla".into() };
        let name = if slim { "≡".into() } else { format!("≡ {}", cut(&who, 14)) };
        let mut x = put(buf, u16::from(!slim), r.y, &name, 17, go()) + 1;
        self.hits.push((Rect::new(0, r.y, x, 1), Hit::Palette));
        x += u16::from(!slim);
        for (i, t) in self.tabs().iter().copied().enumerate() {
            let (badge, loud) = match t {
                Tab::Home => {
                    let n = self.s.sessions.iter().filter(|t| t.pane == Pane::NeedsYou).count();
                    (n, true)
                }
                Tab::Talk => {
                    let n: usize = self.logs.values().map(|l| l.unread).sum();
                    (n, self.logs.values().any(|l| l.called))
                }
                Tab::Approve => (self.s.approvals.len(), true),
                _ => (0, false),
            };
            let from = x;
            let on = self.tab == t;
            let style = if on { chosen().add_modifier(Modifier::BOLD) } else { plain() };
            let name = if slim { format!(" {} ", t.text()) } else { format!(" {} {} ", i + 1, t.text()) };
            x = put(buf, x, r.y, &name, 12, style);
            if badge > 0 {
                let s = if loud { bold().fg(Color::Yellow) } else { bold() };
                x = put(buf, x, r.y, &badge.to_string(), 4, s) + 1;
            }
            self.hits.push((Rect::new(from, r.y, x - from, 1), Hit::Tab(t)));
            x += u16::from(!slim);
        }
        let mut right = sys::clock(sys::now());
        if self.s.demo {
            right = trf!("示範，同事都是虛構的  {}", right);
        }
        let red = plain().fg(Color::Red);
        let lost = self.s.team && !self.s.linked;
        let (right, style) = if lost { (trf!("hub 斷線  {}", right), red) } else { (right, dim()) };
        let w = width(&right) as u16 + 1;
        if x + w < r.width {
            put(buf, r.width - w, r.y, &right, w, style);
        }
    }

    // ------------------------------------------------------------ 左側

    fn side(&mut self, buf: &mut Buffer, r: Rect) {
        let mut y = r.y;
        put(buf, 1, y, tr("我的 agent"), r.width - 1, dim());
        y += 1;
        let pets = r.height >= 22;
        let floor = if pets { r.bottom() - TALL } else { r.bottom() };
        let mouse = self.at.filter(|p| self.popup.is_none() && p.x < r.width);
        let over = |y: u16| mouse.is_some_and(|p| p.y == y);
        let sessions = self.s.sessions.clone();
        let at = sessions.iter().position(|t| Some(t.id) == self.cur).unwrap_or(0);
        // 下面留給 [開新的] 和幫同事跑的工作
        let below = 2 + if self.s.running.is_empty() { 0 } else { 4 };
        let room = Rect { y, height: floor.saturating_sub(y + below).max(3), ..r };
        // 夠高時，每個 agent 多一行寫它在哪裡改、改了多少
        let tall = if sessions.len() * 2 <= usize::from(room.height) { 2 } else { 1 };
        let (from, show) = self.list(buf, room, List::Sessions, sessions.len(), at, tall);
        let all = show.len() == sessions.len();
        y = from;
        for t in &sessions[show] {
            let on = self.cur == Some(t.id) && self.tab == Tab::Agent;
            let (mark, style) = pane_mark(t.pane);
            let base = if on { chosen() } else { plain() };
            put(buf, 0, y, &" ".repeat(r.width as usize), r.width, base);
            put(buf, 1, y, mark, 2, if on { base } else { style });
            // 在跑或閒著的，看記號就知道。文字留給需要注意的
            let state = if matches!(t.pane, Pane::Working | Pane::Idle) { "" } else { t.pane.text() };
            // 正在看的，或滑鼠停著的那一個，才顯示關閉鈕
            let close = u16::from(on || over(y)) * 2;
            let sx = r.width - width(state) as u16 - 1 - close;
            put(buf, 3, y, &t.name, sx - 4, base);
            put(buf, sx, y, state, 10, if on { base } else { style });
            self.hits.push((Rect::new(0, y, r.width, 1), Hit::Session(t.id)));
            if close > 0 {
                put(buf, r.width - 2, y, "×", 1, base.add_modifier(Modifier::BOLD));
                self.hits.push((Rect::new(r.width - 3, y, 3, 1), Hit::CloseSession(t.id)));
            }
            if tall == 2 {
                let place = t.tree.as_ref().map_or_else(|| self.near(&t.dir), |x| x.branch.clone());
                let n = if t.changed > 0 { trf!("{} 檔", t.changed) } else { String::new() };
                let nx = r.width - 1 - width(&n) as u16;
                self.hits.push((Rect::new(0, y + 1, r.width, 1), Hit::Session(t.id)));
                put(buf, 3, y + 1, &place, nx - 4, dim());
                put(buf, nx, y + 1, &n, 8, plain().fg(Color::Green));
                if t.changed > 0 {
                    self.hits.push((Rect::new(nx, y + 1, width(&n) as u16, 1), Hit::Review(Work::Session(t.id))));
                }
            }
            y += tall;
        }
        y += u16::from(!all);
        let to = put(buf, 1, y, tr("+ 開工"), r.width - 1, plain().fg(Color::Green));
        self.hits.push((Rect::new(1, y, to - 1, 1), Hit::NewSession));
        y += 2;
        if !self.s.running.is_empty() && y + 1 < floor {
            put(buf, 1, y, tr("幫同事跑"), r.width - 1, dim());
            y += 1;
            for j in &self.s.running {
                if y + 1 >= floor {
                    break;
                }
                let took = sys::span(sys::now() - j.since);
                let to =
                    put(buf, 1, y, &format!("#{} {}  {took}", j.job, j.from), r.width - 1, plain().fg(Color::Blue));
                put(buf, 3, y + 1, &j.last, r.width - 3, dim());
                self.hits.push((Rect::new(1, y, to - 1, 1), Hit::Go(Go::Job(j.job))));
                y += 2;
            }
        }
        if !pets {
            return;
        }
        let Some(pet) = self.s.pet.clone() else { return };
        // 到「大家」那一頁時，牠去和其他動物玩了，這裡改放自己的設定
        if self.tab == Tab::People {
            return self.mine_card(buf, Rect { y: floor + 2, height: TALL - 2, ..r }, &pet);
        }
        let area = Rect::new(0, floor, r.width, TALL);
        let mut c = Canvas::new(area.width, area.height);
        self.mine.draw(&mut c, &pet, self.mood(), self.beat);
        c.blit(buf, area, self.full);
        self.hits.push((area, Hit::Mine));
        if let Some(s) = self.mine.speech() {
            let high = atlas().pet(&pet.species).frame("stand", false).len() as u16;
            let top = r.bottom() - high.div_ceil(2) - 1;
            let at = bubble(buf, Rect::new(1, r.y, r.width - 2, top - r.y), self.mine.x as u16 + 8, s, 3);
            if let (Some(at), Some(g)) = (at, &self.lead) {
                self.hits.push((at, Hit::Go(g.clone())));
            }
        }
    }

    fn mine_card(&mut self, buf: &mut Buffer, r: Rect, pet: &Pet) {
        let species = lang::say(&atlas().pet(&pet.species).name);
        let name = if pet.name.is_empty() { species.clone() } else { trf!("{}（{}）", pet.name, species) };
        let d = &self.s.donate;
        let gift = if d.on { trf!("剩 {} 件，{}", d.left, hours(d)) } else { tr("沒有開放").into() };
        for (dy, title, now, button, hit) in
            [(0, tr("我的動物"), name, tr("換動物"), Hit::Pet), (4, tr("捐出用量"), gift, tr("設定"), Hit::Donate)]
        {
            put(buf, 1, r.y + dy, title, r.width - 1, dim());
            put(buf, 1, r.y + dy + 1, &now, r.width - 2, plain());
            self.button(buf, 1, r.y + dy + 2, button, go(), hit);
        }
    }

    // ------------------------------------------------------------ agent

    fn agent(&mut self, buf: &mut Buffer, mut r: Rect) -> Option<Position> {
        let Some(t) = self.cur.and_then(|id| self.session(id)).cloned() else {
            self.welcome(buf, r);
            return None;
        };
        if r.x == 0 {
            // 沒有左側清單時，最上面一列用來切換
            let items: Vec<_> = self
                .s
                .sessions
                .iter()
                .map(|x| {
                    let style = if x.id == t.id { chosen() } else { pane_mark(x.pane).1 };
                    (format!(" {} {} ", pane_mark(x.pane).0, cut(&x.name, 16)), style, Hit::Session(x.id))
                })
                .collect();
            let now = self.s.sessions.iter().position(|x| x.id == t.id).unwrap_or(0);
            let end = r.right() - 9;
            self.strip(buf, Rect { width: end - r.x, height: 1, ..r }, &items, now);
            let x = self.button(buf, end + 1, r.y, "+", go(), Hit::NewSession);
            self.button(buf, x, r.y, "×", bold(), Hit::CloseSession(t.id));
            r = Rect { y: r.y + 1, height: r.height - 1, ..r };
        }
        let over = t.pane == Pane::Exited;
        if self.cfg.mouse || over {
            r.height -= 1;
            let foot = Rect { y: r.bottom(), height: 1, ..r };
            if over {
                self.over_row(buf, foot, &t);
            } else {
                self.keys(buf, foot, &t);
            }
        }
        self.pane = r;
        self.hits.push((r, Hit::Pane));
        let cursor = self.view.as_ref().and_then(|v| v.draw(buf, r));
        if over && self.view.as_ref().is_none_or(View::blank) {
            let next = if t.agent.resume.is_empty() {
                tr("下面可以重新開始，或把它收掉。")
            } else {
                tr("下面可以接續上次的對話，或把它收掉。")
            };
            middle(buf, r, &[tr("這個 agent 已經結束了。").into(), String::new(), next.into()]);
        }
        match &self.view {
            Some(v) if v.back > 0 => {
                let note = trf!("往回看 {} 行，點這裡回到最下面", v.back);
                self.corner(buf, r, &note, Hit::Live);
                None
            }
            _ => cursor.filter(|_| !over),
        }
    }

    /// 程式結束之後，窗格下面改成可以做的事。
    fn over_row(&mut self, buf: &mut Buffer, r: Rect, t: &Session) {
        let seen = trf!("看改動 {}", t.changed);
        let mut list = Vec::new();
        if !t.agent.resume.is_empty() {
            list.push(('r', tr("接續上次"), go(), Hit::Again(t.id, true)));
        }
        list.push(('s', tr("重新開始"), go(), Hit::Again(t.id, false)));
        if t.changed > 0 {
            list.push(('v', &seen, go(), Hit::Review(Work::Session(t.id))));
        }
        list.push(('x', tr("收掉"), bold(), Hit::CloseSession(t.id)));
        let x = if r.width >= 72 { put(buf, r.x + 1, r.y, tr("已結束"), 8, dim()) + 3 } else { r.x };
        self.row(buf, Rect { x, width: r.right() - x, ..r }, &list);
    }

    /// 窗格下面的按鍵。agent 問問題時，不用鍵盤也能回答。
    fn keys(&mut self, buf: &mut Buffer, r: Rect, t: &Session) {
        let waiting = t.pane == Pane::NeedsYou;
        let one = |name, code| (name, code, KeyModifiers::NONE);
        // 同一組要一起放得下才畫
        let groups = [
            vec![one("Enter", KeyCode::Enter)],
            vec![one("↑", KeyCode::Up), one("↓", KeyCode::Down)],
            vec![one("Esc", KeyCode::Esc)],
            vec![one("y", KeyCode::Char('y')), one("n", KeyCode::Char('n'))],
            vec![("Ctrl+C", KeyCode::Char('c'), KeyModifiers::CONTROL)],
            vec![("Shift+Tab", KeyCode::BackTab, KeyModifiers::SHIFT)],
            vec![one("←", KeyCode::Left), one("→", KeyCode::Right)],
            vec![one("Space", KeyCode::Char(' '))],
        ];
        // 夠寬才寫說明、留位置給 [貼上]。位置都固定，按鈕不會突然移動
        let roomy = r.width >= 72;
        let mut x = r.x;
        if roomy {
            let (asks, idle) = (tr("等你回答"), tr("按鍵"));
            let wide = width(asks).max(width(idle)) as u16;
            let (text, style) = if waiting { (asks, bold().fg(Color::Yellow)) } else { (idle, dim()) };
            put(buf, x + 1, r.y, text, wide, style);
            x += wide + 2;
        }
        // 右邊先留給看改動和貼上
        let mut end = r.right();
        if roomy && !self.last.is_empty() {
            end -= width(tr("貼上")) as u16 + 3;
            self.button(buf, end, r.y, tr("貼上"), go(), Hit::Paste);
        }
        if t.changed > 0 {
            let text = if roomy { trf!("看改動 {}", t.changed) } else { trf!("{} 檔", t.changed) };
            end -= width(&text) as u16 + 3;
            self.button(buf, end, r.y, &text, go(), Hit::Review(Work::Session(t.id)));
        }
        if t.spent && self.s.team {
            end -= width(tr("請同事接手")) as u16 + 3;
            self.button(buf, end, r.y, tr("請同事接手"), bold().fg(Color::Yellow), Hit::HandOver(t.id));
        }
        // 讀得出有哪些答案，就直接寫出來。旁邊留一點給方向鍵
        let answers = super::home::answers(t, end.saturating_sub(x + 24).max(24).min(end.saturating_sub(x)));
        for (text, look, hit) in &answers {
            x = self.button(buf, x, r.y, text, *look, hit.clone());
        }
        for (i, g) in groups.into_iter().enumerate() {
            // 有選項的時候，y 和 n 不一定有用
            if i == 3 && !answers.is_empty() {
                continue;
            }
            if x + g.iter().map(|k| width(k.0) as u16 + 3).sum::<u16>() > end + 1 {
                continue;
            }
            for (name, code, mods) in g {
                let style = if mods == KeyModifiers::CONTROL { stop() } else { go() };
                x = self.button(buf, x, r.y, name, style, Hit::Key(code, mods));
            }
        }
    }

    /// 貼在右下角、可以點的提示。
    fn corner(&mut self, buf: &mut Buffer, r: Rect, note: &str, hit: Hit) {
        let note = cut(&format!(" {note} "), r.width as usize);
        let w = width(&note) as u16;
        let at = Rect::new(r.right() - w, r.bottom() - 1, w, 1);
        clear(buf, at);
        put(buf, at.x, at.y, &note, w, chosen().add_modifier(Modifier::BOLD));
        self.hits.push((at, hit));
    }

    // ------------------------------------------------------------ 頻道

    fn talk(&mut self, buf: &mut Buffer, r: Rect) -> Option<Position> {
        let mut main = r;
        let unread = |a: &Self, c: &str| a.logs.get(c).map_or((0, false), |l| (l.unread, l.called));
        if r.width >= 60 {
            let w = 16;
            let channels = self.s.hub.channels.clone();
            let at = channels.iter().position(|c| *c == self.chan).unwrap_or(0);
            let room = Rect { width: w - 1, height: r.height - 1, ..r };
            let (mut y, show) = self.list(buf, room, List::Channels, channels.len(), at, 1);
            let all = show.len() == channels.len();
            for c in &channels[show] {
                let on = *c == self.chan;
                let (n, called) = unread(self, c);
                let style = match (on, n > 0) {
                    (true, _) => chosen(),
                    (_, true) => bold(),
                    _ => plain(),
                };
                put(buf, r.x, y, &pad(&format!(" #{}", channel_name(c)), w as usize - 1), w - 1, style);
                if n > 0 {
                    let n = n.to_string();
                    let s = if called { bold().fg(Color::Yellow) } else { bold() };
                    put(buf, r.x + w - 2 - n.len() as u16, y, &n, 4, s);
                }
                self.hits.push((Rect::new(r.x, y, w - 1, 1), Hit::Channel(c.clone())));
                y += 1;
            }
            y += u16::from(!all);
            let to = put(buf, r.x + 1, y, tr("+ 新頻道"), w - 2, plain().fg(Color::Green));
            self.hits.push((Rect::new(r.x + 1, y, to - r.x - 1, 1), Hit::NewChannel));
            vline(buf, r.x + w - 1, r.y, r.height);
            main = Rect { x: r.x + w, width: r.width - w, ..r };
        } else {
            let items: Vec<_> = self
                .s
                .hub
                .channels
                .iter()
                .map(|c| {
                    let (n, called) = unread(self, c);
                    let style = match (*c == self.chan, n > 0) {
                        (true, _) => chosen(),
                        (_, true) if called => bold().fg(Color::Yellow),
                        (_, true) => bold(),
                        _ => plain(),
                    };
                    let n = if n > 0 { format!("{n} ") } else { String::new() };
                    (format!(" #{} {n}", cut(channel_name(c), 16)), style, Hit::Channel(c.clone()))
                })
                .collect();
            let now = self.s.hub.channels.iter().position(|c| *c == self.chan).unwrap_or(0);
            self.strip(buf, Rect { width: r.width - 4, height: 1, ..r }, &items, now);
            self.button(buf, r.right() - 3, r.y, "+", go(), Hit::NewChannel);
            main = Rect { y: r.y + 1, height: r.height - 1, ..main };
        }
        // 右邊留給 [送出]
        let inner = main.width.saturating_sub(11);
        let tall = self.input.height(inner.into()).min(5) as u16;
        let list = Rect { x: main.x + 1, width: main.width - 2, height: main.height - tall - 1, ..main };
        self.messages(buf, list);
        hline(buf, main.x, list.bottom(), main.width);
        let (x, y) = (main.x + 3, list.bottom() + 1);
        put(buf, main.x + 1, y, ">", 1, go());
        self.hits.push((Rect::new(x, y, inner, tall), Hit::Typing));
        let (rows, at) = self.input.layout(inner.into(), tall.into());
        if self.input.is_empty() {
            put(buf, x, y, &trf!("對 #{} 說話", channel_name(&self.chan)), inner, dim());
        }
        for (i, s) in rows.iter().enumerate() {
            put(buf, x, y + i as u16, s, inner, plain());
        }
        self.button(buf, main.right() - 7, y + tall - 1, tr("送出"), go(), Hit::Say);
        Some(Position::new(x + at.0, y + at.1))
    }

    fn messages(&mut self, buf: &mut Buffer, r: Rect) {
        let h = r.height as usize;
        let wide = r.width as usize;
        let colors: std::collections::HashMap<&str, Color> =
            self.s.hub.members.iter().map(|m| (m.name.as_str(), tint(&m.pet))).collect();
        let Some(log) = self.logs.get_mut(&self.chan) else { return };
        let me = format!("@{}", self.s.me);
        let mut rows: VecDeque<Line> = VecDeque::new();
        for (i, m) in log.list.iter().enumerate().rev() {
            if rows.len() >= log.back + h {
                break;
            }
            let before = i.checked_sub(1).map(|i| &log.list[i]);
            let mut part: Vec<Line> = Vec::new();
            if before.is_none_or(|b| sys::date(b.at) != sys::date(m.at)) {
                part.extend(flow(&format!("── {} ──", sys::date(m.at)), wide, dim()));
            }
            // 每一行前面的空白或直線
            let (lead, look, style) = match m.said {
                Said::Note => ("  ", dim(), dim()),
                Said::Agent => ("│ ", rule(), plain()),
                Said::Person => ("", plain(), plain()),
            };
            // 同一個人連續說話時，不重複名字
            let joined = before.is_some_and(|b| b.from == m.from && b.said == m.said && m.at - b.at < 300);
            if m.said == Said::Agent || m.said == Said::Person && !joined {
                let color = bold().fg(colors.get(m.from.as_str()).copied().unwrap_or(Color::Reset));
                let who = if m.said == Said::Agent { trf!("{} 的 agent", m.from) } else { m.from.clone() };
                let cells = vec![(who, color), (format!("  {}", sys::clock(m.at)), dim())];
                part.push(Line { cells, more: false, who: Some(m.from.clone()) });
            }
            let style = if m.text.contains(&me) { bold() } else { style };
            part.extend(flow(&m.text, wide - width(lead), style).map(|mut l| {
                l.cells.insert(0, (lead.into(), look));
                l
            }));
            for l in part.into_iter().rev() {
                rows.push_front(l);
            }
        }
        // 看到最上面時，再往前載入
        if rows.len() < log.back + h && log.more {
            if let Some(first) = log.list.first() {
                log.more = false;
                self.out.send(&ToLocal::History { channel: self.chan.clone(), before: first.id });
            }
        }
        log.back = log.back.min(rows.len().saturating_sub(h));
        let back = log.back;
        let end = rows.len() - back;
        let start = end.saturating_sub(h);
        // 內容不多時貼在下面，靠近輸入框
        let top = (h - (end - start)) as u16;
        let shown: Vec<Line> = rows.into_iter().skip(start).take(end - start).collect();
        self.text(buf, Rect { y: r.y + top, height: r.height - top, ..r }, &shown, 0, 0);
        if back > 0 {
            self.corner(buf, r, &trf!("下面還有 {} 行，點這裡看最新的", back), Hit::Newest);
        }
    }

    // ------------------------------------------------------------ 看板

    fn board(&mut self, buf: &mut Buffer, r: Rect) -> Option<Position> {
        // 太窄時一次只顯示一欄
        let shown = if r.width >= 72 { 4 } else { 1 };
        let w = r.width / shown;
        let mut lists = std::mem::take(&mut self.lists);
        let columns = self.columns();
        let now = sys::now();
        let mut hits = Vec::new();
        for (i, (stage, jobs)) in Stage::ALL.iter().zip(&columns).enumerate() {
            let slot = if shown == 4 { i as u16 } else { 0 };
            let on = i == self.col;
            let area = Rect::new(r.x + slot * w, r.y, if slot + 1 == shown { r.width - slot * w } else { w }, r.height);
            let x = if shown == 4 { area.x + 1 } else { r.x + 1 + (i as u16) * 12 };
            let head = match (on, shown) {
                (true, _) => bold().add_modifier(Modifier::UNDERLINED),
                (false, 4) => bold(),
                _ => go(),
            };
            let to = put(buf, x, r.y, &format!("{} {}", stage.text(), jobs.len()), 11, head);
            if shown == 1 {
                hits.push((Rect::new(x, r.y, to - x, 1), Hit::Column(i)));
                if !on {
                    continue;
                }
            } else {
                hits.push((area, Hit::Column(i)));
            }
            if slot > 0 {
                vline(buf, area.x - 1, r.y, r.height);
            }
            let (x, w) = (area.x + 1, area.width.saturating_sub(3));
            // 標題太長時用兩行；欄位窄的時候，狀態另外放一行
            let name = |j: &Job| format!("#{} {}", j.id, j.title);
            let rows = 1 + u16::from(jobs.iter().any(|j| width(&name(j)) > w as usize));
            let tall = rows + if w >= 28 { 2 } else { 3 };
            let fit = (area.height.saturating_sub(3) / tall).max(1) as usize;
            let show = lists.entry(List::Board(i)).or_default().view(jobs.len(), fit, self.row[i]);
            let from = show.start;
            for (mark, y, n, by) in [
                ("▲", area.y + 1, from, -(fit as isize)),
                ("▼", area.bottom() - 1, jobs.len() - show.end, fit as isize),
            ] {
                if n > 0 {
                    let to = put(buf, x, y, &trf!("{} 還有 {} 件", mark, n), w, plain().fg(Color::Green));
                    hits.push((Rect::new(x, y, to - x, 1), Hit::Scroll(List::Board(i), by)));
                }
            }
            for (k, j) in jobs.iter().enumerate().take(show.end).skip(from) {
                let y = area.y + 2 + (k - from) as u16 * tall;
                let here = on && k == self.row[i];
                let base = if here { chosen() } else { plain() };
                let mut title = wrap(&name(j), w as usize);
                if title.len() > rows as usize {
                    let rest = title.split_off(rows as usize - 1).join("");
                    title.push(cut(&rest, w as usize));
                }
                for (n, l) in title.iter().enumerate() {
                    put(buf, x, y + n as u16, &pad(l, w as usize), w, base.add_modifier(Modifier::BOLD));
                }
                let next = y + title.len() as u16;
                let to = j.by.as_deref().or(j.to.as_deref()).unwrap_or(tr("捐贈池"));
                let time = match j.stage {
                    Stage::Running => sys::span(now - j.started.unwrap_or(now)),
                    Stage::Done => sys::ago(now - j.ended.unwrap_or(now)),
                    _ => String::new(),
                };
                let tail =
                    [j.label.text(), &time].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
                let color = match j.label {
                    Label::Failed | Label::Lost => plain().fg(Color::Red),
                    Label::Review | Label::Held => plain().fg(Color::Yellow),
                    Label::Answered | Label::NoChange => plain().fg(Color::Green),
                    _ => dim(),
                };
                let xx = put(buf, x, next, &format!("{} → {to}  ", j.from), w, plain());
                let (xx, yy) = if w >= 28 { (xx, next) } else { (x, next + 1) };
                put(buf, xx, yy, &tail, (x + w).saturating_sub(xx), color);
                hits.push((Rect::new(x, y, w, tall - 1), Hit::Card(i, j.id)));
            }
        }
        self.lists = lists;
        self.hits.extend(hits);
        if self.s.hub.jobs.is_empty() {
            let r = Rect { y: r.y + 2, height: r.height - 2, ..r };
            let y = middle(buf, r, &[tr("看板是空的。").into()]) + 1;
            let first = tr("派出第一件工作");
            self.button(buf, r.x + r.width.saturating_sub(width(first) as u16 + 2) / 2, y, first, go(), Hit::Dispatch);
        }
        None
    }

    // ------------------------------------------------------------ 核准

    fn approvals(&mut self, buf: &mut Buffer, mut r: Rect) -> Option<Position> {
        let Some(o) = self.s.approvals.get(self.pick).cloned() else {
            let mut lines = vec![tr("現在沒有等你同意的事。").to_string(), String::new()];
            let passed = self.s.checked.as_ref().is_some_and(|c| c.passed);
            if self.s.ready && passed || self.s.demo {
                lines.push(tr("同事指定你改檔時，會先出現在這裡。").into());
                lines.push(tr("唯讀提問，以及你捐出的用量，不需要逐件同意。").into());
            } else if self.s.ready {
                lines.push(tr("你還沒通過隔離測試，所以只會收到唯讀提問，而且要逐件同意。").into());
                lines.push(tr("在終端機執行 colla check 之後，才能接改檔的工作。").into());
            } else {
                lines.push(tr("你的沙箱還沒準備好，同事派來的工作會自動婉拒。").into());
                lines.push(tr("請在終端機執行 colla setup，再執行 colla check。").into());
            }
            middle(buf, r, &lines);
            return None;
        };
        let list = if r.width >= 64 { 26 } else { 0 };
        if list > 0 {
            let offers = self.s.approvals.clone();
            let (from, show) = self.list(buf, Rect { width: list - 1, ..r }, List::Offers, offers.len(), self.pick, 2);
            for (dy, i) in show.enumerate() {
                let (a, y) = (&offers[i], from + dy as u16 * 2);
                let style = if i == self.pick { chosen() } else { plain() };
                put(buf, r.x, y, &pad(&format!(" #{} {}", a.job, a.title), list as usize - 1), list - 1, style);
                put(buf, r.x + 2, y + 1, &trf!("來自 {}", a.from), list - 3, dim());
                self.hits.push((Rect::new(r.x, y, list - 1, 2), Hit::Approval(i)));
            }
            vline(buf, r.x + list - 1, r.y, r.height);
        } else if self.s.approvals.len() > 1 {
            let look = |i: usize| if i == self.pick { chosen() } else { plain() };
            let one = |(i, a): (usize, &Offer)| (format!(" #{} {} ", a.job, a.from), look(i), Hit::Approval(i));
            let items: Vec<_> = self.s.approvals.iter().enumerate().map(one).collect();
            self.strip(buf, Rect { height: 1, ..r }, &items, self.pick);
            r = Rect { y: r.y + 1, height: r.height - 1, ..r };
        }
        let area = Rect { x: r.x + list + 1, width: r.width - list - 2, ..r };
        let wide = area.width as usize;
        let what = match o.mode {
            Mode::Edit => tr("請你的 agent 改檔，並可以執行指令"),
            Mode::Ask => tr("請你的 agent 回答問題，不會改檔"),
        };
        let mut head = vec![(format!("{} {what}", o.from), bold())];
        head.push((trf!("專案　　　{}", o.repo.as_deref().unwrap_or(tr("不帶專案"))), plain()));
        if !o.skills.is_empty() {
            let names: Vec<_> = o.skills.iter().map(|s| s.name.as_str()).collect();
            head.push((trf!("他附上的　{}", lang::list(&names)), plain()));
        }
        if !o.borrow.is_empty() {
            head.push((trf!("借用你的　{}", lang::list(&o.borrow)), plain()));
        }
        head.push((tr("執行地點　沙箱。看不到你的家目錄，只連得到設定允許的主機").into(), plain()));
        if !self.s.demo && self.s.checked.as_ref().is_none_or(|c| !c.passed) {
            head.push((tr("還沒通過隔離測試。同意之前，請先執行 colla check").into(), plain().fg(Color::Yellow)));
        }
        head.push((String::new(), plain()));
        head.push((o.prompt.clone(), plain()));
        // 要讓人看完才同意，所以太長的一律換行，不截斷
        let lines: Vec<Line> = head.iter().flat_map(|(l, style)| flow(l, wide, *style)).collect();
        let h = area.height.saturating_sub(2) as usize;
        self.pick_back = self.pick_back.min(lines.len().saturating_sub(h));
        self.text(buf, Rect { height: h as u16, ..area }, &lines, self.pick_back, o.job);
        let y = area.bottom() - 1;
        // 兩個按鈕隔開一點，免得點錯
        let x = self.button(buf, area.x, y, tr("a 同意"), go(), Hit::Approve);
        let x = self.button(buf, x + 2, y, tr("r 婉拒"), stop(), Hit::Decline);
        let left = lines.len().saturating_sub(self.pick_back + h);
        if left > 0 {
            self.button(buf, x + 1, y, &trf!("下面還有 {} 行", left), bold().fg(Color::Yellow), Hit::More);
        }
        None
    }

    // ------------------------------------------------------------ 大家

    fn people(&mut self, buf: &mut Buffer, r: Rect) -> Option<Position> {
        let mut y = r.y;
        let members = self.s.hub.members.clone();
        // 高度不夠時省略表頭與空行，把位置留給名單
        let roomy = r.height >= TALL + 16;
        if r.height >= TALL + 8 {
            // 上面多留兩列，給說話的泡泡
            let stage = Rect { y: r.y + u16::from(roomy) * 2, height: TALL, ..r };
            let mut c = Canvas::new(stage.width, stage.height);
            // 舞台放不下所有人時，先畫睡著的人以外的，選到的和自己一定在。越後面畫在越上層
            let mut order: Vec<usize> = (0..members.len()).collect();
            order.sort_by_key(|i| {
                let m = &members[*i];
                (*i == self.who, m.name == self.s.me, m.mood != Mood::Sleep, m.mood != Mood::Idle)
            });
            let fit = (r.width as usize / 15).max(2);
            order.drain(..order.len().saturating_sub(fit));
            for i in &order {
                if let Some(a) = self.zoo.get(&members[*i].name) {
                    a.draw(&mut c, &members[*i].pet, members[*i].mood, self.beat);
                }
            }
            c.blit(buf, stage, self.full);
            hline(buf, r.x, stage.bottom(), r.width);
            for i in &order {
                if let Some(a) = self.zoo.get(&members[*i].name) {
                    let x = r.x + a.x.round() as u16;
                    self.hits.push((Rect::new(x, stage.y + 3, WIDE as u16, TALL - 3), Hit::Animal(*i)));
                }
            }
            // 名字放不下時省略，選到的那隻優先。下面的名單看得到每個人
            let mut taken: Vec<(u16, u16)> = Vec::new();
            for i in order.into_iter().rev() {
                let m = &members[i];
                let Some(a) = self.zoo.get(&m.name) else { continue };
                let x = r.x + a.x.round() as u16;
                let name = if m.pet.name.is_empty() { m.name.clone() } else { format!("{} {}", m.name, m.pet.name) };
                let w = width(&name) as u16;
                let at = x + (WIDE as u16).saturating_sub(w) / 2;
                let style = if i == self.who { chosen() } else { plain().fg(tint(&m.pet)) };
                if !taken.iter().any(|(a, b)| at <= *b && at + w >= *a) {
                    let to = put(buf, at, stage.bottom() + 1, &name, r.right().saturating_sub(at), style);
                    self.hits.push((Rect::new(at, stage.bottom() + 1, to - at, 1), Hit::Person(i)));
                    taken.push((at, at + w));
                }
                if let Some(s) = a.speech() {
                    let high = atlas().pet(&m.pet.species).frame("stand", false).len() as u16;
                    let top = (stage.bottom() - high.div_ceil(2) - 1).max(r.y + 3);
                    let left = x.min(r.right().saturating_sub(24)).max(r.x);
                    let at = bubble(buf, Rect::new(left, r.y, 24, top - r.y), x + 9 - left, s, 1);
                    if let (Some(at), Some(g), true) = (at, &self.lead, m.name == self.s.me) {
                        self.hits.push((at, Hit::Go(g.clone())));
                    }
                }
            }
            y = stage.bottom() + 2 + u16::from(roomy);
        }
        let state = [tr("不在"), tr("暫離"), tr("有空"), tr("在忙"), tr("等他"), tr("狀態")].map(width);
        let state = state.into_iter().max().unwrap_or(4) as u16 + 2;
        let (who, gift) = (14, if r.width >= 72 { 22 } else { 0 });
        let doing = r.width.saturating_sub(who + state + gift + 3).max(10);
        let x = r.x + 1;
        if roomy || y == r.y {
            for (s, at, w) in [
                (tr("名字"), 0, who),
                (tr("狀態"), who, state),
                (tr("正在做"), who + state, doing),
                (tr("捐出的用量"), who + state + doing, gift),
            ] {
                put(buf, x + at, y, s, w, dim());
            }
            y += 1;
        }
        let room = Rect { y, height: r.bottom().saturating_sub(y + 2 + u16::from(roomy)), ..r };
        let (from, show) = self.list(buf, room, List::Team, members.len(), self.who, 1);
        y = from;
        for i in show {
            let m = &members[i];
            let base = if i == self.who { chosen() } else { plain() };
            put(buf, r.x, y, &" ".repeat(r.width as usize), r.width, base);
            let on = i == self.who;
            put(buf, x, y, &m.name, who - 1, if on { base } else { bold().fg(tint(&m.pet)) });
            let (s, style) = mood_text(m);
            put(buf, x + who, y, s, state, if on { base } else { style });
            put(buf, x + who + state, y, &m.doing, doing - 1, base);
            let gift_text =
                if m.donate.on { trf!("剩 {} 件，{}", m.donate.left, hours(&m.donate)) } else { "—".into() };
            put(buf, x + who + state + doing, y, &gift_text, gift, base);
            self.hits.push((Rect::new(r.x, y, r.width, 1), Hit::Person(i)));
            y += 1;
        }
        self.person_buttons(buf, Rect { x, y: r.bottom() - 2, width: r.width - 2, height: 1 }, members.get(self.who));
        let mut line = Vec::new();
        if let Some(m) = members.get(self.who).filter(|m| !m.cli.is_empty()) {
            line.push(trf!("{} 用 {} 幫同事執行", m.name, m.cli));
        }
        if let Some(m) = members.get(self.who).filter(|m| !m.skills.is_empty()) {
            line.push(trf!("{} 公開的 skill：{}", m.name, lang::list(&m.skills)));
        }
        if let Some(u) = &self.s.hub.usage {
            let all = u.limit.map_or_else(String::new, |l| trf!("／{}", money(l)));
            line.push(trf!("我的用量 {}{}", money(u.used), all));
        }
        if let Some(u) = &self.s.hub.team_usage {
            line.push(trf!("全部門 {}", money(u.used)));
        }
        // 看的是自己，就能順便查自己還剩多少
        let (y, mut room) = (r.bottom() - 1, r.width - 2);
        if members.get(self.who).is_some_and(|m| m.name == self.s.me) && !self.gauges().is_empty() {
            let keys = !self.cfg.mouse || r.width >= 72;
            let text = if keys { format!("u {}", tr("看剩餘量")) } else { tr("看剩餘量").into() };
            let need = width(&text) as u16 + 2;
            self.button(buf, r.right() - 1 - need, y, &text, go(), Hit::Gauges);
            room -= need + 1;
        }
        put(buf, x, y, &line.join("　"), room, dim());
        None
    }

    /// 可以對選到的人做的事。選到自己時，改成自己的設定。
    fn person_buttons(&mut self, buf: &mut Buffer, r: Rect, m: Option<&Member>) {
        let Some(m) = m else { return };
        let mine = m.name == self.s.me;
        let list: Vec<(char, &str, Hit)> = if mine {
            vec![
                ('e', tr("換動物"), Hit::Pet),
                ('g', tr("捐出用量"), Hit::Donate),
                ('r', tr("登記專案"), Hit::Project),
                ('v', tr("公開 skill"), Hit::Skills),
            ]
        } else {
            vec![
                ('p', tr("摸摸"), Hit::Poke(Poke::Pat)),
                ('s', tr("點心"), Hit::Poke(Poke::Snack)),
                ('w', tr("招呼"), Hit::Poke(Poke::Wave)),
                ('a', tr("問他的 agent"), Hit::Ask),
                ('d', tr("派工給他"), Hit::Give),
            ]
        };
        // 夠寬才顯示快捷鍵與名字
        let plain_w: usize = list.iter().map(|l| width(l.1) + 3).sum();
        let keys = !self.cfg.mouse || plain_w + 2 * list.len() <= r.width as usize;
        let name = trf!("{}：", if mine { tr("我") } else { &m.name });
        let mut x = r.x;
        if plain_w + usize::from(keys) * 2 * list.len() + width(&name) <= r.width as usize {
            x = put(buf, x, r.y, &name, r.width, bold());
        }
        for (k, text, hit) in list {
            let text = if keys { format!("{k} {text}") } else { text.into() };
            x = self.button(buf, x, r.y, &text, go(), hit);
        }
    }

    // ------------------------------------------------------------ 最下面

    fn foot(&mut self, buf: &mut Buffer, r: Rect) {
        let p = format!("Ctrl+{}", self.cfg.prefix.to_uppercase());
        if self.prefix {
            let x = put(buf, 0, r.y, &format!(" {p} "), 12, chosen()) + 1;
            let keys =
                tr("空白鍵 找指令  c 開工  v 看改動  n/p 換 agent  x 收掉  [ 往回看  1–6 換頁  t 配色  q 離開  ? 說明");
            put(buf, x, r.y, keys, r.width - x, plain());
            return;
        }
        // 右邊是每一頁都有的按鈕
        let mut list = vec![(tr("開工"), Hit::NewSession)];
        if self.s.team {
            list.push((tr("派工"), Hit::Dispatch));
            if r.width >= 64 {
                list.push((tr("網頁"), Hit::Web));
            }
        }
        list.extend([(tr("說明"), Hit::Help), (tr("離開"), Hit::Leave)]);
        let need: u16 = list.iter().map(|l| width(l.0) as u16 + 3).sum();
        // 開著視窗的時候這些按鈕點不到，也可能蓋住上面那條線。訊息太長就用整列來顯示
        let long = self.toast.as_ref().is_some_and(|t| width(&t.text) > r.right().saturating_sub(need + 3).into());
        let mouse = self.cfg.mouse && !(long && self.popup.is_some());
        let mut x = r.right() - if mouse { need } else { 0 };
        let room = x.saturating_sub(3);
        for (text, hit) in list.into_iter().filter(|_| mouse) {
            x = self.button(buf, x, r.y, text, go(), hit);
        }
        if let Some(t) = &self.toast {
            // 視窗很窄、放不下的時候，改放在上面那條分隔線
            let above = r.width < 72 && width(&t.text) > room.into() && self.popup.is_none();
            let (y, room) = if above { (1, r.width - 2) } else { (r.y, room) };
            // 還是放不下的，點一下看全文
            let full = || (width(&t.text) > room.into()).then(|| Go::Note(t.text.clone()));
            let go = t.go.clone().or_else(full);
            let style = if go.is_some() { bold().add_modifier(Modifier::UNDERLINED) } else { bold() };
            let to = put(buf, 1, y, &t.text, room, style);
            if let Some(g) = go {
                self.hits.push((Rect::new(1, y, to - 1, 1), Hit::Go(g)));
            }
            if !above {
                return;
            }
        }
        let keys = match (self.tab, mouse) {
            (Tab::Home | Tab::Agent, _) if self.s.sessions.is_empty() => {
                trf!("Enter 也可以開工。{} ? 看說明", p)
            }
            (Tab::Home, true) => tr("點一格就會進去").into(),
            (Tab::Home, false) => tr("方向鍵選一格  Enter 進去  y/n 回答  v 看改動  c 開工  ? 說明").into(),
            (Tab::Join, _) => String::new(),
            (Tab::Agent, true) => trf!("打字會直接送給 agent，滾輪往回看。{} 是快捷鍵", p),
            (Tab::Agent, false) => trf!("打字會直接送給 agent。{} [ 往回看，{} ? 看說明", p, p),
            (Tab::Talk, true) => tr("Enter 送出  Tab 補完 @名字  點名字可以叫他").into(),
            (Tab::Talk, false) => trf!("Enter 送出  Tab 補完 @名字、換頻道  {} ? 看說明", p),
            (Tab::Board, true) => tr("點一件工作看內容").into(),
            (Tab::Board, false) => tr("方向鍵選工作  Enter 看內容  d 派工  ? 說明").into(),
            (Tab::Approve, true) if self.s.approvals.is_empty() => String::new(),
            (Tab::Approve, true) => tr("看完內容再決定").into(),
            (Tab::Approve, false) => tr("上下鍵選一件  PgDn 往下看  d 派工  ? 說明").into(),
            (Tab::People, true) => tr("點動物可以摸摸牠，點自己可以改設定").into(),
            (Tab::People, false) => tr("上下鍵選人，選自己可以改設定  ? 說明").into(),
        };
        // 只剩一兩個字的提示沒有用
        if width(&keys) <= room.into() || room >= 16 {
            put(buf, 1, r.y, &keys, room, dim());
        }
    }

    // ------------------------------------------------------------ 視窗

    /// 置中的外框，回傳裡面可以用的範圍。`close` 代表右上角有關閉鈕。
    pub(super) fn window(&mut self, buf: &mut Buffer, all: Rect, w: u16, h: u16, title: &str, close: bool) -> Rect {
        let (w, h) = ((w + 4).min(all.width), (h + 2).min(all.height));
        let r = Rect::new((all.width - w) / 2, (all.height - h) / 2, w, h);
        clear(buf, r);
        hline(buf, r.x + 1, r.y, w - 2);
        hline(buf, r.x + 1, r.bottom() - 1, w - 2);
        vline(buf, r.x, r.y + 1, h - 2);
        vline(buf, r.right() - 1, r.y + 1, h - 2);
        for (x, y, c) in [
            (r.x, r.y, "┌"),
            (r.right() - 1, r.y, "┐"),
            (r.x, r.bottom() - 1, "└"),
            (r.right() - 1, r.bottom() - 1, "┘"),
        ] {
            put(buf, x, y, c, 1, rule());
        }
        if !title.is_empty() {
            put(buf, r.x + 2, r.y, &format!(" {} ", cut(title, w as usize - 12)), w - 4, go());
        }
        self.hits.push((r, Hit::Popup));
        if close {
            self.button(buf, r.right() - 5, r.y, "×", bold(), Hit::Close);
        }
        Rect::new(r.x + 2, r.y + 1, w - 4, h - 2)
    }

    /// 內容比視窗長時，在下緣放一個往下看的按鈕。
    pub(super) fn below(&mut self, buf: &mut Buffer, r: Rect, left: usize) {
        if left > 0 {
            self.button(buf, r.x, r.bottom(), &trf!("▼ 還有 {} 行", left), go(), Hit::More);
        }
    }

    fn draw_popup(&mut self, buf: &mut Buffer, all: Rect) -> Option<Position> {
        let mut popup = self.popup.take()?;
        let cursor = match &mut popup {
            Popup::Form(f, _) => {
                f.mouse = self.at.is_some();
                let w = 76.min(all.width - 4);
                let h = f.height(w, all.height - 2);
                let r = self.window(buf, all, w, h, &f.title, true);
                let (cursor, spots) = f.draw(buf, r);
                self.hits.extend(spots.into_iter().map(|(at, spot)| (at, Hit::Form(spot, r))));
                cursor
            }
            Popup::Confirm { text, options, no } => {
                let lines = wrap(text, 44);
                // 每個選項都看得完整，放不下就換行
                let mut rows: Vec<Vec<(String, Style, Hit)>> = vec![Vec::new()];
                let mut used = 0;
                let choices = options.iter().enumerate().map(|(i, (s, act))| {
                    let look = if options.len() == 1 || act.risky() { stop() } else { go() };
                    (s.clone(), look, Hit::Choice(i))
                });
                for one in choices.chain([((*no).to_string(), bold(), Hit::Close)]) {
                    let w = width(&one.0) + 4;
                    if used > 0 && used + w > 46 {
                        rows.push(Vec::new());
                        used = 0;
                    }
                    used += w;
                    rows.last_mut().expect("至少有一列").push(one);
                }
                let r = self.window(buf, all, 44, (lines.len() + 1 + rows.len()) as u16, "", false);
                for (i, l) in lines.iter().enumerate() {
                    put(buf, r.x, r.y + i as u16, l, r.width, plain());
                }
                for (i, row) in rows.into_iter().enumerate() {
                    let (mut x, y) = (r.x, r.y + (lines.len() + 1 + i) as u16);
                    for (text, look, hit) in row {
                        x = self.button(buf, x, y, &text, look, hit) + 1;
                    }
                }
                None
            }
            Popup::Review(v) => {
                self.review_window(buf, all, v);
                None
            }
            Popup::Palette(p) => self.palette_window(buf, all, p),
            Popup::Link(url) => {
                let lines: Vec<Line> = flow(url, (all.width as usize - 8).min(100), bold()).collect();
                let w = lines.iter().map(|l| width(&l.cells[0].0)).max().unwrap_or(0).max(44) as u16;
                let h = lines.len() as u16;
                let r = self.window(buf, all, w, h + 6, tr("網頁登入連結"), true);
                self.text(buf, Rect { height: h, ..r }, &lines, 0, 0);
                let y = r.y + h + 1;
                put(buf, r.x, y, tr("五分鐘內有效，只能用一次，不要轉給別人。"), r.width, plain());
                put(buf, r.x, y + 1, tr("終端機支援的話，已經幫你複製好了。"), r.width, dim());
                let x = self.button(buf, r.x, r.bottom() - 1, tr("再複製一次"), go(), Hit::Copy);
                self.button(buf, x + 1, r.bottom() - 1, tr("關閉"), bold(), Hit::Close);
                None
            }
            Popup::Note(text) => {
                let w = 60.min(all.width - 4);
                let lines: Vec<Line> = flow(text, w.into(), plain()).collect();
                let h = lines.len() as u16;
                let r = self.window(buf, all, w, h + 2, "", true);
                self.text(buf, Rect { height: h.min(r.height), ..r }, &lines, 0, 0);
                self.button(buf, r.x, r.bottom() - 1, tr("關閉"), bold(), Hit::Close);
                None
            }
            Popup::Job(v) => {
                self.job_window(buf, all, v);
                None
            }
            Popup::Pet(p) => self.pet_window(buf, all, p),
            Popup::Look { at, first } => {
                self.look_window(buf, all, *at, *first);
                None
            }
            Popup::Help(back) => {
                let w = 78.min(all.width - 4) as usize;
                let lines = help(&self.cfg.prefix.to_uppercase().to_string(), w, self.cfg.mouse, self.s.team);
                let r = self.window(buf, all, w as u16, lines.len() as u16 + 2, tr("說明"), true);
                let h = r.height as usize - 2;
                *back = (*back).min(lines.len().saturating_sub(h));
                self.text(buf, Rect { height: h as u16, ..r }, &lines, *back, 0);
                self.button(buf, r.x, r.bottom() - 1, tr("關閉"), bold(), Hit::Close);
                self.below(buf, r, lines.len().saturating_sub(*back + h));
                None
            }
        };
        self.popup = Some(popup);
        cursor
    }

    /// 語言與配色。點下去就換，旁邊是每一種配色實際的樣子。
    fn look_window(&mut self, buf: &mut Buffer, all: Rect, at: usize, first: bool) {
        let title = if first { tr("歡迎，先選你看得順眼的樣子") } else { tr("語言與配色") };
        let sample = [Pane::Working, Pane::NeedsYou, Pane::Done].map(|p| (pane_mark(p), p.text()));
        let wide: u16 = sample.iter().map(|(_, s)| width(s) as u16 + 4).sum::<u16>() + 1;
        let names = Theme::ALL.iter().map(|t| width(t.name()) as u16).max().unwrap_or(0) + 4;
        let r = self.window(buf, all, (names + wide).max(40), Theme::ALL.len() as u16 + 4, title, !first);
        let head = put(buf, r.x, r.y, tr("語言"), r.width, if at == 0 { go() } else { dim() });
        let mut x = head + 2;
        for l in Lang::ALL {
            let look = if l == lang::now() { chosen().add_modifier(Modifier::BOLD) } else { bold() };
            x = self.button(buf, x, r.y, l.name(), look, Hit::Speak(l));
        }
        put(buf, r.x, r.y + 1, tr("配色"), r.width, if at > 0 { go() } else { dim() });
        for (i, t) in Theme::ALL.into_iter().enumerate() {
            let y = r.y + 2 + i as u16;
            let on = t == self.theme;
            put(buf, r.x, y, if on { "●" } else { "○" }, 2, if on { go() } else { dim() });
            put(buf, r.x + 2, y, t.name(), names - 3, if on { bold() } else { plain() });
            let show = Rect::new(r.x + names, y, wide.min(r.width.saturating_sub(names)), 1);
            let mut x = show.x + 1;
            for ((mark, look), text) in &sample {
                x = put(buf, x, y, mark, 2, *look) + 1;
                x = put(buf, x, y, text, show.right().saturating_sub(x), *look) + 2;
            }
            self.spare.push((show, t));
            self.hits.push((Rect::new(r.x, y, r.width, 1), Hit::Wear(t)));
        }
        let y = r.bottom() - 1;
        let to = self.button(buf, r.x, y, if first { tr("下一步") } else { tr("好了") }, go(), Hit::Hatch);
        put(buf, to + 1, y, tr("之後按 ≡ 也能改"), r.right().saturating_sub(to + 1), dim());
    }

    fn pet_window(&mut self, buf: &mut Buffer, all: Rect, p: &mut Picker) -> Option<Position> {
        let pet = Pet {
            species: atlas().pets().nth(p.at).map_or_else(String::new, |s| s.id.clone()),
            name: String::new(),
            scarf: p.scarf,
        };
        let names: Vec<String> = atlas().pets().map(|s| lang::say(&s.name)).collect();
        let rows = names.len().div_ceil(PER_ROW) as u16;
        let title = if p.first { tr("選一隻動物陪你") } else { tr("換一隻動物") };
        // 太窄時不畫預覽，先確保每一種都點得到
        let side = if all.width >= 73 { 25 } else { 0 };
        let r = self.window(buf, all, 44 + side, (rows + 6).max(if side > 0 { TALL + 2 } else { 0 }), title, !p.first);
        if side > 0 {
            let stage = Rect::new(r.x, r.y + 1, 22, TALL.min(r.height - 1));
            let mut c = Canvas::new(stage.width, stage.height);
            let mut a = Actor::new(1.0);
            a.strut(self.beat);
            a.draw(&mut c, &pet, Mood::Idle, self.beat);
            c.blit(buf, stage, self.full);
        }
        let x = r.x + side;
        for (i, n) in names.iter().enumerate() {
            let at = Rect::new(x + (i % PER_ROW) as u16 * 11, r.y + (i / PER_ROW) as u16, 10, 1);
            let style = match (i == p.at, p.part == 0) {
                (true, true) => chosen(),
                (true, false) => bold().add_modifier(Modifier::REVERSED),
                _ => plain(),
            };
            put(buf, at.x, at.y, n, 10, style);
            self.hits.push((at, Hit::Species(i)));
        }
        let y = r.y + rows + 1;
        let mark = |on: bool| if on { go() } else { dim() };
        put(buf, x, y, tr("圍巾"), 6, mark(p.part == 1));
        for i in 0..SCARVES.len() as u8 {
            let at = Rect::new(x + 6 + u16::from(i) * 5, y, 4, 1);
            let c = tint(&Pet { species: String::new(), name: String::new(), scarf: i });
            put(buf, at.x, y, if i == p.scarf { "[■]" } else { " ■ " }, 4, bold().fg(c));
            self.hits.push((at, Hit::Scarf(i)));
        }
        put(buf, x, y + 2, tr("名字"), 6, mark(p.part == 2));
        let (text, at) = p.name.layout(20, 1);
        put(buf, x + 6, y + 2, &pad(&text[0], 20), 20, plain().add_modifier(Modifier::UNDERLINED));
        if p.name.is_empty() {
            put(buf, x + 6, y + 2, tr("可以不取"), 20, dim().add_modifier(Modifier::UNDERLINED));
        }
        self.hits.push((Rect::new(x + 6, y + 2, 20, 1), Hit::PetName));
        let to = self.button(buf, x, y + 4, tr("就是牠"), go(), Hit::Hatch);
        put(buf, to + 1, y + 4, tr("點一隻動物，圍巾和名字也能換"), (r.right()).saturating_sub(to + 1), dim());
        (p.part == 2).then(|| Position::new(x + 6 + at.0, y + 2))
    }

    fn job_window(&mut self, buf: &mut Buffer, all: Rect, v: &mut JobView) {
        let Some(j) = self.job(v.id).cloned() else {
            let r = self.window(buf, all, 40, 3, "", true);
            put(buf, r.x, r.y, tr("這件工作已經不在看板上了"), r.width, plain());
            self.button(buf, r.x, r.bottom() - 1, tr("關閉"), bold(), Hit::Close);
            return;
        };
        let title = format!("#{} {}", j.id, j.title);
        let r = self.window(buf, all, 90.min(all.width - 8), all.height - 6, &title, true);
        let w = r.width as usize;
        let mut lines: Vec<Line> = Vec::new();
        let to = match (&j.by, &j.to) {
            (Some(by), None) => trf!("{}（捐贈池）", by),
            (Some(by), _) => by.clone(),
            (None, Some(to)) => to.clone(),
            (None, None) => tr("捐贈池").into(),
        };
        let label = j.label.text();
        let state = if label.is_empty() { j.stage.text().into() } else { trf!("{}，{}", j.stage.text(), label) };
        lines.extend(flow(&trf!("{} → {}　{}　{}", j.from, to, j.mode.text(), state), w, plain()));
        let mut more = vec![j.repo.as_ref().map_or(tr("不帶專案").into(), |r| trf!("專案 {}", r))];
        if !j.skills.is_empty() {
            more.push(format!("skill {}", lang::list(&j.skills)));
        }
        if let Some(a) = j.after {
            more.push(trf!("接在 #{} 後面", a));
        }
        more.push(format!("{} {}", sys::date(j.created), sys::clock(j.created)));
        if let Some(t) = j.started {
            more.push(trf!("花了 {}", sys::span(j.ended.unwrap_or_else(sys::now) - t)));
        }
        lines.extend(flow(&more.join("　"), w, dim()));
        if !j.note.is_empty() {
            lines.extend(flow(&j.note, w, plain().fg(Color::Yellow)));
        }
        if self.s.merged.contains(&j.id) {
            lines.extend(flow(tr("已經合併到你的 repo 了。"), w, plain().fg(Color::Green)));
        }
        if let Some(t) = v.result.as_ref().filter(|t| !t.is_empty()) {
            lines.extend(flow("", w, plain()));
            lines.extend(flow(t, w, plain()));
        }
        if !v.lines.is_empty() {
            lines.extend(flow("", w, plain()));
            lines.extend(flow(tr("過程"), w, dim()));
            for (at, l) in &v.lines {
                lines.extend(flow(l, w.saturating_sub(7), dim()).map(|mut l| {
                    let t = if l.more { "       ".into() } else { format!("{}  ", sys::clock(*at)) };
                    l.cells.insert(0, (t, dim()));
                    l
                }));
            }
        }
        let h = r.height as usize - 2;
        v.back = v.back.min(lines.len().saturating_sub(h));
        self.text(buf, Rect { height: h as u16, ..r }, &lines, v.back, j.id);
        let (y, mut x) = (r.bottom() - 1, r.x);
        for (k, name) in self.job_keys(&j, v) {
            let style = if k == 'c' { stop() } else { go() };
            x = self.button(buf, x, y, &format!("{k} {name}"), style, Hit::Job(k));
        }
        self.button(buf, x + u16::from(x > r.x), y, tr("關閉"), bold(), Hit::Close);
        self.below(buf, r, lines.len().saturating_sub(v.back + h));
    }
}

/// agent 的狀態記號。
pub(super) fn pane_mark(p: Pane) -> (&'static str, Style) {
    match p {
        Pane::Working => ("●", plain().fg(Color::Blue)),
        Pane::NeedsYou => ("!", bold().fg(Color::Yellow)),
        Pane::Done => ("◆", plain().fg(Color::Green)),
        Pane::Idle => ("○", plain()),
        Pane::Exited => ("-", dim()),
    }
}

/// 置中的幾行說明，太長就折行。回傳下一列的位置。
pub(super) fn middle(buf: &mut Buffer, r: Rect, lines: &[String]) -> u16 {
    let wide = r.width.saturating_sub(4) as usize;
    let lines: Vec<(usize, String)> =
        lines.iter().enumerate().flat_map(|(i, l)| wrap(l, wide).into_iter().map(move |l| (i, l))).collect();
    let top = r.y + r.height.saturating_sub(lines.len() as u16 + 2) / 2;
    for (dy, (i, l)) in lines.iter().enumerate() {
        let w = (width(l) as u16).min(r.width);
        put(buf, r.x + (r.width - w) / 2, top + dy as u16, l, r.width, if *i == 0 { bold() } else { dim() });
    }
    top + lines.len() as u16
}

/// 說話的泡泡，貼著 `area` 的下緣。`tip` 是尖端相對於左側的位置。
fn bubble(buf: &mut Buffer, area: Rect, tip: u16, text: &str, most: usize) -> Option<Rect> {
    let mut lines = wrap(text, area.width as usize - 4);
    if lines.len() > most {
        lines.truncate(most);
        if let Some(l) = lines.last_mut() {
            *l = cut(&format!("{}…", l.trim_end_matches('…')), area.width as usize - 4);
        }
    }
    let w = lines.iter().map(|l| width(l)).max().unwrap_or(0) as u16 + 4;
    let h = lines.len() as u16 + 2;
    if h > area.height {
        return None;
    }
    let left = area.x + tip.saturating_sub(w / 2).min(area.width - w);
    let r = Rect::new(left, area.bottom() - h, w, h);
    clear(buf, r);
    let bar = "─".repeat(w as usize - 2);
    put(buf, r.x, r.y, &format!("┌{bar}┐"), w, plain());
    put(buf, r.x, r.bottom() - 1, &format!("└{bar}┘"), w, plain());
    for (i, l) in lines.iter().enumerate() {
        put(buf, r.x, r.y + 1 + i as u16, &format!("│ {} │", pad(l, w as usize - 4)), w, plain());
    }
    let tip = (area.x + tip).clamp(r.x + 1, r.right() - 2);
    put(buf, tip, r.bottom() - 1, "┬", 1, plain());
    Some(r)
}

fn help(p: &str, wide: usize, mouse_on: bool, team: bool) -> Vec<Line> {
    let k = |s: &str| format!("Ctrl+{p} {s}");
    let mouse = [
        (tr("[按鈕]、綠色的字"), tr("點下去就會執行")),
        (tr("左上角的 ≡"), tr("所有能做的事，打幾個字就找得到")),
        (tr("上面的頁籤"), tr("換頁。數字是等你處理的件數")),
        (tr("總覽的每一格"), tr("點進去看完整畫面；[y] [n] 直接回答")),
        (tr("[看改動]"), tr("看它改了什麼、合併。點其中一行可以對它留言")),
        (tr("窗格下面的按鍵"), tr("替你按 Enter、y、n 等，用來回答 agent")),
        (tr("滾輪"), tr("往回看輸出和訊息，或捲動清單")),
        (tr("拖曳、連點兩下"), tr("選字，放開就複製")),
        (tr("右鍵或中鍵"), tr("貼上剛才在 colla 裡複製的文字")),
        (tr("Shift＋拖曳、右鍵"), tr("用終端機自己的選字和貼上（iTerm2 是 Option）")),
        (tr("#編號、通知、泡泡"), tr("打開它說的那件事")),
        (tr("小動物"), tr("摸摸牠")),
    ];
    let mut keys = vec![
        (k(tr("空白鍵")), tr("找指令，不用記其他按鍵")),
        (k("c"), tr("開工：寫下工作，交給一個或好幾個 agent")),
        (k("v"), tr("看改動、合併")),
        (k("n / p"), tr("下一個／上一個 agent")),
        (k("x / ,"), tr("收掉目前的 agent／改名")),
        (k("z"), tr("放大 agent 的畫面，再按一次縮回來")),
        (k("["), tr("往回看 agent 的輸出")),
        (k("1–6"), tr("換頁，照上面頁籤的順序")),
        (k("t"), tr("換語言與配色")),
        (k("q"), tr("離開。你的 agent 會繼續工作")),
        ("Alt+Enter".into(), tr("輸入時換行")),
    ];
    if team {
        keys.insert(3, (k("d / w"), tr("派工／網頁登入連結")));
    }
    let words = [
        (tr("@名字"), tr("提到某個人。只是提醒他，不會派工")),
        (tr("/ask @名字 問題"), tr("問他的 agent，不會改檔，也不用等他同意")),
        (tr("/do @名字 工作"), tr("請他的 agent 改檔，他同意後才會開始")),
        (tr("/new 名稱"), tr("建立頻道")),
    ];
    let own = |v: &[(&str, &'static str)]| v.iter().map(|(k, t)| (k.to_string(), *t)).collect();
    let mut parts: Vec<(&str, Vec<(String, &str)>)> = vec![(tr("用鍵盤"), keys)];
    if mouse_on {
        parts.insert(0, (tr("用滑鼠"), own(&mouse)));
    }
    if team {
        parts.push((tr("在頻道裡打字"), own(&words)));
    }
    let left = parts.iter().flat_map(|p| &p.1).map(|(k, _)| width(k)).max().unwrap_or(0) + 2;
    let mut out = Vec::new();
    for (title, rows) in parts {
        if !out.is_empty() {
            out.extend(flow("", wide, plain()));
        }
        out.extend(flow(title, wide, go()));
        for (key, text) in rows {
            if wide >= 66 {
                for (i, t) in wrap(text, wide - left).into_iter().enumerate() {
                    let cells = vec![(pad(if i == 0 { &key } else { "" }, left), plain()), (t, dim())];
                    out.push(Line { cells, more: false, who: None });
                }
                continue;
            }
            // 太窄時，說明放在下一行
            out.extend(flow(&key, wide, plain()));
            out.extend(flow(text, wide - 2, dim()).map(|mut l| {
                l.cells.insert(0, ("  ".into(), dim()));
                l
            }));
        }
    }
    out
}
