'use strict';
// ui.js — topbar stats (supply, tokens/min, unit count) and the minimap (terrain + dots).
const UIOverlay = (() => {
  let mmCache = { key: null, canvas: null };

  function setStat(id, txt) {
    const el = document.getElementById(id);
    if (el) el.textContent = txt;
  }

  function updateStats(state) {
    const m = state.map || {};
    const feed = window.UnitFeed ? UnitFeed.mockUnits(performance.now(), m) : (m.units || []);
    const live = feed.length;
    let cap = 0;
    for (const b of m.buildings || []) cap += b.capacity || 0;
    setStat('st-units', String(live));
    setStat('st-supply', cap ? live + '/' + cap : 'n/a');
    setStat('st-tokens', m.tokensPerMin != null ? m.tokensPerMin + '/min' : 'n/a');
  }

  // top-down minimap terrain, cached per world extent
  function terrainImage(n) {
    if (mmCache.key === n && mmCache.canvas) return mmCache.canvas;
    const S = 180, cv = document.createElement('canvas');
    cv.width = S; cv.height = S;
    const g = cv.getContext('2d');
    const noise = Terrain.makeNoise(0x1412 + n);
    const cell = S / n;
    for (let y = 0; y < n; y++) {
      for (let x = 0; x < n; x++) {
        const h = Terrain.heightAt(noise, x, y);
        g.fillStyle = h === 0 ? '#2c3a4a' : Terrain.tileColor(h, 0, ((x * 7 + y * 13) % 5) / 2 - 1);
        g.fillRect(x * cell, y * cell, Math.ceil(cell), Math.ceil(cell));
      }
    }
    mmCache = { key: n, canvas: cv };
    return cv;
  }

  function drawMinimap(state) {
    const mm = document.getElementById('minimap');
    if (!mm || !mm.getContext) return;
    const g = mm.getContext('2d');
    const S = mm.width, n = state.worldN || 24;
    const px = (wx) => (wx / n) * S, py = (wy) => (wy / n) * S;
    g.clearRect(0, 0, S, S);
    g.drawImage(terrainImage(n), 0, 0, S, S);
    const m = state.map || {};
    // buildings as class-coloured dots
    const cls = { Command: '#e0c060', Barracks: '#7da05f', Supply: '#c8843c', Robotics: '#5f8fa8', Infra: '#8a939d' };
    for (const b of m.buildings || []) {
      const a = state.anchorFor(b.id) || { x: 0, y: 0 };
      g.fillStyle = cls[b.class] || '#8a939d';
      g.fillRect(px(a.x) - 2, py(a.y) - 2, 5, 5);
    }
    // units as small dots (mock feed positions)
    const feed = window.UnitFeed ? UnitFeed.mockUnits(performance.now(), m) : [];
    g.fillStyle = '#e8eef4';
    for (const u of feed) {
      if (u.state === 'kia') continue;
      const a = state.anchorFor(u.homeId) || { x: 0, y: 0 };
      g.fillRect(px(a.x) + 3, py(a.y) + 3, 2, 2);
    }
    // camera box: world coords of the screen corners
    const c = state.cam;
    const w0 = ISO.toWorld(0, 0, c, state.viewW, state.viewH);
    const w1 = ISO.toWorld(state.viewW, 0, c, state.viewW, state.viewH);
    const w2 = ISO.toWorld(0, state.viewH, c, state.viewW, state.viewH);
    const w3 = ISO.toWorld(state.viewW, state.viewH, c, state.viewW, state.viewH);
    const xs = [w0.wx, w1.wx, w2.wx, w3.wx], ys = [w0.wy, w1.wy, w2.wy, w3.wy];
    const x0 = Math.max(0, Math.min(...xs)), x1 = Math.min(n, Math.max(...xs));
    const y0 = Math.max(0, Math.min(...ys)), y1 = Math.min(n, Math.max(...ys));
    g.strokeStyle = 'rgba(232,238,244,0.85)';
    g.lineWidth = 1;
    g.strokeRect(px(x0) + 0.5, py(y0) + 0.5, px(x1) - px(x0) - 1, py(y1) - py(y0) - 1);
  }

  function draw(ctx, state) {
    updateStats(state);
    drawMinimap(state);
  }

  return { draw };
})();
window.Draw = window.Draw || {};
window.Draw.ui = (ctx, state) => UIOverlay.draw(ctx, state);
if (typeof module !== 'undefined') module.exports = UIOverlay;