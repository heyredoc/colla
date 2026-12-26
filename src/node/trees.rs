//! 獨立副本：每個 agent 在自己的 git worktree 裡改檔，做完再合併回來。
//!
//! 這裡的指令都可能很慢，要在主迴圈以外的執行緒呼叫。

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::lang::{list_later, tl, tlf};
use crate::proto::*;
use crate::sys;

/// 差異超過這個長度就不附上後面的內容。
const MOST: usize = 1024 * 1024;
/// 最多列出幾個檔案
const FILES: usize = 2000;

fn git(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(["-c", "core.quotePath=false"]);
    // 訊息固定用英文，才能判斷失敗的原因
    c.env("LC_ALL", "C.UTF-8").env("GIT_TERMINAL_PROMPT", "0").env("GIT_EDITOR", "true");
    c.env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env_remove("GIT_INDEX_FILE");
    c
}

fn run(c: &mut Command) -> Result<String> {
    let out = c.output().context(tl("無法執行 git"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let why = err.lines().map(str::trim).rfind(|l| !l.is_empty() && *l != "Aborting");
        let bare = |s: &str| s.trim_start_matches("fatal: ").trim_start_matches("error: ").to_string();
        bail!(why.map_or_else(|| tl("git 指令失敗"), bare));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

pub fn head(dir: &Path) -> Option<String> {
    run(git(dir).args(["rev-parse", "--verify", "-q", "HEAD^{commit}"])).ok()
}

fn branch_of(dir: &Path) -> Option<String> {
    run(git(dir).args(["symbolic-ref", "--short", "-q", "HEAD"])).ok()
}

/// 從工作內容取出適合當 branch 的英文字。沒有英文時用日期。
pub fn slug(task: &str, agent: &str, many: bool) -> String {
    let line = task.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut words: Vec<String> = Vec::new();
    for w in line.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()) {
        if words.len() == 4 || words.iter().map(|w| w.len() + 1).sum::<usize>() + w.len() > 32 {
            break;
        }
        words.push(w.to_ascii_lowercase());
    }
    // 只剩一兩個字母看不出是什麼事
    let short = words.concat().len() < 3;
    if short {
        words = vec![sys::date(sys::now()).chars().filter(char::is_ascii_digit).collect()];
    }
    if many || short {
        words.push(agent.into());
    }
    words.join("-")
}

/// 建立副本。回傳副本、要在哪個資料夾執行，以及該告訴使用者的事。
pub fn create(dir: &Path, slug: &str, spare: &Path) -> Result<(Tree, PathBuf, Vec<String>)> {
    let top = run(git(dir).args(["rev-parse", "--show-toplevel"]));
    let root = PathBuf::from(top.map_err(|_| anyhow::anyhow!(tl("這個資料夾不在 git repo 裡，不能開獨立副本")))?);
    let inside = run(git(dir).args(["rev-parse", "--show-prefix"]))?;
    let base = head(&root).context(tl("這個 repo 還沒有任何 commit，先 commit 一次才能開獨立副本"))?;
    let onto = branch_of(&root).context(tl("目前沒有在任何 branch 上，先切到一個 branch 才能開獨立副本"))?;

    let repo = root.file_name().map_or_else(|| "repo".into(), |n| n.to_string_lossy().into_owned());
    // 放在原本的 repo 旁邊，用相對路徑引用的東西才找得到
    let beside = root.parent().filter(|p| writable(p)).unwrap_or(spare);
    fs::create_dir_all(beside)?;
    let free = |n: u32| {
        let name = if n == 1 { slug.to_string() } else { format!("{slug}-{n}") };
        let (path, branch) = (beside.join(format!("{repo}--{name}")), format!("colla/{name}"));
        let used = git(&root).args(["show-ref", "--verify", "-q", &format!("refs/heads/{branch}")]).status();
        (!path.exists() && !used.is_ok_and(|s| s.success())).then_some((path, branch))
    };
    let (path, branch) = (1..100).find_map(free).context(tl("同名的副本太多了，換一個名稱"))?;
    run(git(&root).args(["worktree", "add", "-q", "-b", &branch]).arg(&path).arg(&base))?;

    let mut notes = Vec::new();
    let dirty = run(git(&root).args(["status", "--porcelain"])).unwrap_or_default().lines().count();
    if dirty > 0 {
        notes.push(tlf!("{} 有 {} 個還沒 commit 的改動，沒有帶進副本", repo, dirty));
    }
    if path.join(".gitmodules").exists() {
        notes.push(tl("副本裡還沒有 submodule，需要的話執行 git submodule update --init"));
    }
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let tree = Tree { root: text(&root), path: text(&path), branch, base, onto };
    let start = path.join(&inside);
    // 用 components 去掉最後面的斜線
    let start = if start.is_dir() { start.components().collect() } else { path };
    Ok((tree, start, notes))
}

fn writable(p: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else { return false };
    // SAFETY: c 是有效的 C 字串。
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// 和哪個 commit 比較。合併過之後，已經合併的部分就不再算是改動。
fn since(t: &Tree) -> String {
    let onto = format!("refs/heads/{}", t.onto);
    run(git(Path::new(&t.path)).args(["merge-base", &onto, "HEAD"])).unwrap_or_else(|_| t.base.clone())
}

/// 從哪裡開始算改動。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Mark {
    /// 開工當下的內容，包含還沒 commit 的修改
    pub commit: String,
    /// 在這之前就有、也沒再改過的檔案，不算是改動
    pub at: i64,
}

/// 記下資料夾現在的樣子。不會動到任何檔案。
pub fn mark(dir: &Path) -> Option<Mark> {
    // 沒有修改時 stash create 什麼都不印
    let now = run(git(dir).args(["stash", "create"])).ok().filter(|s| !s.is_empty());
    Some(Mark { commit: now.or_else(|| head(dir))?, at: sys::now() })
}

/// 資料夾目前的內容和 `base` 的差異，包含還沒 commit 與還沒追蹤的檔案。不會動到真正的 index。
/// `since` 有值時，在那之前就有的未追蹤檔案不算。
fn compare(dir: &Path, base: &str, since: Option<i64>, args: &[&str]) -> Result<Vec<u8>> {
    let real = dir.join(run(git(dir).args(["rev-parse", "--git-path", "index"]))?);
    let copy = real.with_file_name(format!("colla-index-{}", sys::hex(&sys::random::<6>())));
    if real.exists() {
        fs::copy(&real, &copy)?;
    }
    let out = (|| {
        match since {
            None => drop(run(git(dir).env("GIT_INDEX_FILE", &copy).args(["add", "-A", "-N", ":/"]))?),
            Some(at) => {
                let top = PathBuf::from(run(git(dir).args(["rev-parse", "--show-toplevel"]))?);
                let new = newer(&top, at)?;
                for some in new.chunks(500) {
                    run(git(&top).env("GIT_INDEX_FILE", &copy).args(["add", "-N", "--"]).args(some))?;
                }
            }
        }
        let mut c = git(dir);
        c.env("GIT_INDEX_FILE", &copy).args(["diff", "--no-ext-diff", "--no-textconv", "--no-color", "-M"]);
        let out = c.args(args).arg(base).arg("--").output()?;
        ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim());
        Ok(out.stdout)
    })();
    let _ = fs::remove_file(copy);
    out
}

/// 在 `at` 之後才出現或改過的未追蹤檔案。
fn newer(top: &Path, at: i64) -> Result<Vec<PathBuf>> {
    use std::os::unix::ffi::OsStringExt;
    let out = git(top).args(["ls-files", "-o", "--exclude-standard", "-z"]).output()?;
    let names = out.stdout.split(|b| *b == 0).filter(|n| !n.is_empty());
    let paths = names.map(|n| PathBuf::from(std::ffi::OsString::from_vec(n.to_vec())));
    let fresh = |p: &PathBuf| fs::symlink_metadata(top.join(p)).is_ok_and(|m| m.mtime() >= at);
    Ok(paths.filter(fresh).collect())
}

fn numbers(b: &[u8]) -> Vec<Changed> {
    let text = String::from_utf8_lossy(b);
    let mut parts = text.split('\0');
    let mut out = Vec::new();
    while let Some(p) = parts.next() {
        let mut f = p.splitn(3, '\t');
        let (Some(add), Some(del), Some(path)) = (f.next(), f.next(), f.next()) else { continue };
        // 改名時路徑是空的，後面接著舊名稱與新名稱
        let path = if path.is_empty() {
            let old = parts.next().unwrap_or_default();
            format!("{old} → {}", parts.next().unwrap_or_default())
        } else {
            path.into()
        };
        // 二進位檔的行數是 -
        out.push(Changed { path, add: add.parse().unwrap_or(0), del: del.parse().unwrap_or(0) });
    }
    out
}

fn build(mut files: Vec<Changed>, mut text: Vec<u8>, onto: Option<String>) -> Diff {
    let more = text.len() > MOST || files.len() > FILES;
    files.truncate(FILES);
    if text.len() > MOST {
        let end = text[..MOST].iter().rposition(|b| *b == b'\n').unwrap_or(MOST);
        text.truncate(end);
    }
    // 檔案裡的終端機控制碼不能照樣印出來
    let clean = |c: &char| !c.is_control() || matches!(c, '\n' | '\t');
    let text = String::from_utf8_lossy(&text).chars().filter(clean).collect();
    Diff { files, text, more, onto, error: String::new() }
}

/// 和什麼比較，以及要不要排除早就有的檔案。
fn from(dir: &Path, mark: Option<&Mark>, tree: Option<&Tree>) -> Result<(String, Option<i64>)> {
    if let Some(t) = tree {
        return Ok((since(t), None));
    }
    let m = mark.context(tl("這個資料夾不在 git repo 裡，看不到改動"))?;
    // 太久以前的紀錄可能已經被 git gc 清掉
    let there = git(dir).args(["cat-file", "-e", &m.commit]).stderr(Stdio::null()).status()?.success();
    let base = if there { m.commit.clone() } else { head(dir).context(tl("這個 repo 還沒有任何 commit"))? };
    Ok((base, Some(m.at)))
}

pub fn count(dir: &Path, mark: Option<&Mark>, tree: Option<&Tree>) -> Result<u32> {
    let (base, at) = from(dir, mark, tree)?;
    Ok(numbers(&compare(dir, &base, at, &["--numstat", "-z"])?).len() as u32)
}

/// 一個窗格做了哪些改動。沒有獨立副本時，從它開工的時候算起。
pub fn diff(dir: &Path, mark: Option<&Mark>, tree: Option<&Tree>) -> Result<Diff> {
    let (base, at) = from(dir, mark, tree)?;
    let files = numbers(&compare(dir, &base, at, &["--numstat", "-z"])?);
    Ok(build(files, compare(dir, &base, at, &[])?, tree.map(|t| t.onto.clone())))
}

/// 一個 branch 相對於目前 branch 多了什麼。
pub fn branch_diff(root: &Path, branch: &str) -> Result<Diff> {
    ensure!(exists(root, branch), tlf!("找不到 {}，可能已經合併過了", branch));
    let onto = branch_of(root).context(tl("目前沒有在任何 branch 上"))?;
    let range = format!("HEAD...{branch}");
    let show = |args: &[&str]| -> Result<Vec<u8>> {
        let mut c = git(root);
        c.args(["diff", "--no-ext-diff", "--no-textconv", "--no-color", "-M"]).args(args).arg(&range).arg("--");
        Ok(c.output()?.stdout)
    };
    Ok(build(numbers(&show(&["--numstat", "-z"])?), show(&[])?, Some(onto)))
}

/// 等 branch 出現，最多等 `most`。
pub fn arrive(root: &Path, branch: &str, most: Duration) {
    let until = Instant::now() + most;
    while Instant::now() < until && !exists(root, branch) {
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn exists(root: &Path, branch: &str) -> bool {
    let name = format!("refs/heads/{branch}");
    git(root).args(["show-ref", "--verify", "-q", &name]).status().is_ok_and(|s| s.success())
}

/// 把副本裡的改動全部 commit。沒有東西可以 commit 時回傳 false。
pub fn commit(t: &Tree, message: &str) -> Result<bool> {
    let dir = Path::new(&t.path);
    run(git(dir).args(["add", "-A"]))?;
    if git(dir).args(["diff", "--cached", "--quiet"]).status()?.success() {
        return Ok(false);
    }
    let out = git(dir).args(["commit", "-q", "-m", message]).output()?;
    if out.status.success() {
        return Ok(true);
    }
    let err = String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
    if err.contains("tell me who you are") {
        bail!(tl("git 還不知道你是誰。先執行 git config --global user.name 名字，再設定 user.email"));
    }
    // 多半是 pre-commit 檢查沒過，最後幾行會說明原因
    let mut why: Vec<&str> = err.lines().rev().map(str::trim).filter(|l| !l.is_empty()).take(3).collect();
    why.reverse();
    bail!(tlf!("沒辦法 commit：{}", why.join(" ")))
}

/// 合併到 `root` 目前的 branch。有衝突就還原，不留下合併到一半的狀態。
pub fn merge(root: &Path, branch: &str, onto: Option<&str>) -> Result<Merged> {
    ensure!(exists(root, branch), tlf!("找不到 {}，可能已經合併過了", branch));
    let now = branch_of(root).context(tl("目前沒有在任何 branch 上，先切到要合併進去的 branch"))?;
    if let Some(onto) = onto.filter(|o| *o != now) {
        bail!(tlf!("{} 目前在 {}，先切回 {} 再合併", root.display(), now, onto));
    }
    let before = head(root).context(tl("這個 repo 還沒有任何 commit"))?;
    let out = git(root).args(["merge", "--no-edit", branch]).output()?;
    if out.status.success() {
        let files = run(git(root).args(["diff", "--name-only", &before, "HEAD"]))?.lines().count();
        let text = if files == 0 { tl("沒有新的改動") } else { tlf!("{} 個檔案合併到 {} 了", files, now) };
        return Ok(Merged { ok: true, text, conflicts: Vec::new() });
    }
    let clash: Vec<String> =
        run(git(root).args(["diff", "--name-only", "--diff-filter=U"]))?.lines().map(Into::into).collect();
    if !clash.is_empty() {
        run(git(root).args(["merge", "--abort"]))?;
        let text = tlf!("和 {} 有衝突，已經還原", now);
        return Ok(Merged { ok: false, text, conflicts: clash });
    }
    let err = String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
    let mine: Vec<&str> = err.lines().filter(|l| l.starts_with('\t')).map(str::trim).collect();
    if err.contains("would be overwritten") && !mine.is_empty() {
        bail!(tlf!("{} 有還沒 commit 的改動，合併會蓋掉它。先 commit 或 stash 再試一次", list_later(&mine)));
    }
    let why = err.lines().find(|l| !l.trim().is_empty());
    bail!(why.map_or_else(|| tl("合併失敗"), |l| l.trim_start_matches("error: ").into()))
}

/// 移除副本與它的 branch。`force` 時連沒合併的改動一起丟掉。
pub fn remove(t: &Tree, force: bool) -> Result<()> {
    let root = Path::new(&t.root);
    run(git(root).args(["worktree", "remove", "--force"]).arg(&t.path))?;
    run(git(root).args(["branch", if force { "-D" } else { "-d" }, &t.branch]))?;
    Ok(())
}

/// 收掉副本，改動留在 branch 上。沒有改動時連 branch 一起移除。
pub fn put_away(t: &Tree, message: &str) -> Result<Option<String>> {
    commit(t, message)?;
    let empty = numbers(&compare(Path::new(&t.path), &since(t), None, &["--numstat", "-z"])?).is_empty();
    if empty {
        remove(t, true)?;
        return Ok(None);
    }
    run(git(Path::new(&t.root)).args(["worktree", "remove", "--force"]).arg(&t.path))?;
    Ok(Some(t.branch.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::{show, why};

    struct Lab(PathBuf);

    impl Lab {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("colla-tree-{}", sys::hex(&sys::random::<6>())));
            let l = Self(dir);
            fs::create_dir_all(l.repo().join("src")).unwrap();
            l.write("src/a.c", "int a;\n");
            l.git(&["init", "-q", "-b", "main"]);
            l.git(&["config", "user.name", "t"]);
            l.git(&["config", "user.email", "t@t"]);
            l.save("first");
            l
        }
        fn repo(&self) -> PathBuf {
            self.0.join("uart fw")
        }
        fn write(&self, p: &str, s: &str) {
            fs::write(self.repo().join(p), s).unwrap();
        }
        fn git(&self, args: &[&str]) -> String {
            run(git(&self.repo()).args(args)).unwrap()
        }
        fn save(&self, m: &str) {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "-m", m]);
        }
        fn tree(&self, slug: &str) -> Tree {
            create(&self.repo(), slug, &self.0.join("spare")).unwrap().0
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn slugs_are_readable_branch_names() {
        assert_eq!(slug("Fix the RX timeout in uart_init()\n細節", "claude", false), "fix-the-rx-timeout");
        assert_eq!(slug("修 uart timeout", "codex", true), "uart-timeout-codex");
        assert!(slug("整理初始化", "claude", false).ends_with("-claude"));
        assert!(slug("改 a", "x", false).chars().next().unwrap().is_ascii_digit());
    }

    #[test]
    fn a_tree_starts_in_the_same_subfolder_and_leaves_dirty_work_behind() {
        let l = Lab::new();
        l.write("src/a.c", "int a; /* 改到一半 */\n");
        let (t, dir, notes) = create(&l.repo().join("src"), "x", &l.0).unwrap();
        assert!(dir.to_string_lossy().ends_with("uart fw--x/src"), "{dir:?}");
        assert_eq!((t.branch.as_str(), t.onto.as_str()), ("colla/x", "main"));
        assert_eq!(fs::read_to_string(dir.join("a.c")).unwrap(), "int a;\n");
        assert!(show(&notes[0]).contains("1 個還沒 commit"));
        // 同名時換一個名稱
        let (t, dir, _) = create(&l.repo(), "x", &l.0).unwrap();
        assert_eq!((t.branch.as_str(), dir.to_string_lossy().into_owned()), ("colla/x-2", t.path));
    }

    #[test]
    fn diff_sees_commits_edits_and_new_files_without_touching_the_index() {
        let l = Lab::new();
        let t = l.tree("x");
        let p = PathBuf::from(&t.path);
        fs::write(p.join("src/a.c"), "int a = 1;\n").unwrap();
        commit(&t, "one").unwrap();
        fs::write(p.join("src/a.c"), "int a = 2;\n").unwrap();
        fs::write(p.join("新增.md"), "說明\n\x1b[2J\n").unwrap();
        let before = run(git(&p).args(["status", "--porcelain"])).unwrap();
        let d = diff(&p, None, Some(&t)).unwrap();
        let names: Vec<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(names, ["src/a.c", "新增.md"]);
        assert!(d.text.contains("+int a = 2;") && d.text.contains("+說明") && !d.text.contains("a = 1"));
        assert!(d.text.contains("+[2J") && !d.text.contains('\x1b'), "控制碼要拿掉");
        assert_eq!(d.onto.as_deref(), Some("main"));
        assert_eq!(run(git(&p).args(["status", "--porcelain"])).unwrap(), before);
        assert_eq!(count(&p, None, Some(&t)).unwrap(), 2);
    }

    #[test]
    fn working_in_place_counts_only_what_came_after_the_start() {
        let l = Lab::new();
        // 開工之前就改到一半的東西
        l.write("src/a.c", "int a; /* 我自己改的 */\n");
        l.write("筆記.txt", "舊的\n");
        let old = fs::File::options().write(true).open(l.repo().join("筆記.txt")).unwrap();
        old.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60)).unwrap();
        let m = mark(&l.repo()).unwrap();
        assert_eq!(count(&l.repo(), Some(&m), None).unwrap(), 0);
        l.write("src/a.c", "int a; /* 我自己改的 */\nint b;\n");
        l.write("new.c", "1\n");
        let d = diff(&l.repo().join("src"), Some(&m), None).unwrap();
        let names: Vec<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!((names, d.onto), (vec!["new.c", "src/a.c"], None));
        assert!(d.text.contains("+int b;") && !d.text.contains("-int a"));
        // 改了早就有的檔案也看得到
        l.write("筆記.txt", "新的\n");
        assert_eq!(count(&l.repo(), Some(&m), None).unwrap(), 3);
        // commit 之後還是看得到從開工到現在的改動，重新記一次才歸零
        l.save("done");
        assert_eq!(count(&l.repo(), Some(&m), None).unwrap(), 3);
        assert_eq!(count(&l.repo(), mark(&l.repo()).as_ref(), None).unwrap(), 0);
        // 紀錄被清掉時，改和目前的 commit 比
        let gone = Mark { commit: "0".repeat(40), at: m.at };
        assert_eq!(count(&l.repo(), Some(&gone), None).unwrap(), 0);
        assert!(l.git(&["stash", "list"]).is_empty());
    }

    #[test]
    fn merging_brings_everything_back_and_cleans_up() {
        let l = Lab::new();
        let t = l.tree("x");
        fs::write(Path::new(&t.path).join("src/a.c"), "int a = 1;\n").unwrap();
        assert!(commit(&t, "改好了").unwrap() && !commit(&t, "再一次").unwrap());
        let m = merge(&l.repo(), &t.branch, Some("main")).unwrap();
        assert!(m.ok && show(&m.text).contains("1 個檔案"), "{m:?}");
        assert_eq!(count(Path::new(&t.path), None, Some(&t)).unwrap(), 0, "合併過的不再算改動");
        remove(&t, false).unwrap();
        assert!(!Path::new(&t.path).exists() && !exists(&l.repo(), &t.branch));
        assert_eq!(fs::read_to_string(l.repo().join("src/a.c")).unwrap(), "int a = 1;\n");
    }

    #[test]
    fn a_failed_merge_leaves_the_repo_as_it_was() {
        let l = Lab::new();
        let t = l.tree("x");
        fs::write(Path::new(&t.path).join("src/a.c"), "int a = 1;\n").unwrap();
        commit(&t, "x").unwrap();
        // 還沒 commit 的改動不能被蓋掉
        l.write("src/a.c", "int a = 9;\n");
        let e = merge(&l.repo(), &t.branch, Some("main")).unwrap_err().to_string();
        assert!(e.contains("src/a.c") && e.contains("還沒 commit"), "{e}");
        // 內容衝突時列出檔案並還原
        l.save("mine");
        let m = merge(&l.repo(), &t.branch, Some("main")).unwrap();
        assert_eq!((m.ok, m.conflicts), (false, vec!["src/a.c".to_string()]));
        assert_eq!(l.git(&["status", "--porcelain"]), "");
        // 使用者已經切到別的 branch
        l.git(&["switch", "-q", "-c", "other"]);
        assert!(why(&merge(&l.repo(), &t.branch, Some("main")).unwrap_err()).contains("先切回 main"));
    }

    #[test]
    fn putting_away_keeps_work_on_the_branch() {
        let l = Lab::new();
        let t = l.tree("x");
        fs::write(Path::new(&t.path).join("new.c"), "1\n").unwrap();
        assert_eq!(put_away(&t, "還沒做完").unwrap().as_deref(), Some("colla/x"));
        assert!(!Path::new(&t.path).exists());
        assert_eq!(branch_diff(&l.repo(), "colla/x").unwrap().files[0].path, "new.c");
        // 什麼都沒改就不留下痕跡
        let t = l.tree("y");
        assert_eq!(put_away(&t, "").unwrap(), None);
        assert!(!exists(&l.repo(), "colla/y"));
    }

    #[test]
    fn explains_why_a_tree_is_not_possible() {
        let l = Lab::new();
        let why = |d: &Path| create(d, "x", &l.0).unwrap_err().to_string();
        assert!(why(&l.0).contains("不在 git repo"));
        l.git(&["checkout", "-q", "--detach"]);
        assert!(why(&l.repo()).contains("沒有在任何 branch"));
    }
}
