//! 設定檔。先讀全機共用的 `/etc/colla/config.toml`，再用個人的
//! `~/.config/colla/config.toml` 覆蓋。兩個都可以不存在。

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::{agents, cli};
use crate::lang::{self, tl, tlf, Lang};
use crate::proto::Agent;
use crate::sys;
use crate::tui::theme::Theme;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub hub: PathBuf,
    /// 派工交換區
    pub jobs: PathBuf,
    /// 部門共用 skill
    pub skills: PathBuf,
    /// 以唯讀掛進沙箱的開發工具，路徑不變
    pub tools: Vec<PathBuf>,
    pub image: String,
    pub memory: String,
    pub cpus: f32,
    /// 每件工作最長幾分鐘
    pub minutes: u64,
    /// 沙箱能連的主機。`*.` 開頭代表所有子網域
    pub allow_hosts: Vec<String>,
    /// 公司對外的代理伺服器，例如 `http://proxy:8080`。沒寫就看 `HTTPS_PROXY`
    pub upstream_proxy: Option<String>,
    /// repo 超過這個大小（MB）時，只交付目前的檔案，不含歷史
    pub history_mb: u64,
    /// 還沒通過隔離測試時，仍然允許自己逐件核准改檔的工作
    pub allow_unverified: bool,
    pub agent: AgentConfig,
    /// 自己加的 agent，開工時可以選
    pub agents: Vec<Agent>,
    pub ui: UiConfig,
}

/// 終端機畫面的個人喜好。
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    /// 和 Ctrl 一起按的字母，之後再按功能鍵
    pub prefix: char,
    /// 小動物不走動、不主動說話
    pub quiet: bool,
    /// 沒在看這個畫面時，有事就用終端機的桌面通知叫你
    pub notify: bool,
    /// 正在看的時候也響鈴
    pub bell: bool,
    /// 用滑鼠操作。關掉後，滑鼠交還給終端機，可以直接選字
    pub mouse: bool,
    /// 介面的語言。沒寫就看系統設定
    pub lang: Option<Lang>,
    /// 配色。沒寫就跟著終端機
    pub theme: Option<Theme>,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self { prefix: 'b', quiet: false, notify: true, bell: false, mouse: true, lang: None, theme: None }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PromptVia {
    Stdin,
    Arg,
    /// 寫成檔案，再用 `prompt_flag` 指定位置
    File,
}

/// 各家 CLI 的參數不一樣，沒寫的欄位照 `program` 選用對應的預設值。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    /// 開新窗格時的預設指令
    pub command: String,
    /// 在沙箱裡執行派工用的程式
    pub program: String,
    /// 登入檔
    pub credential: String,
    /// 唯讀提問時的參數
    pub ask_args: Vec<String>,
    /// 改檔時的參數
    pub edit_args: Vec<String>,
    /// 登入檔必須一直存在時，額外加上的參數，用來開啟 CLI 自己的沙箱
    pub strict_args: Vec<String>,
    pub prompt: PromptVia,
    /// `prompt = "file"` 時，接在前面的參數
    pub prompt_flag: String,
    /// 用 HTTP/1.1 連線。代理伺服器不支援 HTTP/2 時才需要
    pub http1: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hub: "/run/colla/hub.sock".into(),
            jobs: "/srv/jobs".into(),
            skills: "/srv/skills".into(),
            tools: vec!["/srv/tools".into()],
            image: "localhost/colla-box:1".into(),
            memory: "8g".into(),
            cpus: 4.0,
            minutes: 60,
            // 後面兩個是 Grok Build，也就是改名之後的 Cursor。同步與分享用的 code.grok.com 刻意不放行
            allow_hosts: [
                "*.cursor.sh",
                "cursor.com",
                "*.cursor.com",
                "*.cursorapi.com",
                "*.cursor-cdn.com",
                "cli-chat-proxy.grok.com",
                "auth.x.ai",
            ]
            .map(String::from)
            .to_vec(),
            upstream_proxy: None,
            history_mb: 100,
            allow_unverified: false,
            agent: cli::of("").defaults(),
            agents: Vec::new(),
            ui: UiConfig::default(),
        }
    }
}

/// 個人檔案的位置。
#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
    /// 狀態、socket、執行中的副本都放在這裡，權限 0700
    pub state: PathBuf,
    pub config: PathBuf,
}

impl Paths {
    pub fn new() -> Result<Self> {
        let home = match std::env::var_os("HOME") {
            Some(h) if !h.is_empty() => h.into(),
            _ => sys::me()?.home,
        };
        // COLLA_DIR 讓示範與測試使用獨立的資料夾
        let state = match std::env::var_os("COLLA_DIR") {
            Some(d) => d.into(),
            None => home.join(".local/state/colla"),
        };
        Ok(Self { config: home.join(".config/colla/config.toml"), home, state })
    }

    pub fn sock(&self) -> PathBuf {
        self.state.join("node.sock")
    }

    pub fn log(&self) -> PathBuf {
        self.state.join("node.log")
    }

    /// 記著用哪一個 CLI 幫同事執行
    pub fn helper(&self) -> PathBuf {
        self.state.join("helper")
    }

    /// 在畫面上選的語言與配色
    pub fn taste(&self) -> PathBuf {
        self.state.join("taste.json")
    }

    pub fn result(&self, job: i64) -> PathBuf {
        self.state.join(format!("results/{job}.md"))
    }
}

/// 在畫面上選的語言與配色。比設定檔優先，因為那是本人最後的決定。
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Taste {
    pub lang: Option<Lang>,
    pub theme: Option<Theme>,
    /// 剛從只有中文、沒有配色的版本升級，還沒跟他說有新的
    pub news: bool,
    /// 用過改名前的 crew，還沒跟他說換了名字
    pub renamed: bool,
}

impl Taste {
    /// 新使用者先留下一份空的紀錄。這樣之後才分得出，誰是從只有中文的版本升級上來的。
    pub fn welcome(paths: &Paths) {
        if !paths.taste().exists() && !paths.state.join("state.json").exists() {
            Self::default().save(paths);
        }
    }

    pub fn load(paths: &Paths) -> Self {
        if let Some(t) = fs::read(paths.taste()).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            return t;
        }
        // 只有中文的時候就在用的人，升級之後還是中文
        let veteran = paths.state.join("state.json").exists();
        let t = Self { lang: veteran.then_some(Lang::Zh), news: veteran, ..Self::default() };
        if veteran {
            t.save(paths);
        }
        t
    }

    pub fn save(&self, paths: &Paths) {
        let _ = sys::private_dir(&paths.state);
        let _ = sys::write_atomic(&paths.taste(), &serde_json::to_vec(self).unwrap_or_default());
    }

    /// 依序是：環境變數、在畫面上選的、設定檔、系統設定。
    pub fn lang(&self, ui: &UiConfig) -> Lang {
        let said = std::env::var("COLLA_LANG").ok().and_then(|s| Lang::parse(&s));
        said.or(self.lang).or(ui.lang).unwrap_or_else(Lang::system)
    }

    pub fn theme(&self, ui: &UiConfig) -> Theme {
        self.theme.or(ui.theme).unwrap_or_default()
    }
}

/// 啟動時先決定語言，之後的每一句話才知道要用哪一種。設定檔有錯的時候，也要看得懂錯在哪裡。
pub fn choose_lang(paths: &Paths) {
    let ui = load(paths).map(|c| c.ui).unwrap_or_default();
    lang::set(Taste::load(paths).lang(&ui));
}

pub fn load(paths: &Paths) -> Result<Config> {
    let pick = fs::read_to_string(paths.helper()).ok().map(|s| s.trim().to_string());
    load_for(paths, pick.as_deref())
}

/// `pick` 是指定要用哪一個 CLI 幫同事執行。
pub fn load_for(paths: &Paths, pick: Option<&str>) -> Result<Config> {
    let system = std::env::var_os("COLLA_CONFIG").map_or_else(|| "/etc/colla/config.toml".into(), PathBuf::from);
    let mut all = toml::Table::new();
    for p in [&system, &paths.config] {
        if let Some(t) = read(p)? {
            merge(&mut all, t);
        }
    }
    build(all, pick, || agents::installed(&cli::ALL.map(|c| c.id()))).context(tl("設定檔內容不正確"))
}

/// 沒寫的 `[agent]` 欄位，依照用的是哪一個 CLI 補上。`found` 找出這台電腦裝的是哪一個。
fn build(mut all: toml::Table, pick: Option<&str>, found: impl FnOnce() -> Option<&'static str>) -> Result<Config> {
    let mut mine = match all.remove("agent") {
        Some(toml::Value::Table(t)) => t,
        Some(_) => bail!(tl("[agent] 要寫成一個區塊")),
        None => toml::Table::new(),
    };
    let said = mine.get("program").and_then(|p| p.as_str()).map(String::from);
    let mut program = said.or_else(|| found().map(Into::into)).unwrap_or_default();
    if let Some(p) = pick.filter(|p| cli::of(p).id() != cli::of(&program).id()) {
        // 換了 CLI，原本寫給另一家的參數就不適用了
        mine.retain(|k, _| k == "command");
        program = p.into();
    }
    let mut agent = toml::Table::try_from(cli::of(&program).defaults())?;
    merge(&mut agent, mine);
    all.insert("agent".into(), agent.into());
    Ok(toml::Value::Table(all).try_into()?)
}

fn read(p: &Path) -> Result<Option<toml::Table>> {
    match fs::read_to_string(p) {
        Ok(s) => Ok(Some(s.parse().with_context(|| tlf!("{} 格式不正確", p.display()))?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| tlf!("讀不到 {}", p.display())),
    }
}

fn merge(base: &mut toml::Table, over: toml::Table) {
    for (k, v) in over {
        match (base.get_mut(&k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge(b, o),
            (_, v) => {
                base.insert(k, v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(texts: &[&str]) -> Result<Config> {
        let mut all = toml::Table::new();
        for t in texts {
            merge(&mut all, t.parse().unwrap());
        }
        build(all, None, || None)
    }

    #[test]
    fn the_renamed_cli_gets_its_own_defaults() {
        let c = build(toml::Table::new(), None, || Some("grok")).unwrap();
        assert_eq!((c.agent.program.as_str(), c.agent.credential.as_str()), ("grok", "~/.grok/auth.json"));
        assert_eq!((c.agent.prompt, c.agent.prompt_flag.as_str()), (PromptVia::File, "--prompt-file"));
        // 設定檔指定的優先，沒寫的欄位照它補
        let c = parse(&["[agent]\nprogram='/opt/grok'\nhttp1=true"]).unwrap();
        assert_eq!((c.agent.program.as_str(), c.agent.prompt, c.agent.http1), ("/opt/grok", PromptVia::File, true));
        let c = build("[agent]\nprogram='cursor-agent'".parse().unwrap(), None, || Some("grok")).unwrap();
        assert_eq!((c.agent.prompt, c.agent.credential.contains("cursor")), (PromptVia::Stdin, true));
        assert_eq!(parse(&[]).unwrap().agent.program, "cursor-agent", "都沒裝時用原本的預設");
        let c = build(toml::Table::new(), None, || Some("opencode")).unwrap();
        assert_eq!((c.agent.prompt, c.agent.ask_args[0].as_str()), (PromptVia::Stdin, "run"));
    }

    #[test]
    fn another_cli_can_be_picked_for_helping() {
        let mine = "[agent]\ncommand='my-tui'\nprogram='cursor-agent'\ncredential='~/x'";
        let c = build(mine.parse().unwrap(), Some("opencode"), || None).unwrap();
        assert_eq!((c.agent.program.as_str(), c.agent.command.as_str()), ("opencode", "my-tui"));
        assert!(c.agent.credential.contains("opencode"), "寫給另一家的登入檔不適用");
        let c = build(mine.parse().unwrap(), Some("cursor-agent"), || None).unwrap();
        assert_eq!(c.agent.credential, "~/x", "同一家就照設定檔");
    }

    #[test]
    fn personal_settings_override_shared_ones() {
        let c = parse(&["image='a'\n[agent]\ncommand='x'\nhttp1=true", "[agent]\ncommand='y'"]).unwrap();
        assert_eq!((c.image.as_str(), c.agent.command.as_str(), c.agent.http1), ("a", "y", true));
        assert_eq!(c.minutes, 60, "沒寫的用預設值");
    }

    #[test]
    fn only_people_who_upgraded_stay_in_chinese() {
        let dir = std::env::temp_dir().join(format!("colla-taste-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let at = |n: &str| Paths { home: dir.clone(), state: dir.join(n), config: dir.join("none") };
        // 新使用者：node 先啟動過，還是跟著系統的語言
        let new = at("new");
        Taste::welcome(&new);
        fs::write(new.state.join("state.json"), "{}").unwrap();
        assert_eq!(Taste::load(&new), Taste::default());
        // 升級上來的：繼續用中文，並且會跟他說有新的
        let old = at("old");
        sys::private_dir(&old.state).unwrap();
        fs::write(old.state.join("state.json"), "{}").unwrap();
        Taste::welcome(&old);
        assert_eq!(Taste::load(&old), Taste { lang: Some(Lang::Zh), news: true, ..Taste::default() });
        assert_eq!(Taste::load(&old).lang, Some(Lang::Zh), "第二次也一樣");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 範例寫的「預設值」要真的是預設值，拿掉 # 之後也要讀得懂。
    #[test]
    fn the_example_files_match_the_defaults() {
        let files = [
            (include_str!("../../deploy/config.example.toml"), Lang::Zh),
            (include_str!("../../deploy/config.example.en.toml"), Lang::En),
        ];
        for (text, lang) in files {
            let normal = Config::default();
            assert_eq!(format!("{:?}", parse(&[text]).unwrap()), format!("{normal:?}"), "原封不動就等於沒寫");
            let open = |l: &str| {
                let rest = l.strip_prefix("# ")?;
                let key = rest.starts_with('[') || rest.split_once(" = ").is_some_and(|(k, _)| !k.contains(' '));
                key.then(|| rest.to_string())
            };
            let all: Vec<String> = text.lines().map(|l| open(l).unwrap_or_else(|| l.into())).collect();
            let c = parse(&[&all.join("\n")]).unwrap();
            assert_eq!((c.upstream_proxy.is_some(), c.agents.len(), c.agent.program.as_str()), (true, 1, "opencode"));
            assert_eq!((c.ui.lang, c.ui.theme), (Some(lang), Some(Theme::Terminal)));
            let usual = Config { agent: cli::of("opencode").defaults(), ..Config::default() };
            let ui = UiConfig { lang: Some(lang), theme: Some(Theme::Terminal), ..UiConfig::default() };
            let c = Config { upstream_proxy: None, agents: Vec::new(), ..c };
            assert_eq!(format!("{c:?}"), format!("{:?}", Config { ui, ..usual }));
        }
    }

    #[test]
    fn typos_are_reported() {
        assert!(parse(&["minuts=3"]).is_err());
    }
}
