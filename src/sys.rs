//! 作業系統相關的小工具：帳號、時間、路徑、亂數。

use std::ffi::{CStr, CString};
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::lang::{tr, trf};

use anyhow::{bail, Context, Result};
use chrono::{Datelike, Local, TimeZone, Timelike};

pub fn uid() -> u32 {
    // SAFETY: getuid 沒有前置條件，也不會失敗。
    unsafe { libc::getuid() }
}

pub struct User {
    pub uid: u32,
    pub name: String,
    pub home: PathBuf,
}

/// 透過系統的帳號服務查詢，LDAP / SSSD 帳號也查得到。
fn lookup(call: impl Fn(*mut libc::passwd, *mut libc::c_char, usize, *mut *mut libc::passwd) -> i32) -> Option<User> {
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: passwd 全為 0 是合法的初始值。
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    if call(&raw mut pw, buf.as_mut_ptr(), buf.len(), &raw mut found) != 0 || found.is_null() {
        return None;
    }
    // SAFETY: 查詢成功時，欄位指向 buf 裡以 NUL 結尾的字串。
    let text = |p| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    Some(User { uid: pw.pw_uid, name: text(pw.pw_name), home: text(pw.pw_dir).into() })
}

pub fn user_by_uid(uid: u32) -> Option<User> {
    // SAFETY: 指標由 lookup 提供，長度正確。
    lookup(|pw, buf, len, found| unsafe { libc::getpwuid_r(uid, pw, buf, len, found) })
}

pub fn user_by_name(name: &str) -> Option<User> {
    let c = CString::new(name).ok()?;
    // SAFETY: 同上，c 在呼叫期間有效。
    lookup(|pw, buf, len, found| unsafe { libc::getpwnam_r(c.as_ptr(), pw, buf, len, found) })
}

pub fn me() -> Result<User> {
    user_by_uid(uid()).context(tr("查不到目前的 Linux 帳號"))
}

pub fn now() -> i64 {
    Local::now().timestamp()
}

pub fn hour() -> u8 {
    Local::now().hour() as u8
}

/// 本週一 00:00（當地時間）。
pub fn week_start(at: i64) -> i64 {
    let t = Local.timestamp_opt(at, 0).single().unwrap_or_else(Local::now);
    let day = t.date_naive() - chrono::Days::new(u64::from(t.weekday().num_days_from_monday()));
    let midnight = day.and_hms_opt(0, 0, 0).expect("午夜一定存在");
    Local.from_local_datetime(&midnight).earliest().map_or(at, |t| t.timestamp())
}

pub fn clock(at: i64) -> String {
    Local.timestamp_opt(at, 0).single().map_or_else(String::new, |t| t.format("%H:%M").to_string())
}

pub fn date(at: i64) -> String {
    Local.timestamp_opt(at, 0).single().map_or_else(String::new, |t| t.format("%-m/%-d").to_string())
}

/// 「3 分」「2 時 5 分」
pub fn span(secs: i64) -> String {
    let m = secs.max(0) / 60;
    match (m / 60, m % 60) {
        (0, 0) => tr("不到 1 分").into(),
        (0, m) => trf!("{} 分", m),
        (h, 0) => trf!("{} 時", h),
        (h, m) if h < 24 => trf!("{} 時 {} 分", h, m),
        (h, _) => trf!("{} 天", h / 24),
    }
}

/// 「剛剛」「3 分前」
pub fn ago(secs: i64) -> String {
    if secs < 60 {
        tr("剛剛").into()
    } else {
        trf!("{}前", span(secs))
    }
}

pub fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname").map_or_else(|_| "localhost".into(), |s| s.trim().into())
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    getrandom::fill(&mut b).expect("系統一定能提供亂數");
    b
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 建立只有自己能進入的資料夾。
pub fn private_dir(p: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(p)?;
    fs::set_permissions(p, fs::Permissions::from_mode(0o700))
}

/// 先寫到暫存檔再改名，中途斷電也不會留下半份檔案。
pub fn write_atomic(p: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&tmp, data)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&tmp, p)
}

/// 登入檔相對於家目錄的位置，以及內容。
pub fn login_file(credential: &str, home: &Path, program: &str) -> Result<(PathBuf, Vec<u8>)> {
    let file = expand(credential, home);
    let Ok(raw) = std::fs::read(&file) else {
        bail!(trf!("找不到登入檔 {}，請先登入 {}", file.display(), program))
    };
    let Ok(at) = file.strip_prefix(home) else { bail!(tr("登入檔必須在家目錄裡")) };
    Ok((at.to_path_buf(), raw))
}

/// 執行一個指令，不看輸出，超過時間就停掉。回傳有沒有成功。
pub fn run_for(c: &mut Command, most: Duration) -> bool {
    let quiet = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let Ok(mut child) = quiet.spawn() else { return false };
    let from = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return s.success(),
            Ok(None) if from.elapsed() < most => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// 展開開頭的 `~/`。
pub fn expand(p: &str, home: &Path) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if p == "~" => home.into(),
        None => p.into(),
    }
}

/// 家目錄裡的路徑寫成 `~/` 開頭，比較短也比較好認。
pub fn short(p: &Path, home: &Path) -> String {
    match p.strip_prefix(home).ok().and_then(Path::to_str) {
        Some("") => "~".into(),
        Some(rest) => format!("~/{rest}"),
        None => p.to_string_lossy().into(),
    }
}

/// 這個資料夾所在的 git repo 的最上層。
pub fn repo_top(p: &Path) -> Option<&Path> {
    p.ancestors().find(|d| d.join(".git").exists())
}

/// 這個資料夾在某個 git repo 裡面。
pub fn in_repo(p: &Path) -> bool {
    repo_top(p).is_some()
}

/// 使用者填的路徑所指的資料夾。
pub fn folder(p: &str, home: &Path) -> Result<PathBuf, String> {
    let at = expand(p.trim(), home).canonicalize().ok();
    at.filter(|d| d.is_dir()).ok_or_else(|| trf!("沒有這個資料夾：{}", p))
}

/// 使用者填的路徑所指的 git repo。
pub fn repo(p: &str, home: &Path) -> Result<PathBuf, String> {
    let at = folder(p, home)?;
    if at.join(".git").exists() {
        Ok(at)
    } else {
        Err(trf!("{} 不是 git repo 的最上層", p))
    }
}

/// 家目錄裡的 git repo，最多往下找三層。
pub fn repos(home: &Path) -> Vec<PathBuf> {
    let from = Instant::now();
    let (mut out, mut level) = (Vec::new(), vec![home.to_path_buf()]);
    'all: for _ in 0..3 {
        let mut next = Vec::new();
        for e in level.iter().filter_map(|d| fs::read_dir(d).ok()).flatten().flatten() {
            // 家目錄可能在網路磁碟上，找太久就用目前的結果
            if from.elapsed() > Duration::from_millis(200) || out.len() >= 200 {
                break 'all;
            }
            // 略過隱藏的資料夾，也不跟著捷徑走
            if e.file_name().as_encoded_bytes().starts_with(b".") || !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let p = e.path();
            if p.join(".git").exists() { &mut out } else { &mut next }.push(p);
        }
        level = next;
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_repos_near_the_top_of_home() {
        let home = std::env::temp_dir().join(format!("colla-repos-{}", std::process::id()));
        for d in ["uart/.git", "work/spi/.git", "work/spi/sub/.git", "a/b/c/deep/.git", ".cache/x/.git", "plain"] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        std::os::unix::fs::symlink(home.join("uart"), home.join("link")).unwrap();
        assert_eq!(repos(&home), [home.join("uart"), home.join("work/spi")]);
        let home = home.canonicalize().unwrap();
        assert_eq!(repo("~/uart", &home), Ok(home.join("uart")));
        assert!(repo("~/plain", &home).unwrap_err().contains("git repo"));
        assert!(repo("~/none", &home).unwrap_err().contains("沒有這個資料夾"));
        assert!(in_repo(&home.join("work/spi/src")) && !in_repo(&home.join("plain")));
        assert_eq!((short(&home, &home), short(&home.join("a/b"), &home)), ("~".into(), "~/a/b".into()));
        assert_eq!(short(Path::new("/srv/x"), &home), "/srv/x");
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn finds_current_user() {
        let a = me().unwrap();
        assert_eq!(user_by_name(&a.name).unwrap().uid, uid());
        assert!(user_by_name("no-such-user-here").is_none());
    }

    #[test]
    fn week_starts_on_monday() {
        let s = week_start(now());
        let t = Local.timestamp_opt(s, 0).unwrap();
        assert_eq!((t.weekday(), t.hour(), t.minute()), (chrono::Weekday::Mon, 0, 0));
        assert!(s <= now() && now() - s < 8 * 86400);
        assert_eq!(week_start(s), s);
    }

    #[test]
    fn spans_read_naturally() {
        assert_eq!(span(20), "不到 1 分");
        assert_eq!((ago(5), ago(200)), ("剛剛".into(), "3 分前".into()));
        assert_eq!(span(185), "3 分");
        assert_eq!(span(7200), "2 時");
        assert_eq!(span(7500), "2 時 5 分");
        assert_eq!(span(200_000), "2 天");
    }
}
