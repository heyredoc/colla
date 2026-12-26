//! 蓋在畫面上的視窗：表單、工作內容、選動物、說明。

use std::path::{Path, PathBuf};
use std::time::Instant;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Position, Rect};

use super::form::{area, line, many, pick, Form, Kind, Step};
use super::mouse::Hit;
use super::palette::Palette;
use super::review::Review;
use super::text::Input;
use super::theme::Theme;
use super::{App, Tab};
use crate::lang::{self, later, tr, trf, Lang};
use crate::proto::*;
use crate::sprite::{atlas, SCARVES};
use crate::sys;

/// 要先確認才做的事。
#[derive(Clone, Copy)]
pub enum Act {
    /// 收掉 agent。`drop` 是連還沒合併的改動一起丟掉
    Close {
        id: u32,
        drop: bool,
    },
    /// 收掉同一組裡的其他幾份
    Rest {
        group: u32,
        not: u32,
        drop: bool,
    },
    Merge {
        of: Work,
        close: bool,
    },
    Review(Work),
    Cancel(i64),
    Leave,
    /// 放棄寫到一半的單子
    Drop,
    /// 把好幾行貼進不認得「貼上」的程式
    Paste,
}

impl Act {
    /// 做了就救不回來。
    pub fn risky(self) -> bool {
        matches!(self, Act::Close { drop: true, .. } | Act::Rest { drop: true, .. } | Act::Cancel(_) | Act::Drop)
    }
}

/// 表單送出後要做的事，以及選項對應的實際內容。
pub enum Want {
    Dispatch {
        channel: String,
        to: Vec<Option<String>>,
        projects: Vec<Option<String>>,
        after: Vec<Option<i64>>,
        /// 接手哪一個 agent 做到一半的工作
        session: Option<u32>,
    },
    Give {
        job: i64,
        to: Vec<Option<String>>,
    },
    Start {
        /// 顯示的名稱與路徑
        dirs: Vec<(String, String)>,
        /// 可以選的 agent 的代號
        agents: Vec<String>,
        /// 已經有 agent 直接在裡面改檔的資料夾
        busy: Vec<PathBuf>,
        /// 本人自己決定過要不要開獨立副本
        chosen: bool,
        home: PathBuf,
    },
    /// 對自己的 agent 說話。`about` 是差異裡的某一行
    Tell {
        id: u32,
        about: Option<String>,
    },
    Rename(u32),
    Decline(i64),
    Donate {
        counts: Vec<u32>,
    },
    Channel,
    /// 可以選的 repo：建議的名稱與路徑
    Project {
        found: Vec<(String, String)>,
    },
    /// 原本公開的 skill
    Skills {
        all: Vec<String>,
        was: Vec<String>,
    },
}

pub struct JobView {
    pub id: i64,
    pub lines: Vec<(i64, String)>,
    pub result: Option<String>,
    pub back: usize,
    pub asked: Instant,
    pub settled: bool,
}

pub struct Picker {
    pub at: usize,
    pub scarf: u8,
    pub name: Input,
    /// 0 選動物、1 選圍巾、2 取名字
    pub part: u8,
    pub first: bool,
}

pub enum Popup {
    Form(Box<Form>, Want),
    Job(JobView),
    Review(Box<Review>),
    Palette(Palette),
    Confirm {
        text: String,
        /// 可以選的做法，第一個也可以按 Enter
        options: Vec<(String, Act)>,
        no: &'static str,
    },
    Pet(Picker),
    /// 語言與配色。`at` 是 0 時在選語言，之後是第幾種配色
    Look {
        at: usize,
        first: bool,
    },
    Link(String),
    /// 下面那一行放不下的通知
    Note(String),
    /// 從第幾行開始顯示
    Help(usize),
}

const NAMES: &str = later!("名稱只能用文字、數字、. _ -，最多 40 個字");
const OTHER: &str = later!("其他資料夾");

/// 選動物時一列放幾種
pub const PER_ROW: usize = 4;

// 派工單的欄位
const TO: usize = 0;
const MODE: usize = 1;
const PROJECT: usize = 2;
const PROMPT: usize = 3;
const SKILLS: usize = 4;
const BORROW: usize = 5;
const AFTER: usize = 6;

// 開工單的欄位
const TASK: usize = 0;
const WHO: usize = 1;
const PLACE: usize = 2;
const FOLDER: usize = 3;
const COPY: usize = 4;
const NAME: usize = 5;
const COMMAND: usize = 6;

/// 可以指派的對象：同事與捐贈池。
fn targets(s: &Local) -> (Vec<Option<String>>, Vec<String>) {
    let hour = sys::hour();
    let open =
        s.hub.members.iter().filter(|m| m.name != s.me && m.online && m.donate.left > 0 && m.donate.open_at(hour));
    let mut names = vec![None];
    let mut shown = vec![trf!("捐贈池（{} 人開放中，不用等同意）", open.count())];
    for m in s.hub.members.iter().filter(|m| m.name != s.me) {
        names.push(Some(m.name.clone()));
        shown.push(trf!("{}（{}）", m.name, if m.online { tr("在線上") } else { tr("不在，等他上線") }));
    }
    (names, shown)
}

/// 家目錄裡還沒登記的 git repo：資料夾名稱與 `~/` 開頭的路徑。
fn repos(s: &Local, home: &Path) -> Vec<(String, String)> {
    let fits = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-');
    let known: Vec<_> = s.projects.iter().map(|p| sys::expand(&p.path, home)).collect();
    let mut out = Vec::new();
    for at in sys::repos(home).iter().filter(|p| !known.contains(p)) {
        if let (Some(name), Some(rest)) = (at.file_name(), at.strip_prefix(home).ok().and_then(Path::to_str)) {
            let name = name.to_string_lossy().chars().map(|c| if fits(c) { c } else { '-' }).take(40).collect();
            out.push((name, format!("~/{rest}")));
        }
    }
    out
}

impl Popup {
    pub fn pet(now: Option<&Pet>) -> Self {
        let at = now.and_then(|p| atlas().pets().position(|s| s.id == p.species));
        let r = sys::random::<2>();
        Popup::Pet(Picker {
            at: at.unwrap_or(usize::from(r[0]) % atlas().pets().count()),
            scarf: now.map_or(r[1] % SCARVES.len() as u8, |p| p.scarf),
            name: Input::new(now.map_or("", |p| &p.name), false),
            part: 0,
            first: now.is_none(),
        })
    }

    pub fn job_view(id: i64) -> Self {
        Popup::Job(JobView { id, lines: vec![], result: None, back: 0, asked: Instant::now(), settled: false })
    }

    pub fn channel() -> Self {
        let f = line(tr("名稱"), tr("例如 uart 或 bring-up。大家都看得到"), "");
        Popup::Form(Box::new(Form::new(tr("建立頻道"), tr("建立"), vec![f])), Want::Channel)
    }

    pub fn rename(id: u32, name: &str) -> Self {
        let f = line(tr("名稱"), tr("只有自己看得到"), name);
        Popup::Form(Box::new(Form::new(tr("改名"), tr("改名"), vec![f])), Want::Rename(id))
    }

    pub fn decline(o: &Offer) -> Self {
        let f = line(tr("原因"), tr("可以不填。會顯示在頻道和看板上"), "");
        let title = trf!("婉拒 {} 的 #{}", o.from, o.job);
        Popup::Form(Box::new(Form::new(title, tr("婉拒"), vec![f])), Want::Decline(o.job))
    }

    pub fn donate(d: &Donate) -> Self {
        let mut counts = vec![1, 2, 3, 4, 5, 6, 8, 10, 15, 20, 30, 50, 100];
        let now = d.per_week.max(1);
        if !counts.contains(&now) {
            counts.push(now);
            counts.sort_unstable();
        }
        let hours: Vec<String> = (0..24).map(|h| trf!("{} 點", h)).collect();
        let help = tr("兩個時間一樣，代表全天開放");
        let shown = counts.iter().map(|n| trf!("{} 件", n)).collect();
        let at = counts.iter().position(|n| *n == now).unwrap_or(0);
        let fields = vec![
            pick(
                tr("捐出用量"),
                tr("開放後，捐贈池的工作不用你同意，直接在沙箱裡執行"),
                vec![tr("不開放").into(), tr("開放").into()],
                d.on.into(),
            ),
            pick(tr("每週幾件"), tr("用完後要等下週一"), shown, at),
            pick(tr("從幾點"), help, hours.clone(), d.from.min(23).into()),
            pick(tr("到幾點"), help, hours, d.to.min(23).into()),
        ];
        Popup::Form(Box::new(Form::new(tr("捐出我的用量"), tr("儲存"), fields)), Want::Donate { counts })
    }

    /// `first` 是要排在最前面的資料夾。
    pub fn project(s: &Local, home: &Path, first: Option<&Path>) -> Self {
        let mut found = repos(s, home);
        if let Some(p) = first {
            let path = sys::short(p, home);
            found.retain(|f| f.1 != path);
            found.insert(0, (p.file_name().unwrap_or_default().to_string_lossy().into(), path));
        }
        found.push((String::new(), "~/".into()));
        let names = found.iter().map(|(n, p)| if n.is_empty() { tr(OTHER).into() } else { p.clone() }).collect();
        let fields = vec![
            pick("repo", tr("家目錄裡還沒登記的 git repo"), names, 0),
            line(tr("名稱"), tr("要和部門登記的 repo 名稱一樣，例如 uart-fw"), &found[0].0),
            line(tr("資料夾"), tr("這個專案在部門電腦上的位置，要是 git repo"), &found[0].1),
        ];
        Popup::Form(Box::new(Form::new(tr("登記專案"), tr("登記"), fields)), Want::Project { found })
    }

    pub fn skills(s: &Local) -> Self {
        let f = many("skill", tr("同事派工給你時可以指定使用，但看不到內容"), s.skills.clone(), &s.shared);
        let want = Want::Skills { all: s.skills.clone(), was: s.shared.clone() };
        Popup::Form(Box::new(Form::new(tr("公開 skill"), tr("儲存"), vec![f])), want)
    }

    pub fn confirm(text: impl Into<String>, yes: &str, act: Act) -> Self {
        Popup::Confirm { text: text.into(), options: vec![(yes.into(), act)], no: tr("不要") }
    }

    /// 開工單。`folder` 是執行 colla 的資料夾，`who` 是先勾好的 agent。
    pub fn start(s: &Local, home: &Path, folder: &str, who: Option<&str>, task: &str) -> Self {
        let mut all: Vec<(String, String)> = Vec::new();
        all.extend((folder != "~").then(|| (folder.to_string(), folder.to_string())));
        all.extend(s.projects.iter().map(|p| (p.name.clone(), sys::short(p.path.as_ref(), home))));
        all.extend(repos(s, home).into_iter().map(|(_, p)| (p.clone(), p)));
        let mut dirs: Vec<(String, String)> = Vec::new();
        for (name, path) in all {
            let at = sys::expand(&path, home);
            if !dirs.iter().any(|(_, p)| sys::expand(p, home) == at) {
                dirs.push((name, path));
            }
        }
        dirs.push((tr(OTHER).into(), "~/".into()));
        let places = dirs.iter().map(|d| d.0.clone()).collect();
        let names: Vec<String> = s.agents.iter().map(|a| a.name.clone()).collect();
        let ticked: Vec<String> =
            s.agents.iter().filter(|a| Some(a.id.as_str()) == who).map(|a| a.name.clone()).collect();
        let fields = vec![
            area(tr("工作"), tr("Enter 開始，Alt+Enter 換行。不寫也可以，開好再跟它說"), task),
            many(tr("交給"), tr("選好幾個就各做一份，做完再比較哪一份好"), names, &ticked),
            pick(tr("專案"), tr("執行 colla 的資料夾、登記過的專案，以及家目錄裡的 git repo"), places, 0),
            line(tr("資料夾"), tr("在這個資料夾裡執行"), &dirs[0].1),
            pick(tr("獨立副本"), tr("在自己的 git worktree 裡改，不會動到你正在改的檔案"), vec![], 0),
            line(tr("名稱"), tr("不填就用工作的第一行"), ""),
            line(tr("其他程式"), tr("填了就改用它，例如 claude --model opus"), ""),
        ];
        let mut f = Form::new(tr("開工"), tr("開始"), fields);
        f.quick = Some(TASK);
        let busy =
            s.sessions.iter().filter(|t| t.tree.is_none() && t.pane != Pane::Exited).map(|t| t.dir.clone().into());
        let want = Want::Start {
            dirs,
            agents: s.agents.iter().map(|a| a.id.clone()).collect(),
            busy: busy.collect(),
            chosen: false,
            home: home.into(),
        };
        let mut p = Popup::Form(Box::new(f), want);
        p.refresh(s);
        p
    }

    /// 對自己的 agent 說話。`about` 是正在看的那一行。
    pub fn tell(id: u32, name: &str, about: Option<String>) -> Self {
        let help = if about.is_some() {
            tr("Enter 送出，Alt+Enter 換行。會附上檔名和這一行")
        } else {
            tr("Enter 送出，Alt+Enter 換行")
        };
        let place = about.as_ref().and_then(|a| a.lines().next()).and_then(|a| a.rsplit('/').next());
        let title = match place {
            Some(at) => trf!("{}　要它怎麼改？", at),
            None => trf!("對「{}」說", name),
        };
        let mut f = Form::new(title, tr("送出"), vec![area(tr("內容"), help, "")]);
        f.quick = Some(0);
        Popup::Form(Box::new(f), Want::Tell { id, about })
    }

    pub fn give(s: &Local, job: i64) -> Self {
        let (to, shown) = targets(s);
        let f = pick(tr("交給"), "", shown, 0);
        Popup::Form(Box::new(Form::new(trf!("改派 #{}", job), tr("改派"), vec![f])), Want::Give { job, to })
    }

    pub fn dispatch(s: &Local, channel: String, who: Option<&str>, mode: Mode, prompt: &str) -> Self {
        let (to, shown) = targets(s);
        let at = to.iter().position(|t| t.as_deref() == who).unwrap_or(0);
        let mut projects = vec![None];
        projects.extend(s.projects.iter().map(|p| Some(p.name.clone())));
        let names = projects.iter().map(|p| p.clone().unwrap_or_else(|| tr("不帶專案").into())).collect();
        let mut after = vec![None];
        after.extend(s.hub.jobs.iter().filter(|j| j.from == s.me && j.stage != Stage::Done).map(|j| Some(j.id)));
        let later = after
            .iter()
            .map(|a| match a.and_then(|id| s.hub.jobs.iter().find(|j| j.id == id)) {
                Some(j) => format!("#{} {}", j.id, j.title),
                None => tr("現在就派出").into(),
            })
            .collect();
        let none = tr("還沒登記專案。到「大家」點自己，再點［登記專案］");
        let help = if s.projects.is_empty() {
            none
        } else {
            tr("對方拿到的是一份副本，你的資料夾不會被動到")
        };
        let modes = vec![tr("唯讀提問，不能改檔").into(), tr("改檔，結果放在新的 branch").into()];
        let fields = vec![
            pick(tr("交給"), tr("指定的人要同意才能改檔；唯讀提問會直接執行"), shown, at),
            pick(tr("方式"), tr("唯讀提問的答案會貼回頻道"), modes, usize::from(mode == Mode::Edit)),
            pick(tr("專案"), help, names, usize::from(projects.len() > 1)),
            area(tr("內容"), tr("Enter 換行。第一行會成為看板上的標題"), prompt),
            many(tr("附上 skill"), tr("我的 skill，會一起交給對方的 agent"), s.skills.clone(), &[]),
            many(tr("借用 skill"), tr("對方公開的 skill，只能使用，不能看內容"), vec![], &[]),
            pick(tr("時間"), tr("選一件工作，就會等它完成後由你按下一步"), later, 0),
        ];
        let mut f = Form::new(tr("派工"), tr("派出"), fields);
        // 已經知道要給誰時，直接停在內容
        f.at = if who.is_some() { PROMPT } else { TO };
        let mut p = Popup::Form(Box::new(f), Want::Dispatch { channel, to, projects, after, session: None });
        p.refresh(s);
        p
    }

    /// 改成接手 `id` 做到一半的工作，帶上它的專案。
    pub fn taking_over(mut self, id: u32, project: &str) -> Self {
        if let Popup::Form(f, Want::Dispatch { projects, session, .. }) = &mut self {
            let at = projects.iter().position(|p| p.as_deref() == Some(project)).unwrap_or(0);
            if let Kind::Pick { at: now, .. } = &mut f.fields[PROJECT].kind {
                *now = at;
            }
            (*session, f.title, f.at) = (Some(id), tr("請同事接手").into(), TO);
        }
        self
    }

    /// 選項改變後，更新跟著它變的欄位。
    fn refresh(&mut self, s: &Local) {
        match self {
            Popup::Form(f, Want::Dispatch { to, .. }) => {
                let who = to[f.picked(TO)].as_deref();
                let skills = s.hub.members.iter().find(|m| Some(m.name.as_str()) == who).map(|m| m.skills.clone());
                f.set_options(BORROW, skills.unwrap_or_default());
            }
            Popup::Form(f, Want::Start { dirs, busy, chosen, home, .. }) => {
                if f.at == PLACE {
                    let path = dirs[f.picked(PLACE)].1.clone();
                    f.fill(FOLDER, &path);
                }
                *chosen |= f.at == COPY;
                let at = sys::expand(&f.text(FOLDER), home);
                // 好幾個 agent 擠在同一個資料夾會互相蓋掉，所以預設分開
                let split = f.marks(WHO).len() > 1 || busy.contains(&at);
                let on = if *chosen { f.picked(COPY) == 1 } else { split };
                let options = if sys::in_repo(&at) {
                    vec![tr("不開，直接改這個資料夾").into(), tr("開，做完再合併回來").into()]
                } else {
                    vec![tr("不能開，這個資料夾不在 git repo 裡").into()]
                };
                let on = usize::from(on && options.len() > 1);
                f.set_pick(COPY, options, on);
            }
            Popup::Form(f, Want::Project { found }) if f.at == 0 => {
                let (name, path) = &found[f.picked(0)];
                f.fill(1, name);
                f.fill(2, path);
            }
            _ => {}
        }
    }

    pub fn job(&self) -> Option<i64> {
        match self {
            Popup::Job(v) => Some(v.id),
            _ => None,
        }
    }

    /// 單子上已經寫了內容。
    fn typed(&self) -> bool {
        match self {
            Popup::Form(f, Want::Dispatch { .. }) => !f.text(PROMPT).is_empty(),
            Popup::Form(f, Want::Start { .. } | Want::Tell { .. }) => !f.text(0).is_empty(),
            _ => false,
        }
    }

    pub fn complain(&mut self, error: &str) {
        if let Popup::Form(f, _) = self {
            f.error = error.into();
        }
    }

    pub fn paste(&mut self, s: &str) {
        match self {
            Popup::Form(f, _) => f.paste(s),
            Popup::Pet(p) if p.part == 2 => p.name.insert(s),
            Popup::Palette(p) => p.insert(s),
            _ => {}
        }
    }

    pub fn scroll(&mut self, by: isize) {
        match self {
            Popup::Job(JobView { back, .. }) | Popup::Help(back) => *back = back.saturating_add_signed(by),
            Popup::Review(v) => v.back = v.back.saturating_add_signed(by),
            _ => {}
        }
    }

    pub fn wheel(&mut self, down: bool) {
        match self {
            Popup::Form(f, _) => f.wheel(down),
            _ => self.scroll(if down { 3 } else { -3 }),
        }
    }
}

impl Picker {
    fn save(&self) -> Pet {
        let species = atlas().pets().nth(self.at).map_or_else(String::new, |s| s.id.clone());
        Pet { species, name: self.name.value().trim().chars().take(12).collect(), scarf: self.scarf }
    }

    /// 回傳 true 代表選好了。
    fn key(&mut self, k: &KeyEvent) -> bool {
        let n = atlas().pets().count();
        match (self.part, k.code) {
            (_, KeyCode::Tab) => self.part = (self.part + 1) % 3,
            (_, KeyCode::BackTab) => self.part = (self.part + 2) % 3,
            (0, KeyCode::Left) => self.at = (self.at + n - 1) % n,
            (0, KeyCode::Right) => self.at = (self.at + 1) % n,
            (0, KeyCode::Up) => self.at = self.at.checked_sub(PER_ROW).unwrap_or(self.at),
            (0, KeyCode::Down) if self.at + PER_ROW < n => self.at += PER_ROW,
            (0, KeyCode::Down) if self.at / PER_ROW < (n - 1) / PER_ROW => self.at = n - 1,
            (0, KeyCode::Down) => self.part = 1,
            (1, KeyCode::Up) => self.part = 0,
            (1, KeyCode::Down) => self.part = 2,
            (1, KeyCode::Left) => self.scarf = (self.scarf + SCARVES.len() as u8 - 1) % SCARVES.len() as u8,
            (1, KeyCode::Right) => self.scarf = (self.scarf + 1) % SCARVES.len() as u8,
            (0 | 1, KeyCode::Enter) => self.part += 1,
            (2, KeyCode::Enter) => return true,
            (2, KeyCode::Up) => self.part = 1,
            (2, _) => {
                self.name.key(k);
            }
            _ => {}
        }
        false
    }
}

impl App {
    /// 對這件工作可以做的事。
    pub(super) fn job_keys(&self, j: &Job, view: &JobView) -> Vec<(char, &'static str)> {
        let mut v = Vec::new();
        if j.from == self.s.me {
            if j.label == Label::Held {
                v.push(('n', tr("現在派出")));
            }
            if j.stage == Stage::Todo {
                v.push(('g', tr("改派")));
            }
            if j.stage != Stage::Done {
                v.push(('c', tr("取消")));
            }
        }
        if self.s.approvals.iter().any(|o| o.job == j.id) {
            v.push(('a', tr("去核准")));
        }
        if j.from == self.s.me && j.label == Label::Review && view.result.is_some() {
            v.push(('v', tr("看改動")));
        }
        if view.result.as_ref().is_some_and(|r| !r.is_empty()) {
            v.push(('y', tr("複製結果")));
        }
        v
    }

    pub(super) fn popup_key(&mut self, k: &KeyEvent) {
        let close = matches!(k.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | '?'));
        match &mut self.popup {
            Some(Popup::Form(f, _)) => {
                let step = f.key(k);
                self.form_step(step);
            }
            Some(Popup::Pet(p)) => {
                let skip = k.code == KeyCode::Esc;
                if p.key(k) || (skip && p.first) {
                    self.hatch();
                } else if skip {
                    self.close();
                }
            }
            Some(Popup::Look { at, .. }) => {
                let here = *at;
                match k.code {
                    KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => self.look_at(here.saturating_sub(1)),
                    KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => {
                        // 從語言往下時，停在目前的配色
                        let now = Theme::ALL.iter().position(|t| *t == self.theme).unwrap_or(0);
                        self.look_at(if here == 0 { now + 1 } else { here + 1 });
                    }
                    KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if here == 0 => {
                        let i = Lang::ALL.iter().position(|l| *l == lang::now()).unwrap_or(0);
                        self.speak(Lang::ALL[(i + 1) % Lang::ALL.len()]);
                    }
                    _ if close => self.looked(),
                    _ => {}
                }
            }
            Some(Popup::Confirm { .. }) => match k.code {
                KeyCode::Enter | KeyCode::Char('y') => self.confirmed(0),
                KeyCode::Char(c @ '1'..='9') => self.confirmed(c as usize - '1' as usize),
                KeyCode::Esc | KeyCode::Char('n' | 'q') => self.close(),
                _ => {}
            },
            Some(Popup::Review(_)) => self.review_key(k),
            Some(Popup::Palette(_)) => self.palette_key(k),
            Some(Popup::Job(v)) => {
                let id = v.id;
                match k.code {
                    KeyCode::Up | KeyCode::Char('k') => v.back = v.back.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => v.back += 1,
                    KeyCode::PageUp => v.back = v.back.saturating_sub(10),
                    KeyCode::PageDown | KeyCode::Char(' ') => v.back += 10,
                    _ if close => self.close(),
                    KeyCode::Char(c) => self.job_action(id, c),
                    _ => {}
                }
            }
            Some(Popup::Help(back)) => match k.code {
                KeyCode::Up | KeyCode::Char('k') => *back = back.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => *back += 1,
                KeyCode::PageUp => *back = back.saturating_sub(10),
                KeyCode::PageDown | KeyCode::Char(' ') => *back += 10,
                _ if close => self.close(),
                _ => {}
            },
            Some(Popup::Link(_) | Popup::Note(_)) if close => self.close(),
            _ => {}
        }
    }

    /// 關掉視窗。寫到一半時，先問一下。
    fn close(&mut self) {
        if self.popup.as_ref().is_some_and(Popup::typed) {
            let text = tr("還沒送出，要放棄寫好的內容嗎？").into();
            return self
                .over(Popup::Confirm { text, options: vec![(tr("放棄").into(), Act::Drop)], no: tr("繼續寫") });
        }
        self.back();
    }

    /// 蓋在目前的視窗上面，關掉之後會回來。
    pub(super) fn over(&mut self, p: Popup) {
        let mut behind = std::mem::take(&mut self.behind);
        behind.extend(self.popup.take());
        self.show(p);
        self.behind = behind;
    }

    /// 回到後面的視窗。沒有的話，就回到畫面。
    pub(super) fn back(&mut self) {
        let behind = std::mem::take(&mut self.behind);
        self.popup = None;
        for p in behind {
            self.over(p);
        }
    }

    /// 關掉所有視窗。
    pub(super) fn dismiss(&mut self) {
        self.popup = None;
        self.behind.clear();
    }

    /// 移到第幾列。停在哪一種配色，就先換成那一種看看。
    fn look_at(&mut self, i: usize) {
        let i = i.min(Theme::ALL.len());
        if let Some(Popup::Look { at, .. }) = &mut self.popup {
            *at = i;
        }
        if i > 0 {
            self.wear(Theme::ALL[i - 1]);
        }
    }

    /// 選好了。第一次打開的人，接著選動物。
    fn looked(&mut self) {
        if matches!(self.popup, Some(Popup::Look { first: true, .. })) {
            self.show(Popup::pet(None));
        } else {
            self.back();
        }
    }

    /// 決定用這隻動物。
    fn hatch(&mut self) {
        let Some(Popup::Pet(p)) = self.popup.take() else { return };
        let pet = p.save();
        let name = if pet.name.is_empty() { lang::say(&atlas().pet(&pet.species).name) } else { pet.name.clone() };
        self.s.pet = Some(pet.clone());
        self.out.send(&ToLocal::SetPet(pet));
        self.mine.react(Poke::Pat);
        self.say(if p.first { tr("你好！我們一起工作吧") } else { tr("換好了") });
        if p.first {
            self.toast(trf!("{} 會待在左下角，點一下可以摸摸牠", name));
        }
    }

    fn confirmed(&mut self, i: usize) {
        let Some(Popup::Confirm { options, .. }) = &self.popup else { return };
        let Some(act) = options.get(i).map(|o| o.1) else { return };
        self.back();
        match act {
            Act::Close { id, drop } => {
                self.dismiss();
                self.out.send(&ToLocal::Close { id, drop });
            }
            Act::Rest { group, not, drop } => self.close_rest(group, not, drop),
            Act::Merge { of, close } => self.merge_now(of, close),
            Act::Review(of) => self.review(of),
            Act::Cancel(job) => {
                self.dismiss();
                self.out.send(&ToLocal::Cancel { job });
            }
            Act::Leave => self.done = true,
            // 後面的單子也不要了
            Act::Drop => self.back(),
            Act::Paste => self.paste(&self.last.clone()),
        }
    }

    fn job_action(&mut self, id: i64, c: char) {
        let (Some(j), Some(Popup::Job(v))) = (self.job(id), &self.popup) else { return };
        if !self.job_keys(j, v).iter().any(|(k, _)| *k == c) {
            return;
        }
        match c {
            'n' => {
                self.out.send(&ToLocal::Release { job: id });
                self.dismiss();
            }
            'v' => self.review(Work::Job(id)),
            'g' => self.show(Popup::give(&self.s, id)),
            'y' => {
                let text = v.result.clone().unwrap_or_default();
                self.copied(text, tr("已複製結果"));
            }
            'c' => {
                let text = trf!("要取消 #{}「{}」嗎？", id, j.title);
                self.over(Popup::confirm(text, tr("取消工作"), Act::Cancel(id)));
            }
            'a' => {
                let at = self.s.approvals.iter().position(|o| o.job == id).unwrap_or(0);
                self.read(at);
                self.tab = Tab::Approve;
                self.dismiss();
            }
            _ => {}
        }
    }

    fn form_step(&mut self, step: Step) {
        match step {
            Step::Stay => {}
            Step::Changed => {
                if let Some(p) = &mut self.popup {
                    p.refresh(&self.s);
                }
            }
            Step::Leave => self.close(),
            Step::Send => {
                let Some(Popup::Form(mut f, want)) = self.popup.take() else { return };
                match self.apply(&f, &want) {
                    Ok(None) => self.back(),
                    Ok(Some(ticket)) => {
                        f.error.clear();
                        self.sent.insert(ticket, Popup::Form(f, want));
                        self.behind.clear();
                    }
                    Err(e) => {
                        f.error = e;
                        self.popup = Some(Popup::Form(f, want));
                    }
                }
            }
        }
    }

    /// 檢查並送出表單。派工會回傳票號，用來等候結果。
    fn apply(&mut self, f: &Form, want: &Want) -> Result<Option<u64>, String> {
        match want {
            Want::Dispatch { channel, to, projects, after, session } => {
                let prompt = f.text(PROMPT);
                let mode = if f.picked(MODE) == 1 { Mode::Edit } else { Mode::Ask };
                let project = projects[f.picked(PROJECT)].clone();
                if prompt.is_empty() {
                    return Err(tr("還沒寫工作內容").into());
                }
                if mode == Mode::Edit && project.is_none() {
                    return Err(tr("要改檔時，請選一個專案").into());
                }
                self.ticket += 1;
                self.out.send(&ToLocal::Dispatch(Draft {
                    ticket: self.ticket,
                    channel: channel.clone(),
                    to: to[f.picked(TO)].clone(),
                    project,
                    mode,
                    prompt,
                    skills: f.ticked(SKILLS),
                    borrow: f.ticked(BORROW),
                    after: after[f.picked(AFTER)],
                    session: *session,
                }));
                self.toast(tr("正在打包…"));
                return Ok(Some(self.ticket));
            }
            Want::Give { job, to } => {
                self.out.send(&ToLocal::Reassign { job: *job, to: to[f.picked(0)].clone() });
            }
            Want::Start { agents, .. } => {
                let (dir, command) = (f.text(FOLDER), f.text(COMMAND));
                sys::folder(&dir, &self.home)?;
                let who: Vec<String> = f.marks(WHO).iter().map(|i| agents[*i].clone()).collect();
                if who.is_empty() && command.is_empty() {
                    return Err(tr("選一個 agent，或在「其他程式」填指令").into());
                }
                let tree = f.picked(COPY) == 1;
                if who.len() > 1 && command.is_empty() || tree {
                    self.toast(tr("正在準備…"));
                }
                let (name, task) = (f.text(NAME), f.text(TASK));
                let start = Start { agents: who, command, dir, name, task, tree, ..Start::default() };
                return Ok(Some(self.begin(start)));
            }
            Want::Tell { id, about } => {
                let text = f.text(0);
                if text.is_empty() {
                    return Err(tr("還沒寫要說什麼").into());
                }
                let head = about.as_ref().map_or_else(String::new, |a| format!("{a}\n"));
                self.tell_agent(*id, format!("{head}{text}"))?;
            }
            Want::Rename(id) => {
                let name = f.text(0);
                if name.is_empty() {
                    return Err(tr("還沒填名稱").into());
                }
                self.out.send(&ToLocal::Rename { id: *id, name });
            }
            Want::Decline(job) => {
                let why = f.text(0);
                let reason = if why.is_empty() { tr("現在不方便").into() } else { why };
                self.out.send(&ToLocal::Decline { job: *job, reason });
            }
            Want::Donate { counts } => {
                let (from, to) = (f.picked(2) as u8, f.picked(3) as u8);
                self.out.send(&ToLocal::SetDonate { on: f.picked(0) == 1, per_week: counts[f.picked(1)], from, to });
                self.toast(tr("已儲存"));
            }
            Want::Project { .. } => {
                let (name, path) = (f.text(1), f.text(2));
                if !good_name(&name) {
                    return Err(tr(NAMES).into());
                }
                sys::repo(&path, &self.home)?;
                self.out.send(&ToLocal::ShareProject(Project { name, path, notes: vec![] }));
            }
            Want::Skills { all, was } => {
                let on = f.ticked(0);
                for name in all.iter().filter(|n| on.contains(n) != was.contains(n)) {
                    self.out.send(&ToLocal::ShareSkill { name: name.clone(), on: on.contains(name) });
                }
            }
            Want::Channel => {
                let channel = f.text(0);
                if !good_name(&channel) {
                    return Err(tr(NAMES).into());
                }
                self.chan.clone_from(&channel);
                self.out.send(&ToLocal::OpenChannel { channel });
            }
        }
        Ok(None)
    }

    pub(super) fn popup_click(&mut self, at: Position, hit: Option<(Rect, Hit)>) {
        let Some((area, hit)) = hit else {
            match &mut self.popup {
                // 點視窗外面就關掉。填到一半的表單、確認和選動物除外
                Some(
                    Popup::Job(_)
                    | Popup::Help(_)
                    | Popup::Link(_)
                    | Popup::Note(_)
                    | Popup::Palette(_)
                    | Popup::Look { first: false, .. },
                ) => {
                    self.back();
                }
                Some(Popup::Form(f, _)) => {
                    f.click(None, area_of(at), at);
                }
                _ => {}
            }
            return;
        };
        match (&mut self.popup, hit) {
            (_, Hit::Close) => self.close(),
            (Some(p), Hit::More) => p.scroll(10),
            (_, Hit::Scroll(l, by)) => self.lists.entry(l).or_default().by(by),
            (Some(Popup::Palette(_)), Hit::Pick(i)) => self.pick_command(i),
            (Some(Popup::Review(_)), Hit::Review(of)) => self.review(of),
            (
                Some(Popup::Review(_)),
                h @ (Hit::File(_) | Hit::Tell(_) | Hit::Merge(_) | Hit::Fix | Hit::Drop | Hit::Seen),
            ) => {
                self.review_action(h);
            }
            (Some(Popup::Form(f, _)), Hit::Form(spot, all)) => {
                let step = f.click(Some(spot), all, at);
                self.form_step(step);
            }
            (Some(Popup::Form(f, _)), Hit::Popup) => {
                f.click(None, area, at);
            }
            (Some(Popup::Confirm { .. }), Hit::Choice(i)) => self.confirmed(i),
            (Some(Popup::Link(url)), Hit::Copy) => {
                let url = url.clone();
                self.copied(url, tr("已複製連結"));
            }
            (Some(Popup::Job(v)), Hit::Job(c)) => {
                let id = v.id;
                self.job_action(id, c);
            }
            (Some(Popup::Pet(p)), Hit::Species(i)) => (p.at, p.part) = (i, 0),
            (Some(Popup::Pet(p)), Hit::Scarf(i)) => (p.scarf, p.part) = (i, 1),
            (Some(Popup::Pet(p)), Hit::PetName) => {
                p.part = 2;
                p.name.click((at.x - area.x).into(), 0);
            }
            (Some(Popup::Pet(_)), Hit::Hatch) => self.hatch(),
            (Some(Popup::Look { .. }), Hit::Hatch) => self.looked(),
            (Some(Popup::Look { at, .. }), Hit::Speak(l)) => {
                *at = 0;
                self.speak(l);
            }
            (Some(Popup::Look { .. }), Hit::Wear(t)) => {
                self.look_at(Theme::ALL.iter().position(|x| *x == t).map_or(0, |i| i + 1));
            }
            _ => {}
        }
    }
}

fn area_of(at: Position) -> Rect {
    Rect::new(at.x, at.y, 1, 1)
}
