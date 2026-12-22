'use strict';
// unitlogic.js — pure M3 logic: walk paths, depth sort, hp colour, ring placement.
// No DOM access here so node --test can exercise it.
const UnitLogic = {
  // Manhattan L-path in tile space: move along x, then along y.
  walkPath(from, to) {
    return [
      { x: from.x, y: from.y },
      { x: to.x, y: from.y },
      { x: to.x, y: to.y },
    ];
  },
  // total length of a path in tiles (Manhattan legs)
  pathLength(path) {
    let len = 0;
    for (let i = 1; i < path.length; i++) {
      len += Math.abs(path[i].x - path[i - 1].x) + Math.abs(path[i].y - path[i - 1].y);
    }
    return len;
  },
  // position at fraction t (0..1) along a path, clamped
  pointAlongPath(path, t) {
    const clamped = Math.max(0, Math.min(1, t));
    const total = UnitLogic.pathLength(path);
    if (total === 0) return { ...path[0] };
    let want = clamped * total;
    for (let i = 1; i < path.length; i++) {
      const a = path[i - 1], b = path[i];
      const leg = Math.abs(b.x - a.x) + Math.abs(b.y - a.y);
      if (want <= leg || i === path.length - 1) {
        const f = leg === 0 ? 1 : Math.min(1, want / leg);
        return { x: a.x + (b.x - a.x) * f, y: a.y + (b.y - a.y) * f };
      }
      want -= leg;
    }
    return { ...path[path.length - 1] };
  },
  // health-bar colour tiers: green >50, amber <=50, red <=10
  hpTier(hp) {
    if (hp <= 10) return 'red';
    if (hp <= 50) return 'amber';
    return 'green';
  },
  hpColor(hp) {
    return { green: '#5fbf6a', amber: '#d9a44a', red: '#c8503c' }[UnitLogic.hpTier(hp)];
  },
  // ring placement around a building so units never stand on its footprint
  ringPlacement(center, index, count, radius) {
    const ang = (index / Math.max(1, count)) * Math.PI * 2 + Math.PI / 4;
    return {
      x: center.x + Math.cos(ang) * radius,
      y: center.y + Math.sin(ang) * radius,
    };
  },
  // stable depth sort for mixed unit/building entries
  depthSort(entries) {
    return entries.slice().sort((a, b) => a.key - b.key);
  },
  // circle patrol for scouts around a home point
  patrolPoint(home, t, radius) {
    const a = t * Math.PI * 2;
    return { x: home.x + Math.cos(a) * radius, y: home.y + Math.sin(a) * radius };
  },
};
if (typeof module !== 'undefined') module.exports = UnitLogic;