//! 介面的語言。原文是繁體中文，直接寫在程式裡；其他語言是 `assets/lang/` 裡的 PO 檔，
//! 網頁也用同一份。
//!
//! 要加新的語言：複製 `assets/lang/en.po`，用 Poedit 或文字編輯器翻譯每個 `msgstr`，
//! 再加進 [`Lang`]。漏翻或參數數量不對，測試會指出來。

use std::collections::HashMap;
use std::fmt::{Display, Write};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lang {
    #[default]
    #[serde(rename = "zh-TW")]
    Zh,
    #[serde(rename = "en")]
    En,
}

impl Lang {
    pub const ALL: [Lang; 2] = [Lang::Zh, Lang::En];

    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh-TW",
            Lang::En => "en",
        }
    }

    /// 用那個語言自己的寫法。
    pub fn name(self) -> &'static str {
        match self {
            Lang::Zh => "中文",
            Lang::En => "English",
        }
    }

    /// `zh_TW.UTF-8`、`en`、`en-US` 這類寫法。看不出來的回傳 `None`。
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().to_ascii_lowercase();
        match s.split(['_', '-', '.', '@']).next().unwrap_or("") {
            "" | "c" | "posix" => None,
            "zh" => Some(Lang::Zh),
            // 還沒有翻譯的語言，英文比中文好懂
            _ => Some(Lang::En),
        }
    }

    /// 系統設定的語言。
    pub fn system() -> Self {
        let set = |k: &&str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let said = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(set);
        said.and_then(|s| Lang::parse(&s)).unwrap_or_default()
    }

    /// 整份翻譯，給網頁用。中文就是原文，所以是空的。
    pub fn words(self) -> HashMap<&'static str, &'static str> {
        self.table().cloned().unwrap_or_default()
    }

    fn table(self) -> Option<&'static HashMap<&'static str, &'static str>> {
        static EN: OnceLock<HashMap<&str, &str>> = OnceLock::new();
        match self {
            Lang::Zh => None,
            Lang::En => Some(EN.get_or_init(|| parse(EN_TEXT).into_iter().collect())),
        }
    }
}

pub const EN_TEXT: &str = include_str!("../assets/lang/en.po");

/// 讀 gettext 的 PO 檔。只用到 `msgid`、`msgstr` 和接在後面的字串，其他行都略過。
pub fn parse(text: &str) -> Vec<(&'static str, &'static str)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut second = false;
    for l in text.lines().map(str::trim) {
        let quoted = if let Some(q) = l.strip_prefix("msgid ") {
            out.push(Default::default());
            second = false;
            q
        } else if let Some(q) = l.strip_prefix("msgstr ") {
            second = true;
            q
        } else {
            l
        };
        // PO 的字串寫法和 JSON 一樣
        let Ok(part) = serde_json::from_str::<String>(quoted) else { continue };
        if let Some((k, v)) = out.last_mut() {
            *(if second { v } else { k }) += &part;
        }
    }
    let keep = |s: String| -> &'static str { s.leak() };
    out.into_iter().filter(|(k, v)| !k.is_empty() && !v.is_empty()).map(|(k, v)| (keep(k), keep(v))).collect()
}

static NOW: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
thread_local! {
    /// 測試同時跑好幾種語言，所以每個執行緒各自設定
    static HERE: std::cell::Cell<Option<Lang>> = const { std::cell::Cell::new(None) };
}

pub fn set(l: Lang) {
    #[cfg(test)]
    HERE.with(|h| h.set(Some(l)));
    #[cfg(not(test))]
    NOW.store(l as u8, Ordering::Relaxed);
}

pub fn now() -> Lang {
    #[cfg(test)]
    if let Some(l) = HERE.with(std::cell::Cell::get) {
        return l;
    }
    Lang::ALL[usize::from(NOW.load(Ordering::Relaxed)) % Lang::ALL.len()]
}

/// 換成目前的語言。
pub fn tr(zh: &'static str) -> &'static str {
    find(zh).unwrap_or(zh)
}

/// 目前的語言有沒有這句話。中文就是原文，所以沒有。
pub fn find(zh: &str) -> Option<&'static str> {
    now().table()?.get(zh).copied()
}

/// 執行時才知道內容的文字，例如指令的說明。
pub fn say(zh: &str) -> String {
    find(zh).map_or_else(|| zh.into(), Into::into)
}

/// 暫時換成某個語言做一件事，例如寫說明給用英文派工的人。
pub fn speak(l: Lang, zh: &str, args: &[&dyn Display]) -> String {
    fill(l.table().and_then(|t| t.get(zh).copied()).unwrap_or(zh), args)
}

/// 「a、b、c」或「a, b, c」。
pub fn list<S: AsRef<str>>(items: &[S]) -> String {
    let comma = match now() {
        Lang::Zh => COMMA,
        Lang::En => ", ",
    };
    items.iter().map(AsRef::as_ref).collect::<Vec<_>>().join(comma)
}

const COMMA: &str = "、";

/// 把參數填進 `{}`。順序不同時寫 `{1}`，`{0|file|files}` 依照數量選單複數。
pub fn fill(template: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut c = template.char_indices().peekable();
    let mut next = 0;
    while let Some((i, ch)) = c.next() {
        match ch {
            '{' | '}' if c.next_if(|x| x.1 == ch).is_some() => out.push(ch),
            '{' => {
                let end = template[i..].find('}').map_or(template.len(), |e| i + e);
                let inside = &template[i + 1..end];
                while c.next_if(|x| x.0 <= end).is_some() {}
                let mut parts = inside.split('|');
                let n = parts.next().unwrap_or("");
                let at = if n.is_empty() {
                    next += 1;
                    next - 1
                } else {
                    n.parse().unwrap_or(usize::MAX)
                };
                let Some(arg) = args.get(at) else { continue };
                match (parts.next(), parts.next()) {
                    (Some(one), Some(many)) => out += if arg.to_string() == "1" { one } else { many },
                    _ => drop(write!(out, "{arg}")),
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

/// `trf!("「{}」做完了", name)`：先換語言，再填參數。
#[macro_export]
macro_rules! trf {
    ($zh:literal $(, $arg:expr)* $(,)?) => {
        $crate::lang::fill($crate::lang::tr($zh), &[$(&$arg as &dyn std::fmt::Display),*])
    };
}
pub use trf;

/// 之後才會用 `speak` 翻譯的原文。只是標出來，讓測試找得到。
#[macro_export]
macro_rules! later {
    ($zh:literal) => {
        $zh
    };
}
pub use later;

// ------------------------------------------------------------------ 給別人看的文字
//
// hub 和 node 送出去的文字會給很多人看，每個人的語言不一樣，所以先不翻譯：
// 把原文和參數包起來，到了每個人自己的畫面上，再用 `show` 換成他的語言。

const MARK: char = '\u{1}';

pub fn pack(zh: &str, args: &[&dyn Display]) -> String {
    let mut all = vec![zh.to_string()];
    all.extend(args.iter().map(ToString::to_string));
    format!("{MARK}{}", serde_json::to_string(&all).unwrap_or_default())
}

/// 先不翻譯（translate later）。
pub fn tl(zh: &'static str) -> String {
    pack(zh, &[])
}

/// 和 `trf!` 一樣，但是先不翻譯。
#[macro_export]
macro_rules! tlf {
    ($zh:literal $(, $arg:expr)* $(,)?) => {
        $crate::lang::pack($zh, &[$(&$arg as &dyn std::fmt::Display),*])
    };
}
pub use tlf;

/// 和 `list` 一樣，但是先不翻譯。
pub fn list_later<S: AsRef<str>>(items: &[S]) -> String {
    let all: Vec<&str> = items.iter().map(AsRef::as_ref).collect();
    pack(COMMA, &all.iter().map(|s| s as &dyn Display).collect::<Vec<_>>())
}

/// 去掉記號。別人寫的文字不能假裝是程式說的話。
pub fn plain(text: &str) -> String {
    text.replace(MARK, "")
}

/// 太長的文字截短。包起來的只截參數，才不會解不開。
pub fn clip(text: &str, most: usize) -> String {
    let short = |s: &str| s.chars().take(most).collect::<String>();
    let Some(raw) = text.strip_prefix(MARK) else { return short(&plain(text)) };
    let Ok(all) = serde_json::from_str::<Vec<String>>(raw) else { return short(raw) };
    let all: Vec<String> = all.iter().take(8).map(|s| clip(s, most)).collect();
    format!("{MARK}{}", serde_json::to_string(&all).unwrap_or_default())
}

/// 錯誤的完整說明，換成目前的語言。
pub fn why(e: &anyhow::Error) -> String {
    show(&format!("{e:#}"))
}

/// 整行 JSON 裡的文字都換成目前的語言。大部分的訊息沒有記號，原樣傳回去。
pub fn show_line(line: Vec<u8>) -> Vec<u8> {
    fn walk(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::String(s) if s.contains(MARK) => *s = show(s),
            serde_json::Value::Array(a) => a.iter_mut().for_each(walk),
            serde_json::Value::Object(o) => o.values_mut().for_each(walk),
            _ => {}
        }
    }
    let marked = line.windows(6).any(|w| w.eq_ignore_ascii_case(b"\\u0001"));
    let Some(mut v) = marked.then(|| serde_json::from_slice(&line).ok()).flatten() else { return line };
    walk(&mut v);
    serde_json::to_vec(&v).unwrap_or(line)
}

/// 換成目前的語言。不是包起來的部分照原樣，因為錯誤訊息常常是好幾段接在一起。
pub fn show(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(MARK) {
        out += &rest[..i];
        let raw = &rest[i + MARK.len_utf8()..];
        let mut parts = serde_json::Deserializer::from_str(raw).into_iter::<Vec<String>>();
        let Some(Ok(all)) = parts.next() else {
            rest = raw;
            continue;
        };
        rest = &raw[parts.byte_offset()..];
        let Some((zh, args)) = all.split_first() else { continue };
        let args: Vec<String> = args.iter().map(|a| show(a)).collect();
        if zh == COMMA {
            out += &list(&args);
            continue;
        }
        let args: Vec<&dyn Display> = args.iter().map(|a| a as &dyn Display).collect();
        out += &fill(find(zh).unwrap_or(zh), &args);
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::path::Path;

    use super::*;

    fn cjk(s: &str) -> bool {
        s.chars().any(|c| matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}'))
    }

    /// 程式裡的字串：前面的文字、內容。註解和測試不算。
    fn literals(code: &str) -> Vec<(&str, String)> {
        let code = code.split("#[cfg(test)]\nmod tests {").next().unwrap_or("");
        let code = code.split("#[cfg(test)]\npub mod tests {").next().unwrap_or("");
        let (b, mut i, mut out) = (code.as_bytes(), 0, Vec::new());
        while i < b.len() {
            match b[i] {
                b'/' if b[i..].starts_with(b"//") => i += code[i..].find('\n').unwrap_or(b.len() - i),
                b'\'' if b.get(i + 1) == Some(&b'\\') => i += 2 + code[i + 2..].find('\'').unwrap_or(0).max(1) + 1,
                b'\'' if code[i + 1..].chars().nth(1) == Some('\'') => {
                    i += code[i + 1..].char_indices().nth(1).unwrap().0 + 2
                }
                b'r' if b[i..].starts_with(b"r#\"") => i += 3 + code[i + 3..].find("\"#").unwrap() + 2,
                b'"' => {
                    let (from, mut text) = (i, String::new());
                    let mut c = code[i + 1..].char_indices().peekable();
                    while let Some((k, ch)) = c.next() {
                        i = from + 1 + k + ch.len_utf8();
                        match ch {
                            '"' => break,
                            '\\' => {
                                let e = c.next().unwrap().1;
                                match e {
                                    'n' => text.push('\n'),
                                    '\n' => while c.next_if(|x| x.1.is_whitespace()).is_some() {},
                                    '"' | '\\' => text.push(e),
                                    _ => text += &format!("\\{e}"),
                                }
                            }
                            _ => text.push(ch),
                        }
                    }
                    out.push((&code[..from], text));
                }
                _ => i += 1,
            }
        }
        out
    }

    fn files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                files(&e.path(), out);
            } else {
                out.push(e.path());
            }
        }
        out.sort();
    }

    /// 所有要翻譯的文字，以及它在哪裡。
    fn used() -> Vec<(String, String)> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut all = Vec::new();
        files(&root.join("src"), &mut all);
        let mut out: Vec<(String, String)> = Vec::new();
        let mut loose = Vec::new();
        for f in all.iter().filter(|f| !f.ends_with("tests.rs") && !f.ends_with("src/lang.rs")) {
            let name = f.strip_prefix(root).unwrap().to_string_lossy().into_owned();
            for (before, text) in literals(&std::fs::read_to_string(f).unwrap()).into_iter().filter(|l| cjk(&l.1)) {
                let b = before.trim_end();
                if ["tr(", "tl(", "trf!(", "tlf!(", "later!("].iter().any(|m| b.ends_with(m)) {
                    assert!(!text.contains("\\x1b"), "{name}：控制碼不要寫在要翻譯的文字裡：{text}");
                    out.push((name.clone(), text));
                    continue;
                }
                // 只有標點的、給寫程式的人看的、用來比對別人的畫面的，以及兩種語言都要找得到的
                let fine = !text.chars().any(|c| matches!(c, '\u{3040}'..='\u{9fff}'))
                    || ["expect(", "unreachable!(", "add("].iter().any(|m| b.ends_with(m))
                    // 指令的說明一行一行翻譯
                    || name.ends_with("cli/mod.rs") && text.starts_with("colla：")
                    || name.ends_with("node/screen.rs")
                    || name.ends_with("sprite.rs")
                    || name.ends_with("palette.rs") && !b.ends_with('(');
                if !fine {
                    loose.push(format!("{name}：{text}"));
                }
            }
        }
        assert!(loose.is_empty(), "這些文字沒有用 tr 之類的包起來：\n{}", loose.join("\n"));
        for s in &crate::sprite::atlas().all {
            out.extend(s.say.iter().chain(s.pet.then_some(&s.name)).map(|t| ("assets/sprites.txt".into(), t.clone())));
        }
        for t in crate::cli::texts() {
            out.push(("src/cli/mod.rs".into(), t));
        }
        for f in ["index.html", "login.html"] {
            let text = std::fs::read_to_string(root.join("web").join(f)).unwrap();
            let keys = text.split("{{").skip(1).map(|p| p.split("}}").next().unwrap().to_string());
            out.extend(keys.filter(|k| cjk(k)).map(|k| (format!("web/{f}"), k)));
        }
        let js = std::fs::read_to_string(root.join("web/app.js")).unwrap();
        for m in ["t(\"", "tf(\""] {
            for (i, _) in
                js.match_indices(m).filter(|(i, _)| !js[..*i].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
            {
                let text: String = js[i + m.len()..].split('"').next().unwrap().into();
                if cjk(&text) {
                    out.push(("web/app.js".into(), text));
                }
            }
        }
        out
    }

    /// 每個參數的編號：`{}` 依序，`{1}` 指定。
    fn holes(s: &str) -> Vec<usize> {
        let mut next = 0;
        let s = s.replace("{{", "").replace("}}", "");
        let mut out: Vec<usize> = s
            .split('{')
            .skip(1)
            .map(|p| {
                let n = p.split(['}', '|']).next().unwrap();
                if n.is_empty() {
                    next += 1;
                    next - 1
                } else {
                    n.parse().unwrap()
                }
            })
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    #[test]
    fn everything_is_translated() {
        let table: BTreeMap<_, _> = parse(EN_TEXT).into_iter().collect();
        let used = used();
        // 整理 PO 檔的時候，用它取得所有原文和順序
        if let Ok(to) = std::env::var("COLLA_ALL") {
            std::fs::write(to, serde_json::to_string(&used).unwrap()).unwrap();
        }
        let mut seen = HashSet::new();
        let missing: Vec<_> = used.iter().filter(|(_, k)| seen.insert(k) && !table.contains_key(k.as_str())).collect();
        assert!(missing.is_empty(), "英文還沒翻譯 {} 句，例如：{:#?}", missing.len(), &missing[..missing.len().min(5)]);
        let extra: Vec<_> = table.keys().filter(|k| !seen.contains(&k.to_string())).collect();
        assert!(extra.is_empty(), "這些翻譯已經沒有用到：{extra:#?}");
        for (k, v) in &table {
            assert_eq!(holes(k), holes(v), "參數對不起來：{k} → {v}");
            assert!(!cjk(v), "英文裡還有中文：{k} → {v}");
        }
    }

    #[test]
    fn fills_in_any_order_and_picks_plurals() {
        assert_eq!(fill("{} of {}", &[&3, &"x"]), "3 of x");
        assert_eq!(fill("{1} ← {0}", &[&"a", &"b"]), "b ← a");
        assert_eq!(fill("{} {0|file|files}", &[&1]), "1 file");
        assert_eq!(fill("{} {0|file|files}", &[&2]), "2 files");
        assert_eq!(fill("{{x}} {}", &[&"{}"]), "{x} {}", "參數裡的括號不再處理");
    }

    #[test]
    fn later_texts_are_shown_in_each_language() {
        let inner = tlf!("超過 {} 分鐘", 60);
        let line = format!("#7：{}（{}）", inner, "原樣 [x]");
        set(Lang::Zh);
        assert_eq!(show(&line), "#7：超過 60 分鐘（原樣 [x]）");
        let nested = tlf!("{} 婉拒：{}", "amy", inner);
        assert_eq!(show(&nested), "amy 婉拒：超過 60 分鐘");
        assert_eq!(show(&list_later(&["a", "b"])), "a、b");
        set(Lang::En);
        assert_eq!(show(&nested), "amy declined: Took longer than 60 minutes");
        assert_eq!(show(&list_later(&["a", "b"])), "a, b");
        // 整行 JSON 一起換，也不會動到其他內容
        let json = serde_json::json!({ "text": nested, "n": 3, "list": [inner, "照舊"] });
        let shown: serde_json::Value = serde_json::from_slice(&show_line(serde_json::to_vec(&json).unwrap())).unwrap();
        assert_eq!(shown["text"], "amy declined: Took longer than 60 minutes");
        assert_eq!((&shown["n"], &shown["list"][1]), (&serde_json::json!(3), &serde_json::json!("照舊")));
        set(Lang::Zh);
        // 壞掉的內容不會讓程式停下來
        assert_eq!(show("\u{1}[\"x"), "[\"x");
        assert_eq!(plain(&nested).chars().next(), Some('['));
    }

    #[test]
    fn clipping_keeps_texts_whole() {
        let long = tlf!("跑 {}", "x".repeat(500));
        assert_eq!(show(&clip(&long, 20)), format!("跑 {}", "x".repeat(20)));
        assert_eq!(clip(&"字".repeat(50), 10).chars().count(), 10);
    }

    #[test]
    fn system_languages() {
        assert_eq!(Lang::parse("zh_TW.UTF-8"), Some(Lang::Zh));
        assert_eq!(Lang::parse("en-US"), Some(Lang::En));
        assert_eq!(Lang::parse("ja_JP.UTF-8"), Some(Lang::En), "還沒有日文，先用英文");
        assert_eq!((Lang::parse("C.UTF-8"), Lang::parse("")), (None, None));
    }
}
