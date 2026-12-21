'use strict';
// Iso projection + camera math. Pure functions, unit-testable.
const ISO = {
  tileW: 64,
  tileH: 32,
  zScale: 16, // pixels per elevation step
  // world tile coords (+ height in steps) -> iso pixel space (pre-camera)
  isoPoint(wx, wy, wz = 0) {
    return {
      x: (wx - wy) * (ISO.tileW / 2),
      y: (wx + wy) * (ISO.tileH / 2) - wz * ISO.zScale,
    };
  },
  // camera {px,py,zoom}: px/py = screen pixel of world origin before zoom
  toScreen(wx, wy, wz, cam, viewW, viewH) {
    const p = ISO.isoPoint(wx, wy, wz);
    return {
      x: (p.x - cam.px) * cam.zoom + viewW / 2,
      y: (p.y - cam.py) * cam.zoom + viewH / 2,
    };
  },
  // screen pixel -> world tile coords on ground plane (z=0)
  toWorld(sx, sy, cam, viewW, viewH) {
    const ux = (sx - viewW / 2) / cam.zoom + cam.px;
    const uy = (sy - viewH / 2) / cam.zoom + cam.py;
    return {
      wx: ux / (ISO.tileW / 2) / 2 + uy / (ISO.tileH / 2) / 2,
      wy: uy / (ISO.tileH / 2) / 2 - ux / (ISO.tileW / 2) / 2,
    };
  },
  // fit all iso points into the viewport, clamped zoom;
  // centers the iso-space bounding box in the viewport
  fitCamera(points, viewW, viewH, pad = 48) {
    let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
    for (const p of points) {
      if (p.x < minX) minX = p.x;
      if (p.y < minY) minY = p.y;
      if (p.x > maxX) maxX = p.x;
      if (p.y > maxY) maxY = p.y;
    }
    if (!isFinite(minX)) return { px: viewW / 2, py: viewH / 2, zoom: 1 };
    const bw = Math.max(1, maxX - minX) + pad * 2;
    const bh = Math.max(1, maxY - minY) + pad * 2;
    const zoom = ISO.clampZoom(Math.min(viewW / bw, viewH / bh), 0.4, 3);
    const midX = (minX + maxX) / 2;
    const midY = (minY + maxY) / 2;
    // world origin pixel we want centered: mid - (viewW/2)/zoom ... solve px:
    // screen = (mid - px)*zoom + viewW/2 => px = mid - 0 (mid at center)
    return { px: midX, py: midY, zoom };
  },
  clampZoom(z, lo = 0.4, hi = 3) {
    return Math.max(lo, Math.min(hi, z));
  },
  // zoom keeping screen point fixed: cam.px adjusts so world point under cursor stays
  zoomAt(cam, sx, sy, factor, viewW, viewH) {
    const z = ISO.clampZoom(cam.zoom * factor, 0.4, 3);
    if (z === cam.zoom) return cam;
    // world-coord under cursor before
    const wx0 = (sx - viewW / 2) / cam.zoom + cam.px;
    const wy0 = (sy - viewH / 2) / cam.zoom + cam.py;
    // after zoom it must map to same screen point
    return {
      px: wx0 - (sx - viewW / 2) / z,
      py: wy0 - (sy - viewH / 2) / z,
      zoom: z,
    };
  },
  depthKey(wx, wy, wz = 0) {
    return (wx + wy) * 256 + wz * 8 + wx;
  },
};
if (typeof module !== 'undefined') module.exports = ISO;
