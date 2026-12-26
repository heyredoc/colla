//! 小動物。動作由主人的真實狀態決定：在忙就打字、有事等主人就冒驚嘆號、不在就睡覺。
//!
//! 每一格文字可以放上下兩個像素（▀ 和 ▄），所以畫面高度是文字列數的兩倍。

use std::collections::BTreeMap;
use std::sync::OnceLock;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::proto::{Member, Mood, Pet, Poke};
use crate::sprite::{atlas, scarf, Rgb, Sprite};
use crate::sys;

/// 每秒幾拍
pub const BEAT: u32 = 8;
/// 動物最高 18 個像素，上方再留給驚嘆號和愛心
pub const TALL: u16 = 12;
/// 最寬的動物
pub const WIDE: i32 = 20;

/// 終端機能不能顯示全彩。`COLLA_COLOR` 是使用者自己指定的。看不出來就回傳 `None`，要直接問終端機。
pub fn full_color() -> Option<bool> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let yes = |v: String| v.contains("truecolor") || v.contains("24bit");
    if let Some(v) = var("COLLA_COLOR") {
        return Some(yes(v));
    }
    let known = ["direct", "kitty", "alacritty", "ghostty", "foot", "wezterm"];
    let sure = var("COLORTERM").is_some_and(yes) || var("TERM").is_some_and(|t| known.iter().any(|k| t.contains(k)));
    sure.then_some(true)
}

/// 換成接近人眼感受的 Oklab 座標，這樣找到的顏色不會偏色。
pub fn lab((r, g, b): Rgb) -> [f32; 3] {
    let f = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (f(r), f(g), f(b));
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

/// 最接近的 256 色。前 16 色會隨使用者的主題改變，所以不使用。
pub fn nearest(c: Rgb) -> Color {
    static ALL: OnceLock<Vec<[f32; 3]>> = OnceLock::new();
    let all = ALL.get_or_init(|| {
        const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        let cube = (0..216).map(|i| (STEPS[i / 36], STEPS[i / 6 % 6], STEPS[i % 6]));
        let gray = (0..24).map(|i| (8 + i * 10, 8 + i * 10, 8 + i * 10));
        cube.chain(gray).map(lab).collect()
    });
    let me = lab(c);
    let far = |o: &[f32; 3]| me.iter().zip(o).map(|(a, b)| (a - b).powi(2)).sum::<f32>();
    let best = all.iter().enumerate().min_by(|a, b| far(a.1).total_cmp(&far(b.1))).map_or(0, |b| b.0);
    Color::Indexed(best as u8 + 16)
}

/// 像素畫布。
pub struct Canvas {
    w: i32,
    h: i32,
    px: Vec<Option<Rgb>>,
}

impl Canvas {
    /// 大小用文字格計算。
    pub fn new(cols: u16, rows: u16) -> Self {
        let (w, h) = (i32::from(cols), i32::from(rows) * 2);
        Self { w, h, px: vec![None; (w * h) as usize] }
    }

    fn put(&mut self, x: i32, y: i32, c: Rgb) {
        if (0..self.w).contains(&x) && (0..self.h).contains(&y) {
            self.px[(y * self.w + x) as usize] = Some(c);
        }
    }

    /// 把 `rows` 畫在 `x`，最下面一列落在 `floor` 的上一列。
    fn stamp(&mut self, s: &Sprite, rows: &[Vec<char>], color: Rgb, x: i32, floor: i32, left: bool) {
        for (dy, row) in rows.iter().enumerate() {
            for (dx, c) in row.iter().enumerate() {
                if let Some(rgb) = s.color(*c, color) {
                    let dx = if left { row.len() - 1 - dx } else { dx };
                    self.put(x + dx as i32, floor - rows.len() as i32 + dy as i32, rgb);
                }
            }
        }
    }

    /// 道具。靠近邊緣時往內移，不會被切掉。
    fn prop(&mut self, id: &str, x: i32, floor: i32) {
        if let Some(s) = atlas().get(id) {
            let rows = s.frame("stand", false);
            let (w, h) = (rows[0].len() as i32, rows.len() as i32);
            let x = x.clamp(0, (self.w - w).max(0));
            self.stamp(s, &rows, (0, 0, 0), x, floor.max(h), false);
        }
    }

    pub fn blit(&self, buf: &mut Buffer, area: Rect, full: bool) {
        let color = |c: Rgb| if full { Color::Rgb(c.0, c.1, c.2) } else { nearest(c) };
        for y in 0..area.height {
            for x in 0..area.width {
                let at = |dy: i32| {
                    let (x, y) = (i32::from(x), i32::from(y) * 2 + dy);
                    (x < self.w && y < self.h).then(|| self.px[(y * self.w + x) as usize]).flatten()
                };
                let Some(cell) = buf.cell_mut((area.x + x, area.y + y)) else { continue };
                match (at(0), at(1)) {
                    (None, None) => {}
                    (Some(a), None) => {
                        cell.set_symbol("▀").set_fg(color(a));
                    }
                    (None, Some(b)) => {
                        cell.set_symbol("▄").set_fg(color(b));
                    }
                    (Some(a), Some(b)) => {
                        cell.set_symbol("▀").set_fg(color(a)).set_bg(color(b));
                    }
                }
            }
        }
    }
}

/// 送東西給同事：走過去，再走回來。
struct Errand {
    to: String,
    carry: &'static str,
    /// 到了以後要做的事
    then: Option<Poke>,
    home: f32,
    back: bool,
}

/// 一隻正在活動的動物。
pub struct Actor {
    pub x: f32,
    goal: f32,
    left: bool,
    /// 還要休息幾拍才會再走動
    rest: u32,
    /// 愛心還會冒幾拍
    hearts: u32,
    /// 吃點心、高興地跳還有幾拍
    snack: u32,
    hop: u32,
    say: String,
    say_left: u32,
    errand: Option<Errand>,
}

impl Actor {
    pub fn new(x: f32) -> Self {
        Self {
            x,
            goal: x,
            left: false,
            rest: 0,
            hearts: 0,
            snack: 0,
            hop: 0,
            say: String::new(),
            say_left: 0,
            errand: None,
        }
    }

    pub fn says(&mut self, s: &str) {
        self.say = s.into();
        // 字越多，停留越久
        self.say_left = BEAT * (3 + s.chars().count() as u32 / 5).min(9);
    }

    pub fn hush(&mut self) {
        self.say_left = 0;
    }

    pub fn speech(&self) -> Option<&str> {
        (self.say_left > 0).then_some(self.say.as_str())
    }

    pub fn react(&mut self, p: Poke) {
        match p {
            Poke::Pat => (self.hearts, self.hop) = (BEAT * 2, 6),
            Poke::Snack => self.snack = BEAT * 3,
            Poke::Wave => self.hop = 10,
        }
        self.goal = self.x;
        self.rest = BEAT * 3;
    }

    /// 原地踏步，用在挑選動物時的預覽。
    pub fn strut(&mut self, beat: u32) {
        self.goal = if beat / 24 % 3 == 2 { self.x } else { self.x + 1.0 };
    }

    fn walking(&self) -> bool {
        (self.goal - self.x).abs() >= 0.5
    }

    /// 前進一拍。`span` 是可以走動的範圍，`others` 是其他動物的位置，會盡量避開。
    pub fn wander(&mut self, mood: Mood, span: f32, others: &[f32], quiet: bool) {
        for n in [&mut self.hearts, &mut self.snack, &mut self.hop, &mut self.say_left, &mut self.rest] {
            *n = n.saturating_sub(1);
        }
        let speed = if self.errand.is_some() { 2.0 } else { 0.5 };
        if self.walking() {
            let d = self.goal - self.x;
            self.left = d < 0.0;
            self.x += d.clamp(-speed, speed);
        } else if self.errand.is_none() && self.rest == 0 && mood == Mood::Idle && !quiet {
            let r = sys::random::<6>();
            self.rest = BEAT * (4 + u32::from(r[0]) % 14);
            let room = |x: f32| others.iter().map(|o| (o - x).abs()).fold(f32::MAX, f32::min);
            self.goal = r[1..]
                .iter()
                .map(|r| (self.x + (f32::from(*r) - 127.5) / 9.0).clamp(0.0, span.max(0.0)))
                .max_by(|a, b| room(*a).total_cmp(&room(*b)))
                .unwrap_or(self.x);
        }
        self.x = self.x.clamp(0.0, span.max(0.0));
    }

    /// 畫出動物、道具和頭上的東西。
    pub fn draw(&self, c: &mut Canvas, pet: &Pet, mood: Mood, beat: u32) {
        let s = atlas().pet(&pet.species);
        let color = scarf(pet.scarf);
        let x = self.x.round() as i32;
        let floor = c.h;
        // 每隻動物眨眼的時間錯開
        let offset = pet.species.bytes().map(u32::from).sum::<u32>();
        let blink = (beat + offset) % 34 < 2;
        let asleep = mood == Mood::Sleep && self.errand.is_none() && self.hop == 0 && self.hearts == 0;
        let frame = match () {
            () if asleep => "sleep",
            () if self.walking() && beat / 2 % 2 == 1 => "walk",
            () => "stand",
        };
        let hop = i32::from(self.hop > 0 && self.hop % 4 >= 2) * 2;
        let typing = mood == Mood::Work && !self.walking() && self.snack == 0;
        let nod = i32::from(typing && beat / 3 % 2 == 1);
        let rows = s.frame(frame, blink && !asleep);
        let (wide, high) = (rows[0].len() as i32, rows.len() as i32);
        c.stamp(s, &rows, color, x, floor - hop + nod, self.left);
        // 頭在前進方向的那一側
        let face = if self.left { x } else { x + wide };
        let top = floor - high;
        if let Some(e) = &self.errand {
            if !e.back && !e.carry.is_empty() {
                c.prop(e.carry, x + wide / 2 - 5, top + 3);
            }
        } else if self.snack > 0 {
            let id = if self.snack > BEAT { "cookie" } else { "crumb" };
            c.prop(id, if self.left { face - 6 } else { face - 2 }, floor);
        } else if typing {
            c.prop("laptop", if self.left { face - 8 } else { face - 3 }, floor);
        }
        if self.hearts > 0 {
            // 從背後冒出來，不會擋到臉，也不會被說話的泡泡蓋住
            let up = (BEAT * 2 - self.hearts) as i32 / 2;
            c.prop("heart", if self.left { x + wide - 7 } else { x }, (floor - 5 - up).max(top + 6));
        } else if asleep {
            c.prop("zed", face - 3, top + 3 - (beat / 6 % 3) as i32);
        } else if mood == Mood::Wait && beat / 4 % 4 != 3 && self.speech().is_none() {
            c.prop("alert", face - 5, top - 1);
        }
    }
}

/// 「大家」那一頁的舞台。
#[derive(Default)]
pub struct Zoo {
    actors: BTreeMap<String, Actor>,
    pub span: f32,
}

impl Zoo {
    pub fn get(&self, name: &str) -> Option<&Actor> {
        self.actors.get(name)
    }

    pub fn react(&mut self, name: &str, p: Poke) {
        if let Some(a) = self.actors.get_mut(name) {
            a.react(p);
        }
    }

    pub fn says(&mut self, name: &str, s: &str) {
        if let Some(a) = self.actors.get_mut(name) {
            a.says(s);
        }
    }

    /// 讓 `from` 走到 `to` 旁邊，帶著東西或打個招呼。
    pub fn visit(&mut self, from: &str, to: &str, carry: &'static str, then: Option<Poke>) {
        if from != to && self.actors.contains_key(to) {
            if let Some(a) = self.actors.get_mut(from) {
                let home = a.errand.as_ref().map_or(a.x, |e| e.home);
                a.errand = Some(Errand { to: to.into(), carry, then, home, back: false });
            }
        }
    }

    pub fn step(&mut self, members: &[Member], width: u16, quiet: bool) {
        self.span = (i32::from(width) - WIDE).max(0) as f32;
        self.actors.retain(|n, _| members.iter().any(|m| m.name == *n));
        let n = members.len().max(1) as f32;
        for (i, m) in members.iter().enumerate() {
            self.actors.entry(m.name.clone()).or_insert_with(|| Actor::new(self.span * (i as f32 + 0.5) / n));
        }
        let mut arrived = Vec::new();
        for m in members {
            let others: Vec<f32> = self.actors.iter().filter(|(n, _)| **n != m.name).map(|(_, a)| a.goal).collect();
            let target = self.actors[&m.name].errand.as_ref().and_then(|e| self.actors.get(&e.to)).map(|t| t.x);
            let Some(a) = self.actors.get_mut(&m.name) else { continue };
            match (&mut a.errand, target) {
                (Some(e), Some(t)) if !e.back => {
                    // 停在對方旁邊，不要疊在一起
                    let side = if a.x < t { -f64::from(WIDE) } else { f64::from(WIDE) } as f32 * 0.8;
                    a.goal = (t + side).clamp(0.0, self.span);
                    if (a.goal - a.x).abs() < 1.0 {
                        e.back = true;
                        arrived.push((e.to.clone(), e.then));
                    }
                }
                (Some(e), _) => {
                    a.goal = e.home;
                    if (e.home - a.x).abs() < 1.0 {
                        a.errand = None;
                    }
                }
                _ => {}
            }
            a.wander(m.mood, self.span, &others, quiet);
        }
        for (to, then) in arrived {
            if let Some(p) = then {
                self.react(&to, p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Donate;

    fn member(name: &str, species: &str, mood: Mood) -> Member {
        Member {
            name: name.into(),
            online: true,
            pet: Pet { species: species.into(), name: String::new(), scarf: 0 },
            mood,
            doing: String::new(),
            donate: Donate::default(),
            skills: vec![],
            cli: String::new(),
            pats: 0,
        }
    }

    #[test]
    fn colors_fall_back_sensibly() {
        assert_eq!(nearest((255, 255, 255)), Color::Indexed(231));
        assert_eq!(nearest((0, 0, 0)), Color::Indexed(16));
        assert_eq!(nearest((0x80, 0x80, 0x80)), Color::Indexed(244));
        // 紅圍巾仍然是紅色，不會變成橘色
        assert_eq!(nearest((0xd8, 0x34, 0x2c)), Color::Indexed(160));
    }

    #[test]
    fn every_animal_fits_the_stage_in_every_mood() {
        for s in atlas().pets() {
            for mood in [Mood::Sleep, Mood::Idle, Mood::Work, Mood::Wait] {
                let m = member("a", &s.id, mood);
                assert!(s.frame("stand", false).len() < usize::from(TALL) * 2, "{}", s.id);
                assert!(s.width() as i32 <= WIDE, "{}", s.id);
                for beat in 0..40 {
                    let mut c = Canvas::new(WIDE as u16, TALL);
                    Actor::new(0.0).draw(&mut c, &m.pet, mood, beat);
                    assert!(c.px.iter().any(Option::is_some));
                }
            }
        }
    }

    #[test]
    fn a_visitor_walks_over_and_comes_home() {
        let people = [member("a", "turtle", Mood::Idle), member("b", "koala", Mood::Work)];
        let mut z = Zoo::default();
        z.step(&people, 100, true);
        let home = z.get("a").unwrap().x;
        z.visit("a", "b", "box", Some(Poke::Pat));
        let mut near = f32::MAX;
        for _ in 0..200 {
            z.step(&people, 100, true);
            near = near.min((z.get("a").unwrap().x - z.get("b").unwrap().x).abs());
        }
        assert!(near < 20.0, "{near}");
        assert!((z.get("a").unwrap().x - home).abs() < 1.5);
        assert!(z.get("a").unwrap().errand.is_none());
        // 同事離開後，動物也跟著離開
        z.step(&people[..1], 100, true);
        assert!(z.get("b").is_none());
    }
}
