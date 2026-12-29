"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const I18n = require("../ui/i18n.js");
const Shortcuts = require("../ui/shortcuts.js");

const UI_DIR = path.join(__dirname, "..", "ui");

function placeholders(text) {
  return [...text.matchAll(/\{(\w+)\}/g)].map((match) => match[1]).sort();
}

test("catalogs share keys and placeholders", () => {
  const en = I18n.CATALOG.en;
  const es = I18n.CATALOG.es;
  assert.deepEqual(Object.keys(es).sort(), Object.keys(en).sort());
  for (const key of Object.keys(en)) {
    assert.ok(en[key].length > 0, key);
    assert.ok(es[key].length > 0, key);
    assert.deepEqual(placeholders(es[key]), placeholders(en[key]), key);
  }
});

test("markup and app reference catalog keys", () => {
  const en = I18n.CATALOG.en;
  const html = fs.readFileSync(path.join(UI_DIR, "index.html"), "utf8");
  for (const match of html.matchAll(/data-i18n(?:-title|-aria-label)?="([^"]+)"/g)) {
    assert.ok(Object.prototype.hasOwnProperty.call(en, match[1]), "html key " + match[1]);
  }
  const js = fs.readFileSync(path.join(UI_DIR, "app.js"), "utf8");
  for (const match of js.matchAll(/\b(?:I18n\.)?t\("([a-z0-9._]+)"\s*[,)]/g)) {
    assert.ok(Object.prototype.hasOwnProperty.call(en, match[1]), "js key " + match[1]);
  }
  for (const match of js.matchAll(/labelKey:\s*"([^"]+)"/g)) {
    assert.ok(Object.prototype.hasOwnProperty.call(en, match[1]), "label key " + match[1]);
  }
});

test("translates with variable substitution and fallbacks", () => {
  assert.equal(I18n.translate("en", "unit.px", { value: 8 }), "8 px");
  assert.equal(I18n.translate("es", "unit.px", { value: 8 }), "8 px");
  assert.equal(I18n.translate("es", "msg.missing.key"), "msg.missing.key");
  assert.equal(I18n.setLanguage("xx"), "en");
  assert.equal(I18n.setLanguage("es"), "es");
  assert.equal(I18n.t("tool.brush"), "Pincel");
  assert.equal(I18n.setLanguage("en"), "en");
});

test("parses and matches platform-aware modifiers", () => {
  assert.deepEqual(Shortcuts.parseCombo("Mod+Shift+Z"), {
    mod: true,
    ctrl: false,
    meta: false,
    alt: false,
    shift: true,
    key: "Z",
  });
  assert.equal(Shortcuts.parseCombo("Mod+Ctrl+Z"), null);
  assert.equal(Shortcuts.parseCombo("Z+Y"), null);
  assert.equal(Shortcuts.parseCombo("Hyper"), null);
  assert.equal(Shortcuts.parseCombo(""), null);

  const plain = { ctrlKey: false, metaKey: false, altKey: false, shiftKey: false };
  assert.equal(Shortcuts.matchCombo("Mod+Z", { ...plain, key: "z", ctrlKey: true }, false), true);
  assert.equal(Shortcuts.matchCombo("Mod+Z", { ...plain, key: "z", ctrlKey: true }, true), false);
  assert.equal(Shortcuts.matchCombo("Mod+Z", { ...plain, key: "z", metaKey: true }, true), true);
  assert.equal(Shortcuts.matchCombo("Mod+Z", { ...plain, key: "z", metaKey: true }, false), false);
  assert.equal(Shortcuts.matchCombo("Delete", { ...plain, key: "Delete" }, false), true);
  assert.equal(Shortcuts.matchCombo("Mod+Comma", { ...plain, key: ",", ctrlKey: true }, false), true);
  assert.equal(Shortcuts.matchCombo("Mod+Shift+Z", { ...plain, key: "Z", ctrlKey: true }, false), false);
});

test("captures combos from events and formats labels", () => {
  const plain = { ctrlKey: false, metaKey: false, altKey: false, shiftKey: false };
  assert.equal(Shortcuts.comboFromEvent({ ...plain, key: "Shift", shiftKey: true }, false), null);
  assert.equal(
    Shortcuts.comboFromEvent({ ...plain, key: "u", ctrlKey: true, shiftKey: true }, false),
    "Mod+Shift+U"
  );
  assert.equal(Shortcuts.comboFromEvent({ ...plain, key: "u", metaKey: true }, true), "Mod+U");
  assert.equal(Shortcuts.comboFromEvent({ ...plain, key: "u", ctrlKey: true }, true), "Ctrl+U");

  assert.equal(Shortcuts.formatCombo("Mod+Shift+Z", false), "Ctrl+Shift+Z");
  assert.equal(Shortcuts.formatCombo("Mod+Shift+Z", true), "Cmd+Shift+Z");
  assert.equal(Shortcuts.formatCombo("Mod+Comma", false), "Ctrl+,");
  assert.equal(Shortcuts.formatCombo("Delete", false), "Delete");
  assert.equal(Shortcuts.formatCombo("Alt+Period", false), "Alt+.");
});

test("canonical combos detect conflicts across platforms", () => {
  assert.equal(Shortcuts.canonicalCombo("Mod+Z", false), Shortcuts.canonicalCombo("Ctrl+Z", false));
  assert.equal(Shortcuts.canonicalCombo("Mod+Z", true), Shortcuts.canonicalCombo("Meta+Z", true));
  assert.notEqual(Shortcuts.canonicalCombo("Mod+Z", true), Shortcuts.canonicalCombo("Ctrl+Z", true));
  assert.equal(Shortcuts.canonicalCombo("bad+", false), null);
});
