//! 示範用的模擬 agent。不會連到任何 AI，但真的會改檔、會停下來問問題，
//! 所以開工、回答、看改動、合併都能照實走一遍。

use std::cell::RefCell;
use std::fs;
use std::io::{stdout, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode, size};
use unicode_width::UnicodeWidthChar;

use crate::lang::{self, later, show, tl, tlf, tr};
use crate::node::agents::TASK;
use crate::node::config::{Paths, Taste};

/// 看剩餘量的指令。真的 agent 也是這樣用
pub const USAGE: &str = "/usage";

const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const OFF: &str = "\x1b[m";

/// 兩種個性：一個只做必要的，一個連測試和說明都補上。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Quick,
    Careful,
}

struct Agent {
    style: Style,
    dir: PathBuf,
    /// 在示範的資料夾裡才會改檔
    safe: bool,
    /// 畫面上選的語言寫在這裡
    paths: Paths,
    /// 印過的內容。示範途中換了語言，就用新的語言重印
    said: RefCell<Vec<String>>,
}

/// 使用者要求結束。
struct Quit;

/// 執行到使用者關掉為止。`within` 是示範的資料夾，只會改它裡面的檔案。
pub fn run(name: &str, within: &Path) -> Result<()> {
    let style = if name == "careful" { Style::Careful } else { Style::Quick };
    let dir = std::env::current_dir()?;
    let real = |p: &Path| p.canonicalize().ok();
    let safe = real(within).zip(real(&dir)).is_some_and(|(w, d)| d.starts_with(w));
    enable_raw_mode()?;
    let _ = execute!(stdout(), EnableBracketedPaste);
    let _ = Agent { style, dir, safe, paths: super::paths(within), said: RefCell::default() }.live();
    let _ = execute!(stdout(), DisableBracketedPaste);
    disable_raw_mode()?;
    Ok(())
}

fn print_line(s: &str) {
    print!("{}\r\n", show(s).replace('\n', "\r\n"));
}

impl Agent {
    fn live(&self) -> Result<(), Quit> {
        let name = if self.style == Style::Careful { tl("細心") } else { tl("快手") };
        self.say(format!("{BOLD}{name}{OFF}  {DIM}{}{OFF}", tl("示範用的模擬 agent，不會連到任何 AI")));
        let place = self.dir.file_name().unwrap_or_default().to_string_lossy();
        self.say(format!("{DIM}{}{OFF}\n", tlf!("在 {} 裡工作", place)));
        let first = std::env::var(TASK).unwrap_or_default();
        if !first.trim().is_empty() {
            self.say(format!("{BOLD}> {}{OFF}\n", first.trim()));
            self.work(first.trim())?;
        }
        loop {
            let text = self.ask_line()?;
            if !text.trim().is_empty() {
                self.work(text.trim())?;
            }
        }
    }

    fn work(&self, task: &str) -> Result<(), Quit> {
        if task == USAGE {
            return self.usage();
        }
        if !self.safe {
            self.say(format!("{}\n", tl("這裡不是示範的專案，所以我什麼都不會改。")));
            return Ok(());
        }
        // 後面可能接著全形或半形的括號，看用哪一種語言
        let name = |s: &'_ str| s.find(|c: char| !(c.is_ascii_alphanumeric() || "-_/.".contains(c))).unwrap_or(s.len());
        if let Some(from) = task.split("git merge ").nth(1).map(|s| &s[..name(s)]) {
            return self.untangle(from);
        }
        if self.dir.join("src/uart.h").exists() && !self.read("src/uart.h").contains("unsigned baud") {
            return self.baud();
        }
        self.think(&tl("想一想"))?;
        if self.style == Style::Quick {
            self.say(format!("{YELLOW}{}{OFF} {DIM}{}{OFF}", tl("額度用完了"), tl("（示範用的訊息）")));
            self.say(format!("{}\n{}", tl("要等到下個月，或請同事的 agent 接著做。"), bell()));
            return Ok(());
        }
        let line = task.lines().next_back().unwrap_or(task);
        let old = self.read("docs/notes.md");
        self.write("docs/notes.md", &format!("{old}- {line}\n"));
        self.step(&tlf!("改 {}", "docs/notes.md"))?;
        self.say(format!(
            "\n{}",
            tl("我是模擬的，不會真的照你說的做。我把這句話記在 docs/notes.md，\n讓你看得到改動怎麼更新。")
        ));
        self.say(format!("\n{}", bell()));
        Ok(())
    }

    fn usage(&self) -> Result<(), Quit> {
        self.think(&tl("查詢用量"))?;
        let (used, color) = if self.style == Style::Careful { (40, GREEN) } else { (95, YELLOW) };
        let bar = "█".repeat(used / 5);
        let rest = "░".repeat(20 - used / 5);
        self.say(format!("{BOLD}{}{OFF}  {DIM}{}{OFF}\n", tl("這個月的用量"), tl("（示範用的數字）")));
        self.say(format!("  {color}{bar}{OFF}{DIM}{rest}{OFF}  {}\n", tlf!("用了 {}%，剩下 {}%", used, 100 - used)));
        self.say(format!("{DIM}{}{OFF}\n", tl("真的 agent 會用你自己的登入，顯示官方提供的數字。")));
        Ok(())
    }

    /// 示範的主要工作：把鮑率改成參數。
    fn baud(&self) -> Result<(), Quit> {
        for s in [tlf!("讀 {}", "src/uart.h"), tlf!("讀 {}", "src/uart.c"), tl("找 uart_init 的呼叫端，在 src/main.c")]
        {
            self.step(&s)?;
        }
        let careful = self.style == Style::Careful;
        let kind = if careful { "int" } else { "void" };
        let note = tr("baud 不能是 0，也不能超過時脈的 1/16。成功時回傳 0。");
        let note = if careful { format!("/* {note} */\n") } else { String::new() };
        self.swap(
            "src/uart.h",
            "void uart_init(uart_t *u);",
            &format!("{note}{kind} uart_init(uart_t *u, unsigned baud);"),
        );
        self.step(&tlf!("改 {}", "src/uart.h"))?;
        self.swap(
            "src/uart.c",
            "void uart_init(uart_t *u)\n{\n",
            &format!(
                "{kind} uart_init(uart_t *u, unsigned baud)\n{{\n{}",
                if careful {
                    "    if (baud == 0u || baud > UART_CLK / 16u) {\n        return -1;\n    }\n"
                } else {
                    ""
                }
            ),
        );
        self.swap("src/uart.c", "UART_CLK / 115200u", "UART_CLK / baud");
        if careful {
            self.swap(
                "src/uart.c",
                "    u->cr1 |= UART_CR1_RXNEIE;\n",
                "    u->cr1 |= UART_CR1_RXNEIE;\n    return 0;\n",
            );
        }
        self.step(&tlf!("改 {}", "src/uart.c"))?;
        let call = "    uart_init(&console);\n";
        self.swap(
            "src/main.c",
            call,
            if careful {
                "    if (uart_init(&console, 115200u) != 0) {\n        return 1;\n    }\n"
            } else {
                "    uart_init(&console, 115200u);\n"
            },
        );
        self.step(&tlf!("改 {}", "src/main.c"))?;
        if careful {
            self.write("tests/test_uart.c", TEST);
            self.step(&tlf!("新增 {}", "tests/test_uart.c"))?;
            let old = self.read("README.md");
            self.write(
                "README.md",
                &format!("{old}\n{}\n", tr("## 鮑率\n\n`uart_init()` 的第二個參數，例如 `uart_init(&u, 115200u)`。")),
            );
            self.step(&tlf!("改 {}", "README.md"))?;
        }
        self.say(format!("\n  {BOLD}$ make test{OFF}"));
        if self
            .pick(later!("要執行這個指令嗎？"), &[later!("執行"), later!("執行，以後都不再問"), later!("不要執行")])?
            < 2
        {
            self.think(&tl("測試中"))?;
            self.say(format!("  {GREEN}{}{OFF} {DIM}{}{OFF}\n", tl("通過"), tl("（模擬的結果，沒有真的編譯）")));
        } else {
            self.say(format!("  {}\n", tl("好，不跑測試。")));
        }
        if careful {
            self.say(tl("做完了。uart_init() 可以指定鮑率，太大或是 0 會回傳錯誤。"));
            self.say(tl("我也補了測試，README 也寫了用法。"));
        } else {
            self.say(tl("做完了。uart_init() 多了 baud 參數，呼叫的地方也改好了。"));
        }
        self.say(format!("{}\n{}", tl("改動可以點「看改動」來看。"), bell()));
        Ok(())
    }

    /// 合併時留下自己這一份的寫法。
    fn untangle(&self, from: &str) -> Result<(), Quit> {
        self.think(&tlf!("合併 {}", from))?;
        let mut c = Command::new("git");
        c.arg("-C").arg(&self.dir).args(["-c", "user.name=demo", "-c", "user.email=demo@localhost"]);
        let ok = c.args(["merge", "-q", "--no-edit", "-X", "ours", from]).output().is_ok_and(|o| o.status.success());
        self.step(&format!("git merge {from}"))?;
        let said = if ok {
            tl("衝突解決了，相同的地方留下我這一份的寫法。現在可以再合併一次。")
        } else {
            tl("沒有合併成功。可以在終端機自己看看。")
        };
        self.say(format!("\n{said}\n"));
        self.say(bell());
        Ok(())
    }

    fn read(&self, p: &str) -> String {
        fs::read_to_string(self.dir.join(p)).unwrap_or_default()
    }

    fn write(&self, p: &str, s: &str) {
        let at = self.dir.join(p);
        let _ = at.parent().map(fs::create_dir_all);
        let _ = fs::write(at, s);
    }

    fn swap(&self, p: &str, from: &str, to: &str) {
        self.write(p, &self.read(p).replacen(from, to, 1));
    }

    fn step(&self, what: &str) -> Result<(), Quit> {
        self.think(what)?;
        self.say(format!("{GREEN}●{OFF} {what}"));
        Ok(())
    }

    fn say(&self, s: String) {
        print_line(&s);
        let _ = stdout().flush();
        self.said.borrow_mut().push(s);
    }

    /// 語言換了就整個重印。
    fn follow(&self) -> bool {
        let new = self.paths.taste().exists().then(|| Taste::load(&self.paths).lang).flatten();
        let Some(l) = new.filter(|l| *l != lang::now()) else { return false };
        lang::set(l);
        print!("\x1b[H\x1b[2J");
        // 不要再響一次
        self.said.borrow().iter().for_each(|s| print_line(&s.replace('\x07', "")));
        true
    }

    /// 等下一個按鍵。語言換了就回傳 `None`，讓畫面重畫。
    fn wait(&self) -> Result<Option<Event>, Quit> {
        loop {
            if event::poll(Duration::from_millis(200)).map_err(|_| Quit)? {
                return event::read().map(Some).map_err(|_| Quit);
            }
            if self.follow() {
                return Ok(None);
            }
        }
    }

    /// 轉一下圈，看起來像在忙。
    fn think(&self, what: &str) -> Result<(), Quit> {
        let long = if self.style == Style::Careful { 900 } else { 600 };
        let from = Instant::now();
        for c in "|/-\\".chars().cycle() {
            self.follow();
            print!("\r{DIM}{c} {}{OFF}\x1b[K", show(what));
            let _ = stdout().flush();
            if from.elapsed() > Duration::from_millis(long) {
                break;
            }
            if event::poll(Duration::from_millis(100)).unwrap_or(false) {
                leaving(&event::read().map_err(|_| Quit)?)?;
            }
        }
        print!("\r\x1b[K");
        Ok(())
    }

    /// 和真的 agent 一樣用選單問，回答之後整塊消失。回傳選了第幾個。
    fn pick(&self, question: &'static str, options: &[&'static str]) -> Result<usize, Quit> {
        let (mut at, last) = (0, options.len() - 1);
        let tall = options.len() + 2;
        loop {
            println!("  {YELLOW}{}{OFF}\x1b[K\r", tr(question));
            for (i, o) in options.iter().enumerate() {
                println!("  {} {}. {}\x1b[K\r", if i == at { "❯" } else { " " }, i + 1, tr(o));
            }
            print!("  {DIM}{}{OFF}\x1b[K\r\n\x1b[{tall}A", tr("enter 確定 · esc 取消"));
            let _ = stdout().flush();
            let Some(e) = self.wait()? else { continue };
            let done = match &e {
                Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                    KeyCode::Enter => Some(at),
                    KeyCode::Char('n' | 'N') | KeyCode::Esc => Some(last),
                    KeyCode::Char('y' | 'Y') => Some(0),
                    KeyCode::Char(c) => {
                        c.to_digit(10).map(|n| n as usize).filter(|n| (1..=last + 1).contains(n)).map(|n| n - 1)
                    }
                    KeyCode::Up => {
                        at = at.saturating_sub(1);
                        None
                    }
                    KeyCode::Down => {
                        at = (at + 1).min(last);
                        None
                    }
                    _ => None,
                },
                _ => None,
            };
            let left = leaving(&e);
            if left.is_err() || done.is_some() {
                print!("\r\x1b[J");
                let _ = stdout().flush();
            }
            left?;
            if let Some(n) = done {
                return Ok(n);
            }
        }
    }

    /// 簡單的輸入列。
    fn ask_line(&self) -> Result<String, Quit> {
        let mut text = String::new();
        loop {
            // 只顯示放得下的最後一段。折成兩行的話，下次就蓋不掉了
            let room = size().map_or(80, |s| usize::from(s.0)).saturating_sub(4);
            print!("\r{BOLD}>{OFF} {}\x1b[K", tail(&text.replace('\n', " "), room));
            let _ = stdout().flush();
            let Some(e) = self.wait()? else { continue };
            leaving(&e)?;
            match e {
                Event::Paste(s) => text.push_str(&s.replace('\r', "\n")),
                Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                    KeyCode::Enter => {
                        print!("\r\x1b[K");
                        for (i, l) in text.lines().enumerate() {
                            self.say(format!("{BOLD}{} {l}{OFF}", if i == 0 { ">" } else { " " }));
                        }
                        self.say(String::new());
                        return Ok(text);
                    }
                    KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => text.push(c),
                    KeyCode::Backspace => drop(text.pop()),
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

/// 最後面放得下的一段。
fn tail(s: &str, columns: usize) -> String {
    let mut used = 0;
    let from = s.char_indices().rev().take_while(|(_, c)| {
        used += c.width().unwrap_or(0);
        used <= columns
    });
    match from.last() {
        Some((0, _)) | None => s.into(),
        Some((i, _)) => format!("…{}", &s[i..]),
    }
}

/// 做完了，提醒使用者來看。
fn bell() -> String {
    "\x07".into()
}

fn leaving(e: &Event) -> Result<(), Quit> {
    match e {
        Event::Key(k) if k.modifiers.contains(KeyModifiers::CONTROL) && matches!(k.code, KeyCode::Char('c' | 'd')) => {
            Err(Quit)
        }
        _ => Ok(()),
    }
}

const TEST: &str = "\
#include \"../src/uart.h\"

#include <assert.h>

int main(void)
{
    uart_t u = {0};

    assert(uart_init(&u, 115200u) == 0);
    assert(u.brr == UART_CLK / 115200u);
    assert(uart_init(&u, 0u) != 0);
    assert(uart_init(&u, UART_CLK) != 0);
    return 0;
}
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_row_never_wraps() {
        assert_eq!(tail("abc", 5), "abc");
        assert_eq!(tail("abcdef", 3), "…def");
        assert_eq!(tail("改成參數", 5), "…參數");
        assert_eq!(tail("", 5), "");
    }
}
