// Unit tests for assets/ide-webview/window-controls.js, plain node, no npm install:
//
//   node --test ember-units/ember-client/tests/js/window-controls.test.js
//
// VS Code's workbench asks `navigator.windowControlsOverlay` whether the window's buttons lie over
// the page (`isWCOEnabled` in src/vs/base/browser/browser.ts). These read what it reads (FR-L7, #1568).
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SCRIPT = fs.readFileSync(path.join(__dirname, '..', '..', 'assets', 'ide-webview', 'window-controls.js'), 'utf8');

class DOMRect {
  constructor(x, y, width, height) { Object.assign(this, { x, y, width, height }); }
}

function page(navigator) {
  const window = { innerWidth: 1280 };
  vm.runInNewContext(SCRIPT, { window, navigator, EventTarget, DOMRect });
  return window;
}

test('the workbench reads that the buttons lie over the page', () => {
  const navigator = {};
  page(navigator);
  assert.equal(navigator.windowControlsOverlay.visible, true);
});

test('the free part of the title bar starts beside the buttons and follows the width', () => {
  const navigator = {};
  const window = page(navigator);
  const rect = () => ({ ...navigator.windowControlsOverlay.getTitlebarAreaRect() });
  assert.deepEqual(rect(), { x: 70, y: 0, width: 1210, height: 35 });
  window.innerWidth = 900;
  assert.equal(rect().width, 830);
});

test('the workbench can listen for geometry changes', () => {
  const navigator = {};
  page(navigator);
  assert.doesNotThrow(() => navigator.windowControlsOverlay.addEventListener('geometrychange', () => {}));
});

test("a web view's own overlay is kept", () => {
  const own = { visible: false };
  const navigator = { windowControlsOverlay: own };
  page(navigator);
  assert.equal(navigator.windowControlsOverlay, own);
});
