"use strict";

// Pure key-combination helpers for the table-driven shortcut registry.
// Combos are strings like "Mod+Shift+Z" or "Delete"; "Mod" is Cmd on macOS
// and Ctrl elsewhere.
(function (root) {
  const NAMED_KEYS = {
    delete: "Delete",
    del: "Delete",
    backspace: "Backspace",
    escape: "Escape",
    esc: "Escape",
    enter: "Enter",
    tab: "Tab",
    space: "Space",
    spacebar: "Space",
    comma: "Comma",
    period: "Period",
    slash: "Slash",
    minus: "Minus",
    equal: "Equal",
    semicolon: "Semicolon",
    quote: "Quote",
    bracketleft: "BracketLeft",
    bracketright: "BracketRight",
    backslash: "Backslash",
    backquote: "Backquote",
    plus: "Plus",
    insert: "Insert",
    home: "Home",
    end: "End",
    pageup: "PageUp",
    pagedown: "PageDown",
    arrowup: "ArrowUp",
    arrowdown: "ArrowDown",
    arrowleft: "ArrowLeft",
    arrowright: "ArrowRight"
  };
  for (let i = 1; i <= 12; i += 1) NAMED_KEYS["f" + i] = "F" + i;

  const KEY_ALIASES = {
    ",": "Comma",
    ".": "Period",
    "/": "Slash",
    "-": "Minus",
    "=": "Equal",
    ";": "Semicolon",
    "'": "Quote",
    "[": "BracketLeft",
    "]": "BracketRight",
    "\\": "Backslash",
    "`": "Backquote",
    " ": "Space",
    "+": "Plus"
  };

  const KEY_DISPLAY = {
    Comma: ",",
    Period: ".",
    Slash: "/",
    Minus: "-",
    Equal: "=",
    Semicolon: ";",
    Quote: "'",
    BracketLeft: "[",
    BracketRight: "]",
    Backslash: "\\",
    Backquote: "`",
    Space: "Space",
    Plus: "+"
  };

  const MODIFIER_EVENT_KEYS = new Set(["Shift", "Control", "Alt", "Meta", "OS", "AltGraph"]);

  // shortcut: shifted symbol keys are rejected; bind the unshifted key with Shift instead.
  // Upgrade by mapping event.code to a physical key when layouts need it.

  function normalizeKey(key) {
    if (typeof key !== "string" || key.length === 0) return null;
    if (KEY_ALIASES[key]) return KEY_ALIASES[key];
    if (key.length === 1) {
      const upper = key.toUpperCase();
      return /^[A-Z0-9]$/.test(upper) ? upper : null;
    }
    const named = NAMED_KEYS[key.toLowerCase()];
    return named || null;
  }

  function parseCombo(combo) {
    if (typeof combo !== "string") return null;
    const raw = combo.trim();
    if (!raw) return null;
    const parts = raw.split("+").map((part) => part.trim());
    if (parts.some((part) => !part)) return null;
    const parsed = { mod: false, ctrl: false, meta: false, alt: false, shift: false, key: null };
    for (const part of parts) {
      const token = part.toLowerCase();
      if (token === "mod") {
        if (parsed.mod) return null;
        parsed.mod = true;
      } else if (token === "ctrl" || token === "control") {
        if (parsed.ctrl) return null;
        parsed.ctrl = true;
      } else if (token === "meta" || token === "cmd" || token === "command") {
        if (parsed.meta) return null;
        parsed.meta = true;
      } else if (token === "alt" || token === "option") {
        if (parsed.alt) return null;
        parsed.alt = true;
      } else if (token === "shift") {
        if (parsed.shift) return null;
        parsed.shift = true;
      } else {
        if (parsed.key !== null) return null;
        const key = normalizeKey(part);
        if (!key) return null;
        parsed.key = key;
      }
    }
    if (!parsed.key) return null;
    // "Mod" already resolves to Ctrl or Cmd, so pairing it with either is ambiguous.
    if (parsed.mod && (parsed.ctrl || parsed.meta)) return null;
    return parsed;
  }

  function resolve(parsed, isMac) {
    return {
      ctrl: parsed.ctrl || (parsed.mod && !isMac),
      meta: parsed.meta || (parsed.mod && isMac),
      alt: parsed.alt,
      shift: parsed.shift,
      key: parsed.key
    };
  }

  function canonicalCombo(combo, isMac) {
    const parsed = parseCombo(combo);
    if (!parsed) return null;
    const resolved = resolve(parsed, Boolean(isMac));
    return [
      resolved.ctrl ? "Ctrl" : "",
      resolved.meta ? "Meta" : "",
      resolved.alt ? "Alt" : "",
      resolved.shift ? "Shift" : "",
      resolved.key
    ].join("+");
  }

  function matchCombo(combo, event, isMac) {
    const parsed = parseCombo(combo);
    if (!parsed) return false;
    if (MODIFIER_EVENT_KEYS.has(event.key)) return false;
    const resolved = resolve(parsed, Boolean(isMac));
    if (Boolean(event.ctrlKey) !== resolved.ctrl) return false;
    if (Boolean(event.metaKey) !== resolved.meta) return false;
    if (Boolean(event.altKey) !== resolved.alt) return false;
    if (Boolean(event.shiftKey) !== resolved.shift) return false;
    return normalizeKey(event.key) === resolved.key;
  }

  function comboFromEvent(event, isMac) {
    if (MODIFIER_EVENT_KEYS.has(event.key)) return null;
    const key = normalizeKey(event.key);
    if (!key) return null;
    const parts = [];
    if (isMac ? event.metaKey : event.ctrlKey) parts.push("Mod");
    if (isMac && event.ctrlKey) parts.push("Ctrl");
    if (!isMac && event.metaKey) parts.push("Meta");
    if (event.altKey) parts.push("Alt");
    if (event.shiftKey) parts.push("Shift");
    parts.push(key);
    return parts.join("+");
  }

  function formatCombo(combo, isMac) {
    const parsed = parseCombo(combo);
    if (!parsed) return String(combo);
    const parts = [];
    if (parsed.mod) parts.push(isMac ? "Cmd" : "Ctrl");
    if (parsed.ctrl) parts.push("Ctrl");
    if (parsed.meta) parts.push(isMac ? "Cmd" : "Meta");
    if (parsed.alt) parts.push(isMac ? "Option" : "Alt");
    if (parsed.shift) parts.push("Shift");
    parts.push(KEY_DISPLAY[parsed.key] || parsed.key);
    return parts.join("+");
  }

  const api = {
    normalizeKey,
    parseCombo,
    canonicalCombo,
    matchCombo,
    comboFromEvent,
    formatCombo
  };

  root.MocraftShortcuts = api;
  if (typeof module !== "undefined" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
