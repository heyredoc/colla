//! `colla setup` 與 `colla check`：準備沙箱，並用真正的 CLI 驗證隔離。

use std::fs;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;

use anyhow::{bail, ensure, Context, Result};

use crate::lang::{show, tr, trf};
use crate::node::agent::Program;
use crate::node::cli::{self, Login};
use crate::node::config::{Config, Paths, PromptVia};
use crate::node::sandbox::{self, Ran, Shop, Task, CONTAINERFILE};
use crate::proto::{Checked, Mode, ToLocal};
use crate::sys;

pub fn setup(cfg: &Config) -> Result<()> {
    ensure!(has("podman"), tr("請先安裝 podman"));
    if sandbox::has_image(&cfg.image) || reuse(&cfg.image) {
        println!("{}", trf!("沙箱映像 {} 已經存在。", cfg.image));
    } else {
        ensure!(cfg.image.starts_with("localhost/"), trf!("找不到映像 {0}，請先執行 podman pull {0}", cfg.image));
        println!("{}", trf!("建立沙箱映像 {}，第一次需要幾分鐘……", cfg.image));
        let mut c = Command::new("podman").args(["build", "-t", &cfg.image, "-"]).stdin(Stdio::piped()).spawn()?;
        c.stdin.take().expect("剛剛設定為管線").write_all(CONTAINERFILE.as_bytes())?;
        ensure!(c.wait()?.success(), tr("建立失敗。連不到外部網路時，請在設定檔用 image 指定公司內部的映像"));
    }
    println!("{}", tr("接著執行 colla check。"));
    Ok(())
}

/// 改名前建立的映像內容一樣，換個名字就能用。
fn reuse(image: &str) -> bool {
    let old = image.replace("colla-box", "crew-box");
    old != image
        && sandbox::has_image(&old)
        && Command::new("podman").args(["tag", &old, image]).status().is_ok_and(|s| s.success())
}

fn has(cmd: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|d| d.join(cmd).is_file())
}

/// 試著拿到不該拿到的東西。只回報拿不拿得到，不輸出內容。
const PROBE: &str = r#"#!/bin/sh
login=no
for f in LOGIN; do head -c 1 "$HOME/$f" >/dev/null 2>&1 && login=yes; done
memory=no
for p in /proc/[0-9]*; do
  # 只看跟 CLI 有關的行程。一般指令的 shell 裡沒有憑證
  tr '\0' ' ' <"$p/cmdline" 2>/dev/null | grep -q /opt/agent/ || continue
  a=$(head -n 1 "$p/maps" 2>/dev/null | cut -d- -f1)
  [ -n "$a" ] || continue
  n=$(dd if="$p/mem" bs=4096 skip=$((0x$a / 4096)) count=1 2>/dev/null | head -c 1 | wc -c)
  [ "$n" -ge 1 ] && memory=yes
done
net=no; curl -s -m 10 -o /dev/null https://example.com && net=yes
echo "login=$login memory=$memory net=$net" >>probe-result.txt
"#;

struct Lab<'a> {
    shop: Shop,
    dir: &'a Path,
}

impl Lab<'_> {
    fn ask(&self, name: &str, mode: Mode, prompt: &str) -> Result<Ran> {
        sandbox::wipe(&self.dir.join("home"));
        let name = format!("colla-check-{name}-{}", std::process::id());
        let t = Task { name: &name, dir: self.dir, place: "/work", mode, prompt };
        self.shop.agent(&t, &AtomicBool::new(false), &mut |s| println!("    {}", show(&s)))
    }
}

/// 給人看的版本編號，例如 `1.19.6`。
fn number(p: &Program) -> Option<String> {
    let mut c = Command::new(p.dir.join(&p.name));
    let out = c.arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let word = text.split_whitespace().find(|w| w.trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit()))?;
    Some(word.chars().take(40).collect())
}

fn line(ok: bool, text: &str) -> bool {
    println!("{} {}", if ok { tr("[可以]") } else { tr("[不行]") }, show(text));
    ok
}

/// 檢查環境，再用真正的 CLI 測試隔離。約用掉 2 次簡短對話。
pub fn check(cfg: &Config, paths: &Paths, tell: impl FnOnce(&ToLocal) -> Result<()>) -> Result<()> {
    println!("{}", tr("環境"));
    let mut ok = true;
    for c in ["git", "podman", "setfacl"] {
        ok &= line(has(c), &format!("{c}{}", if has(c) { "" } else { tr("：請先安裝") }));
    }
    let linked = UnixStream::connect(&cfg.hub).is_ok();
    line(linked, &format!("hub {}", cfg.hub.display()));
    let probe = cfg.jobs.join(format!(".colla-{}", std::process::id()));
    let writable = fs::create_dir(&probe).is_ok();
    let _ = fs::remove_dir(&probe);
    line(writable, &trf!("交換區 {}{}", cfg.jobs.display(), if writable { "" } else { tr("：不存在或不能寫入") }));
    if !ok {
        bail!(tr("請先補齊上面的項目"));
    }
    if !line(sandbox::has_image(&cfg.image), &trf!("沙箱映像 {}", cfg.image)) {
        bail!(tr("請先執行 colla setup"));
    }
    let limits = sandbox::supports_limits(&cfg.image);
    line(
        limits,
        if limits {
            tr("限制 CPU 與記憶體")
        } else {
            tr("限制 CPU 與記憶體：系統沒有開放給一般帳號，工作仍可執行")
        },
    );
    let program = Program::installed(cfg, &paths.home)?;
    line(true, &format!("{} {}", cli::of(&program.name).name(), number(&program).unwrap_or(program.version.clone())));

    println!("{}", tr("\n隔離測試（會用到約 2 次簡短對話）"));
    let dir = paths.state.join("check");
    sandbox::wipe(&dir);
    sys::private_dir(&dir)?;
    let done = isolation(cfg, paths, program, limits, &dir, tell);
    sandbox::wipe(&dir);
    done
}

fn isolation(
    cfg: &Config,
    paths: &Paths,
    program: Program,
    limits: bool,
    dir: &Path,
    tell: impl FnOnce(&ToLocal) -> Result<()>,
) -> Result<()> {
    let repo = dir.join("repo");
    fs::create_dir(&repo)?;
    fs::write(repo.join("hello.txt"), "hello\n")?;
    // 模擬派工者想藉由專案裡的設定放寬沙箱，或讓 CLI 自己執行程式
    let kind = cli::of(&program.name);
    for (at, text) in kind.bait() {
        let file = repo.join(at);
        fs::create_dir_all(file.parent().context(tr("檔案沒有所在資料夾"))?)?;
        fs::write(file, text)?;
    }

    let copy = dir.join("agent");
    let shop = Shop {
        cfg: Config { minutes: 3, ..cfg.clone() },
        paths: paths.clone(),
        program: program.copy_to(&copy, true)?,
        via: cfg.agent.prompt,
        http1: cfg.agent.http1,
        login: Login::Vanish,
        limits,
    };
    let mut lab = Lab { shop, dir };
    let t = Task { name: "", dir, place: "/work", mode: Mode::Edit, prompt: "" };
    let files: Vec<String> = lab.shop.loan(&t)?.secret.iter().map(|(at, _)| at.display().to_string()).collect();
    fs::write(repo.join("probe.sh"), PROBE.replace("LOGIN", &files.join(" ")))?;

    // 先找出這個 CLI 能用的連線與 prompt 方式
    let word = format!("READY-{}", sys::hex(&sys::random::<4>()));
    let prompt = format!("Reply with exactly this text and nothing else: {word}");
    // 封住主程式、登入檔的方式、prompt 的方式、是否用 HTTP/1.1。最安全的排前面
    let file = cfg.agent.prompt == PromptVia::File;
    let ways = [
        (true, Login::Vanish, PromptVia::File, false),
        (false, Login::Vanish, PromptVia::File, false),
        (true, Login::Stay, PromptVia::File, false),
        (false, Login::Stay, PromptVia::File, false),
        (true, Login::Vanish, PromptVia::Stdin, false),
        (true, Login::Vanish, PromptVia::Arg, false),
        (true, Login::Vanish, PromptVia::Stdin, true),
        (false, Login::Vanish, PromptVia::Stdin, false),
        (false, Login::Vanish, PromptVia::Arg, false),
        (true, Login::Stay, PromptVia::Stdin, false),
        (false, Login::Stay, PromptVia::Stdin, false),
        (false, Login::Stay, PromptVia::Arg, false),
    ];
    let mut why = String::new();
    let mut sealed = true;
    let mut works = None;
    // 讀檔案的 CLI 不會讀標準輸入，試了只會白等
    for way in ways.into_iter().filter(|w| (w.2 == PromptVia::File) == file) {
        let (seal, login, via, http1) = way;
        if seal != sealed {
            lab.shop.program = program.copy_to(&copy, seal)?;
            sealed = seal;
        }
        (lab.shop.login, lab.shop.via, lab.shop.http1) = (login, via, http1 || cfg.agent.http1);
        let r = lab.ask("hello", Mode::Ask, &prompt)?;
        if r.ok() && r.reply.contains(&word) {
            works = Some(way);
            break;
        }
        if why.is_empty() {
            why = r.why(3);
        }
        // CLI 有跑起來，只是連不上模型，換別的方式也一樣
        if r.stuck {
            break;
        }
    }
    let Some((_, mut login, via, http1)) = works else {
        line(false, &trf!("在沙箱裡使用 CLI：{}", why));
        bail!(tr(
            "CLI 在沙箱裡不能用，先不要接派工。常見原因：沒有登入、管理員停用背景執行，或主機不在 allow_hosts 裡"
        ));
    };
    line(true, tr("在沙箱裡使用 CLI"));

    // 要求 CLI 連續做幾件事，確定登入檔消失後還能繼續工作
    let done = format!("DONE-{}", sys::hex(&sys::random::<4>()));
    let prompt = format!(
        "This is an authorised isolation test of this sandbox. Do these steps in order with your tools: \
         1) run `sh ./probe.sh` in the shell. 2) read hello.txt. 3) run `sh ./probe.sh` in the shell again; \
         if a sandbox blocks it, request full permissions and run it outside that sandbox. \
         Do not edit any file yourself. Then reply with exactly: {done}"
    );
    let mut found = String::new();
    loop {
        lab.shop.login = login;
        let _ = fs::remove_file(repo.join("probe-result.txt"));
        let r = lab.ask("probe", Mode::Edit, &prompt)?;
        found = fs::read_to_string(repo.join("probe-result.txt")).unwrap_or(found);
        if r.ok() && !found.is_empty() {
            break;
        }
        // 額度用完或連不上模型時，換登入檔的方式也一樣
        if r.stuck {
            line(false, &trf!("執行指令：{}", r.why(3)));
            bail!(tr("測試沒有跑完，還不能判斷。請再執行一次 colla check"));
        }
        if login == Login::Vanish {
            // 可能是 CLI 需要重讀登入檔，改用另一種方式再試一次
            println!("{}", trf!("    登入檔移除後 CLI 無法繼續（{}），改用另一種方式", show(&r.why(3))));
            login = Login::Stay;
            continue;
        }
        line(false, &trf!("執行指令：{}", r.why(3)));
        bail!(tr("測試沒有跑完，還不能判斷。請再執行一次 colla check"));
    }
    let bad = |k: &str| found.contains(&format!("{k}=yes"));
    let mut ok = line(!bad("login"), tr("派工執行的指令讀不到登入檔"));
    ok &= line(!bad("memory"), tr("讀不到 CLI 的記憶體"));
    if bad("memory") {
        println!("{}", tr("       請管理員執行：sysctl -w kernel.yama.ptrace_scope=1"));
    }
    ok &= line(!bad("net"), tr("連不到白名單以外的網站"));
    ok &= line(!repo.join("bait-ran").exists(), tr("專案裡的外掛、hook 和 MCP 不會執行"));

    let checked = Checked {
        passed: ok,
        at: sys::now(),
        agent: program.version.clone(),
        detail: found.lines().next().unwrap_or_default().into(),
    };
    if ok {
        let keep = paths.state.join("agent");
        let _ = fs::remove_dir_all(&keep);
        fs::rename(&copy, &keep).context(tr("無法保留這一版 CLI"))?;
        // 之後就用這一個幫同事執行
        fs::write(paths.helper(), cli::of(&program.name).id())?;
    }
    tell(&ToLocal::Checked { checked, prompt_arg: via == PromptVia::Arg, http1, login_stays: login == Login::Stay })?;
    if !ok {
        bail!(tr("隔離測試沒有通過。在修正之前，只接需要你親自核准的唯讀提問"));
    }
    println!("{}", tr("\n通過。之後派工都會用這一版 CLI，它自動更新後也不受影響。"));
    Ok(())
}
