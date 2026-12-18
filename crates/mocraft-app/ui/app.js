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
  drawing: false,
  pointerId: null,
  last: null,
  pathLength: 0,
  dirty: false,
};

const paper = "#f6f2e9";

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

function syncHistoryButtons() {
  el("undo").disabled = undoStack.length === 0;
  el("redo").disabled = redoStack.length === 0;
}

function announce(message) {
  status.textContent = message;
  el("doc-state").textContent = message;
}

function setupSurface() {
  ctx.fillStyle = paper;
  ctx.fillRect(0, 0, W, H);
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  syncHistoryButtons();
}

function setTool(tool) {
  state.tool = tool;
  const brush = tool === "brush";
  el("brush-tool").classList.toggle("is-active", brush);
  el("eraser-tool").classList.toggle("is-active", !brush);
  el("brush-tool").setAttribute("aria-pressed", String(brush));
  el("eraser-tool").setAttribute("aria-pressed", String(!brush));
  el("tool-readout").textContent = brush ? "Brush" : "Eraser";
  announce(brush ? "Brush selected" : "Eraser selected");
}

function setColor(color) {
  state.color = color;
  el("color-input").value = color;
  el("color-value").textContent = color.toUpperCase();
  el("ink-readout").textContent = color.toUpperCase();
  document.querySelectorAll(".swatch").forEach((swatch) => {
    swatch.setAttribute("aria-pressed", String(swatch.style.getPropertyValue("--swatch").trim() === color));
  });
  announce("Color " + color.toUpperCase());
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
  strokeStyle();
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
  state.pathLength += Math.hypot(next.x - state.last.x, next.y - state.last.y);
  state.last = next;
}

function end(event) {
  if (!state.drawing || (event && event.pointerId !== undefined && event.pointerId !== state.pointerId)) return;
  const wasTap =
    state.pathLength === undefined || state.pathLength === 0;
  if (wasTap) {
    // Zero-length tap: one dab, still a single composite at stroke opacity.
    ctx.beginPath();
    ctx.arc(state.last.x, state.last.y, ctx.lineWidth / 2, 0, Math.PI * 2);
    ctx.fillStyle = ctx.strokeStyle;
    ctx.fill();
  } else {
    ctx.stroke();
  }
  const id = state.pointerId;
  state.drawing = false;
  state.pointerId = null;
  state.last = null;
  state.pathLength = 0;
  ctx.globalAlpha = 1;
  if (id !== null && canvas.hasPointerCapture(id)) canvas.releasePointerCapture(id);
}

canvas.addEventListener("pointerdown", (event) => {
  if (event.button !== 0 && event.pointerType === "mouse") return;
  event.preventDefault();
  snapshot();
  begin(event);
});
canvas.addEventListener("pointermove", move);
canvas.addEventListener("pointerup", end);
canvas.addEventListener("pointercancel", end);
canvas.addEventListener("lostpointercapture", (event) => {
  if (state.drawing) end(event);
});
window.addEventListener("blur", () => {
  if (state.drawing) end({ pointerId: state.pointerId });
});
canvas.addEventListener("contextmenu", (event) => event.preventDefault());

el("brush-tool").addEventListener("click", () => setTool("brush"));
el("eraser-tool").addEventListener("click", () => setTool("eraser"));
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
});
el("opacity-input").addEventListener("input", (event) => {
  state.opacity = Number(event.target.value);
  const text = state.opacity + "%";
  el("opacity-value").textContent = text;
  el("opacity-readout").textContent = text;
  announce("Opacity " + text);
});

function undo() {
  if (state.drawing || !undoStack.length) return;
  redoStack.push(ctx.getImageData(0, 0, W, H));
  restore(undoStack.pop());
}

function redo() {
  if (state.drawing || !redoStack.length) return;
  undoStack.push(ctx.getImageData(0, 0, W, H));
  restore(redoStack.pop());
}

function clear() {
  if (state.drawing || !state.dirty) return;
  snapshot();
  ctx.globalAlpha = 1;
  ctx.fillStyle = paper;
  ctx.fillRect(0, 0, W, H);
  hint.classList.remove("is-hidden");
  state.dirty = false;
  announce("Canvas cleared");
}

function save() {
  const title = el("doc-title").value.trim() || "untitled";
  const name = title.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || "painting";
  const link = document.createElement("a");
  link.download = name + ".png";
  link.href = canvas.toDataURL("image/png");
  link.click();
  announce("Saved " + link.download);
}

el("undo").addEventListener("click", undo);
el("redo").addEventListener("click", redo);
el("clear").addEventListener("click", clear);
el("save").addEventListener("click", save);

document.addEventListener("keydown", (event) => {
  if (event.target instanceof HTMLInputElement && event.target.type === "text") return;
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
  }
});

setupSurface();
setColor(state.color);
