//! 配色。每一頁都先用終端機的 16 色畫好，最後再整個換成選定的配色，
//! 所以 agent 的輸出也會跟著換，每個元件不必各自處理。

use std::collections::HashMap;

use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier};
use serde::{Deserialize, Serialize};

use super::text::width;
use super::zoo::nearest;
use crate::lang::tr;
use crate::proto::Colors;
use crate::sprite::Rgb;

/// 分隔線，以及改動裡新增、刪除的底色。只是記號，畫到螢幕前會換成配色裡的顏色。
pub const LINE: Color = Color::DarkGray;
pub const ADDED: Color = Color::LightGreen;
pub const REMOVED: Color = Color::LightRed;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// 跟著終端機自己的顏色
    #[default]
    Terminal,
    Dark,
    Light,
    Green,
    Blue,
    Gray,
}

struct Look {
    back: Rgb,
    text: Rgb,
    /// 次要的字
    faint: Rgb,
    line: Rgb,
    /// 改動裡新增與刪除的底色
    added: Rgb,
    removed: Rgb,
    /// 終端機的 16 色
    ansi: [Rgb; 16],
    /// 只有 256 色的終端機改用這三個當底色：平常的、新增的、刪除的。
    /// 照最接近的顏色去找，幾種深色的底會變成同一種灰
    coarse: [u8; 3],
}

/// 順序和 ANSI 一樣：黑紅綠黃藍紫青白，再來是亮色。
const fn hex(n: u32) -> Rgb {
    ((n >> 16) as u8, (n >> 8) as u8, n as u8)
}

const DARK: Look = Look {
    back: hex(0x00_0000),
    text: hex(0xdc_dcd6),
    faint: hex(0x8d_8f8c),
    line: hex(0x4a_5a52),
    added: hex(0x0c_2a19),
    removed: hex(0x36_1615),
    ansi: [
        hex(0x3a_3d3c),
        hex(0xff_7a70),
        hex(0x5f_d38a),
        hex(0xf4_c64f),
        hex(0x74_b4ff),
        hex(0xd6_a0f4),
        hex(0x5c_cbd6),
        hex(0xdc_dcd6),
        hex(0x7c_7f7d),
        hex(0xff_9b92),
        hex(0x86_e6a8),
        hex(0xff_dc7c),
        hex(0x9c_caff),
        hex(0xe5_bfff),
        hex(0x8a_e3eb),
        hex(0xff_ffff),
    ],
    coarse: [16, 22, 52],
};

/// 和網頁的白板用同樣的墨水。
const LIGHT: Look = Look {
    back: hex(0xff_ffff),
    text: hex(0x23_282b),
    faint: hex(0x66_7177),
    line: hex(0x7f_b3a1),
    added: hex(0xe2_f4e9),
    removed: hex(0xfd_e9e6),
    ansi: [
        hex(0x23_282b),
        hex(0xc3_302a),
        hex(0x0e_6b52),
        hex(0x8f_5a06),
        hex(0x24_56a6),
        hex(0x86_3f9e),
        hex(0x0a_6d7a),
        hex(0xc6_cdcf),
        hex(0x66_7177),
        hex(0xd9_4a40),
        hex(0x17_8563),
        hex(0xa8_6d0c),
        hex(0x3a_70c8),
        hex(0xa0_56ba),
        hex(0x12_8695),
        hex(0xf4_f6f6),
    ],
    coarse: [231, 194, 224],
};

const GREEN: Look = Look {
    back: hex(0x05_1a14),
    text: hex(0xcf_e8da),
    faint: hex(0x74_9c89),
    line: hex(0x2b_6652),
    added: hex(0x0b_3a26),
    removed: hex(0x3a_1436),
    ansi: [
        hex(0x12_362b),
        hex(0xff_74b8),
        hex(0x74_f07f),
        hex(0xff_e04a),
        hex(0x4d_dcef),
        hex(0xff_8ae0),
        hex(0x5f_e8d8),
        hex(0xcf_e8da),
        hex(0x5b_8a76),
        hex(0xff_9ccd),
        hex(0x9e_f8a5),
        hex(0xff_ed8c),
        hex(0x8d_ecf8),
        hex(0xff_b0ea),
        hex(0x98_f5ea),
        hex(0xf2_fff8),
    ],
    // 256 色裡的深綠太亮，和原本的底色差很多，所以用最接近的深灰
    coarse: [233, 22, 53],
};

const BLUE: Look = Look {
    back: hex(0x0b_1a33),
    text: hex(0xd8_e2f2),
    faint: hex(0x84_97b6),
    line: hex(0x34_507c),
    added: hex(0x0e_3b3c),
    removed: hex(0x42_202f),
    ansi: [
        hex(0x1f_3355),
        hex(0xff_8a86),
        hex(0x6f_dca2),
        hex(0xf7_d064),
        hex(0x7d_b9ff),
        hex(0xd3_a8f8),
        hex(0x62_d5e6),
        hex(0xd8_e2f2),
        hex(0x6d_84a8),
        hex(0xff_a9a4),
        hex(0x9a_ecbf),
        hex(0xff_e194),
        hex(0xa9_d1ff),
        hex(0xe5_c9ff),
        hex(0x97_e7f2),
        hex(0xff_ffff),
    ],
    coarse: [17, 23, 53],
};

const GRAY: Look = Look {
    back: hex(0x2a_2c2f),
    text: hex(0xdf_e0e1),
    faint: hex(0x9e_a2a7),
    line: hex(0x57_5b61),
    added: hex(0x23_402f),
    removed: hex(0x4d_2b2b),
    ansi: [
        hex(0x45_484d),
        hex(0xff_9189),
        hex(0x7e_d89f),
        hex(0xf3_cc66),
        hex(0x86_bdff),
        hex(0xd8_aef5),
        hex(0x70_d2dd),
        hex(0xdf_e0e1),
        hex(0x8d_9197),
        hex(0xff_aba4),
        hex(0xa1_e8ba),
        hex(0xff_e092),
        hex(0xab_d2ff),
        hex(0xe7_cbfe),
        hex(0x99_e6ee),
        hex(0xff_ffff),
    ],
    coarse: [236, 22, 52],
};

impl Theme {
    pub const ALL: [Theme; 6] = [Theme::Terminal, Theme::Dark, Theme::Light, Theme::Green, Theme::Blue, Theme::Gray];

    pub fn name(self) -> &'static str {
        match self {
            Theme::Terminal => tr("跟著終端機"),
            Theme::Dark => tr("黑底"),
            Theme::Light => tr("白底"),
            Theme::Green => tr("深綠"),
            Theme::Blue => tr("深藍"),
            Theme::Gray => tr("深灰"),
        }
    }

    /// `full` 是終端機能不能顯示全彩。
    fn look(self, full: bool) -> Option<Look> {
        let l = match self {
            Theme::Terminal => return None,
            Theme::Dark => DARK,
            Theme::Light => LIGHT,
            Theme::Green => GREEN,
            Theme::Blue => BLUE,
            Theme::Gray => GRAY,
        };
        let [back, added, removed] = l.coarse.map(|i| indexed(i, &l.ansi));
        Some(if full { l } else { Look { back, added, removed, ..l } })
    }

    /// 告訴 agent 現在是深色還是淺色，它才會選對自己的配色。
    pub fn colors(self, full: bool) -> Option<Colors> {
        let one = |(r, g, b): Rgb| format!("rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}");
        self.look(full).map(|l| Colors { text: one(l.text), back: one(l.back) })
    }

    /// 把整個畫面換成這個配色。`spare` 是要用別的配色畫的範圍，`own` 是終端機自己的顏色。
    pub fn paint(self, buf: &mut Buffer, full: bool, spare: &[(Rect, Theme)], own: Option<&Colors>) {
        // 「跟著終端機」的樣本，底色要是終端機自己的
        let own = own.filter(|_| self != Theme::Terminal).and_then(|c| Some((rgb(&c.text)?, rgb(&c.back)?)));
        let show = |c: Rgb| if full { Color::Rgb(c.0, c.1, c.2) } else { nearest(c) };
        // 同樣的組合在畫面上會重複很多次，算過一次就記著
        type Seen = (Theme, Color, Color, bool, bool);
        let mut known: HashMap<Seen, (Color, Color)> = HashMap::new();
        let looks = Theme::ALL.map(|t| (t, t.look(full)));
        let area = buf.area;
        for y in area.top()..area.bottom() {
            let mut hidden = 0;
            for x in area.left()..area.right() {
                let at = Position::new(x, y);
                // 寬字後半格看不到，留著不上色：之後變成空白時才會和現在不同，一定會重畫。
                // 不這樣做的話，終端機清掉半個字之後會露出自己的底色
                if hidden > 0 {
                    hidden -= 1;
                    continue;
                }
                let theme = spare.iter().find(|s| s.0.contains(at)).map_or(self, |s| s.1);
                let Some(c) = buf.cell_mut(at) else { continue };
                // 加了變體符號的表情，後半格會另外畫
                if !c.symbol().contains('\u{fe0f}') {
                    hidden = width(c.symbol()).saturating_sub(1);
                }
                let Some(look) = looks.iter().find(|l| l.0 == theme).and_then(|l| l.1.as_ref()) else {
                    if c.fg == LINE {
                        c.fg = Color::Green;
                    }
                    if matches!(c.bg, ADDED | REMOVED) {
                        c.bg = Color::Reset;
                    }
                    // agent 用的全彩，也要換成終端機有的顏色
                    let have = |c: Color| match c {
                        Color::Rgb(r, g, b) if !full => nearest((r, g, b)),
                        c => c,
                    };
                    (c.fg, c.bg) = (have(c.fg), have(c.bg));
                    if let Some((text, back)) = own {
                        c.fg = if c.fg == Color::Reset { show(text) } else { c.fg };
                        c.bg = if c.bg == Color::Reset { show(back) } else { c.bg };
                    }
                    continue;
                };
                let (pixels, dim) = (is_pixels(c), c.modifier.contains(Modifier::DIM));
                c.modifier.remove(Modifier::DIM);
                (c.fg, c.bg) = *known.entry((theme, c.fg, c.bg, pixels, dim)).or_insert_with(|| {
                    let (fg, bg) = look.pair(c.fg, c.bg, pixels, dim);
                    (show(fg), show(bg))
                });
            }
        }
    }
}

/// 終端機回報的顏色，例如 `rgb:1414/1818/1d1d`。
fn rgb(s: &str) -> Option<Rgb> {
    let mut part = s.strip_prefix("rgb:")?.split('/').map(|p| u8::from_str_radix(p.get(..2)?, 16).ok());
    Some((part.next()??, part.next()??, part.next()??))
}

/// 小動物的像素。字的顏色要清楚，像素則要保留深淺。
fn is_pixels(c: &Cell) -> bool {
    matches!(c.symbol(), "▀" | "▄") && matches!(c.fg, Color::Rgb(..) | Color::Indexed(16..))
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let one = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    (one(a.0, b.0), one(a.1, b.1), one(a.2, b.2))
}

/// 兩個顏色的對比，算法和網頁無障礙標準（WCAG）相同。1 是一樣，21 是黑白。
pub fn contrast(a: Rgb, b: Rgb) -> f32 {
    let lum = |c: Rgb| {
        let f = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.0) + 0.7152 * f(c.1) + 0.0722 * f(c.2) + 0.05
    };
    let (a, b) = (lum(a), lum(b));
    a.max(b) / a.min(b)
}

/// 字和底色太接近時，把字往黑或白推，直到看得清楚。
fn readable(text: Rgb, back: Rgb) -> Rgb {
    const LEAST: f32 = 3.6;
    let (ink, chalk) = ((0, 0, 0), (255, 255, 255));
    let pole = if contrast(ink, back) > contrast(chalk, back) { ink } else { chalk };
    let mut steps = (0..=10).map(|i| mix(text, pole, i as f32 / 10.0));
    steps.find(|c| contrast(*c, back) >= LEAST).unwrap_or(pole)
}

/// 256 色裡的一個。前 16 個由配色決定。
fn indexed(i: u8, ansi: &[Rgb; 16]) -> Rgb {
    const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match i {
        0..=15 => ansi[usize::from(i)],
        16..=231 => {
            let i = usize::from(i - 16);
            (STEPS[i / 36], STEPS[i / 6 % 6], STEPS[i % 6])
        }
        _ => {
            let v = 8 + (i - 232) * 10;
            (v, v, v)
        }
    }
}

impl Look {
    /// `None` 代表沒有指定，也就是預設的字色或底色。
    fn rgb(&self, c: Color) -> Option<Rgb> {
        let ansi = |i: u8| Some(indexed(i, &self.ansi));
        match c {
            Color::Reset => None,
            LINE => Some(self.line),
            Color::Black => ansi(0),
            Color::Red => ansi(1),
            Color::Green => ansi(2),
            Color::Yellow => ansi(3),
            Color::Blue => ansi(4),
            Color::Magenta => ansi(5),
            Color::Cyan => ansi(6),
            Color::Gray => ansi(7),
            Color::LightRed => ansi(9),
            Color::LightGreen => ansi(10),
            Color::LightYellow => ansi(11),
            Color::LightBlue => ansi(12),
            Color::LightMagenta => ansi(13),
            Color::LightCyan => ansi(14),
            Color::White => ansi(15),
            Color::Indexed(i) => ansi(i),
            Color::Rgb(r, g, b) => Some((r, g, b)),
        }
    }

    fn behind(&self, bg: Color) -> Rgb {
        match bg {
            ADDED => self.added,
            REMOVED => self.removed,
            _ => self.rgb(bg).unwrap_or(self.back),
        }
    }

    fn pair(&self, fg: Color, bg: Color, pixels: bool, dim: bool) -> (Rgb, Rgb) {
        let back = self.behind(bg);
        let text = match self.rgb(fg) {
            None if dim => self.faint,
            None => self.text,
            Some(c) if dim => mix(c, back, 0.35),
            Some(c) => c,
        };
        // 分隔線和像素本來就不是拿來讀的
        if pixels || fg == LINE || fg == Color::Reset && bg == Color::Reset {
            return (text, back);
        }
        (readable(text, back), back)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;

    fn shown(theme: Theme, style: Style) -> (Rgb, Rgb, Modifier) {
        painted(theme, style, true)
    }

    fn painted(theme: Theme, style: Style, full: bool) -> (Rgb, Rgb, Modifier) {
        let mut b = Buffer::empty(Rect::new(0, 0, 3, 1));
        b.set_string(0, 0, "字a", style);
        theme.paint(&mut b, full, &[], None);
        let rgb = |c| match c {
            Color::Rgb(r, g, b) => (r, g, b),
            Color::Indexed(i) => indexed(i, &[(0, 0, 0); 16]),
            other => panic!("{other:?}"),
        };
        let c = &b[(0, 0)];
        (rgb(c.fg), rgb(c.bg), c.modifier)
    }

    #[test]
    fn everything_we_draw_is_easy_to_read() {
        use Color::{Blue, Cyan, Green, Magenta, Red, Reset, Yellow};
        for theme in &Theme::ALL[1..] {
            for fg in [Reset, Red, Green, Yellow, Blue, Magenta, Cyan] {
                let (text, back, _) = shown(*theme, Style::new().fg(fg));
                assert!(contrast(text, back) >= 4.5, "{theme:?} {fg:?} {}", contrast(text, back));
            }
            let (text, back, m) = shown(*theme, Style::new().add_modifier(Modifier::DIM));
            assert!(contrast(text, back) >= 3.0, "{theme:?} {}", contrast(text, back));
            assert!(m.is_empty(), "深淺已經算進顏色裡了");
        }
    }

    #[test]
    fn terminals_with_256_colors_can_tell_the_themes_apart() {
        let mut seen = std::collections::HashSet::new();
        for theme in &Theme::ALL[1..] {
            let (text, back, _) = painted(*theme, Style::new(), false);
            assert!(contrast(text, back) >= 4.5, "{theme:?} {}", contrast(text, back));
            assert!(seen.insert(back), "{theme:?} 和別的配色同一個底色");
            for bg in [ADDED, REMOVED] {
                let (text, changed, _) = painted(*theme, Style::new().fg(Color::Green).bg(bg), false);
                assert_ne!(changed, back, "{theme:?} 看不出改了哪幾行");
                assert!(contrast(text, changed) >= 3.0, "{theme:?} {bg:?} {}", contrast(text, changed));
            }
        }
    }

    #[test]
    fn agents_made_for_the_other_background_stay_readable() {
        // agent 以為底色是深的，用了白字；或是反過來
        for (theme, fg) in [
            (Theme::Light, Color::Rgb(255, 255, 255)),
            (Theme::Light, Color::Indexed(252)),
            (Theme::Light, Color::Indexed(15)),
            (Theme::Dark, Color::Rgb(20, 20, 20)),
            (Theme::Green, Color::Indexed(0)),
            (Theme::Blue, Color::Rgb(0, 0, 95)),
            (Theme::Gray, Color::Rgb(90, 90, 90)),
        ] {
            let (text, back, _) = shown(theme, Style::new().fg(fg));
            assert!(contrast(text, back) >= 3.0, "{theme:?} {fg:?} {}", contrast(text, back));
        }
        // 深色模式的 agent 常見的灰底，配上我們的深色字
        let (text, back, _) = shown(Theme::Light, Style::new().bg(Color::Rgb(55, 55, 55)));
        assert!(contrast(text, back) >= 3.0, "{}", contrast(text, back));
        // 本來就清楚的不去動它
        let (text, ..) = shown(Theme::Dark, Style::new().fg(Color::Rgb(215, 119, 87)));
        assert_eq!(text, (215, 119, 87));
    }

    #[test]
    fn the_terminal_theme_changes_nothing() {
        let mut b = Buffer::empty(Rect::new(0, 0, 4, 1));
        b.set_string(0, 0, "a─", Style::new().fg(LINE).add_modifier(Modifier::DIM));
        Theme::Terminal.paint(&mut b, true, &[], None);
        assert_eq!((b[(0, 0)].fg, b[(0, 0)].bg), (Color::Green, Color::Reset));
        assert!(b[(0, 0)].modifier.contains(Modifier::DIM));
        assert_eq!(Theme::Terminal.colors(true), None);
        // 只有 256 色的時候，agent 的全彩換成最接近的
        let orange = Style::new().fg(Color::Rgb(215, 119, 87));
        for (full, want) in [(true, Color::Rgb(215, 119, 87)), (false, Color::Indexed(173))] {
            let mut b = Buffer::empty(Rect::new(0, 0, 4, 1));
            b.set_string(0, 0, "a", orange);
            Theme::Terminal.paint(&mut b, full, &[], None);
            assert_eq!(b[(0, 0)].fg, want);
        }
        assert_eq!(Theme::Light.colors(true).unwrap().back, "rgb:ffff/ffff/ffff");
    }

    #[test]
    fn half_of_a_wide_character_never_stays_behind() {
        let draw = |x: u16, s: &str| {
            let mut b = Buffer::empty(Rect::new(0, 0, 8, 1));
            b.set_string(x, 0, s, Style::new());
            Theme::Light.paint(&mut b, true, &[], None);
            b
        };
        // 新的字蓋住舊字的前半，終端機會把後半清成自己的底色，所以那一格要重畫
        let (old, new) = (draw(2, "字"), draw(1, "字"));
        assert!(old.diff(&new).iter().any(|(x, ..)| *x == 3));
        assert!(draw(2, "字").diff(&draw(0, "")).iter().any(|(x, ..)| *x == 3));
    }

    #[test]
    fn a_sample_can_use_another_theme() {
        let mut b = Buffer::empty(Rect::new(0, 0, 4, 1));
        Theme::Dark.paint(&mut b, true, &[(Rect::new(2, 0, 2, 1), Theme::Light)], None);
        assert_eq!((b[(0, 0)].bg, b[(2, 0)].bg), (Color::Rgb(0, 0, 0), Color::Rgb(255, 255, 255)));
        // 「跟著終端機」的樣本，用終端機回報的底色
        let own = Colors { text: "rgb:d5d5/dada/dddd".into(), back: "rgb:14/18/1d".into() };
        let mut b = Buffer::empty(Rect::new(0, 0, 4, 1));
        Theme::Dark.paint(&mut b, true, &[(Rect::new(2, 0, 2, 1), Theme::Terminal)], Some(&own));
        assert_eq!((b[(2, 0)].fg, b[(2, 0)].bg), (Color::Rgb(0xd5, 0xda, 0xdd), Color::Rgb(0x14, 0x18, 0x1d)));
        assert_eq!(rgb("nonsense"), None);
    }
}
