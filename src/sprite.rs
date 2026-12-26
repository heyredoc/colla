//! 點陣圖。TUI 直接使用，網頁透過 `/sprites.json` 取得同一份。

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Serialize;

pub type Rgb = (u8, u8, u8);

/// 圍巾顏色，讓兩隻同種的動物也分得出來。
pub const SCARVES: [(&str, Rgb); 6] = [
    ("紅", (0xd8, 0x34, 0x2c)),
    ("綠", (0x1f, 0x7a, 0x4d)),
    ("藍", (0x2a, 0x62, 0xc4)),
    ("黃", (0xe0, 0x9a, 0x1f)),
    ("紫", (0x7b, 0x4b, 0xb0)),
    ("青", (0x0f, 0x8a, 0x8a)),
];

#[derive(Debug, Serialize)]
pub struct Sprite {
    pub id: String,
    pub name: String,
    pub pet: bool,
    /// 偶爾會說的話
    pub say: Vec<String>,
    /// 眨眼時把前一個字元換成後一個
    pub blink: Vec<(char, char)>,
    pub palette: BTreeMap<char, Rgb>,
    pub frames: BTreeMap<String, Vec<String>>,
}

impl Sprite {
    #[cfg(test)]
    pub fn width(&self) -> usize {
        self.frames["stand"][0].len()
    }

    /// 取一格畫面。`walk` 只描述最下面幾列，其餘沿用 `stand`。
    pub fn frame(&self, name: &str, blink: bool) -> Vec<Vec<char>> {
        let stand = &self.frames["stand"];
        let rows: Vec<&String> = match (name, self.frames.get(name)) {
            ("walk", Some(legs)) => stand[..stand.len() - legs.len()].iter().chain(legs.iter()).collect(),
            (_, Some(rows)) => rows.iter().collect(),
            (_, None) => stand.iter().collect(),
        };
        rows.iter().map(|r| r.chars().map(|c| if blink { self.shut(c) } else { c }).collect()).collect()
    }

    fn shut(&self, c: char) -> char {
        self.blink.iter().find(|(from, _)| *from == c).map_or(c, |(_, to)| *to)
    }

    pub fn color(&self, c: char, scarf: Rgb) -> Option<Rgb> {
        match c {
            '.' => None,
            's' if self.pet => Some(scarf),
            _ => self.palette.get(&c).copied(),
        }
    }
}

pub struct Atlas {
    pub all: Vec<Sprite>,
}

impl Atlas {
    pub fn get(&self, id: &str) -> Option<&Sprite> {
        self.all.iter().find(|s| s.id == id)
    }

    /// 找不到代號時用第一種動物，舊資料不會讓畫面壞掉。
    pub fn pet(&self, id: &str) -> &Sprite {
        self.get(id).filter(|s| s.pet).unwrap_or(&self.all[0])
    }

    pub fn pets(&self) -> impl Iterator<Item = &Sprite> {
        self.all.iter().filter(|s| s.pet)
    }
}

pub fn atlas() -> &'static Atlas {
    static A: OnceLock<Atlas> = OnceLock::new();
    A.get_or_init(|| Atlas { all: parse(include_str!("../assets/sprites.txt")) })
}

pub fn scarf(i: u8) -> Rgb {
    SCARVES[i as usize % SCARVES.len()].1
}

/// 給網頁的 JSON。
pub fn json() -> String {
    #[derive(Serialize)]
    struct All<'a> {
        scarves: Vec<Rgb>,
        sprites: &'a [Sprite],
    }
    serde_json::to_string(&All { scarves: SCARVES.iter().map(|s| s.1).collect(), sprites: &atlas().all })
        .expect("點陣圖都能轉成 JSON")
}

fn parse(text: &str) -> Vec<Sprite> {
    let mut out: Vec<Sprite> = Vec::new();
    let mut frame: Option<String> = None;
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            if line.is_empty() {
                frame = None;
            }
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        match words[0] {
            "@pet" | "@prop" => {
                out.push(Sprite {
                    id: words[1].into(),
                    name: words.get(2).unwrap_or(&words[1]).to_string(),
                    pet: words[0] == "@pet",
                    say: Vec::new(),
                    blink: Vec::new(),
                    palette: BTreeMap::new(),
                    frames: BTreeMap::new(),
                });
                frame = None;
            }
            "@say" => last(&mut out).say = words[1].split('|').map(Into::into).collect(),
            "@blink" => {
                last(&mut out).blink = words[1..]
                    .iter()
                    .filter_map(|w| {
                        let mut c = w.chars();
                        c.next().zip(c.next())
                    })
                    .collect();
            }
            "=" => {
                let key = words[1].chars().next().expect("調色盤要有字元");
                last(&mut out).palette.insert(key, hex(words[2]));
            }
            "+" => {
                frame = Some(words[1].into());
                last(&mut out).frames.insert(words[1].into(), Vec::new());
            }
            _ => {
                let f = frame.as_ref().expect("點陣列要在 + 之後");
                last(&mut out).frames.get_mut(f).expect("剛剛建立").push(line.into());
            }
        }
    }
    for s in out.iter_mut().filter(|s| s.pet && !s.frames.contains_key("sleep")) {
        let legs = s.frames.get("walk").map_or(0, Vec::len);
        let stand = &s.frames["stand"];
        let loaf = stand[..stand.len() - legs].iter().map(|r| r.chars().map(|c| s.shut(c)).collect()).collect();
        s.frames.insert("sleep".into(), loaf);
    }
    out
}

fn last(v: &mut [Sprite]) -> &mut Sprite {
    v.last_mut().expect("要先有 @pet 或 @prop")
}

fn hex(s: &str) -> Rgb {
    let n = u32::from_str_radix(s.trim_start_matches('#'), 16).expect("顏色要是 #rrggbb");
    ((n >> 16) as u8, (n >> 8) as u8, n as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sprite_is_well_formed() {
        assert_eq!(atlas().pets().count(), 26);
        let ids: std::collections::BTreeSet<_> = atlas().all.iter().map(|s| &s.id).collect();
        assert_eq!(ids.len(), atlas().all.len(), "代號重複");
        for s in &atlas().all {
            assert!(s.frames.contains_key("stand"), "{}", s.id);
            for (f, rows) in &s.frames {
                for (y, r) in rows.iter().enumerate() {
                    assert_eq!(r.len(), s.width(), "{} {f} 第 {y} 列寬度不同", s.id);
                    for c in r.chars() {
                        assert!(c == '.' || s.palette.contains_key(&c), "{} {f} 沒有顏色 {c}", s.id);
                    }
                }
            }
            if s.pet {
                assert!(s.frames.contains_key("walk") && s.frames.contains_key("sleep"), "{}", s.id);
                assert!(!s.blink.is_empty() && !s.say.is_empty(), "{} 要會眨眼、會說話", s.id);
                for (a, b) in &s.blink {
                    assert!(s.palette.contains_key(a) && s.palette.contains_key(b), "{}", s.id);
                }
                assert_eq!(s.frame("walk", false).len(), s.frame("stand", false).len());
                assert_ne!(s.frame("stand", true), s.frame("stand", false));
            }
        }
    }
}
