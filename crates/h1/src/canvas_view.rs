//! Pure viewport math for the canvas view (M2).
//!
//! These functions mirror `canvas.js` so both stay in sync; the JS side is
//! the renderer, this side lets `cargo test` verify the transform, hit
//! testing and size clamping without a browser.

use serde::{Deserialize, Serialize};

/// Pan/zoom viewport: world point (x, y) maps to screen (x * k + tx, y * k + ty).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct View {
    pub tx: f64,
    pub ty: f64,
    pub k: f64,
}

pub const K_MIN: f64 = 0.2;
pub const K_MAX: f64 = 4.0;
pub const TILE_MIN_W: f64 = 160.0;
pub const TILE_MIN_H: f64 = 100.0;

impl View {
    pub fn new(tx: f64, ty: f64, k: f64) -> Self {
        Self {
            tx,
            ty,
            k: k.clamp(K_MIN, K_MAX),
        }
    }

    /// Screen coordinate -> world coordinate.
    pub fn screen_to_world(&self, sx: f64, sy: f64) -> (f64, f64) {
        ((sx - self.tx) / self.k, (sy - self.ty) / self.k)
    }

    /// Zoom by `factor` keeping screen point (sx, sy) fixed; factor is clamped.
    pub fn zoom_at(&self, sx: f64, sy: f64, factor: f64) -> View {
        let k = (self.k * factor).clamp(K_MIN, K_MAX);
        let (wx, wy) = self.screen_to_world(sx, sy);
        View {
            tx: sx - wx * k,
            ty: sy - wy * k,
            k,
        }
    }
}

/// Axis-aligned tile rectangle in world coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TileRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl TileRect {
    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    /// Clamp size to the tile minimums.
    pub fn clamped(mut self) -> TileRect {
        self.w = self.w.max(TILE_MIN_W);
        self.h = self.h.max(TILE_MIN_H);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_round_trips_screen_and_world() {
        let v = View::new(120.0, 40.0, 2.0);
        let (wx, wy) = v.screen_to_world(320.0, 120.0);
        assert_eq!(wx, 100.0);
        assert_eq!(wy, 40.0);
        // back-transform lands on the original screen point
        assert_eq!(v.k * wx + v.tx, 320.0);
        assert_eq!(v.k * wy + v.ty, 120.0);
    }

    #[test]
    fn zoom_keeps_anchor_fixed_and_clamps_scale() {
        let v = View::new(30.0, 30.0, 1.0);
        let z = v.zoom_at(200.0, 100.0, 2.0);
        assert_eq!(z.k, 2.0);
        let (sx, sy) = (z.k * 170.0 + z.tx, z.k * 70.0 + z.ty);
        assert!((sx - 200.0).abs() < 1e-9);
        assert!((sy - 100.0).abs() < 1e-9);
        assert_eq!(v.zoom_at(0.0, 0.0, 100.0).k, K_MAX);
        assert_eq!(v.zoom_at(0.0, 0.0, 0.001).k, K_MIN);
    }

    #[test]
    fn tile_hit_test_is_half_open() {
        let r = TileRect {
            x: 10.0,
            y: 10.0,
            w: 100.0,
            h: 50.0,
        };
        assert!(r.contains(60.0, 35.0));
        assert!(!r.contains(110.0, 35.0)); // right/bottom edge excluded
        assert!(!r.contains(9.9, 35.0));
    }

    #[test]
    fn tile_size_clamps_to_minimums() {
        let r = TileRect {
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 5.0,
        }
        .clamped();
        assert_eq!(r.w, TILE_MIN_W);
        assert_eq!(r.h, TILE_MIN_H);
    }
}
