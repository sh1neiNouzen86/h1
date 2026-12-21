// h1 canvas view switch (M4): canvas | rts toggle seam.
// The rts view is mounted lazily as an iframe of the existing field page
// route (/battlefield); the canvas view stays in the DOM, just hidden.
// The chosen view is remembered in the layout payload ("view" field).

(function () {
  const MODES = ["canvas", "rts"];
  let mode = "canvas";
  let rtsEl = null; // iframe holder, created on first rts switch

  function normalize(m) {
    return MODES.includes(m) ? m : "canvas";
  }

  // Lazily mount the field page behind one function, as required by M4.
  function mountRts(el) {
    if (!el) return null;
    if (!el.__iframe) {
      const f = document.createElement("iframe");
      f.src = "/battlefield";
      f.style.cssText =
        "position:fixed;inset:0;width:100%;height:100%;border:0;background:#0d1117;z-index:4;";
      f.title = "rts field view";
      el.appendChild(f);
      el.__iframe = f;
    }
    return el.__iframe;
  }

  function apply() {
    const world = document.getElementById("world");
    const links = document.getElementById("links");
    const canvas = mode === "canvas";
    if (world) world.style.display = canvas ? "" : "none";
    if (links) links.style.display = canvas ? "" : "none";
    if (!canvas) {
      if (!rtsEl) {
        rtsEl = document.createElement("div");
        rtsEl.id = "rtsview";
        document.body.appendChild(rtsEl);
      }
      rtsEl.style.display = "";
      mountRts(rtsEl);
    } else if (rtsEl) {
      rtsEl.style.display = "none";
    }
    const btn = document.getElementById("viewbtn");
    if (btn) btn.textContent = "view: " + mode;
  }

  function setMode(m, opts) {
    mode = normalize(m);
    apply();
    if (!(opts && opts.skipPersist)) persist(mode);
  }

  // Remember the mode in the same layout payload (POST /v1/canvas/layout).
  async function persist(m) {
    try {
      const tiles = window.canvasTiles ? [...window.canvasTiles.values()] : [];
      if (window.saveCanvasLayout) await window.saveCanvasLayout(tiles);
    } catch (_) {
      /* best effort; the mode still applies locally */
    }
  }

  window.canvasViewSwitch = {
    setMode,
    getMode: () => mode,
    mountRts,
    apply,
  };
})();