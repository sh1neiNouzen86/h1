// pathing tests: walkability + BFS paths avoid water and cliffs.
import { test } from 'node:test';
import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const P = require('../../src/field/pathing.js');

function flat(n, fill = 2) {
  const h = [];
  for (let x = 0; x <= n; x++) { h[x] = []; for (let y = 0; y <= n; y++) h[x][y] = fill; }
  return h;
}

test('water tiles (h<=0) and cliff steps (|dh|>=2) are unwalkable', () => {
  const h = flat(4);
  h[2][2] = 0;   // water
  h[3][2] = 5;   // cliff next to flat 2
  const g = P.buildGrid(h, 4);
  assert.equal(g.walk[2][2], false, 'water unwalkable');
  assert.equal(g.walk[3][2], false, 'tile beside cliff unwalkable');
  assert.equal(g.walk[2][3], false, 'tile below cliff unwalkable');
  assert.equal(g.walk[0][0], true);
});

test('BFS path detours around water and ends at target', () => {
  const h = flat(6);
  for (let y = 0; y <= 6; y++) h[3][y] = 0; // vertical wall of water
  const g = P.buildGrid(h, 6);
  const path = P.findPath(g, { x: 1, y: 3 }, { x: 5, y: 3 });
  assert.ok(path, 'path found');
  assert.deepEqual(path[0], { x: 1, y: 3 });
  assert.deepEqual(path[path.length - 1], { x: 5, y: 3 });
  for (let i = 1; i < path.length; i++) {
    const a = path[i - 1], b = path[i];
    assert.ok(g.walk[a.x][a.y] && g.walk[b.x][b.y], 'every step on walkable tile');
    assert.equal(Math.abs(b.x - a.x) + Math.abs(b.y - a.y), 1, 'unit steps');
  }
});

test('unreachable target returns null', () => {
  const h = flat(4);
  for (let y = 0; y <= 4; y++) h[2][y] = 0; // wall splits the map
  const g = P.buildGrid(h, 4);
  assert.equal(P.findPath(g, { x: 0, y: 0 }, { x: 4, y: 0 }), null);
});

test('snapWalkable finds the nearest walkable tile', () => {
  const h = flat(4);
  h[2][2] = 0;
  const g = P.buildGrid(h, 4);
  const s = P.snapWalkable(g, { x: 2.2, y: 2.2 }); // water snapped to a neighbor
  assert.ok(s && g.walk[s.x][s.y] && Math.max(Math.abs(s.x - 2), Math.abs(s.y - 2)) === 1);
  assert.deepEqual(P.snapWalkable(g, { x: 0.4, y: 0.6 }), { x: 0, y: 1 });
});

test('route keeps exact endpoints and corner-simplified waypoints', () => {
  const h = flat(6);
  const g = P.buildGrid(h, 6);
  const r = P.route(null, g, { x: 0.5, y: 0.5 }, { x: 5.5, y: 4.5 });
  assert.ok(r);
  assert.ok(Math.abs(r[0].x - 0.5) < 1e-6 && Math.abs(r[0].y - 0.5) < 1e-6);
  assert.ok(Math.abs(r[r.length - 1].x - 5.5) < 1e-6 && Math.abs(r[r.length - 1].y - 4.5) < 1e-6);
  // no three consecutive points collinear (already simplified)
  for (let i = 1; i < r.length - 1; i++) {
    const a = r[i - 1], b = r[i], c = r[i + 1];
    assert.ok(!((a.x === b.x && b.x === c.x) || (a.y === b.y && b.y === c.y)), 'no collinear run');
  }
});