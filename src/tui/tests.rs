//! 完全不碰鍵盤的操作測試：在畫面上找到文字、點下去，再看 node 收到什麼。
//! 每一項都在三種視窗大小各跑一次，避免小視窗裡有按鈕點不到。

use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;

use super::*;

const SIZES: [(u16, u16); 3] = [(120, 36), (80, 24), (50, 16)];

/// 同一套測試也用英文跑：`COLLA_TEST_LANG=en cargo test`。
fn language() -> Lang {
    std::env::var("COLLA_TEST_LANG").ok().and_then(|s| Lang::parse(&s)).unwrap_or_default()
}

/// 測試裡寫的是中文。用英文跑的時候，換成畫面上會出現的英文。
fn shown(zh: &str) -> String {
    if lang::now() == Lang::Zh {
        return zh.into();
    }
    for (some, en) in [
        ("下面還有", "More below"),
        ("還有", "more"),
        ("完成 1", "Done 1"),
        ("│   開放", "│   On"),
        ("先回答完再跟它說", "Answer it first"),
        ("改了 2 個檔案，還沒合併", "changed 2 files that are not"),
        ("1 個等你回答", "1 waiting for you"),
        ("1 個在做", "1 working"),
        ("的額度用完了", "is out of quota"),
        ("           有空", "           free"),
        ("已登記專案", "已登記專案"),
        ("對 #大廳", "Message #lobby"),
        ("rev 看", "rev show"),
        ("還沒在 colla 裡", "Nothing copied"),
    ] {
        if let Some(head) = zh.strip_suffix(some) {
            return format!("{head}{en}");
        }
    }
    // 按鈕的框、快捷鍵和選單的箭頭不用翻譯
    for (head, tail) in [("[", "]"), ("[", ""), ("", "]"), ("", " ▼"), ("▲ ", ""), ("▼ ", "")] {
        let Some(core) = zh.strip_prefix(head).and_then(|s| s.strip_suffix(tail)) else { continue };
        if !head.is_empty() || !tail.is_empty() {
            let (key, word) = match core.split_once(' ') {
                Some((k, w)) if k.len() == 1 && head == "[" && lang::find(core).is_none() => (format!("{k} "), w),
                _ => (String::new(), core),
            };
            // 按鈕上的字一定看得到全部
            let word = if head == "[" && tail == "]" { lang::find(word).map(Into::into) } else { None }
                .unwrap_or_else(|| shown(word));
            return format!("{head}{key}{word}{tail}");
        }
    }
    if let Some(s) = lang::find(zh) {
        // 長的句子可能折行或截斷，看開頭就好
        return if s.len() > 24 { s[..24].trim_end().into() } else { s.into() };
    }
    let table = lang::parse(lang::EN_TEXT);
    // 填了參數的句子。只寫到一半的也算，但至少要有三個字相同
    let fits = |key: &str| -> Option<(Vec<String>, bool)> {
        let parts: Vec<&str> = key.split("{}").collect();
        let mut rest = zh.strip_prefix(parts[0])?;
        let mut args = Vec::new();
        for (i, p) in parts.iter().enumerate().skip(1) {
            let last = i + 1 == parts.len();
            let whole = if last { rest.strip_suffix(p).map(str::len) } else { rest.find(p) };
            let Some(at) = whole else {
                let same = |at: &usize| rest[*at..].chars().count() >= 3 && p.starts_with(&rest[*at..]);
                let at = rest.char_indices().map(|c| c.0).find(same)?;
                args.push(shown(&rest[..at]));
                return Some((args, false));
            };
            args.push(shown(&rest[..at]));
            rest = &rest[at + p.len()..];
        }
        rest.is_empty().then_some((args, true))
    };
    let words = |k: &str| k.chars().filter(|c| !"{}".contains(*c)).count();
    let mut keys: Vec<_> = table.iter().filter(|(k, _)| k.contains("{}") && words(k) >= 2).collect();
    keys.sort_by_key(|(k, _)| std::cmp::Reverse(words(k)));
    let mut found: Vec<_> = keys.iter().filter_map(|(k, v)| Some((fits(k)?, v))).collect();
    found.sort_by_key(|((_, whole), _)| !whole);
    if let Some(((args, whole), en)) = found.first() {
        let args: Vec<&dyn std::fmt::Display> = args.iter().map(|a| a as &dyn std::fmt::Display).collect();
        let text = lang::fill(en, &args);
        return if *whole { text } else { text.chars().take(14).collect::<String>().trim_end().into() };
    }
    // 只寫了一句話的開頭
    let start = |s: &str| s.split('{').next().unwrap_or(s).chars().take(12).collect::<String>().trim_end().to_string();
    if zh.chars().count() >= 3 && !zh.is_ascii() {
        if let Some((_, v)) = table.iter().find(|(k, _)| k.starts_with(zh)) {
            return start(v);
        }
    }
    zh.into()
}

struct Rig {
    app: App,
    size: (u16, u16),
    term: Terminal<TestBackend>,
    node: BufReader<UnixStream>,
}

fn member(name: &str, species: &str) -> Member {
    Member {
        name: name.into(),
        online: true,
        pet: Pet { species: species.into(), name: String::new(), scarf: 0 },
        mood: Mood::Idle,
        doing: String::new(),
        donate: Donate::default(),
        skills: vec!["timing-check".into()],
        cli: "OpenCode".into(),
        pats: 0,
    }
}

fn job(id: i64, from: &str, to: &str, stage: Stage, label: Label) -> Job {
    let mut j: Job = serde_json::from_value(serde_json::json!({
        "id": id, "channel": "大廳", "title": format!("第 {id} 件工作"), "from": from, "to": to, "by": null,
        "mode": "edit", "stage": "todo", "label": "none", "repo": "uart-fw", "skills": [], "after": null,
        "created": sys::now(), "started": null, "ended": null, "note": ""
    }))
    .unwrap();
    (j.stage, j.label) = (stage, label);
    j
}

fn offer(id: i64) -> Offer {
    serde_json::from_value(serde_json::json!({
        "job": id, "attempt": 1, "channel": "大廳", "title": format!("第 {id} 件工作"), "from": "amy", "mode": "edit",
        "repo": "uart-fw", "prompt": "把鮑率改成參數。\n".repeat(30), "skills": [], "borrow": [], "pool": false,
        "seconds": 3600
    }))
    .unwrap()
}

fn agent(id: &str, name: &str, resume: &str) -> Agent {
    let usage = if id == "claude" { "/usage" } else { "" }.into();
    Agent { id: id.into(), name: name.into(), command: id.into(), prompt: "arg".into(), resume: resume.into(), usage }
}

fn session(id: u32, name: &str, pane: Pane) -> Session {
    Session {
        id,
        name: name.into(),
        dir: "/tmp".into(),
        agent: agent("claude", "Claude Code", "claude --continue"),
        pane,
        since: sys::now(),
        task: String::new(),
        group: 0,
        tree: None,
        changed: 0,
        counting: false,
        spent: false,
        choices: Vec::new(),
    }
}

/// 真的 Claude Code 問「要不要執行」時的選項。
fn choices() -> Vec<Choice> {
    let one = |key: &str, text: &str, means| Choice { key: key.into(), text: text.into(), means };
    vec![
        one("1", "Yes", Means::Yes),
        one("2", "Yes, and don’t ask again for: make test-uart *", Means::Always),
        one("3", "Yes, and switch to auto mode", Means::Always),
        one("4", "No", Means::No),
    ]
}

/// 在獨立副本裡改了幾個檔案的 agent。
fn changed(id: u32, name: &str, pane: Pane, group: u32) -> Session {
    let tree = Tree {
        root: "/r".into(),
        path: format!("/r--{id}"),
        branch: format!("colla/x-{id}"),
        base: "0".into(),
        onto: "main".into(),
    };
    Session { tree: Some(tree), changed: 2, group, ..session(id, name, pane) }
}

fn local() -> Local {
    let mut s =
        Local { me: "me".into(), linked: true, command: "cursor-agent".into(), ready: true, ..Local::default() };
    s.pet = Some(Pet { species: "owl".into(), name: "布丁".into(), scarf: 2 });
    s.team = true;
    s.agents = vec![
        agent("claude", "Claude Code", "claude --continue"),
        agent("codex", "Codex", "codex resume --last"),
        agent("shell", "終端機", ""),
    ];
    s.hub.dept = "韌體部".into();
    s.hub.channels = vec!["大廳".into(), "uart".into()];
    s.hub.members = vec![member("amy", "capybara"), member("ben", "turtle"), member("me", "owl")];
    s.projects = vec![Project { name: "uart-fw".into(), path: "/home/me/uart-fw".into(), notes: vec![] }];
    s.skills = vec!["misra".into(), "review".into()];
    s
}

/// 測試用的家目錄，裡面有兩個 git repo。
fn home() -> std::path::PathBuf {
    let home = std::env::temp_dir().join("colla-test-home");
    for d in ["work/boot-rom/.git", "spi driver/.git"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    home
}

impl Rig {
    fn new(size: (u16, u16), s: Local) -> Self {
        lang::set(language());
        let (a, b) = UnixStream::pair().unwrap();
        b.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        let mut app = App::new(Out::new(&a).unwrap(), UiConfig::default(), home(), "~/work/boot-rom".into(), s);
        app.area = Rect::new(0, 0, size.0, size.1);
        app.full = true;
        let term = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
        let mut r = Self { app, size, term, node: BufReader::new(b) };
        r.draw();
        r
    }

    fn draw(&mut self) {
        self.app.settle();
        self.app.animate();
        // 測試不等人：略過防止連點誤觸的等待時間
        let past = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
        (self.app.opened, self.app.reading.1) = (past, past);
        // 每次都從空白的畫面開始。測試用的終端機不會像真的一樣清掉寬字的後半格
        self.term = Terminal::new(TestBackend::new(self.size.0, self.size.1)).unwrap();
        self.term.draw(|f| self.app.draw(f)).unwrap();
    }

    fn screen(&self) -> Vec<String> {
        let b = self.term.backend().buffer();
        let row = |y| {
            let (mut s, mut x) = (String::new(), 0);
            while x < b.area.width {
                let c = b[(x, y)].symbol();
                s.push_str(c);
                x += text::width(c).max(1) as u16;
            }
            s
        };
        (0..b.area.height).map(row).collect()
    }

    /// 文字在畫面上的位置，從下面找起。視窗打開時只看視窗裡面。
    fn find(&self, what: &str) -> Option<Position> {
        let what = shown(what);
        let window = self.app.hits.iter().rev().find(|h| h.1 == Hit::Popup).map(|h| h.0);
        let all = self.app.popup.as_ref().and(window);
        self.screen().iter().enumerate().rev().find_map(|(y, s)| {
            s.match_indices(&what)
                .map(|(i, _)| Position::new(text::width(&s[..i]) as u16, y as u16))
                .find(|p| all.is_none_or(|r| r.contains(*p)))
        })
    }

    /// 通知出現的地方：最下面一行，視窗很窄時是上面的分隔線。
    fn notice(&self) -> String {
        let all = self.screen();
        format!("{}\n{}", all[1], all[all.len() - 1])
    }

    #[track_caller]
    fn tab(&mut self, name: &str) {
        let name = &if name == "agent" && lang::now() == Lang::En { "Agent".into() } else { shown(name) };
        let top = &self.screen()[0];
        let x = text::width(top.split(name.as_str()).next().unwrap()) as u16;
        assert!(top.contains(name.as_str()), "上面沒有「{name}」：{top}");
        self.click_at(Position::new(x + 1, 0));
    }

    fn event(&mut self, kind: MouseEventKind, at: Position) {
        self.app.term(Event::Mouse(MouseEvent { kind, column: at.x, row: at.y, modifiers: KeyModifiers::NONE }));
        self.draw();
    }

    fn click_at(&mut self, at: Position) {
        self.event(MouseEventKind::Moved, at);
        self.event(MouseEventKind::Down(MouseButton::Left), at);
        self.event(MouseEventKind::Up(MouseButton::Left), at);
    }

    #[track_caller]
    fn click(&mut self, what: &str) {
        let Some(at) = self.find(what) else {
            panic!("畫面上沒有「{what}」（{}）：\n{}", shown(what), self.screen().join("\n"))
        };
        // 點文字的中間，而不是框線
        self.click_at(Position::new(at.x + text::width(&shown(what)) as u16 / 2, at.y));
    }

    fn sent(&mut self) -> Vec<ToLocal> {
        let mut out = Vec::new();
        while let Ok(Some(m)) = wire::read::<ToLocal>(&mut self.node) {
            out.push(m);
        }
        out
    }

    #[track_caller]
    fn expect(&mut self, what: &str, ok: impl Fn(&ToLocal) -> bool) {
        let got = self.sent();
        assert!(got.iter().any(ok), "沒有送出{what}：{got:?}");
    }
}

#[test]
fn choosing_the_first_pet() {
    for size in SIZES {
        let mut r = Rig::new(size, Local { pet: None, ..local() });
        // 先選語言與配色，換了馬上看得到
        r.click("深綠");
        assert_eq!(r.app.theme, theme::Theme::Green);
        r.expect("告訴 agent 現在的底色", |m| matches!(m, ToLocal::Colors(c) if c.back.starts_with("rgb:0505/")));
        r.click("[下一步]");
        r.click("水豚");
        r.click("就是牠");
        r.expect("選好的動物", |m| matches!(m, ToLocal::SetPet(p) if p.species == "capybara"));
        assert!(r.app.popup.is_none());
    }
}

/// 自己剛做完的事，結果不會馬上被別人的消息蓋掉。
#[test]
fn news_waits_for_the_result_of_my_own_action() {
    let mut r = Rig::new((120, 36), local());
    r.app.toast("合併好了");
    r.app.tell("amy 叫你".into(), None);
    r.draw();
    assert!(r.notice().contains("合併好了"));
    r.app.toast.as_mut().unwrap().at = Instant::now().checked_sub(Duration::from_secs(3)).unwrap();
    r.draw();
    assert!(r.notice().contains("amy 叫你"));
    // 消息和消息之間就照順序，新的蓋掉舊的
    r.app.tell("ben 叫你".into(), None);
    r.draw();
    assert!(r.notice().contains("ben 叫你"));
}

/// 第一次打開：點一下就開始，不用填任何東西。
#[test]
fn one_click_starts_an_agent_right_here() {
    for size in SIZES {
        for team in [true, false] {
            let mut r = Rig::new(size, Local { team, ..local() });
            assert!(r.find("在 ~/work/boot-rom 開工").is_some(), "{}", r.screen().join("\n"));
            r.click("[Codex]");
            r.expect("開工", |m| {
                matches!(m, ToLocal::Start(s) if s.agents == ["codex"] && s.dir == "~/work/boot-rom" && !s.tree
                    && (s.rows, s.cols) == if size.0 >= 80 { (size.1 - 4, size.0 - 26) } else { (size.1 - 5, size.0) })
            });
            // 開好之後直接進去
            r.app.node(ToUi::Started { ticket: 1, ids: vec![1], error: String::new() });
            r.draw();
            assert_eq!((r.app.tab, r.app.cur), (Tab::Agent, Some(1)));
            let s = Local { sessions: vec![session(1, "boot-rom", Pane::Idle)], team, ..local() };
            r.app.node(ToUi::State(Box::new(s)));
            r.draw();
            assert_eq!(r.app.cur, Some(1));
            // 同一個資料夾已經有人在用，下一個就開在獨立副本裡
            r.app.s.sessions[0].dir = r.app.home.join("work/boot-rom").to_string_lossy().into();
            r.app.act(Hit::Launch("claude".into()), Rect::default(), Position::default());
            r.expect("第二個", |m| matches!(m, ToLocal::Start(s) if s.tree));
        }
    }
}

/// 用自己的登入看剩餘量：一個就直接打開，好幾個先選。
#[test]
fn the_usage_left_is_one_click_away() {
    for size in SIZES {
        let mut r = Rig::new(size, local());
        let name = shown("Claude Code 剩餘量");
        let looking = |m: &ToLocal| match m {
            ToLocal::Start(s) => s.agents == ["claude"] && s.usage && !s.tree && s.name == name,
            _ => false,
        };
        r.app.tab = Tab::People;
        r.app.who = r.app.s.hub.members.iter().position(|m| m.name == r.app.s.me).unwrap();
        r.draw();
        r.click("看剩餘量");
        r.expect("看剩餘量", looking);
        // 再看一次：收掉上次那一個，也不算有人在改這個資料夾
        let usage = "/usage".to_string();
        let agent = Agent { usage: usage.clone(), ..agent("claude", "Claude Code", "") };
        let dir = r.app.home.join("work/boot-rom").to_string_lossy().into();
        r.app.s.sessions = vec![Session { agent, task: usage, dir, ..session(7, "Claude Code 剩餘量", Pane::Done) }];
        assert!(!r.app.crowded("~/work/boot-rom"));
        r.app.act(Hit::Gauges, Rect::default(), Position::default());
        let sent = r.sent();
        assert!(matches!(sent[0], ToLocal::Close { id: 7, drop: false }) && looking(&sent[1]), "{sent:?}");
        // 有兩個可以看，就先選要看哪一個
        r.app.s.agents.iter_mut().find(|a| a.id == "codex").unwrap().usage = "/status".into();
        r.app.act(Hit::Gauges, Rect::default(), Position::default());
        r.draw();
        assert!(r.find("看 Codex 的剩餘量").is_some() && r.find("開 Codex").is_none(), "{}", r.screen().join("\n"));
        r.click("看 Codex 的剩餘量");
        r.expect("選了 Codex", |m| matches!(m, ToLocal::Start(s) if s.agents == ["codex"] && s.usage));
    }
}

#[test]
fn the_same_work_goes_to_several_agents() {
    for size in SIZES {
        let mut r = Rig::new(size, local());
        r.click("[開工]");
        assert!(r.find("不開，直接改這個資料夾").is_some());
        for c in "修正 timeout".chars() {
            r.app.term(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)));
        }
        r.draw();
        r.click("Codex");
        assert!(r.find("開，做完再合併回來").is_some(), "兩個 agent 要預設分開");
        r.click("[開始]");
        r.expect(
            "開工",
            |m| matches!(m, ToLocal::Start(s) if s.agents == ["claude", "codex"] && s.task == "修正 timeout" && s.tree),
        );
        // 開不起來時，單子要還給使用者
        r.app.node(ToUi::Started { ticket: 1, ids: vec![], error: "這個 repo 還沒有任何 commit".into() });
        r.draw();
        assert!(r.find("還沒有任何 commit").is_some() && r.find("修正 timeout").is_some());
        // 自己決定過的，不要再自動改
        r.click("開，做完再合併回來");
        r.click("不開，直接改這個資料夾");
        r.click("Codex");
        r.click("Codex");
        assert!(r.find("不開，直接改這個資料夾").is_some());
        // 換到不是 git repo 的資料夾
        r.click("~/work/boot-rom ▼");
        r.click("其他資料夾");
        assert!(r.find("不能開，這個資料夾不在 git repo 裡").is_some());
        r.click("[取消]");
        r.click("[放棄]");
        assert!(r.app.popup.is_none());
        // 直接按 Enter 就開始
        r.click("[開工]");
        r.app.term(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        r.expect("空白的工作", |m| matches!(m, ToLocal::Start(s) if s.agents == ["claude"] && s.task.is_empty()));
        r.app.node(ToUi::Started { ticket: 2, ids: vec![1, 2], error: String::new() });
        assert_eq!(r.app.tab, Tab::Home, "好幾個就在總覽看");
    }
}

#[test]
fn the_overview_answers_agents_directly() {
    for size in SIZES {
        let mut s = local();
        s.sessions = vec![session(1, "driver", Pane::Working), changed(2, "review", Pane::NeedsYou, 0)];
        let mut r = Rig::new(size, s);
        r.app.node(ToUi::Peek { id: 2, cols: 90, lines: vec!["Run \x1b[1mmake test\x1b[m?".into()] });
        r.draw();
        assert!(r.find("1 個等你回答").is_some() && r.find("1 個在做").is_some());
        if r.find("make test").is_none() {
            r.click("▼ 還有");
        }
        assert!(r.find("make test").is_some(), "{}", r.screen().join("\n"));
        r.click("[y]");
        r.expect("回答", |m| matches!(m, ToLocal::Press { id: 2, key: Press::Yes }));
        r.click("make test");
        assert_eq!((r.app.tab, r.app.cur), (Tab::Agent, Some(2)));
        r.tab("總覽");
        r.app.term(Event::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)));
        r.expect("用鍵盤回答", |m| matches!(m, ToLocal::Press { id: 2, key: Press::No }));
        r.app.term(Event::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)));
        r.app.term(Event::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE)));
        assert_eq!(r.app.cur, Some(1));
        r.app.term(Event::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)));
        assert!(!r.sent().iter().any(|m| matches!(m, ToLocal::Press { .. })), "沒有在問的不要亂按");
    }
}

#[test]
fn the_options_on_screen_become_buttons() {
    for size in SIZES {
        let mut s = local();
        s.sessions = vec![Session { choices: choices(), ..changed(2, "review", Pane::NeedsYou, 0) }];
        let mut r = Rig::new(size, s.clone());
        r.tab("總覽");
        // 同意和拒絕一定看得到完整的字，也不會提供 Enter
        r.click("[No]");
        r.expect("拒絕", |m| matches!(m, ToLocal::Choose { id: 2, choice } if choice.key == "4"));
        r.click("[Yes]");
        r.expect("同意", |m| matches!(m, ToLocal::Choose { id: 2, choice } if choice.key == "1"));
        assert!(r.find("[Enter]").is_none());
        if size.0 >= 100 {
            r.click("[2 Yes, and don");
            r.expect("以後不再問", |m| matches!(m, ToLocal::Choose { id: 2, choice } if choice.key == "2"));
        }
        // 進去看完整畫面時也一樣
        r.app.cur = Some(2);
        r.tab("agent");
        r.click("[No]");
        r.expect("在窗格裡拒絕", |m| matches!(m, ToLocal::Choose { id: 2, choice } if choice.key == "4"));
        // 問題剛換的那一瞬間，按下去的不算
        s.sessions[0].choices.truncate(1);
        r.app.node(ToUi::State(Box::new(s)));
        r.draw();
        r.click("[Yes]");
        assert!(!r.sent().iter().any(|m| matches!(m, ToLocal::Choose { .. })), "問題剛出現，還來不及看");
    }
}

#[test]
fn it_says_so_while_still_looking_for_agents() {
    let mut s = local();
    s.agents.clear();
    let mut r = Rig::new(SIZES[0], s);
    assert!(r.find("正在找這台電腦上有哪些 agent").is_some());
    r.app.term(Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)));
    assert!(r.app.popup.is_none());
}

fn a_diff() -> Diff {
    let text = "diff --git a/src/uart.c b/src/uart.c\n@@ -1,2 +1,2 @@\n-#define RTO 32\n+#define RTO 64\n void f();\n\
        diff --git a/README.md b/README.md\n@@ -1 +1,2 @@\n # uart\n+說明\n";
    let file = |p: &str, add, del| Changed { path: p.into(), add, del };
    let files = vec![file("src/uart.c", 1, 1), file("README.md", 1, 0)];
    Diff { files, text: text.into(), onto: Some("main".into()), ..Diff::default() }
}

#[test]
fn looking_at_changes_and_merging() {
    for size in SIZES {
        let mut s = local();
        s.sessions =
            vec![changed(1, "Claude Code：timeout", Pane::Done, 3), changed(2, "Codex：timeout", Pane::Idle, 3)];
        s.sessions[1].agent = agent("codex", "Codex", "");
        let mut r = Rig::new(size, s.clone());
        let one = Work::Session(1);
        r.click("[看改動 2]");
        r.expect("看改動", |m| matches!(m, ToLocal::Diff { of: Work::Session(_) }));
        r.app.review(one);
        r.app.node(ToUi::Diff { of: one, diff: a_diff() });
        r.draw();
        assert!(r.find("+#define RTO 64").is_some(), "{}", r.screen().join("\n"));
        // 點其中一行，就能針對那一行說話
        r.click("+#define RTO 64");
        assert!(r.find("uart.c:1　要它怎麼改？").is_some(), "{}", r.screen().join("\n"));
        r.app.term(Event::Paste("改成參數".into()));
        r.draw();
        r.click("[送出]");
        r.expect(
            "留言",
            |m| matches!(m, ToLocal::Tell { id: 1, text } if text == "src/uart.c:1\n> #define RTO 64\n改成參數"),
        );
        assert!(r.find("+#define RTO 64").is_some(), "說完要回到改動");
        // 另一份
        r.click(" Codex");
        r.expect("另一份", |m| matches!(m, ToLocal::Diff { of } if *of == Work::Session(2)));
        r.click(" Claude Code");
        r.sent();
        r.app.node(ToUi::Diff { of: one, diff: a_diff() });
        r.draw();
        r.click("合併並收掉]");
        r.expect("合併", |m| matches!(m, ToLocal::Merge { of, close: true } if *of == one));
        // 有衝突：留在這裡，可以請它解決
        let clash =
            Merged {
                text: "和 main 有衝突，已經還原".into(), conflicts: vec!["a.c".into()], ..Merged::default()
            };
        r.app.node(ToUi::Merged { of: one, result: clash });
        r.draw();
        assert!(r.find("a.c").is_some());
        r.click("[請 agent 解決]");
        r.expect("請它解決", |m| matches!(m, ToLocal::Tell { id: 1, text } if text.contains("git merge main")));
        assert_eq!(r.app.tab, Tab::Agent);
        // 成功：問另一份要不要收掉
        let ok = Merged { ok: true, text: "2 個檔案合併到 main 了".into(), conflicts: vec![] };
        r.app.node(ToUi::Merged { of: one, result: ok });
        r.draw();
        r.click("[收掉，改動留在 branch]");
        r.expect("收掉另一份", |m| matches!(m, ToLocal::Close { id: 2, drop: false }));
        // 丟掉要先問
        r.app.review(one);
        r.app.node(ToUi::Diff { of: one, diff: a_diff() });
        r.draw();
        r.sent();
        r.click("丟掉]");
        r.click("[不要]");
        assert!(r.find("+#define RTO 64").is_some());
        r.click("丟掉]");
        r.click("[丟掉改動]");
        r.expect("丟掉", |m| matches!(m, ToLocal::Close { id: 1, drop: true }));
    }
}

#[test]
fn reviewing_work_done_in_place() {
    for size in SIZES {
        let mut s = local();
        s.sessions = vec![Session { changed: 2, ..session(1, "driver", Pane::Idle) }];
        let mut r = Rig::new(size, s);
        r.click("[看改動 2]");
        r.app.node(ToUi::Diff { of: Work::Session(1), diff: Diff { onto: None, ..a_diff() } });
        r.draw();
        assert!(r.find("合併").is_none() && r.find("丟掉").is_none(), "沒有副本就沒有東西可以合併");
        r.click("看過了]");
        r.expect("看過了", |m| matches!(m, ToLocal::Seen { id: 1 }));
        assert!(r.app.popup.is_none());
    }
}

/// 額度用完時，兩下就能把做到一半的工作交給同事。
#[test]
fn an_agent_without_quota_is_handed_to_a_coworker() {
    let top = home().join("work/boot-rom");
    for size in SIZES {
        let mut s = local();
        let mut t = changed(4, "timeout", Pane::Idle, 0);
        t.tree.as_mut().unwrap().root = top.to_string_lossy().into();
        t.task = "修 RX timeout".into();
        s.sessions = vec![t.clone()];
        let mut r = Rig::new(size, s.clone());
        s.sessions[0].spent = true;
        r.app.node(ToUi::State(Box::new(s.clone())));
        r.draw();
        assert!(r.notice().contains(&shown("的額度用完了")), "{}", r.screen().join("\n"));
        // 還沒登記過：先帶到登記專案，資料夾已經選好
        r.click("[請同事接手]");
        assert!(r.find("~/work/boot-rom ▼").is_some(), "{}", r.screen().join("\n"));
        r.click("[登記]");
        r.expect("登記", |m| matches!(m, ToLocal::ShareProject(p) if p.name == "boot-rom"));
        s.projects = vec![Project { name: "boot-rom".into(), path: "~/work/boot-rom".into(), notes: vec![] }];
        r.app.node(ToUi::State(Box::new(s)));
        r.draw();
        r.click("[請同事接手]");
        r.click("[派出]");
        r.expect("接手", |m| {
            matches!(m, ToLocal::Dispatch(d) if d.session == Some(4) && d.project.as_deref() == Some("boot-rom")
                && d.to.is_none() && d.mode == Mode::Edit && d.prompt.starts_with("修 RX timeout"))
        });
    }
    // 一個人用的時候沒有同事
    let mut s = Local { team: false, ..local() };
    s.sessions = vec![Session { spent: true, ..changed(4, "timeout", Pane::Idle, 0) }];
    let r = Rig::new((120, 36), s);
    assert!(r.find("額度用完").is_some() && r.find("請同事接手").is_none());
}

#[test]
fn renaming_and_zooming() {
    let mut r = Rig::agent((120, 36), Pane::Idle, "hello");
    let key = |r: &mut Rig, c| {
        r.app.term(Event::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL)));
        r.app.term(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)));
        r.draw();
    };
    key(&mut r, 'z');
    assert!(r.app.pane.width == 120 && r.find("我的 agent").is_none());
    key(&mut r, 'z');
    assert!(r.app.pane.width == 94 && r.find("我的 agent").is_some());
    key(&mut r, ',');
    r.app.term(Event::Paste("-新的".into()));
    r.draw();
    r.click("[改名]");
    r.expect("改名", |m| matches!(m, ToLocal::Rename { id: 1, name } if name == "driver-新的"));
}

#[test]
fn talking_to_an_agent_never_answers_its_question() {
    let mut s = local();
    s.sessions = vec![changed(1, "driver", Pane::NeedsYou, 0)];
    let mut r = Rig::new((120, 36), s);
    r.app.review(Work::Session(1));
    r.app.node(ToUi::Diff { of: Work::Session(1), diff: a_diff() });
    r.draw();
    r.click("對它說]");
    r.app.term(Event::Paste("y".into()));
    r.app.term(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
    r.draw();
    assert!(r.find("先回答完再跟它說").is_some());
    assert!(!r.sent().iter().any(|m| matches!(m, ToLocal::Tell { .. })));
}

#[test]
fn the_palette_finds_everything() {
    for size in SIZES {
        let mut s = local();
        s.sessions = vec![session(1, "driver", Pane::Idle), session(2, "review", Pane::NeedsYou)];
        let mut r = Rig::new(size, s);
        r.click("≡");
        r.app.term(Event::Paste(shown("rev 看")));
        r.draw();
        r.click("看「review」");
        assert_eq!((r.app.tab, r.app.cur, r.app.popup.is_none()), (Tab::Agent, Some(2), true));
        let key = |r: &mut Rig, code| {
            r.app.term(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
            r.draw();
        };
        r.tab("總覽");
        key(&mut r, KeyCode::Char(' '));
        for c in "uart".chars() {
            key(&mut r, KeyCode::Char(c));
        }
        key(&mut r, KeyCode::Enter);
        assert_eq!((r.app.tab, r.app.chan.as_str()), (Tab::Talk, "uart"));
        // 沒有符合的，Enter 不會做事；Esc 關掉
        r.click("≡");
        r.app.term(Event::Paste("zzz".into()));
        key(&mut r, KeyCode::Enter);
        assert!(r.find("沒有符合的").is_some());
        key(&mut r, KeyCode::Esc);
        assert!(r.app.popup.is_none());
    }
}

/// 沒有連上部門時，看不到用不到的東西，也不會顯示成錯誤。
#[test]
fn alone_there_is_nothing_about_the_team() {
    for size in SIZES {
        let mut s = Local { team: false, linked: false, hub: State::default(), ..local() };
        s.sessions = vec![session(1, "driver", Pane::Idle)];
        let mut r = Rig::new(size, s);
        let all = r.screen().join("\n");
        for no in ["斷線", "頻道", "看板", "派工", "網頁"] {
            assert!(!all.contains(no), "不該出現「{no}」：\n{all}");
        }
        r.tab("團隊");
        assert!(r.find("deploy/install.sh").is_some());
        r.app.term(Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE)));
        assert!(r.app.popup.is_none(), "沒有團隊就不能派工");
        // 連上之後自動換成團隊的頁籤
        r.app.node(ToUi::State(Box::new(local())));
        r.draw();
        assert_eq!(r.app.tab, Tab::Talk);
        assert!(r.screen()[0].contains(&shown("看板")));
    }
}

#[test]
fn finished_agents_can_go_on() {
    for size in SIZES {
        let mut r = Rig::agent(size, Pane::Exited, "");
        assert!(r.find("這個 agent 已經結束了").is_some());
        r.click("接續上次]");
        r.expect("接續", |m| matches!(m, ToLocal::Again { id: 1, resume: true }));
        r.click("重新開始]");
        r.expect("重新開始", |m| matches!(m, ToLocal::Again { id: 1, resume: false }));
        r.click("收掉]");
        r.expect("收掉", |m| matches!(m, ToLocal::Close { id: 1, drop: false }));
    }
}

#[test]
fn closing_never_loses_work_by_accident() {
    for size in SIZES {
        let mut s = local();
        s.sessions = vec![changed(4, "driver", Pane::Idle, 0)];
        let mut r = Rig::new(size, s);
        for (button, drop) in [("[收掉，改動留在 branch]", false), ("[丟掉改動]", true)] {
            r.app.ask_close();
            r.draw();
            assert!(r.find("改了 2 個檔案，還沒合併").is_some());
            r.click(button);
            r.expect(button, |m| matches!(m, ToLocal::Close { id: 4, drop: d } if *d == drop));
        }
        r.app.ask_close();
        r.draw();
        r.click("[看改動]");
        r.expect("看改動", |m| matches!(m, ToLocal::Diff { .. }));
    }
}

/// 只有正在看的才算看過；沒在看的時候才需要通知。
#[test]
fn it_knows_what_you_are_looking_at() {
    let mut s = local();
    s.sessions = vec![session(1, "driver", Pane::Working)];
    let mut r = Rig::new((120, 36), s.clone());
    r.app.attend();
    r.expect("總覽的畫面", |m| matches!(m, ToLocal::Peek { on: true }));
    r.tab("agent");
    r.app.attend();
    r.expect("正在看", |m| matches!(m, ToLocal::Look { id: Some(1) }));
    r.app.term(Event::FocusLost);
    r.app.attend();
    r.expect("沒在看", |m| matches!(m, ToLocal::Look { id: None }));
    assert!(!r.app.here());
    s.sessions[0].pane = Pane::Done;
    r.app.node(ToUi::State(Box::new(s)));
    r.draw();
    assert!(r.screen().pop().unwrap().contains(&shown("「driver」做完了")));
    r.app.term(Event::FocusGained);
    assert!(r.app.here());
    // 不會回報焦點的終端機，太久沒動作就當作離開
    r.app.focus = None;
    r.app.touched = Instant::now().checked_sub(Duration::from_secs(90)).unwrap();
    assert!(!r.app.here());
    assert_eq!(notice("a\x1b]b", "xterm-256color", false), "\x1b]9;colla: a]b\x1b\\");
    assert!(notice("x;y", "foot", false).starts_with("\x1b]777;notify;colla;x,y"));
    assert!(notice("x", "tmux-256color", true).starts_with("\x1bPtmux;\x1b\x1b]9;"));
}

#[test]
fn all_copies_done_leads_to_comparing() {
    let mut s = local();
    s.sessions = vec![changed(1, "a", Pane::Done, 5), changed(2, "b", Pane::Working, 5)];
    let mut r = Rig::new((120, 36), s.clone());
    s.sessions[1].pane = Pane::Done;
    r.app.node(ToUi::State(Box::new(s)));
    r.draw();
    r.click("2 份都做完了");
    assert!(matches!(r.app.popup, Some(Popup::Review(_))));
}

#[test]
fn switching_and_closing_agents() {
    for size in SIZES {
        let mut s = local();
        s.sessions = vec![session(1, "driver", Pane::Working), session(2, "review", Pane::NeedsYou)];
        let mut r = Rig::new(size, s);
        r.tab("agent");
        r.click("review");
        assert_eq!(r.app.cur, Some(2));
        let x = r.find("×").expect("看得到關閉鈕");
        r.click_at(x);
        r.click("[不要]");
        assert!(r.app.popup.is_none());
        r.click_at(x);
        r.click("[收掉]");
        r.expect("關掉 agent", |m| matches!(m, ToLocal::Close { id: 2, drop: false }));
    }
}

#[test]
fn dispatching_from_the_form() {
    for size in SIZES {
        let mut r = Rig::new(size, local());
        r.click("[派工]");
        r.click("捐贈池（");
        r.click("ben（在線上）");
        r.click("改檔，結果");
        r.click("唯讀提問，不能改檔");
        r.click("內容");
        r.app.term(Event::Paste("RX timeout 在哪裡設定？".into()));
        r.draw();
        r.click("misra");
        r.click("timing-check");
        r.click("[派出]");
        r.expect("派工", |m| {
            matches!(m, ToLocal::Dispatch(d) if d.to.as_deref() == Some("ben") && d.mode == Mode::Ask
                && d.prompt.contains("RX timeout") && d.skills == ["misra"] && d.borrow == ["timing-check"])
        });
        // 沒寫內容就直接關掉；寫了要先問，而且回得去
        r.click("[派工]");
        r.click("[取消]");
        assert!(r.app.popup.is_none());
        r.click("[派工]");
        r.click("內容");
        r.app.term(Event::Paste("寫到一半".into()));
        r.draw();
        r.click("[×]");
        r.click("[繼續寫]");
        assert!(r.find("寫到一半").is_some());
        r.click("[取消]");
        r.click("[放棄]");
        assert!(r.app.popup.is_none());
    }
}

#[test]
fn chatting() {
    for size in SIZES {
        let mut s = local();
        s.hub.jobs = vec![job(18, "amy", "ben", Stage::Running, Label::None)];
        let mut r = Rig::new(size, s);
        r.tab("頻道");
        let say = |id, from: &str, said, text: &str| Message {
            id,
            channel: "大廳".into(),
            from: from.into(),
            at: sys::now(),
            said,
            text: text.into(),
        };
        let list = vec![say(1, "amy", Said::Person, "早安"), say(2, "amy", Said::Note, "amy 派出 #18")];
        r.app.node(ToUi::History { channel: "大廳".into(), list, more: false });
        r.draw();
        r.click("#18");
        assert_eq!(r.app.popup.as_ref().and_then(Popup::job), Some(18));
        r.click("[關閉]");
        // 點名字會加到輸入框
        let y = r.find("早安").unwrap().y - 1;
        let x = text::width(r.screen()[y as usize].split("amy").next().unwrap()) as u16;
        r.click_at(Position::new(x, y));
        assert_eq!(r.app.input.value(), "@amy ");
        r.click("[送出]");
        r.expect("訊息", |m| matches!(m, ToLocal::Say { channel, text } if channel == "大廳" && text == "@amy"));
        r.click("#uart");
        assert_eq!(r.app.chan, "uart");
        let new = r.find("+ 新頻道").or_else(|| r.find("[+]")).unwrap();
        r.click_at(Position::new(new.x + 1, new.y));
        r.app.term(Event::Paste("bring-up".into()));
        r.draw();
        r.click("[建立]");
        r.expect("建立頻道", |m| matches!(m, ToLocal::OpenChannel { channel } if channel == "bring-up"));
    }
}

#[test]
fn reading_and_cancelling_a_job() {
    for size in SIZES {
        let mut s = local();
        s.hub.jobs = (1..=30).map(|i| job(i, "me", "amy", Stage::Todo, Label::Held)).collect();
        s.hub.jobs.push(job(99, "amy", "ben", Stage::Done, Label::Answered));
        let mut r = Rig::new(size, s);
        r.tab("看板");
        r.click("#1 第");
        r.click("[n 現在派出]");
        r.expect("派出", |m| matches!(m, ToLocal::Release { job: 1 }));
        // 往下翻到後面的工作
        for _ in 0..20 {
            if r.find("▼ 還有").is_some() {
                r.click("▼ 還有");
            }
        }
        r.click("#30 第");
        r.click("[g 改派]");
        r.click("捐贈池（");
        r.click("amy（在線上）");
        r.click("[改派]");
        r.expect("改派", |m| matches!(m, ToLocal::Reassign { job: 30, to } if to.as_deref() == Some("amy")));
        r.click("#30 第");
        r.click("[c 取消]");
        r.click("[不要]");
        r.click("[c 取消]");
        r.click("[取消工作]");
        r.expect("取消", |m| matches!(m, ToLocal::Cancel { job: 30 }));
        r.click("▲ 還有");
        r.click("完成 1");
        r.click("#99 第");
        assert!(r.find("複製結果]").is_none(), "還沒收到結果");
        // 答案比畫面長，也能整份複製
        let text = (1..=60).map(|i| format!("第 {i} 行")).collect::<Vec<_>>().join("\n");
        r.app.node(ToUi::Result { job: 99, text: text.clone() });
        r.draw();
        r.click("[y 複製結果]");
        assert_eq!(r.app.clip.take(), Some(text));
        r.click("[關閉]");
    }
}

#[test]
fn approving_and_declining() {
    for size in SIZES {
        let mut s = local();
        s.approvals = vec![offer(5), offer(6)];
        let mut r = Rig::new(size, s);
        r.tab("核准");
        r.click("#6");
        assert_eq!(r.app.pick, 1);
        while r.find("[下面還有").is_some() {
            assert!(r.app.pick_back < 500);
            r.click("[下面還有");
        }
        assert!(r.app.pick_back > 0, "要能捲到最後");
        r.click("[a 同意]");
        r.expect("同意", |m| matches!(m, ToLocal::Approve { job: 6 }));
        r.click("#5");
        r.click("[r 婉拒]");
        r.click("[婉拒]");
        r.expect("婉拒", |m| matches!(m, ToLocal::Decline { job: 5, .. }));
    }
}

#[test]
fn people_and_my_own_settings() {
    for size in SIZES {
        let mut r = Rig::new(size, local());
        r.tab("大家");
        let row = |r: &Rig, n: &str| r.find(&format!("{n}  ")).unwrap_or_else(|| panic!("沒有 {n}"));
        let at = row(&r, "ben");
        r.click_at(at);
        for (b, p) in [("摸摸]", Poke::Pat), ("點心]", Poke::Snack), ("招呼]", Poke::Wave)] {
            r.click(b);
            r.expect(b, |m| matches!(m, ToLocal::Poke { to, poke } if to == "ben" && *poke == p));
        }
        r.click("問他的 agent]");
        assert!(r.find("ben（在線上）").is_some(), "派工單要填好對象");
        r.click("[取消]");
        r.click("派工給他]");
        r.click("[取消]");

        let at = row(&r, "me");
        r.click_at(at);
        r.click("換動物]");
        r.click("石虎");
        r.click("[就是牠]");
        r.expect("換動物", |m| matches!(m, ToLocal::SetPet(p) if p.species == "leopardcat" && p.name == "布丁"));
        r.click("捐出用量]");
        r.click("不開放 ▼");
        r.click("│   開放");
        r.click("1 件 ▼");
        r.click("5 件");
        r.click("[儲存]");
        r.expect("捐出用量", |m| matches!(m, ToLocal::SetDonate { on: true, per_week: 5, .. }));
        r.click("公開 skill]");
        r.click("review");
        r.click("[儲存]");
        r.expect("公開 skill", |m| matches!(m, ToLocal::ShareSkill { name, on: true } if name == "review"));
        r.click("登記專案]");
        r.click("~/spi driver ▼");
        r.click("其他資料夾");
        r.click("[登記]");
        assert!(r.find("名稱只能用").is_some(), "沒填名稱時要留在表單");
        r.click("其他資料夾 ▼");
        r.click("~/spi driver");
        r.click("[登記]");
        r.expect(
            "登記專案",
            |m| matches!(m, ToLocal::ShareProject(p) if p.name == "spi-driver" && p.path == "~/spi driver"),
        );
    }
}

#[test]
fn web_link_help_and_leaving() {
    for size in SIZES {
        let mut r = Rig::new(size, local());
        if size.0 >= 64 {
            r.click("[網頁]");
        } else {
            // 很窄的時候從指令面板找
            r.click("≡");
            r.app.term(Event::Paste(shown("網頁")));
            r.draw();
            r.click("網頁登入連結");
        }
        r.expect("登入連結", |m| matches!(m, ToLocal::WebLink));
        r.app.node(ToUi::WebLink { url: "https://dept:8443/in/abc".into() });
        assert_eq!(r.app.clip.take().as_deref(), Some("https://dept:8443/in/abc"));
        r.draw();
        r.click("[再複製一次]");
        assert!(r.app.clip.take().is_some());
        r.click("[關閉]");
        r.click("[說明]");
        for _ in 0..50 {
            if r.find("▼ 還有").is_some() {
                r.click("▼ 還有");
            }
        }
        assert!(r.find("建立頻道").is_some(), "說明要能看到最後");
        r.click("[關閉]");
        r.click("[離開]");
        r.click("[不要]");
        assert!(!r.app.done);
        r.click("[離開]");
        r.click("[離開]");
        assert!(r.app.done);
    }
}

#[test]
fn notices_lead_to_what_they_talk_about() {
    for size in SIZES {
        let mut r = Rig::new(size, local());
        let mut s = local();
        s.approvals = vec![offer(7)];
        r.app.node(ToUi::State(Box::new(s)));
        r.draw();
        r.click("amy 想請你幫忙");
        assert_eq!((r.app.tab, r.app.reading.0), (Tab::Approve, 7));
        // 放不下的通知，點開看全文
        let long = "已登記專案。要派工給別人，還需要管理員執行：colla admin repo spi-driver-for-the-new-board amy ben cathy dylan 最後";
        r.app.node(ToUi::Notice { text: long.into() });
        r.draw();
        r.click("已登記專案");
        assert!(r.find("最後").is_some());
        r.click("[關閉]");
        assert!(r.app.popup.is_none());
    }
}

#[test]
fn a_double_click_does_not_press_the_new_window() {
    let mut s = local();
    s.hub.jobs = vec![job(1, "me", "amy", Stage::Todo, Label::Held)];
    let mut r = Rig::new((120, 36), s);
    r.tab("看板");
    let at = r.find("#1 第").unwrap();
    let down = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: at.x,
        row: at.y,
        modifiers: KeyModifiers::NONE,
    };
    r.app.term(Event::Mouse(down));
    r.app.settle();
    r.term.draw(|f| r.app.draw(f)).unwrap();
    // 第二下落在視窗外面，但不應該馬上把它關掉
    r.app.term(Event::Mouse(down));
    assert!(r.app.popup.is_some());
}

#[test]
fn dragging_copies_text() {
    for size in SIZES {
        let mut r = Rig::new(size, local());
        r.tab("頻道");
        let text = "這是一段很長的訊息，會在畫面上折成好幾行，複製之後要接回同一行。".repeat(4);
        let list = vec![
            Message {
                id: 1,
                channel: "大廳".into(),
                from: "amy".into(),
                at: sys::now(),
                said: Said::Agent,
                text: text.clone(),
            },
            Message {
                id: 2,
                channel: "大廳".into(),
                from: "ben".into(),
                at: sys::now(),
                said: Said::Person,
                text: "結尾".into(),
            },
        ];
        r.app.node(ToUi::History { channel: "大廳".into(), list, more: false });
        r.draw();
        let (from, to) = (r.find("│ 這是").unwrap(), r.find("結尾").unwrap());
        // 先拖到訊息的最後一行，也就是 ben 名字的上一列
        let end = Position::new(size.0 - 1, to.y - 2);
        r.event(MouseEventKind::Down(MouseButton::Left), from);
        r.event(MouseEventKind::Drag(MouseButton::Left), end);
        assert!(r.app.clip.is_none(), "放開之前不要複製");
        r.event(MouseEventKind::Up(MouseButton::Left), end);
        assert_eq!(r.app.clip.take().unwrap(), text, "{size:?}");
        // 只是點一下不算選取
        r.click_at(to);
        assert!(r.app.clip.is_none());
    }
}

#[test]
fn dragging_from_a_link_selects_instead_of_opening_it() {
    let mut s = local();
    s.hub.jobs = vec![job(18, "amy", "ben", Stage::Running, Label::None)];
    let mut r = Rig::new((120, 36), s);
    let m = Message {
        id: 1,
        channel: "大廳".into(),
        from: "amy".into(),
        at: sys::now(),
        said: Said::Person,
        text: "#18 跑很久了".into(),
    };
    r.tab("頻道");
    r.app.node(ToUi::History { channel: "大廳".into(), list: vec![m], more: false });
    r.draw();
    let at = r.find("#18").unwrap();
    let end = Position::new(at.x + 4, at.y);
    r.event(MouseEventKind::Down(MouseButton::Left), at);
    r.event(MouseEventKind::Drag(MouseButton::Left), end);
    r.event(MouseEventKind::Up(MouseButton::Left), end);
    assert_eq!(r.app.clip.take().as_deref(), Some("#18 跑"));
    assert!(r.app.popup.is_none());
    r.click_at(at);
    assert_eq!(r.app.popup.as_ref().and_then(Popup::job), Some(18));
}

#[test]
fn the_pane_gets_the_mouse_only_when_it_asks() {
    let mut s = local();
    s.sessions = vec![session(1, "driver", Pane::Idle)];
    let mut r = Rig::new((120, 36), s);
    r.tab("agent");
    r.app.fit();
    let (rows, cols) = (r.app.pane.height, r.app.pane.width);
    let screen = |data: &str| ToUi::Screen { id: 1, rows, cols, back: 0, data: data.into() };
    r.app.node(screen("hello 韌體"));
    r.draw();
    r.sent();
    // 程式沒有要滑鼠：拖曳是選字
    let at = r.find("hello").unwrap();
    r.event(MouseEventKind::Down(MouseButton::Left), at);
    r.event(MouseEventKind::Drag(MouseButton::Left), Position::new(at.x + 9, at.y));
    r.event(MouseEventKind::Up(MouseButton::Left), Position::new(at.x + 9, at.y));
    assert_eq!(r.app.clip.take().as_deref(), Some("hello 韌體"));
    assert!(!r.sent().iter().any(|m| matches!(m, ToLocal::Input { .. })));
    // 程式要滑鼠：原樣轉過去，拖到窗格外放開也要通知
    r.app.node(screen("\x1b[?1002h\x1b[?1006hhello"));
    r.draw();
    r.event(MouseEventKind::Down(MouseButton::Left), at);
    r.event(MouseEventKind::Up(MouseButton::Left), Position::new(2, at.y));
    let got: Vec<String> = r
        .sent()
        .into_iter()
        .filter_map(|m| match m {
            ToLocal::Input { data, .. } => Some(String::from_utf8(BASE64_STANDARD.decode(data).unwrap()).unwrap()),
            _ => None,
        })
        .collect();
    assert_eq!(got, ["\x1b[<0;1;1M", "\x1b[<0;1;1m"]);
}

/// 人多、頻道多、件數多的時候，每一個都點得到，而且點選時清單不會跳動。
#[test]
fn long_lists_reach_every_item_without_jumping() {
    for size in SIZES {
        let mut s = local();
        s.hub.members = (0..40).map(|i| member(&format!("m{i:02}"), "owl")).collect();
        s.hub.members.push(member("me", "owl"));
        s.hub.channels = (0..40).map(|i| format!("c{i:02}")).collect();
        s.approvals = (100..130).map(offer).collect();
        s.sessions = (0..40).map(|i| session(i, &format!("s{i:02}"), Pane::Idle)).collect();
        let mut r = Rig::new(size, s);
        let walk = |r: &mut Rig, what: &str, last: &str| {
            for _ in 0..60 {
                if r.find(last).is_some() {
                    break;
                }
                let next = r.find(what).unwrap_or_else(|| panic!("翻不到 {last}：\n{}", r.screen().join("\n")));
                r.click_at(next);
            }
            let before = r.find(last).unwrap();
            r.click_at(before);
            assert_eq!(r.find(last), Some(before), "點選之後位置要一樣");
        };
        r.tab("大家");
        walk(&mut r, "▼ 還有", "m39           有空");
        assert_eq!(r.app.who, 39);
        // 名單的滾輪只捲動，不改變選到的人
        let at = r.find("m39           有空").unwrap();
        for _ in 0..60 {
            r.event(MouseEventKind::ScrollUp, at);
        }
        assert!(r.find("m00           有空").is_some() && r.app.who == 39);
        // 鍵盤移動時，會捲回看得到的地方
        r.app.term(Event::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)));
        r.draw();
        assert!(r.find("m38           有空").is_some());

        let side = size.0 >= 80;
        r.tab("agent");
        if side {
            walk(&mut r, "▼ 還有", "s39");
            assert_eq!(r.app.cur, Some(39));
        } else {
            walk(&mut r, ">", "s39");
        }
        r.tab("核准");
        if size.0 >= 90 {
            walk(&mut r, "▼ 還有", "#129");
            assert_eq!(r.app.pick, 29);
        }
        r.tab("頻道");
        if size.0 >= 90 {
            for _ in 0..60 {
                r.event(MouseEventKind::ScrollDown, Position::new(30, 10));
            }
            r.click("#c39");
            assert_eq!(r.app.chan, "c39");
        }
    }
}

#[test]
fn without_a_mouse_only_keys_are_shown() {
    for size in SIZES {
        let mut r = Rig::new(size, local());
        r.app.cfg.mouse = false;
        for t in r.app.tabs() {
            r.app.term(Event::Key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE)));
            r.app.tab = *t;
            r.draw();
            let last = r.screen().pop().unwrap();
            assert!(!last.contains(&shown("[派工]")) && !last.contains('點'), "{last}");
        }
        r.app.term(Event::Key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE)));
        r.draw();
        assert!(r.find("用鍵盤").is_some() && r.find("用滑鼠").is_none());
    }
}

impl Rig {
    /// 送進窗格的按鍵。
    fn typed(&mut self) -> String {
        let one = |m| match m {
            ToLocal::Input { data, .. } => Some(String::from_utf8(BASE64_STANDARD.decode(data).unwrap()).unwrap()),
            _ => None,
        };
        self.sent().into_iter().filter_map(one).collect()
    }

    /// 開著一個 agent，畫面上是 `data`。
    fn agent(size: (u16, u16), pane: Pane, data: &str) -> Self {
        let mut s = local();
        s.sessions = vec![session(1, "driver", pane)];
        let mut r = Rig::new(size, s);
        r.app.tab = Tab::Agent;
        r.draw();
        r.app.fit();
        let (rows, cols) = (r.app.pane.height, r.app.pane.width);
        r.app.node(ToUi::Screen { id: 1, rows, cols, back: 0, data: data.into() });
        r.draw();
        r.sent();
        r
    }
}

/// agent 問「要不要執行」時，只用滑鼠也能回答。
#[test]
fn answering_an_agent_with_clicks() {
    for size in SIZES {
        let mut r = Rig::agent(size, Pane::NeedsYou, "Run this command? (y) (n)");
        for (key, want) in [
            ("[y]", "y"),
            ("[n]", "n"),
            ("[Enter]", "\r"),
            ("[↑]", "\x1b[A"),
            ("[↓]", "\x1b[B"),
            ("[Esc]", "\x1b"),
            ("[Ctrl+C]", "\x03"),
            ("[Shift+Tab]", "\x1b[Z"),
        ] {
            r.click(key);
            assert_eq!(r.typed(), want, "{key} {size:?}");
        }
        assert_eq!(r.find("[←]").is_some(), r.find("[→]").is_some(), "左右要成對出現");
        assert_eq!(r.find("等你回答").is_some(), size.0 >= 100);
        // 這一列不能蓋到窗格
        let row = r.find("[Enter]").unwrap().y;
        assert_eq!(row, r.app.pane.bottom());
    }
    // 有改動時，按鍵列右邊就是看改動
    let mut r = Rig::agent((80, 24), Pane::Idle, "");
    r.app.s.sessions[0].changed = 3;
    r.draw();
    r.click("3 檔]");
    r.expect("看改動", |m| matches!(m, ToLocal::Diff { of: Work::Session(1) }));
    // 程式結束後不顯示；關掉滑鼠時把那一列還給窗格
    let r = Rig::agent((120, 36), Pane::Exited, "");
    assert!(r.find("[Enter]").is_none());
    let mut r = Rig::agent((120, 36), Pane::Idle, "");
    let before = r.app.pane.height;
    r.app.cfg.mouse = false;
    r.draw();
    assert!(r.find("[Enter]").is_none());
    assert_eq!(r.app.pane.height, before + 1);
}

#[test]
fn right_click_pastes_what_was_copied() {
    let right = MouseEventKind::Down(MouseButton::Right);
    for size in SIZES {
        let mut r = Rig::agent(size, Pane::Idle, "\x1b[?2004hmake flash");
        let pane = r.find("make").unwrap();
        r.event(right, pane);
        assert!(r.typed().is_empty());
        assert!(r.notice().contains(&shown("還沒在 colla 裡")), "要說明為什麼沒反應");
        // 連點兩下選一個詞，再貼回去
        r.click_at(pane);
        r.click_at(pane);
        assert_eq!(r.app.clip.take().as_deref(), Some("make"));
        r.event(MouseEventKind::Down(MouseButton::Middle), pane);
        assert_eq!(r.typed(), "\x1b[200~make\x1b[201~");
        // 輸入框和表單也可以
        r.tab("頻道");
        let at = r.find("對 #大廳").unwrap();
        r.event(right, at);
        assert_eq!(r.app.input.value(), "make");
        r.click("[派工]");
        let at = r.find("內容").unwrap_or_else(|| panic!("{}", r.screen().join("\n")));
        r.event(right, Position::new(at.x + 14, at.y));
        assert!(r.find("make").is_some());
        // 點在不能打字的欄位上，什麼都不做
        let at = r.find("捐贈池（").unwrap();
        r.event(right, at);
        assert!(r.find("▲").is_none() && r.find("│ ● ").is_none());
    }
}

#[test]
fn pasting_many_lines_asks_first() {
    let mut r = Rig::agent((120, 36), Pane::Idle, "$ ");
    r.app.last = "git status\nrm -rf build".into();
    r.draw();
    r.click("[貼上]");
    assert!(r.typed().is_empty(), "先問過才貼");
    r.click("[不要]");
    assert!(r.typed().is_empty());
    r.click("[貼上]");
    r.click("[貼上]");
    assert_eq!(r.typed(), "git status\rrm -rf build");
    // 認得「貼上」的程式不會誤判成按鍵，不必問
    let mut r = Rig::agent((120, 36), Pane::Idle, "\x1b[?2004h> ");
    r.app.last = "a\nb".into();
    r.draw();
    r.click("[貼上]");
    assert_eq!(r.typed(), "\x1b[200~a\rb\x1b[201~");
}

#[test]
fn double_click_takes_one_word() {
    let line = "在 src/uart.c:42 的 uart_init()，UART_RTO 設成 32。詳見 docs/rto.md.";
    let mut r = Rig::agent((120, 36), Pane::Idle, line);
    for (at, want) in [
        ("uart.c", Some("src/uart.c:42")),
        ("init", Some("uart_init")),
        ("UART", Some("UART_RTO")),
        ("設成", Some("設成")),
        ("在", Some("在")),
        ("rto.md", Some("docs/rto.md")),
        ("()", None),
    ] {
        let p = r.find(at).unwrap();
        r.click_at(p);
        assert!(r.app.clip.is_none(), "點一下不能複製");
        r.click_at(p);
        assert_eq!(r.app.clip.take().as_deref(), want, "{at}");
    }
}

#[test]
fn hovering_marks_what_can_be_clicked() {
    use ratatui::style::Modifier;
    let mut r = Rig::new((120, 36), local());
    let at = r.find("[派工]").unwrap();
    let look = |r: &Rig| r.term.backend().buffer()[(at.x + 1, at.y)].modifier;
    assert!(!look(&r).contains(Modifier::REVERSED));
    r.event(MouseEventKind::Moved, at);
    assert!(look(&r).contains(Modifier::REVERSED));
    r.app.term(Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)));
    r.draw();
    assert!(!look(&r).contains(Modifier::REVERSED), "開始打字就不再標示");
}
