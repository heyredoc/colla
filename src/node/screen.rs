//! 看懂 agent 的畫面：在做事、在問問題，還是額度用完了；問問題時有哪些答案可以選。
//!
//! 各家 CLI 沒有共同的介面，只能從畫面判斷。規則都從畫面最下面往上看：
//! 輸入框或「按 Esc 中斷」這類字樣出現的地方，代表再上面的問題都已經過去了。

use crate::proto::{Choice, Means};
use crate::tui::text::width;

/// 只看最後這麼多行有字的
const SPAN: usize = 30;
/// 問題的字樣要在最後這麼多行裡
const NEAR: usize = 12;

/// 正在做事時才會出現的字樣。
const BUSY: [&str; 7] = [
    "esc to interrupt",
    "ctrl+c to interrupt",
    "ctrl+c to stop",
    "esc interrupt",
    // Grok 的狀態列
    "[stop]",
    // Gemini：(esc to cancel, 4s)
    "(esc to cancel, ",
    "esc to stop",
];
/// 直接問在最後一行的問題。回答之後，問題會留在上面，所以只看最下面兩行。
const LAST: [&str; 13] = [
    "(y/n",
    "[y/n",
    "(yes/no",
    "(y)es",
    "yes/no",
    "proceed?",
    "press enter to continue",
    "password:",
    "passphrase",
    "是否繼續",
    "要繼續嗎",
    "嗎？ (y",
    "請確認",
];
/// 會佔掉好幾行的選項視窗。回答之後，整塊都會消失。
const BLOCK: [&str; 18] = [
    "(y)",
    "allow this",
    "allow once",
    "allow command",
    "allow execution",
    "run this command",
    "waiting for approval",
    "permission required",
    "do you want to",
    "do you trust",
    "would you like to",
    "enter to confirm",
    "enter to select",
    "enter confirm",
    "esc to cancel",
    "esc to decline",
    "to navigate",
    "approve?",
];
/// 沒有編號的選單，下面會有這類說明。
const HINT: [&str; 6] =
    ["enter to confirm", "enter to select", "enter to continue", "enter to submit", "esc to cancel", "esc to decline"];
/// 額度用完的說法，沒有固定格式的。
const SPENT: [&str; 13] = [
    "out of credits",
    "out of usage credits",
    "out of extra usage",
    "usage credits ran out",
    "insufficient credits",
    "insufficient_quota",
    "credit balance is too low",
    "quota exceeded",
    "exhausted your",
    "usage limit has been reached",
    "usage is paused for",
    "額度用完",
    "用量已達上限",
];
/// 選單的游標
const POINTERS: [char; 6] = ['❯', '›', '●', '▶', '>', '→'];

/// 從畫面看出來的事。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    /// 畫面還是空的
    pub bare: bool,
    pub busy: bool,
    pub asking: bool,
    pub spent: bool,
    /// 額度用完的字就在最下面幾行。有些 CLI 會停在那裡，一邊倒數一邊重試
    pub stalled: bool,
    pub picks: Vec<Pick>,
}

/// 一個答案，以及怎麼選它。
#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    pub choice: Choice,
    pub how: How,
    /// 游標正停在這裡
    pub here: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum How {
    /// 按這個鍵就會生效
    Key(char),
    /// 游標要往下移幾列（負的是往上），到了之後才按 Enter
    Move(i32),
    /// 橫排的選項：游標要往右移幾個（負的是往左），到了之後才按 Enter
    Side(i32),
}

struct Line<'a> {
    /// 在畫面上的第幾列
    row: u16,
    /// 去掉外框之後，第一個字在第幾欄
    at: usize,
    text: &'a str,
    low: String,
    /// 和上一行之間有空行
    apart: bool,
}

/// 編號的選項：「❯ 1. Yes」或 Grok 的「3 (●) Yes, proceed」。
struct Row<'a> {
    n: u32,
    here: bool,
    /// 有圓圈可以選。一般的條列不會長這樣
    radio: bool,
    text: &'a str,
}

/// 看真正的畫面。有些選單只用底色標示游標在哪裡，光看字分不出來。
pub fn look(s: &vt100::Screen) -> Look {
    read(&s.contents(), &|row, col| s.cell(row, col).map(vt100::Cell::bgcolor))
}

type Tone<'a> = &'a dyn Fn(u16, u16) -> Option<vt100::Color>;

fn read(screen: &str, tone: Tone) -> Look {
    let all = lines(screen);
    let all = &all[all.len().saturating_sub(SPAN)..];
    let plain = plain(all);
    let boxed = |i: usize| plain.as_ref().is_some_and(|(from, ..)| i >= *from);
    // 這一行以上都是過去的事
    let floor = (0..all.len()).rev().find(|i| !boxed(*i) && (busy(&all[*i]) || composer(&all[*i])));
    let floor = floor.map_or(0, |i| i + 1);
    let below = &all[floor..];

    let mut picks = numbered(below);
    if picks.is_empty() {
        picks = plain.map(|(_, p)| p).unwrap_or_default();
    }
    if picks.is_empty() {
        picks = across(below, tone);
    }
    if picks.is_empty() {
        picks = hinted(below);
    }
    let near = join(&below[below.len().saturating_sub(NEAR)..]);
    let last = join(&below[below.len().saturating_sub(2)..]);
    let asking = !picks.is_empty() || has(&near, &BLOCK) || has(&last, &LAST);
    let tail = &all[all.len().saturating_sub(NEAR)..];
    let stalled = spent(&join(&all[all.len().saturating_sub(3)..]));
    Look { bare: all.is_empty(), busy: tail.iter().any(busy), asking, spent: spent(&join(tail)), stalled, picks }
}

/// 有字的每一行，去掉外框。
fn lines(screen: &str) -> Vec<Line<'_>> {
    let frame = |c: char| c.is_whitespace() || ('\u{2500}'..='\u{259f}').contains(&c);
    let mut out = Vec::new();
    let mut apart = false;
    for (row, l) in screen.lines().enumerate() {
        let text = l.trim_matches(frame);
        if text.is_empty() {
            apart = true;
            continue;
        }
        let head = &l[..text.as_ptr() as usize - l.as_ptr() as usize];
        let row = u16::try_from(row).unwrap_or(u16::MAX);
        out.push(Line { row, at: head.chars().count(), text, low: text.to_lowercase().replace('’', "'"), apart });
        apart = false;
    }
    out
}

/// 接成一段。畫面窄的時候，一句話會折成好幾行。
fn join(lines: &[Line]) -> String {
    lines.iter().map(|l| l.low.as_str()).collect::<Vec<_>>().join(" ")
}

fn has(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| text.contains(w))
}

fn busy(l: &Line) -> bool {
    has(&l.low, &BUSY)
}

/// 去掉前面的游標。回傳剩下的字，以及游標佔掉幾欄。
fn pointed(text: &str) -> Option<(&str, usize)> {
    let mut c = text.chars();
    let rest = c.next().filter(|c| POINTERS.contains(c)).map(|_| c.as_str())?;
    let body = rest.trim_start();
    // 緊接著字的「>」是引用或箭頭，不是游標
    (body.len() < rest.len() || rest.is_empty()).then(|| (body, 1 + rest.chars().count() - body.chars().count()))
}

/// 輸入框：游標後面沒有字，或是打到一半、提示用的字。
fn composer(l: &Line) -> bool {
    let first = l.text.chars().next();
    first.is_some_and(|c| "❯›>".contains(c)) && pointed(l.text).is_some() && row(l.text).is_none()
}

fn row(text: &str) -> Option<Row<'_>> {
    let (body, mut here) = pointed(text).map_or((text, false), |(b, _)| (b, true));
    let digits = body.chars().take_while(char::is_ascii_digit).count();
    if !(1..=2).contains(&digits) {
        return None;
    }
    let (n, rest) = body.split_at(digits);
    let mut radio = false;
    let label = if let Some(r) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
        r
    } else {
        let r = rest.trim_start().strip_prefix('(')?;
        let mark = r.chars().next().filter(|c| "○●◉◯".contains(*c))?;
        here |= "●◉".contains(mark);
        radio = true;
        r[mark.len_utf8()..].strip_prefix(')')?
    };
    let text = label.trim();
    (!text.is_empty()).then_some(Row { n: n.parse().ok()?, here, radio, text })
}

/// 有編號的選單。由下往上，編號要越來越小，而且其中一個有游標，或是有圓圈可以選。
fn numbered(below: &[Line]) -> Vec<Pick> {
    let mut got: Vec<Row> = Vec::new();
    for r in below.iter().rev().filter_map(|l| row(l.text)) {
        if got.last().is_some_and(|b| r.n >= b.n) {
            break;
        }
        got.push(r);
    }
    got.reverse();
    // OpenCode 只用顏色標示游標，要看下面有沒有操作說明
    let told = has(&join(&below[below.len().saturating_sub(2)..]), &["enter submit", "enter confirm"]);
    if got.len() < 2 || !(told || got.iter().any(|r| r.here || r.radio)) {
        return Vec::new();
    }
    let picks = got.iter().filter(|r| r.n < 10 && !typing(r.text)).filter_map(|r| {
        let key = char::from_digit(r.n, 10)?;
        Some(Pick { choice: choice(key.to_string(), r.text), how: How::Key(key), here: r.here })
    });
    picks.collect()
}

/// 選了之後還要自己打字的選項，不能點一下就回答。
fn typing(label: &str) -> bool {
    let l = label.to_lowercase();
    l.starts_with("type ") || l.starts_with("other")
}

/// 沒有編號的選單，例如「❯ No, exit」和「Yes, I trust this folder」。回傳從第幾行開始。
fn plain(all: &[Line]) -> Option<(usize, Vec<Pick>)> {
    let from = all.len().saturating_sub(NEAR);
    let at = (from..all.len()).rev().find(|i| pointed(all[*i].text).is_some())?;
    let (label, w) = pointed(all[at].text)?;
    let hint = join(&all[at + 1..]);
    if label.is_empty() || row(all[at].text).is_some() || !has(&hint, &HINT) || has(&hint, &BUSY) {
        return None;
    }
    // 上下相連、字也對齊的，就是其他選項
    let col = all[at].at + w;
    let same = |i: usize| all[i].at == col && !has(&all[i].low, &HINT);
    let mut top = at;
    while top > 0 && !all[top].apart && same(top - 1) {
        top -= 1;
    }
    let mut end = at + 1;
    while end < all.len() && !all[end].apart && same(end) {
        end += 1;
    }
    if end - top < 2 {
        return None;
    }
    let picks = (top..end).map(|i| {
        let text = if i == at { label } else { all[i].text };
        let how = How::Move(i as i32 - at as i32);
        Pick { choice: choice((i - top + 1).to_string(), text), how, here: i == at }
    });
    Some((top, picks.collect()))
}

/// 橫排的選項，例如 OpenCode 的「Allow once   Allow always   Reject      ⇆ select  enter confirm」。
fn across(below: &[Line], tone: Tone) -> Vec<Pick> {
    let near = &below[below.len().saturating_sub(NEAR)..];
    let Some(l) = near.iter().rev().find(|l| l.low.contains("⇆ select") && l.low.contains("enter confirm")) else {
        return Vec::new();
    };
    // 每一段字，以及它在第幾欄
    let mut parts = Vec::new();
    let mut rest = l.text;
    while !rest.is_empty() {
        let end = rest.find("  ").unwrap_or(rest.len());
        let col = l.at + width(&l.text[..l.text.len() - rest.len()]);
        parts.push((u16::try_from(col).unwrap_or(u16::MAX), &rest[..end]));
        rest = rest[end..].trim_start();
    }
    let Some(help) = parts.iter().position(|(_, t)| t.contains('⇆') || t.contains("ctrl+")) else {
        return Vec::new();
    };
    let base = tone(l.row, parts[help].0);
    let labels = &parts[..help];
    let lit = |col: u16| tone(l.row, col) != base;
    let now = labels.iter().position(|(c, _)| lit(*c)).unwrap_or(0) as i32;
    let picks = labels.iter().enumerate().map(|(i, (col, text))| Pick {
        choice: choice((i + 1).to_string(), text),
        how: How::Side(i as i32 - now),
        here: lit(*col),
    });
    if labels.len() < 2 {
        Vec::new()
    } else {
        picks.collect()
    }
}

/// 按鍵寫在後面的選項：舊版 Cursor 的「→ Run (once) (y)」和「Skip (esc or n)」，
/// 還有 Grok 信任資料夾那一頁的「Yes, proceed      y」。
fn hinted(below: &[Line]) -> Vec<Pick> {
    let near = &below[below.len().saturating_sub(NEAR)..];
    let find = |key: char| {
        near.iter().rev().find_map(|l| {
            let body = pointed(l.text).map_or(l.text, |(b, _)| b);
            let (head, tail) = body.rsplit_once(' ')?;
            // 「(esc or n)」的最後一段是「n)」
            let mark = tail.trim_start_matches('(').to_lowercase();
            let bracket = mark.strip_suffix(')').is_some_and(|k| k.chars().eq([key])) && body.contains('(');
            let column = mark.chars().eq([key]) && head.ends_with("  ");
            let label = if column { head.trim_end() } else { body };
            (bracket || column).then(|| Pick {
                choice: choice(key.to_string(), label),
                how: How::Key(key),
                here: false,
            })
        })
    };
    match (find('y'), find('n')) {
        (Some(y), Some(n)) => vec![y, n],
        _ => Vec::new(),
    }
}

fn choice(key: String, label: &str) -> Choice {
    // 後面隔很開的是說明
    let mut text = label.split("  ").next().unwrap_or(label).trim();
    // 結尾括號裡的按鍵說明不用顯示
    while let Some((head, tail)) = text.strip_suffix(')').and_then(|t| t.rsplit_once(" (")) {
        let t = tail.to_lowercase();
        if t.chars().count() > 3 && !["esc", "shift+", "ctrl+", "tab", "type to"].iter().any(|k| t.starts_with(k)) {
            break;
        }
        text = head.trim_end();
    }
    Choice { key, means: means(text), text: text.into() }
}

/// 這個答案的意思。分得出「只同意這一次」和「以後都不再問」，才不會不小心全部放行。
fn means(label: &str) -> Means {
    let l = label.to_lowercase().replace('’', "'");
    let starts = |w: &[&str]| w.iter().any(|w| l.starts_with(w));
    let lasting = [
        "always",
        "never",
        "don't ask",
        "do not ask",
        "all edits",
        "this session",
        "auto mode",
        "auto-accept",
        "everything",
        "以後",
        "永遠",
        "一律",
        "不再",
    ];
    if has(&l, &lasting) {
        Means::Always
    } else if starts(&[
        "yes", "allow", "approve", "accept", "run", "proceed", "continue", "ok", "是", "允許", "同意", "執行",
    ]) {
        Means::Yes
    } else if starts(&["no", "reject", "deny", "decline", "cancel", "skip", "否", "不", "拒絕", "取消"]) {
        Means::No
    } else {
        Means::Other
    }
}

/// 這段字（小寫）是不是在說額度用完了。
pub fn spent(text: &str) -> bool {
    // 「hit your weekly limit」「reached your usage limit」，中間的字各家不同
    let capped = ["hit your", "reached your", "exceeded your"].iter().any(|w| {
        text.match_indices(w).any(|(i, _)| {
            let after: String = text[i + w.len()..].chars().take(40).collect();
            has(&after, &["limit", "quota", "budget", "premium request"])
        })
    });
    let reached =
        ["usage", "hour", "weekly", "session", "spend"].iter().any(|w| text.contains(&format!("{w} limit reached")));
    capped || reached || has(text, &SPENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(screen: &str) -> Look {
        super::read(screen, &|_, _| None)
    }

    fn texts(l: &Look) -> Vec<(&str, &str, Means)> {
        l.picks.iter().map(|p| (p.choice.key.as_str(), p.choice.text.as_str(), p.choice.means)).collect()
    }

    /// 以下是真的 CLI 在 2026-12 的畫面。

    #[test]
    fn claude_code_asks_before_running_a_command() {
        let l = read(
            "❯ 把 uart 的鮑率改成參數\n\n● 先跑一次測試看看。\n\n● Running the UART tests\n  ⎿  $ make test-uart && echo done\n\n\
             ────────────────\n Bash command\n Run the UART tests\n\n╌╌╌╌╌╌╌╌\n make test-uart && echo done\n╌╌╌╌╌╌╌╌\n\n \
             Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don’t ask again for: make test-uart *\n   \
             3. Yes, and switch to auto mode · auto mode handles these prompts for you\n   4. No\n\n \
             tab to amend · esc to cancel\n",
        );
        assert!(l.asking && !l.busy && !l.spent);
        let got = texts(&l);
        assert_eq!(got[0], ("1", "Yes", Means::Yes));
        assert_eq!((got[1].0, got[1].2), ("2", Means::Always));
        assert_eq!(got[2].2, Means::Always);
        assert_eq!(got[3], ("4", "No", Means::No));
        assert_eq!(l.picks[3].how, How::Key('4'));
    }

    #[test]
    fn claude_code_menus_without_numbers() {
        let l = read(
            "──────────\n  Make auto mode your default permission mode?\n\n  Auto mode lets Claude handle prompts.\n\n  \
             ❯ Yes, set auto mode as my default permission mode\n    No, keep manual mode\n\n  \
             enter to confirm · esc to decline\n",
        );
        assert!(l.asking);
        assert_eq!(
            texts(&l),
            [
                ("1", "Yes, set auto mode as my default permission mode", Means::Always),
                ("2", "No, keep manual mode", Means::No)
            ]
        );
        assert_eq!((l.picks[0].how, l.picks[1].how), (How::Move(0), How::Move(1)));
        let l = read(
            " Trust this folder?\n\n /home/real/uart-fw\n\n Files here can run code without asking.\n\n ❯ No, exit\n   \
             Yes, I trust this folder\n\n enter to confirm · esc to cancel\n",
        );
        assert_eq!(l.picks[1].how, How::Move(1));
        assert_eq!(texts(&l)[1], ("2", "Yes, I trust this folder", Means::Yes));
    }

    #[test]
    fn claude_code_questions_offer_their_options() {
        let l = read(
            "● 先確認一件事。\n───────\n  Ask · Baud\n\n  鮑率要用哪一個？\n\n  ❯ 1. 115200\n       最常見\n    2. 921600\n       \
             比較快\n    3. Type something else\n\n  ↑/↓ to navigate · enter to select · esc to cancel\n",
        );
        assert_eq!(texts(&l), [("1", "115200", Means::Other), ("2", "921600", Means::Other)]);
    }

    #[test]
    fn claude_code_working_or_waiting_for_the_next_task_is_not_a_question() {
        let working = "❯ 1. 修 uart\n  2. 補測試\n\n✽ Mulling…\n\n──────\n❯ \n──────\n  ⏸ manual mode on · esc to interrupt · ← for agents\n";
        let l = read(working);
        assert!(l.busy && !l.asking, "{l:?}");
        // 自己交代的條列，不是選單
        let l = read(
            "❯ 1. 修 uart\n  2. 補測試\n\n● 好的，我知道了。\n\n✻ Cooked for 0s · done 8:45 PM\n\n──────\n❯ \n──────\n  \
             ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents\n",
        );
        assert!(!l.busy && !l.asking, "{l:?}");
        // 回答裡的條列和問句也不是
        let l = read("● 1. 先讀檔案\n  2. 再修改\n  Do you want to go on?\n\n──────\n❯ \n──────\n  ? for shortcuts\n");
        assert!(!l.asking, "{l:?}");
    }

    #[test]
    fn grok_build_asks_while_its_spinner_keeps_turning() {
        let l = read(
            "     ❯ 指令測試                                                  8:53 PM\n\n     ◆ Running 跑 UART 測試\n\n    \
             ◆ 跑 UART 測試… 7.5s                                    7.9s ⇣120 [↓][stop]\n  ┃\n  ┃  ›  跑 UART 測試\n  \
             ┃  │ make test-uart && echo done\n  ┃  ← widen scope · e edit pattern\n  ┃\n  ┃  1 (○) Always allow: make test-uart\n  \
             ┃  3 (●) Yes, proceed\n  ┃  4 (○) No, reject (type to add feedback)\n  ┃  5 (○) Never allow: make test-uart\n  \
             ┃    (○) Yes, and don't ask again for anything (always-approve mode)\n  ┃\n  \
             1/5:select  │  Tab:next option  │  ←:scope  │  e:edit pattern  │  Ctrl+c:cancel\n",
        );
        assert!(l.asking, "{l:?}");
        assert_eq!(
            texts(&l),
            [
                ("1", "Always allow: make test-uart", Means::Always),
                ("3", "Yes, proceed", Means::Yes),
                ("4", "No, reject", Means::No),
                ("5", "Never allow: make test-uart", Means::Always),
            ]
        );
        // 游標停在最危險的那一列，也不會送出 Enter
        let l = read(
            "  ┃  ›  Allow Edit to src/baud.h?\n  ┃\n  ┃  2 (○) Yes, allow edits in uart-fw/ and memory for this session\n  \
             ┃  3 (○) Yes\n  ┃  4 (○) No, reject (type to add feedback)\n  \
             ┃    (●) Yes, and don't ask again for anything (always-approve mode)\n  ┃\n  2/4:select  │  Ctrl+c:cancel\n",
        );
        assert_eq!(texts(&l)[1], ("3", "Yes", Means::Yes));
        assert_eq!(texts(&l)[0].2, Means::Always);
    }

    #[test]
    fn grok_build_questions_and_ordinary_screens() {
        let l = read(
            "    ◆ Waiting for answers: 鮑率要用哪一個？…                  0.3s ⇣120 [stop]\n  ┃\n  ┃  鮑率要用哪一個？\n  ┃\n  \
             ┃  1 (○) 115200  最常見\n  ┃  2 (○) 921600  比較快\n  ┃  z (○) Type your answer here\n  ┃\n  \
             ┃  ↑/↓ navigate · y copy                   Enter:submit\n  ┃\n  Tab:next answer  │  Esc:scrollback\n",
        );
        assert!(l.asking, "{l:?}");
        let idle = "     Worked for 1.2s\n\n  ╭──────╮\n  │ ❯ 先跑一次測試看看。                 │\n  ╰──────╯\n  \
                    Tab/→:accept suggestion  │  Shift+Tab:mode  │  Ctrl+x:shortcuts\n";
        assert_eq!(read(idle), Look::default());
        let busy =
            "    ⠴ Waiting for response… 4.8s                 4.8s ⇣1.32k [stop]\n  ╭──────╮\n  │ ❯         │\n  \
                    ╰──────╯\n  Shift+Tab:mode  │  Ctrl+c:cancel  │  Ctrl+x:shortcuts\n";
        let l = read(busy);
        assert!(l.busy && !l.asking);
    }

    #[test]
    fn grok_build_asks_whether_to_trust_the_folder() {
        let l = read(
            "                            Do you trust the contents of this directory?\n\n                                         \
             /home/real/uart-fw\n\n                                   Yes, proceed                 y\n                                   \
             No, quit                     n\n\n                                                      Grok Build  1.0.116\n",
        );
        assert_eq!(texts(&l), [("y", "Yes, proceed", Means::Yes), ("n", "No, quit", Means::No)]);
        assert!(l.asking);
    }

    #[test]
    fn codex_asks_and_works() {
        let l = read(
            "› 指令測試\n\n• 先跑一次測試看看。\n\n    ▸ Running make test-uart && echo done\n\n  \
             Would you like to run the following command?\n\n  Environment: local\n\n  Reason: 跑 UART 測試\n\n  \
             $ make test-uart && echo done\n\n› 1. Yes, proceed (y)\n  \
             2. Yes, and don't ask again for commands that start with `make test-uart` (p)\n  \
             3. No, and tell Codex what to do differently (esc)\n\n  Press enter to confirm or esc to cancel\n",
        );
        let got = texts(&l);
        assert!(l.asking && !l.busy);
        assert_eq!(got[0], ("1", "Yes, proceed", Means::Yes));
        assert_eq!(got[1].2, Means::Always);
        assert_eq!(got[2], ("3", "No, and tell Codex what to do differently", Means::No));
        let l = read(
            "› 慢慢想\n\n• Working (4s • esc to interrupt)\n\n› Ask Codex to do anything\n\n  stand-in default · ~/uart-fw\n  \
             ← for agents · ? for shortcuts\n",
        );
        assert!(l.busy && !l.asking);
    }

    #[test]
    fn opencode_shows_its_options_in_a_row() {
        let text = "  ┃  指令測試\n  ┃\n     先跑一次測試看看。\n     $ make test-uart && echo done\n     ▣  Build · Stand-in\n  ┃\n  \
                    ┃  △ Permission required\n  ┃    # Shell command\n  ┃\n  ┃  $ make test-uart && echo done\n  ┃\n  ┃\n  \
                    ┃   Allow once   Allow always   Reject                       ctrl+f fullscreen  ⇆ select  enter confirm\n  ┃\n";
        // 反白的選項底色和其他字不一樣
        let lit = |from: u16, to: u16| move |_: u16, c: u16| Some(vt100::Color::Idx(u8::from((from..to).contains(&c))));
        let l = super::read(text, &lit(5, 17));
        assert!(l.asking && !l.busy);
        assert_eq!(
            texts(&l),
            [("1", "Allow once", Means::Yes), ("2", "Allow always", Means::Always), ("3", "Reject", Means::No)]
        );
        assert_eq!(
            l.picks.iter().map(|p| (p.how, p.here)).collect::<Vec<_>>(),
            [(How::Side(0), true), (How::Side(1), false), (How::Side(2), false)]
        );
        let l = super::read(text, &lit(18, 32));
        assert_eq!((l.picks[0].how, l.picks[1].here, l.picks[2].how), (How::Side(-1), true, How::Side(1)));
        assert!(!read(text).picks.iter().any(|p| p.here), "看不出游標在哪裡，就不會按 Enter");

        let l = read(
            "     → Asked 1 question\n     ▣  Build · Stand-in\n  ┃\n  ┃  鮑率要用哪一個？\n  ┃\n  ┃  1. 115200\n  ┃     最常見\n  \
             ┃  2. 921600\n  ┃     比較快\n  ┃  3. Type your own answer\n  ┃\n  ┃  ↑↓ select  enter submit  esc dismiss\n  ┃\n",
        );
        assert_eq!(texts(&l), [("1", "115200", Means::Other), ("2", "921600", Means::Other)]);
        let l = read("  ┃  慢慢想\n     ▣  Build · Stand-in\n  ┃\n  ┃  Build · Stand-in\n   ⬝⬝■■■■■■  esc interrupt      ctrl+p commands\n");
        assert!(l.busy && !l.asking);
        let l = read("  ┃  Build · Stand-in\n   ⬝⬝⬝⬝ You have run out of credits or need a subscription. [retrying in 2s attempt #\n");
        assert!(l.spent && l.stalled && !l.asking);
    }

    #[test]
    fn other_layouts() {
        // Gemini
        let l = read("│ Allow execution of: 'make'?\n│ ● 1. Allow once\n│   2. Allow for this session\n│   3. No, suggest changes (esc)\n");
        assert_eq!(texts(&l)[0], ("1", "Allow once", Means::Yes));
        assert_eq!(texts(&l)[2], ("3", "No, suggest changes", Means::No));
        let l = read("⠏ Thinking... (esc to cancel, 4s)\n│ > Type your message │\n");
        assert!(l.busy && !l.asking);
        // 舊版 Cursor
        let l = read("Run this command?\nNot in allowlist: make\n → Run (once) (y)\n   Auto-run everything (shift+tab)\n   Skip (esc or n)\n");
        assert_eq!(texts(&l), [("y", "Run (once)", Means::Yes), ("n", "Skip", Means::No)]);
        // 直接問的問題，回答之後會留在畫面上
        assert!(read("要執行這個指令嗎？ (y/n)\n").asking);
        assert!(read("Add uart.c to the chat? (Y)es/(N)o [Yes]:\n").asking);
        assert!(!read("要執行這個指令嗎？ (y/n)\ny\n通過\n> \n").asking);
        assert!(!read("一切正常\n$ ").asking);
        assert!(!read("1. 先讀檔案\n2. 再修改\n> \n").asking, "一般的條列不算");
        assert!(!read(&format!("Do you want to run it?\n{}", "內容\n".repeat(20))).asking);
    }

    #[test]
    fn prompts_that_wrap_on_narrow_screens() {
        let l = read("  Auto mode can't check actions in this session\n\n  enter to stay in auto mode · shift+tab to leave and stop · esc to\n  cancel\n");
        assert!(l.asking);
        let l = read("■ You’ve hit your usage\nlimit. Try again at 10:54 PM.\n\n› Ask Codex to do anything\n");
        assert!(l.spent && !l.asking);
    }

    #[test]
    fn running_out_of_quota_in_everyones_words() {
        for s in [
            "■ You've hit your usage limit. Try again in 3 days.",
            "You've hit your session limit · resets 3:45pm",
            "You’ve hit your weekly limit · resets Mon 12:00am",
            "You've hit your org's monthly spend limit",
            "5-hour limit reached ∙ resets 3pm",
            "Retry failed: You have run out of credits or need a Grok subscription.",
            "API Error: Credit balance is too low",
            "額度用完了，明天再來",
        ] {
            assert!(read(&format!("{s}\n\n❯ \n")).spent, "{s}");
        }
        for s in ["This hits your UART", "加上 rate limit 的測試", "limit reached 的分支要處理"] {
            assert!(!read(&format!("{s}\n\n❯ \n")).spent, "{s}");
        }
    }
}
