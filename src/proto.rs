//! 三種程式之間的訊息。每則訊息是一行 JSON。
//!
//! node 與 hub 之間用 `ToHub` / `ToNode`，TUI 與 node 之間用 `ToLocal` / `ToUi`。

use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthChar;

use crate::lang::{later, tr, Lang};

/// node 與 hub 之間的訊息版本。兩邊不同就拒絕連線，並提示使用者更新。
pub const PROTO: u32 = 2;
/// 一開始就有的頻道。名稱存在資料庫裡，所以每個語言都一樣，顯示時才翻譯。
pub const LOBBY: &str = later!("大廳");
/// 畫面、指令列與自己的 node 之間的版本。
pub const LOCAL: u32 = 2;

// ------------------------------------------------------------------ 共用資料

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pet {
    /// `assets/sprites.txt` 裡的代號
    pub species: String,
    pub name: String,
    /// 圍巾顏色，`sprite::SCARVES` 的索引
    pub scarf: u8,
}

/// 小動物該做什麼動作，完全由主人的真實狀態決定。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mood {
    /// 不在線上
    #[default]
    Sleep,
    Idle,
    /// 有 agent 正在工作
    Work,
    /// 有事情等主人處理
    Wait,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Donate {
    pub on: bool,
    pub per_week: u32,
    /// 開放時段，整點。`from == to` 代表全天
    pub from: u8,
    pub to: u8,
    /// 本週剩餘件數，由捐贈者自己的 node 計算
    pub left: u32,
}

impl Donate {
    pub fn open_at(&self, hour: u8) -> bool {
        self.on
            && match self.from.cmp(&self.to) {
                std::cmp::Ordering::Equal => true,
                std::cmp::Ordering::Less => (self.from..self.to).contains(&hour),
                std::cmp::Ordering::Greater => hour >= self.from || hour < self.to,
            }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub name: String,
    pub online: bool,
    pub pet: Pet,
    pub mood: Mood,
    /// 現在在做什麼，一句話
    pub doing: String,
    pub donate: Donate,
    /// 公開給同事使用的個人 skill
    pub skills: Vec<String>,
    /// 用哪一個 CLI 幫同事執行。還不能接的時候是空的
    #[serde(default)]
    pub cli: String,
    pub pats: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// 唯讀提問
    Ask,
    /// 可以改檔與執行指令
    Edit,
}

impl Mode {
    pub fn text(self) -> &'static str {
        match self {
            Mode::Ask => tr("唯讀"),
            Mode::Edit => tr("改檔"),
        }
    }
}

/// 看板的四欄。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Todo,
    Approval,
    Running,
    Done,
}

impl Stage {
    pub const ALL: [Stage; 4] = [Stage::Todo, Stage::Approval, Stage::Running, Stage::Done];

    pub fn text(self) -> &'static str {
        match self {
            Stage::Todo => tr("待辦"),
            Stage::Approval => tr("等核准"),
            Stage::Running => tr("執行中"),
            Stage::Done => tr("完成"),
        }
    }
}

/// 卡片上的補充標籤。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Label {
    None,
    /// 等前一張完成後，由派工者按下一步
    Held,
    /// 等對方上線
    Offline,
    /// 沒有人能接
    NoOne,
    /// 已同意，等機器有空位
    Queued,
    Preparing,
    /// 執行者斷線
    Lost,
    Answered,
    Review,
    NoChange,
    Failed,
    Cancelled,
    /// 理解確認之後，等派工者看過
    Waiting,
}

impl Label {
    pub fn text(self) -> &'static str {
        match self {
            Label::None => "",
            Label::Held => tr("待命"),
            Label::Offline => tr("等對方上線"),
            Label::NoOne => tr("還沒有人能接"),
            Label::Queued => tr("等機器空位"),
            Label::Preparing => tr("準備中"),
            Label::Lost => tr("等執行者回來"),
            Label::Answered => tr("已回答"),
            Label::Review => tr("待檢查"),
            Label::NoChange => tr("沒有改動"),
            Label::Failed => tr("失敗"),
            Label::Cancelled => tr("已取消"),
            Label::Waiting => tr("等你看理解確認"),
        }
    }
}

/// 看板上的一張卡。所有成員都看得到，所以不含完整的工作內容。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: i64,
    pub channel: String,
    pub title: String,
    pub from: String,
    /// 指定的人。`None` 代表捐贈池
    pub to: Option<String>,
    /// 實際執行的人
    pub by: Option<String>,
    pub repo: Option<String>,
    pub mode: Mode,
    pub skills: Vec<String>,
    pub stage: Stage,
    pub label: Label,
    /// 婉拒或失敗的原因
    pub note: String,
    pub after: Option<i64>,
    pub created: i64,
    pub started: Option<i64>,
    pub ended: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillRef {
    pub name: String,
    /// 整包內容的 SHA-256，執行前會重新計算並比對
    pub hash: String,
}

/// 派工者送出的內容。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobSpec {
    pub channel: String,
    pub to: Option<String>,
    pub repo: Option<String>,
    pub mode: Mode,
    pub prompt: String,
    /// 派工者附上的 skill
    pub skills: Vec<SkillRef>,
    /// 借用執行者公開的 skill
    pub borrow: Vec<String>,
    pub after: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Said {
    /// 人說的話
    Person,
    /// agent 的回答
    Agent,
    /// 系統訊息
    Note,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: i64,
    pub channel: String,
    pub from: String,
    pub said: Said,
    pub text: String,
    pub at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Poke {
    Pat,
    Snack,
    Wave,
}

/// Cursor 用量，單位是美分。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub used: i64,
    pub limit: Option<i64>,
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Repo {
    pub name: String,
    pub members: Vec<String>,
}

/// hub 目前的完整狀態。資料量很小，每次變動就整份重送。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub dept: String,
    pub members: Vec<Member>,
    pub jobs: Vec<Job>,
    pub channels: Vec<String>,
    pub repos: Vec<Repo>,
    /// 只有收件人自己的用量
    pub usage: Option<Usage>,
    pub team_usage: Option<Usage>,
}

// ------------------------------------------------------------------ node → hub

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Accept,
    /// 等主人核准
    Wait,
    Decline(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// 唯讀提問的回答
    Answered {
        text: String,
    },
    /// 改檔完成。`files` 是改動的檔案數
    Changed {
        files: u32,
        text: String,
    },
    NoChange {
        text: String,
    },
    Failed {
        reason: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UsageRow {
    pub email: String,
    pub used: i64,
    pub limit: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToHub {
    Hello {
        proto: u32,
        pet: Pet,
        donate: Donate,
        skills: Vec<String>,
        #[serde(default)]
        cli: String,
        /// 收到的文字會自己換成使用者的語言。0.2 以前的版本不會，要由 hub 先換好
        #[serde(default)]
        tongues: bool,
        /// 目前正在執行的工作（編號、第幾次）
        running: Vec<(i64, u32)>,
        /// 只有 `colla demo` 的 hub 才接受
        #[serde(default, skip_serializing_if = "Option::is_none")]
        demo_name: Option<String>,
    },
    Status {
        mood: Mood,
        doing: String,
    },
    Pet(Pet),
    Donate(Donate),
    Skills(Vec<String>),
    /// 換了幫同事執行用的 CLI
    Cli(String),
    Say {
        channel: String,
        text: String,
    },
    OpenChannel {
        channel: String,
    },
    History {
        channel: String,
        before: i64,
    },
    New {
        ticket: u64,
        spec: JobSpec,
    },
    Release {
        job: i64,
    },
    /// 改派給別人。`None` 代表捐贈池
    Reassign {
        job: i64,
        to: Option<String>,
    },
    Cancel {
        job: i64,
    },
    /// 退回同一件改檔工作，沿用同一個編號和 branch
    Return {
        job: i64,
        reason: String,
    },
    Answer {
        job: i64,
        attempt: u32,
        answer: Answer,
    },
    /// 派工者已經把內容放進交換區
    Delivered {
        job: i64,
        attempt: u32,
    },
    DeliverFailed {
        job: i64,
        attempt: u32,
        reason: String,
    },
    Progress {
        job: i64,
        attempt: u32,
        line: String,
    },
    Finished {
        job: i64,
        attempt: u32,
        outcome: Outcome,
    },
    /// 派工者已經取回結果
    Collected {
        job: i64,
    },
    Log {
        job: i64,
    },
    Poke {
        to: String,
        poke: Poke,
    },
    WebLink,
    Beat,
    AdminRepo {
        repo: String,
        members: Vec<String>,
    },
    AdminEmail {
        member: String,
        email: String,
    },
    AdminRemove {
        member: String,
    },
    Usage {
        rows: Vec<UsageRow>,
    },
}

// ------------------------------------------------------------------ hub → node

/// 送給執行者的派工請求。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub job: i64,
    pub attempt: u32,
    pub from: String,
    pub pool: bool,
    pub title: String,
    pub repo: Option<String>,
    pub mode: Mode,
    pub prompt: String,
    pub skills: Vec<SkillRef>,
    pub borrow: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToNode {
    Welcome {
        me: String,
        admin: bool,
    },
    Refused {
        reason: String,
    },
    State(Box<State>),
    History {
        channel: String,
        list: Vec<Message>,
        more: bool,
    },
    Message(Message),
    Ticket {
        ticket: u64,
        job: Option<i64>,
        error: String,
    },
    /// 給執行者：有人派工
    Offer(Offer),
    /// 給執行者：這個請求已經不需要了
    Withdrawn {
        job: i64,
    },
    /// 給派工者：請把內容放進交換區
    Deliver {
        job: i64,
        attempt: u32,
        by: String,
    },
    /// 給執行者：內容已經備妥。附上完整內容，node 會再次確認自己同意過
    Start(Offer),
    /// 給執行者：停止執行
    Stop {
        job: i64,
        attempt: u32,
    },
    /// 給派工者：來取結果
    Collect {
        job: i64,
        attempt: u32,
        by: String,
        repo: Option<String>,
        outcome: Outcome,
        /// 理解確認取回後還要留著打包內容，才能接著改檔
        #[serde(default)]
        keep: bool,
    },
    Log {
        job: i64,
        lines: Vec<(i64, String)>,
    },
    Poked {
        from: String,
        poke: Poke,
    },
    WebLink {
        url: String,
    },
    Notice {
        text: String,
    },
}

// ------------------------------------------------------------------ TUI ↔ node

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pane {
    Working,
    /// 停在需要回答的地方
    NeedsYou,
    /// 做完了，但本人還沒看過
    Done,
    Idle,
    Exited,
}

impl Pane {
    pub fn text(self) -> &'static str {
        match self {
            Pane::Working => tr("執行中"),
            Pane::NeedsYou => tr("等你"),
            Pane::Done => tr("做完了"),
            Pane::Idle => tr("閒置"),
            Pane::Exited => tr("已結束"),
        }
    }
}

/// 可以在窗格裡執行的 agent。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Agent {
    /// 例如 `claude`，也用在 branch 名稱
    pub id: String,
    pub name: String,
    pub command: String,
    /// 怎麼交代開場的工作：`arg` 是當成參數，`type` 是開好之後打進去，`env` 是讓它自己讀 `COLLA_TASK`，
    /// 其他是要加的旗標
    pub prompt: String,
    /// 接續上次對話的完整指令。空的代表不支援
    pub resume: String,
    /// 看自己還剩多少用量的斜線指令，例如 `/usage`。空的代表不支援
    pub usage: String,
}

impl Agent {
    /// 這件工作只是要看剩餘量，不會改檔。
    pub fn is_usage(&self, task: &str) -> bool {
        !self.usage.is_empty() && self.usage == task
    }
}

/// 獨立副本：一個 git worktree。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tree {
    /// 原本的 repo
    pub root: String,
    pub path: String,
    pub branch: String,
    /// 從哪個 commit 開始
    pub base: String,
    /// 做完要合併回去的 branch
    pub onto: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: u32,
    pub name: String,
    pub dir: String,
    pub agent: Agent,
    pub pane: Pane,
    /// 從什麼時候開始是這個狀態
    pub since: i64,
    /// 開工時交代的事
    pub task: String,
    /// 同一次開工的 agent 有相同的編號，可以互相比較
    pub group: u32,
    pub tree: Option<Tree>,
    /// 改了幾個檔案
    pub changed: u32,
    /// 正在重新計算改了幾個檔案
    pub counting: bool,
    /// 畫面上說額度用完了
    pub spent: bool,
    /// 正在問問題時，畫面上有哪些答案可以選
    pub choices: Vec<Choice>,
}

/// agent 問問題時的一個答案。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    /// 畫面上的編號，或是第幾個
    pub key: String,
    pub text: String,
    pub means: Means,
}

/// 一個答案的意思。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Means {
    /// 只同意這一次
    Yes,
    No,
    /// 以後都不再問
    Always,
    Other,
}

impl Session {
    /// 同一件事交給好幾個 agent 時，名稱前面會加上是誰。這裡只要後面的部分。
    pub fn about(&self) -> &str {
        let rest = self.name.strip_prefix(self.agent.name.as_str()).and_then(|s| s.strip_prefix('：'));
        rest.unwrap_or(&self.name)
    }

    /// 只是打開來看剩餘量，不會改檔。
    pub fn only_usage(&self) -> bool {
        self.agent.is_usage(&self.task)
    }
}

/// 終端機的字色與底色，寫成 `rgb:16進位/16進位/16進位`。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Colors {
    pub text: String,
    pub back: String,
}

impl Default for Colors {
    fn default() -> Self {
        Self { text: "rgb:e4e4/e4e4/e4e4".into(), back: "rgb:1616/1919/1d1d".into() }
    }
}

/// 開工單。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Start {
    pub ticket: u64,
    /// 同一件事交給這幾個 agent
    pub agents: Vec<String>,
    /// 自己填的指令，和 `agents` 二選一
    pub command: String,
    pub dir: String,
    pub name: String,
    pub task: String,
    /// 各自開獨立副本
    pub tree: bool,
    /// 不是要它做事，只是打開來看剩餘量
    pub usage: bool,
    /// 窗格大小，0 代表還不知道
    pub rows: u16,
    pub cols: u16,
}

/// 有改動可以看的東西。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Work {
    Session(u32),
    Job(i64),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Changed {
    pub path: String,
    pub add: u32,
    pub del: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Diff {
    pub files: Vec<Changed>,
    pub text: String,
    /// 太長，後面的沒有附上
    pub more: bool,
    /// 可以合併到哪個 branch。`None` 代表本來就直接改在資料夾裡
    pub onto: Option<String>,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Merged {
    pub ok: bool,
    pub text: String,
    /// 有衝突的檔案。這時候已經還原，沒有留下合併到一半的狀態
    pub conflicts: Vec<String>,
}

/// 替使用者按的鍵。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Press {
    Enter,
    Up,
    Down,
    Esc,
    Yes,
    No,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub path: String,
    /// 別人派工到這個專案、由我執行時，提供給 agent 參考的筆記
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunningJob {
    pub job: i64,
    pub from: String,
    pub title: String,
    pub since: i64,
    pub last: String,
}

/// 隔離測試的結果。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Checked {
    pub passed: bool,
    pub at: i64,
    /// 測試時的 CLI 版本。版本變了就要重測
    pub agent: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Local {
    pub me: String,
    pub admin: bool,
    /// 是否連得到 hub
    pub linked: bool,
    pub hub: State,
    pub sessions: Vec<Session>,
    pub approvals: Vec<Offer>,
    pub running: Vec<RunningJob>,
    pub projects: Vec<Project>,
    /// 可以附上的 skill
    pub skills: Vec<String>,
    /// 公開給同事的 skill
    pub shared: Vec<String>,
    pub pet: Option<Pet>,
    pub donate: Donate,
    pub checked: Option<Checked>,
    /// 新 agent 窗格的預設指令
    pub command: String,
    /// 沙箱映像已經建好
    pub ready: bool,
    /// 示範模式，同事都是假的
    pub demo: bool,
    /// 這台電腦上找得到的 agent
    pub agents: Vec<Agent>,
    /// 曾經連上過 hub。沒有的話就是一個人用
    pub team: bool,
    /// 已經合併過的派工結果
    pub merged: Vec<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToLocal {
    /// 開始接收狀態與訊息
    Watch {
        proto: u32,
    },
    SetPet(Pet),
    SetDonate {
        on: bool,
        per_week: u32,
        from: u8,
        to: u8,
    },
    Say {
        channel: String,
        text: String,
    },
    OpenChannel {
        channel: String,
    },
    History {
        channel: String,
        before: i64,
    },
    Dispatch(Draft),
    Release {
        job: i64,
    },
    Reassign {
        job: i64,
        to: Option<String>,
    },
    Cancel {
        job: i64,
    },
    Return {
        job: i64,
        reason: String,
    },
    Approve {
        job: i64,
    },
    Decline {
        job: i64,
        reason: String,
    },
    Log {
        job: i64,
    },
    Result {
        job: i64,
    },
    Poke {
        to: String,
        poke: Poke,
    },
    WebLink,
    Start(Start),
    /// 重新執行已經結束的 agent
    Again {
        id: u32,
        resume: bool,
    },
    /// 收掉。獨立副本裡的改動預設留在 branch 上，`drop` 才會丟掉
    Close {
        id: u32,
        drop: bool,
    },
    Rename {
        id: u32,
        name: String,
    },
    /// 看過目前的改動了，之後只算新的
    Seen {
        id: u32,
    },
    /// 畫面的字色與底色，agent 靠它決定用深色還是淺色的配色
    Colors(Colors),
    /// 使用者換了語言
    Lang(Lang),
    /// 本人現在正看著哪一個窗格
    Look {
        id: Option<u32>,
    },
    /// 開始或停止接收所有窗格的縮小畫面
    Peek {
        on: bool,
    },
    Press {
        id: u32,
        key: Press,
    },
    /// 選畫面上的一個答案。畫面已經換了就不會送出
    Choose {
        id: u32,
        choice: Choice,
    },
    /// 對 agent 說一段話，並按下 Enter
    Tell {
        id: u32,
        text: String,
    },
    /// 窗格最後幾行的純文字
    Tail {
        id: u32,
        lines: usize,
    },
    Diff {
        of: Work,
    },
    /// 合併。`close` 是成功後順便收掉
    Merge {
        of: Work,
        close: bool,
    },
    /// agent 自己回報狀態
    Signal {
        id: u32,
        pane: Pane,
    },
    /// 開始接收這個窗格的畫面
    Show {
        id: u32,
        rows: u16,
        cols: u16,
    },
    /// 往回看 `back` 行。0 是目前畫面
    Scroll {
        id: u32,
        back: usize,
    },
    Input {
        id: u32,
        data: String,
    },
    ShareProject(Project),
    UnshareProject {
        name: String,
    },
    ShareSkill {
        name: String,
        on: bool,
    },
    /// `colla check` 的結果。後面幾項是測試時發現這個 CLI 需要的設定
    Checked {
        checked: Checked,
        prompt_arg: bool,
        http1: bool,
        login_stays: bool,
    },
    Admin(Box<ToHub>),
    Quit,
}

/// TUI 或指令列填好的派工單，由 node 補上 skill 內容與雜湊後送出。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub ticket: u64,
    pub channel: String,
    /// 成員名稱。`None` 代表捐贈池
    pub to: Option<String>,
    pub project: Option<String>,
    pub mode: Mode,
    pub prompt: String,
    pub skills: Vec<String>,
    pub borrow: Vec<String>,
    pub after: Option<i64>,
    /// 接手這個 agent 做到一半的工作，把它的副本一起帶過去
    #[serde(default)]
    pub session: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToUi {
    State(Box<Local>),
    History {
        channel: String,
        list: Vec<Message>,
        more: bool,
    },
    Message(Message),
    Ticket {
        ticket: u64,
        job: Option<i64>,
        error: String,
    },
    Log {
        job: i64,
        lines: Vec<(i64, String)>,
    },
    Result {
        job: i64,
        text: String,
    },
    /// 整個畫面重畫。`back` 大於 0 代表正在往回看
    Screen {
        id: u32,
        rows: u16,
        cols: u16,
        back: usize,
        data: String,
    },
    /// 接續在 `Screen` 之後的輸出，base64
    Bytes {
        id: u32,
        data: String,
    },
    /// 開工單的結果。失敗時 `ids` 是空的
    Started {
        ticket: u64,
        ids: Vec<u32>,
        error: String,
    },
    /// 收好了。`text` 是需要知道的事，例如改動留在哪裡
    Closed {
        id: u32,
        text: String,
    },
    /// 窗格裡的程式要寫入剪貼簿
    Copied {
        text: String,
    },
    /// 縮小畫面，每一行都帶有顏色
    Peek {
        id: u32,
        cols: u16,
        lines: Vec<String>,
    },
    Tail {
        id: u32,
        text: String,
    },
    Diff {
        of: Work,
        diff: Diff,
    },
    Merged {
        of: Work,
        result: Merged,
    },
    Poked {
        from: String,
        poke: Poke,
    },
    WebLink {
        url: String,
    },
    Notice {
        text: String,
    },
}

/// 取工作內容的第一行當標題，太長就截斷。
pub fn title_of(prompt: &str) -> String {
    let line = prompt.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(tr("（沒有內容）"));
    fit(line, 80)
}

/// 最多佔幾格寬，太長就截斷。中文字佔兩格，英文可以寫得比較多。
pub fn fit(s: &str, columns: usize) -> String {
    let mut used = 0;
    let end = s.char_indices().find(|(_, c)| {
        used += c.width().unwrap_or(0);
        used > columns
    });
    end.map_or_else(|| s.into(), |(i, _)| format!("{}…", s[..i].trim_end()))
}

/// 頻道顯示的名稱。
pub fn channel_name(c: &str) -> &str {
    if c == LOBBY {
        tr("大廳")
    } else {
        c
    }
}

/// 頻道、專案、skill 名稱：只允許文字、數字、`.`、`_`、`-`，不能以 `.` 開頭。
pub fn good_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= 40
        && !s.starts_with(['.', '-'])
        && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn donate_hours_wrap_midnight() {
        let d = Donate { on: true, per_week: 5, from: 19, to: 8, left: 5 };
        assert!(d.open_at(19) && d.open_at(23) && d.open_at(0) && d.open_at(7));
        assert!(!d.open_at(8) && !d.open_at(12) && !d.open_at(18));
        let day = Donate { from: 9, to: 12, ..d.clone() };
        assert!(day.open_at(9) && day.open_at(11) && !day.open_at(12));
        let all = Donate { from: 0, to: 0, ..d.clone() };
        assert!((0..24).all(|h| all.open_at(h)));
        assert!(!Donate { on: false, ..all }.open_at(3));
    }

    #[test]
    fn names_cannot_escape_a_folder() {
        for ok in ["uart-fw", "韌體", "a.b", "x_1"] {
            assert!(good_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", "../x", "a/b", "-rf", "a b", "a\n"] {
            assert!(!good_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn title_is_first_line() {
        assert_eq!(title_of("\n  重構 uart \n細節"), "重構 uart");
        assert_eq!(title_of(&"長".repeat(50)).chars().count(), 41);
    }
}
