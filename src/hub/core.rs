//! 看板的規則：誰能派工、派給誰、什麼時候開始、斷線怎麼辦。
//!
//! 這裡不碰網路。輸入是成員送來的訊息，輸出放在 `out`，所以規則都能直接測試。

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;

use super::db::{Db, MemberRow, Phase, Record};
use crate::lang::{clip, list_later, plain, tl, tlf};
use crate::proto::*;

pub struct Rules {
    /// 整台機器同時執行的件數
    pub slots: usize,
    /// 每位執行者同時執行的件數
    pub per_member: usize,
    /// 每件工作最長幾分鐘
    pub minutes: i64,
    pub keep_days: i64,
    pub admins: Vec<String>,
}

impl Default for Rules {
    fn default() -> Self {
        Self { slots: 4, per_member: 2, minutes: 60, keep_days: 90, admins: Vec::new() }
    }
}

/// 捐贈池的執行者斷線多久後，把工作交給別人。
const LOST_SECS: i64 = 60;
/// 婉拒過捐贈池工作的人，多久內不再問他同一件。
const REFUSED_SECS: i64 = 600;
/// 送出請求後，多久沒回覆就當作沒收到。
const OFFER_SECS: i64 = 30;

struct Live {
    mood: Mood,
    doing: String,
    cli: String,
}

pub struct Core {
    db: Db,
    rules: Rules,
    members: BTreeMap<String, MemberRow>,
    live: HashMap<String, Live>,
    jobs: BTreeMap<i64, Record>,
    channels: Vec<String>,
    repos: Vec<Repo>,
    usage: BTreeMap<String, Usage>,
    refused: HashMap<(i64, String), i64>,
    offered: HashMap<i64, i64>,
    gone: HashMap<String, i64>,
    poked: HashMap<(String, String), i64>,
    now: i64,
    hour: u8,
    pruned: i64,
    dept: String,
    /// 示範時，虛構的同事說的話也要能換語言
    pub demo: bool,
    /// 要送給個別成員的訊息
    pub out: Vec<(String, ToNode)>,
    /// 要送給所有人的新訊息
    pub said: Vec<Message>,
    /// 要轉給網頁的互動
    pub pokes: Vec<(String, String, Poke)>,
    /// 狀態有變，需要重送
    pub dirty: bool,
}

pub struct Hello {
    pub pet: Pet,
    pub donate: Donate,
    pub skills: Vec<String>,
    pub cli: String,
    pub running: Vec<(i64, u32)>,
}

impl Core {
    pub fn new(db: Db, rules: Rules, dept: Option<String>) -> Result<Self> {
        if let Some(d) = &dept {
            db.set("dept", d)?;
        }
        if db.channels()?.is_empty() {
            db.add_channel(LOBBY, 0)?;
        }
        let dept = db.setting("dept")?.unwrap_or_else(|| tl("我們部門"));
        let mut core = Self {
            members: db.members()?,
            jobs: db.jobs()?,
            channels: db.channels()?,
            repos: db.repos()?,
            usage: db.usage()?,
            db,
            rules,
            live: HashMap::new(),
            refused: HashMap::new(),
            offered: HashMap::new(),
            gone: HashMap::new(),
            poked: HashMap::new(),
            now: 0,
            hour: 0,
            pruned: 0,
            dept,
            demo: false,
            out: Vec::new(),
            said: Vec::new(),
            pokes: Vec::new(),
            dirty: true,
        };
        // hub 重新啟動後，先給原本的執行者一段時間連回來
        let now = crate::sys::now();
        let with: Vec<String> = core.jobs.values().filter_map(|r| r.with.clone()).collect();
        for name in with {
            core.gone.insert(name, now);
        }
        Ok(core)
    }

    pub fn at(&mut self, now: i64, hour: u8) {
        self.now = now;
        self.hour = hour;
    }

    pub fn is_admin(&self, who: &str) -> bool {
        self.rules.admins.iter().any(|a| a == who)
    }

    fn tell(&mut self, who: &str, msg: ToNode) {
        if self.live.contains_key(who) {
            self.out.push((who.into(), msg));
        }
    }

    fn notice(&mut self, who: &str, text: impl Into<String>) {
        self.tell(who, ToNode::Notice { text: text.into() });
    }

    // ------------------------------------------------------------ 上線與離線

    pub fn join(&mut self, who: &str, h: Hello) -> Result<()> {
        let old = self.members.get(who);
        let row = MemberRow {
            pats: old.map_or(0, |m| m.pats),
            email: old.map_or_else(String::new, |m| m.email.clone()),
            pet: h.pet,
            donate: h.donate,
            skills: h.skills,
        };
        self.db.save_member(who, &row)?;
        self.members.insert(who.into(), row);
        self.live.insert(who.into(), Live { mood: Mood::Idle, doing: String::new(), cli: h.cli });
        self.gone.remove(who);
        self.dirty = true;

        for id in self.ids(|_| true) {
            let r = &self.jobs[&id];
            let (mine, holding) = (r.job.from == who, r.with.as_deref() == Some(who));
            match r.phase {
                Phase::Offered | Phase::Approval if holding => {
                    let offer = self.offer_of(id);
                    self.tell(who, ToNode::Offer(offer));
                }
                Phase::Running if holding => {
                    if h.running.contains(&(id, r.attempt)) {
                        self.edit(id, |r| r.job.label = Label::None)?;
                    } else {
                        self.interrupted(id)?;
                    }
                }
                Phase::Delivering if mine => self.ask_delivery(id),
                Phase::Done if mine && !r.collected && r.outcome.is_some() => self.ask_collect(id),
                Phase::Confirm if mine && r.outcome.is_some() => self.ask_collect_keep(id, true),
                _ => {}
            }
        }
        for (id, attempt) in h.running {
            let valid = self
                .jobs
                .get(&id)
                .is_some_and(|r| r.phase == Phase::Running && r.attempt == attempt && r.with.as_deref() == Some(who));
            if !valid {
                self.tell(who, ToNode::Stop { job: id, attempt });
            }
        }
        self.pump()
    }

    pub fn leave(&mut self, who: &str) -> Result<()> {
        if self.live.remove(who).is_none() {
            return Ok(());
        }
        self.gone.insert(who.into(), self.now);
        self.dirty = true;
        for id in self.ids(|r| r.phase == Phase::Running && r.with.as_deref() == Some(who)) {
            self.edit(id, |r| r.job.label = Label::Lost)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ 成員送來的訊息

    pub fn handle(&mut self, who: &str, msg: ToHub) -> Result<()> {
        match msg {
            ToHub::Hello { .. } | ToHub::Beat | ToHub::WebLink | ToHub::Usage { .. } => {}
            ToHub::Status { mood, doing } => {
                if let Some(l) = self.live.get_mut(who) {
                    l.mood = mood;
                    l.doing = clip(&doing, 60);
                    self.dirty = true;
                }
            }
            ToHub::Pet(pet) => self.edit_member(who, |m| m.pet = pet)?,
            ToHub::Donate(donate) => {
                self.edit_member(who, |m| m.donate = donate)?;
                self.pump()?;
            }
            ToHub::Skills(skills) => self.edit_member(who, |m| m.skills = skills)?,
            ToHub::Cli(cli) => {
                if let Some(l) = self.live.get_mut(who) {
                    l.cli = cli.chars().take(30).collect();
                    self.dirty = true;
                }
            }
            ToHub::Say { channel, text } => {
                let text = self.said_by_person(text.trim());
                if text.is_empty() {
                    return Ok(());
                }
                if text.chars().count() > 4000 {
                    self.notice(who, tl("訊息太長，請分成幾則"));
                } else if !self.channels.contains(&channel) {
                    self.notice(who, tlf!("沒有「{}」這個頻道", channel));
                } else {
                    self.say(&channel, who, Said::Person, &text)?;
                }
            }
            ToHub::OpenChannel { channel } => {
                if !good_name(&channel) {
                    self.notice(who, tl("頻道名稱只能用文字、數字、. _ -，最多 40 個字"));
                } else if !self.channels.contains(&channel) {
                    self.db.add_channel(&channel, self.now)?;
                    self.channels.push(channel.clone());
                    self.say(&channel, who, Said::Note, &tlf!("{} 建立了這個頻道", who))?;
                    self.dirty = true;
                }
            }
            ToHub::History { channel, before } => {
                let (list, more) = self.db.history(&channel, before, 100)?;
                self.tell(who, ToNode::History { channel, list, more });
            }
            ToHub::New { ticket, spec } => {
                let made = self.check(who, &spec);
                let (job, error) = match made {
                    Ok(()) => (Some(self.create(who, spec)?), String::new()),
                    Err(e) => (None, e),
                };
                self.tell(who, ToNode::Ticket { ticket, job, error });
                self.pump()?;
            }
            ToHub::Release { job } => {
                if self.owned(who, job) && self.jobs[&job].phase == Phase::Held {
                    self.edit(job, |r| {
                        r.phase = Phase::Open;
                        r.job.label = Label::None;
                        r.job.note.clear();
                    })?;
                    self.pump()?;
                } else if self.owned(who, job) && self.jobs[&job].phase == Phase::Confirm {
                    self.edit(job, |r| {
                        r.readback = true;
                        r.attempt += 1;
                        r.phase = Phase::Ready;
                        r.job.stage = Stage::Todo;
                        r.job.label = Label::Queued;
                        r.job.note.clear();
                        r.collected = false;
                        r.outcome = None;
                    })?;
                    self.pump()?;
                }
            }
            ToHub::Reassign { job, to } => self.reassign(who, job, to)?,
            ToHub::Cancel { job } => self.cancel(who, job)?,
            ToHub::Return { job, reason } => self.give_back(who, job, &reason)?,
            ToHub::Answer { job, attempt, answer } => self.answered(who, job, attempt, answer)?,
            ToHub::Delivered { job, attempt } => {
                let ok = self
                    .jobs
                    .get(&job)
                    .is_some_and(|r| r.phase == Phase::Delivering && r.attempt == attempt && r.job.from == who);
                if ok {
                    let now = self.now;
                    self.edit(job, |r| {
                        r.phase = Phase::Running;
                        r.job.label = Label::None;
                        r.job.started = Some(now);
                    })?;
                    let offer = self.offer_of(job);
                    let with = self.jobs[&job].with.clone().unwrap_or_default();
                    if self.live.contains_key(&with) {
                        self.tell(&with, ToNode::Start(offer));
                    } else {
                        self.edit(job, |r| r.job.label = Label::Lost)?;
                    }
                }
            }
            ToHub::DeliverFailed { job, attempt, reason } => {
                let ok = self
                    .jobs
                    .get(&job)
                    .is_some_and(|r| r.phase == Phase::Delivering && r.attempt == attempt && r.job.from == who);
                if ok {
                    self.finish(job, Outcome::Failed { reason })?;
                }
            }
            ToHub::Progress { job, attempt, line } => {
                if self.running_by(who, job, attempt) {
                    self.db.log(job, self.now, &clip(&line, 200))?;
                }
            }
            ToHub::Finished { job, attempt, outcome } => {
                if self.running_by(who, job, attempt) {
                    self.finish(job, outcome)?;
                }
            }
            ToHub::Collected { job } => {
                if self.owned(who, job) && self.jobs[&job].phase == Phase::Done {
                    self.edit(job, |r| {
                        r.collected = true;
                        r.outcome = None;
                    })?;
                }
            }
            ToHub::Log { job } => {
                let lines = self.db.log_of(job)?;
                self.tell(who, ToNode::Log { job, lines });
            }
            ToHub::Poke { to, poke } => self.poke(who, &to, poke)?,
            ToHub::AdminRepo { repo, members } => {
                if self.admin_only(who) {
                    if let Some(bad) = members.iter().find(|m| !self.members.contains_key(*m)) {
                        self.notice(who, tlf!("找不到成員 {}，請他先開過一次 colla", bad));
                    } else if !good_name(&repo) {
                        self.notice(who, tl("repo 名稱只能用文字、數字、. _ -"));
                    } else {
                        self.db.set_repo(&repo, &members)?;
                        self.repos = self.db.repos()?;
                        self.dirty = true;
                        let text = if members.is_empty() {
                            tlf!("已移除 repo {}", repo)
                        } else {
                            tlf!("{} 的成員：{}", repo, list_later(&members))
                        };
                        self.notice(who, text);
                        self.pump()?;
                    }
                }
            }
            ToHub::AdminEmail { member, email } => {
                if self.admin_only(who) {
                    if self.members.contains_key(&member) {
                        self.edit_member(&member, |m| m.email = email.to_lowercase())?;
                        self.notice(who, tlf!("{} 的 Cursor 帳號設為 {}", member, email));
                    } else {
                        self.notice(who, tlf!("找不到成員 {}", member));
                    }
                }
            }
            ToHub::AdminRemove { member } => {
                if self.admin_only(who) {
                    if self.live.contains_key(&member) {
                        self.notice(who, tlf!("{} 還在線上，請先把他移出系統群組", member));
                    } else if self.members.remove(&member).is_some() {
                        self.db.drop_member(&member)?;
                        self.dirty = true;
                        self.notice(who, tlf!("已移除 {}", member));
                    }
                }
            }
        }
        Ok(())
    }

    fn admin_only(&mut self, who: &str) -> bool {
        let ok = self.is_admin(who);
        if !ok {
            self.notice(who, tl("只有管理員可以這麼做"));
        }
        ok
    }

    pub fn poke(&mut self, from: &str, to: &str, poke: Poke) -> Result<()> {
        let key = (from.to_string(), to.to_string());
        // 每秒最多一次，避免有人按住不放
        if !self.members.contains_key(to) || self.poked.get(&key).is_some_and(|t| *t >= self.now) {
            return Ok(());
        }
        self.poked.insert(key, self.now);
        if poke == Poke::Pat {
            self.edit_member(to, |m| m.pats = m.pats.saturating_add(1))?;
        }
        if from != to {
            self.tell(to, ToNode::Poked { from: from.into(), poke });
        }
        self.pokes.push((from.into(), to.into(), poke));
        Ok(())
    }

    pub fn set_usage(&mut self, rows: &[UsageRow]) -> Result<()> {
        self.db.set_usage(rows, self.now)?;
        self.usage = self.db.usage()?;
        self.dirty = true;
        Ok(())
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        self.db.setting(key)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.db.set(key, value)
    }

    fn edit_member(&mut self, who: &str, f: impl FnOnce(&mut MemberRow)) -> Result<()> {
        if let Some(m) = self.members.get_mut(who) {
            f(m);
            self.db.save_member(who, m)?;
            self.dirty = true;
        }
        Ok(())
    }

    /// 人寫的文字不能假裝成程式說的話。
    fn said_by_person(&self, text: &str) -> String {
        if self.demo {
            text.into()
        } else {
            plain(text)
        }
    }

    fn say(&mut self, channel: &str, from: &str, said: Said, text: &str) -> Result<()> {
        let m = self.db.say(channel, from, said, text, self.now)?;
        self.said.push(m);
        Ok(())
    }

    // ------------------------------------------------------------ 工作

    fn ids(&self, f: impl Fn(&Record) -> bool) -> Vec<i64> {
        self.jobs.iter().filter(|(_, r)| f(r)).map(|(id, _)| *id).collect()
    }

    fn edit(&mut self, id: i64, f: impl FnOnce(&mut Record)) -> Result<()> {
        let r = self.jobs.get_mut(&id).expect("呼叫前已確認工作存在");
        f(r);
        self.db.save_job(r, self.now)?;
        self.dirty = true;
        Ok(())
    }

    fn owned(&self, who: &str, id: i64) -> bool {
        self.jobs.get(&id).is_some_and(|r| r.job.from == who)
    }

    fn running_by(&self, who: &str, id: i64, attempt: u32) -> bool {
        self.jobs
            .get(&id)
            .is_some_and(|r| r.phase == Phase::Running && r.attempt == attempt && r.with.as_deref() == Some(who))
    }

    fn may_use(&self, who: &str, repo: Option<&str>) -> bool {
        let Some(repo) = repo else { return true };
        self.repos.iter().any(|r| r.name == repo && r.members.iter().any(|m| m == who))
    }

    fn check(&self, who: &str, s: &JobSpec) -> Result<(), String> {
        if s.prompt.trim().is_empty() {
            return Err(tl("請寫下要做什麼"));
        }
        if s.prompt.chars().count() > 20_000 {
            return Err(tl("內容太長，請把細節放在檔案或 skill 裡"));
        }
        let skills = s.skills.len() + s.borrow.len();
        if let Err(e) = crate::handoff::validate(&s.prompt, s.mode, skills) {
            return Err(format!("{e:#}"));
        }
        if !self.channels.contains(&s.channel) {
            return Err(tlf!("沒有「{}」這個頻道", s.channel));
        }
        if let Some(repo) = &s.repo {
            if !self.repos.iter().any(|r| r.name == *repo) {
                return Err(tlf!("{} 還沒登記。請管理員執行：colla admin repo {} 成員…", repo, repo));
            }
            if !self.may_use(who, Some(repo)) {
                return Err(tlf!("你沒有 {} 的權限", repo));
            }
        } else if s.mode == Mode::Edit {
            return Err(tl("改檔的工作要選一個專案"));
        }
        match &s.to {
            Some(to) if to == who => return Err(tl("不能派給自己，直接開一個 agent 就好")),
            Some(to) => {
                let Some(m) = self.members.get(to) else { return Err(tlf!("找不到成員 {}", to)) };
                if !self.may_use(to, s.repo.as_deref()) {
                    return Err(tlf!("{} 沒有 {} 的權限", to, s.repo.as_deref().unwrap_or_default()));
                }
                if let Some(b) = s.borrow.iter().find(|b| !m.skills.contains(b)) {
                    return Err(tlf!("{} 沒有公開 skill「{}」", to, b));
                }
            }
            None if !s.borrow.is_empty() => return Err(tl("捐贈池只能附上自己的 skill")),
            None => {}
        }
        if let Some(a) = s.after {
            if !self.jobs.contains_key(&a) {
                return Err(tlf!("找不到 #{}", a));
            }
        }
        Ok(())
    }

    fn create(&mut self, who: &str, s: JobSpec) -> Result<i64> {
        let id = self.db.new_job(self.now)?;
        let title = self.said_by_person(&title_of(&s.prompt));
        let held = s.after.is_some();
        let names = s.skills.iter().map(|k| k.name.clone()).chain(s.borrow.iter().cloned());
        let job = Job {
            id,
            channel: s.channel.clone(),
            title: title.clone(),
            from: who.into(),
            to: s.to.clone(),
            by: None,
            repo: s.repo,
            mode: s.mode,
            skills: names.collect(),
            stage: Stage::Todo,
            label: if held { Label::Held } else { Label::None },
            note: String::new(),
            after: s.after,
            created: self.now,
            started: None,
            ended: None,
        };
        let rec = Record {
            job,
            phase: if held { Phase::Held } else { Phase::Open },
            attempt: 0,
            with: None,
            prompt: s.prompt,
            skills: s.skills,
            borrow: s.borrow,
            outcome: None,
            collected: false,
            readback: false,
            returns: 0,
        };
        self.db.save_job(&rec, self.now)?;
        self.jobs.insert(id, rec);
        self.dirty = true;
        let text = match s.to {
            None => tlf!("{} 派工給捐贈池：{}（#{}）", who, title, id),
            Some(to) => tlf!("{} 派工給 {} 的 agent：{}（#{}）", who, to, title, id),
        };
        self.say(&s.channel, who, Said::Note, &text)?;
        Ok(id)
    }

    fn offer_of(&self, id: i64) -> Offer {
        let r = &self.jobs[&id];
        Offer {
            job: id,
            attempt: r.attempt,
            from: r.job.from.clone(),
            pool: r.job.to.is_none(),
            title: r.job.title.clone(),
            repo: r.job.repo.clone(),
            mode: if r.job.mode == Mode::Edit && !r.readback { Mode::Ask } else { r.job.mode },
            prompt: r.prompt.clone(),
            skills: r.skills.clone(),
            borrow: r.borrow.clone(),
        }
    }

    fn ask_delivery(&mut self, id: i64) {
        let r = &self.jobs[&id];
        let (from, by) = (r.job.from.clone(), r.with.clone().unwrap_or_default());
        let attempt = r.attempt;
        self.tell(&from, ToNode::Deliver { job: id, attempt, by });
    }

    fn ask_collect(&mut self, id: i64) {
        self.ask_collect_keep(id, false);
    }

    fn ask_collect_keep(&mut self, id: i64, keep: bool) {
        let r = &self.jobs[&id];
        if let Some(outcome) = r.outcome.clone() {
            let msg = ToNode::Collect {
                job: id,
                attempt: r.attempt,
                by: r.job.by.clone().unwrap_or_default(),
                repo: r.job.repo.clone(),
                outcome,
                keep,
            };
            let from = r.job.from.clone();
            self.tell(&from, msg);
        }
    }

    fn give_back(&mut self, who: &str, id: i64, reason: &str) -> Result<()> {
        if !self.owned(who, id) {
            return Ok(());
        }
        let r = &self.jobs[&id];
        if r.phase != Phase::Done || r.job.mode != Mode::Edit {
            self.notice(who, tl("只有已交回的改檔工作可以退回"));
            return Ok(());
        }
        if r.returns >= 2 {
            self.notice(who, tl("退回最多兩輪"));
            return Ok(());
        }
        let reason = if reason.trim().is_empty() { tl("沒有說明原因") } else { reason.trim().to_string() };
        let by = r.job.by.clone();
        self.edit(id, |r| {
            r.returns += 1;
            r.readback = true;
            r.attempt += 1;
            r.phase = Phase::Ready;
            r.with = by.clone();
            r.outcome = None;
            r.collected = false;
            r.prompt = format!("{}\n\n{}", r.prompt.trim(), tlf!("退回第 {} 輪：{}", r.returns, reason));
            r.job.stage = Stage::Todo;
            r.job.label = Label::Queued;
            r.job.note = tlf!("退回：{}", reason);
            r.job.ended = None;
        })?;
        self.pump()
    }

    fn answered(&mut self, who: &str, id: i64, attempt: u32, answer: Answer) -> Result<()> {
        let Some(r) = self.jobs.get(&id) else { return Ok(()) };
        let valid = matches!(r.phase, Phase::Offered | Phase::Approval)
            && r.attempt == attempt
            && r.with.as_deref() == Some(who);
        if !valid {
            self.tell(who, ToNode::Withdrawn { job: id });
            return Ok(());
        }
        let pool = r.job.to.is_none();
        self.offered.remove(&id);
        match answer {
            Answer::Accept => self.edit(id, |r| {
                r.phase = Phase::Ready;
                r.job.stage = Stage::Todo;
                r.job.label = Label::Queued;
                r.job.by = r.with.clone();
                r.job.note.clear();
            })?,
            Answer::Wait if !pool => self.edit(id, |r| {
                r.phase = Phase::Approval;
                r.job.stage = Stage::Approval;
                r.job.label = Label::None;
            })?,
            Answer::Wait => self.refuse(id, who, "")?,
            Answer::Decline(reason) if pool => self.refuse(id, who, &reason)?,
            Answer::Decline(reason) => {
                let reason = if reason.trim().is_empty() { tl("沒有說明原因") } else { reason };
                self.edit(id, |r| {
                    r.phase = Phase::Held;
                    r.with = None;
                    r.job.stage = Stage::Todo;
                    r.job.label = Label::Held;
                    r.job.note = tlf!("{} 婉拒：{}", who, reason);
                })?;
                let (channel, title) = (self.jobs[&id].job.channel.clone(), self.jobs[&id].job.title.clone());
                self.say(&channel, who, Said::Note, &tlf!("{} 婉拒了 #{}「{}」：{}", who, id, title, reason))?;
            }
        }
        self.pump()
    }

    fn refuse(&mut self, id: i64, who: &str, reason: &str) -> Result<()> {
        self.refused.insert((id, who.into()), self.now);
        let reason = reason.to_string();
        self.edit(id, |r| {
            r.phase = Phase::Open;
            r.with = None;
            if !reason.is_empty() {
                r.job.note = reason;
            }
        })
    }

    fn reassign(&mut self, who: &str, id: i64, to: Option<String>) -> Result<()> {
        if !self.owned(who, id) {
            return Ok(());
        }
        let r = &self.jobs[&id];
        if !matches!(r.phase, Phase::Held | Phase::Open | Phase::Offered | Phase::Approval) {
            self.notice(who, tl("這件已經開始了，請先取消"));
            return Ok(());
        }
        let spec = JobSpec {
            channel: r.job.channel.clone(),
            to: to.clone(),
            repo: r.job.repo.clone(),
            mode: r.job.mode,
            prompt: r.prompt.clone(),
            skills: r.skills.clone(),
            borrow: Vec::new(),
            after: None,
        };
        if let Err(e) = self.check(who, &spec) {
            self.notice(who, e);
            return Ok(());
        }
        if let Some(with) = r.with.clone() {
            self.tell(&with, ToNode::Withdrawn { job: id });
        }
        self.offered.remove(&id);
        self.edit(id, |r| {
            r.phase = Phase::Open;
            r.with = None;
            // 借用的 skill 屬於原本的執行者，換人後就不能用
            let borrowed = std::mem::take(&mut r.borrow);
            r.job.skills.retain(|s| !borrowed.contains(s));
            r.job.to = to;
            r.job.stage = Stage::Todo;
            r.job.label = Label::None;
            r.job.note.clear();
        })?;
        self.pump()
    }

    fn cancel(&mut self, who: &str, id: i64) -> Result<()> {
        let Some(r) = self.jobs.get(&id) else { return Ok(()) };
        let with = r.with.clone();
        if r.phase == Phase::Done {
            return Ok(());
        }
        if r.job.from != who && with.as_deref() != Some(who) && !self.is_admin(who) {
            self.notice(who, tl("只有派工者、執行者或管理員可以取消"));
            return Ok(());
        }
        let (phase, attempt) = (r.phase, r.attempt);
        if let Some(with) = &with {
            let msg = match phase {
                Phase::Running => ToNode::Stop { job: id, attempt },
                _ => ToNode::Withdrawn { job: id },
            };
            self.tell(with, msg);
        }
        self.offered.remove(&id);
        let now = self.now;
        self.edit(id, |r| {
            r.phase = Phase::Done;
            r.with = None;
            r.collected = true;
            r.job.stage = Stage::Done;
            r.job.label = Label::Cancelled;
            r.job.note = tlf!("{} 取消", who);
            r.job.ended = Some(now);
        })?;
        self.pump()
    }

    /// 執行者的 node 不見了。捐贈池的工作交給別人，指定的工作就算失敗。
    fn interrupted(&mut self, id: i64) -> Result<()> {
        if self.jobs[&id].job.to.is_some() {
            return self.finish(id, Outcome::Failed { reason: tl("執行者的 node 中斷，工作沒有做完") });
        }
        self.edit(id, |r| {
            r.phase = Phase::Open;
            r.with = None;
            r.job.by = None;
            r.job.started = None;
            r.job.stage = Stage::Todo;
            r.job.label = Label::None;
            r.job.note = tl("執行者斷線，重新排隊");
        })
    }

    fn finish(&mut self, id: i64, outcome: Outcome) -> Result<()> {
        let edit = self.jobs[&id].job.mode == Mode::Edit;
        let readback = self.jobs[&id].readback;
        if edit && !readback {
            if let Outcome::Answered { text } = &outcome {
                let wait = crate::handoff::readback_waiting(text, &self.jobs[&id].prompt);
                let text = text.clone();
                self.edit(id, |r| {
                    r.outcome = Some(Outcome::Answered { text: text.clone() });
                    r.collected = false;
                    if wait {
                        r.phase = Phase::Confirm;
                        r.job.stage = Stage::Approval;
                        r.job.label = Label::Waiting;
                        r.job.note = tl("理解確認已交回，看過之後執行 colla next");
                    } else {
                        r.readback = true;
                        r.attempt += 1;
                        r.phase = Phase::Ready;
                        r.job.stage = Stage::Todo;
                        r.job.label = Label::Queued;
                        r.job.note.clear();
                    }
                })?;
                let job = self.jobs[&id].job.clone();
                let by = job.by.clone().unwrap_or_else(|| job.from.clone());
                self.say(&job.channel, &by, Said::Agent, &format!("#{id} {}\n{text}", job.title))?;
                self.ask_collect_keep(id, true);
                return self.pump();
            }
        }
        let now = self.now;
        let (label, note) = match &outcome {
            Outcome::Answered { .. } => (Label::Answered, String::new()),
            Outcome::Changed { files, .. } => (Label::Review, tlf!("動到 {} 個檔案", files)),
            Outcome::NoChange { .. } => (Label::NoChange, String::new()),
            Outcome::Failed { reason } => (Label::Failed, reason.clone()),
        };
        self.edit(id, |r| {
            r.phase = Phase::Done;
            r.with = None;
            r.job.stage = Stage::Done;
            r.job.label = label;
            r.job.note = note;
            r.job.ended = Some(now);
            r.outcome = Some(outcome.clone());
        })?;
        let job = self.jobs[&id].job.clone();
        let by = job.by.clone().unwrap_or_else(|| job.from.clone());
        let head = format!("#{id} {}", job.title);
        match &outcome {
            Outcome::Answered { text } => {
                self.say(&job.channel, &by, Said::Agent, &format!("{head}\n{text}"))?;
            }
            Outcome::Changed { files, .. } => {
                let text = tlf!("{}：改好了，動到 {} 個檔案，等 {} 檢查", head, files, job.from);
                self.say(&job.channel, &by, Said::Note, &text)?;
            }
            Outcome::NoChange { .. } => {
                self.say(&job.channel, &by, Said::Note, &tlf!("{}：做完了，沒有改動檔案", head))?;
            }
            Outcome::Failed { reason } => {
                self.say(&job.channel, &by, Said::Note, &tlf!("{}：沒有完成，{}", head, reason))?;
            }
        }
        self.ask_collect(id);
        for next in self.ids(|r| r.phase == Phase::Held && r.job.after == Some(id)) {
            self.edit(next, |r| r.job.note = tlf!("#{} 結束了，可以派出", id))?;
        }
        self.pump()
    }

    // ------------------------------------------------------------ 調度

    fn load(&self, who: &str) -> usize {
        self.jobs
            .values()
            .filter(|r| r.with.as_deref() == Some(who))
            .filter(|r| matches!(r.phase, Phase::Delivering | Phase::Running))
            .count()
    }

    /// 往前推進所有能推進的工作。任何狀態改變後都要呼叫。
    fn pump(&mut self) -> Result<()> {
        let mut busy = self.ids(|r| matches!(r.phase, Phase::Delivering | Phase::Running)).len();
        for id in self.ids(|r| r.phase == Phase::Ready) {
            let r = &self.jobs[&id];
            let with = r.with.clone().unwrap_or_default();
            let can = busy < self.rules.slots
                && self.load(&with) < self.rules.per_member
                && self.live.contains_key(&r.job.from);
            if can {
                busy += 1;
                self.edit(id, |r| {
                    r.phase = Phase::Delivering;
                    r.job.stage = Stage::Running;
                    r.job.label = Label::Preparing;
                })?;
                self.ask_delivery(id);
            }
        }
        for id in self.ids(|r| r.phase == Phase::Open) {
            let (to, label) = match self.jobs[&id].job.to.clone() {
                Some(to) if self.live.contains_key(&to) => (Some(to), Label::None),
                Some(_) => (None, Label::Offline),
                None => (self.donor(id), Label::NoOne),
            };
            if let Some(to) = to {
                self.edit(id, |r| {
                    r.attempt += 1;
                    r.phase = Phase::Offered;
                    r.with = Some(to.clone());
                    r.job.label = Label::None;
                })?;
                self.offered.insert(id, self.now);
                let offer = self.offer_of(id);
                self.tell(&to, ToNode::Offer(offer));
            } else if self.jobs[&id].job.label != label {
                self.edit(id, |r| r.job.label = label)?;
            }
        }
        Ok(())
    }

    /// 從捐贈池挑一個人：在線、在開放時段、還有件數、有 repo 權限，而且手上沒有別的捐贈工作。
    fn donor(&self, id: i64) -> Option<String> {
        let job = &self.jobs[&id].job;
        let active = |r: &&Record| {
            r.job.to.is_none() && matches!(r.phase, Phase::Offered | Phase::Ready | Phase::Delivering | Phase::Running)
        };
        // 每位派工者同時只能有一件捐贈工作
        if self.jobs.values().filter(active).any(|r| r.job.from == job.from) {
            return None;
        }
        self.members
            .iter()
            .filter(|(n, m)| {
                **n != job.from
                    && self.live.contains_key(*n)
                    && m.donate.open_at(self.hour)
                    && m.donate.left > 0
                    && self.may_use(n, job.repo.as_deref())
                    && !self.jobs.values().filter(active).any(|r| r.with.as_deref() == Some(n))
                    && self.refused.get(&(id, n.to_string())).is_none_or(|t| self.now - t > REFUSED_SECS)
            })
            .max_by_key(|(_, m)| m.donate.left)
            .map(|(n, _)| n.clone())
    }

    /// 每秒呼叫一次，處理逾時。
    pub fn tick(&mut self) -> Result<()> {
        for id in self.ids(|r| r.phase == Phase::Offered) {
            if self.now - self.offered.get(&id).copied().unwrap_or(0) > OFFER_SECS {
                self.offered.remove(&id);
                let with = self.jobs[&id].with.clone().unwrap_or_default();
                self.refuse(id, &with, "")?;
            }
        }
        for id in self.ids(|r| r.phase == Phase::Running) {
            let r = &self.jobs[&id];
            let with = r.with.clone().unwrap_or_default();
            let away = self.gone.get(&with).map_or(0, |t| self.now - t);
            let ran = self.now - r.job.started.unwrap_or(self.now);
            if r.job.to.is_none() && away > LOST_SECS {
                self.interrupted(id)?;
            } else if ran > (self.rules.minutes + 5) * 60 {
                let attempt = r.attempt;
                self.tell(&with, ToNode::Stop { job: id, attempt });
                self.finish(id, Outcome::Failed { reason: tlf!("超過 {} 分鐘", self.rules.minutes) })?;
            }
        }
        if self.now - self.pruned > 3600 {
            self.pruned = self.now;
            let before = self.now - self.rules.keep_days * 86400;
            let old = self.ids(|r| r.phase == Phase::Done && r.job.ended.unwrap_or(0) < before);
            self.db.prune(before, &old)?;
            self.jobs.retain(|id, _| !old.contains(id));
            self.refused.retain(|_, t| self.now - *t < REFUSED_SECS);
            self.poked.clear();
        }
        self.pump()
    }

    // ------------------------------------------------------------ 給畫面的狀態

    pub fn running(&self) -> usize {
        self.ids(|r| matches!(r.phase, Phase::Delivering | Phase::Running)).len()
    }

    pub fn slots(&self) -> usize {
        self.rules.slots
    }

    pub fn state(&self) -> State {
        let members = self.members.iter().map(|(name, m)| {
            let live = self.live.get(name);
            Member {
                name: name.clone(),
                online: live.is_some(),
                pet: m.pet.clone(),
                mood: live.map_or(Mood::Sleep, |l| l.mood),
                doing: live.map_or_else(String::new, |l| l.doing.clone()),
                donate: m.donate.clone(),
                skills: m.skills.clone(),
                cli: live.map_or_else(String::new, |l| l.cli.clone()),
                pats: m.pats,
            }
        });
        // 未完成的全部顯示，完成的只留最近三天、最多 40 件
        let recent = self.now - 3 * 86400;
        let mut done: Vec<&Record> =
            self.jobs.values().filter(|r| r.phase == Phase::Done && r.job.ended.unwrap_or(0) > recent).collect();
        done.sort_by_key(|r| std::cmp::Reverse(r.job.ended));
        done.truncate(40);
        let open = self.jobs.values().filter(|r| r.phase != Phase::Done);
        let team = self.usage.values().fold(None, |sum: Option<Usage>, u| {
            let s = sum.unwrap_or_default();
            Some(Usage { used: s.used + u.used, limit: None, at: s.at.max(u.at) })
        });
        State {
            dept: self.dept.clone(),
            members: members.collect(),
            jobs: open.chain(done).map(|r| r.job.clone()).collect(),
            channels: self.channels.clone(),
            repos: self.repos.clone(),
            usage: None,
            team_usage: team,
        }
    }

    /// 只有本人看得到自己的用量。
    pub fn usage_of(&self, who: &str) -> Option<Usage> {
        self.usage.get(&self.members.get(who)?.email).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(left: u32) -> Hello {
        Hello {
            cli: String::new(),
            pet: Pet { species: "leopardcat".into(), name: "豆豆".into(), scarf: 0 },
            donate: Donate { on: left > 0, per_week: 5, from: 0, to: 0, left },
            skills: vec!["timing".into()],
            running: vec![],
        }
    }

    fn hub(people: &[(&str, u32)]) -> Core {
        let rules = Rules { slots: 2, admins: vec!["amy".into()], ..Rules::default() };
        let mut c = Core::new(Db::open(None).unwrap(), rules, None).unwrap();
        c.at(1000, 12);
        for (n, left) in people {
            c.join(n, hello(*left)).unwrap();
        }
        let all: Vec<String> = people.iter().map(|p| p.0.to_string()).collect();
        c.handle("amy", ToHub::AdminRepo { repo: "uart".into(), members: all }).unwrap();
        c.out.clear();
        c
    }

    fn spec(to: Option<&str>, mode: Mode) -> JobSpec {
        JobSpec {
            channel: "大廳".into(),
            to: to.map(Into::into),
            repo: Some("uart".into()),
            mode,
            prompt: if mode == Mode::Edit {
                "refactor\n---\nkind: change\nproject: uart\nmay_change: [src]\nchecks:\n  - run: echo ok\n    expect: ok\n    proves: [R1]\n---\n## Goal\nrefactor\n## Requirement\n- R1 must finish\n".into()
            } else {
                "重構 driver".into()
            },
            skills: vec![],
            borrow: vec![],
            after: None,
        }
    }

    fn new(c: &mut Core, who: &str, s: JobSpec) -> i64 {
        c.handle(who, ToHub::New { ticket: 1, spec: s }).unwrap();
        let ticket = c.out.iter().find_map(|(_, m)| match m {
            ToNode::Ticket { job, error, .. } => Some((*job, error.clone())),
            _ => None,
        });
        let (job, error) = ticket.expect("要有回覆");
        job.unwrap_or_else(|| panic!("被拒絕：{error}"))
    }

    fn refused(c: &mut Core, who: &str, s: JobSpec) -> String {
        c.out.clear();
        c.handle(who, ToHub::New { ticket: 1, spec: s }).unwrap();
        match c.out.pop().unwrap().1 {
            ToNode::Ticket { job: None, error, .. } => error,
            m => panic!("應該被拒絕，卻是 {m:?}"),
        }
    }

    /// 取出最後一個送給某人的派工請求。
    fn offer(c: &Core, who: &str) -> Option<Offer> {
        c.out.iter().rev().find_map(|(w, m)| match m {
            ToNode::Offer(o) if w == who => Some(o.clone()),
            _ => None,
        })
    }

    fn answer(c: &mut Core, who: &str, o: &Offer, a: Answer) {
        c.handle(who, ToHub::Answer { job: o.job, attempt: o.attempt, answer: a }).unwrap();
    }

    fn card(c: &Core, id: i64) -> Job {
        c.state().jobs.into_iter().find(|j| j.id == id).unwrap()
    }

    #[test]
    fn named_edit_waits_for_the_owner_then_runs() {
        let mut c = hub(&[("amy", 0), ("ben", 0)]);
        let id = new(&mut c, "amy", spec(Some("ben"), Mode::Edit));
        let o = offer(&c, "ben").unwrap();
        answer(&mut c, "ben", &o, Answer::Wait);
        assert_eq!(card(&c, id).stage, Stage::Approval);
        assert!(!c.out.iter().any(|(_, m)| matches!(m, ToNode::Start(_) | ToNode::Deliver { .. })));

        answer(&mut c, "ben", &o, Answer::Accept);
        assert_eq!(card(&c, id).stage, Stage::Running);
        assert!(matches!(c.out.last(), Some((w, ToNode::Deliver { .. })) if w == "amy"));
        // 只有派工者能交付
        c.handle("ben", ToHub::Delivered { job: id, attempt: o.attempt }).unwrap();
        assert!(!c.out.iter().any(|(_, m)| matches!(m, ToNode::Start(_))));
        c.handle("amy", ToHub::Delivered { job: id, attempt: o.attempt }).unwrap();
        assert!(matches!(c.out.last(), Some((w, ToNode::Start(_))) if w == "ben"));

        c.handle(
            "ben",
            ToHub::Finished {
                job: id,
                attempt: o.attempt,
                outcome: Outcome::Changed { files: 3, text: String::new() },
            },
        )
        .unwrap();
        let j = card(&c, id);
        assert_eq!((j.stage, j.label, j.by.as_deref()), (Stage::Done, Label::Review, Some("ben")));
        assert!(matches!(c.out.last(), Some((w, ToNode::Collect { .. })) if w == "amy"));
    }

    #[test]
    fn declined_job_is_not_sent_again_until_the_requester_acts() {
        let mut c = hub(&[("amy", 0), ("ben", 0), ("cat", 0)]);
        let id = new(&mut c, "amy", spec(Some("ben"), Mode::Edit));
        let o = offer(&c, "ben").unwrap();
        answer(&mut c, "ben", &o, Answer::Decline("今天很忙".into()));
        c.out.clear();
        for t in 0..100 {
            c.at(1001 + t, 12);
            c.tick().unwrap();
        }
        assert!(offer(&c, "ben").is_none());
        let j = card(&c, id);
        assert_eq!((j.stage, j.label), (Stage::Todo, Label::Held));
        assert!(j.note.contains("今天很忙"));
        // 只有派工者能改派
        c.handle("ben", ToHub::Reassign { job: id, to: Some("cat".into()) }).unwrap();
        assert!(offer(&c, "cat").is_none());
        c.handle("amy", ToHub::Reassign { job: id, to: Some("cat".into()) }).unwrap();
        assert!(offer(&c, "cat").is_some());
    }

    #[test]
    fn pool_picks_the_donor_with_most_left_and_one_job_per_requester() {
        let mut c = hub(&[("amy", 5), ("ben", 2), ("cat", 4)]);
        let first = new(&mut c, "amy", spec(None, Mode::Edit));
        let o = offer(&c, "cat").unwrap();
        assert_eq!(o.job, first);
        assert!(offer(&c, "amy").is_none(), "不能派給自己");
        c.out.clear();
        let second = new(&mut c, "amy", spec(None, Mode::Edit));
        assert!(offer(&c, "ben").is_none(), "同一人同時只能有一件捐贈工作");
        assert_eq!(card(&c, second).label, Label::NoOne);
        // 婉拒後換下一位
        answer(&mut c, "cat", &o, Answer::Decline(String::new()));
        assert_eq!(offer(&c, "ben").unwrap().job, first);
    }

    #[test]
    fn pool_respects_hours_quota_and_repo_access() {
        let mut c = hub(&[("amy", 0), ("ben", 3)]);
        c.handle("ben", ToHub::Donate(Donate { on: true, per_week: 5, from: 19, to: 8, left: 3 })).unwrap();
        let id = new(&mut c, "amy", spec(None, Mode::Ask));
        assert!(offer(&c, "ben").is_none());
        c.at(2000, 19);
        c.tick().unwrap();
        assert_eq!(offer(&c, "ben").unwrap().job, id);

        let mut c = hub(&[("amy", 0), ("ben", 3)]);
        c.handle("amy", ToHub::AdminRepo { repo: "uart".into(), members: vec!["amy".into()] }).unwrap();
        new(&mut c, "amy", spec(None, Mode::Ask));
        assert!(offer(&c, "ben").is_none(), "沒有 repo 權限不能接");
    }

    #[test]
    fn stale_answers_and_results_are_ignored() {
        let mut c = hub(&[("amy", 0), ("ben", 3), ("cat", 2)]);
        let id = new(&mut c, "amy", spec(None, Mode::Edit));
        let old = offer(&c, "ben").unwrap();
        answer(&mut c, "ben", &old, Answer::Accept);
        c.handle("amy", ToHub::Delivered { job: id, attempt: old.attempt }).unwrap();
        // ben 斷線超過一分鐘，交給 cat
        c.leave("ben").unwrap();
        assert_eq!(card(&c, id).label, Label::Lost);
        c.at(1062, 12);
        c.tick().unwrap();
        let fresh = offer(&c, "cat").unwrap();
        assert!(fresh.attempt > old.attempt);
        // ben 回來了，要停下舊的工作，結果也不算
        c.out.clear();
        let mut h = hello(3);
        h.running = vec![(id, old.attempt)];
        c.join("ben", h).unwrap();
        assert!(c.out.iter().any(|(w, m)| w == "ben" && matches!(m, ToNode::Stop { .. })));
        c.handle(
            "ben",
            ToHub::Finished { job: id, attempt: old.attempt, outcome: Outcome::NoChange { text: String::new() } },
        )
        .unwrap();
        assert_ne!(card(&c, id).stage, Stage::Done);
    }

    #[test]
    fn named_job_survives_a_reconnect() {
        let mut c = hub(&[("amy", 0), ("ben", 0)]);
        let id = new(&mut c, "amy", spec(Some("ben"), Mode::Ask));
        let o = offer(&c, "ben").unwrap();
        answer(&mut c, "ben", &o, Answer::Accept);
        c.handle("amy", ToHub::Delivered { job: id, attempt: o.attempt }).unwrap();
        c.leave("ben").unwrap();
        c.at(2000, 12);
        c.tick().unwrap();
        assert_eq!(card(&c, id).label, Label::Lost, "指定的工作等他回來");
        let mut h = hello(0);
        h.running = vec![(id, o.attempt)];
        c.join("ben", h).unwrap();
        assert_eq!(card(&c, id).label, Label::None);
        // node 重開、工作不見了，就算失敗
        c.leave("ben").unwrap();
        c.join("ben", hello(0)).unwrap();
        assert_eq!(card(&c, id).label, Label::Failed);
    }

    #[test]
    fn machine_slots_are_respected() {
        let mut c = hub(&[("amy", 0), ("ben", 0), ("cat", 0), ("dan", 0)]);
        let mut ids = vec![];
        for to in ["ben", "cat", "dan"] {
            ids.push(new(&mut c, "amy", spec(Some(to), Mode::Ask)));
            let o = offer(&c, to).unwrap();
            answer(&mut c, to, &o, Answer::Accept);
            c.out.clear();
        }
        assert_eq!(card(&c, ids[1]).stage, Stage::Running);
        assert_eq!((card(&c, ids[2]).stage, card(&c, ids[2]).label), (Stage::Todo, Label::Queued));
        c.handle("amy", ToHub::Cancel { job: ids[0] }).unwrap();
        assert_eq!(card(&c, ids[2]).stage, Stage::Running);
    }

    #[test]
    fn dispatch_rules() {
        let mut c = hub(&[("amy", 0), ("ben", 0)]);
        assert!(refused(&mut c, "amy", spec(Some("amy"), Mode::Ask)).contains("自己"));
        assert!(refused(&mut c, "amy", spec(Some("zoe"), Mode::Ask)).contains("zoe"));
        assert!(refused(&mut c, "amy", JobSpec { repo: None, ..spec(Some("ben"), Mode::Edit) }).contains("專案"));
        assert!(
            refused(&mut c, "amy", JobSpec { repo: Some("x".into()), ..spec(Some("ben"), Mode::Ask) }).contains("登記")
        );
        assert!(refused(&mut c, "amy", JobSpec { borrow: vec!["secret".into()], ..spec(Some("ben"), Mode::Ask) })
            .contains("公開"));
        assert!(
            refused(&mut c, "amy", JobSpec { prompt: "  ".into(), ..spec(Some("ben"), Mode::Ask) }).contains("寫下")
        );
        let ok = JobSpec { borrow: vec!["timing".into()], repo: None, ..spec(Some("ben"), Mode::Ask) };
        new(&mut c, "amy", ok);
    }

    #[test]
    fn next_card_waits_for_a_person() {
        let mut c = hub(&[("amy", 0), ("ben", 0)]);
        let a = new(&mut c, "amy", spec(Some("ben"), Mode::Ask));
        let o = offer(&c, "ben").unwrap();
        c.out.clear();
        let b = new(&mut c, "amy", JobSpec { after: Some(a), ..spec(Some("ben"), Mode::Edit) });
        answer(&mut c, "ben", &o, Answer::Accept);
        c.handle("amy", ToHub::Delivered { job: a, attempt: o.attempt }).unwrap();
        c.handle(
            "ben",
            ToHub::Finished { job: a, attempt: o.attempt, outcome: Outcome::Answered { text: "好".into() } },
        )
        .unwrap();
        assert_eq!(card(&c, b).label, Label::Held);
        assert!(card(&c, b).note.contains("可以派出"));
        assert!(offer(&c, "ben").is_none(), "不會自動派出");
        c.handle("amy", ToHub::Release { job: b }).unwrap();
        assert_eq!(offer(&c, "ben").unwrap().job, b);
    }

    #[test]
    fn usage_is_private_and_admin_actions_are_guarded() {
        let mut c = hub(&[("amy", 0), ("ben", 0)]);
        c.handle("ben", ToHub::AdminEmail { member: "ben".into(), email: "x@y".into() }).unwrap();
        assert!(c.usage_of("ben").is_none());
        for n in ["amy", "ben"] {
            c.handle("amy", ToHub::AdminEmail { member: n.into(), email: format!("{n}@corp") }).unwrap();
        }
        let row = |n: &str, used| UsageRow { email: format!("{n}@corp"), used, limit: Some(6000) };
        c.set_usage(&[row("amy", 1500), row("ben", 4000)]).unwrap();
        assert_eq!(c.usage_of("ben").unwrap().used, 4000);
        let s = c.state();
        assert!(s.usage.is_none(), "共用狀態不能帶個人用量");
        assert_eq!(s.team_usage.unwrap().used, 5500);
    }

    #[test]
    fn pats_count_but_are_rate_limited() {
        let mut c = hub(&[("amy", 0), ("ben", 0)]);
        for _ in 0..5 {
            c.poke("amy", "ben", Poke::Pat).unwrap();
        }
        c.at(1001, 12);
        c.poke("amy", "ben", Poke::Pat).unwrap();
        assert_eq!(c.state().members.iter().find(|m| m.name == "ben").unwrap().pats, 2);
        assert_eq!(c.pokes.len(), 2);
    }
}
