"use strict";

(() => {
  const el = (id) => document.getElementById(id);
  const canvas = el("detached-canvas");
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  const errorBanner = el("detached-error");
  const statusEl = el("detached-status");
  const syncEl = el("detached-sync");

  const tauri = window.__TAURI__;
  const invoke = tauri && ((tauri.core && tauri.core.invoke) || tauri.invoke);
  const call = typeof invoke === "function"
    ? (cmd, args) => invoke.call(tauri.core || tauri, cmd, args)
    : null;
  const listen = tauri && tauri.event && typeof tauri.event.listen === "function"
    ? tauri.event.listen.bind(tauri.event)
    : null;

  let knownRevision = 0;
  let zoom = null; // null means fit to window
  let pending = false;
  let needsRefetch = false;
  const ZOOM_STEPS = [0.25, 0.5, 0.75, 1, 1.5, 2, 3];

  function announce(message) {
    statusEl.textContent = message;
    syncEl.textContent = message;
  }

  function showError(message) {
    errorBanner.hidden = !message;
    errorBanner.textContent = message || "";
  }

  function applyZoom() {
    if (zoom === null) {
      canvas.style.width = "";
      canvas.style.maxWidth = "100%";
      canvas.style.maxHeight = "calc(100vh - 140px)";
      el("detached-zoom-readout").textContent = "Fit";
      return;
    }
    canvas.style.maxWidth = "none";
    canvas.style.maxHeight = "none";
    canvas.style.width = Math.round(canvas.width * zoom) + "px";
    el("detached-zoom-readout").textContent = Math.round(zoom * 100) + "%";
  }

  function stepZoom(direction) {
    const current = zoom === null ? 1 : zoom;
    if (direction > 0) {
      zoom = ZOOM_STEPS.find((step) => step > current + 0.001) || ZOOM_STEPS[ZOOM_STEPS.length - 1];
    } else {
      const lower = ZOOM_STEPS.filter((step) => step < current - 0.001);
      zoom = lower.length ? lower[lower.length - 1] : ZOOM_STEPS[0];
    }
    applyZoom();
    announce("Zoom " + Math.round(zoom * 100) + "%");
  }

  function paintFrame(result) {
    if (!result || !Array.isArray(result.pixels)) throw new Error("invalid frame payload");
    const width = result.width || canvas.width;
    const height = result.height || canvas.height;
    const bytes = Uint8ClampedArray.from(result.pixels);
    if (bytes.length !== width * height * 4) throw new Error("unexpected frame size");
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
    }
    ctx.putImageData(new ImageData(bytes, width, height), 0, 0);
    el("detached-size").textContent = width + " × " + height;
    if (result.title) {
      el("detached-title").textContent = result.title;
      document.title = result.title + " — View";
    }
    if (typeof result.revision === "number") {
      knownRevision = result.revision;
      el("detached-rev-readout").textContent = String(result.revision);
    }
    const graphics = result.graphics;
    if (graphics) {
      const label = graphics.backend === "gpu" ? "GPU" : "Software";
      el("detached-graphics-readout").textContent = label;
    }
    applyZoom();
  }

  function refreshLayerSummary() {
    if (!call) return;
    call("list_layers", {}).then((layers) => {
      if (!Array.isArray(layers) || layers.length === 0) {
        el("detached-layer").textContent = "No layers";
        return;
      }
      const active = layers.find((layer) => layer.active) || layers[layers.length - 1];
      el("detached-layer").textContent = active.name + " (" + layers.length + ")";
    }).catch(() => {});
  }

  function refreshFrame(force = false) {
    if (!call) {
      showError("Detached views require the mocraft desktop runtime.");
      announce("Unavailable");
      el("detached-undo").disabled = true;
      el("detached-redo").disabled = true;
      el("detached-refresh").disabled = true;
      return;
    }
    if (pending) {
      needsRefetch = true;
      return;
    }
    pending = true;
    const arg = force ? 0 : knownRevision;
    call("get_frame_if_newer", { knownRevision: arg }).then((result) => {
      showError("");
      if (result) {
        paintFrame(result);
        refreshLayerSummary();
        announce("Synced");
      }
    }).catch((error) => {
      showError("Sync failed: " + (error.message || error));
      announce("Sync error");
    }).finally(() => {
      pending = false;
      if (needsRefetch) {
        needsRefetch = false;
        refreshFrame(false);
      }
    });
  }

  function routeHistory(command, label) {
    if (!call) return;
    call(command, {}).then((result) => {
      if (result && result.changed) {
        refreshFrame(true);
        announce(label);
      } else {
        announce("Nothing to " + label.toLowerCase());
      }
    }).catch((error) => {
      showError(label + " failed: " + (error.message || error));
    });
  }

  el("detached-zoom-out").addEventListener("click", () => stepZoom(-1));
  el("detached-zoom-in").addEventListener("click", () => stepZoom(1));
  el("detached-zoom-fit").addEventListener("click", () => {
    zoom = null;
    applyZoom();
    announce("Zoom fit");
  });
  el("detached-undo").addEventListener("click", () => routeHistory("undo", "Undone"));
  el("detached-redo").addEventListener("click", () => routeHistory("redo", "Redone"));
  el("detached-refresh").addEventListener("click", () => refreshFrame(true));

  window.addEventListener("focus", () => refreshFrame(false));
  document.addEventListener("keydown", (event) => {
    const mod = event.ctrlKey || event.metaKey;
    if (mod && event.key.toLowerCase() === "z") {
      event.preventDefault();
      routeHistory(event.shiftKey ? "redo" : "undo", event.shiftKey ? "Redone" : "Undone");
    } else if (!mod && (event.key === "+" || event.key === "=")) {
      event.preventDefault();
      stepZoom(1);
    } else if (!mod && event.key === "-") {
      event.preventDefault();
      stepZoom(-1);
    } else if (!mod && event.key === "0") {
      event.preventDefault();
      zoom = null;
      applyZoom();
      announce("Zoom fit");
    } else if (!mod && (event.key === "r" || event.key === "R")) {
      event.preventDefault();
      refreshFrame(true);
    }
  });

  if (listen) {
    listen("mocraft-doc-sync", (event) => {
      const payload = event && event.payload;
      if (!payload || typeof payload.revision !== "number" || payload.revision > knownRevision) {
        refreshFrame(false);
      }
    }).catch(() => {
      announce("Manual sync");
    });
  } else {
    announce("Manual sync");
  }

  refreshFrame(true);
})();
