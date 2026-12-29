"use strict";

const canvas = document.getElementById("canvas");
const ctx = canvas.getContext("2d", { willReadFrequently: true });
const el = (id) => document.getElementById(id);
const status = el("status");
const hint = el("empty-hint");

const W = canvas.width;
const H = canvas.height;
const HISTORY_LIMIT = 20;
const undoStack = [];
const redoStack = [];

const state = {
  tool: "brush",
  color: "#22201e",
  size: 8,
  opacity: 100,
  tolerance: 0,
  fillScope: "active",
  drawing: false,
  pointerId: null,
  last: null,
  pathLength: 0,
  dirty: false,
  selection: null,
  selecting: false,
  selectId: null,
  selectStart: null,
};

const paper = "#f6f2e9";

// Bound once at load; absent in plain browsers, where the JS canvas path is the whole engine.
const invoke = (() => {
  const tauri = window.__TAURI__;
  const fn = tauri && ((tauri.core && tauri.core.invoke) || tauri.invoke);
  return typeof fn === "function" ? fn.bind(tauri.core || tauri) : null;
})();
let engineReady = false; // true only after new_document succeeds
let loadingSettings = false;
let enginePending = 0;
let autosavePending = false;
let engineQueue = Promise.resolve();
const samples = [];

function enqueueEngine(task) {
  const next = engineQueue.then(task, task);
  engineQueue = next.catch(() => {});
  return next;
}

function call(command, args) {
  return invoke ? invoke(command, args) : Promise.reject(new Error("no runtime"));
}

function applyGraphics(result) {
  const info = result && result.graphics;
  if (!info) return;
  const select = el("graphics-mode");
  if (info.mode === "auto" || info.mode === "software") select.value = info.mode;
  let label = info.backend === "gpu" ? "GPU" : "Software";
  if (info.backend === "software" && info.reason) label += " — " + info.reason;
  const readout = el("graphics-readout");
  readout.textContent = label;
  readout.title = info.reason || label;
}

// Rust returns full RGBA frames; paint wholesale so the visible canvas mirrors engine state.
function paintFrame(result) {
  if (!result || !Array.isArray(result.pixels)) throw new Error("invalid frame");
  const width = result.width || W;
  const height = result.height || H;
  const bytes = Uint8ClampedArray.from(result.pixels);
  if (bytes.length !== width * height * 4) throw new Error("bad frame length");
  ctx.putImageData(new ImageData(bytes, width, height), 0, 0);
  applyGraphics(result);
}

function snapshot() {
  undoStack.push(ctx.getImageData(0, 0, W, H));
  if (undoStack.length > HISTORY_LIMIT) undoStack.shift();
  redoStack.length = 0;
  syncHistoryButtons();
}

function restore(pixels) {
  ctx.putImageData(pixels, 0, 0);
  syncHistoryButtons();
  announce("Restored");
}

// Engine checkpoints use null: the pixels live in Rust, not in a JS snapshot.
function pushCheckpoint() {
  undoStack.push(null);
  if (undoStack.length > HISTORY_LIMIT) undoStack.shift();
  redoStack.length = 0;
  layerHistory.length = 0;
  syncHistoryButtons();
}

function syncHistoryButtons() {
  const hasEngineHistory = undoStack.length > 0 || layerHistory.length > 0 || enginePending > 0;
  el("undo").disabled = !hasEngineHistory && !engineReady;
  el("redo").disabled = !redoStack.length && !enginePending && !engineReady;
}

function announce(message) {
  status.textContent = message;
  el("doc-state").textContent = message;
}

function showRecovery(message, recovered) {
  const badge = el("recovery-badge");
  const notice = el("recovery-notice");
  badge.hidden = !recovered;
  notice.hidden = !message;
  notice.textContent = message || "";
  notice.title = message || "";
}

const layersList = el("layers-list");
const layersNote = el("layers-note");
const layerOpacity = el("layer-opacity");
const layerBlend = el("layer-blend");
const layerHistory = [];
let layers = [];

function disableLayers(message) {
  layers = [];
  layersList.replaceChildren();
  el("layers-empty").hidden = true;
  el("layers-count").textContent = "Layer count: unavailable";
  el("layer-add").disabled = true;
  el("layer-remove").disabled = true;
  layerOpacity.disabled = true;
  layerBlend.disabled = true;
  layersNote.hidden = false;
  layersNote.textContent = message;
}

function layerCommand(command, args) {
  if (enginePending > 0 || state.drawing) {
    announce("Finish the current stroke before changing layers");
    return Promise.reject(new Error("stroke in progress"));
  }
  // Layer edits are Rust history entries; remember availability from the fresh frame.
  const task = enqueueEngine(() => call(command, args)).then((result) => {
    paintFrame(result.frame || result);
    renderLayers(result.layers);
    layerHistory.length = 0;
    layerHistory.push(true);
    autosavePending = true;
    syncHistoryButtons();
    announce(command.replace(/_/g, " ") + " done");
    return result;
  });
  return task;
}

function layerButton(command, layerId, disabled, title, svg) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = command.startsWith("move") ? "layer-move" : "layer-visibility";
  button.dataset.command = command;
  button.dataset.id = String(layerId);
  button.title = title;
  button.setAttribute("aria-label", title);
  if (disabled) button.disabled = true;
  button.innerHTML = svg;
  return button;
}

const eyeSvg = '<svg viewBox="0 0 20 20" aria-hidden="true"><path d="M2.5 10s2.7-4.5 7.5-4.5 7.5 4.5 7.5 4.5-2.7 4.5-7.5 4.5S2.5 10 2.5 10Z"/><circle cx="10" cy="10" r="2.3"/><path class="eye-lid" d="M3 17 17 3"/></svg>';
const upSvg = '<svg viewBox="0 0 20 20" aria-hidden="true"><path d="m5 12 5-5 5 5"/></svg>';
const downSvg = '<svg viewBox="0 0 20 20" aria-hidden="true"><path d="m5 8 5 5 5-5"/></svg>';

function renderLayers(items) {
  layers = Array.isArray(items) ? items.slice().reverse() : []; // document is bottom→top; panel is top→bottom
  layersList.replaceChildren();
  el("layers-empty").hidden = layers.length > 0;
  el("layers-count").textContent = "Layer count: " + layers.length;
  layersNote.hidden = true;
  layersNote.textContent = "";
  el("layer-add").disabled = false;
  el("layer-remove").disabled = layers.length <= 1;
  const active = layers.find((layer) => layer.active);
  layerOpacity.disabled = !active;
  layerBlend.disabled = !active;
  if (active) {
    const percent = Math.round(Number(active.opacity) * 100);
    layerOpacity.value = String(percent);
    el("layer-opacity-value").textContent = percent + "%";
    layerBlend.value = String(active.blend).toLowerCase();
  }
  for (const layer of layers) {
    const row = document.createElement("li");
    row.className = "layer-row" + (layer.active ? " is-active" : "");

    const name = document.createElement("div");
    name.className = "layer-name";
    if (layer.active) {
      const tag = document.createElement("span");
      tag.className = "layer-active-tag";
      tag.textContent = "Active";
      name.append(tag);
    }
    const text = document.createElement("span");
    text.textContent = layer.name;
    name.append(text);

    const move = document.createElement("div");
    move.className = "layer-move-group";
    // Position is bottom→top; the panel shows top→bottom.
    const index = indexOfLayer(layer);
    move.append(
      layerButton("move_up", layer.id, index === layers.length - 1, "Move layer up", upSvg),
      layerButton("move_down", layer.id, index === 0, "Move layer down", downSvg)
    );

    const meta = document.createElement("div");
    meta.className = "layer-meta";
    meta.textContent = Math.round(Number(layer.opacity) * 100) + "% · " + String(layer.blend).toLowerCase();

    row.append(name, move, meta);
    name.setAttribute("role", "button");
    name.setAttribute("tabindex", "0");
    name.setAttribute("aria-label", (layer.active ? "Active layer " : "Activate layer ") + layer.name);
    const activate = () => {
      if (!layer.active) layerCommand("set_active_layer", { id: layer.id }).catch(() => {});
    };
    name.addEventListener("click", activate);
    name.addEventListener("keydown", (event) => {
      if (event.key === "Enter" || event.key === " ") { event.preventDefault(); activate(); }
    });
    row.prepend(layerButton("visibility", layer.id, false,
      layer.visible ? "Hide layer " + layer.name : "Show layer " + layer.name, eyeSvg));
    row.querySelector(".layer-visibility").setAttribute("aria-pressed", String(layer.visible));
    layersList.append(row);
  }
}

function indexOfLayer(layer) {
  return layers.findIndex((item) => item.id === layer.id);
}

const selectionOverlay = el("selection-overlay");

function setSelection(rect) {
  state.selection = rect;
  if (!rect) {
    selectionOverlay.hidden = true;
    el("clear-selection").disabled = true;
    return;
  }
  const screen = canvas.getBoundingClientRect();
  selectionOverlay.style.left = (rect.x * screen.width / W) + "px";
  selectionOverlay.style.top = (rect.y * screen.height / H) + "px";
  selectionOverlay.style.width = (rect.width * screen.width / W) + "px";
  selectionOverlay.style.height = (rect.height * screen.height / H) + "px";
  selectionOverlay.hidden = false;
  el("clear-selection").disabled = false;
}

function refreshLayers() {
  if (!invoke) {
    disableLayers("Layers require the app");
    return Promise.resolve();
  }
  return call("list_layers", {}).then(renderLayers).catch((error) => {
    disableLayers("Layers unavailable: " + (error.message || error));
    announce("Layer list failed: " + (error.message || error));
  });
}

function renderInputCapabilities(caps) {
  const readout = el("input-readout");
  if (!caps || caps.backend !== "helper") {
    const label = "pointer";
    readout.textContent = label;
    readout.title = Array.isArray(caps && caps.notes) && caps.notes.length
      ? caps.notes.join(" · ")
      : "Generic pointer input";
    readout.setAttribute("aria-label", "Input: " + label);
    return;
  }
  const features = [];
  if (caps.pressure) features.push("pressure");
  if (caps.tilt) features.push("tilt");
  if (caps.coalesced) features.push("coalesced");
  const label = features.length ? "tablet (" + features.join(", ") + ")" : "tablet (partial)";
  const details = [];
  if (caps.droppedPackets > 0) details.push(caps.droppedPackets + " dropped packets");
  if (Array.isArray(caps.notes)) details.push(...caps.notes);
  readout.textContent = label;
  readout.title = details.length ? details.join(" · ") : "Optional pen helper connected";
  readout.setAttribute("aria-label", "Input: " + label + (details.length ? ". " + details.join(". ") : ""));
}

function refreshInputCapabilities() {
  if (!invoke) {
    renderInputCapabilities(null);
    return Promise.resolve();
  }
  return call("input_capabilities", {}).then(renderInputCapabilities).catch(() => {
    renderInputCapabilities(null);
  });
}

function setupSurface() {
  setSelection(null);
  ctx.fillStyle = paper;
  ctx.fillRect(0, 0, W, H);
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  syncHistoryButtons();
}

function setTool(tool, quiet = false) {
  state.tool = tool;
  for (const name of ["brush", "eraser", "select", "fill"]) {
    const active = name === tool;
    el(name + "-tool").classList.toggle("is-active", active);
    el(name + "-tool").setAttribute("aria-pressed", String(active));
  }
  if (tool !== "select" && tool !== "fill") {
    if (state.selection && invoke) call("deselect", {}).catch(() => {});
    setSelection(null);
  }
  canvas.style.cursor = tool === "select" ? "cell" : tool === "fill" ? "cell" : "crosshair";
  el("tool-readout").textContent = tool[0].toUpperCase() + tool.slice(1);
  if (!quiet) {
    announce(tool[0].toUpperCase() + tool.slice(1) + " selected");
    persistSettings();
  }
}

function setColor(color, quiet = false) {
  state.color = color;
  el("color-input").value = color;
  el("color-value").textContent = color.toUpperCase();
  el("ink-readout").textContent = color.toUpperCase();
  document.querySelectorAll(".swatch").forEach((swatch) => {
    swatch.setAttribute("aria-pressed", String(swatch.style.getPropertyValue("--swatch").trim() === color));
  });
  if (!quiet) {
    announce("Color " + color.toUpperCase());
    persistSettings();
  }
}

function strokeStyle() {
  ctx.globalAlpha = state.opacity / 100;
  ctx.strokeStyle = state.tool === "eraser" ? paper : state.color;
  ctx.lineWidth = state.size * (state.tool === "eraser" ? 2 : 1);
}

function pointFrom(event) {
  const rect = canvas.getBoundingClientRect();
  return {
    x: (event.clientX - rect.left) * (W / rect.width),
    y: (event.clientY - rect.top) * (H / rect.height),
    pressure: event.pressure && event.pressure > 0 ? event.pressure : 0.5,
  };
}

function begin(event) {
  if (state.drawing) end({ pointerId: state.pointerId });
  canvas.setPointerCapture(event.pointerId);
  state.drawing = true;
  state.pointerId = event.pointerId;
  state.last = pointFrom(event);
  state.pathLength = 0;
  samples.length = 0;
  samples.push(state.last);
  strokeStyle();

  // Each stroke owns its path; the async Rust fallback must not draw a later stroke's path.
  state.path = new Path2D();
  state.path.moveTo(state.last.x, state.last.y);
  ctx.beginPath();
  ctx.moveTo(state.last.x, state.last.y);
  if (!state.dirty) {
    state.dirty = true;
    hint.classList.add("is-hidden");
  }
  announce(state.tool === "eraser" ? "Erasing" : "Drawing");
}

function move(event) {
  if (!state.drawing || event.pointerId !== state.pointerId) return;
  const next = pointFrom(event);
  // Append to the single stroke path; opacity is applied once at end().
  const mid = { x: (state.last.x + next.x) / 2, y: (state.last.y + next.y) / 2 };
  ctx.quadraticCurveTo(state.last.x, state.last.y, mid.x, mid.y);
  ctx.lineTo(next.x, next.y);
  state.path.quadraticCurveTo(state.last.x, state.last.y, mid.x, mid.y);
  state.path.lineTo(next.x, next.y);
  state.pathLength += Math.hypot(next.x - state.last.x, next.y - state.last.y);
  state.last = next;
  samples.push(next);
}

function hexRgba(hex) {
  const n = parseInt(hex.slice(1), 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255, 255];
}

function strokePayload() {
  return {
    points: samples.map((p) => ({
      x: p.x,
      y: p.y,
      pressure: Math.min(1, Math.max(0, Number.isFinite(p.pressure) ? p.pressure : 0.5)),
    })),
    brush: {
      radius: state.size / 2,
      hardness: 1,
      color: state.tool === "eraser" ? [246, 242, 233, 255] : hexRgba(state.color),
      opacity: state.opacity / 100,
      blend: state.tool === "eraser" ? "erase" : "normal",
    },
  };
}

function engineStroke(payload) {
  return call("apply_stroke", payload).then((result) => {
    paintFrame(result);
    autosavePending = true;
    announce(payload.brush.blend === "erase" ? "Erased with engine" : "Drawn with engine");
  });
}

function jsStroke(path, wasTap, last, style, lineWidth, alpha) {
  ctx.globalAlpha = alpha;
  ctx.strokeStyle = style;
  ctx.lineWidth = lineWidth;
  if (wasTap) {
    // Zero-length tap: one dab, still a single composite at stroke opacity.
    ctx.beginPath();
    ctx.arc(last.x, last.y, lineWidth / 2, 0, Math.PI * 2);
    ctx.fillStyle = style;
    ctx.fill();
  } else {
    ctx.stroke(path);
  }
  ctx.globalAlpha = 1;
}

function end(event) {
  if (!state.drawing || (event && event.pointerId !== undefined && event.pointerId !== state.pointerId)) return;
  const wasTap = state.pathLength === 0;
  const stroke = {
    path: state.path,
    last: state.last,
    style: state.tool === "eraser" ? paper : state.color,
    lineWidth: state.size * (state.tool === "eraser" ? 2 : 1),
    alpha: state.opacity / 100,
  };
  const useEngine = engineReady;
  const id = state.pointerId;
  state.drawing = false;
  state.pointerId = null; // guard against lostpointercapture re-entry
  state.last = null;
  state.pathLength = 0;
  state.path = null;
  ctx.globalAlpha = 1;
  if (id !== null && canvas.hasPointerCapture(id)) canvas.releasePointerCapture(id);

  if (useEngine) {
    const payload = strokePayload();
    enginePending += 1;
    const run = engineQueue.then(async () => {
      try {
        if (!engineReady) throw new Error("engine switched to local drawing");
        await engineStroke(payload);
        pushCheckpoint();
      } catch (error) {
        const hadEngine = engineReady;
        engineReady = false;
        if (hadEngine) {
          undoStack.length = 0;
          redoStack.length = 0;
          layerHistory.length = 0;
        }
        snapshot();
        jsStroke(stroke.path, wasTap, stroke.last, stroke.style, stroke.lineWidth, stroke.alpha);
        announce("Engine stroke failed, switched to local drawing: " + (error.message || error));
      } finally {
        enginePending -= 1;
        syncHistoryButtons();
      }
    });
    engineQueue = run.catch(() => {});
  } else {
    jsStroke(stroke.path, wasTap, stroke.last, stroke.style, stroke.lineWidth, stroke.alpha);
  }
}

function bucketFill(point) {
  if (!engineReady || enginePending > 0 || state.drawing) {
    announce("Finish the current stroke before filling");
    return;
  }
  const payload = {
    x: point.x,
    y: point.y,
    color: hexRgba(state.color),
    tolerance: state.tolerance,
    scope: state.fillScope,
  };
  enginePending += 1;
  syncHistoryButtons();
  const run = engineQueue.then(async () => {
    try {
      const result = await call("bucket_fill", payload);
      paintFrame(result);
      pushCheckpoint();
      hint.classList.add("is-hidden");
      state.dirty = true;
      announce("Filled " + payload.scope + " scope");
    } catch (error) {
      announce("Fill failed: " + (error.message || error));
    } finally {
      enginePending -= 1;
      syncHistoryButtons();
    }
  });
  engineQueue = run.catch(() => {});
}

function selectionRect(start, end) {
  const left = Math.max(0, Math.min(start.x, end.x));
  const top = Math.max(0, Math.min(start.y, end.y));
  const right = Math.min(W, Math.max(start.x, end.x));
  const bottom = Math.min(H, Math.max(start.y, end.y));
  return { x: left, y: top, width: right - left, height: bottom - top };
}

canvas.addEventListener("pointerdown", (event) => {
  if (event.button !== 0 && event.pointerType === "mouse") return;
  event.preventDefault();
  if (state.tool === "select") {
    canvas.setPointerCapture(event.pointerId);
    state.selecting = true;
    state.selectId = event.pointerId;
    state.selectStart = pointFrom(event);
    setSelection(null);
    return;
  }
  if (state.tool === "fill") {
    bucketFill(pointFrom(event));
    return;
  }
  if (!engineReady) snapshot();
  begin(event);
});
canvas.addEventListener("pointermove", (event) => {
  if (state.selecting && event.pointerId === state.selectId) {
    setSelection(selectionRect(state.selectStart, pointFrom(event)));
    return;
  }
  move(event);
});
canvas.addEventListener("pointerup", (event) => {
  if (!state.selecting) { end(event); return; }
  if (event.pointerId !== state.selectId) return;
  state.selecting = false;
  if (canvas.hasPointerCapture(event.pointerId)) canvas.releasePointerCapture(event.pointerId);
  const rect = selectionRect(state.selectStart, pointFrom(event));
  state.selectId = null;
  state.selectStart = null;
  if (rect.width <= 0 || rect.height <= 0) { setSelection(null); announce("Selection cancelled"); return; }
  if (!invoke) {
    setSelection(rect);
    announce("Selection unavailable in local mode: open the app to erase it");
    return;
  }
  call("select_rect", { x: rect.x, y: rect.y, width: rect.width, height: rect.height })
    .then((selected) => {
      autosavePending = true;
      if (selected) { setSelection(rect); announce("Selection ready — press Delete to clear"); }
      else { setSelection(null); announce("Selection is outside the canvas"); }
    })
    .catch((error) => { setSelection(null); announce("Selection failed: " + (error.message || error)); });
});
canvas.addEventListener("pointercancel", (event) => {
  if (state.selecting) {
    state.selecting = false;
    state.selectId = null;
    state.selectStart = null;
    setSelection(null);
  } else end(event);
});
canvas.addEventListener("lostpointercapture", (event) => {
  if (state.drawing) end(event);
});
window.addEventListener("blur", () => {
  if (state.drawing) end({ pointerId: state.pointerId });
});
canvas.addEventListener("contextmenu", (event) => event.preventDefault());
window.addEventListener("resize", () => setSelection(state.selection));

document.querySelectorAll(".swatch").forEach((swatch) => {
  swatch.addEventListener("click", () => setColor(swatch.style.getPropertyValue("--swatch").trim()));
});
el("color-input").addEventListener("input", (event) => setColor(event.target.value));

el("size-input").addEventListener("input", (event) => {
  state.size = Number(event.target.value);
  const text = state.size + " px";
  el("size-value").textContent = text;
  el("size-readout").textContent = text;
  announce("Brush size " + text);
  persistSettings();
});
el("opacity-input").addEventListener("input", (event) => {
  state.opacity = Number(event.target.value);
  const text = state.opacity + "%";
  el("opacity-value").textContent = text;
  el("opacity-readout").textContent = text;
  announce("Opacity " + text);
  persistSettings();
});
el("tolerance-input").addEventListener("input", (event) => {
  state.tolerance = Number(event.target.value);
  el("tolerance-value").textContent = String(state.tolerance);
  announce("Fill tolerance " + state.tolerance);
});
el("fill-scope").addEventListener("change", (event) => {
  state.fillScope = event.target.value;
  announce("Fill scope " + (state.fillScope === "merged" ? "merged view" : "active layer"));
});

function historyResult(result, verb) {
  if (!result || !Array.isArray(result.pixels)) throw new Error("invalid history frame");
  paintFrame(result);
  refreshLayers().catch(() => {});
  if (result.changed) {
    if (verb === "undo") { redoStack.push(null); layerHistory.length = 0; }
    else { undoStack.push(null); layerHistory.length = 0; }
    autosavePending = true;
  }
  syncHistoryButtons();
  announce(verb === "undo" ? "Undone" : "Redone");
}

function undo() {
  if (state.drawing || enginePending > 0 || (!undoStack.length && !engineReady)) return;
  if (engineReady) {
    call("undo", {}).then((r) => historyResult(r, "undo")).catch((error) => {
      announce("Engine undo failed: " + (error.message || error));
    });
    return;
  }
  redoStack.push(ctx.getImageData(0, 0, W, H));
  restore(undoStack.pop());
}

function redo() {
  if (state.drawing || enginePending > 0 || (!redoStack.length && !engineReady)) return;
  if (engineReady) {
    call("redo", {}).then((r) => historyResult(r, "redo")).catch((error) => {
      announce("Engine redo failed: " + (error.message || error));
    });
    return;
  }
  undoStack.push(ctx.getImageData(0, 0, W, H));
  restore(redoStack.pop());
}

function clear() {
  if (state.drawing || enginePending > 0 || (!state.dirty && !engineReady)) return;
  if (engineReady) {
    call("clear_active_layer", {}).then((result) => {
      paintFrame(result);
      autosavePending = true;
      pushCheckpoint();
      hint.classList.remove("is-hidden");
      state.dirty = false;
      setSelection(null);
      announce("Layer cleared");
    }).catch((error) => {
      announce("Engine clear failed: " + (error.message || error));
    });
    return;
  }
  snapshot();
  ctx.globalAlpha = 1;
  ctx.fillStyle = paper;
  ctx.fillRect(0, 0, W, H);
  hint.classList.remove("is-hidden");
  state.dirty = false;
  setSelection(null);
  announce("Canvas cleared");
}

function clearSelection() {
  if (!state.selection || enginePending > 0) return;
  if (!invoke) { announce("Selection unavailable in local mode"); return; }
  call("clear_selection", {}).then((result) => {
    paintFrame(result);
    autosavePending = true;
    pushCheckpoint();
    setSelection(null);
    announce("Selection cleared");
  }).catch((error) => announce("Clear selection failed: " + (error.message || error)));
}

function copyToClipboard() {
  if (!invoke) { announce("Clipboard requires the app"); return; }
  if (state.drawing || enginePending > 0) return;
  enqueueEngine(() => call("copy_to_clipboard", {}))
    .then((bytes) => {
      if (!Array.isArray(bytes) || !bytes.length) throw new Error("invalid PNG bytes");
      announce("Copied image to clipboard");
    })
    .catch((error) => announce("Copy failed: " + (error.message || error)));
}

function pasteFromClipboard() {
  if (!invoke) { announce("Clipboard requires the app"); return; }
  if (state.drawing || enginePending > 0) return;
  enqueueEngine(() => call("paste_from_clipboard", {}))
    .then((result) => {
      paintFrame(result);
      pushCheckpoint();
      refreshLayers().catch(() => {});
      announce("Pasted image as a new layer");
    })
    .catch((error) => announce("Paste failed: " + (error.message || error)));
}

function currentSettings() {
  return {
    title: el("doc-title").value,
    tool: state.tool,
    graphics: state.graphics,
    color: state.color,
    size: state.size,
    opacity: state.opacity / 100,
    windowWidth: window.innerWidth,
    windowHeight: window.innerHeight,
  };
}

function persistSettings() {
  if (invoke && !loadingSettings) call("set_settings", { settings: currentSettings() }).catch(() => {});
}

function applySettings(settings) {
  if (!settings || typeof settings !== "object") return;
  if (typeof settings.title === "string" && settings.title) el("doc-title").value = settings.title;
  if (settings.tool === "brush" || settings.tool === "eraser" || settings.tool === "select") setTool(settings.tool, true);
  if (settings.graphics === "auto" || settings.graphics === "software") {
    state.graphics = settings.graphics;
    el("graphics-mode").value = settings.graphics;
  }
  if (typeof settings.color === "string" && /^#[0-9a-f]{6}$/i.test(settings.color)) setColor(settings.color, true);
  if (Number.isFinite(settings.size)) {
    const size = Math.min(64, Math.max(1, Math.round(settings.size)));
    state.size = size;
    el("size-input").value = String(size);
    el("size-value").textContent = size + " px";
    el("size-readout").textContent = size + " px";
  }
  if (Number.isFinite(settings.opacity)) {
    // Range step is 5; snap to a value the slider can actually display.
    state.opacity = Math.min(100, Math.max(5, Math.round(settings.opacity * 20) * 5));
    el("opacity-input").value = String(state.opacity);
    el("opacity-value").textContent = state.opacity + "%";
    el("opacity-readout").textContent = state.opacity + "%";
  }
}

function openProject() {
  if (!invoke) { announce("Project files require the app"); return; }
  if (enginePending > 0) return;
  call("pick_open_path", {}).then((path) => {
    if (!path) { announce("Open cancelled"); return null; }
    return call("read_file_bytes", { path }).then((bytes) => {
      if (!Array.isArray(bytes)) throw new Error("invalid project bytes");
      return call("import_project", { bytes });
    });
  }).then((result) => {
    if (!result) return;
    paintFrame(result.frame || result);
    el("doc-size").textContent = (result.frame || result).width + " × " + (result.frame || result).height;
    if (result.title) el("doc-title").value = result.title;
    undoStack.length = 0;
    redoStack.length = 0;
    layerHistory.length = 0;
    hint.classList.add("is-hidden");
    state.dirty = true;
    engineReady = true;
    autosavePending = true;
    syncHistoryButtons();
    setSelection(null);
    refreshLayers();
    announce("Opened " + (result.title || "project"));
  }).catch((error) => announce("Open failed: " + (error.message || error)));
}

function saveProject() {
  if (!invoke) { announce("Project files require the app"); return; }
  if (enginePending > 0) return;
  call("export_project", {}).then((bytes) => {
    if (!Array.isArray(bytes)) throw new Error("invalid project bytes");
    return call("pick_save_path", {}).then((path) => {
      if (!path) { announce("Save cancelled"); return; }
      return call("write_file_bytes", { path, bytes }).then(() => announce("Saved project as " + path));
    });
  }).catch((error) => announce("Save project failed: " + (error.message || error)));
}

function save() {
  const title = el("doc-title").value.trim() || "untitled";
  const name = title.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || "painting";
  const download = (href, revoke) => {
    const link = document.createElement("a");
    link.download = name + ".png";
    link.href = href;
    link.click();
    if (revoke) setTimeout(() => URL.revokeObjectURL(href), 1000);
    announce("Saved " + link.download);
  };
  if (engineReady) {
    call("export_png", {}).then((bytes) => {
      if (!Array.isArray(bytes)) throw new Error("invalid PNG bytes");
      const url = URL.createObjectURL(new Blob([Uint8Array.from(bytes)], { type: "image/png" }));
      download(url, true);
    }).catch((error) => {
      announce("Engine export failed, used local PNG: " + (error.message || error));
      download(canvas.toDataURL("image/png"), false);
    });
    return;
  }
  download(canvas.toDataURL("image/png"), false);
}

el("brush-tool").addEventListener("click", () => setTool("brush"));
el("eraser-tool").addEventListener("click", () => setTool("eraser"));
el("select-tool").addEventListener("click", () => setTool("select"));
el("fill-tool").addEventListener("click", () => setTool("fill"));
el("clear-selection").addEventListener("click", clearSelection);
el("copy").addEventListener("click", copyToClipboard);
el("paste").addEventListener("click", pasteFromClipboard);
el("open").addEventListener("click", openProject);
el("save-project").addEventListener("click", saveProject);
el("undo").addEventListener("click", undo);
el("redo").addEventListener("click", redo);
el("clear").addEventListener("click", clear);
el("save").addEventListener("click", save);
el("doc-title").addEventListener("change", persistSettings);
el("graphics-mode").addEventListener("change", (event) => {
  if (enginePending > 0 || state.drawing) {
    event.target.value = state.graphics;
    announce("Finish the current stroke before changing graphics mode");
    return;
  }
  const mode = event.target.value === "software" ? "software" : "auto";
  const previous = state.graphics;
  state.graphics = mode;
  persistSettings();
  if (!invoke || !engineReady) return;
  call("set_graphics_mode", { mode }).then((frame) => {
    paintFrame(frame);
    announce("Graphics: " + (mode === "software" ? "Software" : "Auto"));
  }).catch((error) => {
    state.graphics = previous;
    event.target.value = previous;
    persistSettings();
    announce("Graphics switch failed: " + (error.message || error));
  });
});

layersList.addEventListener("click", (event) => {
  const button = event.target.closest("button[data-command]");
  if (!button || button.disabled) return;
  event.stopPropagation();
  const command = button.dataset.command;
  const id = Number(button.dataset.id);
  if (command === "visibility") {
    layerCommand("set_layer_visible", { id, visible: button.getAttribute("aria-pressed") !== "true" }).catch(() => {});
  } else if (command === "move_up" || command === "move_down") {
    // Panel index counts from the top; Rust positions count from the bottom.
    const index = layers.findIndex((layer) => layer.id === id);
    const bottomIndex = layers.length - 1 - index;
    const position = command === "move_up" ? bottomIndex + 1 : bottomIndex - 1;
    layerCommand("reorder_layer", { id, position }).catch(() => {});
  }
});
el("layer-add").addEventListener("click", () => {
  const name = "Layer " + (layers.length + 1);
  layerCommand("add_layer", { name }).catch(() => {});
});
el("layer-remove").addEventListener("click", () => {
  const active = layers.find((layer) => layer.active);
  if (!active) return;
  layerCommand("remove_layer", { id: active.id }).catch(() => {});
});
layerOpacity.addEventListener("change", (event) => {
  const active = layers.find((layer) => layer.active);
  if (!active) return;
  layerCommand("set_layer_opacity", { id: active.id, opacity: Number(event.target.value) / 100 })
    .catch((error) => { layerOpacity.value = String(Math.round(active.opacity * 100)); announce("Opacity failed: " + (error.message || error)); });
});
layerBlend.addEventListener("change", (event) => {
  const active = layers.find((layer) => layer.active);
  if (!active) return;
  layerCommand("set_layer_blend", { id: active.id, blend: event.target.value })
    .catch((error) => { layerBlend.value = active.blend; announce("Blend failed: " + (error.message || error)); });
});

document.addEventListener("keydown", (event) => {
  if (event.target.closest("input, select, textarea, [contenteditable='true']")) return;
  const mod = event.ctrlKey || event.metaKey;
  if (mod && event.key.toLowerCase() === "z") {
    event.preventDefault();
    if (event.shiftKey) redo(); else undo();
  } else if (mod && event.key.toLowerCase() === "y") {
    event.preventDefault();
    redo();
  } else if (mod && event.key.toLowerCase() === "s") {
    event.preventDefault();
    save();
  } else if (!mod && (event.key === "b" || event.key === "B")) {
    setTool("brush");
  } else if (!mod && (event.key === "e" || event.key === "E")) {
    setTool("eraser");
  } else if (!mod && (event.key === "s" || event.key === "S")) {
    setTool("select");
  } else if (!mod && (event.key === "g" || event.key === "G")) {
    setTool("fill");
  } else if (!mod && (event.key === "Delete" || event.key === "Backspace")) {
    event.preventDefault();
    clearSelection();
  } else if (mod && event.key.toLowerCase() === "p") {
    event.preventDefault();
    saveProject();
  } else if (mod && event.key.toLowerCase() === "c") {
    event.preventDefault();
    copyToClipboard();
  } else if (mod && event.key.toLowerCase() === "v") {
    event.preventDefault();
    pasteFromClipboard();
  }
});

setupSurface();
refreshInputCapabilities();
if (invoke) loadingSettings = true;
setColor(state.color, true);

function onDocumentReady(doc, title) {
  engineReady = true;
  autosavePending = true;
  if (Number.isFinite(doc.width) && Number.isFinite(doc.height)) {
    el("doc-size").textContent = doc.width + " × " + doc.height;
  }
  applyGraphics(doc);
  announce("Engine ready: " + title);
  refreshLayers();
}

function applyRecovered(recovery) {
  const result = recovery.result;
  const frame = result.frame || result;
  paintFrame(frame);
  el("doc-size").textContent = frame.width + " × " + frame.height;
  if (result.title) el("doc-title").value = result.title;
  engineReady = true;
  state.dirty = true;
  autosavePending = true;
  hint.classList.add("is-hidden");
  syncHistoryButtons();
  showRecovery(recovery.notice || "Recovered", true);
  announce("Recovered " + (result.title || "document"));
  refreshLayers();
}

function applyGraphicsPreference() {
  if (!invoke || state.graphics !== "software") return Promise.resolve();
  return call("set_graphics_mode", { mode: "software" })
    .then((frame) => paintFrame(frame))
    .catch(() => {});
}

function startEngine() {
  const fallbackTitle = el("doc-title").value.trim() || "Untitled painting";
  const startFresh = (title) => call("new_document", { width: W, height: H, title })
    .then((doc) => onDocumentReady(doc, title));
  call("recover_session", {})
    .then((recovery) => {
      if (recovery && recovery.recovered && recovery.result) {
        applyRecovered(recovery);
        return null;
      }
      if (recovery && recovery.notice) showRecovery(recovery.notice, false);
      const workspace = recovery && recovery.workspace;
      if (workspace && workspace.title && !el("doc-title").value.trim()) {
        el("doc-title").value = workspace.title;
      }
      return startFresh(el("doc-title").value.trim() || fallbackTitle);
    })
    .catch(() => startFresh(fallbackTitle))
    .catch((error) => announce("Engine unavailable, using local drawing: " + (error.message || error)))
    .then(() => applyGraphicsPreference());
}

if (invoke) {
  call("get_settings", {})
    .then(applySettings)
    .catch(() => {})
    .then(() => {
      loadingSettings = false;
      return startEngine();
    });
  setInterval(() => {
    if (!engineReady || enginePending > 0 || state.drawing || !autosavePending) return;
    autosavePending = false;
    call("autosave_now", {})
      .then((warning) => {
        if (warning) showRecovery("Snapshot warning: " + warning, false);
      })
      .catch((error) => {
        autosavePending = true;
        showRecovery("Autosave failed: " + (error.message || error), false);
      });
  }, 15000);
} else {
  disableLayers("Layers require the app");
  el("graphics-mode").disabled = true;
  el("graphics-readout").textContent = "Local";
  announce("Local drawing mode");
}
