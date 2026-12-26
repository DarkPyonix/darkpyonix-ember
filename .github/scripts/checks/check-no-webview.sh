#!/usr/bin/env bash
# SPEC NFR-L2 (E1): the launcher and conversation UI never allocate a webview.
# Per INTENT D44 Option A and SPEC FR-E8: only the editor window's webview host module
# may interface with platform webviews for extension content.
#
# The client is one crate, ember-units/ember-client/ (INTENT D58). The standalone IDE window
# host is its feature `ide-webview` (src/ide_webview/ and the ember-ide-webview binary), off by
# default, and the launcher binary ember-app is built with the default features.
#
# 1. Sources: no webview API is named in the crate's sources, except in the IDE window host
#    (src/ide_webview/, src/bin/ember-ide-webview.rs), the message protocol it speaks
#    (src/bridge/, which links no webview) and the editor's webview host model
#    (src/editor/webview/, src/app/ui/editor_webview*).
#    The toolkit's own web view is named only by the web screen window
#    (src/web_window/view.rs, feature `web-window`, SPEC FR-L41.4).
# 2. Manifest: a webview crate is declared only as an optional dependency, the toolkit's
#    `webview` feature is turned on only by `web-window`, and neither `ide-webview` nor
#    `web-window` is a default feature.
# 3. Dependency graph: if cargo is available, no webview crate is reachable from the crate
#    with its default features on any target (`cargo tree --target all`, without
#    `--features ide-webview`; resolves the graph without compiling).
#
# ember-units/ember-client/tests/no_webview.rs runs the same checks under `cargo test`.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
cd "$root"

crate=ember-units/ember-client
if [ ! -f "$crate/Cargo.toml" ]; then
  echo "no client crate on this ref; skipping"
  exit 0
fi

fail=0

# 1. webview APIs in sources (tests are not scanned: they name what they forbid).
api_re='WKWebView|WebView2|ICoreWebView2|android[./]webkit[./]WebView|webkit2gtk|WebKitGTK|wry::|tauri::|dioxus_desktop'
hits="$(
  find "$crate/src" \( \
      -path "$crate/src/ide_webview" -o -path "$crate/src/bin/ember-ide-webview.rs" \
      -o -path "$crate/src/bridge" -o -path "$crate/src/editor/webview" \
      -o -path "$crate/src/app/ui/editor_webview.rs" -o -path "$crate/src/app/ui/editor_webview" \
    \) -prune -o -type f -name '*.rs' -print0 \
  | xargs -0 grep -n -E "$api_re" /dev/null 2>/dev/null || true
)"
if [ -n "$hits" ]; then
  echo "NFR-L2 violation: webview API referenced from launcher-process code:" >&2
  echo "$hits" >&2
  fail=1
fi

# 1a. the toolkit's web view.
toolkit_hits="$(
  find "$crate/src" -path "$crate/src/web_window/view.rs" -prune -o -type f -name '*.rs' -print0 \
  | xargs -0 grep -n -E 'compose_rust::(web_view|ui::WebView)|WebView!' /dev/null 2>/dev/null || true
)"
if [ -n "$toolkit_hits" ]; then
  echo "NFR-L2 violation: the toolkit's web view named outside src/web_window/view.rs:" >&2
  echo "$toolkit_hits" >&2
  fail=1
fi

# 1b. webview APIs in the Android sources (Kotlin and Java). The launcher Activity never names a
# webview; only the IDE screen's own Activity, under android/ide/, may.
kt_re='android[./]webkit|WebView'
if [ -d "$crate/android" ]; then
  kt_hits="$(
    find "$crate/android" -path "$crate/android/ide" -prune -o -type f \( -name '*.kt' -o -name '*.java' \) -print0 \
    | xargs -0 grep -n -E "$kt_re" /dev/null 2>/dev/null || true
  )"
  if [ -n "$kt_hits" ]; then
    echo "webview named in the Android launcher sources (only android/ide/ may):" >&2
    echo "$kt_hits" >&2
    fail=1
  fi
fi

# 2 and 3. webview crates.
crate_re='^(wry|tauri|tauri-.*|webview2|webview2-.*|webkit2gtk|webkit2gtk-.*|javascriptcore-rs|objc2-web-kit|web-view|webview-sys|dioxus-desktop|dioxus-mobile|cef)$'
dep_lines="$(sed -n '/^\[.*dependencies\]/,/^\[/p' "$crate/Cargo.toml" | grep -E '^[A-Za-z0-9_-]+[[:space:]]*=' || true)"
while IFS= read -r line; do
  [ -n "$line" ] || continue
  name="$(printf '%s\n' "$line" | sed -n 's/^\([A-Za-z0-9_-]*\)[[:space:]]*=.*/\1/p')"
  if printf '%s\n' "$name" | grep -q -E "$crate_re" && ! printf '%s\n' "$line" | grep -q 'optional = true'; then
    echo "NFR-L2 violation: $crate/Cargo.toml declares the webview crate $name without 'optional = true' (it belongs to the ide-webview feature)" >&2
    fail=1
  fi
done <<< "$dep_lines"
if grep -E '^default[[:space:]]*=' "$crate/Cargo.toml" | grep -q -E 'ide-webview|web-window'; then
  echo "NFR-L2 violation: $crate/Cargo.toml has ide-webview or web-window among its default features" >&2
  fail=1
fi
toolkit_feature="$(grep -v '^[[:space:]]*#' "$crate/Cargo.toml" | grep -E 'compose(-rust)?/webview|^(dioxus-compose|compose-rust)[[:space:]]*=.*"webview"' | grep -v -E '^web-window[[:space:]]*=' || true)"
if [ -n "$toolkit_feature" ]; then
  echo "NFR-L2 violation: $crate/Cargo.toml turns on the toolkit's webview outside the web-window feature:" >&2
  echo "$toolkit_feature" >&2
  fail=1
fi

if command -v cargo >/dev/null 2>&1; then
  # Default features only: no --features, so the optional webview crates are outside the graph.
  tree="$(cargo tree --manifest-path "$crate/Cargo.toml" --target all --edges normal,build --prefix none --format '{p}' 2>&1)" || {
    echo "cargo tree failed:" >&2
    echo "$tree" >&2
    exit 1
  }
  found="$(echo "$tree" | awk '{print $1}' | sort -u | grep -E "$crate_re" || true)"
  if [ -n "$found" ]; then
    echo "NFR-L2 violation: webview crates reachable from ember-client's default features (the ember-app binary):" >&2
    echo "$found" >&2
    fail=1
  fi
else
  echo "cargo not available: dependency graph not checked (sources and the manifest were)"
fi

# 4. The native translator (FR-L41.1 (6)): its crate and the app it generates link no webview,
#    so neither its manifest nor its sources (which hold the generated project's manifest and
#    main.rs) name a webview crate or API, optional or not.
native=ember-units/ember-web-native
if [ -f "$native/Cargo.toml" ]; then
  native_deps="$(sed -n '/^\[.*dependencies\]/,/^\[/p' "$native/Cargo.toml" | grep -E '^[A-Za-z0-9_-]+[[:space:]]*=' | sed 's/[[:space:]]*=.*//' || true)"
  found="$(printf '%s\n' "$native_deps" | grep -E "$crate_re" || true)"
  if [ -n "$found" ]; then
    echo "FR-L41.1 violation: $native/Cargo.toml declares a webview crate:" >&2
    echo "$found" >&2
    fail=1
  fi
  hits="$(grep -rn -E "$api_re" "$native/src" 2>/dev/null || true)"
  if [ -n "$hits" ]; then
    echo "FR-L41.1 violation: webview API referenced from the native translator or the app it generates:" >&2
    echo "$hits" >&2
    fail=1
  fi
fi

if [ "$fail" -ne 0 ]; then
  exit 1
fi
echo "no-webview OK: no webview crate or API in the launcher (NFR-L2)"
