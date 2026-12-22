"use strict";
// canvas_interact.js: drag tiles by title bar, resize by corner handle,
// persist layout via GET/POST /v1/canvas/layout (M2).

const CANVAS_INTERACT_MIN = { w: 160, h: 90 };

function layoutToken() {
  const tok = new URLSearchParams(location.search).get("tok") || "";
  const q = tok ? "?tok=" + encodeURIComponent(tok) : "";
  return { q, headers: tok ? { Authorization: "Bearer " + tok } : {} };
}

async function fetchLayout() {
  const { q, headers } = layoutToken();
  const r = await fetch("/v1/canvas/layout" + q, { headers, cache: "no-store" });
  if (!r.ok) return [];
  const d = await r.json();
  return Array.isArray(d) ? d : d.tiles || [];
}

async function saveLayout(tiles) {
  const { q, headers } = layoutToken();
  const body = tiles.map((t) => ({ name: t.name, x: t.x, y: t.y, w: t.w, h: t.h }));
  const links = window.canvasLinks ? window.canvasLinks.list() : [];
  const view = window.canvasViewSwitch ? window.canvasViewSwitch.getMode() : "canvas";
  const r = await fetch("/v1/canvas/layout" + q, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...headers },
    body: JSON.stringify({ tiles: body, links, view }),
  });
  return r.ok;
}

function applyTileRect(t, x, y, w, h) {
  t.x = x; t.y = y;
  t.w = Math.max(CANVAS_INTERACT_MIN.w, w);
  t.h = Math.max(CANVAS_INTERACT_MIN.h, h);
  t.el.style.left = t.x + "px";
  t.el.style.top = t.y + "px";
  t.el.style.width = t.w + "px";
  t.el.style.height = t.h + "px";
}

// Drag + resize in world coordinates: screen deltas are divided by the
// current zoom (same math as canvas_view.rs screenToWorld).
function createInteract(getView, getTiles, onChange) {
  let drag = null; // {kind:"move"|"resize", t, sx, sy, x0, y0, w0, h0}

  function begin(e, kind, t) {
    e.preventDefault();
    e.stopPropagation();
    drag = { kind, t, sx: e.clientX, sy: e.clientY, x0: t.x, y0: t.y, w0: t.w, h0: t.h };
  }

  function move(e) {
    if (!drag) return;
    const k = getView().k || 1;
    const dx = (e.clientX - drag.sx) / k;
    const dy = (e.clientY - drag.sy) / k;
    if (drag.kind === "move") {
      applyTileRect(drag.t, drag.x0 + dx, drag.y0 + dy, drag.w0, drag.h0);
    } else {
      applyTileRect(drag.t, drag.x0, drag.y0, drag.w0 + dx, drag.h0 + dy);
    }
  }

  function end() {
    if (!drag) return;
    drag = null;
    saveLayout([...getTiles().values()]).then(onChange).catch(() => {});
  }

  addEventListener("pointermove", move);
  addEventListener("pointerup", end);
  addEventListener("pointercancel", end);

  return {
    // Attach handlers to a tile element once its rect state exists.
    bind(el, t) {
      el.querySelector(".hd").addEventListener("pointerdown", (e) => begin(e, "move", t));
      el.querySelector(".rs").addEventListener("pointerdown", (e) => begin(e, "resize", t));
    },
  };
}

window.fetchCanvasLayout = fetchLayout;
window.layoutAuth = layoutToken;
window.saveCanvasLayout = saveLayout;
window.applyTileRect = applyTileRect;
window.createCanvasInteract = createInteract;