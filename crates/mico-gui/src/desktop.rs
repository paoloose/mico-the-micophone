//! `desktop.toml`: presentation only, written by the window and never read by the daemon.
//!
//! Workspace positions use a 12-column grid that grows vertically. Narrow windows
//! present the same sections in reading order. Routing coordinates are independent.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Version of `desktop.toml`.
pub const DESKTOP_VERSION: u32 = 2;
pub const COLUMNS: u16 = 12;
pub const ROWS: u16 = 18;
pub const MAX_ROWS: u16 = 4096;

/// A Workspace section.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SectionId {
    Microphone,
    Output,
    Soundboard,
    NowPlaying,
    /// One plugin instance: the graph node id (the effect id).
    Plugin(String),
}

impl SectionId {
    pub fn key(&self) -> String {
        match self {
            SectionId::Microphone => "microphone".into(),
            SectionId::Output => "output".into(),
            SectionId::Soundboard => "soundboard".into(),
            SectionId::NowPlaying => "now-playing".into(),
            SectionId::Plugin(id) => format!("plugin:{id}"),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "microphone" => SectionId::Microphone,
            "output" => SectionId::Output,
            "soundboard" => SectionId::Soundboard,
            "now-playing" => SectionId::NowPlaying,
            _ => SectionId::Plugin(s.strip_prefix("plugin:").filter(|i| !i.is_empty())?.into()),
        })
    }
}

impl Serialize for SectionId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.key())
    }
}

impl<'de> Deserialize<'de> for SectionId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        SectionId::parse(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown section '{s}'")))
    }
}

/// A rectangle in grid cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Cell {
    pub const fn new(x: u16, y: u16, w: u16, h: u16) -> Self {
        Self { x, y, w, h }
    }

    pub fn overlaps(&self, o: &Cell) -> bool {
        self.x < o.x.saturating_add(o.w)
            && o.x < self.x.saturating_add(self.w)
            && self.y < o.y.saturating_add(o.h)
            && o.y < self.y.saturating_add(self.h)
    }

    /// Clamped into the grid, at least 1×1.
    pub fn clamped(self) -> Cell {
        let w = self.w.clamp(1, COLUMNS);
        let h = self.h.clamp(1, MAX_ROWS);
        Cell {
            x: self.x.min(COLUMNS - w),
            y: self.y.min(MAX_ROWS - h),
            w,
            h,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    pub section: SectionId,
    #[serde(flatten)]
    pub cell: Cell,
    /// Hidden sections keep their place for when they are shown again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    #[serde(default, rename = "section")]
    pub sections: Vec<Placement>,
}

impl Default for Layout {
    /// Microphone and Output on the left, Soundboard and Now Playing on the right.
    fn default() -> Self {
        let p = |section, cell| Placement {
            section,
            cell,
            hidden: false,
        };
        Layout {
            sections: vec![
                p(SectionId::Microphone, Cell::new(0, 0, 5, 7)),
                p(SectionId::Output, Cell::new(0, 7, 5, 11)),
                p(SectionId::Soundboard, Cell::new(5, 0, 7, 12)),
                p(SectionId::NowPlaying, Cell::new(5, 12, 7, 6)),
            ],
        }
    }
}

impl Layout {
    pub fn get(&self, s: &SectionId) -> Option<&Placement> {
        self.sections.iter().find(|p| &p.section == s)
    }

    /// Sections in reading order (for narrow windows and keyboard focus).
    pub fn reading_order(&self) -> Vec<&Placement> {
        let mut v: Vec<&Placement> = self.sections.iter().filter(|p| !p.hidden).collect();
        v.sort_by_key(|p| (p.cell.y, p.cell.x));
        v
    }

    pub fn rows(&self) -> u16 {
        self.reading_order()
            .iter()
            .map(|p| p.cell.y.saturating_add(p.cell.h))
            .max()
            .unwrap_or(0)
            .clamp(ROWS, MAX_ROWS)
    }

    /// The first free spot for a `w`×`h` section (top-to-bottom, left-to-right), if any.
    pub fn free_spot(&self, w: u16, h: u16) -> Option<Cell> {
        (0..=self.rows().min(MAX_ROWS.saturating_sub(h)))
            .flat_map(|y| (0..=COLUMNS.saturating_sub(w)).map(move |x| Cell::new(x, y, w, h)))
            .find(|c| {
                !self
                    .sections
                    .iter()
                    .any(|p| !p.hidden && p.cell.overlaps(c))
            })
    }
}

/// Position of a node on the Routing canvas (canvas points, top-left).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NodePos {
    pub x: f32,
    pub y: f32,
}

/// Everything in `desktop.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Desktop {
    pub desktop_version: u32,
    pub workspace: Layout,
    /// Routing canvas node positions by node id. Nodes without one are laid out automatically.
    pub routing: BTreeMap<String, NodePos>,
    /// Custom RGB header colors by routing node id.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub routing_colors: BTreeMap<String, [u8; 3]>,
}

impl Default for Desktop {
    fn default() -> Self {
        Self {
            desktop_version: DESKTOP_VERSION,
            workspace: Layout::default(),
            routing: BTreeMap::new(),
            routing_colors: BTreeMap::new(),
        }
    }
}

impl Desktop {
    /// Loads `desktop.toml`, falling back to defaults when it is missing, unreadable or newer
    /// (presentation is never worth refusing to start over).
    pub fn load(path: &Path) -> Desktop {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Desktop::default();
        };
        match toml::from_str::<Desktop>(&text) {
            Ok(mut d) if d.desktop_version <= DESKTOP_VERSION => {
                for placement in &mut d.workspace.sections {
                    placement.cell = placement.cell.clamped();
                }
                d.desktop_version = DESKTOP_VERSION;
                d
            }
            _ => Desktop::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), mico_config::ConfigError> {
        mico_config::write_atomic(path, &mico_config::to_toml(self), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_layout_fills_the_grid_without_overlap() {
        let l = Layout::default();
        let mut area = 0;
        for (i, a) in l.sections.iter().enumerate() {
            assert_eq!(a.cell, a.cell.clamped(), "{:?} inside the grid", a.section);
            area += a.cell.w * a.cell.h;
            for b in &l.sections[i + 1..] {
                assert!(
                    !a.cell.overlaps(&b.cell),
                    "{:?} / {:?}",
                    a.section,
                    b.section
                );
            }
        }
        assert_eq!(area, COLUMNS * ROWS);
        assert_eq!(l.free_spot(1, 1), Some(Cell::new(0, ROWS, 1, 1)));
    }

    #[test]
    fn loads_v1_layout_and_saves_expanded_rows_as_v2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.toml");
        let original = Desktop {
            desktop_version: 1,
            routing: BTreeMap::from([("mic".into(), NodePos { x: 40.0, y: 70.0 })]),
            ..Desktop::default()
        };
        original.save(&path).unwrap();
        let mut desktop = Desktop::load(&path);
        assert_eq!(desktop.workspace, original.workspace);
        assert_eq!(desktop.routing, original.routing);
        desktop.workspace.sections[0].cell.y = ROWS + 2;
        desktop.save(&path).unwrap();
        assert_eq!(desktop.desktop_version, 2);
        assert_eq!(Desktop::load(&path), desktop);
    }

    #[test]
    fn round_trips_with_plugins_and_positions() {
        let mut d = Desktop::default();
        d.workspace.sections[0].hidden = true;
        d.workspace.sections.push(Placement {
            section: SectionId::Plugin("01JFXEFX00000000000000GATE".into()),
            cell: Cell::new(0, 0, 4, 6),
            hidden: false,
        });
        d.routing.insert("mic".into(), NodePos { x: 10.0, y: 20.0 });
        d.routing_colors.insert("mic".into(), [40, 180, 112]);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("desktop.toml");
        d.save(&p).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(
            text.contains("section = \"plugin:01JFXEFX00000000000000GATE\""),
            "{text}"
        );
        assert_eq!(Desktop::load(&p), d);
        std::fs::write(&p, "desktop_version = 99").unwrap();
        assert_eq!(Desktop::load(&p), Desktop::default());
    }
}
