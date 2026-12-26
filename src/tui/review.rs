//! 看改動：檔案清單、彩色的差異，以及合併。

use std::collections::BTreeSet;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use super::dialog::{Act, Popup};
use super::mouse::{Hit, List};
use super::text::{cut, pad, width, wrap};
use super::theme::{ADDED, REMOVED};
use super::ui::{bold, chosen, dim, flow, go, plain, put, stop, vline, Line};
use super::{App, Tab};
use crate::lang::{list, tr, trf};
use crate::proto::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    File,
    Hunk,
    Add,
    Del,
    Same,
    Note,
}

/// 差異裡的一行。
struct Row {
    kind: Kind,
    text: String,
    /// 在新檔案裡的行號，刪掉的行則是舊檔案裡的
    at: u32,
    file: usize,
}

pub struct Review {
    pub of: Work,
    /// 還沒收到時是 `None`
    diff: Option<Diff>,
    rows: Vec<Row>,
    /// 從第幾行開始顯示
    pub back: usize,
    /// 內容更新後，要停在差異的第幾行
    hold: Option<usize>,
    busy: bool,
    /// 沒有合併成功的原因
    note: String,
    clash: Vec<String>,
    laid: Laid,
}

/// 依寬度折好的行。寬度改變才重算。
#[derive(Default)]
struct Laid {
    wide: usize,
    lines: Vec<Line>,
    /// 每一行對應到差異的第幾行
    from: Vec<usize>,
    /// 每個檔案從第幾行開始
    files: Vec<usize>,
}

/// 依照 hunk 開頭寫的行數來讀，才不會把刪掉的「-- 註解」誤認成檔頭。
fn parse(d: &Diff) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let (mut old, mut new, mut dels, mut adds) = (0u32, 0u32, 0u32, 0u32);
    let mut file = None;
    for l in d.text.lines() {
        let l = l.strip_suffix('\r').unwrap_or(l);
        let at = file.unwrap_or(0);
        let mut push = |kind, text: &str, n| out.push(Row { kind, text: text.replace('\t', "    "), at: n, file: at });
        if dels > 0 || adds > 0 {
            match l.as_bytes().first() {
                Some(b'+') => {
                    push(Kind::Add, &l[1..], new);
                    (new, adds) = (new + 1, adds.saturating_sub(1));
                }
                Some(b'-') => {
                    push(Kind::Del, &l[1..], old);
                    (old, dels) = (old + 1, dels.saturating_sub(1));
                }
                Some(b'\\') => push(Kind::Note, tr("（檔尾沒有換行）"), 0),
                _ => {
                    push(Kind::Same, l.get(1..).unwrap_or(""), new);
                    (old, new) = (old + 1, new + 1);
                    (dels, adds) = (dels.saturating_sub(1), adds.saturating_sub(1));
                }
            }
        } else if l.starts_with("diff --git ") {
            let i = file.map_or(0, |i| i + 1);
            file = Some(i);
            let name = d.files.get(i).map_or(l, |f| f.path.as_str());
            out.push(Row { kind: Kind::File, text: name.into(), at: 0, file: i });
        } else if let Some(h) = l.strip_prefix("@@ -") {
            // 例如 `12,7 +12,9 @@ void uart_init()`
            let mut parts = h.split(' ');
            let range = |s: Option<&str>| {
                let s = s.unwrap_or("").trim_start_matches('+');
                let (a, n) = s.split_once(',').unwrap_or((s, "1"));
                (a.parse().unwrap_or(0), n.parse().unwrap_or(0))
            };
            ((old, dels), (new, adds)) = (range(parts.next()), range(parts.next()));
            push(Kind::Hunk, h.split_once("@@").map_or("", |x| x.1.trim()), new);
        } else if l.starts_with("Binary files ") {
            push(Kind::Note, tr("（不是文字檔，看不到內容）"), 0);
        } else if l.starts_with("deleted file") {
            push(Kind::Note, tr("（整個檔案刪掉了）"), 0);
        } else if l.starts_with("new file") {
            push(Kind::Note, tr("（新檔案）"), 0);
        } else if l.starts_with('\\') {
            push(Kind::Note, tr("（檔尾沒有換行）"), 0);
        }
    }
    out
}

fn look(k: Kind) -> Style {
    match k {
        Kind::File => chosen(),
        Kind::Hunk => plain().fg(Color::Cyan),
        Kind::Add => plain().fg(Color::Green).bg(ADDED),
        Kind::Del => plain().fg(Color::Red).bg(REMOVED),
        Kind::Same => plain(),
        Kind::Note => dim(),
    }
}

impl Laid {
    fn new(rows: &[Row], files: &[Changed], wide: usize) -> Self {
        let mut out = Self { wide, ..Self::default() };
        for (i, r) in rows.iter().enumerate() {
            let style = look(r.kind);
            let one = |s: String, style| Line { cells: vec![(s, style)], more: false, who: None };
            let mut add = |l: Line| {
                out.lines.push(l);
                out.from.push(i);
            };
            match r.kind {
                Kind::File => {
                    if i > 0 {
                        add(one(String::new(), plain()));
                    }
                    let n = files.get(r.file).map_or_else(String::new, |f| format!("  +{} −{}", f.add, f.del));
                    let name = cut(&r.text, wide.saturating_sub(width(&n) + 2));
                    add(one(pad(&format!(" {name}{n}"), wide), style));
                    out.files.push(out.lines.len() - 1);
                }
                // 檔案開頭的那一段，前面沒有省略任何東西
                Kind::Hunk if r.at <= 1 => {}
                Kind::Hunk => add(one(cut(&format!("⋯ {}", r.text), wide), style)),
                Kind::Note => add(one(format!("  {}", r.text), style)),
                _ => {
                    let sign = match r.kind {
                        Kind::Add => "+",
                        Kind::Del => "-",
                        _ => " ",
                    };
                    let body = wrap(&r.text, wide.saturating_sub(7).max(10));
                    for (k, s) in body.into_iter().enumerate() {
                        let at = if k == 0 { format!("{:>5}", r.at) } else { "     ".into() };
                        let sign = if k == 0 { sign } else { " " };
                        // 底色要鋪滿整列
                        let s = if r.kind == Kind::Same { s } else { pad(&s, wide.saturating_sub(6)) };
                        let cells = vec![(at, dim()), (sign.into(), style), (s, style)];
                        add(Line { cells, more: k > 0, who: None });
                    }
                }
            }
        }
        out
    }
}

impl Review {
    pub fn new(of: Work) -> Self {
        Self {
            of,
            diff: None,
            rows: Vec::new(),
            back: 0,
            hold: None,
            busy: false,
            note: String::new(),
            clash: Vec::new(),
            laid: Laid::default(),
        }
    }

    /// 目前看到第幾個檔案。
    fn file(&self) -> usize {
        self.laid.files.iter().rposition(|at| *at <= self.back).unwrap_or(0)
    }

    fn jump(&mut self, i: usize) {
        if let Some(at) = self.laid.files.get(i) {
            self.back = *at;
        }
    }

    /// 換成新的內容。正在看的那一行還在的話，畫面不要跳動。
    fn renew(&mut self, diff: Diff) {
        let path = |d: &Diff, r: &Row| d.files.get(r.file).map(|f| f.path.clone());
        let now = self.laid.from.get(self.back).and_then(|i| self.rows.get(*i));
        let spot = now.zip(self.diff.as_ref()).and_then(|(r, d)| Some((path(d, r)?, r.at)));
        self.rows = parse(&diff);
        self.hold = spot.filter(|_| self.back > 0).and_then(|(name, at)| {
            let same = |r: &&Row| path(&diff, r).as_ref() == Some(&name);
            let near = |(i, r): (usize, &Row)| same(&r).then_some((r.at.abs_diff(at), i));
            self.rows.iter().enumerate().filter_map(near).min().map(|x| x.1)
        });
        (self.diff, self.laid) = (Some(diff), Laid::default());
    }

    pub fn complain(&mut self, why: &str) {
        (self.busy, self.note) = (false, why.into());
    }
}

impl App {
    /// 打開「看改動」。從工作內容打開時，關掉會回到工作內容。
    pub(super) fn review(&mut self, of: Work) {
        let p = Popup::Review(Box::new(Review::new(of)));
        if matches!(self.popup, Some(Popup::Job(_))) {
            self.over(p);
        } else {
            self.show(p);
        }
        self.out.send(&ToLocal::Diff { of });
    }

    fn reviewing(&mut self, of: Work) -> Option<&mut Review> {
        match &mut self.popup {
            Some(Popup::Review(v)) if v.of == of => Some(v),
            _ => None,
        }
    }

    pub(super) fn got_diff(&mut self, of: Work, diff: Diff) {
        if let Some(v) = self.reviewing(of) {
            v.renew(diff);
        }
    }

    pub(super) fn got_merged(&mut self, of: Work, m: &Merged) {
        if !m.ok {
            let list = if m.conflicts.is_empty() { String::new() } else { trf!("：{}", list(&m.conflicts)) };
            let text = format!("{}{list}", m.text);
            match self.reviewing(of) {
                Some(v) => {
                    v.complain(&text);
                    v.clash.clone_from(&m.conflicts);
                }
                None => self.toast(text),
            }
            return;
        }
        if self.reviewing(of).is_some() {
            self.back();
        }
        self.say(tr("合併好了"));
        self.toast(m.text.clone());
        let Work::Session(id) = of else { return };
        let Some(t) = self.session(id).cloned() else { return };
        let rest = self.s.sessions.iter().filter(|x| t.group > 0 && x.group == t.group && x.id != id).count();
        if rest > 0 && self.popup.is_none() {
            let text = trf!("{}。另外 {} 份同樣的工作要收掉嗎？", m.text, rest);
            let act = |drop| Act::Rest { group: t.group, not: id, drop };
            let options = vec![(tr("收掉，改動留在 branch").into(), act(false)), (tr("丟掉").into(), act(true))];
            self.show(Popup::Confirm { text, options, no: tr("先留著") });
        }
    }

    pub(super) fn merge(&mut self, of: Work, close: bool) {
        if let Work::Session(id) = of {
            if self.session(id).is_some_and(|t| t.pane == Pane::Working) {
                let text = tr("它還在做事。現在合併，只會合併到目前為止的改動。");
                let options = vec![(tr("照樣合併").into(), Act::Merge { of, close })];
                return self.over(Popup::Confirm { text: text.into(), options, no: tr("再等等") });
            }
        }
        self.merge_now(of, close);
    }

    pub(super) fn merge_now(&mut self, of: Work, close: bool) {
        if let Some(v) = self.reviewing(of) {
            (v.busy, v.note) = (true, String::new());
            v.clash.clear();
        }
        self.out.send(&ToLocal::Merge { of, close });
    }

    /// 請 agent 自己把衝突解掉。
    fn untangle(&mut self) {
        let Some(Popup::Review(v)) = &self.popup else { return };
        let onto = v.diff.as_ref().and_then(|d| d.onto.clone()).unwrap_or_default();
        let files = list(&v.clash);
        match v.of {
            Work::Session(id) => {
                let text = trf!(
                    "請把 {} 合併到目前的 branch（git merge {}），解決衝突後 commit。有衝突的檔案：{}",
                    onto,
                    onto,
                    files
                );
                if let Err(e) = self.tell_agent(id, text) {
                    if let Some(Popup::Review(v)) = &mut self.popup {
                        v.complain(&e);
                    }
                    return;
                }
                self.dismiss();
                (self.cur, self.tab) = (Some(id), Tab::Agent);
            }
            Work::Job(id) => {
                let text = trf!("把 colla/{} 合併到 {}，解決衝突後 commit。有衝突的檔案：{}", id, onto, files);
                let repo = self.job(id).and_then(|j| j.repo.clone());
                let dir = self.s.projects.iter().find(|p| Some(&p.name) == repo.as_ref()).map(|p| p.path.clone());
                let folder = dir.unwrap_or_else(|| self.folder.clone());
                self.show(Popup::start(&self.s, &self.home, &folder, None, &text));
            }
        }
    }

    /// 對 agent 說話。它正在等回答時，打進去的字會被當成答案，所以先擋下來。
    pub(super) fn tell_agent(&mut self, id: u32, text: String) -> Result<(), String> {
        let t = self.session(id).ok_or(tr("這個 agent 已經收掉了"))?;
        match t.pane {
            Pane::NeedsYou => Err(tr("它正在等你回答問題，先回答完再跟它說").into()),
            Pane::Exited => Err(tr("它已經結束了，先接續或重新開始").into()),
            _ => {
                let line = trf!("已經告訴「{}」", t.name);
                self.out.send(&ToLocal::Tell { id, text });
                self.toast(line);
                Ok(())
            }
        }
    }

    pub(super) fn review_action(&mut self, hit: Hit) {
        let Some(Popup::Review(v)) = &mut self.popup else { return };
        let of = v.of;
        match hit {
            Hit::File(i) => v.jump(i),
            Hit::Merge(close) if !v.busy => self.merge(of, close),
            Hit::Fix => self.untangle(),
            Hit::Seen => {
                if let Work::Session(id) = of {
                    self.out.send(&ToLocal::Seen { id });
                    self.back();
                    self.toast(tr("之後只會列出新的改動"));
                }
            }
            Hit::Drop => {
                if let Work::Session(id) = of {
                    let name = self.session(id).map_or_else(String::new, |t| t.name.clone());
                    let text = trf!("要丟掉「{}」的改動嗎？丟掉之後救不回來。", name);
                    let options = vec![(tr("丟掉改動").into(), Act::Close { id, drop: true })];
                    self.over(Popup::Confirm { text, options, no: tr("不要") });
                }
            }
            Hit::Tell(row) => {
                let Work::Session(id) = of else { return };
                let place = row.and_then(|i| {
                    let r = v.rows.get(*v.laid.from.get(i)?)?;
                    let path = &v.diff.as_ref()?.files.get(r.file)?.path;
                    // 改名的檔案用新的名稱
                    let path = path.rsplit(" → ").next()?;
                    Some(match r.kind {
                        Kind::Add | Kind::Same => format!("{path}:{}\n> {}", r.at, r.text.trim()),
                        Kind::Del => trf!("{}（刪掉的這一行）\n> {}", path, r.text.trim()),
                        _ => path.to_string(),
                    })
                });
                let name = self.session(id).map_or_else(String::new, |t| t.name.clone());
                self.over(Popup::tell(id, &name, place));
            }
            _ => {}
        }
    }

    pub(super) fn review_key(&mut self, k: &KeyEvent) {
        let Some(Popup::Review(v)) = &mut self.popup else { return };
        let (file, of) = (v.file(), v.of);
        let tree = v.diff.as_ref().is_some_and(|d| d.onto.is_some() && !d.files.is_empty());
        let mine = matches!(of, Work::Session(_));
        let seen = mine && v.diff.as_ref().is_some_and(|d| d.onto.is_none() && !d.files.is_empty());
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => v.back = v.back.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => v.back += 1,
            KeyCode::PageUp => v.back = v.back.saturating_sub(10),
            KeyCode::PageDown | KeyCode::Char(' ') => v.back += 10,
            KeyCode::Right | KeyCode::Char('l') => v.jump(file + 1),
            // 正好停在開頭時才跳到前一個
            KeyCode::Left | KeyCode::Char('h') => {
                let top = v.laid.files.get(file).is_some_and(|at| *at == v.back);
                v.jump(if top { file.saturating_sub(1) } else { file });
            }
            KeyCode::Tab => self.next_candidate(),
            KeyCode::Char('m') if tree => self.review_action(Hit::Merge(mine)),
            KeyCode::Char('t') if mine => self.review_action(Hit::Tell(None)),
            KeyCode::Char('x') if tree && mine => self.review_action(Hit::Drop),
            KeyCode::Char('s') if seen => self.review_action(Hit::Seen),
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => self.back(),
            _ => {}
        }
    }

    /// 同一件工作的其他幾份。
    fn candidates(&self, of: Work) -> Vec<Session> {
        let Work::Session(id) = of else { return Vec::new() };
        let group = self.session(id).map_or(0, |t| t.group);
        let all: Vec<Session> = self.s.sessions.iter().filter(|t| group > 0 && t.group == group).cloned().collect();
        if all.len() > 1 {
            all
        } else {
            Vec::new()
        }
    }

    fn next_candidate(&mut self) {
        let Some(Popup::Review(v)) = &self.popup else { return };
        let of = v.of;
        let all = self.candidates(of);
        if let Some(i) = all.iter().position(|t| Work::Session(t.id) == of) {
            self.review(Work::Session(all[(i + 1) % all.len()].id));
        }
    }

    pub(super) fn review_window(&mut self, buf: &mut Buffer, all: Rect, v: &mut Review) {
        let (name, tree) = match v.of {
            Work::Session(id) => match self.session(id) {
                Some(t) => (t.name.clone(), t.tree.clone()),
                None => (tr("已經收掉了").into(), None),
            },
            Work::Job(id) => (self.job(id).map_or_else(String::new, |j| format!("#{id} {}", j.title)), None),
        };
        let title = match (&tree, &v.diff) {
            (Some(t), _) => trf!("看改動：{}　{} → {}", name, t.branch, t.onto),
            (None, Some(Diff { onto: Some(onto), .. })) => trf!("看改動：{}　→ {}", name, onto),
            _ => trf!("看改動：{}", name),
        };
        let mut r = self.window(buf, all, (all.width - 4).min(156), all.height - 4, &title, true);
        let foot = r.bottom() - 1;
        self.review_buttons(buf, Rect { y: foot, height: 1, ..r }, v);
        r.height -= 1;

        // 同一件工作有好幾份時，可以換著看
        let rivals = self.candidates(v.of);
        if !rivals.is_empty() {
            let one = |t: &Session| {
                let on = Work::Session(t.id) == v.of;
                let state = if t.pane == Pane::Working { tr("還在做").into() } else { trf!("{} 檔", t.changed) };
                let style = if on { chosen() } else { go() };
                (format!(" {} {state} ", t.agent.name), style, Hit::Review(Work::Session(t.id)))
            };
            let items: Vec<_> = rivals.iter().map(one).collect();
            let now = rivals.iter().position(|t| Work::Session(t.id) == v.of).unwrap_or(0);
            self.strip(buf, Rect { height: 1, ..r }, &items, now);
            r = Rect { y: r.y + 1, height: r.height - 1, ..r };
        }
        for l in wrap(&v.note, r.width.into()).iter().filter(|l| !l.is_empty()).rev() {
            r.height -= 1;
            put(buf, r.x, r.bottom(), l, r.width, plain().fg(Color::Yellow));
        }
        let Some(d) = &v.diff else {
            put(buf, r.x, r.y, tr("讀取中…"), r.width, dim());
            return;
        };
        if d.files.is_empty() || !d.error.is_empty() {
            let text = if d.error.is_empty() { tr("目前沒有改動。") } else { &d.error };
            for (i, l) in wrap(text, r.width.into()).iter().take(r.height.into()).enumerate() {
                put(buf, r.x, r.y + i as u16, l, r.width, plain());
            }
            return;
        }
        if r.width >= 96 && d.files.len() > 1 {
            let side = 32;
            self.files(buf, Rect { width: side - 1, ..r }, d, v.file());
            vline(buf, r.x + side - 1, r.y, r.height);
            r = Rect { x: r.x + side + 1, width: r.width - side - 1, ..r };
        } else if d.files.len() > 1 && r.height > 6 {
            let mark = |i: usize| if i == v.file() { chosen() } else { go() };
            let name = |p: &str| cut(p.rsplit('/').next().unwrap_or(p), 20);
            let one = |(i, f): (usize, &Changed)| (format!(" {} ", name(&f.path)), mark(i), Hit::File(i));
            let items: Vec<_> = d.files.iter().enumerate().map(one).collect();
            self.strip(buf, Rect { height: 1, ..r }, &items, v.file());
            r = Rect { y: r.y + 1, height: r.height - 1, ..r };
        }
        if v.laid.wide != usize::from(r.width) {
            // 寬度改變後，仍然停在同一行
            let here = v.hold.take().or_else(|| v.laid.from.get(v.back).copied());
            v.laid = Laid::new(&v.rows, &d.files, r.width.into());
            if d.more {
                v.laid.lines.extend(flow(
                    tr("（後面還有，太長了沒有顯示。可以在終端機用 git diff 看）"),
                    r.width.into(),
                    dim(),
                ));
            }
            if let Some(i) = here {
                v.back = v.laid.from.iter().position(|x| *x == i).unwrap_or(0);
            }
        }
        let h = usize::from(r.height);
        v.back = v.back.min(v.laid.lines.len().saturating_sub(h));
        self.text(buf, r, &v.laid.lines, v.back, 0);
        if matches!(v.of, Work::Session(_)) {
            for dy in 0..h.min(v.laid.from.len().saturating_sub(v.back)) {
                let at = Rect::new(r.x, r.y + dy as u16, r.width, 1);
                self.hits.push((at, Hit::Tell(Some(v.back + dy))));
            }
        }
        let left = v.laid.lines.len().saturating_sub(v.back + h);
        self.below(buf, Rect { height: foot + 1 - r.y, ..r }, left);
    }

    /// 左邊的檔案清單。
    fn files(&mut self, buf: &mut Buffer, r: Rect, d: &Diff, now: usize) {
        let (y, show) = self.list(buf, r, List::Files, d.files.len(), now, 1);
        for (dy, i) in show.enumerate() {
            let (f, y) = (&d.files[i], y + dy as u16);
            let n = format!("+{} −{}", f.add, f.del);
            let style = if i == now { chosen() } else { plain() };
            let room = usize::from(r.width).saturating_sub(width(&n) + 2);
            // 太長時留下檔名，省略前面的資料夾
            let mut name = f.path.clone();
            while width(&name) > room && name.contains('/') {
                name = name.split_once('/').map_or_else(String::new, |x| x.1.into());
            }
            put(buf, r.x, y, &pad(&name, room + 1), r.width, style);
            put(buf, r.x + room as u16 + 1, y, &n, r.width, if i == now { style } else { dim() });
            self.hits.push((Rect::new(r.x, y, r.width, 1), Hit::File(i)));
        }
    }

    fn review_buttons(&mut self, buf: &mut Buffer, r: Rect, v: &Review) {
        let mut list: Vec<(char, &str, Style, Hit)> = Vec::new();
        let some = v.diff.as_ref().is_some_and(|d| !d.files.is_empty());
        let tree = v.diff.as_ref().is_some_and(|d| d.onto.is_some());
        let mine = matches!(v.of, Work::Session(_));
        if v.busy {
            put(buf, r.x, r.y, tr("合併中…"), r.width, bold());
            return;
        }
        if !v.clash.is_empty() {
            list.push(('\0', tr("請 agent 解決"), go(), Hit::Fix));
        }
        if some && tree {
            list.push(('m', if mine { tr("合併並收掉") } else { tr("合併") }, go(), Hit::Merge(mine)));
            if mine && v.clash.is_empty() {
                list.push(('\0', tr("只合併"), go(), Hit::Merge(false)));
            }
        }
        if some && !tree && mine {
            list.push(('s', tr("看過了"), go(), Hit::Seen));
        }
        if mine {
            list.push(('t', tr("對它說"), go(), Hit::Tell(None)));
        }
        if some && tree && mine {
            list.push(('x', tr("丟掉"), stop(), Hit::Drop));
        }
        list.push(('\0', tr("關閉"), bold(), Hit::Close));
        self.row(buf, r, &list);
    }

    /// 收掉同一組裡的其他幾份。
    pub(super) fn close_rest(&mut self, group: u32, not: u32, drop: bool) {
        let ids: BTreeSet<u32> =
            self.s.sessions.iter().filter(|t| t.group == group && t.id != not).map(|t| t.id).collect();
        for id in ids {
            self.out.send(&ToLocal::Close { id, drop });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diff() -> Diff {
        let text = "\
diff --git a/src/uart.c b/src/uart.c
index 1..2 100644
--- a/src/uart.c
+++ b/src/uart.c
@@ -3,4 +3,5 @@ void uart_init(uart_t *u)
 {
--- 舊的註解
+\tu->rto = UART_RTO;
+    u->baud = baud;
     return;
 }
diff --git a/logo.png b/logo.png
new file mode 100644
index 0..1
Binary files /dev/null and b/logo.png differ
diff --git a/a.md b/a.md
@@ -1 +1 @@
-一
\\ No newline at end of file
+二
\\ No newline at end of file
";
        let file = |p: &str, add, del| Changed { path: p.into(), add, del };
        let files = vec![file("src/uart.c", 2, 1), file("logo.png", 0, 0), file("a.md", 1, 1)];
        Diff { files, text: text.into(), onto: Some("main".into()), ..Diff::default() }
    }

    #[test]
    fn lines_know_their_numbers_and_files() {
        let rows = parse(&diff());
        let find = |s: &str| rows.iter().find(|r| r.text.contains(s)).unwrap();
        assert_eq!((find("舊的註解").kind, find("舊的註解").at), (Kind::Del, 4), "刪掉的 -- 不是檔頭");
        assert_eq!((find("UART_RTO").kind, find("UART_RTO").at), (Kind::Add, 4));
        assert!(find("UART_RTO").text.starts_with("    u->"), "tab 換成空白");
        assert_eq!((find("return;").kind, find("return;").at), (Kind::Same, 6));
        assert_eq!((find("二").file, find("二").at), (2, 1));
        assert_eq!(rows.iter().filter(|r| r.kind == Kind::File).count(), 3);
        assert_eq!(find("不是文字檔").file, 1);
    }

    #[test]
    fn long_lines_fold_and_files_can_be_found() {
        let d = diff();
        let rows = parse(&d);
        let l = Laid::new(&rows, &d.files, 24);
        assert_eq!(l.lines.len(), l.from.len());
        assert_eq!(l.files.len(), 3);
        for (i, at) in l.files.iter().enumerate() {
            assert_eq!((rows[l.from[*at]].kind, rows[l.from[*at]].file), (Kind::File, i));
        }
        assert!(l.lines.iter().any(|x| x.more), "太長的行要折行");
        let mut v = Review { diff: Some(d), rows, laid: l, ..Review::new(Work::Job(1)) };
        v.jump(1);
        assert_eq!(v.file(), 1);
        v.jump(9);
        assert_eq!(v.file(), 1, "沒有的檔案不動");
    }

    #[test]
    fn new_content_does_not_move_what_is_being_read() {
        let mut v = Review::new(Work::Job(1));
        v.renew(diff());
        assert_eq!(v.hold, None, "第一次從頭看");
        v.laid = Laid::new(&v.rows, &v.diff.as_ref().unwrap().files, 60);
        v.back = v.laid.lines.iter().position(|l| l.cells.iter().any(|c| c.0.contains("return;"))).unwrap();
        // 前面多了一個檔案
        let mut d = diff();
        d.files.insert(0, Changed { path: "0.md".into(), add: 1, del: 0 });
        d.text = format!("diff --git a/0.md b/0.md\n@@ -0,0 +1 @@\n+新的\n{}", d.text);
        v.renew(d);
        assert_eq!(v.rows[v.hold.unwrap()].text.trim(), "return;");
    }
}
