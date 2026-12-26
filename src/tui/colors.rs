//! 問使用者的終端機是深色還是淺色、能不能顯示全彩，窗格裡的 agent 才能選對配色。

use std::io::{stdout, IsTerminal, Write};
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::proto::Colors;

/// 終端機回答的事。
#[derive(Default)]
pub struct Told {
    pub colors: Option<Colors>,
    /// 支援全彩。SSH 不會把 COLORTERM 帶過來，所以要直接問
    pub full: bool,
}

/// 要在開始讀取按鍵之前呼叫，不然回答會被當成按鍵。不會回答的終端機最多等一秒。
pub fn ask() -> Told {
    if !std::io::stdin().is_terminal() {
        return Told::default();
    }
    // 最後一個問題每種終端機都會回答，收到就知道前面的不會再來了
    let mut out = stdout();
    let ask = b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b[48;2;1;2;3m\x1bP$qm\x1b\\\x1b[m\x1b[c";
    if out.write_all(ask).and_then(|()| out.flush()).is_err() {
        return Told::default();
    }
    let (mut got, end) = (Vec::new(), Instant::now() + Duration::from_secs(1));
    while !finished(&got) {
        let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
        let mut p = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
        // SAFETY: p 是有效的結構，數量是 1。
        if left == 0 || unsafe { libc::poll(&raw mut p, 1, left) } <= 0 {
            break;
        }
        let mut b = [0u8; 256];
        // SAFETY: b 的長度正確，fd 0 是終端機。
        let n = unsafe { libc::read(0, b.as_mut_ptr().cast(), b.len()) };
        if n <= 0 {
            break;
        }
        got.extend_from_slice(&b[..n as usize]);
    }
    Told { colors: parse(&got), full: remembers(&got) || outside_tmux() }
}

/// 剛才設定了一個全彩的底色，再請終端機說出現在的設定。說得出同一個顏色，就是支援全彩。
fn remembers(b: &[u8]) -> bool {
    let s = String::from_utf8_lossy(b);
    let said = s.split("\x1bP1$r").nth(1).and_then(|r| r.split('\x1b').next()).unwrap_or("").replace(':', ";");
    said.contains("48;2;") && said.trim_end_matches('m').ends_with(";1;2;3")
}

/// 在 tmux 裡是 tmux 自己在回答，所以改問它外面的終端機支不支援。
fn outside_tmux() -> bool {
    let Some(pane) = std::env::var_os("TMUX").and_then(|_| std::env::var_os("TMUX_PANE")) else { return false };
    let out = Command::new("tmux").args(["display", "-p", "-t"]).arg(pane).arg("#{client_termfeatures}").output();
    out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim().split(',').any(|f| f == "RGB"))
}

/// 換過視窗邊緣的顏色之後，離開時要換回來。
static OLD: Mutex<Option<Colors>> = Mutex::new(None);

/// 視窗邊緣和游標的顏色也跟著配色換。`old` 是使用者原本的顏色。
pub fn surround(new: Option<&Colors>, old: &Colors) {
    let mut kept = OLD.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(c) = new else {
        drop(kept);
        return restore();
    };
    *kept = Some(old.clone());
    print(&format!("\x1b]11;{}\x1b\\\x1b]12;{}\x1b\\", c.back, c.text));
}

/// 換回原本的顏色。先指定原本的值，再請終端機用自己的設定，只支援其中一種的也會正常。
pub fn restore() {
    if let Some(c) = OLD.lock().unwrap_or_else(PoisonError::into_inner).take() {
        print(&format!("\x1b]11;{}\x1b\\\x1b]12;{}\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\", c.back, c.text));
    }
}

fn print(s: &str) {
    let _ = stdout().write_all(s.as_bytes()).and_then(|()| stdout().flush());
}

/// 收到最後一個問題的回答：`ESC [ ? 數字 c`。
fn finished(b: &[u8]) -> bool {
    let s = String::from_utf8_lossy(b);
    s.match_indices("\x1b[?").any(|(i, m)| {
        let rest = s[i + m.len()..].trim_start_matches(|c: char| c.is_ascii_digit() || c == ';');
        rest.starts_with('c')
    })
}

fn parse(b: &[u8]) -> Option<Colors> {
    let s = String::from_utf8_lossy(b);
    let one = |n: &str| {
        let rest = s.split(&format!("\x1b]{n};")).nth(1)?;
        let color = rest.split(['\x07', '\x1b']).next()?;
        let good = |c: char| c.is_ascii_hexdigit() || c == '/';
        let hex = color.strip_prefix("rgb:")?;
        (hex.len() <= 14 && hex.chars().all(good)).then(|| color.to_string())
    };
    Some(Colors { text: one("10")?, back: one("11")? })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_terminals_answer() {
        let xterm = b"\x1b]10;rgb:0000/0000/0000\x1b\\\x1b]11;rgb:ffff/ffff/dddd\x07\x1b[?64;1;2c";
        let c = parse(xterm).unwrap();
        assert_eq!((c.text.as_str(), c.back.as_str()), ("rgb:0000/0000/0000", "rgb:ffff/ffff/dddd"));
        assert!(finished(xterm) && !finished(&xterm[..xterm.len() - 1]));
        assert!(finished(b"\x1b[?6c"));
        // 不支援、或內容奇怪的，就用預設值
        assert_eq!(parse(b"\x1b[?6c"), None);
        // xterm 和其他終端機的寫法不太一樣；只有 256 色的會換成最接近的編號
        assert!(remembers(b"\x1bP1$r0;48:2::1:2:3m\x1b\\\x1b[?64;1c"));
        assert!(remembers(b"\x1b]11;rgb:0/0/0\x07\x1bP1$r48;2;1;2;3m\x1b\\\x1b[?62c"));
        assert!(!remembers(b"\x1bP1$r0;48;5;16m\x1b\\\x1b[?6c") && !remembers(b"\x1b[?6c"));
        assert_eq!(parse(b"\x1b]10;rgb:0/0/0\x07\x1b]11;rgb:$(x)\x07"), None);
    }
}
