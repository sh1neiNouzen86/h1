'use strict';
// Seeded Perlin noise + cached isometric terrain layer (offscreen canvas).
const Terrain = (() => {
  function mulberry(seed) {
    let a = seed >>> 0;
    return function () {
      a |= 0; a = (a + 0x6d2b79f5) | 0;
      let t = Math.imul(a ^ (a >>> 15), 1 | a);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
  }
  function makeNoise(seed) {
    const rnd = mulberry(seed);
    const perm = new Uint8Array(512);
    const p = Array.from({ length: 256 }, (_, i) => i);
    for (let i = 255; i > 0; i--) {
      const j = Math.floor(rnd() * (i + 1));
      [p[i], p[j]] = [p[j], p[i]];
    }
    for (let i = 0; i < 512; i++) perm[i] = p[i & 255];
    const fade = (t) => t * t * t * (t * (t * 6 - 15) + 10);
    const grad = (h, x, y) => {
      switch (h & 7) {
        case 0: return x + y; case 1: return -x + y;
        case 2: return x - y; case 3: return -x - y;
        case 4: return x; case 5: return -x;
        case 6: return y; default: return -y;
      }
    };
    function perlin(x, y) {
      const X = Math.floor(x) & 255, Y = Math.floor(y) & 255;
      const xf = x - Math.floor(x), yf = y - Math.floor(y);
      const u = fade(xf), v = fade(yf);
      const aa = perm[perm[X] + Y], ab = perm[perm[X] + Y + 1];
      const ba = perm[perm[X + 1] + Y], bb = perm[perm[X + 1] + Y + 1];
      const l1 = grad(aa, xf, yf) + u * (grad(ba, xf - 1, yf) - grad(aa, xf, yf));
      const l2 = grad(ab, xf, yf - 1) + u * (grad(bb, xf - 1, yf - 1) - grad(ab, xf, yf - 1));
      return l1 + v * (l2 - l1);
    }
    function fbm(x, y, oct = 4) {
      let v = 0, amp = 1, f = 1, norm = 0;
      for (let i = 0; i < oct; i++) {
        v += perlin(x * f, y * f) * amp;
        norm += amp; amp *= 0.5; f *= 2;
      }
      return v / norm;
    }
    return { perlin, fbm };
  }
  // height in elevation steps for a world tile
  function heightAt(noise, wx, wy) {
    const h = noise.fbm(wx * 0.06, wy * 0.06, 4);
    return Math.max(0, Math.round((h + 1) * 3)); // 0..6 steps
  }
  // muted earth palette by elevation; slope darkens, water below step 0
  const PALETTE = [
    [58, 66, 52], [72, 80, 62], [88, 94, 72], [104, 108, 84],
    [118, 118, 94], [128, 126, 104], [138, 136, 116],
  ];
  function tileColor(h, slope, jitter) {
    const c = PALETTE[Math.min(PALETTE.length - 1, h)];
    const shade = 1 - Math.min(0.35, slope * 0.12);
    const j = 1 + jitter * 0.06;
    return `rgb(${Math.round(c[0] * shade * j)},${Math.round(c[1] * shade * j)},${Math.round(c[2] * shade * j)})`;
  }
  // Render terrain to an offscreen canvas covering iso bounds [0..n, 0..n].
  // Returns { canvas, minX, minY, maxX, maxY } in iso pixel space.
  // deterministic height grid for a world, memoised (pathing and unit
  // placement need the same numbers the painter used)
  const HEIGHT_CACHE = new Map();
  function heights(seed, n) {
    const k = seed + ':' + n;
    let h = HEIGHT_CACHE.get(k);
    if (h) return h;
    const noise = makeNoise(seed);
    h = [];
    for (let x = 0; x <= n; x++) {
      h[x] = [];
      for (let y = 0; y <= n; y++) h[x][y] = heightAt(noise, x, y);
    }
    if (HEIGHT_CACHE.size > 8) HEIGHT_CACHE.clear();
    HEIGHT_CACHE.set(k, h);
    return h;
  }

  function render(seed, n) {
    const hs = heights(seed, n);
    let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
    for (let x = 0; x <= n; x++) {
      for (let y = 0; y <= n; y++) {
        const h = hs[x][y];
        const p = ISO.isoPoint(x, y, 0);
        const p2 = ISO.isoPoint(x, y, h);
        minX = Math.min(minX, p2.x - ISO.tileW / 2);
        maxX = Math.max(maxX, p.x + ISO.tileW / 2);
        minY = Math.min(minY, p2.y);
        maxY = Math.max(maxY, p.y + ISO.tileH / 2 + 6 * ISO.zScale);
      }
    }
    const w = Math.ceil(maxX - minX) + 4, h = Math.ceil(maxY - minY) + 4;
    const canvas = document.createElement('canvas');
    canvas.width = w; canvas.height = h;
    const g = canvas.getContext('2d');
    g.translate(-minX, -minY);
    const rnd = mulberry(seed ^ 0x9e37);
    // painter: back to front (x+y ascending), cliff sides then top
    for (let s = 0; s <= 2 * n; s++) {
      for (let x = Math.max(0, s - n); x <= Math.min(n, s); x++) {
        const y = s - x;
        const hC = hs[x][y];
        const hE = x + 1 <= n ? hs[x + 1][y] : hC;
        const hS = y + 1 <= n ? hs[x][y + 1] : hC;
        const jit = rnd();
        // east cliff face (toward +x)
        if (hC > hE) {
          const a = ISO.isoPoint(x + 1, y, hC), b = ISO.isoPoint(x + 1, y + 1, hC),
                c = ISO.isoPoint(x + 1, y + 1, hE), d = ISO.isoPoint(x + 1, y, hE);
          g.fillStyle = shadeFace(hC, hE, 0.72);
          quad(g, [a, b, c, d]);
        }
        // south cliff face (toward +y)
        if (hC > hS) {
          const a = ISO.isoPoint(x, y + 1, hC), b = ISO.isoPoint(x + 1, y + 1, hC),
                c = ISO.isoPoint(x + 1, y + 1, hS), d = ISO.isoPoint(x, y + 1, hS);
          g.fillStyle = shadeFace(hC, hS, 0.55);
          quad(g, [a, b, c, d]);
        }
        // top face
        const slope = Math.abs(hC - hE) + Math.abs(hC - hS);
        const p = ISO.isoPoint(x, y, hC);
        g.fillStyle = tileColor(hC, slope, jit);
        quad(g, [
          ISO.isoPoint(x, y, hC), ISO.isoPoint(x + 1, y, hC),
          ISO.isoPoint(x + 1, y + 1, hC), ISO.isoPoint(x, y + 1, hC),
        ]);
        // subtle tile seam
        g.strokeStyle = 'rgba(0,0,0,0.08)';
        g.lineWidth = 1;
        g.beginPath();
        g.moveTo(p.x + ISO.tileW / 2, p.y + ISO.tileH / 2);
        g.lineTo(p.x + ISO.tileW, p.y + ISO.tileH);
        g.stroke();
      }
    }
    return { canvas, minX, minY, maxX, maxY };
  }
  function quad(g, pts) {
    g.beginPath();
    g.moveTo(pts[0].x, pts[0].y);
    for (let i = 1; i < pts.length; i++) g.lineTo(pts[i].x, pts[i].y);
    g.closePath();
    g.fill();
  }
  function shadeFace(hC, hE, k) {
    const c = PALETTE[Math.min(PALETTE.length - 1, hC)];
    return `rgb(${Math.round(c[0] * k)},${Math.round(c[1] * k)},${Math.round(c[2] * k)})`;
  }
  return { makeNoise, heightAt, heights, render, tileColor };
})();
