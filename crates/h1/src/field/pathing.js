'use strict';
// pathing.js — walkability grid + A*-free BFS pathfinding on tile space.
// Walkable = land (height > 0) and no cliff step (|dh| < 2) against a neighbor.
// Pure functions, no DOM: exercised by node --test.
const Pathing = (() => {
  // heights[x][y] as produced by Terrain.heightAt
  function buildGrid(heights, n) {
    const walk = [];
    for (let x = 0; x <= n; x++) {
      walk[x] = [];
      for (let y = 0; y <= n; y++) walk[x][y] = false;
    }
    for (let x = 0; x <= n; x++) {
      for (let y = 0; y <= n; y++) {
        if (heights[x][y] <= 0) continue; // water
        let ok = true;
        for (const [dx, dy] of [[1, 0], [-1, 0], [0, 1], [0, -1]]) {
          const nx = x + dx, ny = y + dy;
          if (nx < 0 || ny < 0 || nx > n || ny > n) continue;
          if (Math.abs(heights[x][y] - heights[nx][ny]) >= 2) { ok = false; break; } // cliff
        }
        walk[x][y] = ok;
      }
    }
    return { n, walk };
  }

  function snapWalkable(grid, p) {
    // nearest walkable tile to p (spiral search), or null
    const x0 = Math.round(p.x), y0 = Math.round(p.y);
    if (x0 >= 0 && y0 >= 0 && x0 <= grid.n && y0 <= grid.n && grid.walk[x0][y0]) {
      return { x: x0, y: y0 };
    }
    for (let r = 1; r <= grid.n + 2; r++) {
      for (let dy = -r; dy <= r; dy++) {
        for (let dx = -r; dx <= r; dx++) {
          if (Math.max(Math.abs(dx), Math.abs(dy)) !== r) continue;
          const x = x0 + dx, y = y0 + dy;
          if (x < 0 || y < 0 || x > grid.n || y > grid.n) continue;
          if (grid.walk[x][y]) return { x, y };
        }
      }
    }
    return null;
  }

  // BFS shortest walkable path; deterministic neighbor order; returns
  // corner-simplified waypoints [from, ..., to] or null if unreachable.
  function findPath(grid, from, to) {
    const s = snapWalkable(grid, from), t = snapWalkable(grid, to);
    if (!s || !t) return null;
    if (s.x === t.x && s.y === t.y) return [s];
    const N = grid.n + 1;
    const prev = new Int32Array(N * N).fill(-1);
    const key = (x, y) => x * N + y;
    const queue = [key(s.x, s.y)];
    prev[key(s.x, s.y)] = key(s.x, s.y); // self marks visited
    let found = false;
    while (queue.length && !found) {
      const k = queue.shift();
      const x = Math.floor(k / N), y = k % N;
      for (const [dx, dy] of [[1, 0], [-1, 0], [0, 1], [0, -1]]) {
        const nx = x + dx, ny = y + dy;
        if (nx < 0 || ny < 0 || nx > grid.n || ny > grid.n || !grid.walk[nx][ny]) continue;
        const nk = key(nx, ny);
        if (prev[nk] !== -1) continue;
        prev[nk] = k;
        if (nx === t.x && ny === t.y) { found = true; break; }
        queue.push(nk);
      }
    }
    if (!found) return null;
    // reconstruct
    const raw = [];
    let k = key(t.x, t.y);
    while (k !== key(s.x, s.y)) {
      raw.push({ x: Math.floor(k / N), y: k % N });
      k = prev[k];
    }
    raw.push(s);
    raw.reverse();
    // corner simplification: drop collinear midpoints
    const out = [raw[0]];
    for (let i = 1; i < raw.length - 1; i++) {
      const a = raw[i - 1], b = raw[i], c = raw[i + 1];
      const collinear = (a.x === b.x && b.x === c.x) || (a.y === b.y && b.y === c.y);
      if (!collinear) out.push(b);
    }
    out.push(raw[raw.length - 1]);
    return out;
  }

  // path as float points: same as Pathing.findPath but starting/ending at exact p
  function route(state, grid, from, to) {
    const path = findPath(grid, from, to);
    if (!path) return null;
    const first = path[0], last = path[path.length - 1];
    if (Math.abs(from.x - first.x) + Math.abs(from.y - first.y) > 1e-6) path.unshift({ ...from });
    if (Math.abs(to.x - last.x) + Math.abs(to.y - last.y) > 1e-6) path.push({ ...to });
    return path;
  }

  return { buildGrid, snapWalkable, findPath, route };
})();
if (typeof module !== 'undefined') module.exports = Pathing;