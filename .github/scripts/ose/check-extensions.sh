#!/usr/bin/env bash
# Cheap check for SPEC FR-W6 on OSE: build.sh stages both extensions, and staging yields
# loadable built-in extension folders. No Code-OSS clone, no build.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fail() { echo "FAIL: $*" >&2; exit 1; }

grep -q 'stage-extensions.sh' "$here/build.sh" || fail "build.sh does not call stage-extensions.sh"
awk '/stage-extensions.sh/{s=NR} /gulp core-ci/{g=NR} END{exit !(s && g && s<g)}' "$here/build.sh" \
  || fail "extensions must be staged before gulp core-ci"

tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/src/extensions" "$tmp/nb"
repo="$(cd "$here/../../.." && pwd)"
created=0
if [ ! -f "$repo/extensions/vscode-darkpyonix/dist/extension.js" ]; then
  mkdir -p "$repo/extensions/vscode-darkpyonix/dist"
  echo "" > "$repo/extensions/vscode-darkpyonix/dist/extension.js"; created=1
fi
OSE_EXT_SKIP_BUILD=1 "$here/stage-extensions.sh" "$tmp/src" >/dev/null
[ "$created" = 1 ] && rm -rf "$repo/extensions/vscode-darkpyonix/dist"
for d in darkpyonix-notebook darkpyonix-theme; do
  [ -f "$tmp/src/extensions/$d/package.json" ] || fail "$d not staged"
done
[ -f "$tmp/src/extensions/darkpyonix-notebook/dist/extension.js" ] || fail "notebook dist missing"
ls "$tmp/src/extensions/darkpyonix-theme/themes"/*.json >/dev/null || fail "theme files missing"
# The staged theme makes itself the default (FR-W6, #15), with labels the theme really has. The
# workbench defaults the `ember-ide-webview` window adds (`WORKBENCH_DEFAULTS_JSON` in
# ember-units/ember-client/src/ide_webview/opener.rs) must not disagree: a key both set has the
# same value (today the window sets no theme key, so the theme extension alone decides).
theme_pkg="$tmp/src/extensions/darkpyonix-theme/package.json"
opener="$repo/ember-units/ember-client/src/ide_webview/opener.rs"
webview_defaults="$(sed -n 's/^pub const WORKBENCH_DEFAULTS_JSON: &str = r#"\(.*\)"#;$/\1/p' "$opener")"
[ -n "$webview_defaults" ] || fail "WORKBENCH_DEFAULTS_JSON not found in $opener"
echo "$webview_defaults" | jq -e 'type == "object"' >/dev/null \
  || fail "WORKBENCH_DEFAULTS_JSON in $opener is not a JSON object"
for key in workbench.colorTheme workbench.preferredDarkColorTheme workbench.preferredLightColorTheme; do
  value="$(jq -r --arg k "$key" '.contributes.configurationDefaults[$k] // empty' "$theme_pkg")"
  [ -n "$value" ] || fail "staged theme sets no $key default"
  jq -e --arg v "$value" '[.contributes.themes[].label] | index($v) != null' "$theme_pkg" >/dev/null \
    || fail "$key default \"$value\" is not a theme label"
  echo "$webview_defaults" | jq -e --arg k "$key" --arg v "$value" '(has($k) | not) or (.[$k] == $v)' \
    >/dev/null || fail "$key default \"$value\" differs from the ember-ide-webview window's WORKBENCH_DEFAULTS_JSON"
done
[ "$(jq -r '.contributes.configurationDefaults["workbench.colorTheme"]' "$theme_pkg")" = "DarkPyonix Dark" ] \
  || fail "OSE's default colour theme is not DarkPyonix Dark"
jq -e '.contributes.configurationDefaults == null' "$repo/extensions/vscode-darkpyonix-theme/package.json" >/dev/null \
  || fail "the published theme in extensions/ must not force itself as the default"
# The ids Ember's code names agree with the manifests (FR-W6): the node does not ask the manager
# to install into `ose` what OSE has built in (OSE_BUILTIN_EXTENSIONS in
# ember-units/ember-node/src/editor_settings.rs), and the server's extension set always holds the
# theme (THEME_EXTENSION in ember-units/ember-server/src/editor_settings.rs).
node_rs="$repo/ember-units/ember-node/src/editor_settings.rs"
server_rs="$repo/ember-units/ember-server/src/editor_settings.rs"
builtin_line="$(grep '^pub const OSE_BUILTIN_EXTENSIONS' "$node_rs")" || fail "OSE_BUILTIN_EXTENSIONS not found in $node_rs"
for d in darkpyonix-notebook darkpyonix-theme; do
  id="$(jq -r '.publisher + "." + .name' "$tmp/src/extensions/$d/package.json")"
  printf '%s\n' "$builtin_line" | grep -qF "\"$id\"" \
    || fail "$id is staged into OSE but not in OSE_BUILTIN_EXTENSIONS ($node_rs)"
done
theme_id="$(jq -r '.publisher + "." + .name' "$repo/extensions/vscode-darkpyonix-theme/package.json")"
grep -qF "pub const THEME_EXTENSION: &str = \"$theme_id\";" "$server_rs" \
  || fail "THEME_EXTENSION in $server_rs is not the theme's id $theme_id"
theme_version="$(jq -r '.version' "$repo/extensions/vscode-darkpyonix-theme/package.json")"
grep -qF "pub const THEME_VERSION: &str = \"$theme_version\";" "$server_rs" \
  || fail "THEME_VERSION in $server_rs is not the theme's version $theme_version (the shipped VSIX is named by it)"
echo "check-extensions: PASS"
