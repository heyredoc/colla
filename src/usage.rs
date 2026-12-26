//! `colla usage-sync`：定時抓 Cursor 用量，只把數字交給 hub。
//!
//! Admin API 的金鑰只有這個程式讀得到，建議用獨立的帳號執行。

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::lang::{tr, trf, why};
use crate::proto::{ToHub, ToNode, UsageRow};
use crate::wire::Client;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    team_member_spend: Vec<Spend>,
    #[serde(default)]
    total_pages: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Spend {
    email: Option<String>,
    #[serde(default)]
    spend_cents: f64,
    /// 全隊共用額度時的總花費
    overall_spend_cents: Option<f64>,
    /// 每人各自額度時，額度內的花費
    included_spend_cents: Option<f64>,
    effective_per_user_limit_dollars: Option<f64>,
}

impl Spend {
    fn row(self) -> Option<UsageRow> {
        let used = self.overall_spend_cents.unwrap_or(self.spend_cents + self.included_spend_cents.unwrap_or(0.0));
        let limit = self.effective_per_user_limit_dollars.filter(|d| *d > 0.0).map(|d| (d * 100.0).round() as i64);
        Some(UsageRow { email: self.email?, used: used.round() as i64, limit })
    }
}

fn fetch(api: &str, key: &str) -> Result<Vec<UsageRow>> {
    use base64::prelude::*;
    let auth = format!("Basic {}", BASE64_STANDARD.encode(format!("{key}:")));
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).build().into();
    let mut out = Vec::new();
    for page in 1..=50 {
        let got: Page = agent
            .post(format!("{}/teams/spend", api.trim_end_matches('/')))
            .header("Authorization", &auth)
            .send_json(serde_json::json!({ "page": page, "pageSize": 100 }))
            .context(tr("Admin API 沒有回應，請確認金鑰與網路"))?
            .body_mut()
            .read_json()
            .context(tr("Admin API 的回應格式不同"))?;
        out.extend(got.team_member_spend.into_iter().filter_map(Spend::row));
        if page >= got.total_pages {
            break;
        }
    }
    Ok(out)
}

fn send(hub: &Path, rows: Vec<UsageRow>) -> Result<usize> {
    let n = rows.len();
    let mut c = Client::new(UnixStream::connect(hub).with_context(|| trf!("連不上 {}", hub.display()))?)?;
    c.send(&ToHub::Usage { rows })?;
    match c.recv::<ToNode>(Duration::from_secs(5))? {
        Some(ToNode::Notice { .. }) => Ok(n),
        _ => anyhow::bail!(tr("hub 沒有接受。請用 --usage-user 指定這個帳號")),
    }
}

pub fn run(hub: &Path, key_file: &Path, api: &str, once: bool) -> Result<()> {
    let key = std::fs::read_to_string(key_file).with_context(|| trf!("讀不到 {}", key_file.display()))?;
    // ring 只需要 C 編譯器就能建置；aws-lc 還需要 cmake
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    loop {
        let done = fetch(api, key.trim()).and_then(|rows| send(hub, rows));
        match &done {
            Ok(n) => println!("{}", trf!("已更新 {} 位成員的用量", n)),
            Err(e) => eprintln!("{}", trf!("更新失敗：{}", why(e))),
        }
        if once {
            return done.map(|_| ());
        }
        // 官方建議每小時最多查詢一次
        std::thread::sleep(Duration::from_secs(3600));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_documented_response() {
        let p: Page = serde_json::from_str(
            r#"{"teamMemberSpend":[
              {"userId":"u","spendCents":1875.5,"overallSpendCents":3200.75,"fastPremiumRequests":980,"name":"Sam",
               "email":"a@b","role":"owner","hardLimitOverrideDollars":0,"monthlyLimitDollars":null,"effectivePerUserLimitDollars":50},
              {"spendCents":100,"includedSpendCents":400,"email":"c@d"},
              {"spendCents":1,"name":"已離職"}],
             "subscriptionCycleStart":1,"totalMembers":3,"totalPages":1}"#,
        )
        .unwrap();
        let rows: Vec<UsageRow> = p.team_member_spend.into_iter().filter_map(Spend::row).collect();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].used, rows[0].limit), (3201, Some(5000)));
        assert_eq!((rows[1].used, rows[1].limit), (500, None));
    }
}
