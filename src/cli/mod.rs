//! 指令列。除了 hub 相關的指令，其他都是跟自己的 node 溝通。

mod doctor;
mod mine;

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Read;
use std::net::SocketAddr;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use clap::{Arg, ArgAction, Args, CommandFactory, FromArgMatches, Parser, Subcommand};

use crate::hub::core::Rules;
use crate::hub::{self, WebOptions};
use crate::lang::{self, later, list, tr, trf, Lang};
use crate::node::config::{self, Paths};
use crate::node::moved;
use crate::proto::*;
use crate::wire::Client;
use crate::{boxinit, check, demo, node, sys, tui, usage};

/// 指令很多，照用途分開寫比一長串清單好找。
const HELP: &str = "\
colla：一個畫面管所有 agent，也能和同事互相幫忙。

  colla                              在目前的資料夾打開畫面
  colla demo                         先玩玩看，不用任何帳號

自己的 agent
  colla start claude \"修 timeout\"     開工。寫 claude,codex 就各做一份
  colla ls                           每個 agent 的狀態，--json 給程式用
  colla peek 3                       看最後幾行
  colla tell 3 \"順便補測試\"           對它說話
  colla answer 3 y                   回答它的問題
  colla wait 3                       等它停下來
  colla diff 3                       看改動，派工的結果用 '#18'
  colla merge 3                      合併回來，並收掉
  colla close 3                      收掉，改動留在 branch

和同事一起
  colla ask @amy \"問題\" -p 專案       問他的 agent，不會改檔
  colla do @pool \"工作\" -p 專案       請人改檔，@pool 是捐贈池
  colla jobs / show / next / give / cancel
  colla return 18 原因               退回已交回的改檔，同一件接著做
  colla approve / decline            別人請你幫忙的事
  colla say 大廳 \"午安\"
  colla donate 5 --from 19 --to 8    捐出用量
  colla share / unshare              可以帶出去的專案與 skill
  colla web                          網頁登入連結

設定
  colla doctor                       檢查環境，說明怎麼修
  colla hooks                        讓 Claude Code 準確回報狀態
  colla skill --install              教你的 agent 使用 colla
  colla completions bash             自動補完
  colla setup / check                準備替同事執行工作
  colla status / stop
  colla hub / admin / usage-sync     給管理員

語言與配色在畫面裡按 Ctrl+B 再按 t。指令也能用 COLLA_LANG=en 指定語言。
每個指令加 --help 有詳細說明。
";

#[derive(Parser)]
#[command(name = "colla", version, disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// 把工作交給自己電腦上的 agent
    Start(mine::Begin),
    /// 列出自己的 agent
    Ls {
        /// 給程式讀的格式
        #[arg(long)]
        json: bool,
    },
    /// 看 agent 最後幾行輸出
    Peek {
        /// agent 的編號，看 colla ls
        id: u32,
        /// 要看幾行，預設 40
        #[arg(short = 'n', long, default_value_t = 40)]
        lines: usize,
    },
    /// 對 agent 說話
    Tell {
        /// agent 的編號，看 colla ls
        id: u32,
        /// 要說的話。填 - 就從標準輸入讀取
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// 回答 agent 的問題
    Answer {
        /// agent 的編號，看 colla ls
        id: u32,
        /// y、n、選項的編號，或 enter、up、down、esc
        #[arg(value_parser = mine::reply)]
        how: mine::Reply,
    },
    /// 等 agent 停下來。在等人回答時代碼是 3，時間到是 124
    Wait {
        /// agent 的編號，可以寫好幾個
        #[arg(required = true)]
        ids: Vec<u32>,
        /// 最多等幾秒
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// 看改了什麼
    Diff {
        /// colla ls 裡的編號，或派工的 '#編號'
        #[arg(value_parser = mine::work)]
        of: Work,
        /// 只列出檔案
        #[arg(long)]
        stat: bool,
    },
    /// 把改動合併回來
    Merge {
        /// colla ls 裡的編號，或派工的 '#編號'
        #[arg(value_parser = mine::work)]
        of: Work,
        /// 合併之後不要收掉
        #[arg(long)]
        keep: bool,
    },
    /// 收掉 agent。還沒合併的改動會留在 branch
    Close {
        /// agent 的編號，看 colla ls
        id: u32,
        /// 連改動一起丟掉
        #[arg(long)]
        drop: bool,
    },
    /// 由 agent 的 hook 回報狀態
    Signal {
        /// working、waiting 或 done
        #[arg(hide_possible_values = true)]
        state: mine::Told,
    },
    /// 印出 Claude Code 的 hook 設定，讓狀態更準
    Hooks,
    /// 檢查環境，說明怎麼修
    Doctor,
    /// 印出 shell 的自動補完
    Completions {
        /// bash、zsh、fish、elvish 或 powershell
        #[arg(hide_possible_values = true)]
        shell: clap_complete::Shell,
    },
    /// 請同事的 agent 回答問題，不會改檔
    Ask(Send),
    /// 請同事的 agent 改檔
    Do(Send),
    /// 在頻道說話
    Say {
        /// 哪個頻道，例如大廳
        channel: String,
        /// 要說的話
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// 列出還沒完成與最近完成的工作
    Jobs,
    /// 看一件工作的進度與結果
    Show {
        /// 工作的編號，看 colla jobs
        job: i64,
    },
    /// 核准別人派來的工作
    Approve {
        /// 工作的編號，看 colla jobs
        job: i64,
    },
    /// 婉拒別人派來的工作
    Decline {
        /// 工作的編號，看 colla jobs
        job: i64,
        /// 對方會看到的原因
        reason: Vec<String>,
    },
    /// 取消工作
    Cancel {
        /// 工作的編號，看 colla jobs
        job: i64,
    },
    /// 派出待命中的工作，或確認理解確認後繼續改檔
    Next {
        /// 工作的編號，看 colla jobs
        job: i64,
    },
    /// 退回已交回的改檔工作，同一件接著做
    Return {
        /// 工作的編號
        job: i64,
        /// 看到什麼、應該是什麼
        reason: Vec<String>,
    },
    /// 改派給別人（@pool 是捐贈池）
    Give {
        /// 工作的編號，看 colla jobs
        job: i64,
        /// 改派給誰，例如 @ben
        to: String,
    },
    /// 捐出用量：每週幾件，或 off
    Donate {
        /// 每週幾件。不寫就顯示目前的設定
        count: Option<String>,
        /// 幾點開始（0–23），預設 19
        #[arg(long, default_value_t = 19)]
        from: u8,
        /// 幾點結束，預設 8。與開始相同代表全天
        #[arg(long, default_value_t = 8)]
        to: u8,
    },
    /// 登記可以分享的專案或 skill
    #[command(subcommand)]
    Share(Share),
    /// 取消登記
    #[command(subcommand)]
    Unshare(Unshare),
    /// 取得登入網頁的一次性連結
    Web,
    /// 建立沙箱映像
    Setup,
    /// 檢查環境，並測試憑證隔離。通過之後就用這個 CLI 幫同事執行
    Check {
        /// cursor-agent、grok 或 opencode。不寫就是目前用的那一個
        cli: Option<String>,
    },
    /// 目前的連線與設定
    Status,
    /// 停止自己的 node，並關閉所有 agent
    Stop,
    /// 用虛構的同事看看畫面，不需要安裝任何東西
    Demo {
        /// 同時開啟網頁，例如 127.0.0.1:8787
        #[arg(long)]
        web: Option<SocketAddr>,
        #[arg(long, hide = true)]
        headless: bool,
    },
    /// 印出說明，教你的 agent 使用 colla
    Skill {
        /// 直接放進 agent 讀取 skill 的資料夾
        #[arg(long)]
        install: bool,
    },
    /// 執行 node。平常會自動啟動
    Node,
    /// 執行部門共用的 hub
    Hub(HubArgs),
    /// 管理員設定
    #[command(subcommand)]
    Admin(Admin),
    /// 定時抓取 Cursor 用量交給 hub
    UsageSync {
        /// 存放 Admin API 金鑰的檔案
        #[arg(long)]
        key_file: PathBuf,
        /// API 的網址，預設 https://api.cursor.com
        #[arg(long, default_value = "https://api.cursor.com")]
        api: String,
        /// 只執行一次
        #[arg(long)]
        once: bool,
    },
    #[command(hide = true)]
    DemoAgent {
        kind: String,
        #[arg(long)]
        within: PathBuf,
    },
    #[command(hide = true)]
    Box {
        #[arg(last = true)]
        cmd: Vec<OsString>,
    },
}

#[derive(Args)]
struct Send {
    /// 派給誰，例如 @amy；@pool 是捐贈池
    to: String,
    /// 要做什麼。填 - 就從標準輸入讀取
    #[arg(required = true)]
    text: Vec<String>,
    /// 帶上哪個專案
    #[arg(short, long)]
    project: Option<String>,
    /// 附上自己的 skill，可以重複
    #[arg(short, long)]
    skill: Vec<String>,
    /// 借用對方公開的 skill，可以重複
    #[arg(short, long)]
    borrow: Vec<String>,
    /// 貼在哪個頻道。不寫就是大廳
    #[arg(short, long)]
    channel: Option<String>,
    /// 等某件工作結束後，再由你決定派出
    #[arg(long)]
    after: Option<i64>,
    /// 等到完成，並印出結果
    #[arg(short, long)]
    wait: bool,
}

#[derive(Subcommand)]
enum Share {
    /// 登記專案，例如 colla share project uart-fw ~/uart-fw
    Project {
        /// 專案的名稱，大家要用同一個
        name: String,
        /// 在哪個資料夾，預設是現在的位置
        #[arg(default_value = ".")]
        path: PathBuf,
        /// 別人指定你執行這個專案時，提供給 agent 的筆記，可以重複
        #[arg(long)]
        note: Vec<String>,
    },
    /// 公開一個個人 skill，讓同事派工給你時可以指定
    Skill {
        /// skill 的資料夾名稱
        name: String,
    },
}

#[derive(Subcommand)]
enum Unshare {
    /// 移除登記的專案，資料夾不會被刪除
    Project {
        /// 專案的名稱
        name: String,
    },
    /// 不再公開 skill
    Skill {
        /// skill 的資料夾名稱
        name: String,
    },
}

#[derive(Args)]
struct HubArgs {
    /// socket 的位置，預設 /run/colla/hub.sock
    #[arg(long, default_value = "/run/colla/hub.sock")]
    sock: PathBuf,
    /// 資料放在哪裡，預設 /var/lib/colla
    #[arg(long, default_value = "/var/lib/colla")]
    data: PathBuf,
    /// 部門名稱
    #[arg(long)]
    dept: Option<String>,
    /// 管理員帳號，用逗號分開
    #[arg(long, value_delimiter = ',')]
    admin: Vec<String>,
    /// 整台機器同時執行幾件，預設 4
    #[arg(long, default_value_t = 4)]
    slots: usize,
    /// 網頁的位址，例如 0.0.0.0:8443。不加就不開
    #[arg(long)]
    web: Option<SocketAddr>,
    /// 網頁對外的網址
    #[arg(long)]
    web_url: Option<String>,
    /// 網頁的憑證。不寫就自動產生自簽憑證
    #[arg(long, requires = "key")]
    cert: Option<PathBuf>,
    /// 憑證的私鑰
    #[arg(long, requires = "cert")]
    key: Option<PathBuf>,
    /// 開放不用登入的辦公室螢幕頁 /wall
    #[arg(long)]
    wall: bool,
    /// 可以寫入 Cursor 用量的帳號
    #[arg(long)]
    usage_user: Option<String>,
}

#[derive(Subcommand)]
enum Admin {
    /// 設定誰能使用某個 repo。不列成員就是移除
    Repo {
        /// 專案的名稱
        name: String,
        /// 哪些人可以用，例如 amy ben
        members: Vec<String>,
    },
    /// 設定成員的 Cursor 帳號，用來對應用量
    Email {
        /// 成員的 Linux 帳號
        member: String,
        /// 他在 Cursor 用的電子郵件
        email: String,
    },
    /// 移除已離開的成員
    Remove {
        /// 成員的 Linux 帳號
        member: String,
    },
}

/// 指令的說明也換成使用者的語言。
fn localized(cmd: clap::Command) -> clap::Command {
    let word = |s: Option<&clap::builder::StyledStr>| s.map(|s| lang::say(&s.to_string()));
    let (about, long) = (word(cmd.get_about()), word(cmd.get_long_about()));
    let more = Arg::new("help").short('h').long("help").action(ArgAction::Help).help(later!("顯示說明"));
    let mut order = 0;
    let mut cmd = cmd.disable_help_flag(true).arg(more).mut_args(|a| {
        // 照用法的順序列出來。預設值已經寫在說明裡
        order += 1;
        let shown = a.get_action().takes_values();
        let a = a.display_order(order).hide_default_value(shown);
        let (help, long) = (word(a.get_help()), word(a.get_long_help()));
        let a = if let Some(h) = help { a.help(h) } else { a };
        let a = if let Some(h) = long { a.long_help(h) } else { a };
        let heading = if a.is_positional() { tr("參數") } else { tr("選項") };
        a.help_heading(heading)
    });
    let usage = tr("用法：");
    cmd = cmd.help_template(format!("{{about-with-newline}}\n{usage}{{usage}}\n\n{{all-args}}"));
    cmd = cmd.subcommand_help_heading(tr("指令"));
    if let Some(a) = about {
        cmd = cmd.about(a);
    }
    if let Some(a) = long {
        cmd = cmd.long_about(a);
    }
    cmd.mut_subcommands(localized)
}

fn command() -> clap::Command {
    let help: Vec<String> = HELP.lines().map(lang::say).collect();
    localized(Cli::command()).override_help(help.join("\n") + "\n")
}

/// 指令說明裡要翻譯的每一句，給測試用。
#[cfg(test)]
pub fn texts() -> Vec<String> {
    fn walk(c: &clap::Command, out: &mut Vec<String>) {
        out.extend(c.get_about().into_iter().chain(c.get_long_about()).map(ToString::to_string));
        for a in c.get_arguments() {
            out.extend(a.get_help().into_iter().chain(a.get_long_help()).map(ToString::to_string));
        }
        c.get_subcommands().for_each(|c| walk(c, out));
    }
    let mut out: Vec<String> = HELP.lines().filter(|l| !l.is_empty()).map(Into::into).collect();
    walk(&Cli::command(), &mut out);
    out.push(later!("顯示說明").into());
    out
}

/// 頻道的名稱。一開始就有的那一個，每種語言都有自己的叫法。
fn channel(said: Option<String>) -> String {
    let lobby = |s: &String| Lang::ALL.iter().any(|l| s.eq_ignore_ascii_case(&lang::speak(*l, LOBBY, &[])));
    said.filter(|s| !lobby(s)).unwrap_or_else(|| LOBBY.into())
}

pub fn run() -> Result<()> {
    let paths = Paths::new()?;
    // 先搬過來，才知道他選過哪一種語言
    let moved = moved::settle(&paths);
    config::choose_lang(&paths);
    if moved {
        if moved::drop_skill(&paths) {
            teach(&paths, skill())?;
        }
        eprintln!("{}", tr("crew 改名為 colla 了，設定和紀錄都搬過來了"));
        if moved::old_hooks(&paths) {
            eprintln!("{}", tr("把 ~/.claude/settings.json 裡的 crew signal 改成 colla signal"));
        }
    }
    let cli = Cli::from_arg_matches(&command().get_matches())?;
    if !matches!(cli.cmd, None | Some(Cmd::Node | Cmd::Hub(_) | Cmd::Demo { .. } | Cmd::Box { .. })) {
        // 輸出接到 head 之類的指令時，對方先結束就安靜地結束
        // SAFETY: 還沒有其他執行緒，SIG_DFL 是合法的處理方式。
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
    match cli.cmd {
        None => {
            if mine::inside() {
                bail!(tr("已經在 colla 裡面了。按 Ctrl+B 再按空白鍵可以找指令"));
            }
            drop(connect(&paths)?);
            tui::run(&paths, &std::env::current_dir().unwrap_or_else(|_| paths.home.clone()))
        }
        Some(Cmd::Box { cmd }) => std::process::exit(boxinit::run(&cmd)),
        Some(Cmd::Node) => node::run(config::load(&paths)?, paths, None),
        Some(Cmd::Hub(a)) => serve_hub(a),
        Some(Cmd::Demo { web, headless }) => demo::run(web, headless),
        Some(Cmd::DemoAgent { kind, within }) => demo::agent::run(&kind, &within),
        Some(Cmd::Setup) => check::setup(&config::load(&paths)?),
        Some(Cmd::Check { cli }) => {
            let cfg = match &cli {
                Some(c) => {
                    let known = node::cli::ALL.map(|k| k.id());
                    ensure!(known.contains(&c.as_str()), trf!("可以選的是 {}", list(&known)));
                    config::load_for(&paths, Some(c))?
                }
                None => config::load(&paths)?,
            };
            check::check(&cfg, &paths, |m| {
                connect(&paths)?.send(m)?;
                std::thread::sleep(Duration::from_millis(300));
                Ok(())
            })
        }
        Some(Cmd::UsageSync { key_file, api, once }) => usage::run(&config::load(&paths)?.hub, &key_file, &api, once),
        Some(Cmd::Skill { install }) => {
            if install {
                moved::drop_skill(&paths);
                for at in teach(&paths, skill())? {
                    println!("{}", trf!("已放進 {}", at.display()));
                }
                println!("{}", tr("重新打開 agent 之後就會用了"));
                return Ok(());
            }
            print!("{}", skill());
            Ok(())
        }
        Some(Cmd::Stop) => {
            // 改名前的 crew 也用同一個指令結束
            let all = [UnixStream::connect(paths.sock()).ok(), moved::old_node(&paths)];
            let any = all.iter().any(Option::is_some);
            for s in all.into_iter().flatten() {
                Client::new(s)?.send(&ToLocal::Quit)?;
            }
            moved::wait(&paths);
            println!("{}", if any { tr("已停止") } else { tr("沒有在執行") });
            Ok(())
        }
        Some(Cmd::Start(b)) => mine::begin(&paths, b),
        Some(Cmd::Ls { json }) => mine::ls(&paths, json),
        Some(Cmd::Peek { id, lines }) => mine::peek(&paths, id, lines),
        Some(Cmd::Tell { id, text }) => mine::tell(&paths, id, &text),
        Some(Cmd::Answer { id, how }) => mine::answer(&paths, id, how),
        Some(Cmd::Wait { ids, timeout }) => mine::wait(&paths, &ids, timeout),
        Some(Cmd::Diff { of, stat }) => mine::diff(&paths, of, stat),
        Some(Cmd::Merge { of, keep }) => mine::merge(&paths, of, keep),
        Some(Cmd::Close { id, drop }) => mine::close(&paths, id, drop),
        Some(Cmd::Signal { state }) => {
            mine::signal(&paths, state);
            Ok(())
        }
        Some(Cmd::Hooks) => {
            print!("{}", include_str!("../../assets/hooks.json"));
            eprintln!(
                "{}",
                tr("\n把上面的內容合併到 ~/.claude/settings.json。只有在 colla 裡執行的 Claude Code 才會回報。")
            );
            Ok(())
        }
        Some(Cmd::Doctor) => doctor::run(&paths),
        Some(Cmd::Completions { shell }) => {
            clap_complete::generate(shell, &mut command(), "colla", &mut std::io::stdout());
            Ok(())
        }
        Some(Cmd::Ask(s)) => send(&paths, s, Mode::Ask),
        Some(Cmd::Do(s)) => send(&paths, s, Mode::Edit),
        Some(Cmd::Return { job, reason }) => simple(
            &paths,
            Cmd::Return { job, reason },
        ),
        Some(Cmd::Jobs) => jobs(&paths),
        Some(Cmd::Show { job }) => show(&paths, job),
        Some(Cmd::Status) => status(&paths),
        Some(other) => simple(&paths, other),
    }
}

/// 教 agent 使用 colla 的說明。
fn skill() -> &'static str {
    match lang::now() {
        Lang::Zh => include_str!("../../assets/SKILL.md"),
        Lang::En => include_str!("../../assets/SKILL.en.md"),
    }
}

/// 把使用 colla 的說明放進 agent 會讀的地方。回傳放在哪裡。
fn teach(paths: &Paths, text: &str) -> Result<Vec<PathBuf>> {
    // Codex、Grok Build、OpenCode 都讀 .agents，Claude Code 只讀自己的
    let claude = paths.home.join(".claude");
    let homes = [paths.home.join(".agents")].into_iter().chain(claude.is_dir().then_some(claude));
    let files: Vec<PathBuf> = homes.map(|h| h.join("skills/colla/SKILL.md")).collect();
    for at in &files {
        std::fs::create_dir_all(at.parent().expect("上面剛加了資料夾"))?;
        sys::write_atomic(at, text.as_bytes())?;
    }
    Ok(files)
}

/// 連上自己的 node，沒有在執行就先啟動。
fn connect(paths: &Paths) -> Result<Client> {
    if let Ok(s) = UnixStream::connect(paths.sock()) {
        return Ok(Client::new(s)?);
    }
    if moved::blocked(paths) {
        bail!(tr("改名前的 crew 還在背景執行，裡面的 agent 也還在。\n先執行 colla stop 結束它，再打開 colla，設定和紀錄就會搬過來"));
    }
    config::load(paths)?;
    sys::private_dir(&paths.state)?;
    let log = OpenOptions::new().create(true).append(true).open(paths.log())?;
    let mut c = Command::new(std::env::current_exe()?);
    c.arg("node").stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log).current_dir("/");
    // 脫離目前的終端機，登出後仍繼續執行
    // SAFETY: setsid 可以在 fork 之後安全呼叫。
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    c.spawn().context(tr("無法啟動 node"))?;
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if let Ok(s) = UnixStream::connect(paths.sock()) {
            return Ok(Client::new(s)?);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!(trf!("node 沒有啟動，請看 {}", paths.log().display()))
}

/// 取得目前狀態。剛啟動時等一下，讓 node 有機會連上 hub。
fn state(c: &mut Client) -> Result<Local> {
    c.send(&ToLocal::Watch { proto: LOCAL })?;
    let from = Instant::now();
    let mut last: Option<Local> = None;
    loop {
        // 沒有加入過團隊的人，不必等 hub 那麼久
        let most = if last.as_ref().is_some_and(|l| !l.team) { 1200 } else { 3500 };
        let left = Duration::from_millis(most).saturating_sub(from.elapsed());
        if left.is_zero() {
            break;
        }
        match c.recv::<ToUi>(left) {
            Ok(Some(ToUi::State(l))) => {
                let ready = l.linked && !l.hub.members.is_empty();
                last = Some(*l);
                if ready {
                    break;
                }
            }
            Ok(Some(ToUi::Notice { text })) if last.is_none() => bail!(text),
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    last.context(tr("node 沒有回應"))
}

fn whom(s: &str) -> Option<String> {
    let s = s.trim_start_matches('@');
    (s != "pool").then(|| s.to_string())
}

fn send(paths: &Paths, s: Send, mode: Mode) -> Result<()> {
    let mut prompt = s.text.join(" ");
    if prompt == "-" {
        prompt.clear();
        std::io::stdin().read_to_string(&mut prompt)?;
    }
    let mut c = connect(paths)?;
    if !state(&mut c)?.linked {
        bail!(tr("連不上 hub"));
    }
    let draft = Draft {
        ticket: 1,
        channel: channel(s.channel),
        to: whom(&s.to),
        project: s.project,
        mode,
        prompt,
        skills: s.skill,
        borrow: s.borrow,
        after: s.after,
        session: None,
    };
    c.send(&ToLocal::Dispatch(draft))?;
    let mut mine = None;
    // 打包大型 repo 需要一點時間
    while let Some(m) = c.recv::<ToUi>(Duration::from_secs(300))? {
        match m {
            ToUi::Notice { text } => eprintln!("{text}"),
            ToUi::Ticket { ticket: 1, job: Some(id), .. } => {
                eprintln!("{}", trf!("#{} 已派出", id));
                mine = Some(id);
                if !s.wait {
                    return Ok(());
                }
                break;
            }
            ToUi::Ticket { ticket: 1, error, .. } => bail!("{error}"),
            _ => {}
        }
    }
    let Some(id) = mine else { bail!(tr("node 中斷了")) };
    wait_for(&mut c, id)
}

/// 等一件工作完成，印出結果。失敗時以非零代碼結束，方便腳本或 agent 使用。
fn wait_for(c: &mut Client, id: i64) -> Result<()> {
    let (mut asked, mut failed) = (false, false);
    while let Some(m) = c.recv::<ToUi>(Duration::from_secs(3600 * 24))? {
        match m {
            ToUi::State(l) => {
                let Some(j) = l.hub.jobs.iter().find(|j| j.id == id) else { continue };
                if j.stage == Stage::Done && j.label == Label::Cancelled {
                    bail!(trf!("#{} 已取消", id));
                }
                if j.stage == Stage::Todo && j.label == Label::Held {
                    bail!("#{id} {}", if j.note.is_empty() { tr("待命中") } else { &j.note });
                }
                if j.label == Label::Waiting || j.stage == Stage::Done {
                    asked = true;
                    failed = j.label == Label::Failed;
                    c.send(&ToLocal::Result { job: id })?;
                } else {
                    failed = j.label == Label::Failed;
                }
            }
            // 結果取回後 node 會送出通知
            ToUi::Notice { text } if asked && text.starts_with(&format!("#{id} ")) => {
                c.send(&ToLocal::Result { job: id })?;
            }
            ToUi::Result { job, text } if job == id && asked && !text.trim().is_empty() => {
                println!("{}", text.trim_end());
                if failed {
                    std::process::exit(1);
                }
                return Ok(());
            }
            _ => {}
        }
    }
    bail!(tr("node 中斷了"))
}

fn jobs(paths: &Paths) -> Result<()> {
    let l = state(&mut connect(paths)?)?;
    if l.hub.jobs.is_empty() {
        println!("{}", tr("目前沒有工作"));
    }
    for j in &l.hub.jobs {
        println!("{}", one_line(j));
    }
    Ok(())
}

fn one_line(j: &Job) -> String {
    let to = j.by.as_deref().or(j.to.as_deref()).unwrap_or(tr("捐贈池"));
    let label = if j.label.text().is_empty() { String::new() } else { trf!("（{}）", j.label.text()) };
    let note = if j.note.is_empty() { String::new() } else { format!("  {}", j.note) };
    format!("#{:<4} {}{label}  {} → {to}  {}  {}{note}", j.id, j.stage.text(), j.from, j.mode.text(), j.title)
}

fn show(paths: &Paths, id: i64) -> Result<()> {
    let mut c = connect(paths)?;
    let l = state(&mut c)?;
    let j = l.hub.jobs.iter().find(|j| j.id == id).with_context(|| trf!("找不到 #{}", id))?;
    println!("{}", one_line(j));
    if let Some(o) = l.approvals.iter().find(|o| o.job == id) {
        println!("{}", trf!("\n{}\n\n同意：colla approve {}　婉拒：colla decline {} 原因", o.prompt.trim(), id, id));
    }
    c.send(&ToLocal::Log { job: id })?;
    c.send(&ToLocal::Result { job: id })?;
    while let Some(m) = c.recv::<ToUi>(Duration::from_secs(3))? {
        match m {
            ToUi::Log { job, lines } if job == id => {
                for (at, line) in lines {
                    println!("  {} {line}", sys::clock(at));
                }
                break;
            }
            ToUi::Result { job, text } if job == id && !text.trim().is_empty() => println!("\n{}", text.trim_end()),
            _ => {}
        }
    }
    Ok(())
}

fn status(paths: &Paths) -> Result<()> {
    let l = state(&mut connect(paths)?)?;
    let link = match (l.linked, l.team) {
        (true, _) => tr("已連上 hub"),
        (false, true) => tr("連不上 hub"),
        (false, false) => tr("一個人用，沒有連到部門"),
    };
    println!("{}", trf!("{}，{}", l.me, link));
    let busy = |p: Pane| l.sessions.iter().filter(|t| t.pane == p).count();
    println!("{}", trf!("agent：{} 個，{} 個等你", l.sessions.len(), busy(Pane::NeedsYou)));
    if !l.linked && !l.team {
        return Ok(());
    }
    println!("{}", trf!("沙箱映像：{}", if l.ready { tr("已建立") } else { tr("還沒建立（colla setup）") }));
    match &l.checked {
        Some(c) if c.passed => {
            let mine = l.hub.members.iter().find(|m| m.name == l.me).map_or("", |m| m.cli.as_str());
            println!("{}", trf!("隔離測試：{} 通過，用 {} 幫同事執行", sys::date(c.at), mine));
        }
        Some(c) => println!("{}", trf!("隔離測試：{} 沒有通過", sys::date(c.at))),
        None => println!("{}", tr("隔離測試：還沒做（colla check）")),
    }
    let d = &l.donate;
    if d.on {
        let hours = if d.from == d.to { tr("全天").into() } else { trf!("{} 點到 {} 點", d.from, d.to) };
        println!("{}", trf!("捐贈：每週 {} 件，{}，本週剩 {} 件", d.per_week, hours, d.left));
    } else {
        println!("{}", tr("捐贈：沒有開啟"));
    }
    for p in &l.projects {
        println!("{}", trf!("專案 {}：{}", p.name, p.path));
    }
    if !l.shared.is_empty() {
        println!("{}", trf!("公開的 skill：{}", list(&l.shared)));
    }
    Ok(())
}

/// 送出一個動作，印出回應。
fn simple(paths: &Paths, cmd: Cmd) -> Result<()> {
    let mut c = connect(paths)?;
    let l = state(&mut c)?;
    let msg = match cmd {
        Cmd::Say { channel: c, text } => ToLocal::Say { channel: channel(Some(c)), text: text.join(" ") },
        Cmd::Approve { job } => {
            mine::only_person(tr("核准工作"))?;
            ToLocal::Approve { job }
        }
        Cmd::Decline { job, reason } => ToLocal::Decline { job, reason: reason.join(" ") },
        Cmd::Cancel { job } => ToLocal::Cancel { job },
        Cmd::Next { job } => ToLocal::Release { job },
        Cmd::Return { job, reason } => ToLocal::Return { job, reason: reason.join(" ") },
        Cmd::Give { job, to } => ToLocal::Reassign { job, to: whom(&to) },
        Cmd::Donate { count, from, to } => match count.as_deref() {
            None => return status(paths),
            Some("off") => ToLocal::SetDonate { on: false, per_week: l.donate.per_week, from, to },
            Some(n) => {
                let per_week = n.parse().context(tr("請填件數，或 off"))?;
                ToLocal::SetDonate { on: per_week > 0, per_week, from, to }
            }
        },
        Cmd::Share(Share::Project { name, path, note }) => {
            let full = |p: PathBuf| p.canonicalize().with_context(|| trf!("沒有 {}", p.display()));
            let notes =
                note.into_iter().map(|n| Ok(full(n.into())?.to_string_lossy().into())).collect::<Result<_>>()?;
            ToLocal::ShareProject(Project { name, path: full(path)?.to_string_lossy().into(), notes })
        }
        Cmd::Share(Share::Skill { name }) => ToLocal::ShareSkill { name, on: true },
        Cmd::Unshare(Unshare::Project { name }) => ToLocal::UnshareProject { name },
        Cmd::Unshare(Unshare::Skill { name }) => ToLocal::ShareSkill { name, on: false },
        Cmd::Web => ToLocal::WebLink,
        Cmd::Admin(a) => {
            if !l.admin {
                bail!(tr("只有管理員可以這麼做。管理員在啟動 hub 時用 --admin 指定"));
            }
            ToLocal::Admin(Box::new(match a {
                Admin::Repo { name, members } => ToHub::AdminRepo { repo: name, members },
                Admin::Email { member, email } => ToHub::AdminEmail { member, email },
                Admin::Remove { member } => ToHub::AdminRemove { member },
            }))
        }
        _ => unreachable!("其他指令已經處理"),
    };
    // 有些動作沒有回應，等一小段時間就結束
    let quiet = matches!(
        msg,
        ToLocal::Say { .. }
            | ToLocal::Approve { .. }
            | ToLocal::Decline { .. }
            | ToLocal::Release { .. }
            | ToLocal::Return { .. }
            | ToLocal::SetDonate { .. }
    );
    c.send(&msg)?;
    let end = Instant::now() + Duration::from_millis(if quiet { 700 } else { 3000 });
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        match c.recv::<ToUi>(left) {
            Ok(Some(ToUi::Notice { text })) => {
                println!("{text}");
                return Ok(());
            }
            Ok(Some(ToUi::WebLink { url })) => {
                println!("{}", trf!("{}\n（5 分鐘內有效，只能用一次）", url));
                return Ok(());
            }
            Ok(Some(_)) => {}
            Ok(None) => bail!(tr("node 中斷了")),
            Err(_) => return Ok(()),
        }
    }
}

fn serve_hub(a: HubArgs) -> Result<()> {
    if a.admin.is_empty() {
        eprintln!("{}", tr("提醒：沒有指定 --admin，就沒有人能設定 repo 權限"));
    }
    hub::run(hub::Options {
        sock: a.sock,
        data: Some(a.data),
        dept: a.dept,
        rules: Rules { slots: a.slots, admins: a.admin, ..Rules::default() },
        web: a.web.map(|listen| WebOptions { listen, url: a.web_url, cert: a.cert, key: a.key, wall: a.wall }),
        usage_user: a.usage_user,
        demo: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_is_consistent_in_every_language() {
        for l in Lang::ALL {
            lang::set(l);
            command().debug_assert();
        }
        lang::set(Lang::Zh);
    }

    /// 教 agent 的說明裡，每個指令都要真的存在。
    #[test]
    fn the_skill_only_uses_real_commands() {
        for text in [include_str!("../../assets/SKILL.md"), include_str!("../../assets/SKILL.en.md")] {
            let mut seen = 0;
            for (i, said) in text.match_indices("colla ") {
                let name: String =
                    text[i + said.len()..].chars().take_while(|c| c.is_ascii_lowercase() || *c == '-').collect();
                let code = text[..i].ends_with(['`', '(', '\n']);
                if code && !name.is_empty() {
                    assert!(command().find_subcommand(&name).is_some(), "沒有 colla {name}");
                    seen += 1;
                }
            }
            assert!(seen > 8);
        }
    }
}
