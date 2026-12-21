// probe.js — headless diagnostics for the field page (text-only agent, no vision).
// usage: node probe.js http://127.0.0.1:PORT/index.html?token=mock [waitMs]
const { chromium } = require('playwright');
(async () => {
  const url = process.argv[2];
  const wait = Number(process.argv[3] || 2500);
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM || '/usr/bin/chromium', args: ['--no-sandbox', '--use-gl=swiftshader'] });
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  const errors = [];
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text().slice(0, 200)); });
  page.on('pageerror', (e) => errors.push('pageerror: ' + String(e).slice(0, 200)));
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(wait);
  const out = await page.evaluate(() => {
    const dbg = {};
    try { const t = Terrain.render(0x141e, 12); dbg.render = t && t.canvas ? 'ok' : 'null'; }
    catch (e) { dbg.render = 'throw: ' + String(e.stack || e).slice(0, 300); }
    try { dbg.heights = Terrain.heights(0x141e, 12)[0].length; } catch (e) { dbg.heights = 'throw: ' + String(e).slice(0, 120); }
    try { dbg.walkable = typeof Walkable; dbg.pathing = typeof Pathing; } catch (e) { dbg.walkable = 'throw'; }
    const s = window.Field && window.Field.state;
    if (!s) return { noField: true, globals: {
      Field: typeof window.Field, ISO: typeof window.ISO, Terrain: typeof window.Terrain,
      Walkable: typeof window.Walkable, Pathing: typeof window.Pathing, Units: typeof window.Units,
      UnitFeed: typeof window.UnitFeed, Draw: window.Draw && Object.keys(window.Draw),
      href: location.href } };
    const g = (typeof Walkable !== 'undefined') ? Walkable.grid(s) : null;
    const units = [];
    const feed = UnitFeed.mockUnits(performance.now(), s.map || {});
    for (const u of feed.slice(0, 12)) {
      const c = Units.buildingCenter(s, u.homeId);
      const p = Units.positionOf(s, u, c, 0, 1, performance.now() / 1000);
      const ok = g ? Walkable.standable(s, p.x, p.y) : null;
      units.push({ id: u.id, role: u.role, hp: u.hp, state: u.state, x: +p.x.toFixed(2), y: +p.y.toFixed(2), walkable: ok });
    }
    // frame cost: render 30 frames into an offscreen canvas
    const t0 = performance.now();
    for (let i = 0; i < 30; i++) { s.dirty = true; }
    const cv = document.createElement('canvas');
    cv.width = s.viewW; cv.height = s.viewH;
    const ctx = cv.getContext('2d');
    const r0 = performance.now();
    for (let i = 0; i < 10; i++) {
      ctx.fillStyle = '#101318'; ctx.fillRect(0, 0, cv.width, cv.height);
      Draw.buildings(ctx, s); Draw.units(ctx, s); Draw.ui(ctx, s);
    }
    return { dbg,
      worldN: s.worldN, units: units.length, sample: units,
      buildings: (s.map && s.map.buildings || []).length,
      zones: (s.map && s.map.zones || []).length,
      msPerDraw: +((performance.now() - r0) / 10).toFixed(2),
      notice: (document.getElementById('notice') || {}).textContent,
      terrain: !!(s.terrain && s.terrain.canvas),
    };
  });
  console.log(JSON.stringify({ errors: errors.slice(0, 5), ...out }, null, 1));
  await browser.close();
})();