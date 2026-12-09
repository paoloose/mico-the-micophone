//! `desktop.toml`: presentation only, written by the window and never read by the daemon.
//! Where modules sit on the Patch, which are collapsed, and what part of the canvas is in
//! view. Moving a module never changes the sound.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Version of `desktop.toml`. Version 2 had the Studio grid, which is ignored.
pub const DESKTOP_VERSION: u32 = 3;

/// Position of a module on the Patch (canvas points, top-left).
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
    /// Module positions by node id. Modules without one are laid out automatically.
    pub routing: BTreeMap<String, NodePos>,
    /// Modules showing only their title bar.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub collapsed: BTreeSet<String>,
    /// The part of the canvas in view: min x, min y, max x, max y.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch_view: Option<[f32; 4]>,
    /// Widths of modules that were resized (canvas points).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub widths: BTreeMap<String, f32>,
}

impl Default for Desktop {
    fn default() -> Self {
        Self {
            desktop_version: DESKTOP_VERSION,
            routing: BTreeMap::new(),
            collapsed: BTreeSet::new(),
            patch_view: None,
            widths: BTreeMap::new(),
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
                d.desktop_version = DESKTOP_VERSION;
                d.routing.retain(|_, p| p.x.is_finite() && p.y.is_finite());
                d.widths.retain(|_, w| w.is_finite() && *w > 0.0);
                if d.patch_view.is_some_and(|v| {
                    v.iter().any(|x| !x.is_finite()) || v[2] <= v[0] || v[3] <= v[1]
                }) {
                    d.patch_view = None;
                }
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
    fn a_version_2_file_keeps_its_positions_and_drops_the_grid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.toml");
        std::fs::write(
            &path,
            "desktop_version = 2\n[workspace]\n[[workspace.sections]]\nsection = \"output\"\n\
             cell = { x = 0, y = 0, w = 4, h = 6 }\n[routing.mic]\nx = 40.0\ny = 70.0\n\
             [routing_colors]\nmic = [1, 2, 3]\n",
        )
        .unwrap();
        let d = Desktop::load(&path);
        assert_eq!(d.desktop_version, DESKTOP_VERSION);
        assert_eq!(d.routing["mic"], NodePos { x: 40.0, y: 70.0 });
        d.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("workspace") && !text.contains("routing_colors"),
            "{text}"
        );
    }

    #[test]
    fn round_trips_and_refuses_newer_files() {
        let mut d = Desktop::default();
        d.routing.insert("mic".into(), NodePos { x: 10.0, y: 20.0 });
        d.collapsed.insert("board".into());
        d.patch_view = Some([0.0, 0.0, 800.0, 600.0]);
        d.widths.insert("gate".into(), 320.0);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("desktop.toml");
        d.save(&p).unwrap();
        assert_eq!(Desktop::load(&p), d);
        std::fs::write(&p, "desktop_version = 99").unwrap();
        assert_eq!(Desktop::load(&p), Desktop::default());
        std::fs::write(&p, "patch_view = [0.0, 0.0, -1.0, 5.0]").unwrap();
        assert_eq!(Desktop::load(&p).patch_view, None);
        std::fs::write(&p, "[widths]\ngate = -5.0\nmeter = 300.0\n").unwrap();
        let w = Desktop::load(&p).widths;
        assert_eq!((w.get("gate"), w.get("meter")), (None, Some(&300.0)));
    }
}
