//! 總覽：一頁看到所有 agent 現在的樣子，等你回答的直接在這裡回答。

use std::path::PathBuf;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};

use super::mouse::{Hit, List};
use super::text::{cut, width};
use super::ui::{bold, chosen, dim, go, middle, pane_mark, plain, put, stop};
use super::{App, Popup};
use crate::lang::{tr, trf};
use crate::node::agents::SHELL;
use crate::proto::*;
use crate::sys;

/// 一格至少多寬，才放得下所有按鈕
const WIDE: u16 = 44;

impl App {
    pub(super) fn session(&self, id: u32) -> Option<&Session> {
        self.s.sessions.iter().find(|t| t.id == id)
    }

    /// 一列放幾格。
    fn across(&self, r: Rect) -> usize {
        usize::from(r.width / WIDE).clamp(1, 3).min(self.s.sessions.len().max(1))
    }

    pub(super) fn home(&mut self, buf: &mut Buffer, r: Rect) -> Option<Position> {
        let all = self.s.sessions.clone();
        if all.is_empty() {
            self.welcome(buf, r);
            return None;
        }
        self.summary(buf, Rect { height: 1, ..r }, &all);
        let r = Rect { y: r.y + 1, height: r.height - 1, ..r };
        let across = self.across(r);
        let rows = all.len().div_ceil(across);
        let at = all.iter().position(|t| Some(t.id) == self.cur).unwrap_or(0) / across;
        let least = if r.height < 20 { 6 } else { 8 };
        let fits = rows as u16 * least <= r.height;
        // 放不下時，上下各留一列寫還有幾個
        let inner = if fits { r } else { Rect { y: r.y + 1, height: r.height - 2, ..r } };
        let fit = if fits { rows } else { usize::from(inner.height / least).max(1) };
        let show = self.lists.entry(List::Tiles).or_default().view(rows, fit, at);
        if !fits {
            let page = fit as isize;
            let below = all.len().saturating_sub(show.end * across);
            self.more(buf, Rect { height: 1, ..r }, List::Tiles, "▲", show.start * across, -page);
            self.more(buf, Rect { y: r.bottom() - 1, height: 1, ..r }, List::Tiles, "▼", below, page);
        }
        let n = show.len() as u16;
        for (k, row) in all.chunks(across).skip(show.start).take(show.len()).enumerate() {
            let k = k as u16;
            // 除不盡的高度和寬度分給最後一格，不留空隙
            let (y, end) = (inner.y + inner.height / n * k, inner.y + inner.height / n * (k + 1));
            let end = if k + 1 == n { inner.bottom() } else { end };
            let m = row.len() as u16;
            for (i, t) in row.iter().enumerate() {
                let i = i as u16;
                let x = r.x + r.width / m * i;
                let to = if i + 1 == m { r.right() } else { x + r.width / m };
                self.tile(buf, Rect::new(x, y, to - x, end - y), t);
            }
        }
        None
    }

    /// 最上面一行：幾個在做、幾個等你。
    fn summary(&mut self, buf: &mut Buffer, r: Rect, all: &[Session]) {
        if let Some(hint) = self.coach() {
            put(buf, r.x + 1, r.y, hint, r.width - 2, bold().fg(Color::Yellow));
            return;
        }
        let mut x = r.x + 1;
        for (pane, what) in [
            (Pane::NeedsYou, tr("個等你回答")),
            (Pane::Done, tr("個做完了")),
            (Pane::Working, tr("個在做")),
            (Pane::Idle, tr("個閒著")),
            (Pane::Exited, tr("個已結束")),
        ] {
            let mut some = all.iter().filter(|t| t.pane == pane);
            let Some(first) = some.next() else { continue };
            let text = format!("{} {} {what}", pane_mark(pane).0, 1 + some.count());
            let to = put(buf, x, r.y, &text, r.right().saturating_sub(x), pane_mark(pane).1);
            self.hits.push((Rect::new(x, r.y, to - x, 1), Hit::Session(first.id)));
            x = to + 3;
        }
    }

    fn tile(&mut self, buf: &mut Buffer, r: Rect, t: &Session) {
        let edge = match t.pane {
            _ if t.spent => bold().fg(Color::Yellow),
            Pane::NeedsYou => bold().fg(Color::Yellow),
            Pane::Done => plain().fg(Color::Green),
            _ => dim(),
        };
        frame(buf, r, edge);
        self.hits.push((r, Hit::Tile(t.id)));
        // 上緣：狀態、名稱、做了多久、關閉
        let secs = sys::now() - t.since;
        let time = if secs < 60 { String::new() } else { format!("{} ", sys::span(secs)) };
        let state = if t.spent { tr("額度用完") } else { t.pane.text() };
        let right = format!(" {state} {time}");
        let x = r.right().saturating_sub(width(&right) as u16 + 5);
        put(buf, x, r.y, &right, r.width, edge);
        self.button(buf, r.right() - 4, r.y, "×", bold(), Hit::CloseSession(t.id));
        let (mark, look) = pane_mark(t.pane);
        let from = put(buf, r.x + 1, r.y, &format!(" {mark} "), 4, look);
        // 用鍵盤時才需要知道選到哪一格
        let here = Some(t.id) == self.cur && self.at.is_none();
        let name = if here { chosen().fg(Color::Reset) } else { bold().fg(Color::Reset) };
        let name = put(buf, from, r.y, &cut(&t.name, usize::from(x.saturating_sub(from + 1))), r.width, name);
        put(buf, name, r.y, " ", 1, plain());

        let inside = Rect::new(r.x + 2, r.y + 1, r.width - 4, r.height - 2);
        match self.peeks.get(&t.id) {
            Some(p) if !(t.pane == Pane::Exited && p.empty()) => p.draw(buf, inside),
            _ if t.pane == Pane::Exited => {
                put(buf, inside.x, inside.y, tr("這個 agent 已經結束了。"), inside.width, dim());
            }
            _ => {}
        }

        // 下緣：現在能做的事
        let (y, id) = (r.bottom() - 1, t.id);
        let mut list: Vec<(char, &str, Style, Hit)> = Vec::new();
        let seen = trf!("看改動 {}", t.changed);
        let spare = if t.changed > 0 { width(&seen) as u16 + 3 } else { 0 };
        let answers = answers(t, (r.width - 4).saturating_sub(spare));
        list.extend(answers.iter().map(|(text, look, hit)| ('\0', text.as_str(), *look, hit.clone())));
        if t.pane == Pane::NeedsYou && t.choices.is_empty() {
            let press = |s, k| ('\0', s, go(), Hit::Press(id, k));
            list.extend([press("y", Press::Yes), press("n", Press::No), press("Enter", Press::Enter)]);
            list.extend([press("↑", Press::Up), press("↓", Press::Down), press("Esc", Press::Esc)]);
        }
        if t.pane == Pane::Exited {
            if !t.agent.resume.is_empty() {
                list.push(('\0', tr("接續上次"), go(), Hit::Again(id, true)));
            }
            list.push(('\0', tr("重新開始"), go(), Hit::Again(id, false)));
        }
        if t.spent && self.s.team {
            list.push(('\0', tr("請同事接手"), go(), Hit::HandOver(id)));
        }
        if t.changed > 0 {
            list.push(('\0', &seen, go(), Hit::Review(Work::Session(id))));
        }
        let end = self.row(buf, Rect::new(r.x + 2, y, r.width - 4, 1), &list);
        // 還有空間就寫它在哪裡改
        let place = t.tree.as_ref().map_or_else(|| self.near(&t.dir), |x| x.branch.clone());
        let place = format!(" {place} ");
        let w = width(&place) as u16;
        if end + w + 2 < r.right() {
            put(buf, r.right() - w - 2, y, &place, w, dim());
        }
    }

    /// 示範時，在最上面說明接下來可以試什麼。
    fn coach(&self) -> Option<&'static str> {
        let all = &self.s.sessions;
        let some = |p: Pane| all.iter().any(|t| t.pane == p);
        // 走完一輪之後就不再說明
        if !self.s.demo || !all.iter().any(|t| t.group == 1) || all.iter().filter(|t| t.group == 1).count() < 2 {
            None
        } else if all.iter().any(|t| t.spent) {
            Some(tr("示範：額度用完了。點下面的「請同事接手」，把做到一半的工作交出去"))
        } else if some(Pane::NeedsYou) {
            Some(tr("示範：黃色那格在等你回答，點它下面的「執行」就會繼續"))
        } else if some(Pane::Working) {
            Some(tr("示範：兩個模擬的 agent 正在做同一件事，停下來問你時會變成黃色"))
        } else if all.iter().any(|t| t.changed > 0) {
            Some(tr("示範：都做完了。點下面的「看改動」比較兩份，挑一份合併"))
        } else {
            None
        }
    }

    /// 顯示用的路徑，家目錄寫成 `~`。
    pub(super) fn near(&self, dir: &str) -> String {
        sys::short(dir.as_ref(), &self.home)
    }

    /// 還沒有任何 agent：告訴人在哪個資料夾，點一下就能開始。
    pub(super) fn welcome(&mut self, buf: &mut Buffer, r: Rect) {
        let mut list: Vec<(String, Hit)> =
            self.s.agents.iter().map(|a| (a.name.clone(), Hit::Launch(a.id.clone()))).collect();
        let only_shell = self.s.agents.iter().all(|a| a.id == SHELL);
        let mut lines = vec![trf!("在 {} 開工", self.folder), String::new()];
        if self.s.agents.is_empty() {
            lines.push(tr("正在找這台電腦上有哪些 agent…").into());
        } else if only_shell {
            lines.push(tr("這台電腦上還沒找到 agent（Claude Code、Codex、Cursor、Gemini…）。").into());
            lines.push(tr("裝好之後會自動出現在這裡。也可以先開一個終端機，或自己填指令。").into());
            lines.push(String::new());
        }
        // 按鈕、空行、兩個補充的按鈕
        let y = middle(buf, Rect { height: r.height.saturating_sub(5), ..r }, &lines);
        let wide = r.width.saturating_sub(4).min(64);
        let mut rows: Vec<Vec<(String, Hit)>> = vec![Vec::new()];
        let mut used = 0;
        for one in list.drain(..) {
            let w = width(&one.0) as u16 + 4;
            if used + w > wide && used > 0 {
                rows.push(Vec::new());
                used = 0;
            }
            used += w;
            rows.last_mut().expect("至少有一列").push(one);
        }
        let mut y = y;
        let center = |b: &[(String, Hit)]| b.iter().map(|x| width(&x.0) as u16 + 4).sum::<u16>().saturating_sub(2);
        for row in &rows {
            let mut x = r.x + (r.width.saturating_sub(center(row))) / 2;
            for (text, hit) in row {
                x = self.button(buf, x, y, text, go(), hit.clone()) + 1;
            }
            y += 1;
        }
        let more = [(tr("先寫下工作，或交給好幾個 agent"), Hit::NewSession)];
        for (text, hit) in more {
            y += 1;
            let w = width(text) as u16 + 2;
            self.button(buf, r.x + (r.width.saturating_sub(w)) / 2, y, text, plain().fg(Color::Green), hit);
        }
    }

    /// 還沒加入團隊時的說明。
    pub(super) fn join(&mut self, buf: &mut Buffer, r: Rect) -> Option<Position> {
        let lines = [
            tr("現在是一個人用，功能都齊全。").to_string(),
            String::new(),
            tr("部門共用的電腦裝好 hub 之後，這裡會變成頻道、看板和核准，可以：").into(),
            tr("請同事的 agent 幫忙，用的是他的額度，專案和 skill 是你的").into(),
            tr("把用不完的額度捐出來，大家不用等同意就能用").into(),
            tr("看到誰在忙、誰有空，直接在這裡聊").into(),
            String::new(),
            tr("由管理員在那台電腦執行一次 deploy/install.sh，之後會自動連上。").into(),
            tr("想先看看樣子，執行 colla demo。").into(),
        ];
        middle(buf, r, &lines);
        None
    }

    // ------------------------------------------------------------ 操作

    pub(super) fn home_key(&mut self, k: &KeyEvent) {
        let n = self.s.sessions.len();
        if n == 0 {
            if matches!(k.code, KeyCode::Enter | KeyCode::Char('c')) {
                self.act(Hit::NewSession, Rect::default(), Position::default());
            }
            return;
        }
        let across = self.across(self.pane);
        let at = self.s.sessions.iter().position(|t| Some(t.id) == self.cur).unwrap_or(0);
        let to = match k.code {
            KeyCode::Left | KeyCode::Char('h') => at.saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l') => at + 1,
            KeyCode::Up | KeyCode::Char('k') => at.checked_sub(across).unwrap_or(at),
            KeyCode::Down | KeyCode::Char('j') => at + across,
            _ => at,
        };
        let t = self.s.sessions[to.min(n - 1)].clone();
        self.cur = Some(t.id);
        let hit = match k.code {
            KeyCode::Enter if t.pane == Pane::Exited => Hit::Again(t.id, !t.agent.resume.is_empty()),
            KeyCode::Enter => Hit::Tile(t.id),
            KeyCode::Char('y') if t.pane == Pane::NeedsYou => Hit::Press(t.id, Press::Yes),
            KeyCode::Char('n') if t.pane == Pane::NeedsYou => Hit::Press(t.id, Press::No),
            KeyCode::Char('v') => Hit::Review(Work::Session(t.id)),
            KeyCode::Char('x') => Hit::CloseSession(t.id),
            KeyCode::Char('c') => Hit::NewSession,
            _ => return,
        };
        self.act(hit, Rect::default(), Position::default());
    }

    /// 請同事的 agent 接著做。改到一半的檔案會一起帶過去。
    pub(super) fn hand_over(&mut self, id: u32) {
        let Some(t) = self.session(id).cloned() else { return };
        let top = t.tree.as_ref().map(|x| PathBuf::from(&x.root));
        let Some(top) = top.or_else(|| sys::repo_top(t.dir.as_ref()).map(Into::into)) else {
            return self.toast(tr("這個 agent 不是在 git repo 裡工作，沒辦法交給同事"));
        };
        let mine = |p: &&Project| sys::expand(&p.path, &self.home).canonicalize().ok() == top.canonicalize().ok();
        let Some(name) = self.s.projects.iter().find(mine).map(|p| p.name.clone()) else {
            self.show(Popup::project(&self.s, &self.home, Some(&top)));
            return self.toast(tr("先登記這個專案，同事才拿得到。登記之後再點一次「請同事接手」"));
        };
        let task = if t.task.is_empty() { t.name.clone() } else { t.task.clone() };
        let text = trf!(
            "{}\n\n我的 agent 做到一半，改好的部分都在這份專案裡。先看 git log 了解做到哪裡，再接著做完。\n最後輸出：可用 colla peek {} 查看。\n進度：{}\n驗收：請重跑交接單裡的 run，核對 expect。",
            task,
            id,
            t.task
        );
        let channel = if self.chan.is_empty() { LOBBY.into() } else { self.chan.clone() };
        self.show(Popup::dispatch(&self.s, channel, None, Mode::Edit, &text).taking_over(id, &name));
    }

    /// 開工單上預設的 agent：上次用的，不然就是設定檔裡的。
    pub(super) fn favourite(&self) -> Option<String> {
        let last = self.s.sessions.iter().max_by_key(|t| t.id).map(|t| t.agent.id.clone());
        let has = |id: &String| self.s.agents.iter().any(|a| a.id == *id);
        last.filter(has).or_else(|| {
            let mine = self.s.agents.iter().find(|a| a.command == self.s.command);
            mine.or(self.s.agents.first()).map(|a| a.id.clone())
        })
    }

    /// 已經有別的 agent 直接在這個資料夾裡改檔。
    pub(super) fn crowded(&self, dir: &str) -> bool {
        let at = sys::expand(dir, &self.home);
        let used = |t: &Session| t.tree.is_none() && t.pane != Pane::Exited && t.agent.id != SHELL && !t.only_usage();
        self.s.sessions.iter().any(|t| used(t) && at == std::path::Path::new(&t.dir))
    }

    /// 點一下就在目前的資料夾開始。
    pub(super) fn launch(&mut self, id: String) {
        let dir = self.folder.clone();
        let tree = id != SHELL && self.crowded(&dir) && sys::in_repo(&sys::expand(&dir, &self.home));
        self.begin(Start { agents: vec![id], dir, tree, ..Start::default() });
        if tree {
            self.toast(tr("這個資料夾已經有 agent 在用，所以開在獨立副本裡"));
        }
    }

    /// 說得出剩餘量的 agent。
    pub(super) fn gauges(&self) -> Vec<&Agent> {
        self.s.agents.iter().filter(|a| !a.usage.is_empty()).collect()
    }

    /// 打開自己的 agent，請它顯示剩餘量。用的是本人的登入，數字只出現在自己的畫面上。
    pub(super) fn gauge(&mut self, id: &str) {
        let Some(name) = self.gauges().into_iter().find(|a| a.id == id).map(|a| a.name.clone()) else { return };
        // 收掉上次看的那一個，數字才是最新的
        for t in self.s.sessions.iter().filter(|t| t.agent.id == id && t.only_usage()) {
            self.out.send(&ToLocal::Close { id: t.id, drop: false });
        }
        let (dir, name) = (self.folder.clone(), trf!("{} 剩餘量", name));
        self.begin(Start { agents: vec![id.into()], dir, name, usage: true, ..Start::default() });
    }

    /// 只有一個就直接看，好幾個就先選。
    pub(super) fn show_gauges(&mut self) {
        match self.gauges()[..] {
            [] => self.toast(tr("沒有找到說得出剩餘量的 agent")),
            [one] => {
                let id = one.id.clone();
                self.gauge(&id);
            }
            _ => {
                self.show_palette();
                if let Some(super::Popup::Palette(p)) = &mut self.popup {
                    p.insert(tr("剩餘量"));
                }
            }
        }
    }

    /// 送出開工單，回傳票號。
    pub(super) fn begin(&mut self, s: Start) -> u64 {
        self.ticket += 1;
        let (rows, cols) = self.room();
        self.out.send(&ToLocal::Start(Start { ticket: self.ticket, rows, cols, ..s }));
        self.ticket
    }

    /// 開工的結果：一個就直接進去，好幾個就在總覽看。
    pub(super) fn started(&mut self, ticket: u64, ids: &[u32], error: &str) {
        let back = self.sent.remove(&ticket);
        if !error.is_empty() {
            match back {
                Some(mut p) if self.popup.is_none() && ids.is_empty() => {
                    p.complain(error);
                    self.show(p);
                }
                _ => self.toast(error),
            }
        }
        if let Some(id) = ids.first() {
            self.cur = Some(*id);
            self.wanted = Some(*id);
            self.tab = if ids.len() == 1 { super::Tab::Agent } else { super::Tab::Home };
        }
    }

    pub(super) fn open_start(&mut self) {
        if self.s.agents.is_empty() {
            return self.toast(tr("還在找這台電腦上有哪些 agent，請稍等一下"));
        }
        let who = self.favourite();
        self.show(Popup::start(&self.s, &self.home, &self.folder, who.as_deref(), ""));
    }
}

/// 把 agent 問的答案變成按鈕。同意一次的和拒絕的排前面，放不下就縮短，再放不下就少幾個。
pub(super) fn answers(t: &Session, room: u16) -> Vec<(String, Style, Hit)> {
    let order = |m: Means| match m {
        Means::Yes => 0,
        Means::No => 1,
        Means::Other | Means::Always => 2,
    };
    let mut all = t.choices.clone();
    all.sort_by_key(|c| order(c.means));
    // 縮短之後可能長得一樣，所以加上畫面上的編號
    let name = |c: &Choice, most: usize| {
        if width(&c.text) <= most {
            c.text.clone()
        } else {
            cut(&format!("{} {}", c.key, c.text), most)
        }
    };
    let need = |all: &[Choice], most: usize| all.iter().map(|c| width(&name(c, most)) + 3).sum::<usize>();
    let room = usize::from(room) + 1;
    let mut most = 40;
    while most > 12 && need(&all, most) > room {
        most -= 1;
    }
    while all.len() > 1 && need(&all, most) > room {
        all.pop();
    }
    let look = |m: Means| match m {
        Means::Yes | Means::Other => go(),
        Means::No => stop(),
        // 以後都不再問的，要看得出不一樣
        Means::Always => plain().fg(Color::LightYellow),
    };
    all.into_iter().map(|c| (name(&c, most), look(c.means), Hit::Choose(t.id, c))).collect()
}

fn frame(buf: &mut Buffer, r: Rect, style: Style) {
    let bar = "─".repeat(usize::from(r.width) - 2);
    put(buf, r.x, r.y, &format!("┌{bar}┐"), r.width, style);
    put(buf, r.x, r.bottom() - 1, &format!("└{bar}┘"), r.width, style);
    for y in r.y + 1..r.bottom() - 1 {
        put(buf, r.x, y, "│", 1, style);
        put(buf, r.right() - 1, y, "│", 1, style);
    }
}
