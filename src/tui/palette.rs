//! 指令面板：不用記快捷鍵，打幾個字就找得到要做的事。

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};

use super::mouse::{Go, Hit, List};
use super::text::{pad, width, Input};
use super::theme::Theme;
use super::ui::{bold, chosen, dim, go, hline, pane_mark, plain, put};
use super::{App, Popup, Tab};
use crate::lang::{list, tr, trf};
use crate::proto::*;

pub struct Palette {
    input: Input,
    /// 選到第幾項
    at: usize,
}

/// 一項可以做的事。
struct Item {
    text: String,
    /// 快捷鍵或補充說明
    hint: String,
    /// 也可以用這些字找到
    also: &'static str,
    hit: Hit,
}

impl Palette {
    pub fn new() -> Self {
        Self { input: Input::new("", false), at: 0 }
    }

    pub fn insert(&mut self, s: &str) {
        self.input.insert(s);
        self.at = 0;
    }
}

impl App {
    /// 現在可以做的所有事情，最常用的在最前面。
    fn everything(&self) -> Vec<Item> {
        let mut out: Vec<Item> = Vec::new();
        let p = self.cfg.prefix.to_uppercase();
        let mut add = |text: String, hint: String, also, hit| out.push(Item { text, hint, also, hit });
        let key = |k: &str| format!("Ctrl+{p} {k}");
        add(tr("開工：寫下工作，交給一個或好幾個 agent").into(), key("c"), "start new open agent", Hit::NewSession);
        if self.s.team {
            add(tr("派工：請同事的 agent 幫忙").into(), key("d"), "dispatch ask do coworker", Hit::Dispatch);
        }
        // 等人回答的排在前面
        let mut mine: Vec<&Session> = self.s.sessions.iter().filter(|t| !t.only_usage()).collect();
        mine.sort_by_key(|t| (t.pane != Pane::NeedsYou, t.id));
        for t in &mine {
            let state = format!("{} {}", pane_mark(t.pane).0, t.pane.text());
            add(trf!("看「{}」", t.name), state, "go agent session", Hit::Session(t.id));
        }
        for t in mine.iter().filter(|t| t.changed > 0) {
            let hint = trf!("{} 個檔案", t.changed);
            add(trf!("看改動：{}", t.name), hint, "diff review merge", Hit::Review(Work::Session(t.id)));
        }
        for a in &self.s.agents {
            add(trf!("開 {}", a.name), trf!("在 {}", self.folder), "start new open", Hit::Launch(a.id.clone()));
        }
        for a in self.gauges() {
            let hint = tr("用自己的登入").into();
            add(trf!("看 {} 的剩餘量", a.name), hint, "usage quota limit left credit", Hit::Gauge(a.id.clone()));
        }
        for (i, t) in self.tabs().iter().enumerate() {
            add(trf!("到「{}」", t.text()), key(&(i + 1).to_string()), "go tab", Hit::Tab(*t));
        }
        if self.s.team {
            for o in &self.s.approvals {
                let text = trf!("核准 #{} {}", o.job, o.title);
                add(text, trf!("來自 {}", o.from), "approve", Hit::Go(Go::Approval(o.job)));
            }
            for c in &self.s.hub.channels {
                add(trf!("頻道 #{}", channel_name(c)), String::new(), "channel chat talk", Hit::Channel(c.clone()));
            }
            for j in self.s.hub.jobs.iter().rev().take(30) {
                let hint = format!("{} {}", j.stage.text(), j.from);
                add(trf!("工作 #{} {}", j.id, j.title), hint, "job", Hit::Go(Go::Job(j.id)));
            }
            add(tr("網頁登入連結").into(), key("w"), "web url link browser", Hit::Web);
            add(tr("登記專案，讓同事幫忙時可以帶上它").into(), String::new(), "project repo share", Hit::Project);
            add(tr("公開 skill 給同事使用").into(), String::new(), "skill share", Hit::Skills);
            add(tr("捐出用量").into(), String::new(), "donate quota pool", Hit::Donate);
        }
        add(tr("換一隻動物").into(), String::new(), "pet animal", Hit::Pet);
        if let Some(t) = self.cur.and_then(|id| self.session(id)).filter(|t| self.s.team && !t.only_usage()) {
            let text = trf!("請同事接手「{}」", t.name);
            add(text, tr("額度不夠時").into(), "hand over quota limit", Hit::HandOver(t.id));
        }
        if let Some(id) = self.cur {
            let text =
                if self.wide { tr("縮回 agent 畫面") } else { tr("放大 agent 畫面，收起左邊的清單") };
            add(text.into(), key("z"), "zoom wide full", Hit::Wide);
            add(tr("幫目前的 agent 改名").into(), key(","), "rename name", Hit::Rename);
            add(tr("收掉目前的 agent").into(), key("x"), "close kill", Hit::CloseSession(id));
        }
        // 不管現在是哪種語言，都要找得到怎麼換回來
        add("語言 Language".into(), key("t"), "中文 english 英文 look", Hit::Look);
        let looks: Vec<&str> = Theme::ALL.iter().map(|t| t.name()).collect();
        add(trf!("配色：{}", list(&looks)), key("t"), "theme color dark light 主題 外觀", Hit::Look);
        add(tr("說明").into(), key("?"), "help keys", Hit::Help);
        add(tr("離開，agent 繼續工作").into(), key("q"), "quit exit leave", Hit::Leave);
        out
    }

    fn found(&self, p: &Palette) -> Vec<Item> {
        let words: Vec<String> = p.input.value().to_lowercase().split_whitespace().map(Into::into).collect();
        let fits = |i: &Item| {
            let all = format!("{} {} {}", i.text, i.hint, i.also).to_lowercase();
            words.iter().all(|w| all.contains(w))
        };
        self.everything().into_iter().filter(fits).collect()
    }

    pub(super) fn palette_key(&mut self, k: &KeyEvent) {
        let Some(Popup::Palette(p)) = &self.popup else { return };
        let (at, last) = (p.at, self.found(p).len().saturating_sub(1));
        let Some(Popup::Palette(p)) = &mut self.popup else { return };
        match k.code {
            KeyCode::Esc => self.back(),
            KeyCode::Up => p.at = at.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => p.at = (at + 1).min(last),
            KeyCode::PageUp => p.at = at.saturating_sub(8),
            KeyCode::PageDown => p.at = (at + 8).min(last),
            KeyCode::Enter => self.pick_command(at),
            _ => {
                if p.input.key(k) {
                    p.at = 0;
                }
            }
        }
    }

    pub(super) fn pick_command(&mut self, i: usize) {
        let Some(Popup::Palette(p)) = &self.popup else { return };
        let Some(hit) = self.found(p).into_iter().nth(i).map(|x| x.hit) else { return };
        self.dismiss();
        self.act(hit, Rect::default(), Position::default());
    }

    pub(super) fn palette_window(&mut self, buf: &mut Buffer, all: Rect, p: &mut Palette) -> Option<Position> {
        let items = self.found(p);
        p.at = p.at.min(items.len().saturating_sub(1));
        let h = (self.everything().len() as u16 + 2).min(22).min(all.height.saturating_sub(4));
        let r = self.window(buf, all, 66.min(all.width - 4), h, tr("要做什麼？"), true);
        put(buf, r.x, r.y, ">", 1, go());
        let (text, at) = p.input.layout(usize::from(r.width) - 2, 1);
        put(buf, r.x + 2, r.y, &text[0], r.width - 2, plain());
        if p.input.is_empty() {
            put(buf, r.x + 2, r.y, tr("打幾個字來找，例如 開、diff、頻道"), r.width - 2, dim());
        }
        hline(buf, r.x, r.y + 1, r.width);
        let list = Rect { y: r.y + 2, height: r.height - 2, ..r };
        if items.is_empty() {
            put(buf, r.x + 2, list.y, tr("沒有符合的"), r.width - 2, dim());
        }
        let (y, show) = self.list(buf, list, List::Palette, items.len(), p.at, 1);
        for (dy, i) in show.enumerate() {
            let (x, y) = (&items[i], y + dy as u16);
            // 滑鼠停著的那一項會另外標示，不必同時標兩個
            let style = if i == p.at && self.at.is_none() { chosen() } else { Style::new() };
            let w = width(&x.hint) as u16;
            put(buf, r.x, y, &pad(&format!("  {}", x.text), usize::from(r.width)), r.width, style);
            let from = r.right().saturating_sub(w + 1);
            // 放不下時，先顯示要做的事
            if width(&x.text) as u16 + 4 + w < r.width {
                let hint = if style == chosen() { style } else { bold().add_modifier(Modifier::DIM) };
                put(buf, from, y, &x.hint, w, hint);
            }
            self.hits.push((Rect::new(r.x, y, r.width, 1), Hit::Pick(i)));
        }
        Some(Position::new(r.x + 2 + at.0, r.y))
    }

    pub(super) fn show_palette(&mut self) {
        self.lists.remove(&List::Palette);
        self.show(Popup::Palette(Palette::new()));
    }

    /// 上面的頁籤。還沒加入團隊時，只有自己用得到的。
    pub(super) fn tabs(&self) -> &'static [Tab] {
        if self.s.team {
            &[Tab::Home, Tab::Agent, Tab::Talk, Tab::Board, Tab::Approve, Tab::People]
        } else {
            &[Tab::Home, Tab::Agent, Tab::Join]
        }
    }
}
