// The window's buttons lie over the page (macOS, integrated chrome). VS Code learns this from the
// Window Controls Overlay interface of the web, which WebKit does not have, and then lays its title
// bar out first and the banner under it instead of under the buttons (FR-L7, #1568).
// https://developer.mozilla.org/en-US/docs/Web/API/WindowControlsOverlay
(function () {
  'use strict';
  if (typeof navigator === 'undefined' || 'windowControlsOverlay' in navigator) return;
  var BUTTONS_WIDTH = 70;     // what VS Code's own macOS app leaves for them
  var TITLE_BAR_HEIGHT = 35;  // VS Code's title bar
  var overlay = new EventTarget();
  overlay.visible = true;
  overlay.getTitlebarAreaRect = function () {
    return new DOMRect(BUTTONS_WIDTH, 0, Math.max(0, window.innerWidth - BUTTONS_WIDTH), TITLE_BAR_HEIGHT);
  };
  Object.defineProperty(navigator, 'windowControlsOverlay', { value: overlay, configurable: true });
})();
