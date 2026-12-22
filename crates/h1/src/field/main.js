'use strict';
// main.js — boot, data fetch, camera input, render loop, classic fallback.
const Field = (() => {
  const params = new URLSearchParams(location.search);
  if (params.get('view') === 'classic') {
    location.replace('/battlefield/classic' + location.search);
    return { started: false };
  }
  const token = params.get('token');
  const tokenQuery = token ? '?token=' + encodeURIComponent(token) : '';
  const authHeaders = token ? { Authorization: 'Bearer ' + token } : {};

  const board = document.getElementById('board');
  const bg = board.getContext('2d');
  const minimap = document.getElementById('minimap');
  const mm = minimap.getContext('2d');
  const noticeEl = document.getElementById('notice');
  const detailsEl = document.getElementById('details');

  const state = {
    map: null,
    cam: { px: 0, py: 0, zoom: 1 },
    viewW: 0, viewH: 0,
    terrain: null, // {canvas,minX,minY}
    worldN: 24,    // terrain extent in tiles
    sel: new Set(),
    hover: null,
    drag: null,
    keys: new Set(),
    dirty: true,
    lastFrame: 0,
    frameMs: 0,
  };

  function resize() {
    state.viewW = window.innerWidth;
    state.viewH = window.innerHeight;
    board.width = state.viewW; board.height = state.viewH;
    state.dirty = true;
  }

  function applyMap(map) {
    state.map = map;
    rebuildTerrain();
    state.dirty = true;
  }

  function rebuildTerrain() {
    // world extent from buildings/zones/units, min 12 tiles
    let n = 12;
    const pts = collectAnchorPoints();
    for (const p of pts) n = Math.max(n, Math.ceil(Math.max(p.x, p.y)) + 6);
    n = Math.min(64, Math.max(12, n));
    state.worldN = n;
    state.terrainSeed = 0x1412 + n;
    state.terrain = Terrain.render(state.terrainSeed, n);
    if (!state.fittedOnce) fitView();
  }

  function collectAnchorPoints() {
    const pts = [];
    const m = state.map;
    if (!m) return pts;
    for (const b of m.buildings || []) {
      const a = anchorFor(b.id);
      pts.push(a);
    }
    for (const z of m.zones || []) {
      if (z.anchor) pts.push(z.anchor);
    }
    return pts;
  }

  function anchorFor(id) {
    // deterministic hash placement within world; overridden by localStorage drag
    const saved = loadLayout()[id];
    if (saved) return saved;
    let h = 2166136261;
    for (let i = 0; i < id.length; i++) { h ^= id.charCodeAt(i); h = Math.imul(h, 16777619); }
    const n = state.worldN - 4;
    return {
      x: 2 + ((h >>> 8) % n) + ((h >>> 20) % 2) * 0.5,
      y: 2 + ((h >>> 16) % n) + ((h >>> 4) % 2) * 0.5,
    };
  }

  function fitView() {
    const pts = isoBoundsPoints();
    state.cam = ISO.fitCamera(pts, state.viewW, state.viewH);
    state.fittedOnce = true;
    state.dirty = true;
  }

  function isoBoundsPoints() {
    const pts = [];
    const n = state.worldN;
    pts.push(ISO.isoPoint(0, 0, 0), ISO.isoPoint(n, 0, 0), ISO.isoPoint(0, n, 0), ISO.isoPoint(n, n, 0));
    return pts;
  }

  async function refresh() {
    try {
      const r = await fetch('/v1/map' + tokenQuery, { headers: authHeaders, cache: 'no-store' });
      if (!r.ok) throw new Error('HTTP ' + r.status);
      applyMap(await r.json());
      noticeEl.textContent = '';
    } catch (e) {
      noticeEl.textContent = state.map ? 'offline — showing last frame' : 'map unavailable';
    }
  }
  let timer = null;
  function startPolling() { timer = setInterval(refresh, 5000); }

  // ---- camera input ----
  function bindInput() {
    window.addEventListener('resize', resize);
    board.addEventListener('wheel', (e) => {
      e.preventDefault();
      state.cam = ISO.zoomAt(state.cam, e.clientX, e.clientY, e.deltaY < 0 ? 1.15 : 1 / 1.15, state.viewW, state.viewH);
      state.dirty = true;
    }, { passive: false });
    board.addEventListener('mousedown', (e) => {
      if (e.button === 1 || e.button === 2 || state.keys.has(' ')) {
        state.drag = { mode: 'pan', x: e.clientX, y: e.clientY, cam: { ...state.cam } };
        e.preventDefault();
      } else if (e.button === 0) {
        state.drag = { mode: 'select', x: e.clientX, y: e.clientY, moved: false };
      }
    });
    window.addEventListener('mousemove', (e) => {
      if (state.drag) {
        if (state.drag.mode === 'pan') {
          state.cam.px = state.drag.cam.px - (e.clientX - state.drag.x);
          state.cam.py = state.drag.cam.py - (e.clientY - state.drag.y);
          state.dirty = true;
        } else if (state.drag.mode === 'select') {
          if (Math.abs(e.clientX - state.drag.x) + Math.abs(e.clientY - state.drag.y) > 4) state.drag.moved = true;
        }
      } else {
        state.hover = pickAt(e.clientX, e.clientY);
        state.dirty = true;
      }
    });
    window.addEventListener('mouseup', (e) => {
      if (state.drag && state.drag.mode === 'select' && !state.drag.moved) {
        selectAt(state.drag.x, state.drag.y, e.shiftKey);
      } else if (state.drag && state.drag.mode === 'select' && state.drag.moved) {
        boxSelect(state.drag, e.clientX, e.clientY);
      }
      state.drag = null;
      state.dirty = true;
    });
    board.addEventListener('dblclick', () => fitView());
    board.addEventListener('contextmenu', (e) => e.preventDefault());
    window.addEventListener('keydown', (e) => {
      if (e.key === ' ') state.keys.add(' ');
      else state.keys.add(e.key.toLowerCase());
      if (e.key === 'Escape') { state.sel.clear(); state.dirty = true; }
    });
    window.addEventListener('keyup', (e) => state.keys.delete(e.key === ' ' ? ' ' : e.key.toLowerCase()));
    document.getElementById('btn-fit').addEventListener('click', fitView);
    document.getElementById('btn-reset').addEventListener('click', () => {
      localStorage.removeItem(LAYOUT_KEY);
      rebuildTerrain();
      fitView();
    });
    minimap.addEventListener('mousedown', (e) => minimapMove(e));
    minimap.addEventListener('mousemove', (e) => { if (state.drag && state.drag.mode === 'mm') minimapMove(e); });
  }

  const LAYOUT_KEY = 'h1.field.layout.v1';
  function loadLayout() {
    try { return JSON.parse(localStorage.getItem(LAYOUT_KEY)) || {}; }
    catch { return {}; }
  }

  function minimapMove(e) {
    const r = minimap.getBoundingClientRect();
    const n = state.worldN;
    const wx = ((e.clientX - r.left) / r.width) * n;
    const wy = ((e.clientY - r.top) / r.height) * n;
    const p = ISO.isoPoint(wx, wy, 0);
    state.cam.px = p.x; state.cam.py = p.y;
    state.dirty = true;
  }

  function tickKeys(dt) {
    const sp = 480 * dt / state.cam.zoom;
    let dx = 0, dy = 0;
    if (state.keys.has('arrowleft') || state.keys.has('a')) dx += sp;
    if (state.keys.has('arrowright') || state.keys.has('d')) dx -= sp;
    if (state.keys.has('arrowup') || state.keys.has('w')) dy += sp;
    if (state.keys.has('arrowdown') || state.keys.has('s')) dy -= sp;
    if (dx || dy) {
      state.cam.px += dx; state.cam.py += dy;
      state.dirty = true;
    }
  }

  function pickAt(sx, sy) { return null; } // implemented by selection step
  function selectAt(sx, sy, additive) { state.sel.clear(); state.dirty = true; }
  function boxSelect(drag, ex, ey) { state.sel.clear(); state.dirty = true; }

  function frame(now) {
    const dt = Math.min(0.1, (now - state.lastFrame) / 1000 || 0.016);
    state.lastFrame = now;
    tickKeys(dt);
    if (state.dirty) { render(); state.dirty = false; }
    requestAnimationFrame(frame);
  }

  function render() {
    bg.fillStyle = '#101318';
    bg.fillRect(0, 0, state.viewW, state.viewH);
    if (state.terrain) {
      const t = state.terrain;
      const p = ISO.isoPoint(0, 0, 0);
      // terrain cache drawn with camera transform
      bg.save();
      bg.translate((t.minX - state.cam.px) * state.cam.zoom + state.viewW / 2,
                  (t.minY - state.cam.py) * state.cam.zoom + state.viewH / 2);
      bg.scale(state.cam.zoom, state.cam.zoom);
      bg.drawImage(t.canvas, 0, 0);
      bg.restore();
    }
    Draw.buildings(bg, state);
    Draw.units(bg, state);
    Draw.ui(bg, state);
  }

  function start() {
    state.anchorFor = anchorFor;
    resize();
    bindInput();
    refresh();
    startPolling();
    requestAnimationFrame(frame);
  }

  return { state, start, applyMap, anchorFor, LAYOUT_KEY, loadLayout };
})();
window.Field = Field;
if (window.Field && window.Field.started !== false) window.Field.start();
