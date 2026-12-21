//! Canvas tile layout persistence (M2).
//!
//! The layout (tile positions/sizes) lives in a small JSON file inside h1's
//! home directory (`H1_HOME`, else `~/.h1`), so a page reload restores the
//! exact arrangement. Pure load/save plus a path resolver, all tested.

use std::path::PathBuf;

use crate::canvas_links::{Link, dedupe};
use crate::canvas_view::TileRect;
use serde::{Deserialize, Serialize};

/// One persisted tile: which session it shows and where it sits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TileLayout {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl TileLayout {
    pub fn rect(&self) -> TileRect {
        TileRect {
            x: self.x,
            y: self.y,
            w: self.w,
            h: self.h,
        }
    }

    pub fn from_rect(name: String, r: TileRect) -> Self {
        Self {
            name,
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
        }
    }
}

/// The whole canvas layout: one entry per tile plus the links between them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Layout {
    #[serde(default)]
    pub tiles: Vec<TileLayout>,
    #[serde(default)]
    pub links: Vec<Link>,
    /// Which view the page was last showing: "canvas" or "rts".
    #[serde(default)]
    pub view: String,
}

/// Normalize a view string; anything unknown falls back to the canvas view.
pub fn normalize_view(v: &str) -> &'static str {
    match v.trim() {
        "rts" => "rts",
        _ => "canvas",
    }
}

impl Layout {
    pub fn load(path: &std::path::Path) -> Layout {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, text)
    }

    /// Remember a tile's rect, replacing any previous entry for the name.
    pub fn put(&mut self, tile: TileLayout) {
        self.tiles.retain(|t| t.name != tile.name);
        self.tiles.push(tile);
    }

    /// Add a link, ignoring duplicates (same from/to pair).
    pub fn put_link(&mut self, link: Link) -> bool {
        if self.links.contains(&link) {
            return false;
        }
        self.links.push(link);
        true
    }

    /// Remove a tile and every link touching it (a dead tile takes its links).
    pub fn remove_tile(&mut self, name: &str) {
        self.tiles.retain(|t| t.name != name);
        self.links.retain(|l| !l.touches(name));
    }

    /// Dedupe the link list in place.
    pub fn dedupe_links(&mut self) {
        self.links = dedupe(std::mem::take(&mut self.links));
    }
}

/// Where the layout file lives: `<h1 home>/canvas-layout.json`.
pub fn layout_path() -> PathBuf {
    crate::battleplan::cli::h1_home().join("canvas-layout.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_round_trips_through_json() {
        let dir = std::env::temp_dir().join(format!("h1-canvas-layout-{}", std::process::id()));
        let path = dir.join("canvas-layout.json");
        let _ = std::fs::remove_dir_all(&dir);

        let mut layout = Layout::default();
        layout.put(TileLayout::from_rect(
            "unit-1".into(),
            TileRect {
                x: 60.0,
                y: 80.0,
                w: 240.0,
                h: 140.0,
            },
        ));
        layout.put(TileLayout::from_rect(
            "unit-1".into(),
            TileRect {
                x: 300.0,
                y: 20.0,
                w: 300.0,
                h: 200.0,
            },
        ));
        layout.put(TileLayout::from_rect(
            "unit-2".into(),
            TileRect {
                x: 10.0,
                y: 10.0,
                w: 160.0,
                h: 100.0,
            },
        ));
        assert_eq!(layout.tiles.len(), 2); // put replaced the duplicate

        layout.save(&path).expect("save");
        let loaded = Layout::load(&path);
        assert_eq!(loaded, layout);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn links_round_trip_and_dedupe_and_die_with_tile() {
        let mut layout = Layout::default();
        layout.put(TileLayout::from_rect(
            "a".into(),
            TileRect {
                x: 0.0,
                y: 0.0,
                w: 240.0,
                h: 140.0,
            },
        ));
        layout.put(TileLayout::from_rect(
            "b".into(),
            TileRect {
                x: 300.0,
                y: 0.0,
                w: 240.0,
                h: 140.0,
            },
        ));
        assert!(layout.put_link(Link::new("a", "b")));
        assert!(!layout.put_link(Link::new("a", "b"))); // dedupe
        assert!(layout.put_link(Link::new("b", "a")));
        assert_eq!(layout.links.len(), 2);

        let dir = std::env::temp_dir().join(format!("h1-canvas-links-{}", std::process::id()));
        let path = dir.join("canvas-layout.json");
        layout.save(&path).expect("save");
        let mut loaded = Layout::load(&path);
        assert_eq!(loaded, layout); // round-trip keeps links

        loaded.remove_tile("b");
        assert_eq!(
            loaded
                .tiles
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            vec!["a"]
        );
        assert!(loaded.links.is_empty()); // links die with the tile
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn view_normalizes_and_persists() {
        assert_eq!(normalize_view("rts"), "rts");
        assert_eq!(normalize_view("garbage"), "canvas");
        let layout = Layout {
            view: "rts".into(),
            ..Default::default()
        };
        let dir = std::env::temp_dir().join(format!("h1-canvas-view-{}", std::process::id()));
        let path = dir.join("canvas-layout.json");
        layout.save(&path).expect("save");
        assert_eq!(Layout::load(&path).view, "rts");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_broken_file_is_empty_layout() {
        let dir =
            std::env::temp_dir().join(format!("h1-canvas-layout-miss-{}", std::process::id()));
        assert_eq!(Layout::load(&dir.join("nope.json")), Layout::default());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bad.json"), "{not json").unwrap();
        assert_eq!(Layout::load(&dir.join("bad.json")), Layout::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
