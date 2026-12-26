//! 填寫用的表單。滑鼠可以點每個欄位與選項；鍵盤用 Tab 換欄位、左右選擇、Ctrl+S 送出。

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};

use super::text::{pad, width, wrap, Input};
use crate::lang::{tr, trf};

pub enum Kind {
    Line(Input),
    Area(Input),
    Pick { options: Vec<String>, at: usize },
    Many { options: Vec<String>, on: Vec<bool>, at: usize },
}

pub struct Field {
    pub label: &'static str,
    /// 選到這個欄位時顯示的說明
    pub help: &'static str,
    pub kind: Kind,
}

pub struct Form {
    pub title: String,
    pub fields: Vec<Field>,
    /// 選到的欄位。等於欄位數量時代表 [送出]
    pub at: usize,
    pub error: String,
    pub submit: &'static str,
    /// 正在用滑鼠。選單不必另外標出鍵盤指著的選項
    pub mouse: bool,
    /// 在這個欄位按 Enter 就送出，換行改用 Alt+Enter
    pub quick: Option<usize>,
    menu: Option<Menu>,
}

/// 打開的選單。
struct Menu {
    /// 正指著第幾個選項
    now: usize,
    /// 從第幾個開始顯示、顯示幾個。畫的時候會調整
    from: usize,
    show: usize,
}

/// 表單裡可以點的地方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Field(usize),
    /// 打開的選單裡的選項
    Option(usize),
    /// 選單往上或往下翻，true 是往下
    Page(bool),
    Send,
    Cancel,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Stay,
    /// 選項改變了，其他欄位可能要跟著更新
    Changed,
    Send,
    Leave,
}

const LABEL: u16 = 12;
/// 選單一次最多顯示幾項
const MENU: usize = 8;

pub fn line(label: &'static str, help: &'static str, value: &str) -> Field {
    Field { label, help, kind: Kind::Line(Input::new(value, false)) }
}

pub fn area(label: &'static str, help: &'static str, value: &str) -> Field {
    Field { label, help, kind: Kind::Area(Input::new(value, true)) }
}

pub fn pick(label: &'static str, help: &'static str, options: Vec<String>, at: usize) -> Field {
    Field { label, help, kind: Kind::Pick { options, at } }
}

pub fn many(label: &'static str, help: &'static str, options: Vec<String>, ticked: &[String]) -> Field {
    let on = options.iter().map(|o| ticked.contains(o)).collect();
    Field { label, help, kind: Kind::Many { options, on, at: 0 } }
}

impl Form {
    pub fn new(title: impl Into<String>, submit: &'static str, fields: Vec<Field>) -> Self {
        let title = title.into();
        Self { title, fields, at: 0, error: String::new(), submit, mouse: false, quick: None, menu: None }
    }

    pub fn text(&self, i: usize) -> String {
        match &self.fields[i].kind {
            Kind::Line(t) | Kind::Area(t) => t.value().trim().to_string(),
            _ => String::new(),
        }
    }

    pub fn picked(&self, i: usize) -> usize {
        match &self.fields[i].kind {
            Kind::Pick { at, .. } => *at,
            _ => 0,
        }
    }

    pub fn ticked(&self, i: usize) -> Vec<String> {
        match &self.fields[i].kind {
            Kind::Many { options, on, .. } => {
                options.iter().zip(on).filter(|(_, on)| **on).map(|(o, _)| o.clone()).collect()
            }
            _ => Vec::new(),
        }
    }

    /// 勾選了第幾個選項。
    pub fn marks(&self, i: usize) -> Vec<usize> {
        match &self.fields[i].kind {
            Kind::Many { on, .. } => (0..on.len()).filter(|k| on[*k]).collect(),
            _ => Vec::new(),
        }
    }

    /// 這個欄位可以打字。
    pub fn takes_text(&self, i: usize) -> bool {
        matches!(self.fields[i].kind, Kind::Line(_) | Kind::Area(_))
    }

    /// 換掉單行欄位的內容。
    pub fn fill(&mut self, i: usize, value: &str) {
        self.fields[i].kind = Kind::Line(Input::new(value, false));
    }

    /// 換掉單選的選項。
    pub fn set_pick(&mut self, i: usize, options: Vec<String>, at: usize) {
        self.fields[i].kind = Kind::Pick { options, at };
    }

    /// 換掉複選的選項，仍然存在的保持勾選。
    pub fn set_options(&mut self, i: usize, new: Vec<String>) {
        let old = self.ticked(i);
        if let Kind::Many { options, on, at } = &mut self.fields[i].kind {
            *on = new.iter().map(|o| old.contains(o)).collect();
            (*options, *at) = (new, 0);
        }
    }

    fn step(&mut self, by: isize) {
        let n = self.fields.len() + 1;
        loop {
            self.at = (self.at + n).wrapping_add_signed(by) % n;
            // 沒有選項的欄位直接跳過
            let empty = |f: &Field| matches!(&f.kind, Kind::Many { options, .. } if options.is_empty());
            if !self.fields.get(self.at).is_some_and(empty) {
                break;
            }
        }
    }

    pub fn paste(&mut self, s: &str) {
        self.focus_text();
        if let Some(Kind::Line(t) | Kind::Area(t)) = self.fields.get_mut(self.at).map(|f| &mut f.kind) {
            t.insert(s);
        }
    }

    /// 選到的欄位是單選時，它有幾個選項、目前選哪一個。
    fn choice(&self) -> Option<(usize, usize)> {
        match self.fields.get(self.at).map(|f| &f.kind) {
            Some(Kind::Pick { options, at }) if options.len() > 1 => Some((options.len(), *at)),
            _ => None,
        }
    }

    fn choose(&mut self, i: usize) -> Step {
        self.menu = None;
        if let Some(Kind::Pick { at, .. }) = self.fields.get_mut(self.at).map(|f| &mut f.kind) {
            *at = i;
        }
        Step::Changed
    }

    fn menu_key(&mut self, k: &KeyEvent) -> Step {
        let last = self.choice().map_or(0, |c| c.0 - 1);
        let Some(m) = &mut self.menu else { return Step::Stay };
        match k.code {
            KeyCode::Up => m.now = m.now.saturating_sub(1),
            KeyCode::Down => m.now = (m.now + 1).min(last),
            KeyCode::PageUp => m.now = m.now.saturating_sub(MENU),
            KeyCode::PageDown => m.now = (m.now + MENU).min(last),
            KeyCode::Enter | KeyCode::Char(' ') => {
                let i = m.now;
                return self.choose(i);
            }
            KeyCode::Esc | KeyCode::Tab | KeyCode::BackTab => self.menu = None,
            _ => {}
        }
        Step::Stay
    }

    fn open_menu(&mut self) {
        self.menu = self.choice().map(|(_, at)| Menu { now: at, from: at.saturating_sub(MENU / 2), show: MENU });
    }

    /// 捲動選單。指著的選項跟著留在看得到的範圍裡。
    fn slide(&mut self, by: isize) {
        let n = self.choice().map_or(0, |c| c.0);
        if let Some(m) = &mut self.menu {
            m.from = m.from.saturating_add_signed(by).min(n.saturating_sub(m.show));
            m.now = m.now.clamp(m.from, m.from + m.show.max(1) - 1);
        }
    }

    /// 滾輪：選單打開時捲動選單，否則移動內容裡的游標。
    pub fn wheel(&mut self, down: bool) {
        if self.menu.is_some() {
            return self.slide(if down { 2 } else { -2 });
        }
        if let Some(Kind::Area(t)) = self.fields.get_mut(self.at).map(|f| &mut f.kind) {
            t.key(&KeyEvent::new(if down { KeyCode::Down } else { KeyCode::Up }, KeyModifiers::NONE));
        }
    }

    pub fn key(&mut self, k: &KeyEvent) -> Step {
        if self.menu.is_some() {
            return self.menu_key(k);
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('s') {
            return Step::Send;
        }
        if k.code == KeyCode::Enter && k.modifiers.is_empty() && self.quick == Some(self.at) {
            return Step::Send;
        }
        // 點過選項之後直接打字，就是要寫內容，不要讓字不見
        let plain = k.modifiers.is_empty() || k.modifiers == KeyModifiers::SHIFT;
        if matches!(k.code, KeyCode::Char(c) if c != ' ') && plain {
            self.focus_text();
        }
        match k.code {
            KeyCode::Esc => return Step::Leave,
            KeyCode::Tab => self.step(1),
            KeyCode::BackTab => self.step(-1),
            _ => match self.fields.get_mut(self.at).map(|f| &mut f.kind) {
                None => match k.code {
                    KeyCode::Enter | KeyCode::Char(' ') => return Step::Send,
                    KeyCode::Up | KeyCode::Left => self.step(-1),
                    KeyCode::Down | KeyCode::Right => self.step(1),
                    _ => {}
                },
                Some(Kind::Line(t) | Kind::Area(t)) => {
                    if t.key(k) {
                        return Step::Changed;
                    }
                    match k.code {
                        KeyCode::Up => self.step(-1),
                        KeyCode::Down | KeyCode::Enter => self.step(1),
                        _ => {}
                    }
                }
                Some(Kind::Pick { options, at }) => {
                    let n = options.len().max(1);
                    match k.code {
                        KeyCode::Left => *at = (*at + n - 1) % n,
                        KeyCode::Right => *at = (*at + 1) % n,
                        KeyCode::Char(' ') => {
                            self.open_menu();
                            return Step::Stay;
                        }
                        KeyCode::Up => {
                            self.step(-1);
                            return Step::Stay;
                        }
                        KeyCode::Down | KeyCode::Enter => {
                            self.step(1);
                            return Step::Stay;
                        }
                        _ => return Step::Stay,
                    }
                    return Step::Changed;
                }
                Some(Kind::Many { options, on, at }) => {
                    let n = options.len().max(1);
                    match k.code {
                        KeyCode::Left => *at = (*at + n - 1) % n,
                        KeyCode::Right => *at = (*at + 1) % n,
                        KeyCode::Char(' ') => {
                            if let Some(on) = on.get_mut(*at) {
                                *on = !*on;
                                return Step::Changed;
                            }
                        }
                        KeyCode::Up => self.step(-1),
                        KeyCode::Down | KeyCode::Enter => self.step(1),
                        _ => {}
                    }
                }
            },
        }
        Step::Stay
    }

    /// 目前不在輸入框的話，移到寫內容的那一格。
    fn focus_text(&mut self) {
        let typing = |f: &Field| matches!(f.kind, Kind::Line(_) | Kind::Area(_));
        if self.fields.get(self.at).is_some_and(typing) {
            return;
        }
        let area = self.fields.iter().position(|f| matches!(f.kind, Kind::Area(_)));
        if let Some(i) = area.or_else(|| self.fields.iter().position(typing)) {
            self.at = i;
        }
    }

    /// 說明最多要幾行。換欄位的時候視窗才不會忽大忽小。
    fn help_rows(&self, w: u16) -> u16 {
        self.fields.iter().map(|f| wrap(f.help, w as usize).len()).max().unwrap_or(1).max(1) as u16
    }

    /// 內容需要的高度。
    pub fn height(&mut self, w: u16, max: u16) -> u16 {
        let cols = w.saturating_sub(LABEL) as usize;
        let mut areas = 0;
        let mut n =
            2 + self.help_rows(w) + u16::from(!self.error.is_empty()) * wrap(&self.error, w as usize).len() as u16;
        for f in &mut self.fields {
            n += match &mut f.kind {
                Kind::Area(_) => {
                    areas += 1;
                    0
                }
                Kind::Many { options, .. } => chips(options, cols).last().map_or(1, |c| c.1 + 1),
                _ => 1,
            };
        }
        let room = (max.saturating_sub(n) / areas.max(1)).max(3);
        for f in &mut self.fields {
            if let Kind::Area(t) = &mut f.kind {
                n += (t.height(cols) as u16 + 1).clamp(4, room.max(4));
            }
        }
        n.min(max)
    }

    /// 畫在 `area` 裡，回傳游標位置，以及可以點的地方。後面的蓋在前面的上面。
    pub fn draw(&mut self, buf: &mut Buffer, area: Rect) -> (Option<Position>, Vec<(Rect, Spot)>) {
        let dim = Style::new().add_modifier(Modifier::DIM);
        let x = area.x + LABEL;
        let w = area.width.saturating_sub(LABEL);
        let areas = self.fields.iter().filter(|f| matches!(f.kind, Kind::Area(_))).count() as u16;
        let fixed: u16 = self
            .fields
            .iter()
            .map(|f| match &f.kind {
                Kind::Area(_) => 0,
                Kind::Many { options, .. } => chips(options, w as usize).last().map_or(1, |c| c.1 + 1),
                _ => 1,
            })
            .sum();
        let error = if self.error.is_empty() { vec![] } else { wrap(&self.error, area.width as usize) };
        let rest = 2 + self.help_rows(area.width) + error.len() as u16;
        let tall = (area.height.saturating_sub(fixed + rest) / areas.max(1)).max(1);

        let (mut y, mut cursor, mut hits) = (area.y, None, Vec::new());
        for (i, f) in self.fields.iter_mut().enumerate() {
            if y >= area.bottom() {
                break;
            }
            let here = i == self.at;
            let label = if here { Style::new().fg(Color::Green).add_modifier(Modifier::BOLD) } else { dim };
            buf.set_stringn(area.x, y, f.label, LABEL as usize - 1, label);
            let from = y;
            match &mut f.kind {
                Kind::Line(t) | Kind::Area(t) => {
                    let h = if t.is_multi() { tall } else { 1 };
                    // 單行輸入框保留最後一格給游標
                    let (rows, at) = t.layout(w as usize, h as usize);
                    for dy in 0..h.min(area.bottom() - y) {
                        let s = rows.get(dy as usize).map_or("", String::as_str);
                        let style = if here { Style::new().add_modifier(Modifier::UNDERLINED) } else { Style::new() };
                        buf.set_stringn(x, y + dy, pad(s, w as usize), w as usize, style);
                    }
                    if here {
                        cursor = Some(Position::new(x + at.0.min(w.saturating_sub(1)), y + at.1));
                    }
                    y += h;
                }
                Kind::Pick { options, at } => {
                    let s = options.get(*at).map_or(tr("（沒有）"), String::as_str);
                    let s = if options.len() > 1 { format!("{s} ▼") } else { s.to_string() };
                    let style = if here { Style::new().add_modifier(Modifier::REVERSED) } else { Style::new() };
                    buf.set_stringn(x, y, s, w as usize, style);
                    y += 1;
                }
                Kind::Many { options, on, at } => {
                    if options.is_empty() {
                        buf.set_stringn(x, y, tr("（沒有可選的）"), w as usize, dim);
                    }
                    let spots = chips(options, w as usize);
                    for (j, (cx, cy)) in spots.iter().enumerate().filter(|(_, s)| y + s.1 < area.bottom()) {
                        let mark = if on[j] { "■ " } else { "□ " };
                        let style = match (here && j == *at, on[j]) {
                            (true, _) => Style::new().add_modifier(Modifier::REVERSED),
                            (_, true) => Style::new().add_modifier(Modifier::BOLD),
                            _ => Style::new(),
                        };
                        buf.set_stringn(x + cx, y + cy, format!("{mark}{}", options[j]), (w - cx) as usize, style);
                    }
                    y += spots.last().map_or(1, |s| s.1 + 1);
                }
            }
            hits.push((Rect::new(area.x, from, area.width, y - from), Spot::Field(i)));
        }
        for l in error {
            if y < area.bottom() {
                buf.set_stringn(area.x, y, l, area.width as usize, Style::new().fg(Color::Red));
                y += 1;
            }
        }
        let foot = area.bottom().saturating_sub(1);
        if foot > y {
            let mut help = self.fields.get(self.at).map_or(vec![], |f| wrap(f.help, area.width as usize));
            help.truncate(usize::from(foot - y));
            for (l, at) in help.iter().rev().zip((y..foot).rev()) {
                buf.set_stringn(area.x, at, l, area.width as usize, dim);
            }
        }
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let chosen = self.at == self.fields.len();
        let send = if chosen { bold.add_modifier(Modifier::REVERSED) } else { bold.fg(Color::Green) };
        let mut bx = x;
        for (text, style, spot) in [(self.submit, send, Spot::Send), (tr("取消"), bold, Spot::Cancel)] {
            let w = width(text) as u16 + 2;
            if bx + w <= area.right() {
                buf.set_string(bx, foot, format!("[{text}]"), style);
                hits.push((Rect::new(bx, foot, w, 1), spot));
            }
            bx += w + 2;
        }
        let keys = tr("Ctrl+S 送出  Esc 取消");
        if bx + width(keys) as u16 <= area.right() {
            buf.set_string(area.right() - width(keys) as u16, foot, keys, dim);
        }
        self.draw_menu(buf, area, &mut hits);
        (cursor.filter(|_| self.menu.is_none()), hits)
    }

    /// 打開的選單，蓋在其他欄位上面。
    fn draw_menu(&mut self, buf: &mut Buffer, area: Rect, hits: &mut Vec<(Rect, Spot)>) {
        let Some(m) = &mut self.menu else { return };
        let Some(Kind::Pick { options, at }) = self.fields.get(self.at).map(|f| &f.kind) else { return };
        let Some(y) = hits.iter().find(|h| h.1 == Spot::Field(self.at)).map(|h| h.0.y) else { return };
        m.show = options.len().min(MENU).min(area.height.saturating_sub(2) as usize);
        let wide = options.iter().map(|o| width(o)).max().unwrap_or(0).max(20) as u16 + 6;
        let (w, h) = (wide.min(area.width - LABEL.min(area.width)), m.show as u16 + 2);
        if m.show == 0 || w < 8 {
            return;
        }
        m.from = m.from.clamp((m.now + 1).saturating_sub(m.show), m.now).min(options.len() - m.show);
        // 下面放不下時往上移
        let r = Rect::new(area.x + LABEL, (y + 1).min(area.bottom().saturating_sub(h)), w, h);
        let green = Style::new().fg(Color::Green);
        let bar = "─".repeat(w as usize - 2);
        for dy in 0..h {
            for x in r.left()..r.right() {
                if let Some(c) = buf.cell_mut((x, r.y + dy)) {
                    c.reset();
                }
            }
            let edge = match dy {
                0 => format!("┌{bar}┐"),
                _ if dy + 1 == h => format!("└{bar}┘"),
                _ => format!("│{}│", " ".repeat(w as usize - 2)),
            };
            buf.set_string(r.x, r.y + dy, edge, green);
        }
        // 點到選單的外框，等於點原本的欄位
        hits.push((r, Spot::Field(self.at)));
        for (dy, (i, o)) in options.iter().enumerate().skip(m.from).take(m.show).enumerate() {
            let line = Rect::new(r.x + 1, r.y + 1 + dy as u16, w - 2, 1);
            let mark = if i == *at { "● " } else { "  " };
            let base = Style::new().fg(Color::Reset);
            let style = if i == m.now && !self.mouse { base.add_modifier(Modifier::REVERSED) } else { base };
            buf.set_stringn(line.x, line.y, pad(&format!(" {mark}{o}"), w as usize - 2), w as usize - 2, style);
            hits.push((line, Spot::Option(i)));
        }
        let more = options.len() - m.from - m.show;
        for (n, y, text) in [(m.from, r.y, "▲"), (more, r.bottom() - 1, "▼")] {
            if n > 0 {
                let s = trf!(" {} 還有 {} 項 ", text, n);
                buf.set_stringn(r.x + 2, y, &s, w as usize - 4, green.add_modifier(Modifier::BOLD));
                hits.push((Rect::new(r.x + 2, y, (width(&s) as u16).min(w - 4), 1), Spot::Page(y != r.y)));
            }
        }
    }

    /// 滑鼠點下去。`area` 是整個表單，`at` 是點到的位置。
    pub fn click(&mut self, spot: Option<Spot>, area: Rect, at: Position) -> Step {
        if let Some(Spot::Page(down)) = spot {
            let page = self.menu.as_ref().map_or(0, |m| m.show.max(2) - 1) as isize;
            self.slide(if down { page } else { -page });
            return Step::Stay;
        }
        let open = self.menu.take().is_some();
        let field = match spot {
            Some(Spot::Send) => return Step::Send,
            Some(Spot::Cancel) => return Step::Leave,
            Some(Spot::Option(i)) => return self.choose(i),
            Some(Spot::Field(i)) => i,
            Some(Spot::Page(_)) | None => return Step::Stay,
        };
        // 選單打開時，再點一次同一個欄位就是收起來
        if open && field == self.at {
            return Step::Stay;
        }
        self.at = field;
        let top = self.top_of(field, area);
        let (x, y) = (at.x.saturating_sub(area.x + LABEL), at.y.saturating_sub(top));
        match &mut self.fields[field].kind {
            Kind::Pick { .. } => self.open_menu(),
            Kind::Line(t) | Kind::Area(t) => t.click(x.into(), y.into()),
            Kind::Many { options, on, at } => {
                let spots = chips(options, area.width.saturating_sub(LABEL) as usize);
                if let Some(i) = spots.iter().rposition(|(cx, cy)| *cy == y && *cx <= x) {
                    *at = i;
                    on[i] = !on[i];
                    return Step::Changed;
                }
            }
        }
        Step::Stay
    }

    /// 這個欄位畫在第幾列。
    fn top_of(&mut self, field: usize, area: Rect) -> u16 {
        let mut buf = Buffer::empty(area);
        let (_, hits) = self.draw(&mut buf, area);
        hits.iter().find(|h| h.1 == Spot::Field(field)).map_or(area.y, |h| h.0.y)
    }
}

/// 複選選項的位置，放不下就換行。
fn chips(options: &[String], cols: usize) -> Vec<(u16, u16)> {
    let (mut x, mut y) = (0, 0);
    options
        .iter()
        .map(|o| {
            let w = width(o) + 4;
            if x > 0 && x + w > cols + 2 {
                (x, y) = (0, y + 1);
            }
            let at = (x as u16, y);
            x += w;
            at
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(f: &mut Form, code: KeyCode) -> Step {
        f.key(&KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn sample() -> Form {
        Form::new(
            "派工",
            "送出",
            vec![
                pick("交給", "", vec!["amy".into(), "ben".into()], 0),
                many("借用", "", vec![], &[]),
                many("附上", "", vec!["a".into(), "b".into()], &[]),
                area("內容", "", ""),
            ],
        )
    }

    #[test]
    fn keys_walk_through_fields_and_skip_empty_ones() {
        let mut f = sample();
        assert_eq!(press(&mut f, KeyCode::Right), Step::Changed);
        assert_eq!(f.picked(0), 1);
        press(&mut f, KeyCode::Tab);
        assert_eq!(f.at, 2, "沒有選項的欄位要跳過");
        press(&mut f, KeyCode::Right);
        press(&mut f, KeyCode::Char(' '));
        assert_eq!(f.ticked(2), ["b"]);
        press(&mut f, KeyCode::Down);
        f.paste("第一行\n第二行");
        assert_eq!(f.text(3), "第一行\n第二行");
        press(&mut f, KeyCode::Tab);
        assert_eq!(press(&mut f, KeyCode::Enter), Step::Send);
        press(&mut f, KeyCode::Tab);
        assert_eq!(f.at, 0);
    }

    fn at(area: Rect, f: &mut Form, spot: Spot) -> Option<Position> {
        let mut buf = Buffer::empty(area);
        let (_, hits) = f.draw(&mut buf, area);
        hits.iter().rev().find(|h| h.1 == spot).map(|h| h.0.as_position())
    }

    #[test]
    fn a_menu_opens_and_picks_with_clicks() {
        let area = Rect::new(3, 2, 60, 18);
        let mut f = sample();
        if let Kind::Pick { options, .. } = &mut f.fields[0].kind {
            *options = (0..20).map(|i| format!("同事{i}")).collect();
        }
        let p = at(area, &mut f, Spot::Field(0)).unwrap();
        assert_eq!(f.click(Some(Spot::Field(0)), area, p), Step::Stay);
        assert!(at(area, &mut f, Spot::Option(0)).is_some());
        assert!(at(area, &mut f, Spot::Option(15)).is_none(), "一開始看不到後面的選項");
        for _ in 0..2 {
            let p = at(area, &mut f, Spot::Page(true)).unwrap();
            f.click(Some(Spot::Page(true)), area, p);
        }
        assert!(at(area, &mut f, Spot::Option(15)).is_some(), "翻兩頁要看得到第 16 項");
        for _ in 0..20 {
            f.wheel(false);
        }
        assert!(at(area, &mut f, Spot::Option(0)).is_some() && at(area, &mut f, Spot::Page(false)).is_none());
        for _ in 0..20 {
            f.wheel(true);
        }
        assert!(at(area, &mut f, Spot::Option(19)).is_some() && at(area, &mut f, Spot::Page(true)).is_none());
        let p = at(area, &mut f, Spot::Option(15)).unwrap();
        assert_eq!(f.click(Some(Spot::Option(15)), area, p), Step::Changed);
        assert_eq!(f.picked(0), 15);
        assert!(at(area, &mut f, Spot::Option(15)).is_none(), "選好之後選單要收起來");
        // 再打開後點旁邊，只收起選單，不改變選擇
        f.click(Some(Spot::Field(0)), area, p);
        assert_eq!(f.click(None, area, p), Step::Stay);
        assert!(f.picked(0) == 15 && f.menu.is_none());
    }

    #[test]
    fn clicks_tick_type_and_send() {
        let area = Rect::new(0, 0, 60, 18);
        let mut f = sample();
        let p = at(area, &mut f, Spot::Field(2)).unwrap();
        f.click(Some(Spot::Field(2)), area, Position::new(LABEL + 6, p.y));
        assert_eq!(f.ticked(2), ["b"]);
        let p = at(area, &mut f, Spot::Field(3)).unwrap();
        f.click(Some(Spot::Field(3)), area, Position::new(LABEL + 1, p.y));
        f.paste("韌體");
        f.click(Some(Spot::Field(3)), area, Position::new(LABEL + 2, p.y));
        f.paste("X");
        assert_eq!(f.text(3), "韌X體");
        assert_eq!(f.click(Some(Spot::Send), area, p), Step::Send);
        assert_eq!(f.click(Some(Spot::Cancel), area, p), Step::Leave);
    }

    #[test]
    fn enter_sends_from_the_quick_field_only() {
        let mut f = sample();
        f.at = 3;
        assert_eq!(press(&mut f, KeyCode::Enter), Step::Changed, "平常是換行");
        f.quick = Some(3);
        assert_eq!(f.key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)), Step::Changed);
        assert_eq!(press(&mut f, KeyCode::Enter), Step::Send);
        f.set_pick(0, vec!["只有一個".into()], 0);
        assert_eq!((f.picked(0), f.marks(2)), (0, vec![]));
    }

    #[test]
    fn typing_after_choosing_goes_to_the_text() {
        let mut f = sample();
        let text = f.fields.iter().position(|x| matches!(x.kind, Kind::Area(_))).unwrap();
        f.at = 2;
        assert!(!matches!(f.fields[2].kind, Kind::Line(_) | Kind::Area(_)));
        press(&mut f, KeyCode::Char('修'));
        assert_eq!(f.at, text);
        f.at = 2;
        f.paste("好 timeout");
        let Kind::Area(t) = &f.fields[text].kind else { unreachable!() };
        assert_eq!(t.value(), "修好 timeout");
        // 空白鍵還是用來勾選
        f.at = 2;
        press(&mut f, KeyCode::Char(' '));
        assert_eq!(f.at, 2);
    }

    #[test]
    fn options_keep_their_ticks() {
        let mut f = sample();
        f.at = 2;
        press(&mut f, KeyCode::Right);
        press(&mut f, KeyCode::Char(' '));
        f.set_options(2, vec!["b".into(), "c".into()]);
        assert_eq!(f.ticked(2), ["b"]);
    }

    #[test]
    fn draws_at_any_size() {
        for w in [20, 40, 76] {
            for h in 1..24 {
                let area = Rect::new(0, 0, w, h);
                let mut buf = Buffer::empty(area);
                let mut f = sample();
                f.error = "錯誤訊息".repeat(10);
                f.at = 3;
                f.paste(&"很長的內容 ".repeat(50));
                f.height(w, h);
                f.draw(&mut buf, area);
                f.at = 0;
                f.open_menu();
                f.wheel(true);
                f.draw(&mut buf, area);
            }
        }
    }
}
