'use strict';
// walkable.js — bridges terrain heights -> Pathing grid, with caches.
// Units must cross land only: no water tiles, no cliff steps (|dh| >= 2).
// Pure-ish (reads Terrain/Pathing globals); memoised so the render loop stays cheap.
const Walkable = (() => {
  const MAX_CACHED = 512;
  const gridCache = new Map();   // "seed:n" -> grid
  const routeCache = new Map();  // "seed|from>to" -> path array | null

  function seedOf(state) {
    return state.terrainSeed || (0x1412 + (state.worldN || 12));
  }

  function keyOf(state) {
    return seedOf(state) + ':' + (state.worldN || 12);
  }

  // walk grid for the current world; recomputed only when terrain changes
  function grid(state) {
    const k = keyOf(state);
    let g = gridCache.get(k);
    if (g) return g;
    const n = state.worldN || 12;
    const heights = Terrain.heights(seedOf(state), n);
    g = Pathing.buildGrid(heights, n);
    gridCache.clear();
    gridCache.set(k, g);
    routeCache.clear();
    return g;
  }

  function tileKey(p) {
    return Math.round(p.x) + ',' + Math.round(p.y);
  }

  // walkable route in tile space from -> to; falls back to a straight leg
  // when the two points are on disconnected land (island or deep water).
  function route(state, from, to) {
    const rk = keyOf(state) + '|' + tileKey(from) + '>' + tileKey(to);
    if (routeCache.has(rk)) return routeCache.get(rk);
    let path = Pathing.route(state, grid(state), from, to);
    if (!path) path = [{ x: from.x, y: from.y }, { x: to.x, y: to.y }];
    if (routeCache.size >= MAX_CACHED) routeCache.delete(routeCache.keys().next().value);
    routeCache.set(rk, path);
    return path;
  }

  // is a tile standable at all (used for spawn checks and the minimap)
  function standable(state, x, y) {
    const g = grid(state);
    const ix = Math.round(x), iy = Math.round(y);
    if (ix < 0 || iy < 0 || ix > g.n || iy > g.n) return false;
    return g.walk[ix][iy];
  }

  // ground elevation (iso z) under a world point, so units sit on the hillside
  function groundZ(state, x, y) {
    const h = Terrain.heights(seedOf(state), state.worldN || 12);
    const ix = Math.max(0, Math.min(state.worldN || 12, Math.round(x)));
    const iy = Math.max(0, Math.min(state.worldN || 12, Math.round(y)));
    return h[ix][iy];
  }

  return { grid, route, standable, groundZ, tileKey };
})();
if (typeof module !== 'undefined') module.exports = Walkable;