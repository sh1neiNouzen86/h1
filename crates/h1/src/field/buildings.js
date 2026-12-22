'use strict';
// M2: one command center + production houses as iso boxes (roof, vents, lights),
// build-up / idle / working states, and a queue strip above each building
// (model name, capacity, used slots). Plan-overlay houses with cap 0 draw as
// ghost foundations. All coordinates are screen-space via ISO.toScreen.
const Buildings = (() => {
  const BUILD_MS = 1400;
  const seen = new Map(); // id -> first-seen ms (build-up animation)

  const CLASSES = {
    Command:  { base: '#4e5f52', roof: '#3b4a3f', trim: '#9fc3a8' },
    Nexus:    { base: '#5a6e5a', roof: '#475847', trim: '#8fae8f' },
    Barracks: { base: '#6e6252', roof: '#57493c', trim: '#a89a80' },
    Robotics: { base: '#5c6672', roof: '#454e58', trim: '#93a3b5' },
    Starport: { base: '#665a6b', roof: '#4f4453', trim: '#a793ab' },
    Supply:   { base: '#7a6f4e', roof: '#5f553b', trim: '#b3a877' },
    Infra:    { base: '#5e5e5e', roof: '#484848', trim: '#9c9c9c' },
  };

  function palette(kind) { return CLASSES[kind] || CLASSES.Infra; }

  function shade(hex, f) {
    const n = parseInt(hex.slice(1), 16);
    const ch = (sh) => Math.min(255, ((n >> sh) & 255) * f) | 0;
    return `rgb(${ch(16)},${ch(8)},${ch(0)})`;
  }

  function progressOf(id, now) {
    if (!seen.has(id)) seen.set(id, now);
    const p = (now - seen.get(id)) / BUILD_MS;
    return p < 1 ? p : 1;
  }

  function statusOf(b) {
    if ((b.activeUnits || 0) > 0) return 'working';
    if ((b.capacity || 0) === 0) return 'foundation';
    return 'idle';
  }

  function poly(ctx, pts, fill, stroke) {
    ctx.beginPath();
    ctx.moveTo(pts[0].x, pts[0].y);
    for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i].x, pts[i].y);
    ctx.closePath();
    ctx.fillStyle = fill; ctx.fill();
    if (stroke) { ctx.strokeStyle = stroke; ctx.lineWidth = 1; ctx.stroke(); }
  }

  // Ghost foundation for plan-overlay houses not yet built (cap 0, no units).
  function drawGhost(ctx, state, a, w, d) {
    const P = (x, y) => ISO.toScreen(x, y, 0, state.cam, state.viewW, state.viewH);
    const c = [P(a.x, a.y), P(a.x + w, a.y), P(a.x + w, a.y + d), P(a.x, a.y + d)];
    ctx.save();
    ctx.setLineDash([5, 4]);
    ctx.strokeStyle = 'rgba(160,175,190,0.55)';
    ctx.lineWidth = 1.5;
    ctx.beginPath();
    ctx.moveTo(c[0].x, c[0].y);
    for (let i = 1; i < 4; i++) ctx.lineTo(c[i].x, c[i].y);
    ctx.closePath();
    ctx.stroke();
    ctx.setLineDash([]);
    ctx.fillStyle = 'rgba(120,135,150,0.10)';
    ctx.fill();
    ctx.restore();
  }
  // One building: iso box (top + two visible faces), roof inset, vents,
  // working lights + steam. prog in (0,1] scales height during build-up.
  function drawBox(ctx, state, a, w, d, h, pal, prog, now, working) {
    const S = (x, y, z) => ISO.toScreen(x, y, z, state.cam, state.viewW, state.viewH);
    const H = h * prog;
    const cx = a.x + w / 2, cy = a.y + d / 2;
    const g = [S(a.x, a.y, 0), S(a.x + w, a.y, 0), S(a.x + w, a.y + d, 0), S(a.x, a.y + d, 0)];
    const t = [S(a.x, a.y, H), S(a.x + w, a.y, H), S(a.x + w, a.y + d, H), S(a.x, a.y + d, H)];
    ctx.save();
    ctx.globalAlpha = 0.35 + 0.65 * Math.min(1, prog * 1.6);
    poly(ctx, [t[1], t[2], g[2], g[1]], shade(pal.base, 0.72), 'rgba(0,0,0,0.35)'); // front-right
    poly(ctx, [t[3], t[2], g[2], g[3]], shade(pal.base, 0.90), 'rgba(0,0,0,0.35)'); // front-left
    poly(ctx, [t[0], t[1], t[2], t[3]], pal.roof, 'rgba(0,0,0,0.4)');               // top
    // roof inset
    if (prog > 0.6) {
      const ix = 0.3, iz = H + 0.5;
      const r = [S(a.x + ix, a.y + ix, iz), S(a.x + w - ix, a.y + ix, iz),
                 S(a.x + w - ix, a.y + d - ix, iz), S(a.x + ix, a.y + d - ix, iz)];
      poly(ctx, r, shade(pal.roof, 1.18), 'rgba(0,0,0,0.3)');
      // vents: two dark slits on the front-right face
      const v1 = S(a.x + w, a.y + d * 0.30, H * 0.35), v2 = S(a.x + w, a.y + d * 0.30, H * 0.55);
      const v3 = S(a.x + w, a.y + d * 0.62, H * 0.35), v4 = S(a.x + w, a.y + d * 0.62, H * 0.55);
      ctx.strokeStyle = 'rgba(10,12,16,0.7)'; ctx.lineWidth = 2;
      ctx.beginPath(); ctx.moveTo(v1.x, v1.y); ctx.lineTo(v2.x, v2.y); ctx.stroke();
      ctx.beginPath(); ctx.moveTo(v3.x, v3.y); ctx.lineTo(v4.x, v4.y); ctx.stroke();
    }
    // working: pulsing light on the roof + steam wisps
    if (working && prog >= 1) {
      const c0 = S(cx, cy, H + 0.6);
      const pulse = 0.5 + 0.5 * Math.sin(now / 450);
      ctx.fillStyle = `rgba(150,230,160,${0.35 + 0.55 * pulse})`;
      ctx.beginPath(); ctx.arc(c0.x, c0.y, 3 * state.cam.zoom + 1, 0, Math.PI * 2); ctx.fill();
      ctx.fillStyle = 'rgba(200,210,220,0.18)';
      for (let i = 0; i < 3; i++) {
        const ph = ((now / 2600) + i / 3) % 1;
        const sp = S(cx + w * 0.3, cy, H + 0.5 + ph * 2.2);
        ctx.beginPath(); ctx.arc(sp.x, sp.y, (2 + ph * 5) * state.cam.zoom, 0, Math.PI * 2); ctx.fill();
      }
    }
    ctx.restore();
  }

  // Queue strip above the building: capacity slots, used slots filled.
  function drawQueueStrip(ctx, state, b, topY, pal) {
    const cap = b.capacity || 0;
    const used = b.activeUnits || 0;
    const slots = Math.max(cap, used);
    const sw = 9, gap = 3, x0 = topY.x - (slots * (sw + gap) - gap) / 2, y0 = topY.y - 26;
    ctx.save();
    ctx.font = '9px ui-monospace, monospace';
    ctx.textAlign = 'center';
    for (let i = 0; i < slots; i++) {
      const x = x0 + i * (sw + gap);
      ctx.fillStyle = i < used ? pal.trim : 'rgba(70,80,92,0.75)';
      ctx.fillRect(x, y0, sw, 5);
      ctx.strokeStyle = 'rgba(0,0,0,0.5)';
      ctx.strokeRect(x + 0.5, y0 + 0.5, sw - 1, 4);
    }
    ctx.fillStyle = 'rgba(210,220,230,0.85)';
    ctx.fillText((b.model || b.name) + (cap ? ` ${used}/${cap}` : ''), topY.x, y0 - 4);
    ctx.restore();
  }

  function entryFor(b) {
    // footprint and height by class; command center is the largest
    const big = b.class === 'Command';
    return { b, w: big ? 3 : 2, d: big ? 3 : 2, h: big ? 5 : 3, kind: b.class };
  }

  function collect(state) {
    const m = state.map || {};
    const out = [];
    const now = performance.now();
    const cc = (m.command_centers || [])[0];
    if (cc) {
      const a = state.anchorFor('command-center') || { x: state.worldN / 2 - 1.5, y: state.worldN / 2 - 1.5 };
      out.push({ b: { id: 'command-center', name: cc.name || 'Command Center', class: 'Command',
                      model: cc.model || null, activeUnits: 1, capacity: 1 },
                 a, prog: progressOf('command-center', now), working: true });
    }
    for (const b of m.buildings || []) {
      out.push({ b, a: state.anchorFor(b.id), prog: progressOf(b.id, now),
                 working: statusOf(b) === 'working' });
    }
    out.sort((p, q) => (p.a.x + p.a.y) - (q.a.x + q.a.y)); // depth: back to front
    return out;
  }

  function draw(ctx, state) {
    for (const e of collect(state)) {
      const ent = entryFor(e.b);
      const pal = palette(e.b.class);
      if (statusOf(e.b) === 'foundation' && e.prog >= 1) {
        drawGhost(ctx, state, e.a, ent.w, ent.d);
      } else {
        drawBox(ctx, state, e.a, ent.w, ent.d, ent.h, pal, e.prog, performance.now(), e.working);
      }
      if (e.prog >= 1) {
        const topY = ISO.toScreen(e.a.x + ent.w / 2, e.a.y + ent.d / 2, ent.h,
                                  state.cam, state.viewW, state.viewH);
        drawQueueStrip(ctx, state, e.b, topY, pal);
        ctx.save();
        ctx.font = '10px ui-monospace, monospace';
        ctx.textAlign = 'center';
        ctx.fillStyle = 'rgba(220,228,236,0.75)';
        ctx.fillText(e.b.name, topY.x, topY.y + 8);
        ctx.restore();
      }
    }
  }

  return { draw, statusOf, progressOf };
})();

const Draw = window.Draw || {};
Draw.buildings = (ctx, state) => Buildings.draw(ctx, state);
window.Draw = Draw;
