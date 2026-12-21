// M3 pure-function tests: walk path, depth sort, hp colour, ring placement.
import { test } from 'node:test';
import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const UL = require('../../src/field/unitlogic.js');

test('walkPath is an L: starts at from, ends at to, Manhattan legs only', () => {
  const p = UL.walkPath({ x: 2, y: 3 }, { x: 9, y: 11 });
  assert.equal(p.length, 3);
  assert.deepEqual(p[0], { x: 2, y: 3 });
  assert.deepEqual(p[2], { x: 9, y: 11 });
  assert.equal(p[1].x, 9); assert.equal(p[1].y, 3);
  assert.equal(UL.pathLength(p), 7 + 8);
});

test('pointAlongPath interpolates and clamps', () => {
  const p = UL.walkPath({ x: 0, y: 0 }, { x: 4, y: 4 }); // length 8
  assert.deepEqual(UL.pointAlongPath(p, 0), { x: 0, y: 0 });
  assert.deepEqual(UL.pointAlongPath(p, 1), { x: 4, y: 4 });
  assert.deepEqual(UL.pointAlongPath(p, -1), { x: 0, y: 0 });
  assert.deepEqual(UL.pointAlongPath(p, 0.25), { x: 2, y: 0 }); // quarter along first leg
  const mid = UL.pointAlongPath(p, 0.5); // 4 tiles in -> corner
  assert.deepEqual(mid, { x: 4, y: 0 });
});

test('hpTier/hpColor thresholds: green >50, amber <=50, red <=10', () => {
  assert.equal(UL.hpTier(51), 'green');
  assert.equal(UL.hpTier(50), 'amber');
  assert.equal(UL.hpTier(11), 'amber');
  assert.equal(UL.hpTier(10), 'red');
  assert.equal(UL.hpTier(0), 'red');
  assert.ok(/^#[0-9a-f]{6}$/i.test(UL.hpColor(60)));
  assert.notEqual(UL.hpColor(60), UL.hpColor(40));
});

test('depthSort orders by depth key and does not mutate input', () => {
  const a = [{ key: 5, id: 'a' }, { key: 1, id: 'b' }, { key: 3, id: 'c' }];
  const sorted = UL.depthSort(a);
  assert.deepEqual(sorted.map((e) => e.id), ['b', 'c', 'a']);
  assert.equal(a[0].id, 'a'); // input untouched
});

test('ringPlacement stays off the building: radius kept, points distinct', () => {
  const c = { x: 5, y: 5 };
  const seen = new Set();
  for (let i = 0; i < 6; i++) {
    const p = UL.ringPlacement(c, i, 6, 2.2);
    const r = Math.hypot(p.x - c.x, p.y - c.y);
    assert.ok(Math.abs(r - 2.2) < 1e-9, 'radius preserved');
    seen.add(p.x.toFixed(3) + ':' + p.y.toFixed(3));
  }
  assert.equal(seen.size, 6, 'all ring slots distinct');
});

test('patrolPoint circles the home at fixed radius', () => {
  for (const t of [0, 0.25, 0.5, 0.75]) {
    const p = UL.patrolPoint({ x: 10, y: 10 }, t, 3);
    assert.ok(Math.abs(Math.hypot(p.x - 10, p.y - 10) - 3) < 1e-9);
  }
});