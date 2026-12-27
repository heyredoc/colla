//! 一件派工的四個步驟：打包、交付、執行、取回。
//!
//! 雙方只透過交換區 `/srv/jobs/<編號>-<次數>/` 交換檔案：`in/` 由派工者寫、
//! 執行者唯讀；`out/` 由執行者寫。程式碼一律用 git bundle 傳遞，裡面只有物件，
//! 沒有 hook 或設定，所以任何一方都不會執行到對方的東西。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use super::config::{Config, Paths};
use super::sandbox::{safe_place, wipe, Shop, Task};
use super::{cli, skills};
use crate::lang::{later, show, speak, tl, tlf, tr, trf, Lang};
use crate::proto::*;
use crate::sys;

/// 結果超過這個大小就不收
const MAX_BUNDLE: u64 = 500 << 20;
const MAX_REPLY: u64 = 1 << 20;
/// 貼到頻道的回答長度。完整內容只交給派工者
const CHANNEL_CHARS: usize = 1500;

/// 檢查收到的物件。老 repo 常見、但無害的瑕疵不算錯誤。
const FSCK: [&str; 10] = [
    "-c",
    "fetch.fsckObjects=true",
    "-c",
    "fetch.fsck.zeroPaddedFilemode=ignore",
    "-c",
    "fetch.fsck.badTimezone=ignore",
    "-c",
    "fetch.fsck.missingSpaceBeforeDate=ignore",
    "-c",
    "fetch.fsck.missingEmail=ignore",
];

#[derive(Debug, Serialize, Deserialize)]
struct Note {
    /// 派工者的專案路徑
    project: Option<String>,
    /// 交付的 commit
    base: Option<String>,
    /// 只交付檔案、不含歷史時，原本的 commit
    parent: Option<String>,
    /// 填好 handoff、rev、base 之後的工作內容
    #[serde(default)]
    prompt: Option<String>,
}

fn git(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).env("GIT_TERMINAL_PROMPT", "0").env_remove("GIT_DIR").env_remove("GIT_WORK_TREE");
    c
}

/// 不讀取個人與系統的 git 設定，避免處理別人的內容時執行到濾鏡或範本。
fn plain_git(dir: &Path) -> Command {
    let mut c = git(dir);
    c.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    c
}

fn run(c: &mut Command) -> Result<String> {
    let out = c.output().with_context(|| tlf!("無法執行 {}", c.get_program().to_string_lossy()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let why = err.lines().rev().map(str::trim).find(|l| !l.is_empty());
        bail!(why.map_or_else(|| tl("指令失敗"), Into::into));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn outbox(paths: &Paths, key: &str) -> PathBuf {
    paths.state.join("outbox").join(key)
}

fn keep_ref(key: &str) -> String {
    format!("refs/colla/{key}")
}

/// 結果 branch 的完整名稱。短名 `colla/N` 會和保留用的 `refs/colla/N` 撞名。
fn heads_ref(branch: &str) -> String {
    let b = branch.trim();
    if b.starts_with("refs/heads/") {
        b.to_string()
    } else {
        format!("refs/heads/{b}")
    }
}

// ------------------------------------------------------------------ 派工者：打包

pub struct Packed {
    pub skills: Vec<SkillRef>,
    /// 沒有帶出去的未追蹤檔案
    pub left_out: Vec<String>,
    /// 填好欄位後的工作內容
    pub prompt: String,
}

/// 派工當下就把程式碼與 skill 固定下來，之後再改也不影響這件工作。
///
/// `copy` 是要帶出去的副本，它和專案共用同一個 git。沒有的話，就帶專案目前的樣子。
pub fn pack(
    cfg: &Config,
    paths: &Paths,
    project: Option<&Project>,
    copy: Option<&Path>,
    d: &Draft,
    key: &str,
) -> Result<Packed> {
    let dir = outbox(paths, key);
    let _ = fs::remove_dir_all(&dir);
    sys::private_dir(&dir)?;
    let mut refs = Vec::new();
    for name in &d.skills {
        let src = skills::find(name, &paths.home, &cfg.skills)?;
        if let Some(p) = project {
            if let Some(dup) = skills::IN_REPO.iter().find(|s| Path::new(&p.path).join(s).join(name).exists()) {
                bail!(tlf!("專案裡的 {} 已經有「{}」，不必另外附上；內容不同的話請先改名", dup, name));
            }
        }
        let hash = skills::copy(&src, &dir.join("skills").join(name))?;
        refs.push(SkillRef { name: name.clone(), hash });
    }
    let mut note = Note { project: None, base: None, parent: None, prompt: None };
    let mut left_out = Vec::new();
    if let Some(p) = project {
        let (base, parent, rest) = snapshot(cfg, copy.unwrap_or(Path::new(&p.path)), &dir, key)?;
        note = Note { project: Some(p.path.clone()), base: Some(base), parent, prompt: None };
        left_out = rest;
    }
    let mut prompt = d.prompt.clone();
    if crate::handoff::looks_like(&prompt) {
        prompt = crate::handoff::fill(&prompt, note.base.as_deref().unwrap_or(""));
    }
    note.prompt = Some(prompt.clone());
    fs::write(dir.join("note.json"), serde_json::to_vec(&note)?)?;
    Ok(Packed { skills: refs, left_out, prompt })
}

/// 把目前的檔案（含尚未提交的修改）存成一個 commit，再打包成 bundle。
/// 不會動到派工者的工作目錄、暫存區或 branch。
fn snapshot(cfg: &Config, repo: &Path, dir: &Path, key: &str) -> Result<(String, Option<String>, Vec<String>)> {
    let head = run(git(repo).args(["rev-parse", "--verify", "HEAD"]))
        .with_context(|| tlf!("{} 不是 git repo，或還沒有任何 commit", repo.display()))?;
    let index = dir.join("index");
    let with = || {
        let mut c = git(repo);
        c.env("GIT_INDEX_FILE", &index);
        c
    };
    run(with().args(["read-tree", "HEAD"]))?;
    run(with().args(["add", "-u"]))?;
    let tree = run(with().arg("write-tree"))?;
    fs::remove_file(&index)?;

    let clean = tree == run(git(repo).args(["rev-parse", "HEAD^{tree}"]))?;
    let size = run(git(repo).args(["count-objects", "-v"]))?;
    let kb = |k: &str| size.lines().find_map(|l| l.strip_prefix(k)?.trim().parse::<u64>().ok()).unwrap_or(0);
    let big = (kb("size-pack:") + kb("size:")) / 1024 > cfg.history_mb;

    let commit = |parent: Option<&str>| {
        let mut c = git(repo);
        c.args([
            "-c",
            "user.name=colla",
            "-c",
            "user.email=colla@localhost",
            "commit-tree",
            &tree,
            "-m",
            tr("colla：派工當下的內容"),
        ]);
        if let Some(p) = parent {
            c.args(["-p", p]);
        }
        run(&mut c)
    };
    let full = if clean { head } else { commit(Some(&head))? };
    let (base, parent) = if big { (commit(None)?, Some(full)) } else { (full, None) };
    let name = keep_ref(key);
    run(git(repo).args(["update-ref", &name, &base]))?;
    if let Some(p) = &parent {
        run(git(repo).args(["update-ref", &format!("{name}-parent"), p]))?;
    }
    run(git(repo).args(["bundle", "create", "-q"]).arg(dir.join("base.bundle")).arg(&name))?;
    let rest = run(git(repo).args(["ls-files", "--others", "--exclude-standard", "--directory"]))?;
    Ok((base, parent, rest.lines().map(Into::into).collect()))
}

/// hub 給了正式編號後改名。
pub fn rename(paths: &Paths, from: &str, to: &str) -> Result<()> {
    let _ = fs::remove_dir_all(outbox(paths, to));
    fs::rename(outbox(paths, from), outbox(paths, to))?;
    let note = read_note(paths, to)?;
    if let (Some(p), Some(base)) = (&note.project, &note.base) {
        let repo = Path::new(p);
        run(git(repo).args(["update-ref", &keep_ref(to), base]))?;
        if let Some(parent) = &note.parent {
            run(git(repo).args(["update-ref", &format!("{}-parent", keep_ref(to)), parent]))?;
        }
        drop_refs(repo, from);
    }
    Ok(())
}

fn read_note(paths: &Paths, key: &str) -> Result<Note> {
    let b = fs::read(outbox(paths, key).join("note.json")).context(tl("找不到派工當下的內容"))?;
    Ok(serde_json::from_slice(&b)?)
}

fn drop_refs(repo: &Path, key: &str) {
    for r in [keep_ref(key), format!("{}-parent", keep_ref(key))] {
        let _ = git(repo).args(["update-ref", "-d", &r]).output();
    }
}

/// 還留著的派工編號。
pub fn pending(paths: &Paths) -> Vec<i64> {
    let Ok(d) = fs::read_dir(paths.state.join("outbox")) else { return Vec::new() };
    d.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect()
}

/// 工作結束後，刪掉打包的內容、保留用的 ref 與交換區。
pub fn tidy(cfg: &Config, paths: &Paths, key: &str) {
    if let Ok(Note { project: Some(p), .. }) = read_note(paths, key) {
        drop_refs(Path::new(&p), key);
    }
    let _ = fs::remove_dir_all(outbox(paths, key));
    if let Ok(d) = fs::read_dir(&cfg.jobs) {
        for e in d.flatten() {
            let mine = e.metadata().is_ok_and(|m| m.uid() == sys::uid());
            if mine && e.file_name().to_str().is_some_and(|n| n.split_once('-').is_some_and(|(id, _)| id == key)) {
                let _ = fs::remove_dir_all(e.path());
            }
        }
    }
}

// ------------------------------------------------------------------ 派工者：交付

pub fn exchange(cfg: &Config, job: i64, attempt: u32) -> PathBuf {
    cfg.jobs.join(format!("{job}-{attempt}"))
}

/// 把打包好的內容放進交換區，只開放給執行者。
pub fn handover(cfg: &Config, paths: &Paths, job: i64, attempt: u32, by: &str) -> Result<()> {
    let from = outbox(paths, &job.to_string());
    ensure!(from.is_dir(), tl("找不到派工當下的內容"));
    let dir = exchange(cfg, job, attempt);
    let _ = fs::remove_dir_all(&dir);
    let mut make = fs::DirBuilder::new();
    make.mode(0o700);
    make.create(&dir).with_context(|| tlf!("無法建立 {}，請確認交換區的權限", dir.display()))?;
    make.create(dir.join("in"))?;
    make.create(dir.join("out"))?;
    let note = read_note(paths, &job.to_string())?;
    if note.base.is_some() {
        fs::copy(from.join("base.bundle"), dir.join("in/base.bundle"))?;
    }
    if from.join("skills").is_dir() {
        for e in fs::read_dir(from.join("skills"))? {
            let e = e?;
            skills::copy(&e.path(), &dir.join("in/skills").join(e.file_name()))?;
        }
    }
    let place = note.project.as_deref().map(|p| Path::new(p).canonicalize().unwrap_or_else(|_| p.into()));
    let place = place.map_or_else(|| "/work".into(), |p| p.to_string_lossy().into_owned());
    fs::write(dir.join("in/place"), place)?;

    // 自己派給自己只會發生在示範模式，不需要另外開權限
    let me = sys::me()?.name;
    if by != me && sys::user_by_name(by).is_some() {
        let acl = |args: &[&str], at: &Path| {
            run(Command::new("setfacl").args(args).arg(at)).context(tl("無法設定權限（需要 acl 套件）"))
        };
        acl(&["-m", &format!("u:{by}:x")], &dir)?;
        acl(&["-R", "-m", &format!("u:{by}:rX")], &dir.join("in"))?;
        acl(&["-m", &format!("u:{by}:rwx")], &dir.join("out"))?;
        acl(&["-d", "-m", &format!("u:{me}:rwx,u:{by}:rwx,g::---,o::---")], &dir.join("out"))?;
    }
    Ok(())
}

// ------------------------------------------------------------------ 執行者

/// 開啟別人放的檔案：不跟隨捷徑，只接受一般檔案，並限制大小。
fn open_safely(p: &Path, max: u64) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)
        .with_context(|| tlf!("讀不到 {}", p.display()))?;
    let m = f.metadata()?;
    ensure!(m.is_file(), tlf!("{} 不是一般檔案", p.display()));
    ensure!(m.len() <= max, tlf!("{} 太大", p.display()));
    Ok(f)
}

fn read_text(p: &Path, max: u64) -> Result<String> {
    let mut s = Vec::new();
    open_safely(p, max)?.take(max).read_to_end(&mut s)?;
    Ok(String::from_utf8_lossy(&s).into_owned())
}

/// 執行一件派工。所有內容都先複製到自己的私人資料夾，派工者之後改不到。
pub fn execute(
    shop: &Shop,
    offer: &Offer,
    notes: &[PathBuf],
    demo: bool,
    stop: &AtomicBool,
    say: &mut dyn FnMut(String),
) -> Result<Outcome> {
    let from = exchange(&shop.cfg, offer.job, offer.attempt);
    let meta = fs::symlink_metadata(&from).with_context(|| tlf!("讀不到 {}", from.display()))?;
    let owner = sys::user_by_name(&offer.from).map(|u| u.uid);
    ensure!(meta.is_dir() && (demo || Some(meta.uid()) == owner), tlf!("交換區不屬於派工者 {}", offer.from));

    let name = format!("colla-{}-{}", offer.job, offer.attempt);
    let dir = shop.paths.state.join("work").join(&name);
    wipe(&dir);
    sys::private_dir(&dir)?;
    let done = execute_in(shop, offer, notes, &from, &dir, &name, stop, say);
    wipe(&dir);
    done
}

#[allow(clippy::too_many_arguments)]
fn execute_in(
    shop: &Shop,
    offer: &Offer,
    notes: &[PathBuf],
    from: &Path,
    dir: &Path,
    name: &str,
    stop: &AtomicBool,
    say: &mut dyn FnMut(String),
) -> Result<Outcome> {
    let repo = dir.join("repo");
    fs::create_dir(&repo)?;
    let mut base = None;
    if offer.repo.is_some() {
        base = Some(unpack(&from.join("in/base.bundle"), dir)?);
    }
    let place = safe_place(read_text(&from.join("in/place"), 4096)?.trim());

    let mine = dir.join("skills");
    for s in &offer.skills {
        ensure!(good_name(&s.name), tl("skill 名稱不正確"));
        let hash = skills::copy(&from.join("in/skills").join(&s.name), &mine.join(&s.name))?;
        ensure!(hash == s.hash, tlf!("skill「{}」的內容和派工時不同", s.name));
    }
    for b in &offer.borrow {
        let src = skills::find(b, &shop.paths.home, &shop.cfg.skills)?;
        ensure!(!mine.join(b).exists(), tlf!("有兩個同名的 skill「{}」", b));
        skills::copy(&src, &mine.join(b))?;
    }
    // 筆記只提供給指定派工，不提供給捐贈池
    if !offer.pool && !notes.is_empty() {
        fs::create_dir(dir.join("notes"))?;
        for (i, n) in notes.iter().enumerate() {
            let file = n.file_name().unwrap_or_default().to_string_lossy();
            fs::copy(n, dir.join("notes").join(format!("{}-{file}", i + 1)))
                .with_context(|| tlf!("讀不到筆記 {}", n.display()))?;
        }
    }

    let prompt = brief(offer, dir.join("notes").is_dir());
    let task = Task { name, dir, place: &place, mode: offer.mode, prompt: &prompt };
    let ran = shop.agent(&task, stop, say)?;
    if !ran.ok() {
        return Ok(Outcome::Failed { reason: ran.why(shop.cfg.minutes) });
    }

    let blocked = || Outcome::Failed { reason: tl("結果裡出現執行者的登入憑證，已擋下") };
    if cli::leaks(ran.reply.as_bytes(), &ran.secrets) {
        return Ok(blocked());
    }
    let out = from.join("out");
    hand_back(&out.join("reply.md"), &mut ran.reply.as_bytes())?;
    let mut text: String = ran.reply.chars().take(CHANNEL_CHARS).collect();
    if ran.reply.chars().count() > CHANNEL_CHARS {
        text.push_str(&tl("\n…（完整內容只交給派工者）"));
    }
    if offer.mode == Mode::Ask {
        return Ok(Outcome::Answered { text });
    }

    say(tl("整理結果"));
    let base = base.context(tl("改檔的工作一定有專案"))?;
    let files = wrap_up(shop, &task, &base, offer)?;
    if files == 0 {
        return Ok(Outcome::NoChange { text });
    }
    // 差異的內容也檢查一次。只讀檔案，不在副本裡執行 git，因為 agent 可能改過它的設定
    let mut diff = Vec::new();
    open_safely(&dir.join("out/diff"), MAX_BUNDLE)?.read_to_end(&mut diff)?;
    if cli::leaks(&diff, &ran.secrets) {
        let _ = fs::remove_file(out.join("reply.md"));
        return Ok(blocked());
    }
    hand_back(&out.join("result.bundle"), &mut open_safely(&dir.join("out/result.bundle"), MAX_BUNDLE)?)?;
    Ok(Outcome::Changed { files, text })
}

/// 從 bundle 建立私有副本，回傳起點 commit。
fn unpack(bundle: &Path, dir: &Path) -> Result<String> {
    let copy = dir.join("base.bundle");
    io::copy(&mut open_safely(bundle, 8 << 30)?, &mut File::create(&copy)?)?;
    let repo = dir.join("repo");
    run(plain_git(&repo).args(["init", "-q", "--template=", "-b", "colla-base"]))?;
    run(plain_git(&repo).args(FSCK).args(["fetch", "-q", "--no-tags"]).arg(&copy).arg("refs/colla/*:refs/colla/*"))
        .context(tl("程式碼包不完整"))?;
    let refs = run(plain_git(&repo).args(["for-each-ref", "--format=%(objectname) %(refname)", "refs/colla"]))?;
    let mut lines = refs.lines();
    let (Some(one), None) = (lines.next(), lines.next()) else { bail!(tl("程式碼包的內容不正確")) };
    let (base, name) = one.split_once(' ').context(tl("程式碼包的內容不正確"))?;
    run(plain_git(&repo).args(["-c", "core.hooksPath=/dev/null", "reset", "-q", "--hard", base]))?;
    run(plain_git(&repo).args(["update-ref", "-d", name]))?;
    fs::remove_file(&copy)?;
    Ok(base.into())
}

/// 示範模式用：不執行 agent，只在 README 加一行，但走完真正的打包與交換流程。
pub fn rehearse(cfg: &Config, o: &Offer) -> Result<u32> {
    let from = exchange(cfg, o.job, o.attempt);
    let bundle = from.join("in/base.bundle");
    if !bundle.exists() {
        return Ok(2);
    }
    let dir = from.join("out/work");
    let repo = dir.join("repo");
    fs::create_dir_all(&repo)?;
    let base = unpack(&bundle, &dir)?;
    let readme = repo.join("README.md");
    let old = fs::read_to_string(&readme).unwrap_or_default();
    fs::write(&readme, trf!("{}\n- {}（colla 示範）\n", old, show(&o.title)))?;
    let id = ["-c", "user.name=colla", "-c", "user.email=colla@localhost"];
    run(plain_git(&repo).args(["checkout", "-q", "-B", "colla-result"]))?;
    run(plain_git(&repo).args(["add", "-A"]))?;
    run(plain_git(&repo).args(id).args(["commit", "-q", "-m", &show(&o.title)]))?;
    let out = from.join("out/result.bundle");
    run(plain_git(&repo).args(["bundle", "create", "-q"]).arg(out).args(["colla-result", &format!("^{base}")]))?;
    fs::remove_dir_all(&dir)?;
    Ok(1)
}

/// 交給 agent 的完整說明。用派工者寫的那種語言，agent 才會用同一種語言回答。
fn brief(o: &Offer, notes: bool) -> String {
    let l = if o.prompt.chars().any(|c| matches!(c, '\u{2e80}'..='\u{9fff}')) { Lang::Zh } else { Lang::En };
    let mut s = o.prompt.trim().to_string();
    s += "\n\n---\n";
    s += &speak(l, later!("這是同事 {} 派來的工作，在一份獨立的副本裡進行。"), &[&o.from]);
    let parsed = crate::handoff::parse(&o.prompt).ok();
    let change = parsed.as_ref().is_some_and(|b| b.kind == "change");
    let rev = parsed.as_ref().map(|b| b.rev.as_str()).filter(|r| !r.is_empty()).unwrap_or("1");
    let tag = format!("{}.{}", o.job, rev);
    let lines = match (o.mode, change) {
        (Mode::Ask, true) => &[
            later!("只需要回答問題，不要修改任何檔案。"),
            later!("這是改檔前的理解確認。用下面格式回答："),
            later!("---\nhandoff: 1\nbrief: 編號.rev\nstate: waiting 或 ready\n---\n## 我的理解\n## 做法\n## 假設\n## 問題"),
        ][..],
        (Mode::Ask, false) => &[later!("只需要回答問題，不要修改任何檔案。")][..],
        (Mode::Edit, _) => &[
            later!("直接修改檔案就好，不必 commit，也不能 push。"),
            later!("只改交接單 may_change 裡的路徑。"),
            later!("完成後用成果報告格式回答："),
            later!("---\nhandoff: 1\nbrief: 編號.rev\nresult: done 或 partial 或 blocked\nrequirements: R1=met\n---\n## 改了什麼\n## 證據\n## 自己決定的事\n## 和交接單不同的地方\n## 還沒做\n## 人工驗收"),
        ],
    };
    for line in lines {
        s += "\n";
        s += &speak(l, line, &[]);
    }
    if change {
        s += "\n";
        s += &speak(l, later!("brief 寫 {}"), &[&tag]);
    }
    let names: Vec<&str> =
        o.skills.iter().map(|s| s.name.as_str()).chain(o.borrow.iter().map(String::as_str)).collect();
    if !names.is_empty() {
        s += "\n";
        s += &speak(l, later!("請使用這些 skill：{}"), &[&names.join(", ")]);
    }
    if notes {
        s += "\n";
        s += &speak(l, later!("/notes 裡有這台電腦的主人整理的筆記，可以參考。"), &[]);
    }
    s
}

/// 在沒有網路與憑證的沙箱裡，把改動整理成 commit 與 bundle。回傳改動的檔案數。
fn wrap_up(shop: &Shop, t: &Task, base: &str, o: &Offer) -> Result<u32> {
    const SCRIPT: &str = r#"
g() { git -c core.hooksPath=/dev/null -c core.fsmonitor=false "$@"; }
rm -f .git/index.lock
g checkout -q -B colla-result
g add -A
g diff --cached --quiet || g commit -q --no-verify -m "$2"
g diff --name-only "$1" HEAD | wc -l > /out/count
[ "$(cat /out/count)" = 0 ] && exit 0
g diff "$1" HEAD > /out/diff
g bundle create -q /out/result.bundle colla-result "^$1"
"#;
    let msg = format!("{}\n\ncolla #{}", o.title, o.job);
    let out = shop.shell(t, true, SCRIPT, &[base, &msg])?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        bail!(tlf!("無法整理結果：{}", line));
    }
    read_text(&t.dir.join("out/count"), 100)?.trim().parse().context(tl("無法整理結果"))
}

/// 寫進交換區。權限由資料夾的預設 ACL 決定，所以不能用會複製權限的 `fs::copy`。
fn hand_back(to: &Path, from: &mut impl Read) -> Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o660)
        .custom_flags(libc::O_NOFOLLOW)
        .open(to)
        .with_context(|| tlf!("無法寫入 {}", to.display()))?;
    io::copy(from, &mut f)?;
    Ok(())
}

// ------------------------------------------------------------------ 派工者：取回

/// 取回結果，回傳給派工者看的一句話。
pub fn collect(cfg: &Config, paths: &Paths, job: i64, attempt: u32, outcome: &Outcome, keep: bool) -> Result<String> {
    let key = job.to_string();
    let from = exchange(cfg, job, attempt).join("out");
    let results = paths.state.join("results");
    sys::private_dir(&results)?;
    let reply = match outcome {
        Outcome::Failed { .. } => String::new(),
        Outcome::Answered { text } | Outcome::Changed { text, .. } | Outcome::NoChange { text } => {
            read_text(&from.join("reply.md"), MAX_REPLY).unwrap_or_else(|_| text.clone())
        }
    };
    let said = match outcome {
        Outcome::Failed { reason } => tlf!("#{} 沒有完成：{}", job, reason),
        Outcome::Answered { .. } => tlf!("#{} 有回答了", job),
        Outcome::NoChange { .. } => tlf!("#{} 做完了，沒有改動檔案", job),
        Outcome::Changed { files, .. } => {
            let note = read_note(paths, &key)?;
            let project = note.project.clone().context(tl("派工時沒有專案"))?;
            let branch = fetch(paths, &from.join("result.bundle"), &note, job)?;
            fs::write(paths.result(job).with_extension("branch"), &branch)?;
            fs::write(paths.result(job).with_extension("project"), &project)?;
            if let Some(p) = &note.prompt {
                fs::write(paths.result(job).with_extension("prompt"), p)?;
            }
            tlf!("#{} 改了 {} 個檔案，放在 {} 的 branch {}", job, files, project, branch)
        }
    };
    let mut body = format!("{}\n\n{reply}\n", show(&said));
    if matches!(outcome, Outcome::Changed { .. } | Outcome::NoChange { .. }) {
        if let Ok(note) = read_note(paths, &key) {
            if let (Some(project), Some(base), Some(prompt)) = (&note.project, &note.base, &note.prompt) {
                if let Ok(brief) = crate::handoff::parse(prompt) {
                    if brief.kind == "change" {
                        let checks = rerun(paths, project, base, job, &brief, &reply)?;
                        body.push('\n');
                        body.push_str(&checks);
                        body.push('\n');
                    }
                }
            }
        }
    }
    // 這個檔案會直接打開來看，所以先換好語言
    fs::write(paths.result(job), show(&body))?;
    if !keep {
        tidy(cfg, paths, &key);
    }
    Ok(said)
}

fn rerun(paths: &Paths, project: &str, base: &str, job: i64, brief: &crate::handoff::Brief, report: &str) -> Result<String> {
    let repo = Path::new(project);
    let root = std::env::temp_dir().join(format!("colla-recheck-{job}"));
    let _ = fs::remove_dir_all(&root);
    let before = root.join("base");
    let after = root.join("result");
    export(repo, base, &before)?;
    let branch = fs::read_to_string(paths.result(job).with_extension("branch")).unwrap_or_else(|_| format!("colla/{job}"));
    let branch = branch.trim();
    let full = heads_ref(branch);
    ensure!(
        git(repo).args(["show-ref", "-q", "--verify", &full]).status().is_ok_and(|s| s.success()),
        tl("找不到結果 branch")
    );
    export(repo, &full, &after)?;
    let text = crate::handoff::recheck(&before, &after, brief, report);
    let _ = fs::remove_dir_all(&root);
    Ok(text)
}

fn export(repo: &Path, rev: &str, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    let mut archive = git(repo);
    archive.args(["archive", rev]);
    let out = archive.output().with_context(|| tlf!("無法執行 {}", "git archive"))?;
    ensure!(out.status.success(), tl("無法取出檢查用的副本"));
    let mut tar = Command::new("tar");
    tar.args(["-x", "-C"]).arg(dest);
    let mut child = tar.stdin(std::process::Stdio::piped()).spawn()?;
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), &out.stdout)?;
    ensure!(child.wait()?.success(), tl("無法取出檢查用的副本"));
    Ok(())
}

/// 退回後，從結果 branch 重新打包，沿用同一個編號。
pub fn pack_return(paths: &Paths, job: i64, prompt: &str) -> Result<()> {
    let key = job.to_string();
    let project = fs::read_to_string(paths.result(job).with_extension("project")).context(tl("找不到結果 branch"))?;
    let branch = fs::read_to_string(paths.result(job).with_extension("branch")).unwrap_or_else(|_| format!("colla/{job}"));
    let repo = Path::new(project.trim());
    let base = run(git(repo).args(["rev-parse", &heads_ref(branch.trim())]))?;
    let dir = outbox(paths, &key);
    let _ = fs::remove_dir_all(&dir);
    sys::private_dir(&dir)?;
    let name = keep_ref(&key);
    run(git(repo).args(["update-ref", &name, &base]))?;
    run(git(repo).args(["bundle", "create", "-q"]).arg(dir.join("base.bundle")).arg(&name))?;
    let filled = if crate::handoff::looks_like(prompt) { crate::handoff::fill(prompt, &base) } else { prompt.to_string() };
    let note = Note { project: Some(project.trim().into()), base: Some(base), parent: None, prompt: Some(filled) };
    fs::write(dir.join("note.json"), serde_json::to_vec(&note)?)?;
    Ok(())
}

/// 派出前在起點跑交接單裡的 run。
pub fn precheck(paths: &Paths, key: &str, prompt: &str, mode: Mode) -> Result<()> {
    let skills = 0;
    let brief = crate::handoff::validate(prompt, mode, skills)?;
    if brief.kind != "change" {
        return Ok(());
    }
    let note = read_note(paths, key)?;
    let (Some(project), Some(base)) = (note.project, note.base) else { return Ok(()) };
    let dir = std::env::temp_dir().join(format!("colla-precheck-{key}"));
    export(Path::new(&project), &base, &dir)?;
    let done = crate::handoff::precheck(&dir, &brief);
    let _ = fs::remove_dir_all(&dir);
    done.map(|_| ())
}

fn fetch(paths: &Paths, bundle: &Path, note: &Note, job: i64) -> Result<String> {
    // 先複製到自己的資料夾，之後執行者就換不掉了
    let mine = outbox(paths, &job.to_string()).join("result.bundle");
    io::copy(&mut open_safely(bundle, MAX_BUNDLE)?, &mut File::create(&mine)?)?;
    let repo = PathBuf::from(note.project.as_deref().unwrap_or_default());
    let exists = |b: &str| {
        git(&repo).args(["show-ref", "-q", "--verify", &format!("refs/heads/{b}")]).status().is_ok_and(|s| s.success())
    };
    let mut branch = format!("colla/{job}");
    let reuse = exists(&branch);
    for n in 2.. {
        if reuse || !exists(&branch) {
            break;
        }
        branch = format!("colla/{job}-{n}");
    }
    let temp = format!("refs/colla/{job}-result");
    run(git(&repo)
        .args(FSCK)
        .args(["fetch", "-q", "--no-tags", "--no-write-fetch-head"])
        .arg(&mine)
        .arg(format!("+refs/heads/colla-result:{temp}")))
    .context(tl("無法取回結果"))?;
    let made = (|| {
        // 結果必須是從我們交付的內容接續下去的
        let base = note.base.as_deref().context(tl("派工時沒有專案"))?;
        run(git(&repo).args(["merge-base", "--is-ancestor", base, &temp])).context(tl("結果不是從派工的內容改的"))?;
        let tip = match &note.parent {
            None => run(git(&repo).args(["rev-parse", &temp]))?,
            // 交付時沒有歷史，把結果接回原本的 commit
            Some(parent) => {
                let msg = run(git(&repo).args(["log", "-1", "--format=%B", &temp]))?;
                let tree = format!("{temp}^{{tree}}");
                run(git(&repo).args([
                    "-c",
                    "user.name=colla",
                    "-c",
                    "user.email=colla@localhost",
                    "commit-tree",
                    &tree,
                    "-p",
                    parent,
                    "-m",
                    &msg,
                ]))?
            }
        };
        let dest = heads_ref(&branch);
        if reuse {
            run(git(&repo).args(["update-ref", &dest, &tip]))
        } else {
            run(git(&repo).args(["update-ref", &dest, &tip, ""]))
        }
    })();
    let _ = git(&repo).args(["update-ref", "-d", &temp]).output();
    made?;
    Ok(branch)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lab {
        root: PathBuf,
        cfg: Config,
        paths: Paths,
        project: Project,
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn lab(history_mb: u64) -> Lab {
        let root = std::env::temp_dir().join(format!("colla-job-{}", sys::hex(&sys::random::<8>())));
        let repo = root.join("uart");
        for d in ["uart", "jobs", "state", "home/.agents/skills/fast"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("home/.agents/skills/fast/SKILL.md"), "快").unwrap();
        run(git(&repo).args(["init", "-q", "-b", "main"])).unwrap();
        for kv in [["user.name", "t"], ["user.email", "t@t"]] {
            run(git(&repo).arg("config").args(kv)).unwrap();
        }
        fs::write(repo.join("a.c"), "一\n").unwrap();
        run(git(&repo).args(["add", "."])).unwrap();
        run(git(&repo).args(["commit", "-qm", "first"])).unwrap();
        fs::write(repo.join("a.c"), "一\n還沒提交\n").unwrap();
        fs::write(repo.join("secret.key"), "x").unwrap();
        let cfg = Config { jobs: root.join("jobs"), skills: root.join("dept"), history_mb, ..Config::default() };
        let paths = Paths { home: root.join("home"), state: root.join("state"), config: root.join("none") };
        let project = Project { name: "uart".into(), path: repo.to_string_lossy().into(), notes: vec![] };
        Lab { root, cfg, paths, project }
    }

    fn draft(skills: &[&str]) -> Draft {
        Draft {
            ticket: 1,
            channel: "大廳".into(),
            to: Some("ben".into()),
            project: Some("uart".into()),
            mode: Mode::Edit,
            prompt: "x".into(),
            skills: skills.iter().map(|s| s.to_string()).collect(),
            borrow: vec![],
            after: None,
            session: None,
        }
    }

    /// 模擬執行者：從 bundle 建立副本、改一個檔案、再打包回來。
    fn work(l: &Lab, dir: &Path) -> String {
        fs::create_dir_all(dir.join("repo")).unwrap();
        let base = unpack(&exchange(&l.cfg, 7, 1).join("in/base.bundle"), dir).unwrap();
        let repo = dir.join("repo");
        assert_eq!(fs::read_to_string(repo.join("a.c")).unwrap(), "一\n還沒提交\n");
        assert!(!repo.join("secret.key").exists(), "未追蹤的檔案不能帶出去");
        fs::write(repo.join("a.c"), "改好了\n").unwrap();
        let id = ["-c", "user.name=b", "-c", "user.email=b@b"];
        run(plain_git(&repo).args(["checkout", "-q", "-B", "colla-result"])).unwrap();
        run(plain_git(&repo).args(id).args(["commit", "-qam", "做完"])).unwrap();
        let out = exchange(&l.cfg, 7, 1).join("out/result.bundle");
        run(plain_git(&repo).args(["bundle", "create", "-q"]).arg(out).args(["colla-result", &format!("^{base}")]))
            .unwrap();
        base
    }

    fn round_trip(history_mb: u64) -> (Lab, String) {
        let l = lab(history_mb);
        let before = run(git(Path::new(&l.project.path)).args(["status", "--porcelain"])).unwrap();
        let p = pack(&l.cfg, &l.paths, Some(&l.project), None, &draft(&["fast"]), "t1").unwrap();
        assert_eq!(p.left_out, ["secret.key"]);
        assert_eq!(p.skills[0].name, "fast");
        rename(&l.paths, "t1", "7").unwrap();
        assert_eq!(pending(&l.paths), [7]);
        handover(&l.cfg, &l.paths, 7, 1, "ben").unwrap();
        let given = exchange(&l.cfg, 7, 1).join("in/skills/fast");
        assert_eq!(skills::hash(&given).unwrap(), p.skills[0].hash);
        work(&l, &l.root.join("ben"));
        let said = collect(&l.cfg, &l.paths, 7, 1, &Outcome::Changed { files: 1, text: String::new() }, false).unwrap();
        assert!(said.contains("colla/7"), "{said}");
        assert_eq!(fs::read_to_string(l.paths.result(7).with_extension("branch")).unwrap(), "colla/7");
        let repo = Path::new(&l.project.path);
        assert_eq!(run(git(repo).args(["status", "--porcelain"])).unwrap(), before, "不能動到派工者的檔案");
        assert_eq!(run(git(repo).args(["show", "colla/7:a.c"])).unwrap(), "改好了");
        assert_eq!(run(git(repo).args(["for-each-ref", "refs/colla"])).unwrap(), "", "暫時的 ref 要清掉");
        assert!(!exchange(&l.cfg, 7, 1).exists() && pending(&l.paths).is_empty());
        let log = run(git(repo).args(["log", "--format=%s", "colla/7"])).unwrap();
        (l, log)
    }

    #[test]
    fn round_trip_with_history() {
        let (_l, log) = round_trip(100);
        assert_eq!(log, "做完\ncolla：派工當下的內容\nfirst");
    }

    #[test]
    fn round_trip_without_history_joins_the_original_commit() {
        // 上限 0 代表任何 repo 都算大
        let l = lab(0);
        let repo = Path::new(&l.project.path);
        // 讓 repo 超過 1 MB
        let noise: Vec<u8> = (0..80).flat_map(|_| sys::random::<32_768>()).collect();
        fs::write(repo.join("big"), noise).unwrap();
        run(git(repo).args(["add", "big"])).unwrap();
        run(git(repo).args(["commit", "-qm", "big"])).unwrap();
        pack(&l.cfg, &l.paths, Some(&l.project), None, &draft(&[]), "7").unwrap();
        handover(&l.cfg, &l.paths, 7, 1, "ben").unwrap();
        let dir = l.root.join("ben");
        work(&l, &dir);
        assert_eq!(
            run(plain_git(&dir.join("repo")).args(["rev-list", "--count", "HEAD"])).unwrap(),
            "2",
            "執行者看不到歷史"
        );
        collect(&l.cfg, &l.paths, 7, 1, &Outcome::Changed { files: 1, text: String::new() }, false).unwrap();
        let log = run(git(repo).args(["log", "--format=%s", "colla/7"])).unwrap();
        assert_eq!(log, "做完\ncolla：派工當下的內容\nbig\nfirst");
    }

    /// 接手：帶過去的是副本裡做到一半的內容，結果回到原本的 repo。
    #[test]
    fn a_half_done_copy_can_be_handed_over() {
        let l = lab(100);
        let repo = Path::new(&l.project.path);
        run(git(repo).args(["commit", "-qam", "second"])).unwrap();
        let (tree, copy, _) = super::super::trees::create(repo, "half", &l.root).unwrap();
        fs::write(copy.join("new.c"), "做到一半\n").unwrap();
        fs::write(copy.join("a.c"), "一\n還沒提交\n").unwrap();
        super::super::trees::commit(&tree, "做到這裡").unwrap();
        pack(&l.cfg, &l.paths, Some(&l.project), Some(&copy), &draft(&[]), "7").unwrap();
        handover(&l.cfg, &l.paths, 7, 1, "ben").unwrap();
        let ben = l.root.join("ben");
        work(&l, &ben);
        assert_eq!(fs::read_to_string(ben.join("repo/new.c")).unwrap(), "做到一半\n");
        // 原本的副本收掉之後，結果還是拿得回來
        super::super::trees::put_away(&tree, "").unwrap();
        collect(&l.cfg, &l.paths, 7, 1, &Outcome::Changed { files: 1, text: String::new() }, false).unwrap();
        assert_eq!(run(git(repo).args(["show", "colla/7:new.c"])).unwrap(), "做到一半");
        assert_eq!(run(git(repo).args(["show", "colla/7:a.c"])).unwrap(), "改好了");
    }

    /// 交回前檢查發生在 tidy 之前，這時 refs/colla/N 還指著起點。
    #[test]
    fn recheck_reads_the_result_while_the_keep_ref_exists() {
        let l = lab(100);
        let mut d = draft(&[]);
        d.prompt = "改 a.c\n---\nkind: change\nproject: uart\nmay_change: [a.c]\nchecks:\n  - run: cat a.c\n    expect: 改好了\n    proves: [R1]\n---\n改檔\n".into();
        pack(&l.cfg, &l.paths, Some(&l.project), None, &d, "t1").unwrap();
        rename(&l.paths, "t1", "7").unwrap();
        handover(&l.cfg, &l.paths, 7, 1, "ben").unwrap();
        work(&l, &l.root.join("ben"));
        collect(&l.cfg, &l.paths, 7, 1, &Outcome::Changed { files: 1, text: String::new() }, true).unwrap();
        let repo = Path::new(&l.project.path);
        assert!(git(repo).args(["show-ref", "-q", "--verify", "refs/colla/7"]).status().unwrap().success());
        let text = fs::read_to_string(l.paths.result(7)).unwrap();
        assert!(text.contains("交回前檢查通過"), "{text}");
        assert_eq!(run(git(repo).args(["show", "refs/heads/colla/7:a.c"])).unwrap(), "改好了");
    }

    #[test]
    fn results_must_build_on_what_was_sent() {
        let l = lab(100);
        pack(&l.cfg, &l.paths, Some(&l.project), None, &draft(&[]), "7").unwrap();
        handover(&l.cfg, &l.paths, 7, 1, "ben").unwrap();
        // 執行者回傳一段毫不相干的歷史
        let other = l.root.join("other");
        fs::create_dir(&other).unwrap();
        run(plain_git(&other).args(["init", "-q", "-b", "colla-result"])).unwrap();
        fs::write(other.join("x"), "x").unwrap();
        run(plain_git(&other).args(["add", "."])).unwrap();
        run(plain_git(&other).args(["-c", "user.name=b", "-c", "user.email=b", "commit", "-qm", "x"])).unwrap();
        let out = exchange(&l.cfg, 7, 1).join("out/result.bundle");
        run(plain_git(&other).args(["bundle", "create", "-q"]).arg(&out).arg("colla-result")).unwrap();
        let changed = Outcome::Changed { files: 1, text: String::new() };
        assert!(collect(&l.cfg, &l.paths, 7, 1, &changed, false).is_err());
        // 或是放一個指向派工者私人檔案的捷徑
        fs::remove_file(&out).unwrap();
        std::os::unix::fs::symlink(l.root.join("uart/secret.key"), &out).unwrap();
        assert!(collect(&l.cfg, &l.paths, 7, 1, &changed, false).is_err());
    }
}
