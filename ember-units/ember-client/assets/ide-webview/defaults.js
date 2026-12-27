// Merges the window's settings defaults into the workbench web configuration
// (`<meta id="vscode-workbench-web-configuration" data-settings="...">`) as the parser inserts it,
// before the workbench reads it. `opener.rs` calls this function with `WORKBENCH_DEFAULTS_JSON`, and
// `.github/scripts/ose/autosave/restore.mjs` does the same.
(function (DEFAULTS) {
  if (typeof document === 'undefined') return;
  var ID = 'vscode-workbench-web-configuration';
  function patch(meta) {
    if (!meta || meta.__emberDefaults) return;
    meta.__emberDefaults = true;
    try {
      var raw = meta.getAttribute('data-settings');
      if (!raw) return;
      var cfg = JSON.parse(raw);
      if (!cfg || typeof cfg !== 'object' || Array.isArray(cfg)) return;
      var cur = cfg.configurationDefaults;
      if (cur === undefined || cur === null) cur = {};
      if (typeof cur !== 'object' || Array.isArray(cur)) return;
      var changed = false;
      for (var k in DEFAULTS) {
        if (!Object.prototype.hasOwnProperty.call(cur, k)) { cur[k] = DEFAULTS[k]; changed = true; }
      }
      if (!changed) return;
      cfg.configurationDefaults = cur;
      meta.setAttribute('data-settings', JSON.stringify(cfg));
    } catch (e) {}
  }
  function find() {
    var meta = document.getElementById(ID);
    if (meta) { patch(meta); return true; }
    return false;
  }
  if (find()) return;
  var observer = new MutationObserver(function () { if (find()) observer.disconnect(); });
  observer.observe(document, { childList: true, subtree: true });
  document.addEventListener('DOMContentLoaded', function () { find(); observer.disconnect(); });
})
