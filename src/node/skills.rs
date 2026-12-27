//! 尋找、打包與驗證 skill。

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

use crate::lang::tlf;
use crate::proto::good_name;
use crate::sys;

const MAX_FILES: usize = 300;
const MAX_BYTES: u64 = 5 << 20;

/// 個人 skill 的位置，和各家 CLI 會讀的相同。
const PERSONAL: [&str; 5] =
    [".agents/skills", ".cursor/skills", ".claude/skills", ".grok/skills", ".config/opencode/skills"];
/// 專案內的 skill，已經跟著 repo 走
pub const IN_REPO: [&str; 6] =
    [".agents/skills", ".cursor/skills", ".claude/skills", ".codex/skills", ".grok/skills", ".opencode/skills"];

fn places(home: &Path, dept: &Path) -> Vec<PathBuf> {
    PERSONAL.iter().map(|p| home.join(p)).chain([dept.to_path_buf()]).collect()
}

/// 可以附上的 skill 名稱。
pub fn list(home: &Path, dept: &Path) -> Vec<String> {
    let mut out: Vec<String> = places(home, dept)
        .iter()
        .filter_map(|p| fs::read_dir(p).ok())
        .flatten()
        .flatten()
        .filter(|e| e.path().join("SKILL.md").is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| good_name(n))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// 找出 skill 的資料夾。不同地方有同名但內容不同的 skill 時，不猜要用哪一個。
pub fn find(name: &str, home: &Path, dept: &Path) -> Result<PathBuf> {
    if !good_name(name) {
        bail!(tlf!("skill 名稱不正確：{}", name));
    }
    let mut found: Option<(PathBuf, String)> = None;
    for p in places(home, dept) {
        let dir = p.join(name);
        if !dir.join("SKILL.md").is_file() {
            continue;
        }
        // 最上層可以是捷徑，例如 ~/.agents/skills 指向自己的 repo
        let dir = dir.canonicalize()?;
        let hash = hash(&dir)?;
        match &found {
            Some((other, h)) if *h != hash => {
                bail!(tlf!("有兩個不同的「{}」：{} 和 {}，請先改名", name, other.display(), dir.display()))
            }
            Some(_) => {}
            None => found = Some((dir, hash)),
        }
    }
    found.map(|f| f.0).with_context(|| tlf!("找不到 skill「{}」", name))
}

/// 列出所有檔案，相對路徑由小到大。內部不允許捷徑，避免帶出資料夾以外的內容。
fn files(dir: &Path) -> Result<Vec<PathBuf>> {
    fn walk(root: &Path, at: &Path, out: &mut Vec<PathBuf>, bytes: &mut u64) -> Result<()> {
        let mut entries = fs::read_dir(at)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for e in entries {
            let (kind, path) = (e.file_type()?, e.path());
            if e.file_name() == ".git" {
                continue;
            }
            if kind.is_dir() {
                walk(root, &path, out, bytes)?;
            } else if kind.is_file() {
                *bytes += e.metadata()?.len();
                out.push(path.strip_prefix(root)?.into());
            } else {
                bail!(tlf!("{} 不是一般檔案，不能放在 skill 裡", path.display()));
            }
            if out.len() > MAX_FILES || *bytes > MAX_BYTES {
                bail!(tlf!("skill 太大（上限 {} 個檔案、{} MB）", MAX_FILES, MAX_BYTES >> 20));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out, &mut 0)?;
    out.sort();
    Ok(out)
}

/// 資料夾裡所有檔案的相對路徑與內容。
pub fn read_all(dir: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    files(dir)?.into_iter().map(|f| Ok((f.clone(), fs::read(dir.join(f))?))).collect()
}

fn runnable(p: &Path) -> io::Result<bool> {
    Ok(fs::metadata(p)?.permissions().mode() & 0o100 != 0)
}

/// 內容、路徑與可執行權限的雜湊。
pub fn hash(dir: &Path) -> Result<String> {
    let mut h = Sha256::new();
    for f in files(dir)? {
        let path = dir.join(&f);
        let data = fs::read(&path)?;
        let name = f.to_string_lossy();
        h.update((name.len() as u64).to_le_bytes());
        h.update(name.as_bytes());
        h.update([u8::from(runnable(&path)?)]);
        h.update((data.len() as u64).to_le_bytes());
        h.update(&data);
    }
    Ok(sys::hex(&h.finalize()))
}

/// 複製到 `to`，回傳複製後內容的雜湊。
pub fn copy(from: &Path, to: &Path) -> Result<String> {
    if !from.join("SKILL.md").is_file() {
        bail!(tlf!("{} 沒有 SKILL.md", from.display()));
    }
    crate::handoff::skill_lines_ok(&from.join("SKILL.md"))?;
    for f in files(from)? {
        let (src, dst) = (from.join(&f), to.join(&f));
        fs::create_dir_all(dst.parent().expect("檔案一定在資料夾裡"))?;
        fs::write(&dst, fs::read(&src)?)?;
        let mode = if runnable(&src)? { 0o700 } else { 0o600 };
        fs::set_permissions(&dst, fs::Permissions::from_mode(mode))?;
    }
    hash(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("colla-test-{}", sys::hex(&sys::random::<8>())));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn put(&self, f: &str, text: &str) -> &Self {
            let p = self.0.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
            self
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn copy_keeps_the_hash_and_changes_break_it() {
        let t = Tmp::new();
        t.put("home/.agents/skills/a/SKILL.md", "說明").put("home/.agents/skills/a/scripts/run.sh", "echo");
        let (home, dept) = (t.0.join("home"), t.0.join("dept"));
        let src = find("a", &home, &dept).unwrap();
        let h = copy(&src, &t.0.join("out")).unwrap();
        assert_eq!(h, hash(&src).unwrap());
        t.put("out/scripts/run.sh", "rm");
        assert_ne!(h, hash(&t.0.join("out")).unwrap());
    }

    #[test]
    fn same_name_with_different_content_is_refused() {
        let t = Tmp::new();
        t.put("home/.agents/skills/a/SKILL.md", "一").put("dept/a/SKILL.md", "一");
        let (home, dept) = (t.0.join("home"), t.0.join("dept"));
        find("a", &home, &dept).unwrap();
        t.put("dept/a/SKILL.md", "二");
        assert!(find("a", &home, &dept).unwrap_err().to_string().contains("改名"));
        assert_eq!(list(&home, &dept), ["a"]);
    }

    #[test]
    fn links_inside_a_skill_are_refused_but_the_folder_may_be_a_link() {
        let t = Tmp::new();
        t.put("mine/a/SKILL.md", "x").put("secret", "密");
        let home = t.0.join("home");
        fs::create_dir_all(home.join(".agents")).unwrap();
        std::os::unix::fs::symlink(t.0.join("mine"), home.join(".agents/skills")).unwrap();
        find("a", &home, &t.0.join("dept")).unwrap();
        std::os::unix::fs::symlink(t.0.join("secret"), t.0.join("mine/a/leak")).unwrap();
        assert!(find("a", &home, &t.0.join("dept")).is_err());
        assert!(find("../a", &home, &t.0.join("dept")).is_err());
    }
}
