"use strict";
// h1 canvas view: pan/zoom world, session tiles, view switch seam (M1).

const TOKEN = new URLSearchParams(location.search).get("tok") || "";

// Pure viewport transform helpers (tested server-side in canvas_view.rs too).
function applyView(v) {
  const world = document.getElementById("world");
  const links = document.getElementById("links");
  world.style.transform = `translate(${v.tx}px,${v.y ? v.ty : v.ty}px) scale(${v.k})`;
  links.style.transform = world.style.transform;
}
function screenToWorld(v, sx, sy) {
  return { x: (sx - v.tx) / v.k, y: (sy - v.ty) / v.k };
}
function zoomAt(v, sx, sy, factor) {
  const k = Math.min(4, Math.max(0.2, v.k * factor));
  const w = screenToWorld(v, sx, sy);
  return { tx: sx - w.x * k, ty: sy - w.y * k, k };
}

const view = { tx: 40, ty: 40, k: 1 };
const tiles = new Map(); // name -> {el, name, x, y, w, h, mirror}
window.canvasTiles = tiles; // view switch persist reads this
const savedLayout = new Map(); // name -> {x, y, w, h} from the last session
const interact = window.createCanvasInteract(() => view, () => tiles);
const links = window.createCanvasLinks(() => view, () => tiles, () => links.redraw());
window.canvasLinks = links; // saveLayout reads this for the links payload

function tileHtml(name, st) {
  return `<div class="hd">${name} <span class="st">${st || ""}</span></div><div class="bd"></div><div class="rs"></div>`;
}

function addTile(name, st) {
  if (tiles.has(name)) return;
  const n = tiles.size;
  const el = document.createElement("div");
  el.className = "tile";
  el.innerHTML = tileHtml(name, st);
  el.dataset.name = name;
  document.getElementById("world").appendChild(el);
  const t = { el, name, x: 60 + (n % 5) * 260, y: 60 + Math.floor(n / 5) * 160, w: 240, h: 140 };
  const saved = savedLayout.get(name);
  if (saved) window.applyTileRect(t, saved.x, saved.y, saved.w, saved.h);
  else window.applyTileRect(t, t.x, t.y, t.w, t.h);
  const mirror = new window.CanvasMirror(el.querySelector(".bd"), name);
  t.mirror = mirror;
  window.CanvasMirrorPoller.register(mirror);
  interact.bind(el, t);
  links.attachTile(t);
  tiles.set(name, t);
}

async function refreshSessions() {
  const r = await fetch("/v1/sessions" + (TOKEN ? "?tok=" + encodeURIComponent(TOKEN) : ""), {
    headers: TOKEN ? { Authorization: "Bearer " + TOKEN } : {},
  });
  if (!r.ok) return;
  const list = await r.json();
  const live = new Set();
  for (const s of list) {
    if (!s.name) continue;
    live.add(s.name);
    addTile(s.name, s.state);
  }
  for (const [name, t] of tiles) {
    if (!live.has(name)) {
      window.CanvasMirrorPoller.unregister(t.mirror);
      t.el.remove();
      tiles.delete(name);
      links.prune();
    }
  }
  links.redraw(); // links to dead tiles are gone
}

// pan with drag, zoom at cursor
let panning = null;
addEventListener("pointerdown", (e) => {
  if (e.target.closest(".tile") || e.target.closest("#bar")) return;
  panning = { sx: e.clientX, sy: e.clientY, tx: view.tx, ty: view.ty };
});
addEventListener("pointermove", (e) => {
  if (!panning) return;
  view.tx = panning.tx + e.clientX - panning.sx;
  view.ty = panning.ty + e.clientY - panning.sy;
  applyView(view);
});
addEventListener("pointerup", () => { panning = null; });
addEventListener("wheel", (e) => {
  e.preventDefault();
  view = zoomAt(view, e.clientX, e.clientY, e.deltaY < 0 ? 1.1 : 0.9);
  applyView(view);
}, { passive: false });

document.getElementById("viewbtn").onclick = () => {
  const sw = window.canvasViewSwitch;
  sw.setMode(sw.getMode() === "canvas" ? "rts" : "canvas");
};

// M2/M3 startup: restore the saved layout (tiles + links) first.
async function fetchCanvasPayload() {
  const { q, headers } = window.layoutAuth ? window.layoutAuth() : {};
  const r = await fetch("/v1/canvas/layout" + (q || ""), { headers: headers || {}, cache: "no-store" });
  return r.ok ? r.json() : {};
}
fetchCanvasLayout().then((rows) => {
  for (const r of rows) if (r && r.name) savedLayout.set(r.name, r);
  return fetchCanvasPayload();
}).then((d) => {
  links.load(d && d.links);
  links.redraw();
  // M4: restore the remembered view (canvas | rts) from the layout payload.
  if (window.canvasViewSwitch) window.canvasViewSwitch.setMode((d && d.view) || "canvas", { skipPersist: true });
  window.CanvasMirrorPoller.start();
  refreshSessions();
  setInterval(refreshSessions, 5000);
});
