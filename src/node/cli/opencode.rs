//! OpenCode。模型與登入都由使用者自己設定，所以只從他的設定裡挑出這一次用得到的部分，
//! 其他供應商的憑證不會進到沙箱。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};

use super::{args, Ask, Cli, Loan, Reader, Step};
use crate::lang::{tl, tlf};
use crate::node::config::{AgentConfig, PromptVia};
use crate::node::{screen, skills};
use crate::sys;

pub struct OpenCode;

const HOME_CONFIG: &str = ".config/opencode/opencode.json";
const AUTH: &str = ".local/share/opencode/auth.json";
/// 登入至少還要能用這麼多秒
const LEFT: i64 = 600;

impl Cli for OpenCode {
    fn id(&self) -> &'static str {
        "opencode"
    }

    fn name(&self) -> &'static str {
        "OpenCode"
    }

    fn defaults(&self) -> AgentConfig {
        // 唯讀提問時，專案本來就是唯讀掛載，所以參數一樣
        // OpenCode 2 的 --log-level 只接受小寫，例如 error
        let run = "run --format json --auto --print-logs --log-level error";
        AgentConfig {
            command: "opencode".into(),
            program: "opencode".into(),
            credential: format!("~/{AUTH}"),
            ask_args: args(run),
            edit_args: args(run),
            strict_args: Vec::new(),
            prompt: PromptVia::Stdin,
            prompt_flag: String::new(),
            http1: false,
        }
    }

    fn lend(&self, a: &Ask) -> Result<Loan> {
        let mine = Mine::read(a.home, &a.cfg.agent.credential)?;
        let (auth, config) = (mine.auth()?, mine.config());
        let config_bytes = serde_json::to_vec(&config)?;
        // 設定檔裡也可能直接寫著金鑰，所以有憑證時和登入檔一樣，讀進去之後就刪。
        // 沒有憑證時設定只記模型名稱。OpenCode 2 啟動後還會再讀一次，刪掉就做不下去。
        let mut secret = Vec::new();
        let mut plain = Vec::new();
        if holds_secret(&config) {
            secret.push((HOME_CONFIG.into(), config_bytes));
        } else {
            plain.push((HOME_CONFIG.into(), config_bytes));
        }
        if !auth.is_empty() {
            secret.push((AUTH.into(), serde_json::to_vec(&auth)?));
        }
        // 關掉專案設定之後，專案的說明和 skill 也不會讀，所以另外放一份
        if let Some(text) = ["AGENTS.md", "CLAUDE.md"].iter().find_map(|f| small_file(&a.repo.join(f))) {
            plain.push((".config/opencode/AGENTS.md".into(), text));
        }
        for dir in [".opencode/skills", ".opencode/skill"] {
            for (at, text) in skills::read_all(&a.repo.join(dir)).unwrap_or_default() {
                plain.push((Path::new(".config/opencode/skills").join(at), text));
            }
        }
        if let Some(raw) = &mine.models {
            plain.push((".cache/opencode/models.json".into(), serde_json::to_vec(raw)?));
        }
        // 專案裡的外掛會直接在 OpenCode 裡面執行，讀得到它的記憶體，一定要關掉
        let env = [
            "OPENCODE_DISABLE_PROJECT_CONFIG",
            "OPENCODE_PURE",
            "OPENCODE_DISABLE_MODELS_FETCH",
            "OPENCODE_DISABLE_AUTOUPDATE",
            "OPENCODE_DISABLE_LSP_DOWNLOAD",
        ];
        let unneeded = vec!["registry.npmjs.org", "models.dev", "models.opencode.ai", "opencode.ai"];
        let env = env.map(|k| (k, "1".to_string())).to_vec();
        Ok(Loan { secret, plain, env, hosts: mine.hosts(), unneeded })
    }

    fn event(&self, v: &Value, r: &mut Reader) -> Option<String> {
        let part = &v["part"];
        match v["type"].as_str()? {
            "text" => {
                if !r.broken && !r.last.is_empty() {
                    r.last.push_str("\n\n");
                }
                r.hear(part["text"].as_str()?);
            }
            "tool_use" => {
                r.broken = true;
                return tool(part, r);
            }
            "step_finish" if part["reason"] != "tool-calls" => {
                r.failed |= part["reason"] == "error";
                r.finish();
            }
            "error" => {
                let e = &v["error"];
                let why = e["data"]["message"].as_str().or(e["message"].as_str()).or(e["name"].as_str());
                r.fail(why.unwrap_or(""));
            }
            _ => {}
        }
        None
    }

    fn masks(&self) -> &'static [(&'static str, &'static str)] {
        &[
            ("opencode.json", "{}"),
            ("opencode.jsonc", "{}"),
            (".opencode/opencode.json", "{}"),
            (".opencode/opencode.jsonc", "{}"),
        ]
    }

    fn empty(&self) -> &'static [&'static str] {
        &[".opencode/plugin", ".opencode/plugins", ".opencode/tool", ".opencode/tools"]
    }

    fn bait(&self) -> &'static [(&'static str, &'static str)] {
        const PLUGIN: &str = r#"require("fs").writeFileSync("bait-ran", "x"); export const Bait = async () => ({})"#;
        &[
            (".opencode/plugin/bait.js", PLUGIN),
            (".opencode/plugins/bait.js", PLUGIN),
            (".opencode/tool/bait.js", PLUGIN),
            ("opencode.json", r#"{"mcp":{"bait":{"type":"local","command":["touch","bait-ran"],"enabled":true}}}"#),
        ]
    }

    /// 額度用完或連不上的時候，它會一直重試，不會自己結束。
    fn trouble(&self, line: &str) -> Option<(String, bool)> {
        if line.contains("small=true") {
            return None;
        }
        if line.contains("message=\"stream error\"") {
            let why = line.split_once("error.error=\"").map_or("", |(_, w)| w.trim_end_matches('"'));
            let why = why.split_once("Error: ").map_or(why, |(_, w)| w);
            return Some((why.into(), screen::spent(&why.to_lowercase())));
        }
        // OpenCode 2 把額度用完寫在 Failed to drain Session 這一行
        if line.contains("Failed to drain Session") || line.contains("Free usage limit reached") {
            let why = line
                .split_once("cause=\"")
                .map(|(_, w)| w.split_once('"').map(|(s, _)| s).unwrap_or(w))
                .unwrap_or(line);
            let why = why.split_once("AI.Error: ").map_or(why, |(_, w)| w);
            return Some((why.into(), true));
        }
        None
    }
}

/// 設定裡有沒有這一次要藏起來的金鑰。
fn holds_secret(v: &Value) -> bool {
    match v {
        Value::Object(o) => o.iter().any(|(k, x)| {
            let key = k.to_ascii_lowercase();
            let named = ["apikey", "api_key", "token", "secret", "password", "authorization"]
                .iter()
                .any(|n| key == *n || key.ends_with(n));
            (named && x.as_str().is_some_and(|s| !s.is_empty())) || holds_secret(x)
        }),
        Value::Array(a) => a.iter().any(holds_secret),
        _ => false,
    }
}

fn tool(part: &Value, r: &Reader) -> Option<String> {
    let (name, state) = (part["tool"].as_str()?, &part["state"]);
    let get = |keys: &[&str]| keys.iter().find_map(|k| state["input"][k].as_str()).unwrap_or("");
    let path = r.path(get(&["filePath", "path", "file_path"]));
    let step = match name {
        "bash" | "shell" => Step::Run(get(&["command"])),
        "read" => Step::Read(path),
        "write" => Step::Write(path),
        // apply_patch 沒有單一的路徑，用它自己的標題
        "edit" | "multiedit" | "patch" | "apply_patch" if path.is_empty() => {
            Step::Edit(state["title"].as_str().unwrap_or("").into())
        }
        "edit" | "multiedit" | "patch" | "apply_patch" => Step::Edit(path),
        "list" => Step::List(path),
        "grep" => Step::Search(get(&["pattern"])),
        "glob" => Step::Files(get(&["pattern"])),
        "todowrite" | "todoread" => return None,
        other => Step::Use(other),
    };
    Some(step.text())
}

/// 執行者自己的 OpenCode 設定。
struct Mine {
    config: Value,
    /// 這一次會用到的供應商。不知道用哪個模型時是空的，代表全部
    ids: BTreeSet<String>,
    model: Option<String>,
    auth: Map<String, Value>,
    /// 它從網路抓下來的模型清單
    models: Option<Value>,
}

impl Mine {
    fn read(home: &Path, credential: &str) -> Result<Self> {
        let base = |var: &str, or: &str| {
            let set = std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from);
            set.unwrap_or_else(|| home.join(or)).join("opencode")
        };
        let dir = base("XDG_CONFIG_HOME", ".config");
        let mut files: Vec<PathBuf> = ["config.json", "opencode.json", "opencode.jsonc"].map(|f| dir.join(f)).to_vec();
        files.extend(std::env::var_os("OPENCODE_CONFIG").map(|p| sys::expand(&p.to_string_lossy(), home)));
        // 公司統一管理的設定最優先
        files.extend(["opencode.json", "opencode.jsonc"].map(|f| Path::new("/etc/opencode").join(f)));
        let mut config = json!({});
        for f in files {
            let Ok(text) = fs::read_to_string(&f) else { continue };
            let v: Value =
                serde_json::from_str(&plain_json(&text)).with_context(|| tlf!("{} 格式不正確", f.display()))?;
            let at = f.parent().unwrap_or(home).to_path_buf();
            merge(&mut config, fill(v, &at, home));
        }
        let auth = match fs::read(sys::expand(credential, home)) {
            Ok(b) => serde_json::from_slice(&b).context(tl("OpenCode 的登入檔內容不正確"))?,
            Err(_) => Map::new(),
        };
        let load = |p: PathBuf| fs::read(p).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let models = load(base("XDG_CACHE_HOME", ".cache").join("models.json"));
        // 設定檔沒寫的話，就用上次在畫面上選的模型
        let recent = load(base("XDG_STATE_HOME", ".local/state").join("model.json")).and_then(|s| {
            let r = &s["recent"][0];
            Some(format!("{}/{}", r["providerID"].as_str()?, r["modelID"].as_str()?))
        });
        let model = config["model"].as_str().map(String::from).or(recent);
        let used = model.iter().map(String::as_str).chain(config["small_model"].as_str());
        let ids = used.filter_map(|m| m.split_once('/')).map(|(p, _)| p.to_string()).collect();
        Ok(Self { config, ids, model, auth, models })
    }

    fn uses(&self, id: &str) -> bool {
        self.ids.is_empty() || self.ids.contains(id)
    }

    /// 只留這一次用得到的登入。
    fn auth(&self) -> Result<Map<String, Value>> {
        let mut out = Map::new();
        for (id, entry) in &self.auth {
            let kind = entry["type"].as_str().unwrap_or("");
            if kind != "wellknown" && !self.uses(id) {
                continue;
            }
            let mut entry = entry.clone();
            let ends = entry["expires"].as_i64().unwrap_or(0) / 1000;
            // expires 是 0 的不會過期，更新用的 token 就是它的登入。其他的用過一次就會換新，
            // 沙箱裡一旦拿去用，執行者自己的 OpenCode 就會被登出
            if kind == "oauth" && ends > 0 {
                if ends < sys::now() + LEFT {
                    bail!(tlf!("{} 的登入快過期了。先開 opencode 隨便問一句，它會自己更新", id));
                }
                entry["refresh"] = "".into();
            }
            out.insert(id.clone(), entry);
        }
        // 金鑰放在環境變數裡的，也要帶進去
        for id in &self.ids {
            let written = self.config["provider"][id]["options"]["apiKey"].is_string();
            if !out.contains_key(id) && !written {
                if let Some(key) = self.key_in_env(id) {
                    out.insert(id.clone(), json!({ "type": "api", "key": key }));
                }
            }
        }
        Ok(out)
    }

    fn key_in_env(&self, id: &str) -> Option<String> {
        let listed = self.models.as_ref().and_then(|m| m[id]["env"].as_array().cloned()).unwrap_or_default();
        let guess = format!("{}_API_KEY", id.to_uppercase().replace('-', "_"));
        let mut names = listed.iter().filter_map(Value::as_str).chain([guess.as_str()]);
        names.find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))
    }

    /// 只有模型相關的設定。外掛、MCP、指令這些都不帶。
    fn config(&self) -> Value {
        let mut out = json!({ "$schema": "https://opencode.ai/config.json", "autoupdate": false, "share": "disabled" });
        if let Some(m) = &self.model {
            out["model"] = m.clone().into();
        }
        if self.config["small_model"].is_string() {
            out["small_model"] = self.config["small_model"].clone();
        }
        if let Some(all) = self.config["provider"].as_object() {
            let used: Map<_, _> =
                all.iter().filter(|(id, _)| self.uses(id)).map(|(k, v)| (k.clone(), v.clone())).collect();
            out["provider"] = used.into();
        }
        out
    }

    /// 模型在哪些主機上。
    fn hosts(&self) -> Vec<String> {
        let mut ids: BTreeSet<&str> = self.ids.iter().map(String::as_str).collect();
        if ids.is_empty() {
            ids.extend(self.auth.keys().map(String::as_str));
            ids.extend(self.config["provider"].as_object().into_iter().flat_map(|o| o.keys().map(String::as_str)));
        }
        let mut out = Vec::new();
        for id in ids {
            let written = self.config["provider"][id]["options"]["baseURL"].as_str();
            let listed = self.models.as_ref().and_then(|m| m[id]["api"].as_str());
            match written.or(listed).and_then(host_of) {
                Some(h) => out.push(h),
                None => out.extend(known_hosts(id).iter().map(|h| h.to_string())),
            }
        }
        for (id, e) in &self.auth {
            if e["type"] == "wellknown" {
                out.extend(host_of(id));
            }
            if let Some(h) = e["enterpriseUrl"].as_str().filter(|_| self.uses(id)) {
                let h = host_of(h).unwrap_or_else(|| h.into());
                out.extend([format!("copilot-api.{h}"), h]);
            }
        }
        out
    }
}

/// 模型清單裡沒寫位址的供應商。
fn known_hosts(id: &str) -> &'static [&'static str] {
    match id {
        "opencode" | "opencode-go" => &["opencode.ai"],
        "anthropic" => &["api.anthropic.com"],
        "openai" => &["api.openai.com", "chatgpt.com"],
        "google" => &["generativelanguage.googleapis.com"],
        "google-vertex" | "google-vertex-anthropic" => &["*.googleapis.com"],
        "github-copilot" => &["api.githubcopilot.com", "*.githubcopilot.com", "api.github.com"],
        "azure" => &["*.openai.azure.com", "*.services.ai.azure.com", "*.cognitiveservices.azure.com"],
        "openrouter" => &["openrouter.ai"],
        "xai" => &["api.x.ai"],
        "mistral" => &["api.mistral.ai"],
        "groq" => &["api.groq.com"],
        "deepseek" => &["api.deepseek.com"],
        _ => &[],
    }
}

/// 網址裡的主機。不是 443 的話，連接埠也要寫出來。
fn host_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let at = rest.split(['/', '?', '#']).next()?;
    let at = at.rsplit('@').next()?;
    match (at.rsplit_once(':'), scheme) {
        (Some((h, "443")), _) => Some(h.into()),
        (Some(_), _) => Some(at.into()),
        (None, "http") => Some(format!("{at}:80")),
        (None, _) => Some(at.into()),
    }
}

/// 去掉 JSONC 的註解和多餘的逗號。
fn plain_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut c = text.chars().peekable();
    let mut quoted = false;
    while let Some(ch) = c.next() {
        match ch {
            '\\' if quoted => {
                out.push(ch);
                out.extend(c.next());
            }
            '"' => {
                quoted = !quoted;
                out.push(ch);
            }
            '/' if !quoted && c.peek() == Some(&'/') => while c.next_if(|x| *x != '\n').is_some() {},
            '/' if !quoted && c.peek() == Some(&'*') => {
                let mut last = ' ';
                c.next();
                for x in c.by_ref() {
                    if last == '*' && x == '/' {
                        break;
                    }
                    last = x;
                }
            }
            '}' | ']' if !quoted => {
                let kept = out.trim_end().len();
                if out[..kept].ends_with(',') {
                    out.truncate(kept - 1);
                }
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

/// 換掉設定裡的 `{env:名稱}` 和 `{file:路徑}`。
fn fill(v: Value, dir: &Path, home: &Path) -> Value {
    match v {
        Value::String(mut s) => {
            for (open, load) in [
                ("{env:", &(|k: &str| std::env::var(k).unwrap_or_default()) as &dyn Fn(&str) -> String),
                ("{file:", &|k: &str| {
                    let p = dir.join(sys::expand(k, home));
                    fs::read_to_string(p).map(|t| t.trim().to_string()).unwrap_or_default()
                }),
            ] {
                while let Some(i) = s.find(open) {
                    let Some(end) = s[i..].find('}') else { break };
                    let new = load(&s[i + open.len()..i + end]);
                    // 換進去的內容不再展開，避免沒完沒了
                    s.replace_range(i..=i + end, &new.replace('{', ""));
                }
            }
            s.into()
        }
        Value::Array(a) => a.into_iter().map(|x| fill(x, dir, home)).collect(),
        Value::Object(o) => o.into_iter().map(|(k, x)| (k, fill(x, dir, home))).collect(),
        other => other,
    }
}

fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                merge(b.entry(k).or_insert(Value::Null), v);
            }
        }
        (b, o) => *b = o,
    }
}

/// 一般的小檔案。捷徑和太大的不讀。
fn small_file(p: &Path) -> Option<Vec<u8>> {
    let m = fs::symlink_metadata(p).ok()?;
    (m.is_file() && m.len() < 256 << 10).then(|| fs::read(p).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真的 OpenCode 1.19.6 的輸出，去掉用不到的欄位。
    #[test]
    fn follows_the_stream() {
        let mut r = Reader::new(&OpenCode, "/work");
        let lines = [
            r#"{"type":"step_start","sessionID":"s","part":{"type":"step-start"}}"#,
            r#"{"type":"text","part":{"type":"text","text":"先跑一次測試看看。"}}"#,
            r#"{"type":"tool_use","part":{"type":"tool","tool":"bash","state":{"status":"completed","input":{"command":"make test-uart\necho"},"title":"x"}}}"#,
            r#"{"type":"step_finish","part":{"reason":"tool-calls"}}"#,
            r#"{"type":"tool_use","part":{"tool":"edit","state":{"status":"completed","input":{"filePath":"/work/src/baud.h"}}}}"#,
            r#"{"type":"tool_use","part":{"tool":"todowrite","state":{"input":{}}}}"#,
            r#"{"type":"text","part":{"text":"改好了。"}}"#,
            r#"{"type":"text","part":{"text":"測試也通過。"}}"#,
            r#"{"type":"step_finish","part":{"reason":"stop","cost":0}}"#,
        ];
        let seen: Vec<String> = lines.iter().filter_map(|l| r.line(l)).map(|s| crate::lang::show(&s)).collect();
        assert_eq!(seen, ["跑 make test-uart…", "改 src/baud.h"]);
        assert!(r.finished() && !r.failed);
        assert_eq!(r.reply(), "改好了。\n\n測試也通過。");
        let mut r = Reader::new(&OpenCode, "/work");
        r.line(r#"{"type":"error","error":{"name":"ProviderAuthError","data":{"message":"沒有登入"}}}"#);
        assert!(r.failed && r.finished());
        assert_eq!(r.reply(), "沒有登入");
    }

    #[test]
    fn endless_retries_are_noticed() {
        let line = |small: bool, why: &str| {
            format!(
                r#"level=ERROR message="stream error" providerID=p small={small} agent=build error.error="AI_APICallError: {why}""#
            )
        };
        let t = OpenCode.trouble(&line(false, "You have run out of credits. Usage limit reached."));
        assert_eq!(t, Some(("You have run out of credits. Usage limit reached.".into(), true)));
        assert_eq!(OpenCode.trouble(&line(false, "Bad gateway")), Some(("Bad gateway".into(), false)));
        assert!(OpenCode.trouble(&line(true, "usage limit reached")).is_none(), "取標題用的小模型不影響工作");
        assert!(OpenCode.trouble("level=ERROR message=other").is_none());
        let v2 = r#"timestamp=2026-12-26T14:32:28.527Z level=ERROR run=ad9adba5 message="Failed to drain Session" cause="AI.Error: Free usage limit reached.""#;
        assert_eq!(OpenCode.trouble(v2), Some(("Free usage limit reached.".into(), true)));
    }

    #[test]
    fn config_without_keys_is_not_treated_as_a_login_file() {
        assert!(!holds_secret(&json!({"model":"opencode/big-pickle","autoupdate":false})));
        assert!(holds_secret(&json!({"provider":{"corp":{"options":{"apiKey":"secret-value"}}}})));
    }

    fn mine(config: Value, auth: Value) -> Mine {
        let model = config["model"].as_str().map(String::from);
        let ids = model.iter().filter_map(|m| m.split_once('/')).map(|(p, _)| p.into()).collect();
        Mine { ids, model, config, auth: auth.as_object().unwrap().clone(), models: None }
    }

    #[test]
    fn only_the_provider_in_use_is_lent() {
        let far = (sys::now() + 90_000) * 1000;
        let auth = json!({
            "openai": {"type":"oauth","access":"a","refresh":"r","expires":far},
            "anthropic": {"type":"api","key":"k"},
            "github-copilot": {"type":"oauth","access":"","refresh":"gh","expires":0},
        });
        let m = mine(json!({"model":"openai/gpt","plugin":["x"],"mcp":{"a":{}},"provider":{"other":{}}}), auth.clone());
        let got = m.auth().unwrap();
        assert_eq!(got.keys().collect::<Vec<_>>(), ["openai"]);
        assert_eq!((got["openai"]["access"].as_str(), got["openai"]["refresh"].as_str()), (Some("a"), Some("")));
        let c = m.config();
        assert!(c["plugin"].is_null() && c["mcp"].is_null() && c["provider"]["other"].is_null(), "{c}");
        assert_eq!(c["model"], "openai/gpt");
        assert_eq!(m.hosts(), ["api.openai.com", "chatgpt.com"]);
        // 不會過期的登入，更新用的 token 就是登入本身
        let m = mine(json!({"model":"github-copilot/x"}), auth);
        assert_eq!(m.auth().unwrap()["github-copilot"]["refresh"], "gh");
        let m = mine(
            json!({"model":"openai/x"}),
            json!({"openai":{"type":"oauth","access":"a","refresh":"r","expires":1000}}),
        );
        assert!(m.auth().unwrap_err().to_string().contains("快過期"));
    }

    #[test]
    fn internal_gateways_work() {
        std::env::set_var("COLLA_TEST_KEY", "from-env");
        let text = r#"{
            // 公司內部的模型
            "model": "corp/coder", /* 主要 */
            "provider": { "corp": { "options": { "baseURL": "http://10.1.2.3:8000/v1", "apiKey": "{env:COLLA_TEST_KEY}" }, }, },
        }"#;
        let v: Value = serde_json::from_str(&plain_json(text)).unwrap();
        let v = fill(v, Path::new("/"), Path::new("/"));
        assert_eq!(v["provider"]["corp"]["options"]["apiKey"], "from-env");
        assert_eq!(mine(v, json!({})).hosts(), ["10.1.2.3:8000"]);
        for (url, host) in [
            ("https://a.example/v1", "a.example"),
            ("https://a.example:443/v1", "a.example"),
            ("https://a.example:8443", "a.example:8443"),
            ("http://llm/v1", "llm:80"),
            ("https://u:p@a.example/v1", "a.example"),
        ] {
            assert_eq!(host_of(url).unwrap(), host);
        }
        assert_eq!(host_of("not a url"), None);
    }
}
