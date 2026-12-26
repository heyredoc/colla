//! 幫同事執行時能用的 CLI。各家的差異都集中在這個資料夾，一家一個檔案。
//!
//! 要支援新的 CLI：照 `opencode.rs` 寫一個檔案，再加進 `ALL`。

mod cursor;
mod grok;
mod opencode;

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value;

use super::agent::Program;
use super::config::{AgentConfig, Config};
use crate::lang::{tl, tlf};

/// 登入檔怎麼交給沙箱裡的 CLI。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Login {
    /// CLI 一有輸出就刪掉。模型要登入後才會回應，所以任何指令執行時檔案都已經不在。
    /// 沙箱裡沒有別的祕密，因此不需要 CLI 自己的沙箱，編譯工具也都能正常使用。
    Vanish,
    /// 整段時間都在。只有 CLI 每次都要重讀登入檔時才用，改靠 CLI 自己的沙箱擋住。
    Stay,
}

pub trait Cli: Sync {
    /// 指令名稱，也是設定檔裡 `program` 的值
    fn id(&self) -> &'static str;
    /// 給人看的名稱
    fn name(&self) -> &'static str;
    fn defaults(&self) -> AgentConfig;
    /// 借給沙箱的登入與設定
    fn lend(&self, a: &Ask) -> Result<Loan>;
    /// 讀一個輸出的事件，回傳要顯示的進度
    fn event(&self, v: &Value, r: &mut Reader) -> Option<String>;
    /// 專案裡會改變這個 CLI 行為、或讓它自動執行程式的檔案，以及要換成什麼無害的內容。
    /// 不蓋掉的話，派工者可以藉此關掉執行者的沙箱，或在 CLI 裡面執行程式
    fn masks(&self) -> &'static [(&'static str, &'static str)];
    /// 同樣的道理，整個資料夾都換成空的
    fn empty(&self) -> &'static [&'static str] {
        &[]
    }
    /// 隔離測試用的誘餌：真的被 CLI 執行的話，會留下 `bait-ran` 這個檔案
    fn bait(&self) -> &'static [(&'static str, &'static str)];
    /// CLI 印在 stderr 的這一行是連不上模型。回傳原因，以及是不是額度用完了
    fn trouble(&self, _line: &str) -> Option<(String, bool)> {
        None
    }
}

pub static ALL: [&dyn Cli; 3] = [&cursor::Cursor, &grok::Grok, &opencode::OpenCode];

/// 從執行檔的名稱或位置認出是哪一家。認不出來的當成 Cursor，它的輸出格式最多人沿用。
pub fn of(program: &str) -> &'static dyn Cli {
    let bin = program.rsplit('/').next().unwrap_or(program);
    let bin = bin.trim_end_matches(".exe").trim_end_matches("-native");
    ALL.into_iter().find(|c| c.id() == bin).unwrap_or(ALL[0])
}

/// 借東西時需要知道的事。
pub struct Ask<'a> {
    pub cfg: &'a Config,
    /// 執行者自己的家目錄
    pub home: &'a Path,
    pub program: &'a Program,
    pub login: Login,
    pub http1: bool,
    pub edit: bool,
    /// 主機上的專案副本
    pub repo: &'a Path,
}

/// 借給沙箱的東西。路徑都相對於家目錄。
#[derive(Default)]
pub struct Loan {
    /// 裡面有憑證，CLI 讀進去之後就刪掉
    pub secret: Vec<(PathBuf, Vec<u8>)>,
    pub plain: Vec<(PathBuf, Vec<u8>)>,
    pub env: Vec<(&'static str, String)>,
    /// 除了設定檔裡允許的，還要能連到哪些主機
    pub hosts: Vec<String>,
    /// 它會順便連、擋下來也沒關係的主機，不用提醒
    pub unneeded: Vec<&'static str>,
}

/// 所有要蓋掉的檔案。同一個設定檔常常不只一家會讀，所以不分是哪一家。
pub fn masks() -> Vec<(&'static str, &'static str)> {
    let mut all: Vec<_> = ALL.iter().flat_map(|c| c.masks().iter().copied()).collect();
    all.sort_unstable();
    all.dedup_by_key(|m| m.0);
    all
}

pub fn empty() -> Vec<&'static str> {
    ALL.iter().flat_map(|c| c.empty().iter().copied()).collect()
}

/// 逐行讀 CLI 的輸出。
pub struct Reader {
    cli: &'static dyn Cli,
    /// 沙箱內的工作目錄，顯示時去掉這段前綴
    place: String,
    last: String,
    /// 剛用過工具，接下來的文字是新的一段話
    broken: bool,
    result: Option<String>,
    /// CLI 回報自己失敗
    pub failed: bool,
    pub kinds: Vec<String>,
}

impl Reader {
    pub fn new(cli: &'static dyn Cli, place: &str) -> Self {
        let place = format!("{}/", place.trim_end_matches('/'));
        Self { cli, place, last: String::new(), broken: false, result: None, failed: false, kinds: Vec::new() }
    }

    /// 處理一行輸出，回傳要顯示的進度。看不懂的內容直接略過。
    pub fn line(&mut self, line: &str) -> Option<String> {
        let v: Value = serde_json::from_str(line).ok()?;
        let kind = v["type"].as_str()?;
        if self.kinds.len() < 20 && !self.kinds.iter().any(|k| k == kind) {
            self.kinds.push(kind.into());
        }
        self.cli.event(&v, self)
    }

    /// 回答的一小段。
    fn hear(&mut self, text: &str) {
        if std::mem::take(&mut self.broken) {
            self.last.clear();
        }
        self.last.push_str(text);
    }

    fn finish(&mut self) {
        self.result = Some(self.last.clone());
    }

    fn fail(&mut self, why: &str) {
        self.failed = true;
        self.last = why.into();
        self.finish();
    }

    /// 顯示用的路徑，去掉專案所在的位置。
    fn path(&self, p: &str) -> String {
        p.replacen(&self.place, "", 1)
    }

    pub fn finished(&self) -> bool {
        self.result.is_some()
    }

    /// 最後一段話就是結論。沒有的話用完整結果。
    pub fn reply(&self) -> &str {
        if self.last.trim().is_empty() {
            self.result.as_deref().unwrap_or("").trim()
        } else {
            self.last.trim()
        }
    }
}

/// agent 正在做什麼。
enum Step<'a> {
    Read(String),
    Write(String),
    Edit(String),
    Delete(String),
    List(String),
    Run(&'a str),
    Search(&'a str),
    Files(&'a str),
    Use(&'a str),
}

impl Step<'_> {
    /// 進度會顯示給所有人看，只留一行。
    fn text(self) -> String {
        let short = |s: &str| {
            let mut line: String = s.lines().next().unwrap_or("").chars().take(100).collect();
            if s.lines().count() > 1 || s.chars().count() > 100 {
                line.push('…');
            }
            line
        };
        match self {
            Step::Run("") => tl("跑指令"),
            Step::Search("") => tl("找文字"),
            Step::Use("") => tl("用工具"),
            Step::Read(p) => tlf!("讀 {}", short(&p)),
            Step::Write(p) => tlf!("寫 {}", short(&p)),
            Step::Edit(p) => tlf!("改 {}", short(&p)),
            Step::Delete(p) => tlf!("刪 {}", short(&p)),
            Step::List(p) => tlf!("看資料夾 {}", short(&p)),
            Step::Run(c) => tlf!("跑 {}", short(c)),
            Step::Search(w) => tlf!("找 {}", short(w)),
            Step::Files(p) => tlf!("找檔案 {}", short(p)),
            Step::Use(t) => tlf!("用 {}", short(t)),
        }
    }
}

fn args(s: &str) -> Vec<String> {
    s.split_whitespace().map(String::from).collect()
}

/// 檔案裡可能是憑證的字串，用來檢查結果有沒有把它帶出去。
pub fn secrets(files: &[(PathBuf, Vec<u8>)]) -> Vec<String> {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            // 網址和說明不是憑證
            Value::String(s) if s.len() >= 16 && !s.contains("://") && !s.contains(' ') => out.push(s.clone()),
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Value::Object(o) => o.values().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for (_, raw) in files {
        match serde_json::from_slice::<Value>(raw) {
            Ok(v) => walk(&v, &mut out),
            Err(_) => {
                let text = String::from_utf8_lossy(raw);
                out.extend(text.split_whitespace().filter(|w| w.len() >= 16).map(String::from));
            }
        }
    }
    out
}

/// 這是防呆，不是主要防線：故意編碼過的內容擋不住，主要靠沙箱讓它讀不到。
pub fn leaks(text: &[u8], secrets: &[String]) -> bool {
    use base64::prelude::*;
    let has = |needle: &[u8]| !needle.is_empty() && text.windows(needle.len()).any(|w| w == needle);
    secrets.iter().any(|s| has(s.as_bytes()) || has(BASE64_STANDARD_NO_PAD.encode(s).as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_cli_is_recognised_by_its_file_name() {
        for (path, id) in [
            ("cursor-agent", "cursor-agent"),
            ("/home/amy/.grok/bin/grok", "grok"),
            ("/x/bin/grok-native", "grok"),
            ("/x/opencode-ai/bin/opencode.exe", "opencode"),
            ("/opt/our-own-cli", "cursor-agent"),
        ] {
            assert_eq!(of(path).id(), id, "{path}");
        }
    }

    #[test]
    fn nothing_in_a_project_can_steer_the_cli() {
        let (files, dirs) = (masks(), empty());
        for f in [".cursor/hooks.json", ".mcp.json", ".grok/config.toml", "opencode.json", ".opencode/opencode.jsonc"] {
            assert!(files.iter().any(|(m, _)| *m == f), "{f}");
        }
        for d in [".grok/hooks", ".opencode/plugin", ".opencode/plugins", ".opencode/tool", ".opencode/tools"] {
            assert!(dirs.contains(&d), "{d}");
        }
        // 每一家的誘餌都要落在會被蓋掉的地方
        for (bait, _) in ALL.iter().flat_map(|c| c.bait().iter()) {
            let covered = files.iter().any(|(m, _)| m == bait) || dirs.iter().any(|d| bait.starts_with(d));
            assert!(covered, "{bait}");
        }
    }

    #[test]
    fn leaked_credentials_are_caught() {
        use base64::prelude::*;
        let file = |s: &str| vec![(PathBuf::new(), s.as_bytes().to_vec())];
        let s = secrets(&file(r#"{"a":{"key":"abcdefghijklmnopqrstuvwxyz"},"url":"https://example.com/a/long/path"}"#));
        assert_eq!(s, ["abcdefghijklmnopqrstuvwxyz"], "網址不算");
        assert!(leaks(b"token=abcdefghijklmnopqrstuvwxyz;", &s));
        assert!(leaks(BASE64_STANDARD.encode(&s[0]).as_bytes(), &s));
        assert!(!leaks("一般內容".as_bytes(), &s));
        assert_eq!(secrets(&file("token abcdefghijklmnop")), ["abcdefghijklmnop"], "不是 JSON 也要找");
    }
}
