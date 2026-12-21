"use strict";
// canvas_mirror.js: live read-only screen mirror for one tile (M2).
// Reuses the same /v1/screen/<session> JSON the terminals tab renders.

function mirrorToken() {
  const tok = new URLSearchParams(location.search).get("tok") || "";
  const q = tok ? "?tok=" + encodeURIComponent(tok) : "";
  return { q, headers: tok ? { Authorization: "Bearer " + tok } : {} };
}

class CanvasMirror {
  constructor(bodyEl, name) {
    this.name = name;
    this.el = bodyEl;
    this.pre = document.createElement("pre");
    this.pre.className = "mirror";
    bodyEl.appendChild(this.pre);
  }

  async update() {
    const { q, headers } = mirrorToken();
    const r = await fetch("/v1/screen/" + encodeURIComponent(this.name) + q, {
      headers, cache: "no-store",
    });
    if (!r.ok) return;
    const d = await r.json();
    this.pre.textContent = (d.lines || []).join("\n");
  }
}

// One shared poller: refreshes all registered mirrors, throttled and
// event-driven (fast path off /v1/events, slow path keeps it fresh anyway).
const CanvasMirrorPoller = {
  mirrors: new Set(),
  pending: null,
  register(mirror) { this.mirrors.add(mirror); },
  unregister(mirror) { this.mirrors.delete(mirror); },

  refresh() {
    if (this.pending || document.hidden || !this.mirrors.size) return;
    this.pending = Promise.all(
      [...this.mirrors].map((m) => m.update().catch(() => {})),
    ).finally(() => { this.pending = null; });
  },

  schedule() {
    if (this.pending) return;
    this.pending = Promise.resolve().then(() => {
      this.pending = null;
      this.refresh();
    });
  },

  start() {
    this.refresh();
    setInterval(() => this.refresh(), 1000);
    if (typeof EventSource !== "undefined") {
      const { q } = mirrorToken();
      const es = new EventSource("/v1/events" + q);
      es.onmessage = () => this.schedule();
    }
  },
};

window.CanvasMirror = CanvasMirror;
window.CanvasMirrorPoller = CanvasMirrorPoller;