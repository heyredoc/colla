//! 文字寬度、換行與輸入框。中文字佔兩格，游標要停在正確的位置，輸入法才會跟著走。

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn width(s: &str) -> usize {
    s.width()
}

fn wide(c: char) -> usize {
    c.width().unwrap_or(0)
}

/// 超過寬度就截斷，結尾加上 …
pub fn cut(s: &str, max: usize) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    if s.width() <= max {
        return s;
    }
    let (mut out, mut n) = (String::new(), 1);
    for c in s.chars() {
        n += wide(c);
        if n > max {
            break;
        }
        out.push(c);
    }
    if max > 0 {
        out.push('…');
    }
    out
}

/// 補空白到指定寬度。
pub fn pad(s: &str, max: usize) -> String {
    let s = cut(s, max);
    let n = max.saturating_sub(s.width());
    s + &" ".repeat(n)
}

/// 不該出現在行首的標點
const TRAILING: &str = "，。、；：！？）」』》…,.;:!?)";

/// 依寬度換行。英文盡量在空白處斷開，中文可以在任何字之間斷開。
pub fn wrap(s: &str, max: usize) -> Vec<String> {
    let max = max.max(4);
    let mut out = Vec::new();
    for line in s.lines() {
        let (mut cur, mut n) = (String::new(), 0);
        let mut space = None;
        for c in line.chars().map(|c| if c == '\t' { ' ' } else { c }).filter(|c| !c.is_control()) {
            if n + wide(c) > max {
                let at = match space {
                    Some(at) if wide(c) == 1 && c != ' ' => at,
                    _ if TRAILING.contains(c) => cur.char_indices().last().map_or(0, |(i, _)| i),
                    _ => cur.len(),
                };
                let rest = cur.split_off(at);
                out.push(std::mem::replace(&mut cur, rest));
                n = cur.width();
                space = None;
                if c == ' ' {
                    continue;
                }
            }
            cur.push(c);
            n += wide(c);
            if c == ' ' || wide(c) == 2 {
                space = Some(cur.len());
            }
        }
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// 輸入框。
#[derive(Clone, Debug, Default)]
pub struct Input {
    text: Vec<char>,
    at: usize,
    /// 可以換行
    multi: bool,
    /// 上次顯示時的寬度與最上面那一列，上下移動和點擊時使用
    cols: usize,
    top: usize,
}

impl Input {
    pub fn new(s: &str, multi: bool) -> Self {
        let mut i = Self { multi, cols: 60, ..Self::default() };
        i.insert(s);
        i
    }

    pub fn value(&self) -> String {
        self.text.iter().collect()
    }

    pub fn is_multi(&self) -> bool {
        self.multi
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.at = 0;
    }

    pub fn insert(&mut self, s: &str) {
        for c in s.replace("\r\n", "\n").replace('\r', "\n").chars() {
            let c = match c {
                '\n' if self.multi => '\n',
                '\n' | '\t' => ' ',
                c if c.is_control() => continue,
                c => c,
            };
            self.text.insert(self.at, c);
            self.at += 1;
        }
    }

    /// 游標前面、從空白之後開始的字。用來補完 @名稱。
    pub fn word(&self) -> String {
        let from = self.text[..self.at].iter().rposition(|c| c.is_whitespace()).map_or(0, |i| i + 1);
        self.text[from..self.at].iter().collect()
    }

    pub fn replace_word(&mut self, new: &str) {
        let n = self.word().chars().count();
        self.text.drain(self.at - n..self.at);
        self.at -= n;
        self.insert(new);
    }

    /// 處理編輯用的按鍵，回傳是否用掉了。
    pub fn key(&mut self, k: &KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        match k.code {
            KeyCode::Char('u') if ctrl => {
                self.text.drain(..self.at);
                self.at = 0;
            }
            KeyCode::Char('w') if ctrl => self.erase_word(),
            KeyCode::Backspace if ctrl || alt => self.erase_word(),
            KeyCode::Char('a') if ctrl => self.at = 0,
            KeyCode::Char('e') if ctrl => self.at = self.text.len(),
            KeyCode::Char(c) if !ctrl && !alt => self.insert(&c.to_string()),
            KeyCode::Enter if self.multi => self.insert("\n"),
            KeyCode::Backspace if self.at > 0 => {
                self.at -= 1;
                self.text.remove(self.at);
            }
            KeyCode::Delete if self.at < self.text.len() => {
                self.text.remove(self.at);
            }
            KeyCode::Backspace | KeyCode::Delete => {}
            KeyCode::Left => self.at = self.at.saturating_sub(1),
            KeyCode::Right => self.at = (self.at + 1).min(self.text.len()),
            KeyCode::Home => self.at = self.rows().iter().rfind(|r| r.start <= self.at).map_or(0, |r| r.start),
            KeyCode::End => self.at = self.rows().iter().rfind(|r| r.start <= self.at).map_or(0, |r| r.end),
            KeyCode::Up if self.multi => return self.vertical(-1),
            KeyCode::Down if self.multi => return self.vertical(1),
            _ => return false,
        }
        true
    }

    fn erase_word(&mut self) {
        let mut from = self.at;
        while from > 0 && self.text[from - 1].is_whitespace() {
            from -= 1;
        }
        while from > 0 && !self.text[from - 1].is_whitespace() {
            from -= 1;
        }
        self.text.drain(from..self.at);
        self.at = from;
    }

    /// 顯示時每一列對應的字元範圍。
    fn rows(&self) -> Vec<std::ops::Range<usize>> {
        let max = self.cols.max(2);
        let (mut out, mut from, mut n) = (Vec::new(), 0, 0);
        for (i, c) in self.text.iter().enumerate() {
            if *c == '\n' {
                out.push(from..i);
                (from, n) = (i + 1, 0);
                continue;
            }
            if n + wide(*c) > max {
                out.push(from..i);
                (from, n) = (i, 0);
            }
            n += wide(*c);
        }
        out.push(from..self.text.len());
        // 游標在寫滿的列尾時，要有下一列可以停
        if n >= max && self.at == self.text.len() {
            out.push(self.text.len()..self.text.len());
        }
        out
    }

    fn cursor(&self, rows: &[std::ops::Range<usize>]) -> (usize, usize) {
        let y = rows.iter().rposition(|r| r.start <= self.at).unwrap_or(0);
        let x = self.text[rows[y].start..self.at].iter().map(|c| wide(*c)).sum();
        (x, y)
    }

    fn vertical(&mut self, by: isize) -> bool {
        let rows = self.rows();
        let (x, y) = self.cursor(&rows);
        let Some(row) = y.checked_add_signed(by).and_then(|y| rows.get(y)) else { return false };
        self.seek(row.clone(), x);
        true
    }

    /// 停在這一列中最接近 `x` 的字前面。
    fn seek(&mut self, row: std::ops::Range<usize>, x: usize) {
        let mut n = 0;
        self.at = row.start;
        while self.at < row.end && n + wide(self.text[self.at]) <= x {
            n += wide(self.text[self.at]);
            self.at += 1;
        }
    }

    /// 把游標移到點擊的位置，座標從輸入框的左上角算起。
    pub fn click(&mut self, x: usize, y: usize) {
        let rows = self.rows();
        let row = rows[(self.top + y).min(rows.len() - 1)].clone();
        self.seek(row, x);
    }

    /// 依寬度排版，回傳要顯示的列，以及游標的位置。
    pub fn layout(&mut self, cols: usize, height: usize) -> (Vec<String>, (u16, u16)) {
        self.cols = cols.max(2);
        let rows = self.rows();
        let (x, y) = self.cursor(&rows);
        self.top = (y + 1).saturating_sub(height.max(1));
        let text = rows.iter().skip(self.top).take(height).map(|r| self.text[r.clone()].iter().collect()).collect();
        (text, (x as u16, (y - self.top) as u16))
    }

    /// 完整顯示需要幾列。
    pub fn height(&mut self, cols: usize) -> usize {
        self.cols = cols.max(2);
        self.rows().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(i: &mut Input, code: KeyCode) -> bool {
        i.key(&KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn wraps_chinese_and_english() {
        assert_eq!(wrap("把鮑率改成參數", 8), ["把鮑率改", "成參數"]);
        assert_eq!(wrap("read the uart_init code", 10), ["read the ", "uart_init ", "code"]);
        // 標點不會跑到行首
        assert_eq!(wrap("一二三四，五", 8), ["一二三", "四，五"]);
        assert_eq!(wrap("a\n\nb", 8), ["a", "", "b"]);
        assert_eq!(wrap("", 8), [""]);
        // 終端機控制碼會被濾掉
        assert_eq!(wrap("a\x1b[2Jb", 20), ["a[2Jb"]);
    }

    #[test]
    fn every_wrapped_line_fits() {
        let s = "這是一段 mixed 文字，包含 https://example.com/very/long/path/without/spaces 與標點。".repeat(5);
        for w in 4..40 {
            assert!(wrap(&s, w).iter().all(|l| width(l) <= w), "{w}");
        }
    }

    #[test]
    fn cuts_by_width() {
        assert_eq!(cut("韌體部門", 5), "韌體…");
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(width(&pad("韌", 5)), 5);
    }

    #[test]
    fn cursor_follows_wide_characters() {
        let mut i = Input::new("韌體", true);
        assert_eq!(i.layout(10, 5), (vec!["韌體".to_string()], (4, 0)));
        press(&mut i, KeyCode::Enter);
        i.insert("ab");
        assert_eq!(i.layout(10, 5).1, (2, 1));
        press(&mut i, KeyCode::Up);
        assert_eq!(i.layout(10, 5).1, (2, 0));
        press(&mut i, KeyCode::Backspace);
        assert_eq!(i.value(), "體\nab");
        // 剛好寫滿一列時，游標移到下一列
        let mut full = Input::new("一二三四", false);
        assert_eq!(full.layout(8, 3).1, (0, 1));
    }

    #[test]
    fn clicking_moves_the_cursor() {
        let mut i = Input::new("韌體abc\n第二行", true);
        i.layout(20, 5);
        for ((x, y), want) in [
            ((0, 0), "|韌體abc\n第二行"),
            ((3, 0), "韌|體abc\n第二行"),
            ((5, 0), "韌體a|bc\n第二行"),
            ((99, 9), "韌體abc\n第二行|"),
        ] {
            i.click(x, y);
            let mut t = i.text.clone();
            t.insert(i.at, '|');
            assert_eq!(t.iter().collect::<String>(), want);
        }
        // 內容捲動後，仍然點到看得見的那一列
        let mut long = Input::new("一\n二\n三\n四", true);
        assert_eq!(long.layout(10, 2).0, ["三", "四"]);
        long.click(0, 0);
        long.insert("X");
        assert_eq!(long.value(), "一\n二\nX三\n四");
    }

    #[test]
    fn single_line_never_holds_a_newline() {
        let mut i = Input::new("a\nb\x1b[31m", false);
        assert_eq!(i.value(), "a b[31m");
        assert!(!press(&mut i, KeyCode::Enter));
    }

    #[test]
    fn completes_the_word_before_the_cursor() {
        let mut i = Input::new("嗨 @a", false);
        assert_eq!(i.word(), "@a");
        i.replace_word("@amy ");
        assert_eq!(i.value(), "嗨 @amy ");
        assert_eq!(i.word(), "");
    }
}
