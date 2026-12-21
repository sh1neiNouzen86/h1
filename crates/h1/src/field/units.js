'use strict';
// units.js — M3: unit placement, walking loop, role sprites, health bars, state visuals.
// Reads role/hp/state from UnitFeed (mock) until the engine publishes them.
const Units = (() => {
  // walking loop durations in seconds: out, work-at-target, back, pause-at-home
  const LOOP = { out: 6, work: 4, back: 6, pause: 3 };
  const RING_R = 2.2; // ring radius so units never stand on the building footprint

  // walkable route from -> to (land only), with a straight-leg fallback
  function route(state, from, to) {
    return Walkable.route(state, from, to);
  }

  function buildingCenter(state, homeId) {
    const a = state.anchorFor(homeId) || { x: 6, y: 6 };
    const m = state.map || {};
    const b = (m.buildings || []).find((x) => x.id === homeId);
    const big = b && b.class === 'Command';
    const w = big ? 3 : 2, d = big ? 3 : 2;
    return { x: a.x + w / 2, y: a.y + d / 2, w, d };
  }

  // current tile position of a unit at time t (seconds since page load)
  function positionOf(state, u, center, slot, count, t) {
    if (u.state === 'stalled' || u.state === 'errored' || u.state === 'kia') {
      return UnitLogic.ringPlacement(center, slot, count, RING_R); // parked at home
    }
    if (u.role === 'scout') {
      // scouts range widely but still on foot: snap the patrol ring to land
      const raw = UnitLogic.patrolPoint(center, (t + u.seed % 10) / 10, 4.5);
      const g = Walkable.grid(state);
      const snap = Pathing.snapWalkable(g, raw);
      return snap || raw;
    }
    if (u.role === 'warrior') {
      const path = route(state, center, u.target);
      const p = Math.min(1, t / 8 + (u.seed % 50) / 100);
      return UnitLogic.pointAlongPath(path, p);
    }
    // worker: home -> objective -> home loop
    const cyc = LOOP.out + LOOP.work + LOOP.back + LOOP.pause;
    const p = ((t + u.seed % cyc) % cyc);
    if (p < LOOP.out) {
      return UnitLogic.pointAlongPath(route(state, center, u.target), p / LOOP.out);
    }
    if (p < LOOP.out + LOOP.work) return { ...u.target };
    if (p < LOOP.out + LOOP.work + LOOP.back) {
      return UnitLogic.pointAlongPath(route(state, u.target, center),
        (p - LOOP.out - LOOP.work) / LOOP.back);
    }
    return UnitLogic.ringPlacement(center, slot, count, RING_R);
  }

  function isMoving(u, t) {
    if (u.state !== 'working') return false;
    if (u.role === 'scout') return true;
    if (u.role === 'warrior') return t < 8;
    const cyc = LOOP.out + LOOP.work + LOOP.back + LOOP.pause;
    const p = (t % cyc);
    return p < LOOP.out || (p > LOOP.out + LOOP.work && p < LOOP.out + LOOP.work + LOOP.back);
  }

  // ---- sprites (original, procedural, small iso-ish shapes) ----
  function sprite(ctx, role, x, y, s, tint, t) {
    ctx.save();
    ctx.translate(x, y);
    ctx.scale(s, s);
    const step = Math.sin(t * 6) > 0 ? 1 : 0; // walk bob
    ctx.fillStyle = 'rgba(0,0,0,0.35)';
    ctx.beginPath(); ctx.ellipse(0, 2, 7, 3.5, 0, 0, Math.PI * 2); ctx.fill();
    if (role === 'worker') { // SCV-style hauler: boxy body, visor, haul arm
      ctx.fillStyle = '#7d8894'; ctx.fillRect(-5, -10 + step, 10, 9);
      ctx.fillStyle = tint; ctx.fillRect(-5, -10 + step, 10, 3);
      ctx.fillStyle = '#2b3138'; ctx.fillRect(-3, -8 + step, 6, 2); // visor
      ctx.fillStyle = '#59616b'; ctx.fillRect(4, -7 + step, 3, 6);  // arm
      ctx.fillStyle = '#8a939d'; ctx.fillRect(5, -2, 4, 3);         // canister
    } else if (role === 'warrior') { // armed humanoid: torso, helmet, rifle
      ctx.fillStyle = '#5f6b58'; ctx.fillRect(-4, -11 + step, 8, 8);
      ctx.fillStyle = '#454f40'; ctx.fillRect(-4, -14 + step, 8, 4); // helmet
      ctx.fillStyle = tint; ctx.fillRect(-4, -14 + step, 8, 1.5);    // role stripe
      ctx.fillStyle = '#20251f'; ctx.fillRect(-1, -13 + step, 4, 2);
      ctx.fillStyle = '#2c3136'; ctx.fillRect(3, -9 + step, 6, 2);   // rifle
      ctx.fillStyle = '#3a4136'; ctx.fillRect(-4, -3, 3, 3 + step);  // legs
      ctx.fillRect(1, -3, 3, 4 - step);
    } else { // scout: slim body, antenna, radar dish
      ctx.fillStyle = '#6f7d8c'; ctx.fillRect(-3, -9 + step, 6, 7);
      ctx.fillStyle = '#39414a'; ctx.fillRect(-3, -12 + step, 6, 3); // head
      ctx.fillStyle = tint; ctx.fillRect(-3, -12 + step, 6, 1.5);    // role stripe
      ctx.strokeStyle = '#9aa5b0'; ctx.lineWidth = 1;
      ctx.beginPath(); ctx.moveTo(2, -12 + step); ctx.lineTo(5, -18 + step); ctx.stroke();
      ctx.fillStyle = '#c8503c'; ctx.fillRect(4, -19 + step, 2, 2);  // dish tip
      ctx.fillStyle = 'rgba(120,140,160,0.5)';
      ctx.beginPath(); ctx.arc(5, -18 + step, 3, -0.6, 1.2); ctx.stroke();
    }
    ctx.restore();
  }

  function healthBar(ctx, x, y, s, hp) {
    const w = 16 * s, h = 3 * Math.max(0.6, s);
    const col = UnitLogic.hpColor(hp);
    ctx.fillStyle = 'rgba(10,12,15,0.8)';
    ctx.fillRect(x - w / 2, y, w, h);
    ctx.fillStyle = col;
    ctx.fillRect(x - w / 2 + 0.5, y + 0.5, (w - 1) * Math.max(0, Math.min(1, hp / 100)), h - 1);
  }

  function drawKia(ctx, x, y, s, t) {
    ctx.save(); ctx.globalAlpha = 0.55;
    ctx.fillStyle = '#3a3f45';
    ctx.beginPath(); ctx.ellipse(x, y, 6 * s, 3 * s, 0, 0, Math.PI * 2); ctx.fill(); // wreck mound
    ctx.strokeStyle = '#8a939d'; ctx.lineWidth = 2 * s;
    ctx.beginPath(); ctx.moveTo(x, y); ctx.lineTo(x, y - 10 * s);
    ctx.moveTo(x - 3 * s, y - 7 * s); ctx.lineTo(x + 3 * s, y - 7 * s); ctx.stroke(); // tombstone cross
    ctx.restore();
  }

  function drawSmoke(ctx, x, y, s, t) {
    ctx.save(); ctx.fillStyle = 'rgba(150,155,160,0.45)';
    for (let i = 0; i < 3; i++) {
      const ph = (t * 0.8 + i / 3) % 1;
      ctx.beginPath();
      ctx.arc(x + Math.sin(ph * 9 + i) * 2 * s, y - (6 + ph * 14) * s, (1.5 + ph * 2.5) * s, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.restore();
  }

  function drawZoneMark(ctx, state, z) {
    const p = ISO.toScreen(z.anchor.x, z.anchor.y, 0, state.cam, state.viewW, state.viewH);
    const s = state.cam.zoom;
    ctx.save();
    ctx.strokeStyle = '#9aa5b0'; ctx.lineWidth = 1.5 * s;
    ctx.beginPath(); ctx.moveTo(p.x, p.y); ctx.lineTo(p.x, p.y - 16 * s); ctx.stroke();
    ctx.fillStyle = '#c8843c';
    ctx.beginPath();
    ctx.moveTo(p.x, p.y - 16 * s); ctx.lineTo(p.x + 9 * s, p.y - 13 * s); ctx.lineTo(p.x, p.y - 10 * s);
    ctx.closePath(); ctx.fill();
    if (z.name) {
      ctx.font = (10 * Math.max(0.9, s)) + 'px ui-monospace, monospace';
      ctx.textAlign = 'center';
      ctx.fillStyle = 'rgba(220,228,236,0.8)';
      ctx.fillText(z.name, p.x, p.y + 12 * s);
    }
    ctx.restore();
  }

  function draw(ctx, state) {
    const map = state.map || {};
    for (const z of map.zones || []) if (z.anchor) drawZoneMark(ctx, state, z);
    const now = performance.now();
    const t = now / 1000;
    const feed = UnitFeed.mockUnits(now, map);
    const byHome = {};
    for (const u of feed) (byHome[u.homeId] = byHome[u.homeId] || []).push(u);
    const entries = [];
    for (const homeId in byHome) {
      const list = byHome[homeId];
      const center = buildingCenter(state, homeId);
      list.forEach((u, slot) => {
        const pos = positionOf(state, u, center, slot, list.length, t);
        const z = Walkable.groundZ(state, pos.x, pos.y);
        const p = ISO.toScreen(pos.x, pos.y, z, state.cam, state.viewW, state.viewH);
        entries.push({ key: ISO.depthKey(pos.x, pos.y), u, p, slot });
      });
    }
    for (const e of UnitLogic.depthSort(entries)) {
      const { u, p } = e;
      const s = state.cam.zoom * 1.8; // RTS-readable unit size
      if (u.state === 'kia') { drawKia(ctx, p.x, p.y, s, t); continue; }
      const tint = { worker: '#d9a44a', warrior: '#7da05f', scout: '#5f8fa8' }[u.role];
      if (u.state === 'errored') {
        ctx.save(); ctx.globalAlpha = 0.7;
        sprite(ctx, u.role, p.x, p.y, s, tint, 0);
        ctx.restore();
        drawSmoke(ctx, p.x, p.y - 6 * s, s, t);
        continue;
      }
      sprite(ctx, u.role, p.x, p.y, s, tint, isMoving(u, t) ? t : 0);
      healthBar(ctx, p.x, p.y - 20 * s, s, u.hp);
      if (u.state === 'stalled') {
        const left = Math.max(0, (u.stallUntil - now) / 1000);
        const pulse = 0.5 + 0.5 * Math.sin(t * 5);
        ctx.save();
        ctx.strokeStyle = 'rgba(200,80,60,' + (0.4 + 0.5 * pulse) + ')';
        ctx.lineWidth = 2 * s;
        ctx.beginPath(); ctx.ellipse(p.x, p.y, 9 * s, 5 * s, 0, 0, Math.PI * 2); ctx.stroke();
        ctx.fillStyle = '#e8b0a4'; ctx.font = (9 * Math.max(0.8, s)) + 'px ui-monospace, monospace';
        ctx.textAlign = 'center';
        ctx.fillText('stalled ' + left.toFixed(0) + 's', p.x, p.y + 14 * s);
        ctx.restore();
      }
    }
  }

  return { draw, positionOf, isMoving, buildingCenter };
})();
window.Draw = window.Draw || {};
window.Draw.units = (ctx, state) => Units.draw(ctx, state);
if (typeof module !== 'undefined') module.exports = Units;