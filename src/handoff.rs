//! 交接單、理解確認與成果報告。派出前與交回前的檢查也在這裡。

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, Result};

use crate::lang::{tl, tlf, tr};
use crate::proto::Mode;

const MAX_SKILLS: usize = 3;
const MAX_SKILL_LINES: usize = 500;

#[derive(Clone, Debug, Default)]
pub struct Brief {
    pub title: String,
    pub handoff: String,
    pub rev: String,
    pub kind: String,
    pub project: String,
    pub base: String,
    pub may_change: Vec<String>,
    pub must_not_change: Vec<String>,
    pub tests: Vec<String>,
    pub confirm: String,
    pub checks: Vec<Check>,
    pub body: String,
    pub raw: String,
}

#[derive(Clone, Debug, Default)]
pub struct Check {
    pub run: String,
    pub manual: String,
    pub expect: String,
    pub before_fail: bool,
    pub proves: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct RanCheck {
    pub command: String,
    pub output: String,
    pub code: i32,
    pub started: bool,
    pub matched: bool,
}

/// 工作內容裡有沒有交接單。第一行可以是標題。
pub fn looks_like(prompt: &str) -> bool {
    split(prompt).is_some()
}

pub fn parse(prompt: &str) -> Result<Brief> {
    let Some((title, yaml, body)) = split(prompt) else {
        bail!(tl("工作內容裡沒有交接單"));
    };
    let mut brief = Brief { title, body, raw: prompt.to_string(), ..Brief::default() };
    parse_yaml(&yaml, &mut brief)?;
    Ok(brief)
}

/// 改檔一定要有交接單。唯讀提問可以只寫問題，有交接單時也要檢查。
pub fn validate(prompt: &str, mode: Mode, skills: usize) -> Result<Brief> {
    if skills > MAX_SKILLS {
        bail!(tlf!("一張交接單最多帶 {} 個 skill", MAX_SKILLS));
    }
    if mode == Mode::Ask && !looks_like(prompt) {
        return Ok(Brief { raw: prompt.to_string(), kind: "ask".into(), ..Brief::default() });
    }
    if mode == Mode::Edit && !looks_like(prompt) {
        bail!(tl("改檔要附交接單。第一行寫標題，後面貼 brief.md"));
    }
    let brief = parse(prompt)?;
    if brief.kind != "ask" && brief.kind != "change" {
        bail!(tl("交接單缺少 kind，或 kind 不是 ask 或 change"));
    }
    if mode == Mode::Edit && brief.kind != "change" {
        bail!(tl("改檔的交接單 kind 必須是 change"));
    }
    if mode == Mode::Ask && brief.kind == "change" {
        bail!(tl("唯讀提問不能用 kind: change 的交接單"));
    }
    if brief.kind == "ask" {
        if brief.body.trim().is_empty() {
            bail!(tl("交接單缺少問題"));
        }
        return Ok(brief);
    }
    if brief.project.trim().is_empty() {
        bail!(tl("交接單缺少 project"));
    }
    if brief.may_change.is_empty() {
        bail!(tl("交接單缺少 may_change"));
    }
    if brief.checks.is_empty() {
        bail!(tl("交接單缺少 checks"));
    }
    if !brief.body.contains(tr("目標")) && !brief.body.to_lowercase().contains("goal") {
        bail!(tl("交接單缺少目標"));
    }
    let reqs = requirements(&brief.body);
    if reqs.is_empty() {
        bail!(tl("交接單缺少 Requirement"));
    }
    let mut proved = BTreeSet::new();
    for (i, c) in brief.checks.iter().enumerate() {
        if c.run.is_empty() && c.manual.is_empty() {
            bail!(tlf!("checks 第 {} 項要寫 run 或 manual", i + 1));
        }
        if !c.run.is_empty() && c.expect.trim().is_empty() {
            bail!(tlf!("run 缺少 expect：{}", c.run));
        }
        if c.proves.is_empty() {
            bail!(tlf!("checks 第 {} 項缺少 proves", i + 1));
        }
        proved.extend(c.proves.iter().cloned());
    }
    if let Some(miss) = reqs.iter().find(|r| !proved.contains(*r)) {
        bail!(tlf!("{} 沒有驗收方式", miss));
    }
    Ok(brief)
}

/// 由 colla 填 handoff、rev、base。已有的 rev 保留。
pub fn fill(prompt: &str, base: &str) -> String {
    let Some((title, yaml, body)) = split(prompt) else { return prompt.to_string() };
    let mut brief = Brief::default();
    let _ = parse_yaml(&yaml, &mut brief);
    let rev = if brief.rev.is_empty() { "1".into() } else { brief.rev };
    let mut lines: Vec<String> = yaml.lines().map(str::to_string).collect();
    set_field(&mut lines, "handoff", "1");
    set_field(&mut lines, "rev", &rev);
    if !base.is_empty() {
        set_field(&mut lines, "base", base);
    }
    let mut out = String::new();
    if !title.is_empty() {
        out.push_str(&title);
        out.push('\n');
    }
    out.push_str("---\n");
    out.push_str(&lines.join("\n"));
    if !lines.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("---\n");
    out.push_str(&body);
    out
}

pub fn confirm_always(prompt: &str) -> bool {
    parse(prompt).ok().is_some_and(|b| b.confirm == "always")
}

pub fn readback_waiting(text: &str, prompt: &str) -> bool {
    if confirm_always(prompt) {
        return true;
    }
    let state = field_in(text, "state").unwrap_or_default();
    state != "ready"
}

pub fn report_missing(text: &str) -> Vec<String> {
    let mut miss = Vec::new();
    if field_in(text, "result").is_none() {
        miss.push("result".into());
    }
    if !text.contains("requirements:") && !text.contains("R1") {
        miss.push("requirements".into());
    }
    for h in [tr("改了什麼"), tr("證據"), tr("還沒做")] {
        if !text.contains(h) {
            miss.push(h.into());
        }
    }
    miss
}

/// 在起點跑每個 run。指令跑不起來就不能派。新行為可標 before: fail。
pub fn precheck(repo: &Path, brief: &Brief) -> Result<String> {
    let mut log = String::new();
    for c in brief.checks.iter().filter(|c| !c.run.is_empty()) {
        let ran = run_one(repo, &c.run, &c.expect);
        log.push_str(&format!("$ {}\n{}\n", c.run, ran.output.trim_end()));
        if !ran.started {
            bail!(tlf!("派出前檢查：指令跑不起來：{}\n{}", c.run, ran.output));
        }
        if !ran.matched && !c.before_fail {
            bail!(tlf!("派出前檢查：起點結果不符合 expect：{}\n要看到：{}\n實際：{}", c.run, c.expect, ran.output));
        }
        if !ran.matched && c.before_fail {
            log.push_str("before: fail\n");
        }
    }
    Ok(log)
}

/// 交回後重跑、比對範圍、看新舊測試。
pub fn recheck(base: &Path, result: &Path, brief: &Brief, report: &str) -> String {
    let mut lines = Vec::new();
    let mut failed = false;
    for c in brief.checks.iter().filter(|c| !c.run.is_empty()) {
        let ran = run_one(result, &c.run, &c.expect);
        let before = run_one(base, &c.run, &c.expect);
        let ok = ran.started && ran.matched;
        failed |= !ok;
        lines.push(tlf!(
            "{}  起點：{} → 現在：{}",
            c.run,
            if before.matched { tl("符合 expect") } else { tl("不符合 expect") },
            if ok { tl("符合 expect") } else { tl("不符合 expect") }
        ));
        if !ok {
            lines.push(ran.output.trim_end().to_string());
        }
    }
    let changed = changed_files(base, result);
    let outside: Vec<_> = changed.iter().filter(|p| !allowed(p, &brief.may_change, &brief.must_not_change)).cloned().collect();
    if outside.is_empty() {
        lines.push(tlf!("改動範圍  {} 個檔案，都在 may_change 裡", changed.len()));
    } else {
        failed = true;
        lines.push(tlf!("改動範圍  超出：{}", outside.join("、")));
    }
    let new_tests = new_test_files(base, result, brief);
    if new_tests.is_empty() {
        lines.push(tl("新測試放到起點上  沒有新測試檔"));
    } else {
        let mut proved = true;
        for t in &new_tests {
            if !fails_on_base(base, result, t, brief) {
                proved = false;
                lines.push(tlf!("新測試放到起點上  {} 沒有失敗，證明不了新行為", t));
            }
        }
        if proved {
            lines.push(tl("新測試放到起點上  失敗，符合預期"));
        } else {
            failed = true;
        }
    }
    let old = changed_old_tests(base, result, brief);
    if old.is_empty() {
        lines.push(tl("既有的測試  沒有改動"));
    } else {
        failed = true;
        lines.push(tlf!("既有的測試  被改或刪：{}", old.join("、")));
    }
    let miss = report_missing(report);
    if !miss.is_empty() {
        lines.push(tlf!("成果報告缺少：{}", miss.join("、")));
    }
    let head = if failed { tl("交回前檢查沒有全部通過") } else { tl("交回前檢查通過") };
    format!("{head}\n{}", lines.join("\n"))
}

pub fn skill_lines_ok(skill_md: &Path) -> Result<()> {
    let text = fs::read_to_string(skill_md).unwrap_or_default();
    let n = text.lines().count();
    if n > MAX_SKILL_LINES {
        bail!(tlf!("SKILL.md 超過 {} 行", MAX_SKILL_LINES));
    }
    Ok(())
}

pub fn agents_issue(repo: &Path) -> Option<String> {
    let agents = repo.join("AGENTS.md");
    let claude = repo.join("CLAUDE.md");
    if !agents.is_file() {
        return None;
    }
    if !claude.is_file() {
        return None;
    }
    let text = fs::read_to_string(&claude).unwrap_or_default();
    let trimmed = text.trim();
    if trimmed == "@AGENTS.md" || trimmed == "@./AGENTS.md" {
        None
    } else {
        Some(tl("有 AGENTS.md 時，CLAUDE.md 應只留一行 @AGENTS.md"))
    }
}

fn split(prompt: &str) -> Option<(String, String, String)> {
    let mut lines = prompt.lines();
    let first = lines.next()?.trim_end();
    let (title, start) = if first.trim() == "---" {
        (String::new(), true)
    } else {
        let second = lines.next()?.trim();
        if second != "---" {
            return None;
        }
        (first.trim().to_string(), true)
    };
    if !start {
        return None;
    }
    let rest: Vec<&str> = if title.is_empty() { prompt.lines().skip(1).collect() } else { prompt.lines().skip(2).collect() };
    let end = rest.iter().position(|l| l.trim() == "---")?;
    let yaml = rest[..end].join("\n");
    let body = rest[end + 1..].join("\n");
    if !yaml.contains("kind:") && !yaml.contains("handoff:") {
        return None;
    }
    Some((title, yaml, body))
}

fn parse_yaml(yaml: &str, brief: &mut Brief) -> Result<()> {
    let mut checks = Vec::new();
    let mut cur: Option<Check> = None;
    let mut list_key = String::new();
    for raw in yaml.lines() {
        let line = raw.trim_end();
        if line.trim().is_empty() || line.trim().starts_with('#') {
            continue;
        }
        if let Some(item) = line.trim().strip_prefix("- ") {
            if list_key == "checks" || item.starts_with("run:") || item.starts_with("manual:") {
                if let Some(c) = cur.take() {
                    checks.push(c);
                }
                let mut c = Check::default();
                apply_check(&mut c, item);
                cur = Some(c);
                list_key = "checks".into();
                continue;
            }
            push_list(brief, &list_key, item.trim().trim_matches(|c| c == '"' || c == '\'' || c == '[' || c == ']'));
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(c) = cur.as_mut() {
                apply_check(c, line.trim());
            }
            continue;
        }
        if let Some(c) = cur.take() {
            checks.push(c);
        }
        let Some((k, v)) = line.split_once(':') else { continue };
        let key = k.trim();
        let val = v.trim();
        list_key = key.to_string();
        match key {
            "handoff" => brief.handoff = unquote(val),
            "rev" => brief.rev = unquote(val),
            "kind" => brief.kind = unquote(val),
            "project" => brief.project = unquote(val),
            "base" => brief.base = unquote(val),
            "confirm" => brief.confirm = unquote(val),
            "may_change" => brief.may_change = parse_list(val),
            "must_not_change" => brief.must_not_change = parse_list(val),
            "tests" => brief.tests = parse_list(val),
            "checks" if !val.is_empty() && val != "[]" => {}
            _ => {}
        }
        if matches!(key, "may_change" | "must_not_change" | "tests" | "checks") && (val.is_empty() || val == "|" ) {
            list_key = key.to_string();
        }
    }
    if let Some(c) = cur.take() {
        checks.push(c);
    }
    brief.checks = checks;
    Ok(())
}

fn apply_check(c: &mut Check, item: &str) {
    let Some((k, v)) = item.split_once(':') else { return };
    let val = unquote(v.trim());
    match k.trim() {
        "run" => c.run = val,
        "manual" => c.manual = val,
        "expect" => c.expect = val,
        "before" => c.before_fail = val == "fail",
        "proves" => c.proves = parse_list(v.trim()),
        _ => {}
    }
}

fn push_list(brief: &mut Brief, key: &str, item: &str) {
    let item = unquote(item);
    if item.is_empty() {
        return;
    }
    match key {
        "may_change" => brief.may_change.push(item),
        "must_not_change" => brief.must_not_change.push(item),
        "tests" => brief.tests.push(item),
        _ => {}
    }
}

fn parse_list(val: &str) -> Vec<String> {
    let val = val.trim();
    if val.is_empty() {
        return Vec::new();
    }
    let inner = val.trim_start_matches('[').trim_end_matches(']');
    inner.split(',').map(|s| unquote(s.trim())).filter(|s| !s.is_empty()).collect()
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches(|c| c == '"' || c == '\'').to_string()
}

fn set_field(lines: &mut Vec<String>, key: &str, value: &str) {
    if let Some(line) = lines.iter_mut().find(|l| l.trim_start().starts_with(&format!("{key}:"))) {
        *line = format!("{key}: {value}");
    } else {
        lines.insert(0, format!("{key}: {value}"));
    }
}

fn requirements(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in body.lines() {
        let t = line.trim().trim_start_matches('-').trim();
        if let Some(rest) = t.strip_prefix('R') {
            let n: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !n.is_empty() {
                out.push(format!("R{n}"));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn field_in(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix(&format!("{key}:")) {
            return Some(unquote(v));
        }
    }
    None
}

fn run_one(dir: &Path, command: &str, expect: &str) -> RanCheck {
    let out = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(dir)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    match out {
        Err(e) => RanCheck { command: command.into(), output: e.to_string(), started: false, ..RanCheck::default() },
        Ok(o) => {
            let mut output = String::from_utf8_lossy(&o.stdout).into_owned();
            let err = String::from_utf8_lossy(&o.stderr);
            if !err.is_empty() {
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push_str(&err);
            }
            let code = o.status.code().unwrap_or(-1);
            let started = code != 127 && !output.contains("not found") && !output.contains("No such file");
            let matched = expect_ok(&output, code, expect);
            RanCheck { command: command.into(), output, code, started, matched }
        }
    }
}

fn expect_ok(output: &str, code: i32, expect: &str) -> bool {
    let expect = expect.trim();
    if expect.is_empty() {
        return false;
    }
    if output.contains(expect) {
        return true;
    }
    if expect.contains(tr("結束代碼 0")) || expect.contains("exit 0") {
        return code == 0 && (expect == tr("結束代碼 0") || expect == "exit 0" || output.contains(expect));
    }
    false
}

fn git(dir: &Path, args: &[&str]) -> String {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn changed_files(base: &Path, result: &Path) -> Vec<String> {
    let mut names = BTreeSet::new();
    for dir in [base, result] {
        for line in git(dir, &["status", "--porcelain"]).lines() {
            if line.len() > 3 {
                names.insert(line[3..].trim().to_string());
            }
        }
    }
    // 結果目錄若是獨立 checkout，用檔案內容比對
    walk_diff(base, result, Path::new(""), &mut names);
    names
        .into_iter()
        .filter(|n| !n.starts_with(".git") && !n.ends_with(".pyc") && !n.contains("__pycache__"))
        .collect()
}

fn walk_diff(base: &Path, result: &Path, rel: &Path, names: &mut BTreeSet<String>) {
    let mut seen = BTreeSet::new();
    for root in [base, result] {
        let at = root.join(rel);
        let Ok(rd) = fs::read_dir(&at) else { continue };
        for e in rd.flatten() {
            let name = e.file_name();
            if name == ".git" || name == "__pycache__" {
                continue;
            }
            seen.insert(name);
        }
    }
    for name in seen {
        let child = rel.join(&name);
        let b = base.join(&child);
        let r = result.join(&child);
        if b.is_dir() || r.is_dir() {
            walk_diff(base, result, &child, names);
            continue;
        }
        let left = fs::read(&b).ok();
        let right = fs::read(&r).ok();
        if left != right {
            let path = child.to_string_lossy();
            if path.ends_with(".pyc") || path.contains("/__pycache__/") {
                continue;
            }
            names.insert(path.into_owned());
        }
    }
}

fn allowed(path: &str, may: &[String], must_not: &[String]) -> bool {
    if must_not.iter().any(|p| path_match(path, p)) {
        return false;
    }
    may.iter().any(|p| path_match(path, p))
}

fn path_match(path: &str, pat: &str) -> bool {
    let pat = pat.trim().trim_end_matches('/');
    path == pat || path.starts_with(&format!("{pat}/")) || pat == "." || pat == "*"
}

fn test_roots(brief: &Brief) -> Vec<String> {
    if brief.tests.is_empty() {
        vec!["tests".into(), "test".into()]
    } else {
        brief.tests.clone()
    }
}

fn new_test_files(base: &Path, result: &Path, brief: &Brief) -> Vec<String> {
    changed_files(base, result)
        .into_iter()
        .filter(|p| test_roots(brief).iter().any(|t| path_match(p, t)))
        .filter(|p| !base.join(p).exists())
        .collect()
}

fn changed_old_tests(base: &Path, result: &Path, brief: &Brief) -> Vec<String> {
    changed_files(base, result)
        .into_iter()
        .filter(|p| test_roots(brief).iter().any(|t| path_match(p, t)))
        .filter(|p| base.join(p).exists())
        .collect()
}

fn fails_on_base(base: &Path, result: &Path, test: &str, brief: &Brief) -> bool {
    let tmp = std::env::temp_dir().join(format!("colla-newtest-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    if copy_tree(base, &tmp).is_err() {
        return false;
    }
    if let Some(parent) = Path::new(test).parent() {
        let _ = fs::create_dir_all(tmp.join(parent));
    }
    if fs::copy(result.join(test), tmp.join(test)).is_err() {
        let _ = fs::remove_dir_all(&tmp);
        return false;
    }
    let mut failed = false;
    for c in brief.checks.iter().filter(|c| !c.run.is_empty()) {
        let ran = run_one(&tmp, &c.run, &c.expect);
        if !ran.matched {
            failed = true;
            break;
        }
    }
    let _ = fs::remove_dir_all(&tmp);
    failed
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        if e.file_name() == ".git" {
            continue;
        }
        let dest = to.join(e.file_name());
        if e.path().is_dir() {
            copy_tree(&e.path(), &dest)?;
        } else {
            fs::copy(e.path(), dest)?;
        }
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn change() -> &'static str {
        "\
add one
---
kind: change
project: shelf
may_change: [src/cli.py, tests/test_add.py]
tests: [tests]
checks:
  - run: echo 1
    expect: 1
    before: fail
    proves: [R1]
---
## Goal
print the count
## Requirement
- R1 must print the count
"
    }

    #[test]
    fn missing_may_change_is_refused() {
        let bad = change().replace("may_change: [src/cli.py, tests/test_add.py]\n", "");
        let err = validate(&bad, Mode::Edit, 0).unwrap_err().to_string();
        assert!(err.contains("may_change"), "{err}");
    }

    #[test]
    fn fill_writes_base() {
        let filled = fill(change(), "abc1234");
        assert!(filled.contains("handoff: 1"));
        assert!(filled.contains("rev: 1"));
        assert!(filled.contains("base: abc1234"));
    }

    #[test]
    fn waiting_when_confirm_always() {
        let p = change().replace("kind: change", "kind: change\nconfirm: always");
        assert!(readback_waiting("state: ready", &p));
        assert!(!readback_waiting("state: ready", change()));
        assert!(readback_waiting("state: waiting", change()));
    }
}
