//! hub 的資料庫。只存訊息、工作卡、進度與設定，不存程式碼、skill 內容或憑證。

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::lang::tlf;
use crate::proto::{Donate, Job, Message, Outcome, Pet, Repo, Said, SkillRef, Usage, UsageRow};

/// 工作在 hub 內部的進度，比看板的四欄更細。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// 等派工者按下一步
    Held,
    /// 要找執行者
    Open,
    /// 已送出請求，等執行者的 node 回覆
    Offered,
    /// 等執行者本人核准
    Approval,
    /// 已同意，等機器空位
    Ready,
    /// 等派工者把內容放進交換區
    Delivering,
    Running,
    /// 理解確認已交回，等派工者確認
    Confirm,
    Done,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub job: Job,
    pub phase: Phase,
    pub attempt: u32,
    /// 目前拿著請求或正在執行的人
    pub with: Option<String>,
    pub prompt: String,
    pub skills: Vec<SkillRef>,
    pub borrow: Vec<String>,
    /// 派工者取回後就清空
    pub outcome: Option<Outcome>,
    pub collected: bool,
    /// 改檔工作是否已做完理解確認
    #[serde(default)]
    pub readback: bool,
    /// 已退回幾輪
    #[serde(default)]
    pub returns: u32,
}

#[derive(Clone, Debug)]
pub struct MemberRow {
    pub pet: Pet,
    pub donate: Donate,
    pub skills: Vec<String>,
    pub pats: u32,
    pub email: String,
}

pub struct Db {
    c: Connection,
}

const SCHEMA: &str = "
CREATE TABLE members(name TEXT PRIMARY KEY, pet TEXT NOT NULL, donate TEXT NOT NULL,
  skills TEXT NOT NULL, pats INTEGER NOT NULL DEFAULT 0, email TEXT NOT NULL DEFAULT '');
CREATE TABLE channels(name TEXT PRIMARY KEY, at INTEGER NOT NULL);
CREATE TABLE messages(id INTEGER PRIMARY KEY AUTOINCREMENT, channel TEXT NOT NULL,
  sender TEXT NOT NULL, said TEXT NOT NULL, text TEXT NOT NULL, at INTEGER NOT NULL);
CREATE INDEX messages_by_channel ON messages(channel, id);
CREATE TABLE jobs(id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT NOT NULL, at INTEGER NOT NULL);
CREATE TABLE progress(job INTEGER NOT NULL, at INTEGER NOT NULL, line TEXT NOT NULL);
CREATE INDEX progress_by_job ON progress(job);
CREATE TABLE repos(name TEXT PRIMARY KEY, members TEXT NOT NULL);
CREATE TABLE usage(email TEXT PRIMARY KEY, used INTEGER NOT NULL, cap INTEGER, at INTEGER NOT NULL);
CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
PRAGMA user_version = 1;
";

fn js<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).expect("都能轉成 JSON")
}

impl Db {
    pub fn open(path: Option<&Path>) -> Result<Self> {
        let mut c = match path {
            Some(p) => Connection::open(p)?,
            None => Connection::open_in_memory()?,
        };
        c.pragma_update(None, "journal_mode", "WAL")?;
        c.pragma_update(None, "synchronous", "NORMAL")?;
        let version: i64 = c.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match version {
            0 => {
                let t = c.transaction()?;
                t.execute_batch(SCHEMA)?;
                t.commit()?;
            }
            1 => {}
            v => anyhow::bail!(tlf!("資料庫版本 {} 比這支程式新，請更新 colla", v)),
        }
        Ok(Self { c })
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self.c.query_row("SELECT value FROM settings WHERE key=?", [key], |r| r.get(0)).optional()?)
    }

    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        self.c.execute("INSERT OR REPLACE INTO settings VALUES(?,?)", [key, value])?;
        Ok(())
    }

    // ---- 成員

    pub fn members(&self) -> Result<BTreeMap<String, MemberRow>> {
        let mut q = self.c.prepare("SELECT name,pet,donate,skills,pats,email FROM members")?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (name, pet, donate, skills, pats, email) = row?;
            out.insert(
                name,
                MemberRow {
                    pet: serde_json::from_str(&pet)?,
                    donate: serde_json::from_str(&donate)?,
                    skills: serde_json::from_str(&skills)?,
                    pats,
                    email,
                },
            );
        }
        Ok(out)
    }

    pub fn save_member(&self, name: &str, m: &MemberRow) -> Result<()> {
        self.c.execute(
            "INSERT OR REPLACE INTO members(name,pet,donate,skills,pats,email) VALUES(?,?,?,?,?,?)",
            params![name, js(&m.pet), js(&m.donate), js(&m.skills), m.pats, m.email],
        )?;
        Ok(())
    }

    pub fn drop_member(&self, name: &str) -> Result<()> {
        self.c.execute("DELETE FROM members WHERE name=?", [name])?;
        Ok(())
    }

    // ---- 頻道與訊息

    pub fn channels(&self) -> Result<Vec<String>> {
        let mut q = self.c.prepare("SELECT name FROM channels ORDER BY at, rowid")?;
        let rows = q.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn add_channel(&self, name: &str, at: i64) -> Result<()> {
        self.c.execute("INSERT OR IGNORE INTO channels VALUES(?,?)", params![name, at])?;
        Ok(())
    }

    pub fn say(&self, channel: &str, from: &str, said: Said, text: &str, at: i64) -> Result<Message> {
        self.c.execute(
            "INSERT INTO messages(channel,sender,said,text,at) VALUES(?,?,?,?,?)",
            params![channel, from, js(&said), text, at],
        )?;
        let id = self.c.last_insert_rowid();
        Ok(Message { id, channel: channel.into(), from: from.into(), said, text: text.into(), at })
    }

    /// 某則訊息之前的訊息，由舊到新。`before` 為 0 代表最新的。
    pub fn history(&self, channel: &str, before: i64, count: usize) -> Result<(Vec<Message>, bool)> {
        let mut q = self
            .c
            .prepare("SELECT id,sender,said,text,at FROM messages WHERE channel=? AND id<? ORDER BY id DESC LIMIT ?")?;
        let before = if before == 0 { i64::MAX } else { before };
        let rows = q.query_map(params![channel, before, count as i64 + 1], |r| {
            Ok(Message {
                id: r.get(0)?,
                channel: channel.into(),
                from: r.get(1)?,
                said: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or(Said::Note),
                text: r.get(3)?,
                at: r.get(4)?,
            })
        })?;
        let mut list: Vec<Message> = rows.collect::<Result<_, _>>()?;
        let more = list.len() > count;
        list.truncate(count);
        list.reverse();
        Ok((list, more))
    }

    // ---- 工作

    pub fn new_job(&self, at: i64) -> Result<i64> {
        self.c.execute("INSERT INTO jobs(body,at) VALUES('',?)", [at])?;
        Ok(self.c.last_insert_rowid())
    }

    pub fn save_job(&self, r: &Record, at: i64) -> Result<()> {
        self.c.execute("UPDATE jobs SET body=?, at=? WHERE id=?", params![js(r), at, r.job.id])?;
        Ok(())
    }

    pub fn jobs(&self) -> Result<BTreeMap<i64, Record>> {
        let mut q = self.c.prepare("SELECT id,body FROM jobs WHERE body<>''")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (id, body) = row?;
            out.insert(id, serde_json::from_str(&body)?);
        }
        Ok(out)
    }

    pub fn log(&self, job: i64, at: i64, line: &str) -> Result<()> {
        self.c.execute("INSERT INTO progress VALUES(?,?,?)", params![job, at, line])?;
        Ok(())
    }

    pub fn log_of(&self, job: i64) -> Result<Vec<(i64, String)>> {
        let mut q = self
            .c
            .prepare("SELECT at,line FROM (SELECT rowid AS n,at,line FROM progress WHERE job=? ORDER BY n DESC LIMIT 400) ORDER BY n")?;
        let rows = q.query_map([job], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    // ---- repo 與用量

    pub fn repos(&self) -> Result<Vec<Repo>> {
        let mut q = self.c.prepare("SELECT name,members FROM repos ORDER BY name")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|row| {
            let (name, members) = row?;
            Ok(Repo { name, members: serde_json::from_str(&members)? })
        })
        .collect()
    }

    pub fn set_repo(&self, name: &str, members: &[String]) -> Result<()> {
        if members.is_empty() {
            self.c.execute("DELETE FROM repos WHERE name=?", [name])?;
        } else {
            self.c.execute("INSERT OR REPLACE INTO repos VALUES(?,?)", params![name, js(&members)])?;
        }
        Ok(())
    }

    pub fn set_usage(&mut self, rows: &[UsageRow], at: i64) -> Result<()> {
        let t = self.c.transaction()?;
        t.execute("DELETE FROM usage", [])?;
        for r in rows {
            t.execute(
                "INSERT OR REPLACE INTO usage VALUES(?,?,?,?)",
                params![r.email.to_lowercase(), r.used, r.limit, at],
            )?;
        }
        t.commit()?;
        Ok(())
    }

    pub fn usage(&self) -> Result<BTreeMap<String, Usage>> {
        let mut q = self.c.prepare("SELECT email,used,cap,at FROM usage")?;
        let rows = q.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, Usage { used: r.get(1)?, limit: r.get(2)?, at: r.get(3)? }))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// 刪除 `before` 之前的訊息，以及已完成的工作與進度。
    pub fn prune(&self, before: i64, done: &[i64]) -> Result<()> {
        self.c.execute("DELETE FROM messages WHERE at<?", [before])?;
        for id in done {
            self.c.execute("DELETE FROM jobs WHERE id=?", [id])?;
            self.c.execute("DELETE FROM progress WHERE job=?", [id])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_pages_backwards() {
        let db = Db::open(None).unwrap();
        db.add_channel("韌體", 0).unwrap();
        for i in 1..=5 {
            db.say("韌體", "amy", Said::Person, &format!("第 {i} 則"), i).unwrap();
        }
        let (last, more) = db.history("韌體", 0, 2).unwrap();
        assert_eq!(last.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["第 4 則", "第 5 則"]);
        assert!(more);
        let (first, more) = db.history("韌體", last[0].id, 10).unwrap();
        assert_eq!(first.len(), 3);
        assert!(!more);
    }

    #[test]
    fn progress_keeps_order() {
        let db = Db::open(None).unwrap();
        for i in 0..3 {
            db.log(7, 100, &i.to_string()).unwrap();
        }
        assert_eq!(db.log_of(7).unwrap().iter().map(|l| l.1.clone()).collect::<Vec<_>>(), ["0", "1", "2"]);
    }
}
