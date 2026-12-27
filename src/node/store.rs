//! node 自己記住的事：小動物、捐贈設定、核准紀錄、分享清單。

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::config::PromptVia;
use super::session::Saved;
use crate::lang::tlf;
use crate::proto::{Checked, Donate, Offer, Pet, Project};
use crate::sys;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Data {
    pub pet: Option<Pet>,
    pub donate_on: bool,
    pub per_week: u32,
    pub from: u8,
    pub to: u8,
    /// 接下捐贈池工作的時間，用來計算本週剩餘件數
    pub taken: Vec<i64>,
    pub projects: Vec<Project>,
    /// 公開給同事的 skill
    pub shared: Vec<String>,
    /// 本人核准過的內容。hub 之後要求開始時，必須與這裡的雜湊相同
    pub approved: Vec<(i64, String)>,
    pub checked: Option<Checked>,
    /// 隔離測試時發現這個 CLI 不能從標準輸入讀 prompt
    pub prompt_arg: bool,
    /// 隔離測試時發現要用 HTTP/1.1 才連得上
    pub http1: bool,
    /// 隔離測試時發現這個 CLI 需要一直讀得到登入檔
    pub login_stays: bool,
    /// 還沒收掉的 agent
    pub sessions: Vec<Saved>,
    /// 用過的最大編號。收掉之後不能馬上給別的 agent 用，免得有人對錯對象說話
    pub last: u32,
    /// 曾經連上過 hub
    pub team: bool,
    /// 已經合併過的派工結果
    pub merged: Vec<i64>,
}

pub struct Store {
    path: PathBuf,
    pub data: Data,
}

impl Store {
    pub fn open(path: PathBuf) -> Result<Self> {
        let data = match fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).with_context(|| tlf!("{} 內容不正確", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Data { per_week: 5, from: 19, to: 8, ..Data::default() }
            }
            Err(e) => return Err(e).with_context(|| tlf!("讀不到 {}", path.display())),
        };
        Ok(Self { path, data })
    }

    pub fn save(&self) -> Result<()> {
        let b = serde_json::to_vec_pretty(&self.data)?;
        sys::write_atomic(&self.path, &b).with_context(|| tlf!("無法寫入 {}", self.path.display()))
    }

    pub fn donate(&self, now: i64) -> Donate {
        let d = &self.data;
        let monday = sys::week_start(now);
        let used = d.taken.iter().filter(|t| **t >= monday).count() as u32;
        Donate { on: d.donate_on, per_week: d.per_week, from: d.from, to: d.to, left: d.per_week.saturating_sub(used) }
    }

    pub fn take(&mut self, now: i64) {
        let monday = sys::week_start(now);
        self.data.taken.retain(|t| *t >= monday);
        self.data.taken.push(now);
    }

    pub fn approve(&mut self, o: &Offer) {
        let d = &mut self.data.approved;
        d.retain(|(job, _)| *job != o.job);
        d.push((o.job, digest(o)));
        let extra = d.len().saturating_sub(200);
        d.drain(..extra);
    }

    pub fn is_approved(&self, o: &Offer) -> bool {
        if self.data.approved.contains(&(o.job, digest(o))) {
            return true;
        }
        // 同一件工作的後續步驟與退回，不必再核准
        o.attempt > 1 && self.data.approved.iter().any(|(job, _)| *job == o.job)
    }

    /// 隔離測試通過，而且 CLI 沒有換過版本。
    pub fn verified(&self, agent: &str) -> bool {
        self.data.checked.as_ref().is_some_and(|c| c.passed && c.agent == agent)
    }

    pub fn prompt_via(&self, configured: PromptVia) -> PromptVia {
        if configured == PromptVia::File {
            configured
        } else if self.data.prompt_arg {
            PromptVia::Arg
        } else {
            configured
        }
    }
}

/// 核准的內容。`attempt` 會因為重送而改變，不算在內。
fn digest(o: &Offer) -> String {
    // 理解確認用唯讀、改檔用可寫，仍是同一件工作，核准一次即可
    let same = Offer { attempt: 0, mode: crate::proto::Mode::Ask, ..o.clone() };
    sys::hex(&Sha256::digest(serde_json::to_vec(&same).expect("都能轉成 JSON")))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::proto::Mode;

    pub fn offer() -> Offer {
        Offer {
            job: 1,
            attempt: 1,
            from: "amy".into(),
            pool: false,
            title: "重構".into(),
            repo: Some("uart".into()),
            mode: Mode::Edit,
            prompt: "重構".into(),
            skills: vec![],
            borrow: vec![],
        }
    }

    fn store() -> Store {
        Store { path: "/nonexistent".into(), data: Data { per_week: 3, ..Data::default() } }
    }

    #[test]
    fn approval_covers_exactly_what_was_shown() {
        let mut s = store();
        s.approve(&offer());
        assert!(s.is_approved(&offer()));
        assert!(s.is_approved(&Offer { attempt: 2, ..offer() }), "重送不必再核准");
        assert!(!s.is_approved(&Offer { prompt: "刪掉全部".into(), ..offer() }));
        assert!(!s.is_approved(&Offer { from: "eve".into(), ..offer() }));
        assert!(!s.is_approved(&Offer { job: 2, ..offer() }));
    }

    #[test]
    fn quota_resets_each_week() {
        let mut s = store();
        let now = sys::now();
        let monday = sys::week_start(now);
        s.data.taken = vec![monday - 10, monday, monday + 1];
        assert_eq!(s.donate(now).left, 1);
        s.take(now.max(monday + 2));
        assert_eq!(s.donate(now).left, 0);
        assert!(!s.data.taken.contains(&(monday - 10)));
    }

    #[test]
    fn new_agent_version_needs_a_new_check() {
        let mut s = store();
        s.data.checked = Some(Checked { passed: true, at: 0, agent: "v1".into(), detail: String::new() });
        assert!(s.verified("v1") && !s.verified("v2"));
    }
}
