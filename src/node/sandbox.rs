//! 用 rootless Podman 建立沙箱，並在裡面執行 agent。

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use super::agent::Program;
use super::cli::{self, Ask, Login, Reader};
use super::config::{Config, Paths, PromptVia};
use super::proxy::Proxy;
use crate::lang::{clip, list_later, tl, tlf};
use crate::proto::Mode;
use crate::sys;

/// 沙箱映像的內容。需要其他工具時，用設定檔的 `image` 換成部門自己的映像。
pub const CONTAINERFILE: &str = "\
FROM docker.io/library/debian:stable-slim
RUN apt-get update && apt-get install -y --no-install-recommends \\
    git ca-certificates curl make gcc libc6-dev python3 ripgrep patch file procps \\
    && rm -rf /var/lib/apt/lists/*
";

/// 沙箱裡的家目錄
const HOME: &str = "/home/colla";
/// 連不上模型時的原因，從什麼時候開始，以及是不是額度用完了
type Trouble = Option<(String, Instant, bool)>;

/// 執行派工所需的一切。複製一份交給工作執行緒使用。
#[derive(Clone)]
pub struct Shop {
    pub cfg: Config,
    pub paths: Paths,
    pub program: Program,
    pub via: PromptVia,
    pub http1: bool,
    pub login: Login,
    /// 系統是否支援限制 CPU 與記憶體
    pub limits: bool,
}

/// 一次執行的內容。
pub struct Task<'a> {
    /// 容器名稱，同時也是停止時的依據
    pub name: &'a str,
    /// 這件工作的私人資料夾，裡面有 repo/、home/、out/
    pub dir: &'a Path,
    /// repo 在沙箱裡的路徑
    pub place: &'a str,
    pub mode: Mode,
    pub prompt: &'a str,
}

#[derive(Debug, Default)]
pub struct Ran {
    pub code: Option<i32>,
    pub reply: String,
    /// CLI 印在 stderr 的最後幾行
    pub error: String,
    pub finished: bool,
    pub stopped: bool,
    pub timed_out: bool,
    /// 一直連不上模型，所以停掉了
    pub stuck: bool,
    /// 被白名單擋下的主機
    pub denied: Vec<String>,
    pub kinds: Vec<String>,
    /// 借出去的憑證，用來檢查結果有沒有把它帶出來
    pub secrets: Vec<String>,
}

impl Ran {
    pub fn ok(&self) -> bool {
        self.code == Some(0) && self.finished
    }

    /// 給人看的失敗原因。
    pub fn why(&self, minutes: u64) -> String {
        if self.stopped {
            return tl("已停止");
        }
        if self.timed_out {
            return tlf!("超過 {} 分鐘", minutes);
        }
        let mut s = match self
            .error
            .lines()
            .rev()
            .find(|l| l.contains("level=ERROR") || l.contains("level=error") || l.contains("Error:"))
            .or_else(|| self.error.lines().rev().find(|l| !l.trim().is_empty()))
        {
            Some(l) => clip(l.trim(), 200),
            None if !self.reply.is_empty() => clip(&self.reply, 200),
            None => tlf!("CLI 結束代碼 {}", self.code.unwrap_or(-1)),
        };
        if !self.denied.is_empty() {
            s += &tlf!("（沙箱擋下的主機：{}）", list_later(&self.denied));
        }
        s
    }
}

impl Shop {
    fn podman(&self, name: &str, dir: &Path, place: &str, rw: bool) -> Command {
        let mut c = Command::new("podman");
        c.args(["run", "--rm", "-i", "--pull=never", "--log-driver=none", "--label=colla=job"]);
        c.arg(format!("--name={name}"));
        // keep-id 讓沙箱內產生的檔案仍屬於自己
        c.args(["--userns=keep-id", "--cap-drop=all", "--security-opt=no-new-privileges"]);
        c.args(["--security-opt=label=disable", "--network=none", "--read-only", "--tmpfs=/tmp:rw,size=4g,mode=1777"]);
        if self.limits {
            c.args([format!("--memory={}", self.cfg.memory), format!("--cpus={}", self.cfg.cpus)]);
            c.arg("--pids-limit=2048");
        }
        mount(&mut c, &dir.join("home"), HOME, true);
        mount(&mut c, &dir.join("repo"), place, rw);
        for t in self.cfg.tools.iter().filter(|t| t.is_dir()) {
            mount(&mut c, t, &t.to_string_lossy(), false);
        }
        c.args(["-w", place, "-e", "HOME=/home/colla", "-e", "LANG=C.UTF-8", "-e", "TERM=dumb"]);
        c
    }

    /// 在沒有網路、沒有憑證的沙箱裡執行一段 shell。
    pub fn shell(&self, t: &Task, rw: bool, script: &str, args: &[&str]) -> Result<std::process::Output> {
        let mut c = self.podman(&format!("{}-sh", t.name), t.dir, t.place, rw);
        let out = t.dir.join("out");
        fs::create_dir_all(&out)?;
        mount(&mut c, &out, "/out", true);
        c.arg(&self.cfg.image).args(["sh", "-ec", script, "colla"]).args(args);
        c.stdin(Stdio::null()).output().context(tl("無法執行 podman"))
    }

    /// 執行 agent，直到結束、逾時或被停止。`say` 會收到每一步的進度。
    pub fn agent(&self, t: &Task, stop: &AtomicBool, say: &mut dyn FnMut(String)) -> Result<Ran> {
        let home = t.dir.join("home");
        let edit = t.mode == Mode::Edit;
        let kind = cli::of(&self.program.name);
        let loan = self.loan(t)?;
        self.furnish(&home)?;
        let put = |at: &Path, text: &[u8]| -> Result<PathBuf> {
            let file = home.join(at);
            fs::create_dir_all(file.parent().context(tl("檔案沒有所在資料夾"))?)?;
            let mut f = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&file)?;
            f.write_all(text)?;
            Ok(file)
        };
        for (at, text) in &loan.plain {
            put(at, text)?;
        }
        // 只放進這件工作的私人資料夾，用完就刪
        let login = loan.secret.iter().map(|(at, text)| put(at, text)).collect::<Result<Vec<_>>>()?;

        // socket 路徑有長度限制，所以放在另外的短路徑
        let net = short_dir()?;
        let upstream = self.cfg.upstream_proxy.clone().or_else(|| {
            ["HTTPS_PROXY", "https_proxy"].iter().find_map(|k| std::env::var(k).ok()).filter(|v| !v.is_empty())
        });
        let hosts: Vec<String> = self.cfg.allow_hosts.iter().chain(&loan.hosts).cloned().collect();
        let proxy = Proxy::start(&net.0.join("proxy.sock"), &hosts, upstream)?;

        let mut c = self.podman(t.name, t.dir, t.place, edit);
        mount(&mut c, &self.program.dir, "/opt/agent", false);
        mount(&mut c, &launcher(&self.paths)?, "/opt/colla", false);
        mount(&mut c, &net.0, "/run/colla", false);
        for (host, inner) in [("skills", format!("{HOME}/.agents/skills")), ("notes", "/notes".into())] {
            if t.dir.join(host).is_dir() {
                mount(&mut c, &t.dir.join(host), &inner, false);
            }
        }
        for (file, target) in masks(t)? {
            mount(&mut c, &file, &target, false);
        }
        for (k, v) in &loan.env {
            c.args(["-e", &format!("{k}={v}")]);
        }
        let a = &self.cfg.agent;
        c.arg(&self.cfg.image).args(["/opt/colla", "box", "--"]).arg(format!("/opt/agent/{}", self.program.name));
        c.args(if edit { &a.edit_args } else { &a.ask_args });
        if self.login == Login::Stay {
            c.args(&a.strict_args);
        }
        match self.via {
            PromptVia::Stdin => {}
            PromptVia::Arg => drop(c.arg(t.prompt)),
            PromptVia::File => {
                fs::write(net.0.join("prompt.md"), t.prompt)?;
                c.args([a.prompt_flag.as_str(), "/run/colla/prompt.md"]);
            }
        }
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context(tl("無法執行 podman"))?;
        // 從標準輸入交付 prompt，其他帳號就無法從行程列表看到內容
        let mut stdin = child.stdin.take().expect("剛剛設定為管線");
        let text = if self.via == PromptVia::Stdin { t.prompt.to_string() } else { String::new() };
        std::thread::spawn(move || {
            let _ = stdin.write_all(text.as_bytes());
        });
        let ran = self.watch(t, kind, &mut child, &login, stop, say);
        forget(&login);
        let mut ran = ran?;
        ran.denied = proxy.denied();
        ran.denied.retain(|h| !loan.unneeded.contains(&h.as_str()));
        ran.secrets = cli::secrets(&loan.secret);
        Ok(ran)
    }

    /// 這件工作要借給 CLI 的登入與設定。
    pub fn loan(&self, t: &Task) -> Result<cli::Loan> {
        cli::of(&self.program.name).lend(&Ask {
            cfg: &self.cfg,
            home: &self.paths.home,
            program: &self.program,
            login: self.login,
            http1: self.http1,
            edit: t.mode == Mode::Edit,
            repo: &t.dir.join("repo"),
        })
    }

    fn watch(
        &self,
        t: &Task,
        kind: &'static dyn cli::Cli,
        child: &mut Child,
        login: &[PathBuf],
        stop: &AtomicBool,
        say: &mut dyn FnMut(String),
    ) -> Result<Ran> {
        let (tx, rx) = channel();
        let out = child.stdout.take().expect("剛剛設定為管線");
        std::thread::spawn(move || {
            let mut r = BufReader::new(out);
            let mut line = Vec::new();
            // 單行上限 8 MB，超過的部分丟掉
            while r.by_ref().take(8 << 20).read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                if tx.send(String::from_utf8_lossy(&line).into_owned()).is_err() {
                    break;
                }
                line.clear();
            }
        });
        // 連不上模型時，有些 CLI 會一直重試，不會自己結束
        let trouble = Arc::new(Mutex::new(Trouble::None));
        let seen = trouble.clone();
        let err = child.stderr.take().expect("剛剛設定為管線");
        let err = std::thread::spawn(move || {
            let mut keep = VecDeque::new();
            for l in BufReader::new(err).split(b'\n').map_while(Result::ok) {
                let l = String::from_utf8_lossy(&l).into_owned();
                if let Some((why, spent)) = kind.trouble(&l) {
                    let mut t = seen.lock().expect("不會在持有鎖時中斷");
                    let since = t.as_ref().map_or_else(Instant::now, |t| t.1);
                    *t = Some((why, since, spent));
                }
                // Podman 在舊版 cgroup 上的提醒，與工作無關
                if !l.contains("cgroups V1") && !l.contains("is not a shared mount") {
                    keep.push_back(l);
                }
                if keep.len() > 20 {
                    keep.pop_front();
                }
            }
            Vec::from(keep).join("\n")
        });

        let mut reader = Reader::new(kind, t.place);
        let mut ran = Ran::default();
        let end = Instant::now() + Duration::from_secs(self.cfg.minutes * 60);
        // 一時連不上的話等一下就好，最多等兩分鐘。隔離測試只有 3 分鐘，等 9 秒就夠
        let patience = Duration::from_secs((self.cfg.minutes * 3).min(120));
        let mut started = false;
        loop {
            let got = rx.recv_timeout(Duration::from_millis(200));
            started |= got.is_ok();
            // CLI 更新登入時可能又寫回來，所以每一輪都刪
            if started && self.login == Login::Vanish {
                forget(login);
            }
            match got {
                Ok(l) => {
                    *trouble.lock().expect("不會在持有鎖時中斷") = None;
                    if let Some(p) = reader.line(l.trim_end()) {
                        say(p);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            ran.stopped = stop.load(Ordering::Relaxed);
            ran.timed_out = Instant::now() > end;
            let now = trouble.lock().expect("不會在持有鎖時中斷").clone();
            ran.stuck = now.is_some_and(|(_, since, spent)| spent || since.elapsed() > patience);
            if ran.stopped || ran.timed_out || ran.stuck {
                kill(t.name);
                break;
            }
        }
        ran.code = child.wait()?.code();
        ran.error = err.join().unwrap_or_default();
        if let Some((why, _, spent)) = &*trouble.lock().expect("不會在持有鎖時中斷") {
            ran.error = if *spent { tlf!("額度用完了：{}", why) } else { tlf!("連不上模型：{}", why) };
        }
        ran.reply = reader.reply().into();
        ran.finished = reader.finished() && !reader.failed;
        ran.kinds = reader.kinds;
        Ok(ran)
    }

    /// 建立全新的家目錄，裡面沒有執行者的任何檔案。
    fn furnish(&self, home: &Path) -> Result<()> {
        fs::create_dir_all(home.join(".agents"))?;
        let git = "[user]\n\tname = colla\n\temail = colla@localhost\n[safe]\n\tdirectory = *\n";
        fs::write(home.join(".gitconfig"), git)?;
        Ok(())
    }
}

/// 找出 repo 內需要蓋掉的設定檔。路徑上有捷徑就拒絕，避免蓋到別的地方。
fn masks(t: &Task) -> Result<Vec<(PathBuf, String)>> {
    let repo = t.dir.join("repo");
    let made = t.dir.join("masks");
    fs::create_dir_all(&made)?;
    let files = cli::masks().into_iter().map(|(at, text)| (at, Some(text)));
    let mut out = Vec::new();
    for (i, (target, text)) in files.chain(cli::empty().into_iter().map(|d| (d, None))).enumerate() {
        let mut at = repo.clone();
        let mut exists = true;
        for part in Path::new(target).components() {
            at.push(part);
            match fs::symlink_metadata(&at) {
                Ok(m) if m.file_type().is_symlink() => bail!(tlf!("專案裡的 {} 是捷徑，基於安全不執行", target)),
                Ok(_) => {}
                Err(_) => {
                    exists = false;
                    break;
                }
            }
        }
        if exists {
            let mine = made.join(i.to_string());
            match text {
                Some(text) => fs::write(&mine, text)?,
                None => fs::create_dir_all(&mine)?,
            }
            out.push((mine, format!("{}/{target}", t.place)));
        }
    }
    Ok(out)
}

fn forget(files: &[PathBuf]) {
    for f in files {
        let _ = fs::remove_file(f);
    }
}

/// 沙箱裡用來啟動 agent 的那一份 colla，同樣設成不能讀取。
///
/// 從 `/proc/self/exe` 複製，所以更新檔案後，執行中的 node 仍使用同一版。
fn launcher(paths: &Paths) -> Result<PathBuf> {
    static MADE: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
    let mut made = MADE.lock().expect("不會在持有鎖時中斷");
    let file = paths.state.join("launcher");
    if !*made {
        let tmp = paths.state.join(format!("launcher.{}", std::process::id()));
        let _ = fs::remove_file(&tmp);
        fs::copy("/proc/self/exe", &tmp).context(tl("無法準備沙箱的啟動程式"))?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o111))?;
        fs::rename(&tmp, &file)?;
        *made = true;
    }
    Ok(file)
}

fn mount(c: &mut Command, host: &Path, inside: &str, rw: bool) {
    c.arg(format!("--volume={}:{inside}:{}", host.display(), if rw { "rw" } else { "ro" }));
}

/// 刪掉執行過的資料夾。容器裡用別的身分建立的檔案，一般方式刪不掉。
pub fn wipe(dir: &Path) {
    if fs::remove_dir_all(dir).is_err() && dir.exists() {
        let mut c = Command::new("podman");
        c.args(["unshare", "rm", "-rf", "--"]).arg(dir);
        let _ = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

pub fn kill(name: &str) {
    let _ = Command::new("podman").args(["kill", name]).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// 清掉上次沒有正常結束的容器。
pub fn sweep() {
    let list = Command::new("podman").args(["ps", "-aq", "--filter=label=colla=job"]).stderr(Stdio::null()).output();
    let Ok(list) = list else { return };
    for id in String::from_utf8_lossy(&list.stdout).split_whitespace() {
        let _ = Command::new("podman").args(["rm", "-f", id]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

pub fn has_image(image: &str) -> bool {
    Command::new("podman").args(["image", "exists", image]).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// 有些系統的 rootless Podman 不能限制 CPU 或記憶體，先試一次。
pub fn supports_limits(image: &str) -> bool {
    Command::new("podman")
        .args(["run", "--rm", "--pull=never", "--network=none", "--log-driver=none"])
        .args(["--memory=64m", "--cpus=1", "--pids-limit=64", image, "true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// 離開時自動刪除的短路徑資料夾，只有自己能進入。
struct Short(PathBuf);

fn short_dir() -> Result<Short> {
    let p = std::env::temp_dir().join(format!("colla-{}", sys::hex(&sys::random::<6>())));
    sys::private_dir(&p)?;
    Ok(Short(p))
}

impl Drop for Short {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 容器內可以使用的 repo 路徑。盡量和派工者原本的路徑相同，讓寫死路徑的工具能用；
/// 會蓋到系統目錄的就改用 `/work`。
pub fn safe_place(p: &str) -> String {
    const TAKEN: [&str; 15] = [
        "bin", "boot", "dev", "etc", "lib", "lib64", "notes", "opt", "out", "proc", "run", "sbin", "sys", "tmp", "usr",
    ];
    let path = Path::new(p);
    let mut parts = path.components();
    let root = parts.next() == Some(std::path::Component::RootDir);
    let names: Option<Vec<&str>> = parts
        .map(|c| match c {
            std::path::Component::Normal(n) => n.to_str(),
            _ => None,
        })
        .collect();
    match names {
        Some(n)
            if root
                && n.len() >= 2
                && !TAKEN.contains(&n[0])
                && !p.starts_with(HOME)
                && !p.contains([':', ',', '\n', '\0']) =>
        {
            format!("/{}", n.join("/"))
        }
        _ => "/work".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::show;

    #[test]
    fn repo_path_cannot_cover_the_system() {
        for ok in ["/home/amy/uart", "/data/fw/uart"] {
            assert_eq!(safe_place(ok), ok);
        }
        let bad = [
            "/",
            "/etc/x",
            "/usr/local/x",
            "/home",
            "/home/colla",
            "/home/colla/.config",
            "relative/x",
            "/home/amy/../../etc",
            "/home/a:b/x",
            "",
            "/opt/agent",
        ];
        for bad in bad {
            assert_eq!(safe_place(bad), "/work", "{bad}");
        }
    }

    #[test]
    fn failures_explain_themselves() {
        let r = Ran {
            code: Some(1),
            error: "x\nError: usage limit\n".into(),
            denied: vec!["a.b".into()],
            ..Ran::default()
        };
        assert_eq!(show(&r.why(60)), "Error: usage limit（沙箱擋下的主機：a.b）");
        assert_eq!(show(&Ran { timed_out: true, ..Ran::default() }.why(60)), "超過 60 分鐘");
    }
}
