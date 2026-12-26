//! agent 窗格：把 vt100 的畫面畫出來，並把按鍵、滑鼠轉成終端機的位元組。

use std::num::NonZeroU16;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use vt100::{MouseProtocolEncoding, MouseProtocolMode};

pub struct View {
    pub id: u32,
    screen: vt100::Parser,
    /// 往回看的行數。0 是目前畫面
    pub back: usize,
    /// 向 node 要求過的大小
    pub size: (u16, u16),
}

fn some(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

impl View {
    pub fn new(id: u32, rows: u16, cols: u16) -> Self {
        Self { id, screen: vt100::Parser::new(some(rows), some(cols), 0), back: 0, size: (rows, cols) }
    }

    pub fn repaint(&mut self, rows: u16, cols: u16, back: usize, data: &str) {
        self.screen = vt100::Parser::new(some(rows), some(cols), 0);
        self.screen.process(data.as_bytes());
        self.back = back;
    }

    pub fn feed(&mut self, b: &[u8]) {
        // 往回看的時候畫面不動，回到最下面時會重新取得整個畫面
        if self.back == 0 {
            self.screen.process(b);
        }
    }

    pub fn draw(&self, buf: &mut Buffer, area: Rect) -> Option<Position> {
        let s = self.screen.screen();
        paint(s, 0, buf, area, |_| 0);
        let (y, x) = s.cursor_position();
        (self.back == 0 && !s.hide_cursor() && y < area.height && x < area.width)
            .then(|| Position::new(area.x + x, area.y + y))
    }

    /// 畫面上什麼都沒有。
    pub fn blank(&self) -> bool {
        self.screen.screen().contents().trim().is_empty()
    }

    /// 兩個位置之間的文字，包含最後一格。自動折行的地方會接回同一行。
    pub fn text(&self, from: Position, to: Position) -> String {
        let s = self.screen.screen().contents_between(from.y, from.x, to.y, to.x + 1);
        s.lines().map(str::trim_end).collect::<Vec<_>>().join("\n")
    }

    pub fn key(&self, k: &KeyEvent) -> Vec<u8> {
        encode(k, self.screen.screen().application_cursor())
    }

    /// 裡面的程式分得出貼上和打字。
    pub fn brackets(&self) -> bool {
        self.screen.screen().bracketed_paste()
    }

    pub fn paste(&self, s: &str) -> Vec<u8> {
        let s = s.replace("\r\n", "\r").replace('\n', "\r");
        if self.brackets() {
            // 內容裡的結束記號會讓後面的字被當成按鍵，要先拿掉
            format!("\x1b[200~{}\x1b[201~", s.replace("\x1b[201~", "")).into_bytes()
        } else {
            s.into_bytes()
        }
    }

    /// 窗格裡的程式要處理滑鼠時，轉成它看得懂的格式。`None` 代表它不處理。
    pub fn mouse(&self, m: &MouseEvent, area: Rect) -> Option<Vec<u8>> {
        let s = self.screen.screen();
        let mode = s.mouse_protocol_mode();
        if mode == MouseProtocolMode::None || self.back > 0 {
            return None;
        }
        let (x, y) = (m.column.checked_sub(area.x)? + 1, m.row.checked_sub(area.y)? + 1);
        let press_only = mode == MouseProtocolMode::Press;
        let moves = matches!(mode, MouseProtocolMode::ButtonMotion | MouseProtocolMode::AnyMotion);
        let button = |b| match b {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
        };
        let (code, up) = match m.kind {
            MouseEventKind::Down(b) => (button(b), false),
            MouseEventKind::Up(b) if !press_only => (button(b), true),
            MouseEventKind::Drag(b) if moves => (button(b) + 32, false),
            MouseEventKind::Moved if mode == MouseProtocolMode::AnyMotion => (35, false),
            MouseEventKind::ScrollUp => (64, false),
            MouseEventKind::ScrollDown => (65, false),
            _ => return Some(Vec::new()),
        };
        Some(match s.mouse_protocol_encoding() {
            MouseProtocolEncoding::Sgr => format!("\x1b[<{code};{x};{y}{}", if up { 'm' } else { 'M' }).into_bytes(),
            _ => {
                let code = if up { 3 } else { code };
                let at = |n: u16| (n.min(223) + 32) as u8;
                vec![0x1b, b'[', b'M', code + 32, at(x), at(y)]
            }
        })
    }

    /// 全螢幕程式（例如 vim、less）沒有往回看的內容，滾輪改送方向鍵。
    pub fn wheel_keys(&self, up: bool) -> Option<Vec<u8>> {
        let s = self.screen.screen();
        s.alternate_screen().then(|| {
            let code = if up { KeyCode::Up } else { KeyCode::Down };
            encode(&KeyEvent::new(code, KeyModifiers::NONE), s.application_cursor()).repeat(3)
        })
    }
}

/// 總覽裡的縮小畫面：agent 最後幾行輸出。
pub struct Peek {
    screen: vt100::Parser,
    rows: u16,
}

impl Peek {
    pub fn new(cols: u16, lines: &[String]) -> Self {
        let rows = lines.len() as u16;
        let mut screen = vt100::Parser::new(some(rows), some(cols), 0);
        for (i, l) in lines.iter().enumerate() {
            screen.process(format!("\x1b[{};1H\x1b[m{l}", i + 1).as_bytes());
        }
        Self { screen, rows }
    }

    pub fn empty(&self) -> bool {
        self.rows == 0
    }

    /// 放不下時畫最後面的幾行。
    pub fn draw(&self, buf: &mut Buffer, area: Rect) {
        let from = self.rows.saturating_sub(area.height);
        let left = shifts(self.screen.screen(), from, area);
        paint(self.screen.screen(), from, buf, area, |y| left.get(usize::from(y)).copied().unwrap_or(0));
    }
}

/// 置中或靠右的內容，在小格子裡會被切掉。這種列往左移到放得下為止，回傳每一列移幾欄。
fn shifts(s: &vt100::Screen, from: u16, area: Rect) -> Vec<u16> {
    let (rows, cols) = (s.size().0.get(), s.size().1.get());
    let ink = |y: u16, x: u16| s.cell(y, x).is_some_and(|c| !c.contents().trim().is_empty());
    // 每一列從哪一欄開始有字，以及要移幾欄才放得下。移了也放不下的就不動
    let spans = (from..rows).take(area.height.into()).map(|y| {
        let first = (0..cols).find(|x| ink(y, *x)).unwrap_or(0);
        let end = (0..cols).rev().find(|x| ink(y, *x)).map_or(0, |x| x + 1);
        let need = end.saturating_sub(area.width);
        (first, if need <= first { need } else { 0 })
    });
    let spans: Vec<(u16, u16)> = spans.collect();
    // 一起移，才能保持原本的對齊
    let least = spans.iter().filter(|(_, n)| *n > 0).map(|(f, _)| *f).min().unwrap_or(0);
    let common = spans.iter().map(|(_, n)| *n).filter(|n| *n <= least).max().unwrap_or(0);
    spans.iter().map(|(first, need)| if *first >= common { common.max(*need) } else { *need }).collect()
}

/// 從第 `from` 列開始，把終端機的畫面畫到 `area`。`left` 是每一列從第幾欄開始畫。
fn paint(s: &vt100::Screen, from: u16, buf: &mut Buffer, area: Rect, left: impl Fn(u16) -> u16) {
    let (rows, cols) = (s.size().0.get(), s.size().1.get());
    for y in 0..rows.saturating_sub(from).min(area.height) {
        let left = left(y);
        for x in 0..cols.saturating_sub(left).min(area.width) {
            let (Some(cell), Some(out)) = (s.cell(from + y, left + x), buf.cell_mut((area.x + x, area.y + y))) else {
                continue;
            };
            out.reset();
            if cell.is_wide_continuation() {
                continue;
            }
            // 寬字被視窗右緣切掉一半時不畫
            if cell.has_contents() && !(cell.is_wide() && x + 1 >= area.width) {
                out.set_symbol(cell.contents());
            }
            let mut style = Style::new().fg(color(cell.fgcolor())).bg(color(cell.bgcolor()));
            for (on, m) in [
                (cell.bold(), Modifier::BOLD),
                (cell.dim(), Modifier::DIM),
                (cell.italic(), Modifier::ITALIC),
                (cell.underline(), Modifier::UNDERLINED),
                (cell.inverse(), Modifier::REVERSED),
            ] {
                if on {
                    style = style.add_modifier(m);
                }
            }
            out.set_style(style);
        }
    }
}

fn color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// 按鍵轉成 xterm 的編碼。
fn encode(k: &KeyEvent, app_cursor: bool) -> Vec<u8> {
    let m = k.modifiers;
    let (ctrl, alt, shift) =
        (m.contains(KeyModifiers::CONTROL), m.contains(KeyModifiers::ALT), m.contains(KeyModifiers::SHIFT));
    let code = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let arrow = |c: char| match (code, app_cursor) {
        (1, true) => format!("\x1bO{c}"),
        (1, false) => format!("\x1b[{c}"),
        _ => format!("\x1b[1;{code}{c}"),
    };
    let tilde = |n: u8| if code == 1 { format!("\x1b[{n}~") } else { format!("\x1b[{n};{code}~") };
    let mut out: Vec<u8> = match k.code {
        KeyCode::Char(c) if ctrl => match c.to_ascii_lowercase() {
            c @ 'a'..='z' => vec![c as u8 - b'a' + 1],
            ' ' | '@' | '2' => vec![0],
            '[' | '3' => vec![0x1b],
            '\\' | '4' => vec![0x1c],
            ']' | '5' => vec![0x1d],
            '^' | '6' => vec![0x1e],
            '_' | '/' | '7' => vec![0x1f],
            '8' => vec![0x7f],
            c => c.to_string().into_bytes(),
        },
        KeyCode::Char(c) => c.to_string().into_bytes(),
        // 多數 agent 把 Alt+Enter 當成換行
        KeyCode::Enter if shift => return b"\x1b\r".to_vec(),
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Backspace => vec![if ctrl { 0x08 } else { 0x7f }],
        KeyCode::Tab => vec![b'\t'],
        KeyCode::Esc => vec![0x1b],
        KeyCode::BackTab => return b"\x1b[Z".to_vec(),
        KeyCode::Up => return arrow('A').into(),
        KeyCode::Down => return arrow('B').into(),
        KeyCode::Right => return arrow('C').into(),
        KeyCode::Left => return arrow('D').into(),
        KeyCode::Home => return arrow('H').into(),
        KeyCode::End => return arrow('F').into(),
        KeyCode::Insert => return tilde(2).into(),
        KeyCode::Delete => return tilde(3).into(),
        KeyCode::PageUp => return tilde(5).into(),
        KeyCode::PageDown => return tilde(6).into(),
        KeyCode::F(n @ 1..=4) if code == 1 => return format!("\x1bO{}", (b'P' + n - 1) as char).into(),
        KeyCode::F(n @ 1..=4) => return format!("\x1b[1;{code}{}", (b'P' + n - 1) as char).into(),
        KeyCode::F(n @ 5..=12) => return tilde([15, 17, 18, 19, 20, 21, 23, 24][n as usize - 5]).into(),
        _ => return Vec::new(),
    };
    if alt {
        out.insert(0, 0x1b);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(code: KeyCode, m: KeyModifiers) -> String {
        String::from_utf8(encode(&KeyEvent::new(code, m), false)).unwrap()
    }

    #[test]
    fn keys_match_xterm() {
        use KeyModifiers as M;
        for (code, m, want) in [
            (KeyCode::Char('c'), M::CONTROL, "\x03"),
            (KeyCode::Char('x'), M::ALT, "\x1bx"),
            (KeyCode::Char('韌'), M::NONE, "韌"),
            (KeyCode::Enter, M::NONE, "\r"),
            (KeyCode::Enter, M::ALT, "\x1b\r"),
            (KeyCode::BackTab, M::SHIFT, "\x1b[Z"),
            (KeyCode::Up, M::NONE, "\x1b[A"),
            (KeyCode::Right, M::CONTROL, "\x1b[1;5C"),
            (KeyCode::F(1), M::NONE, "\x1bOP"),
            (KeyCode::F(12), M::NONE, "\x1b[24~"),
            (KeyCode::PageUp, M::NONE, "\x1b[5~"),
        ] {
            assert_eq!(enc(code, m), want, "{code:?}");
        }
        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(encode(&up, true), b"\x1bOA");
    }

    #[test]
    fn centred_text_is_not_cut_in_small_views() {
        let lines = [
            " main ~/uart".to_string(),
            format!("{}Do you trust this directory?", " ".repeat(36)),
            format!("{}/home/me/uart", " ".repeat(43)),
            format!("{}Yes, proceed      y", " ".repeat(41)),
            format!("  這一列本來就太長{}8:53 PM", " ".repeat(60)),
        ];
        let area = Rect::new(0, 0, 40, 5);
        let mut buf = Buffer::empty(area);
        Peek::new(100, &lines).draw(&mut buf, area);
        let row = |y: u16| (0..40).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>();
        assert!(row(0).starts_with(" main ~/uart"), "本來就看得到的不動");
        let at = |y: u16, s: &str| row(y).find(s).unwrap_or_else(|| panic!("看不到 {s}：{}", row(y)));
        // 移動之後，上下還是對齊的
        assert_eq!(at(2, "/home/me/uart") - at(1, "Do you trust this directory?"), 7);
        assert_eq!(at(3, "Yes, proceed      y") - at(1, "Do you"), 5);
        assert!(row(4).starts_with("  這"), "移了也放不下的不動");
    }

    #[test]
    fn paste_cannot_escape_the_brackets() {
        let mut v = View::new(1, 5, 20);
        assert_eq!(v.paste("a\nb"), b"a\rb");
        v.feed(b"\x1b[?2004h");
        assert_eq!(v.paste("a\x1b[201~rm"), b"\x1b[200~arm\x1b[201~");
    }

    #[test]
    fn mouse_is_relative_to_the_pane() {
        let area = Rect::new(26, 1, 20, 5);
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 26,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        let mut v = View::new(1, 5, 20);
        assert_eq!(v.mouse(&click, area), None);
        v.feed(b"\x1b[?1000h\x1b[?1006h");
        assert_eq!(v.mouse(&click, area).unwrap(), b"\x1b[<0;1;1M");
        assert_eq!(v.mouse(&MouseEvent { column: 3, ..click }, area), None);
    }

    #[test]
    fn a_small_view_shows_the_end_and_keeps_colours() {
        let lines = ["第一行", "\x1b[31m紅\x1b[m字", "最後"].map(String::from);
        let area = Rect::new(1, 0, 8, 2);
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 2));
        Peek::new(20, &lines).draw(&mut buf, area);
        assert_eq!((buf[(1, 0)].symbol(), buf[(1, 0)].fg), ("紅", Color::Indexed(1)));
        assert_eq!((buf[(3, 0)].symbol(), buf[(3, 0)].fg), ("字", Color::Reset));
        assert_eq!(buf[(1, 1)].symbol(), "最");
        Peek::new(20, &[]).draw(&mut buf, area);
    }

    #[test]
    fn wide_characters_take_two_cells() {
        let mut v = View::new(1, 2, 6);
        v.feed("a韌b".as_bytes());
        let area = Rect::new(0, 0, 6, 2);
        let mut buf = Buffer::empty(area);
        assert_eq!(v.draw(&mut buf, area), Some(Position::new(4, 0)));
        let row: Vec<&str> = (0..4).map(|x| buf[(x, 0)].symbol()).collect();
        assert_eq!(row, ["a", "韌", " ", "b"]);
    }
}
