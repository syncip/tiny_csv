//! Serienfarben und Farbtabellen.

use eframe::egui::Color32;
use serde::{Deserialize, Serialize};

/// Feste Reihenfolge, auf Unterscheidbarkeit bei Farbfehlsichtigkeit geprüft (hell, dunkel).
const SERIES: [(u32, u32); 8] = [
    (0x257de0, 0x338ced),
    (0xf47230, 0xe76624),
    (0x00b894, 0x00a888),
    (0xf2a600, 0xd28e05),
    (0xee7fac, 0xe24d8b),
    (0x008a17, 0x0aac23),
    (0x6a4ce2, 0x9887ef),
    (0xec4647, 0xeb6263),
];

pub fn series(slot: usize, dark: bool) -> Color32 {
    let (l, d) = SERIES[slot % SERIES.len()];
    let c = if dark { d } else { l };
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Map {
    Viridis,
    Blues,
    Gray,
    Turbo,
    Diverging,
}

impl Map {
    pub const ALL: [(Map, &'static str); 5] = [
        (Map::Viridis, "Viridis"),
        (Map::Blues, "Blau"),
        (Map::Gray, "Grau"),
        (Map::Turbo, "Regenbogen (Turbo)"),
        (Map::Diverging, "Abweichung (±)"),
    ];

    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|m| m.0 == self).unwrap().1
    }

    fn stops(self) -> &'static [u32] {
        match self {
            Map::Viridis => &[0x440154, 0x472d7b, 0x3b528b, 0x2c728e, 0x21918c, 0x28ae80, 0x5ec962, 0xaddc30, 0xfde725],
            Map::Blues => &[0x0a2850, 0x0e3d7e, 0x1757ac, 0x257de0, 0x519ced, 0x84b9f3, 0xb6d5f8, 0xe6f1fe],
            Map::Gray => &[0x101010, 0xf5f5f5],
            Map::Turbo => &[
                0x30123b, 0x4454c4, 0x4490fe, 0x1fc8de, 0x29efa2, 0x7dff56, 0xc1f334, 0xf1cb3a, 0xfe932a, 0xea4f0d, 0xbe2102,
                0x7a0403,
            ],
            Map::Diverging => &[0x0f4a96, 0x257de0, 0x84b9f3, 0xefefef, 0xf7a98a, 0xe0543a, 0x97201c],
        }
    }

    pub fn lut(self) -> [Color32; 256] {
        let s = self.stops();
        std::array::from_fn(|i| {
            let t = i as f32 / 255.0 * (s.len() - 1) as f32;
            let k = (t as usize).min(s.len() - 2);
            let f = t - k as f32;
            let ch = |sh: u32| {
                let (a, b) = ((s[k] >> sh & 255) as f32, (s[k + 1] >> sh & 255) as f32);
                (a + (b - a) * f).round() as u8
            };
            Color32::from_rgb(ch(16), ch(8), ch(0))
        })
    }
}
