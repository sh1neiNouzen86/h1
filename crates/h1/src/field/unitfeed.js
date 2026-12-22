'use strict';
// unitfeed.js — mock unit feed (role, hp, state) until the engine publishes them.
// Deterministic: same id+time bucket -> same values, so visuals are testable.
const UnitFeed = (() => {
  const ROLES = ['worker', 'warrior', 'scout'];
  const STATES = ['working', 'idle', 'stalled', 'errored', 'kia'];

  function hash(str) {
    let h = 2166136261;
    for (let i = 0; i < str.length; i++) { h ^= str.charCodeAt(i); h = Math.imul(h, 16777619); }
    return h >>> 0;
  }
  // crude deterministic 0..1 from two ints
  function rnd(a, b) { return ((hash(String(a)) ^ hash(String(b))) % 1000) / 1000; }

  // one mock unit for building b at global slot i (roles/states cycle globally)
  function makeUnit(b, i, map) {
    const id = b.id + '/u' + i;
    const role = ROLES[i % ROLES.length];
    const zones = (map && map.zones) || [];
    const zi = i % Math.max(1, zones.length);
    const target = zones.length
      ? { x: zones[zi].anchor.x, y: zones[zi].anchor.y }
      : { x: b.id.length % 5 + 14, y: (b.id.length * 2 + i) % 5 + 14 };
    // states: mostly working, plus one stalled (countdown), one errored, one KIA
    const kind = i % 5;
    const state = ['working', 'idle', 'kia', 'stalled', 'errored'][kind];
    const hp = state === 'kia' ? 0 : Math.round(20 + rnd(id, Math.floor(Date.now() / 60000)) * 80);
    return {
      id, role, state, hp,
      homeId: b.id, // units.js resolves this to the building anchor
      target,
      seed: hash(id) % 997,
      stallUntil: state === 'stalled' ? Date.now() + 5000 + rnd(id, 1) * 5000 : 0,
    };
  }

  // feed for the whole map: each working building spawns up to 2 units
  function mockUnits(now, map) {
    const out = [];
    let k = 0;
    for (const b of (map && map.buildings) || []) {
      if ((b.activeUnits || 0) === 0 && (b.capacity || 0) === 0) continue; // foundation
      const n = Math.min(2, Math.max(1, b.activeUnits || 1));
      for (let i = 0; i < n; i++) out.push(makeUnit(b, k++, map));
    }
    return out;
  }

  return { mockUnits, makeUnit, ROLES, STATES };
})();
if (typeof window !== 'undefined') window.UnitFeed = UnitFeed;
if (typeof module !== 'undefined') module.exports = UnitFeed;