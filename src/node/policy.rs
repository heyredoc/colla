//! 要不要接這件工作。只看自己的設定，不管 hub 怎麼說。

use crate::lang::tl;
use crate::proto::{Donate, Mode, Offer};

#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// 直接執行
    Go,
    /// 等本人核准
    Ask,
    No(String),
}

pub struct Facts {
    /// 隔離測試通過
    pub verified: bool,
    pub allow_unverified: bool,
    pub donate: Donate,
    pub hour: u8,
    /// 手上已經有捐贈池的工作
    pub busy: bool,
}

pub fn decide(o: &Offer, f: &Facts) -> Verdict {
    let no = Verdict::No;
    if o.pool {
        return if !f.verified {
            no(tl("還沒通過隔離測試"))
        } else if !f.donate.open_at(f.hour) {
            no(tl("現在不在開放時段"))
        } else if f.donate.left == 0 {
            no(tl("本週的件數用完了"))
        } else if f.busy {
            no(tl("正在處理另一件"))
        } else {
            Verdict::Go
        };
    }
    // 改檔工作先用唯讀做理解確認，核准仍照改檔處理
    let mode = if crate::handoff::parse(&o.prompt).ok().is_some_and(|b| b.kind == "change") {
        Mode::Edit
    } else {
        o.mode
    };
    match (f.verified, mode) {
        (true, Mode::Ask) => Verdict::Go,
        (true, Mode::Edit) => Verdict::Ask,
        // 還不能確定憑證讀不到，所以唯讀提問也要本人看過
        (false, Mode::Ask) => Verdict::Ask,
        (false, Mode::Edit) if f.allow_unverified => Verdict::Ask,
        (false, Mode::Edit) => no(tl("我還沒通過隔離測試（colla check），目前只接唯讀提問")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::store::tests::offer;

    fn facts() -> Facts {
        let donate = Donate { on: true, per_week: 5, from: 19, to: 8, left: 2 };
        Facts { verified: true, allow_unverified: false, donate, hour: 20, busy: false }
    }

    #[test]
    fn named_jobs() {
        let ask = Offer { mode: Mode::Ask, ..offer() };
        assert_eq!(decide(&ask, &facts()), Verdict::Go);
        assert_eq!(decide(&offer(), &facts()), Verdict::Ask);
        let change = Offer {
            mode: Mode::Ask,
            prompt: "do it\n---\nkind: change\nproject: shelf\nmay_change: [src]\nchecks:\n  - run: echo ok\n    expect: ok\n    proves: [R1]\n---\n## Goal\nx\n## Requirement\n- R1 must x\n".into(),
            ..offer()
        };
        assert_eq!(decide(&change, &facts()), Verdict::Ask, "改檔的理解確認仍要本人核准");
        let raw = Facts { verified: false, ..facts() };
        assert_eq!(decide(&ask, &raw), Verdict::Ask);
        assert!(matches!(decide(&offer(), &raw), Verdict::No(_)));
        let own_risk = Facts { allow_unverified: true, ..raw };
        assert_eq!(decide(&offer(), &own_risk), Verdict::Ask, "自己承擔風險時仍要逐件核准");
    }

    #[test]
    fn pool_jobs_need_every_condition() {
        let o = Offer { pool: true, ..offer() };
        assert_eq!(decide(&o, &facts()), Verdict::Go);
        for bad in [
            Facts { verified: false, allow_unverified: true, ..facts() },
            Facts { hour: 12, ..facts() },
            Facts { busy: true, ..facts() },
            Facts { donate: Donate { left: 0, ..facts().donate }, ..facts() },
            Facts { donate: Donate { on: false, ..facts().donate }, ..facts() },
        ] {
            assert!(matches!(decide(&o, &bad), Verdict::No(_)));
        }
    }
}
