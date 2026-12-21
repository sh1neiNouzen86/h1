"use strict";
// canvas_links.js: tile-to-tile links (M3). Kyle draws them by dragging from
// a tile port to another tile, selects with a click, deletes with
// Delete/Backspace, and re-attaches by dragging an endpoint. Links render as
// curves behind the tiles, follow tiles while they move, and persist with the
// layout payload.

const SVGNS = "http://www.w3.org/2000/svg";

function keyOf(from, to) {
  return from + "->" + to;
}

function el(tag, attrs) {
  const e = document.createElementNS(SVGNS, tag);
  for (const k in attrs) e.setAttribute(k, attrs[k]);
  return e;
}

// Port position in world coords: right edge, vertically centered.
function portPos(t) {
  return { x: t.x + t.w, y: t.y + t.h / 2 };
}

function curve(a, b) {
  const dx = Math.max(40, Math.abs(b.x - a.x) / 2);
  return `M ${a.x} ${a.y} C ${a.x + dx} ${a.y}, ${b.x - dx} ${b.y}, ${b.x} ${b.y}`;
}

function createCanvasLinks(getView, getTiles, onSaved) {
  const links = new Map(); // key -> {from, to}
  let selected = null;
  let drag = null; // {mode:"new"|"reattach", from?, key?, end?}

  const svg = () => document.getElementById("links");

  function tileUnder(e) {
    const hit = document.elementFromPoint(e.clientX, e.clientY);
    const t = hit && hit.closest ? hit.closest(".tile") : null;
    return t ? tiles().get(t.dataset.name) : null;
  }
  function tiles() {
    return getTiles();
  }

  function prune() {
    for (const [k, l] of links) {
      if (!tiles().has(l.from) || !tiles().has(l.to)) links.delete(k);
    }
  }

  function save() {
    prune();
    window.saveCanvasLayout([...tiles().values()]).then(onSaved || (() => {})).catch(() => {});
  }

  function add(from, to) {
    if (!from || !to || from === to) return false;
    const k = keyOf(from, to);
    if (links.has(k)) return false;
    links.set(k, { from, to });
    redraw();
    save();
    return true;
  }

  function remove(k) {
    if (links.delete(k)) {
      if (selected === k) selected = null;
      redraw();
      save();
    }
  }

  function redraw() {
    prune();
    const s = svg();
    s.replaceChildren();
    for (const [k, l] of links) {
      const a = portPos(tiles().get(l.from));
      const b = portPos(tiles().get(l.to));
      const p = el("path", {
        d: curve(a, b),
        "data-key": k,
        stroke: selected === k ? "#f0a" : "#58a6ff",
        "stroke-width": selected === k ? 3 : 2,
        fill: "none",
        style: "pointer-events:stroke;cursor:pointer",
      });
      p.addEventListener("pointerdown", (e) => {
        e.stopPropagation();
        selected = k;
        redraw();
      });
      s.appendChild(p);
      for (const end of ["from", "to"]) {
        const pt = end === "from" ? a : b;
        const c = el("circle", {
          cx: pt.x,
          cy: pt.y,
          r: 5,
          fill: "#58a6ff",
          stroke: "#0d1117",
          style: "cursor:crosshair;pointer-events:all",
        });
        c.addEventListener("pointerdown", (e) => {
          e.preventDefault();
          e.stopPropagation();
          drag = { mode: "reattach", key: k, end };
          redraw();
        });
        s.appendChild(c);
      }
    }
    if (drag && drag.mode === "new") {
      s.appendChild(el("path", {
        d: curve(drag.a, drag.b),
        stroke: "#3fb950",
        "stroke-dasharray": "4 3",
        fill: "none",
        "pointer-events": "none",
      }));
    }
  }

  addEventListener("pointermove", (e) => {
    if (!drag) return;
    const v = getView();
    const w = { x: (e.clientX - v.tx) / v.k, y: (e.clientY - v.ty) / v.k };
    if (drag.mode === "new") {
      drag.b = w;
      redraw();
    } else {
      const l = links.get(drag.key);
      const t = tiles().get(drag.end === "from" ? l.to : l.from);
      if (t) {
        drag.b = portPos(t);
        redraw();
      }
    }
  });

  addEventListener("pointerup", (e) => {
    if (!drag) return;
    const d = drag;
    drag = null;
    const target = tileUnder(e);
    if (d.mode === "new") {
      if (target) add(d.from, target.name);
      redraw();
    } else if (target && target.name !== (d.end === "from" ? d.key.split("->")[0] : d.key.split("->")[1])) {
      const l = links.get(d.key);
      links.delete(d.key);
      if (d.end === "from") l.from = target.name;
      else l.to = target.name;
      const k = keyOf(l.from, l.to);
      if (!links.has(k)) links.set(k, l);
      selected = k;
      redraw();
      save();
    } else {
      redraw();
    }
  });

  addEventListener("keydown", (e) => {
    if ((e.key === "Delete" || e.key === "Backspace") && selected) remove(selected);
  });

  // A tile's port starts a new link drag.
  function attachTile(t) {
    if (t.el.querySelector(".port")) return;
    const port = document.createElement("div");
    port.className = "port";
    port.title = "drag to another tile to link";
    port.addEventListener("pointerdown", (e) => {
      e.preventDefault();
      e.stopPropagation();
      const v = getView();
      drag = {
        mode: "new",
        from: t.name,
        a: portPos(t),
        b: { x: (e.clientX - v.tx) / v.k, y: (e.clientY - v.ty) / v.k },
      };
      redraw();
    });
    t.el.appendChild(port);
  }

  return {
    attachTile,
    redraw,
    add,
    remove,
    prune,
    list: () => [...links.values()],
    load(rows) {
      for (const r of rows || []) {
        if (r && r.from && r.to && !links.has(keyOf(r.from, r.to))) {
          links.set(keyOf(r.from, r.to), { from: r.from, to: r.to });
        }
      }
      redraw();
    },
  };
}

window.createCanvasLinks = createCanvasLinks;