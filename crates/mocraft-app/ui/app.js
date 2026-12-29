"use strict";

const I18n = window.MocraftI18n;
const Shortcuts = window.MocraftShortcuts;
const IS_MAC = /mac|iphone|ipad/i.test((navigator.platform || "") + " " + (navigator.userAgent || ""));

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

function defaultPreferences() {
  return {
    canvas: { background: "#f6f2e9" },
    graphics: "auto",
    brush: { size: 8, opacity: 1, softness: 0 },
    shortcuts: {},
    language: "en",
    languageChosen: false,
    uiScale: 1,
  };
}

function clonePreferences(prefs) {
  return {
    canvas: { background: prefs.canvas.background },
    graphics: prefs.graphics,
    brush: {
      size: prefs.brush.size,
      opacity: prefs.brush.opacity,
      softness: prefs.brush.softness,
    },
    shortcuts: { ...prefs.shortcuts },
    language: prefs.language,
    languageChosen: prefs.languageChosen,
    uiScale: prefs.uiScale,
  };
}

const state = {
  tool: "brush",
  color: "#22201e",
  size: 8,
  opacity: 100,
  softness: 0,
  brushBlend: "normal",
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
  graphics: "auto",
  preferences: defaultPreferences(),
  detachedViews: 0,
  reducedMotion: false,
  highContrast: false,
  focusTarget: "canvas",
  activeModal: null,
};

let paper = "#f6f2e9";

// Bound once at load; absent in plain browsers, where the JS canvas path is the whole engine.
const invoke = (() => {
  const tauri = window.__TAURI__;
  const fn = tauri && ((tauri.core && tauri.core.invoke) || tauri.invoke);
  return typeof fn === "function" ? fn.bind(tauri.core || tauri) : null;
})();
const listenEvent = (() => {
  const tauri = window.__TAURI__;
  const fn = tauri && tauri.event && tauri.event.listen;
  return typeof fn === "function" ? fn.bind(tauri.event) : null;
})();
let engineReady = false; // true only after new_document succeeds
let loadingSettings = false;
let enginePending = 0;
let autosavePending = false;
let engineQueue = Promise.resolve();
let lastGraphicsInfo = null;
let lastInputCaps = null;
let layersDisabled = null;
const samples = [];

const SHORTCUT_ACTIONS = [
  { id: "edit.undo", defaults: ["Mod+Z"], labelKey: "shortcut.undo" },
  { id: "edit.redo", defaults: ["Mod+Shift+Z", "Mod+Y"], labelKey: "shortcut.redo" },
  { id: "file.save", defaults: ["Mod+S"], labelKey: "shortcut.save" },
  { id: "file.saveProject", defaults: ["Mod+P"], labelKey: "shortcut.saveProject" },
  { id: "edit.copy", defaults: ["Mod+C"], labelKey: "shortcut.copy" },
  { id: "edit.paste", defaults: ["Mod+V"], labelKey: "shortcut.paste" },
  { id: "tool.brush", defaults: ["B"], labelKey: "shortcut.brush" },
  { id: "tool.eraser", defaults: ["E"], labelKey: "shortcut.eraser" },
  { id: "tool.select", defaults: ["S"], labelKey: "shortcut.select" },
  { id: "tool.fill", defaults: ["G"], labelKey: "shortcut.fill" },
  { id: "selection.clear", defaults: ["Delete", "Backspace"], labelKey: "shortcut.clearSelection" },
  { id: "prefs.open", defaults: ["Mod+Comma"], labelKey: "shortcut.preferences" },
];

const SHORTCUT_HANDLERS = {
  "edit.undo": () => undo(),
  "edit.redo": () => redo(),
  "file.save": () => save(),
  "file.saveProject": () => saveProject(),
  "edit.copy": () => copyToClipboard(),
  "edit.paste": () => pasteFromClipboard(),
  "tool.brush": () => setTool("brush"),
  "tool.eraser": () => setTool("eraser"),
  "tool.select": () => setTool("select"),
  "tool.fill": () => setTool("fill"),
  "selection.clear": () => clearSelection(),
  "prefs.open": () => openPreferences(),
};

function effectiveCombos(action, overrides) {
  const map = overrides || state.preferences.shortcuts;
  const override = map[action.id];
  if (typeof override === "string" && Shortcuts.parseCombo(override)) return [override];
  return action.defaults;
}

function comboDisplayFor(action, overrides) {
  return Shortcuts.formatCombo(effectiveCombos(action, overrides)[0], IS_MAC);
}

function shortcutDisplay(actionId) {
  const action = SHORTCUT_ACTIONS.find((item) => item.id === actionId);
  return action ? comboDisplayFor(action) : "";
}

function findShortcutForEvent(event) {
  for (const action of SHORTCUT_ACTIONS) {
    for (const combo of effectiveCombos(action)) {
      if (Shortcuts.matchCombo(combo, event, IS_MAC)) return action;
    }
  }
  return null;
}

function findShortcutConflict(actionId, combo, overrides) {
  const target = Shortcuts.canonicalCombo(combo, IS_MAC);
  if (!target) return null;
  for (const action of SHORTCUT_ACTIONS) {
    if (action.id === actionId) continue;
    for (const candidate of effectiveCombos(action, overrides)) {
      if (Shortcuts.canonicalCombo(candidate, IS_MAC) === target) return action;
    }
  }
  return null;
}

function enqueueEngine(task) {
  const next = engineQueue.then(task, task);
  engineQueue = next.catch(() => {});
  return next;
}

function call(command, args) {
  return invoke ? invoke(command, args) : Promise.reject(new Error("no runtime"));
}

function renderGraphicsReadout(info) {
  const select = el("graphics-mode");
  if (info.mode === "auto" || info.mode === "software") select.value = info.mode;
  let label = info.backend === "gpu" ? I18n.t("graphics.gpu") : I18n.t("graphics.software");
  if (info.backend === "software" && info.reason) label += " — " + info.reason;
  const readout = el("graphics-readout");
  readout.textContent = label;
  readout.title = info.reason || label;
}

function applyGraphics(result) {
  const info = result && result.graphics;
  if (!info) return;
  lastGraphicsInfo = info;
  renderGraphicsReadout(info);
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
  announce(I18n.t("msg.restored"));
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
  syncA11y({ announcement: message });
}

function showViewNotice(message, isError = false) {
  const notice = el("view-notice");
  if (!notice) return;
  notice.hidden = !message;
  notice.textContent = message || "";
  notice.title = message || "";
  notice.classList.toggle("is-error", Boolean(isError));
}

function updateDetachedCount(count) {
  const numeric = Number.isFinite(count) ? Math.max(0, Math.round(count)) : 0;
  state.detachedViews = numeric;
  const badge = el("detached-count");
  if (badge) {
    badge.hidden = numeric === 0;
    badge.textContent = String(numeric);
    badge.setAttribute("aria-label", numeric + " detached view" + (numeric === 1 ? "" : "s") + " open");
  }
  renderA11yReadout();
}

function renderA11yReadout() {
  const readout = el("a11y-readout");
  if (!readout) return;
  const parts = [];
  if (state.reducedMotion) parts.push("reduced-motion");
  if (state.highContrast) parts.push("high-contrast");
  if (state.activeModal) parts.push("dialog:" + state.activeModal);
  if (state.detachedViews > 0) parts.push(state.detachedViews + " view" + (state.detachedViews === 1 ? "" : "s"));
  const text = parts.length ? parts.join(", ") : "standard";
  readout.textContent = text;
  readout.title = "Accessibility state (" + state.focusTarget + "): " + text;
  readout.setAttribute("aria-label", "Accessibility state: " + text + ", focus " + state.focusTarget);
}

function syncA11y(patch = {}) {
  const payload = { ...patch };
  if (typeof patch.reducedMotion === "boolean") state.reducedMotion = patch.reducedMotion;
  if (typeof patch.highContrast === "boolean") state.highContrast = patch.highContrast;
  if (typeof patch.focusTarget === "string") state.focusTarget = patch.focusTarget;
  if (Object.prototype.hasOwnProperty.call(patch, "activeModal")) state.activeModal = patch.activeModal;
  renderA11yReadout();
  if (!invoke) return;
  call("update_accessibility_state", { update: payload }).catch(() => {});
}

// Pure focus-trap and focus-restore rules matching the unit-tested helpers in src/views.rs.
function trapFocusIndex(current, count, shift) {
  if (count === 0) return null;
  const last = count - 1;
  if (shift) {
    return current <= 0 || current >= count ? last : current - 1;
  }
  return current < 0 || current >= last ? 0 : current + 1;
}

function resolveFocusRestore(hasOpener, openerConnected, hasFallback) {
  if (hasOpener && openerConnected) return "opener";
  if (hasFallback) return "fallback";
  return "none";
}

function getFocusable(container) {
  const selector = 'button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])';
  return Array.from(container.querySelectorAll(selector)).filter((node) => !node.hidden && node.offsetParent !== null);
}

const appShell = el("app-shell");
let activeModalState = null;

function openModal(modalId, opener, initialFocusEl) {
  if (activeModalState) closeModal(false);
  const modal = el(modalId);
  if (!modal) return;
  modal.hidden = false;
  if (appShell) {
    appShell.inert = true;
    appShell.setAttribute("aria-hidden", "true");
  }
  activeModalState = {
    id: modalId,
    modal,
    opener: opener || document.activeElement,
  };
  syncA11y({ activeModal: modalId, focusTarget: "modal:" + modalId });
  const focusables = getFocusable(modal);
  const target = initialFocusEl && !initialFocusEl.disabled ? initialFocusEl : focusables[0];
  if (target && typeof target.focus === "function") target.focus();
}

function closeModal(restoreFocus = true) {
  if (!activeModalState) return;
  const { modal, opener } = activeModalState;
  modal.hidden = true;
  activeModalState = null;
  if (appShell) {
    appShell.inert = false;
    appShell.removeAttribute("aria-hidden");
  }
  syncA11y({ activeModal: null });
  if (!restoreFocus) return;
  const decision = resolveFocusRestore(
    Boolean(opener && typeof opener.focus === "function"),
    Boolean(opener && opener.isConnected),
    Boolean(canvas && typeof canvas.focus === "function")
  );
  if (decision === "opener") opener.focus();
  else if (decision === "fallback") canvas.focus();
}

function handleModalKeydown(event) {
  if (!activeModalState) return false;
  if (event.key === "Escape") {
    event.preventDefault();
    event.stopPropagation();
    closeModal(true);
    return true;
  }
  if (event.key === "Tab") {
    const focusables = getFocusable(activeModalState.modal);
    const current = focusables.indexOf(document.activeElement);
    const nextIndex = trapFocusIndex(current, focusables.length, event.shiftKey);
    event.preventDefault();
    if (nextIndex !== null) focusables[nextIndex].focus();
    return true;
  }
  return false;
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

function disableLayers(messageKey, vars) {
  layersDisabled = { key: messageKey, vars: vars || null };
  layers = [];
  layersList.replaceChildren();
  el("layers-empty").hidden = true;
  const count = el("layers-count");
  count.textContent = "—";
  count.setAttribute("aria-label", I18n.t("layers.unavailable"));
  el("layer-add").disabled = true;
  el("layer-remove").disabled = true;
  el("layer-props-open").disabled = true;
  layerOpacity.disabled = true;
  layerBlend.disabled = true;
  layersNote.hidden = false;
  layersNote.textContent = I18n.t(messageKey, vars);
  syncA11y({ layerCount: 0, activeLayerName: "" });
}

function layerCommand(command, args) {
  if (enginePending > 0 || state.drawing) {
    announce(I18n.t("msg.finishStrokeBeforeLayers"));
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
    const commandKey = "command." + command;
    const commandLabel = Object.prototype.hasOwnProperty.call(I18n.CATALOG.en, commandKey)
      ? I18n.t(commandKey)
      : command.replace(/_/g, " ");
    announce(I18n.t("msg.commandDone", { command: commandLabel }));
    return result;
  });
  return task;
}

function layerButton(command, layerId, disabled, title, svg) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = command.startsWith("move") ? "layer-move" : command === "properties" ? "layer-edit" : "layer-visibility";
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
const editSvg = '<svg viewBox="0 0 20 20" aria-hidden="true"><path d="M4 13.5 13.2 4.3a1.4 1.4 0 0 1 2 0l.5.5a1.4 1.4 0 0 1 0 2L6.5 16H4v-2.5Z"/></svg>';

function renderLayers(items) {
  layersDisabled = null;
  layers = Array.isArray(items) ? items.slice().reverse() : []; // document is bottom→top; panel is top→bottom
  layersList.replaceChildren();
  el("layers-empty").hidden = layers.length > 0;
  const count = el("layers-count");
  count.textContent = String(layers.length);
  count.setAttribute("aria-label", I18n.t("layers.count", { n: layers.length }));
  layersNote.hidden = true;
  layersNote.textContent = "";
  el("layer-add").disabled = false;
  el("layer-remove").disabled = layers.length <= 1;
  const active = layers.find((layer) => layer.active);
  el("layer-props-open").disabled = !active;
  layerOpacity.disabled = !active;
  layerBlend.disabled = !active;
  if (active) {
    const percent = Math.round(Number(active.opacity) * 100);
    layerOpacity.value = String(percent);
    el("layer-opacity-value").textContent = percent + "%";
    layerBlend.value = String(active.blend).toLowerCase();
  }
  syncA11y({ layerCount: layers.length, activeLayerName: active ? active.name : "" });
  for (const layer of layers) {
    const row = document.createElement("li");
    row.className = "layer-row" + (layer.active ? " is-active" : "");

    const name = document.createElement("div");
    name.className = "layer-name";
    if (layer.active) {
      const tag = document.createElement("span");
      tag.className = "layer-active-tag";
      tag.textContent = I18n.t("layers.activeTag");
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
      layerButton("properties", layer.id, false, "Edit properties for " + layer.name, editSvg),
      layerButton("move_up", layer.id, index === 0, I18n.t("layers.moveUp"), upSvg),
      layerButton("move_down", layer.id, index === layers.length - 1, I18n.t("layers.moveDown"), downSvg)
    );

    const meta = document.createElement("div");
    meta.className = "layer-meta";
    const blendName = String(layer.blend).toLowerCase();
    const blendKey = "blend." + blendName;
    const blendLabel = Object.prototype.hasOwnProperty.call(I18n.CATALOG.en, blendKey)
      ? I18n.t(blendKey)
      : blendName;
    meta.textContent = Math.round(Number(layer.opacity) * 100) + "% · " + blendLabel;

    row.append(name, move, meta);
    name.setAttribute("role", "button");
    name.setAttribute("tabindex", "0");
    name.setAttribute("aria-label", I18n.t(layer.active ? "layers.activeLayer" : "layers.activateLayer", { name: layer.name }));
    const activate = () => {
      if (!layer.active) layerCommand("set_active_layer", { id: layer.id }).catch(() => {});
    };
    name.addEventListener("click", activate);
    name.addEventListener("keydown", (event) => {
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        activate();
      } else if (event.key === "ArrowUp" || event.key === "ArrowDown") {
        event.preventDefault();
        const items = Array.from(layersList.querySelectorAll(".layer-name"));
        const pos = items.indexOf(name);
        const next = event.key === "ArrowUp" ? pos - 1 : pos + 1;
        if (next >= 0 && next < items.length) items[next].focus();
      }
    });
    row.prepend(layerButton("visibility", layer.id, false,
      I18n.t(layer.visible ? "layers.hide" : "layers.show", { name: layer.name }), eyeSvg));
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
    syncA11y({ selectionActive: false });
    return;
  }
  const screen = canvas.getBoundingClientRect();
  selectionOverlay.style.left = (rect.x * screen.width / W) + "px";
  selectionOverlay.style.top = (rect.y * screen.height / H) + "px";
  selectionOverlay.style.width = (rect.width * screen.width / W) + "px";
  selectionOverlay.style.height = (rect.height * screen.height / H) + "px";
  selectionOverlay.hidden = false;
  el("clear-selection").disabled = false;
  syncA11y({ selectionActive: true });
}

function refreshLayers() {
  if (!invoke) {
    disableLayers("msg.layersRequireApp");
    return Promise.resolve();
  }
  return call("list_layers", {}).then(renderLayers).catch((error) => {
    disableLayers("msg.layersUnavailable", { error: error.message || error });
    announce(I18n.t("msg.layerListFailed", { error: error.message || error }));
  });
}

function renderInputCapabilities(caps) {
  lastInputCaps = caps || null;
  const readout = el("input-readout");
  if (!caps || caps.backend !== "helper") {
    const label = I18n.t("input.pointer");
    readout.textContent = label;
    readout.title = Array.isArray(caps && caps.notes) && caps.notes.length
      ? caps.notes.join(" · ")
      : I18n.t("input.generic");
    readout.setAttribute("aria-label", I18n.t("input.aria", { value: label }));
    return;
  }
  const features = [];
  if (caps.pressure) features.push(I18n.t("input.pressure"));
  if (caps.tilt) features.push(I18n.t("input.tilt"));
  if (caps.coalesced) features.push(I18n.t("input.coalesced"));
  const label = features.length
    ? I18n.t("input.tablet", { features: features.join(", ") })
    : I18n.t("input.tabletPartial");
  const details = [];
  if (caps.droppedPackets > 0) details.push(I18n.t("input.dropped", { n: caps.droppedPackets }));
  if (Array.isArray(caps.notes)) details.push(...caps.notes);
  readout.textContent = label;
  readout.title = details.length ? details.join(" · ") : I18n.t("input.helper");
  readout.setAttribute("aria-label", details.length
    ? I18n.t("input.ariaDetails", { value: label, details: details.join(". ") })
    : I18n.t("input.aria", { value: label }));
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

function toolLabel(tool) {
  return I18n.t("tool." + tool);
}

function updateToolReadout() {
  el("tool-readout").textContent = toolLabel(state.tool);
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
  updateToolReadout();
  syncA11y({ activeTool: tool });
  if (!quiet) {
    announce(I18n.t("msg.toolSelected", { tool: toolLabel(tool) }));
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
    announce(I18n.t("msg.color", { value: color.toUpperCase() }));
    persistSettings();
  }
}

function setBrushSize(size, quiet = false) {
  const next = Number.isFinite(size) ? Math.min(64, Math.max(1, Math.round(size))) : 8;
  state.size = next;
  if (state.preferences) state.preferences.brush.size = next;
  const text = I18n.t("unit.px", { value: next });
  el("size-input").value = String(next);
  el("size-value").textContent = text;
  el("size-readout").textContent = text;
  if (!quiet) {
    announce(I18n.t("msg.brushSize", { value: text }));
    persistSettings();
  }
}

function setBrushOpacity(percent, quiet = false) {
  const next = Number.isFinite(percent) ? Math.min(100, Math.max(5, Math.round(percent / 5) * 5)) : 100;
  state.opacity = next;
  if (state.preferences) state.preferences.brush.opacity = next / 100;
  const text = I18n.t("unit.percent", { value: next });
  el("opacity-input").value = String(next);
  el("opacity-value").textContent = text;
  el("opacity-readout").textContent = text;
  if (!quiet) {
    announce(I18n.t("msg.opacity", { value: text }));
    persistSettings();
  }
}

function setBrushSoftness(softness) {
  const next = Number.isFinite(softness) ? Math.min(1, Math.max(0, softness)) : 0;
  state.softness = next;
  if (state.preferences) state.preferences.brush.softness = next;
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
  announce(I18n.t(state.tool === "eraser" ? "msg.erasing" : "msg.drawing"));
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
      hardness: 1 - state.softness,
      color: state.tool === "eraser" ? hexRgba(paper) : hexRgba(state.color),
      opacity: state.opacity / 100,
      blend: state.tool === "eraser" ? "erase" : state.brushBlend,
    },
  };
}

function engineStroke(payload) {
  return call("apply_stroke", payload).then((result) => {
    paintFrame(result);
    autosavePending = true;
    announce(I18n.t(payload.brush.blend === "erase" ? "msg.erasedEngine" : "msg.drawnEngine"));
  });
}

// shortcut: the JS fallback draws hard edges only; softness applies to the Rust engine.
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
        syncOutputControls();
        if (hadEngine) {
          undoStack.length = 0;
          redoStack.length = 0;
          layerHistory.length = 0;
        }
        snapshot();
        jsStroke(stroke.path, wasTap, stroke.last, stroke.style, stroke.lineWidth, stroke.alpha);
        announce(I18n.t("msg.engineStrokeFailed", { error: error.message || error }));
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
    announce(I18n.t("msg.finishStrokeBeforeFill"));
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
      const scope = I18n.t(payload.scope === "merged" ? "fill.merged" : "fill.active");
      announce(I18n.t("msg.filled", { scope }));
    } catch (error) {
      announce(I18n.t("msg.fillFailed", { error: error.message || error }));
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
  if (rect.width <= 0 || rect.height <= 0) { setSelection(null); announce(I18n.t("msg.selectionCancelled")); return; }
  if (!invoke) {
    setSelection(rect);
    announce(I18n.t("msg.selectionLocalUnavailable"));
    return;
  }
  call("select_rect", { x: rect.x, y: rect.y, width: rect.width, height: rect.height })
    .then((selected) => {
      autosavePending = true;
      if (selected) {
        setSelection(rect);
        announce(I18n.t("msg.selectionReady", { shortcut: shortcutDisplay("selection.clear") }));
      } else {
        setSelection(null);
        announce(I18n.t("msg.selectionOutside"));
      }
    })
    .catch((error) => { setSelection(null); announce(I18n.t("msg.selectionFailed", { error: error.message || error })); });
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

el("size-input").addEventListener("input", (event) => setBrushSize(Number(event.target.value)));
el("opacity-input").addEventListener("input", (event) => setBrushOpacity(Number(event.target.value)));
el("tolerance-input").addEventListener("input", (event) => {
  state.tolerance = Number(event.target.value);
  el("tolerance-value").textContent = String(state.tolerance);
  announce(I18n.t("msg.fillTolerance", { value: state.tolerance }));
});
el("fill-scope").addEventListener("change", (event) => {
  state.fillScope = event.target.value;
  announce(I18n.t("msg.fillScope", {
    scope: I18n.t(state.fillScope === "merged" ? "fill.merged" : "fill.active"),
  }));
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
  announce(I18n.t(verb === "undo" ? "msg.undoDone" : "msg.redoDone"));
}

function undo() {
  if (state.drawing || enginePending > 0 || (!undoStack.length && !engineReady)) return;
  if (engineReady) {
    call("undo", {}).then((r) => historyResult(r, "undo")).catch((error) => {
      announce(I18n.t("msg.engineUndoFailed", { error: error.message || error }));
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
      announce(I18n.t("msg.engineRedoFailed", { error: error.message || error }));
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
      announce(I18n.t("msg.layerCleared"));
    }).catch((error) => {
      announce(I18n.t("msg.engineClearFailed", { error: error.message || error }));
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
  announce(I18n.t("msg.canvasCleared"));
}

function clearSelection() {
  if (!state.selection || enginePending > 0) return;
  if (!invoke) { announce(I18n.t("msg.selectionLocalUnavailableShort")); return; }
  call("clear_selection", {}).then((result) => {
    paintFrame(result);
    autosavePending = true;
    pushCheckpoint();
    setSelection(null);
    announce(I18n.t("msg.selectionCleared"));
  }).catch((error) => announce(I18n.t("msg.clearSelectionFailed", { error: error.message || error })));
}

function normalizePreferences(raw) {
  const prefs = defaultPreferences();
  if (!raw || typeof raw !== "object") return prefs;
  const background = raw.canvas && raw.canvas.background;
  if (typeof background === "string" && /^#[0-9a-f]{6}$/i.test(background)) {
    prefs.canvas.background = background.toLowerCase();
  }
  if (raw.graphics === "auto" || raw.graphics === "software") prefs.graphics = raw.graphics;
  if (raw.brush && typeof raw.brush === "object") {
    if (Number.isFinite(raw.brush.size)) prefs.brush.size = Math.min(64, Math.max(1, Math.round(raw.brush.size)));
    if (Number.isFinite(raw.brush.opacity)) prefs.brush.opacity = Math.min(1, Math.max(0.05, raw.brush.opacity));
    if (Number.isFinite(raw.brush.softness)) prefs.brush.softness = Math.min(1, Math.max(0, raw.brush.softness));
  }
  if (raw.shortcuts && typeof raw.shortcuts === "object" && !Array.isArray(raw.shortcuts)) {
    for (const [action, combo] of Object.entries(raw.shortcuts)) {
      if (typeof action !== "string" || !action.trim() || action.length > 64) continue;
      if (typeof combo !== "string") continue;
      const trimmed = combo.trim();
      if (trimmed.length <= 32 && Shortcuts.parseCombo(trimmed)) prefs.shortcuts[action] = trimmed;
    }
  }
  if (I18n.SUPPORTED.includes(raw.language)) prefs.language = raw.language;
  prefs.languageChosen = Boolean(raw.languageChosen);
  if (Number.isFinite(raw.uiScale)) prefs.uiScale = Math.min(2, Math.max(0.75, raw.uiScale));
  return prefs;
}

function copyToClipboard() {
  if (!invoke) { announce(I18n.t("msg.clipboardRequiresApp")); return; }
  if (state.drawing || enginePending > 0) return;
  enqueueEngine(() => call("copy_to_clipboard", {}))
    .then((bytes) => {
      if (!Array.isArray(bytes) || !bytes.length) throw new Error("invalid PNG bytes");
      announce(I18n.t("msg.copied"));
    })
    .catch((error) => announce(I18n.t("msg.copyFailed", { error: error.message || error })));
}

function pasteFromClipboard() {
  if (!invoke) { announce(I18n.t("msg.clipboardRequiresApp")); return; }
  if (state.drawing || enginePending > 0) return;
  enqueueEngine(() => call("paste_from_clipboard", {}))
    .then((result) => {
      paintFrame(result);
      pushCheckpoint();
      refreshLayers().catch(() => {});
      announce(I18n.t("msg.pasted"));
    })
    .catch((error) => announce(I18n.t("msg.pasteFailed", { error: error.message || error })));
}

function currentSettings() {
  const prefs = state.preferences;
  return {
    title: el("doc-title").value,
    tool: state.tool,
    graphics: state.graphics,
    color: state.color,
    size: state.size,
    opacity: state.opacity / 100,
    windowWidth: window.innerWidth,
    windowHeight: window.innerHeight,
    preferences: {
      canvas: { background: prefs.canvas.background },
      graphics: state.graphics,
      brush: {
        size: prefs.brush.size,
        opacity: prefs.brush.opacity,
        softness: prefs.brush.softness,
      },
      shortcuts: { ...prefs.shortcuts },
      language: prefs.language,
      languageChosen: prefs.languageChosen,
      uiScale: prefs.uiScale,
    },
  };
}

function persistSettings() {
  if (!invoke || loadingSettings) return Promise.resolve();
  return call("set_settings", { settings: currentSettings() }).catch(() => {});
}

function persistSettingsChecked() {
  if (!invoke || loadingSettings) return Promise.resolve();
  return call("set_settings", { settings: currentSettings() });
}

function syncUntitledTitle() {
  const input = el("doc-title");
  const current = input.value.trim();
  const untitled = new Set(I18n.SUPPORTED.map((lang) => I18n.translate(lang, "doc.untitled")));
  if (!current || untitled.has(current)) input.value = I18n.t("doc.untitled");
}

function applyCanvasBackground(color, repaint = true) {
  if (!/^#[0-9a-f]{6}$/i.test(color)) return;
  paper = color.toLowerCase();
  document.documentElement.style.setProperty("--paper", paper);
  if (repaint && !engineReady && !state.dirty) {
    ctx.save();
    ctx.globalAlpha = 1;
    ctx.fillStyle = paper;
    ctx.fillRect(0, 0, W, H);
    ctx.restore();
  }
}

function applyUiScale(scale) {
  const next = Number.isFinite(scale) ? Math.min(2, Math.max(0.75, scale)) : 1;
  document.documentElement.style.setProperty("--ui-scale", String(next));
}

function applyTranslations() {
  document.title = I18n.t("app.title");
  document.documentElement.lang = I18n.currentLanguage();
  document.querySelectorAll("[data-i18n]").forEach((node) => {
    node.textContent = I18n.t(node.getAttribute("data-i18n"));
  });
  document.querySelectorAll("[data-i18n-title]").forEach((node) => {
    const action = node.getAttribute("data-shortcut");
    node.title = I18n.t(node.getAttribute("data-i18n-title"), action ? { shortcut: shortcutDisplay(action) } : undefined);
  });
  document.querySelectorAll("[data-i18n-aria-label]").forEach((node) => {
    const action = node.getAttribute("data-shortcut");
    node.setAttribute("aria-label", I18n.t(node.getAttribute("data-i18n-aria-label"), action ? { shortcut: shortcutDisplay(action) } : undefined));
  });
}

function updateShortcutUi() {
  applyTranslations();
  el("status-hint").textContent = I18n.t("status.hint", {
    undo: shortcutDisplay("edit.undo"),
    select: shortcutDisplay("tool.select"),
    fill: shortcutDisplay("tool.fill"),
    clear: shortcutDisplay("selection.clear"),
    save: shortcutDisplay("file.save"),
  });
  el("empty-hint-sub").textContent = I18n.t("hint.sub", {
    brush: shortcutDisplay("tool.brush"),
    eraser: shortcutDisplay("tool.eraser"),
    select: shortcutDisplay("tool.select"),
    fill: shortcutDisplay("tool.fill"),
  });
}

function refreshLocalizedUi() {
  updateShortcutUi();
  syncUntitledTitle();
  updateToolReadout();
  setBrushSize(state.size, true);
  setBrushOpacity(state.opacity, true);
  if (lastGraphicsInfo) renderGraphicsReadout(lastGraphicsInfo);
  renderInputCapabilities(lastInputCaps);
  if (layers.length) renderLayers(layers.slice().reverse());
  if (layersDisabled) disableLayers(layersDisabled.key, layersDisabled.vars);
  if (!invoke) el("graphics-readout").textContent = I18n.t("graphics.local");
  if (timelapse.readoutKey) renderTimelapseReadout(timelapse.readoutKey, timelapse.readoutVars);
  if (prefsDialog.open) renderShortcutRows();
}

function applySettings(settings) {
  if (!settings || typeof settings !== "object") {
    refreshLocalizedUi();
    return;
  }
  state.preferences = normalizePreferences(settings.preferences);
  if (settings.graphics === "software") state.preferences.graphics = "software";
  state.graphics = state.preferences.graphics;
  I18n.setLanguage(state.preferences.language);
  if (typeof settings.title === "string" && settings.title) {
    el("doc-title").value = settings.title;
  }
  if (settings.tool === "brush" || settings.tool === "eraser" || settings.tool === "select" || settings.tool === "fill") {
    setTool(settings.tool, true);
  }
  if (typeof settings.color === "string" && /^#[0-9a-f]{6}$/i.test(settings.color)) setColor(settings.color, true);
  setBrushSize(Number.isFinite(settings.size) ? settings.size : state.preferences.brush.size, true);
  setBrushOpacity(Number.isFinite(settings.opacity) ? settings.opacity * 100 : state.preferences.brush.opacity * 100, true);
  setBrushSoftness(state.preferences.brush.softness);
  applyCanvasBackground(state.preferences.canvas.background);
  applyUiScale(state.preferences.uiScale);
  refreshLocalizedUi();
}

function graphicsLabel(mode) {
  return I18n.t(mode === "software" ? "graphics.software" : "graphics.auto");
}

function setGraphicsMode(mode, options) {
  const opts = options || {};
  const next = mode === "software" ? "software" : "auto";
  const previous = state.graphics;
  state.graphics = next;
  state.preferences.graphics = next;
  el("graphics-mode").value = next;
  if (opts.persist !== false) persistSettings();
  if (!invoke || !engineReady) {
    if (opts.announce !== false) announce(I18n.t("msg.graphicsSet", { mode: graphicsLabel(next) }));
    return Promise.resolve();
  }
  return call("set_graphics_mode", { mode: next }).then((frame) => {
    paintFrame(frame);
    if (opts.announce !== false) announce(I18n.t("msg.graphicsSet", { mode: graphicsLabel(next) }));
  }).catch((error) => {
    state.graphics = previous;
    state.preferences.graphics = previous;
    el("graphics-mode").value = previous;
    if (opts.persist !== false) persistSettings();
    announce(I18n.t("msg.graphicsFailed", { error: error.message || error }));
    throw error;
  });
}

function openProject() {
  if (!invoke) { announce(I18n.t("msg.projectRequiresApp")); return; }
  if (enginePending > 0) return;
  call("pick_open_path", {}).then((path) => {
    if (!path) { announce(I18n.t("msg.openCancelled")); return null; }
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
    syncOutputControls();
    autosavePending = true;
    syncHistoryButtons();
    setSelection(null);
    refreshLayers();
    announce(I18n.t("msg.opened", { title: result.title || I18n.t("msg.projectWord") }));
  }).catch((error) => announce(I18n.t("msg.openFailed", { error: error.message || error })));
}

function saveProject() {
  if (!invoke) { announce(I18n.t("msg.projectRequiresApp")); return; }
  if (enginePending > 0) return;
  call("export_project", {}).then((bytes) => {
    if (!Array.isArray(bytes)) throw new Error("invalid project bytes");
    return call("pick_save_path", {}).then((path) => {
      if (!path) { announce(I18n.t("msg.saveCancelled")); return; }
      return call("write_file_bytes", { path, bytes }).then(() => announce(I18n.t("msg.savedProject", { path })));
    });
  }).catch((error) => announce(I18n.t("msg.saveProjectFailed", { error: error.message || error })));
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
    announce(I18n.t("msg.saved", { name: link.download }));
  };
  if (engineReady) {
    call("export_png", {}).then((bytes) => {
      if (!Array.isArray(bytes)) throw new Error("invalid PNG bytes");
      const url = URL.createObjectURL(new Blob([Uint8Array.from(bytes)], { type: "image/png" }));
      download(url, true);
    }).catch((error) => {
      announce(I18n.t("msg.engineExportFailed", { error: error.message || error }));
      download(canvas.toDataURL("image/png"), false);
    });
    return;
  }
  download(canvas.toDataURL("image/png"), false);
}

const TIMELAPSE_DELAY_MS = 100;
const TIMELAPSE_POLL_MS = 250;
const timelapse = {
  frames: 0,
  timer: 0,
  generation: 0,
  starting: false,
  running: false,
  pollBusy: false,
  readoutKey: "",
  readoutVars: null,
};
let printBusy = false;

function hasEngineDocument() {
  return Boolean(invoke && engineReady);
}

function saveBlob(blob, name) {
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.download = name;
  link.href = url;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function syncOutputControls() {
  const ready = hasEngineDocument();
  const active = timelapse.starting || timelapse.running;
  el("print-pdf").disabled = !ready || printBusy;
  el("timelapse-record").disabled = !ready || active;
  el("timelapse-export").disabled = !ready || active;
  el("timelapse-cancel").disabled = !ready || !timelapse.running;
}

function renderTimelapseReadout(key, vars) {
  timelapse.readoutKey = key || "";
  timelapse.readoutVars = vars || null;
  el("timelapse-readout").textContent = key ? I18n.t(key, vars) : "";
}

function printPdf() {
  if (!hasEngineDocument() || printBusy) return;
  printBusy = true;
  syncOutputControls();
  announce(I18n.t("msg.printPdfWorking"));
  call("export_print_pdf", {}).then((bytes) => {
    if (!Array.isArray(bytes) || bytes.length === 0) throw new Error("invalid PDF bytes");
    saveBlob(new Blob([Uint8Array.from(bytes)], { type: "application/pdf" }), "document.pdf");
    announce(I18n.t("msg.printPdfDone"));
  }).catch((error) => {
    announce(I18n.t("msg.printPdfFailed", { error: error.message || error }));
  }).finally(() => {
    printBusy = false;
    syncOutputControls();
  });
}

function recordTimelapseFrame() {
  if (!hasEngineDocument() || timelapse.starting || timelapse.running) return;
  call("timelapse_record", {}).then((count) => {
    const frames = Number(count);
    if (!Number.isFinite(frames)) throw new Error("invalid frame count");
    timelapse.frames = frames;
    renderTimelapseReadout("timelapse.frames", { count: frames });
    announce(I18n.t("msg.timelapseRecorded", { count: frames }));
  }).catch((error) => {
    announce(I18n.t("msg.timelapseRecordFailed", { error: error.message || error }));
  });
}

function stopTimelapsePoll() {
  if (!timelapse.timer) return;
  clearInterval(timelapse.timer);
  timelapse.timer = 0;
}

function applyTimelapseStatus(exportStatus, generation) {
  if (generation !== timelapse.generation || !exportStatus) return;
  const phase = exportStatus.phase;
  if (phase === "running") {
    const completed = Number(exportStatus.completedFrames) || 0;
    const total = Number(exportStatus.totalFrames) || 0;
    timelapse.running = true;
    syncOutputControls();
    renderTimelapseReadout("timelapse.progress", { completed, total });
    if (!timelapse.timer) {
      timelapse.timer = setInterval(() => pollTimelapseExport(generation), TIMELAPSE_POLL_MS);
    }
    return;
  }
  stopTimelapsePoll();
  timelapse.running = false;
  syncOutputControls();
  renderTimelapseReadout("");
  if (phase === "complete") {
    if (!Array.isArray(exportStatus.bytes) || exportStatus.bytes.length === 0) {
      announce(I18n.t("msg.timelapseExportIncomplete"));
      return;
    }
    saveBlob(new Blob([Uint8Array.from(exportStatus.bytes)], { type: "image/apng" }), "timelapse.apng");
    announce(I18n.t("msg.timelapseExportDone"));
  } else if (phase === "cancelled") {
    announce(I18n.t("msg.timelapseExportCancelled"));
  } else if (phase === "failed") {
    announce(I18n.t("msg.timelapseExportFailed", { error: exportStatus.error || phase }));
  }
}

function pollTimelapseExport(generation) {
  if (timelapse.pollBusy || !timelapse.running || generation !== timelapse.generation) return;
  timelapse.pollBusy = true;
  call("timelapse_export_status", {}).then((exportStatus) => {
    timelapse.pollBusy = false;
    applyTimelapseStatus(exportStatus, generation);
  }).catch((error) => {
    timelapse.pollBusy = false;
    if (generation !== timelapse.generation) return;
    stopTimelapsePoll();
    timelapse.running = false;
    syncOutputControls();
    renderTimelapseReadout("");
    announce(I18n.t("msg.timelapseExportFailed", { error: error.message || error }));
  });
}

function startTimelapseExport() {
  if (!hasEngineDocument() || timelapse.starting || timelapse.running) return;
  timelapse.generation += 1;
  const generation = timelapse.generation;
  timelapse.starting = true;
  timelapse.pollBusy = false;
  renderTimelapseReadout("timelapse.working");
  syncOutputControls();
  call("timelapse_export_start", { delayMs: TIMELAPSE_DELAY_MS }).then((exportStatus) => {
    if (generation !== timelapse.generation) return;
    timelapse.starting = false;
    if (!exportStatus || typeof exportStatus !== "object") throw new Error("invalid export status");
    timelapse.frames = 0;
    announce(I18n.t("msg.timelapseStarted", { total: Number(exportStatus.totalFrames) || 0 }));
    applyTimelapseStatus(exportStatus, generation);
  }).catch((error) => {
    if (generation !== timelapse.generation) return;
    timelapse.starting = false;
    stopTimelapsePoll();
    timelapse.running = false;
    syncOutputControls();
    renderTimelapseReadout(timelapse.frames > 0 ? "timelapse.frames" : "", { count: timelapse.frames });
    announce(I18n.t("msg.timelapseStartFailed", { error: error.message || error }));
  });
}

function cancelTimelapseExport() {
  if (!timelapse.running) return;
  const generation = timelapse.generation;
  el("timelapse-cancel").disabled = true;
  call("timelapse_export_cancel", {}).then((exportStatus) => {
    if (generation !== timelapse.generation) return;
    applyTimelapseStatus(exportStatus, generation);
  }).catch((error) => {
    if (generation !== timelapse.generation) return;
    stopTimelapsePoll();
    timelapse.running = false;
    syncOutputControls();
    renderTimelapseReadout("");
    announce(I18n.t("msg.timelapseExportFailed", { error: error.message || error }));
  });
}

// Preferences dialog
const prefsDialog = el("preferences-dialog");
const langDialog = el("language-dialog");
let draftPreferences = null;
let captureAction = null;

function setSelectValue(select, value) {
  if (!Array.from(select.options).some((option) => option.value === value)) {
    const option = document.createElement("option");
    option.value = value;
    option.textContent = Math.round(Number(value) * 100) + "%";
    select.append(option);
  }
  select.value = value;
}

function showPrefsError(message) {
  const error = el("prefs-error");
  error.textContent = message;
  error.hidden = !message;
}

function hidePrefsError() {
  showPrefsError("");
}

function currentOverrides() {
  return draftPreferences ? draftPreferences.shortcuts : state.preferences.shortcuts;
}

function renderShortcutRows() {
  const list = el("prefs-shortcuts-list");
  const overrides = currentOverrides();
  list.replaceChildren();
  for (const action of SHORTCUT_ACTIONS) {
    const row = document.createElement("li");
    row.className = "shortcut-row";
    const name = document.createElement("span");
    name.className = "shortcut-name";
    name.textContent = I18n.t(action.labelKey);
    const combo = document.createElement("button");
    combo.type = "button";
    combo.className = "shortcut-combo" + (captureAction === action.id ? " is-listening" : "");
    combo.textContent = captureAction === action.id
      ? I18n.t("prefs.shortcutListening")
      : comboDisplayFor(action, overrides);
    combo.setAttribute("aria-label", I18n.t("prefs.shortcutEdit", { action: I18n.t(action.labelKey) }));
    combo.setAttribute("aria-pressed", String(captureAction === action.id));
    combo.addEventListener("click", () => beginCapture(action.id));
    const reset = document.createElement("button");
    reset.type = "button";
    reset.className = "action-button shortcut-reset";
    reset.textContent = I18n.t("prefs.shortcutReset");
    reset.setAttribute("aria-label", I18n.t("prefs.shortcutResetAria", { action: I18n.t(action.labelKey) }));
    reset.disabled = !Object.prototype.hasOwnProperty.call(overrides, action.id);
    reset.addEventListener("click", () => {
      if (captureAction) endCapture();
      delete overrides[action.id];
      hidePrefsError();
      renderShortcutRows();
    });
    row.append(name, combo, reset);
    list.append(row);
  }
  const count = SHORTCUT_ACTIONS.filter((action) => Object.prototype.hasOwnProperty.call(overrides, action.id)).length;
  el("prefs-shortcuts-summary").textContent = count === 0
    ? I18n.t("prefs.shortcutsDefault")
    : I18n.t("prefs.shortcutsCustom", { n: count });
}

function onCaptureKey(event) {
  if (!captureAction) return;
  event.preventDefault();
  event.stopPropagation();
  if (event.key === "Escape") {
    endCapture();
    return;
  }
  if (["Shift", "Control", "Alt", "Meta"].includes(event.key)) return;
  const combo = Shortcuts.comboFromEvent(event, IS_MAC);
  if (!combo) {
    showPrefsError(I18n.t("prefs.shortcutInvalid"));
    return;
  }
  const overrides = currentOverrides();
  const conflict = findShortcutConflict(captureAction, combo, overrides);
  if (conflict) {
    showPrefsError(I18n.t("prefs.shortcutConflict", { action: I18n.t(conflict.labelKey) }));
    return;
  }
  overrides[captureAction] = combo;
  hidePrefsError();
  endCapture();
}

function beginCapture(actionId) {
  if (captureAction) endCapture();
  captureAction = actionId;
  hidePrefsError();
  renderShortcutRows();
  document.addEventListener("keydown", onCaptureKey, true);
}

function endCapture() {
  if (!captureAction) return;
  captureAction = null;
  document.removeEventListener("keydown", onCaptureKey, true);
  renderShortcutRows();
}

function populatePreferencesDialog() {
  const draft = draftPreferences;
  el("prefs-background").value = draft.canvas.background;
  el("prefs-background-value").textContent = draft.canvas.background.toUpperCase();
  el("prefs-graphics").value = draft.graphics;
  const size = Math.round(draft.brush.size);
  el("prefs-brush-size").value = String(size);
  el("prefs-brush-size-value").textContent = I18n.t("unit.px", { value: size });
  const opacity = Math.min(100, Math.max(5, Math.round(draft.brush.opacity * 100 / 5) * 5));
  el("prefs-brush-opacity").value = String(opacity);
  el("prefs-brush-opacity-value").textContent = I18n.t("unit.percent", { value: opacity });
  const softness = Math.min(100, Math.max(0, Math.round(draft.brush.softness * 100 / 5) * 5));
  el("prefs-brush-softness").value = String(softness);
  el("prefs-brush-softness-value").textContent = I18n.t("unit.percent", { value: softness });
  el("prefs-language").value = I18n.normalizeLanguage(draft.language);
  setSelectValue(el("prefs-scale"), String(draft.uiScale));
}

function openPreferences() {
  if (prefsDialog.open) return;
  draftPreferences = clonePreferences(state.preferences);
  draftPreferences.graphics = state.graphics;
  populatePreferencesDialog();
  hidePrefsError();
  el("prefs-local-note").hidden = Boolean(invoke);
  renderShortcutRows();
  prefsDialog.showModal();
  el("prefs-background").focus();
}

function applyPreferencesToUi(prefs) {
  I18n.setLanguage(prefs.language);
  applyCanvasBackground(prefs.canvas.background);
  applyUiScale(prefs.uiScale);
  setBrushSoftness(prefs.brush.softness);
  setBrushSize(prefs.brush.size, true);
  setBrushOpacity(prefs.brush.opacity * 100, true);
  refreshLocalizedUi();
}

function savePreferences() {
  if (!draftPreferences) return;
  hidePrefsError();
  const next = normalizePreferences(draftPreferences);
  next.languageChosen = true;
  if (next.graphics !== state.graphics && (enginePending > 0 || state.drawing)) {
    showPrefsError(I18n.t("msg.finishStrokeBeforeGraphics"));
    return;
  }
  if (captureAction) endCapture();
  const previousGraphics = state.graphics;
  state.preferences = next;
  applyPreferencesToUi(next);
  const switchGraphics = () => {
    if (next.graphics === previousGraphics) return Promise.resolve();
    return setGraphicsMode(next.graphics, { persist: false, announce: false });
  };
  return switchGraphics()
    .catch((error) => {
      const message = error && error.message ? error.message : String(error);
      showPrefsError(I18n.t("msg.graphicsFailed", { error: message }));
      throw error;
    })
    .then(() => persistSettingsChecked())
    .then(() => {
      prefsDialog.close();
      if (invoke) announce(I18n.t("prefs.saved"));
    })
    .catch((error) => {
      if (el("prefs-error").hidden) {
        const message = error && error.message ? error.message : String(error);
        showPrefsError(I18n.t("prefs.saveFailed", { error: message }));
      }
    });
}

function showLanguageDialog() {
  if (!langDialog || langDialog.open) return;
  langDialog.showModal();
  const first = langDialog.querySelector(".language-option");
  if (first) first.focus();
}

function chooseLanguage(language) {
  const lang = I18n.normalizeLanguage(language);
  state.preferences.language = lang;
  state.preferences.languageChosen = true;
  I18n.setLanguage(lang);
  refreshLocalizedUi();
  if (langDialog.open) langDialog.close();
  persistSettings();
  announce(I18n.t("msg.languageChosen", { language: I18n.NAMES[lang] }));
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
el("print-pdf").addEventListener("click", printPdf);
el("timelapse-record").addEventListener("click", recordTimelapseFrame);
el("timelapse-export").addEventListener("click", startTimelapseExport);
el("timelapse-cancel").addEventListener("click", cancelTimelapseExport);
syncOutputControls();
el("doc-title").addEventListener("change", persistSettings);
el("graphics-mode").addEventListener("change", (event) => {
  if (enginePending > 0 || state.drawing) {
    event.target.value = state.graphics;
    announce(I18n.t("msg.finishStrokeBeforeGraphics"));
    return;
  }
  setGraphicsMode(event.target.value).catch(() => {});
});

el("prefs-open").addEventListener("click", openPreferences);
el("prefs-close").addEventListener("click", () => prefsDialog.close());
el("prefs-cancel").addEventListener("click", () => prefsDialog.close());
el("prefs-save").addEventListener("click", () => { savePreferences(); });
prefsDialog.addEventListener("close", () => {
  if (captureAction) endCapture();
  draftPreferences = null;
  hidePrefsError();
});
prefsDialog.addEventListener("cancel", (event) => {
  if (captureAction) {
    event.preventDefault();
    endCapture();
  }
});
el("prefs-background").addEventListener("input", (event) => {
  if (!draftPreferences) return;
  draftPreferences.canvas.background = event.target.value.toLowerCase();
  el("prefs-background-value").textContent = draftPreferences.canvas.background.toUpperCase();
});
el("prefs-graphics").addEventListener("change", (event) => {
  if (draftPreferences) draftPreferences.graphics = event.target.value;
});
el("prefs-brush-size").addEventListener("input", (event) => {
  if (!draftPreferences) return;
  const size = Number(event.target.value);
  draftPreferences.brush.size = size;
  el("prefs-brush-size-value").textContent = I18n.t("unit.px", { value: size });
});
el("prefs-brush-opacity").addEventListener("input", (event) => {
  if (!draftPreferences) return;
  const value = Number(event.target.value);
  draftPreferences.brush.opacity = value / 100;
  el("prefs-brush-opacity-value").textContent = I18n.t("unit.percent", { value });
});
el("prefs-brush-softness").addEventListener("input", (event) => {
  if (!draftPreferences) return;
  const value = Number(event.target.value);
  draftPreferences.brush.softness = value / 100;
  el("prefs-brush-softness-value").textContent = I18n.t("unit.percent", { value });
});
el("prefs-language").addEventListener("change", (event) => {
  if (draftPreferences) draftPreferences.language = event.target.value;
});
el("prefs-scale").addEventListener("change", (event) => {
  if (draftPreferences) draftPreferences.uiScale = Number(event.target.value);
});
langDialog.querySelectorAll(".language-option").forEach((button) => {
  button.addEventListener("click", () => chooseLanguage(button.dataset.language));
});
langDialog.addEventListener("cancel", (event) => {
  event.preventDefault();
  chooseLanguage(state.preferences.language);
});

layersList.addEventListener("click", (event) => {
  const button = event.target.closest("button[data-command]");
  if (!button || button.disabled) return;
  event.stopPropagation();
  const command = button.dataset.command;
  const id = Number(button.dataset.id);
  if (command === "visibility") {
    layerCommand("set_layer_visible", { id, visible: button.getAttribute("aria-pressed") !== "true" }).catch(() => {});
  } else if (command === "properties") {
    openLayerModal(id, button);
  } else if (command === "move_up" || command === "move_down") {
    // Panel index counts from the top; Rust positions count from the bottom.
    const index = layers.findIndex((layer) => layer.id === id);
    const bottomIndex = layers.length - 1 - index;
    const position = command === "move_up" ? bottomIndex + 1 : bottomIndex - 1;
    layerCommand("reorder_layer", { id, position }).catch(() => {});
  }
});
el("layer-props-open").addEventListener("click", () => {
  const active = layers.find((layer) => layer.active);
  if (active) openLayerModal(active.id, el("layer-props-open"));
});
el("layer-add").addEventListener("click", () => {
  const name = I18n.t("layers.defaultName", { n: layers.length + 1 });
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
    .catch((error) => {
      layerOpacity.value = String(Math.round(active.opacity * 100));
      announce(I18n.t("msg.opacityFailed", { error: error.message || error }));
    });
});
layerBlend.addEventListener("change", (event) => {
  const active = layers.find((layer) => layer.active);
  if (!active) return;
  layerCommand("set_layer_blend", { id: active.id, blend: event.target.value })
    .catch((error) => {
      layerBlend.value = active.blend;
      announce(I18n.t("msg.blendFailed", { error: error.message || error }));
    });
});

const FALLBACK_BRUSH_PRESETS = [
  { id: "fine-pen", name: "Fine Pen", description: "Crisp hairline for contours and line art", radius: 1.5, hardness: 1.0, opacity: 1.0, blend: "normal" },
  { id: "ink-brush", name: "Ink Brush", description: "Balanced opaque round brush", radius: 4.0, hardness: 0.9, opacity: 1.0, blend: "normal" },
  { id: "soft-shader", name: "Soft Shader", description: "Feathered edge for smooth shading", radius: 14.0, hardness: 0.25, opacity: 0.45, blend: "normal" },
  { id: "hard-round", name: "Hard Round", description: "Full-width blocking brush for flat shapes", radius: 18.0, hardness: 1.0, opacity: 1.0, blend: "normal" },
  { id: "multiply-wash", name: "Multiply Wash", description: "Translucent darkening glaze", radius: 16.0, hardness: 0.35, opacity: 0.35, blend: "multiply" },
  { id: "screen-glow", name: "Screen Highlight", description: "Lightening pass for highlights", radius: 12.0, hardness: 0.2, opacity: 0.4, blend: "screen" },
  { id: "soft-eraser", name: "Soft Eraser", description: "Feathered erasing for gentle cleanup", radius: 12.0, hardness: 0.3, opacity: 0.65, blend: "erase" },
];

let brushPresets = FALLBACK_BRUSH_PRESETS.slice();
let selectedPresetId = null;

function renderBrushPreview() {
  const preview = el("brush-preview");
  if (!preview) return;
  const pctx = preview.getContext("2d");
  const w = preview.width;
  const h = preview.height;
  pctx.fillStyle = paper;
  pctx.fillRect(0, 0, w, h);
  const size = Number(el("brush-size-input").value);
  const hardness = Number(el("brush-hardness-input").value) / 100;
  const opacity = Number(el("brush-opacity-input").value) / 100;
  const blend = el("brush-blend-input").value;
  const radius = Math.min(38, Math.max(2, size / 2));
  const [r, g, b] = blend === "erase" ? [246, 242, 233] : hexRgba(state.color);
  const grad = pctx.createRadialGradient(w / 2, h / 2, radius * hardness, w / 2, h / 2, radius);
  grad.addColorStop(0, `rgba(${r},${g},${b},${opacity})`);
  grad.addColorStop(1, `rgba(${r},${g},${b},${hardness >= 0.99 ? opacity : 0})`);
  pctx.fillStyle = grad;
  pctx.beginPath();
  pctx.arc(w / 2, h / 2, radius, 0, Math.PI * 2);
  pctx.fill();
  if (blend === "erase") {
    pctx.strokeStyle = "#8a8579";
    pctx.lineWidth = 1;
    pctx.setLineDash([3, 3]);
    pctx.stroke();
    pctx.setLineDash([]);
  }
}

function selectBrushPreset(preset) {
  selectedPresetId = preset.id;
  const diameter = Math.min(64, Math.max(1, Math.round(preset.radius * 2)));
  const hardness = Math.min(100, Math.max(0, Math.round(preset.hardness * 100 / 5) * 5));
  const opacity = Math.min(100, Math.max(5, Math.round(preset.opacity * 100 / 5) * 5));
  el("brush-size-input").value = String(diameter);
  el("brush-size-value").textContent = diameter + " px";
  el("brush-hardness-input").value = String(hardness);
  el("brush-hardness-value").textContent = hardness + "%";
  el("brush-opacity-input").value = String(opacity);
  el("brush-opacity-value").textContent = opacity + "%";
  el("brush-blend-input").value = preset.blend;
  el("brush-presets-list").querySelectorAll(".preset-option").forEach((node) => {
    node.setAttribute("aria-selected", String(node.dataset.presetId === preset.id));
  });
  renderBrushPreview();
}

function renderBrushPresets() {
  const list = el("brush-presets-list");
  list.replaceChildren();
  for (const preset of brushPresets) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "preset-option";
    button.setAttribute("role", "option");
    button.setAttribute("aria-selected", String(preset.id === selectedPresetId));
    button.dataset.presetId = preset.id;

    const title = document.createElement("span");
    title.className = "preset-name";
    title.textContent = preset.name;
    const desc = document.createElement("span");
    desc.className = "preset-desc";
    desc.textContent = preset.description;
    const meta = document.createElement("span");
    meta.className = "preset-meta";
    meta.textContent = Math.round(preset.radius * 2) + " px · " + Math.round(preset.hardness * 100) + "% hard · " + preset.blend;
    button.append(title, desc, meta);
    button.addEventListener("click", () => selectBrushPreset(preset));
    button.addEventListener("keydown", (event) => {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        const items = Array.from(list.querySelectorAll(".preset-option"));
        const pos = items.indexOf(button);
        const next = event.key === "ArrowDown" ? pos + 1 : pos - 1;
        if (next >= 0 && next < items.length) {
          items[next].focus();
          selectBrushPreset(brushPresets[next]);
        }
      }
    });
    list.append(button);
  }
}

function openBrushModal(opener) {
  el("brush-modal-error").hidden = true;
  el("brush-size-input").value = String(state.size);
  el("brush-size-value").textContent = state.size + " px";
  const hardness = Math.round((1 - state.softness) * 100 / 5) * 5;
  el("brush-hardness-input").value = String(hardness);
  el("brush-hardness-value").textContent = hardness + "%";
  el("brush-opacity-input").value = String(state.opacity);
  el("brush-opacity-value").textContent = state.opacity + "%";
  el("brush-blend-input").value = state.tool === "eraser" ? "erase" : state.brushBlend;
  const load = invoke
    ? call("list_brush_presets", {}).then((items) => {
        if (Array.isArray(items) && items.length) brushPresets = items;
      }).catch(() => {})
    : Promise.resolve();
  load.then(() => {
    renderBrushPresets();
    renderBrushPreview();
    openModal("brush-modal", opener, el("brush-size-input"));
  });
}

function applyBrushModal() {
  const size = Number(el("brush-size-input").value);
  const hardness = Number(el("brush-hardness-input").value) / 100;
  const opacity = Number(el("brush-opacity-input").value);
  const blend = el("brush-blend-input").value;
  const errEl = el("brush-modal-error");
  errEl.hidden = true;

  const commitLocal = () => {
    state.brushBlend = blend;
    setBrushSize(size, true);
    setBrushSoftness(1 - hardness);
    setBrushOpacity(opacity, true);
    if (blend === "erase") setTool("eraser", true);
    else if (state.tool === "eraser") setTool("brush", true);
    persistSettings();
    closeModal(true);
    announce("Brush applied: " + size + " px, " + blend);
  };

  if (!invoke || !engineReady) {
    commitLocal();
    return;
  }
  call("set_brush", {
    brush: {
      radius: size / 2,
      hardness,
      color: blend === "erase" ? hexRgba(paper) : hexRgba(state.color),
      opacity: opacity / 100,
      blend,
    },
  }).then(commitLocal).catch((error) => {
    errEl.hidden = false;
    errEl.textContent = "Could not apply brush: " + (error.message || error);
  });
}

let editingLayerId = null;

function openLayerModal(layerId, opener) {
  const layer = layers.find((item) => item.id === layerId);
  if (!layer) {
    announce("Select a layer first");
    return;
  }
  editingLayerId = layer.id;
  el("layer-name-input").value = layer.name;
  const percent = Math.round(Number(layer.opacity) * 100);
  el("layer-modal-opacity").value = String(percent);
  el("layer-modal-opacity-value").textContent = percent + "%";
  el("layer-modal-blend").value = String(layer.blend).toLowerCase();
  el("layer-modal-visible").checked = Boolean(layer.visible);
  el("layer-modal-error").hidden = true;
  openModal("layer-modal", opener, el("layer-name-input"));
}

function submitLayerModal(event) {
  event.preventDefault();
  const layer = layers.find((item) => item.id === editingLayerId);
  const errEl = el("layer-modal-error");
  if (!layer) {
    closeModal(true);
    return;
  }
  const name = el("layer-name-input").value.trim();
  if (!name) {
    errEl.hidden = false;
    errEl.textContent = "Layer name cannot be empty.";
    el("layer-name-input").focus();
    return;
  }
  if (name.length > 64) {
    errEl.hidden = false;
    errEl.textContent = "Layer name must be 64 characters or fewer.";
    el("layer-name-input").focus();
    return;
  }
  const opacity = Number(el("layer-modal-opacity").value) / 100;
  const blend = el("layer-modal-blend").value;
  const visible = Boolean(el("layer-modal-visible").checked);
  errEl.hidden = true;

  const saveBtn = el("layer-modal-save");
  saveBtn.disabled = true;
  layerCommand("update_layer_props", { id: layer.id, name, opacity, blend })
    .then(() => (visible !== Boolean(layer.visible)
      ? layerCommand("set_layer_visible", { id: layer.id, visible })
      : null))
    .then(() => {
      closeModal(true);
      announce("Updated layer " + name);
    })
    .catch((error) => {
      errEl.hidden = false;
      errEl.textContent = "Layer update failed: " + (error.message || error);
    })
    .finally(() => {
      saveBtn.disabled = false;
    });
}

function openDetachedView() {
  if (!invoke) {
    showViewNotice("Detached views require the desktop app.", true);
    announce("Detached view unavailable in browser mode");
    return;
  }
  showViewNotice("");
  call("open_detached_view", {})
    .then((info) => {
      showViewNotice("Opened " + info.label, false);
      announce("Opened detached view " + info.label);
      return call("list_detached_views", {}).then((list) => {
        if (Array.isArray(list)) updateDetachedCount(list.length);
      });
    })
    .catch((error) => {
      const msg = "Detached view unavailable: " + (error.message || error);
      showViewNotice(msg, true);
      announce(msg);
    });
}

el("open-detached-view").addEventListener("click", openDetachedView);
el("brush-picker-open").addEventListener("click", () => openBrushModal(el("brush-picker-open")));
el("brush-modal-close").addEventListener("click", () => closeModal(true));
el("brush-modal-cancel").addEventListener("click", () => closeModal(true));
el("brush-modal-apply").addEventListener("click", applyBrushModal);
el("brush-size-input").addEventListener("input", (event) => {
  el("brush-size-value").textContent = event.target.value + " px";
  renderBrushPreview();
});
el("brush-hardness-input").addEventListener("input", (event) => {
  el("brush-hardness-value").textContent = event.target.value + "%";
  renderBrushPreview();
});
el("brush-opacity-input").addEventListener("input", (event) => {
  el("brush-opacity-value").textContent = event.target.value + "%";
  renderBrushPreview();
});
el("brush-blend-input").addEventListener("change", renderBrushPreview);
el("layer-modal-close").addEventListener("click", () => closeModal(true));
el("layer-modal-cancel").addEventListener("click", () => closeModal(true));
el("layer-modal-opacity").addEventListener("input", (event) => {
  el("layer-modal-opacity-value").textContent = event.target.value + "%";
});
el("layer-modal-form").addEventListener("submit", submitLayerModal);

for (const modalId of ["brush-modal", "layer-modal"]) {
  el(modalId).addEventListener("mousedown", (event) => {
    if (event.target === el(modalId)) closeModal(true);
  });
}

function initAccessibilityObservers() {
  const motionQuery = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)");
  const contrastQuery = window.matchMedia && window.matchMedia("(prefers-contrast: more)");
  const applyPrefs = () => {
    const reducedMotion = Boolean(motionQuery && motionQuery.matches);
    const highContrast = Boolean(contrastQuery && contrastQuery.matches);
    document.documentElement.dataset.reducedMotion = String(reducedMotion);
    document.documentElement.dataset.highContrast = String(highContrast);
    syncA11y({ reducedMotion, highContrast });
  };
  applyPrefs();
  if (motionQuery && motionQuery.addEventListener) motionQuery.addEventListener("change", applyPrefs);
  if (contrastQuery && contrastQuery.addEventListener) contrastQuery.addEventListener("change", applyPrefs);

  document.addEventListener("focusin", (event) => {
    const target = event.target;
    if (!(target instanceof Element)) return;
    let region = "workspace";
    if (target.closest("#brush-modal")) region = "modal:brush-modal";
    else if (target.closest("#layer-modal")) region = "modal:layer-modal";
    else if (target.closest(".layers-panel")) region = "layers";
    else if (target.closest(".toolbar")) region = "toolbar";
    else if (target.closest(".topbar")) region = "topbar";
    else if (target === canvas) region = "canvas";
    if (region !== state.focusTarget) syncA11y({ focusTarget: region });
  });

  if (listenEvent) {
    listenEvent("mocraft-a11y-changed", (event) => {
      const payload = event && event.payload;
      if (payload && typeof payload.detachedViews === "number") {
        updateDetachedCount(payload.detachedViews);
      }
    }).catch(() => {});
  }
}

document.addEventListener("keydown", (event) => {
  if (handleModalKeydown(event)) return;
  if (prefsDialog.open || langDialog.open) return;
  if (event.target.closest("input, select, textarea, [contenteditable='true']")) return;
  const action = findShortcutForEvent(event);
  if (action) {
    event.preventDefault();
    const handler = SHORTCUT_HANDLERS[action.id];
    if (handler) handler();
    return;
  }
  const mod = event.ctrlKey || event.metaKey || event.altKey;
  if (!mod && (event.key === "k" || event.key === "K")) {
    event.preventDefault();
    openBrushModal(el("brush-picker-open"));
  } else if (!mod && (event.key === "l" || event.key === "L")) {
    event.preventDefault();
    const active = layers.find((layer) => layer.active);
    if (active) openLayerModal(active.id, el("layer-props-open"));
  } else if (!mod && (event.key === "v" || event.key === "V")) {
    event.preventDefault();
    openDetachedView();
  } else if (!mod && event.key === "Escape" && state.selection) {
    event.preventDefault();
    if (invoke) call("deselect", {}).catch(() => {});
    setSelection(null);
    announce("Selection cleared");
  }
});

setupSurface();
refreshInputCapabilities();
initAccessibilityObservers();
if (invoke) loadingSettings = true;
I18n.setLanguage(state.preferences.language);
setColor(state.color, true);
updateShortcutUi();

function onDocumentReady(doc, title) {
  engineReady = true;
  syncOutputControls();
  autosavePending = true;
  if (Number.isFinite(doc.width) && Number.isFinite(doc.height)) {
    el("doc-size").textContent = doc.width + " × " + doc.height;
  }
  applyGraphics(doc);
  announce(I18n.t("msg.engineReady", { title }));
  refreshLayers();
}

function applyRecovered(recovery) {
  const result = recovery.result;
  const frame = result.frame || result;
  paintFrame(frame);
  el("doc-size").textContent = frame.width + " × " + frame.height;
  if (result.title) el("doc-title").value = result.title;
  engineReady = true;
  syncOutputControls();
  state.dirty = true;
  autosavePending = true;
  hint.classList.add("is-hidden");
  syncHistoryButtons();
  showRecovery(recovery.notice || I18n.t("doc.recovered"), true);
  announce(I18n.t("msg.recovered", { title: result.title || I18n.t("doc.untitled") }));
  refreshLayers();
}

function applyGraphicsPreference() {
  if (!invoke || state.graphics !== "software") return Promise.resolve();
  return call("set_graphics_mode", { mode: "software" })
    .then((frame) => paintFrame(frame))
    .catch(() => {});
}

function startEngine() {
  const fallbackTitle = el("doc-title").value.trim() || I18n.t("doc.untitled");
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
    .catch((error) => announce(I18n.t("msg.engineUnavailable", { error: error.message || error })))
    .then(() => applyGraphicsPreference());
}

if (invoke) {
  call("get_settings", {})
    .then((settings) => {
      applySettings(settings);
      if (!state.preferences.languageChosen) showLanguageDialog();
    })
    .catch(() => {
      refreshLocalizedUi();
      showLanguageDialog();
    })
    .then(() => {
      loadingSettings = false;
      return startEngine();
    });
  setInterval(() => {
    if (!engineReady || enginePending > 0 || state.drawing || !autosavePending) return;
    autosavePending = false;
    call("autosave_now", {})
      .then((warning) => {
        if (warning) showRecovery(I18n.t("msg.snapshotWarning", { warning }), false);
      })
      .catch((error) => {
        autosavePending = true;
        showRecovery(I18n.t("msg.autosaveFailed", { error: error.message || error }), false);
      });
  }, 15000);
} else {
  disableLayers("msg.layersRequireApp");
  el("graphics-mode").disabled = true;
  el("graphics-readout").textContent = I18n.t("graphics.local");
  refreshLocalizedUi();
  showLanguageDialog();
  announce(I18n.t("msg.localMode"));
}
