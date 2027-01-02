#!/usr/bin/env bash
# Exercise the preview pipeline with a stub preview tool, stub capture tools and no app build.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
scratch="${RUNNER_TEMP:-$root/.scratch}"
mkdir -p "$scratch"
work="$(mktemp -d "$scratch/preview-artifacts.XXXXXX")"
trap 'rm -r "$work"' EXIT
mkdir "$work/bin"

cat > "$work/bin/stub" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
case "${0##*/}" in
    ember-app)
        [[ "${PREVIEW_TEST_NO_HOOKS:-0}" == 1 ]] || echo 'review hooks on'
        echo 'first frame drawn'
        exec sleep 20
        ;;
    compose-rust-preview)
        # The tool's own file names: the preview's id with dots, the size, the scale, the scheme
        # and the design system.
        echo "$*" >> "$PREVIEW_TEST_CALLS"
        [[ "$1" == export ]]; shift
        sizes='1440x900 1024x800 768x900 390x844' schemes='light dark'
        while [[ $# -gt 0 ]]; do
            case "$1" in
                --preview) name="${2##*::}" ;;
                --size) sizes="$2" ;;
                --scheme) schemes="$2" ;;
                --system) system="$2" ;;
                --scale) scale="$2" ;;
                --out) out="$2" ;;
                *) exit 2 ;;
            esac
            shift 2
        done
        for size in $sizes; do
            for scheme in $schemes; do
                [[ "${PREVIEW_TEST_UNDRAWN:-}" == "$size" ]] && continue
                echo 'stub preview' > "$out/ember_client.app.ui.cr.previews.$name@$size@${scale}x-$scheme-$system.png"
            done
        done
        ;;
    cargo) exit 0 ;;
    osascript) echo 1 ;;
    screencapture|sips) echo 'stub image' > "${!#}" ;;
    uv)
        # The pipeline supplies output paths in the render and join TSV files.
        mode="$7"
        [[ "$mode" == render || "$mode" == join ]]
        while [[ "$1" != --jobs ]]; do shift; done
        while IFS=$'\t' read -r first second third rest; do
            if [[ "$mode" == render ]]; then
                echo 'stub mockup' > "$first"
            else
                echo 'stub pair' > "$third"
            fi
        done < "$2"
        if [[ "$mode" == join && "${PREVIEW_TEST_JOIN_FAIL:-0}" == 1 ]]; then
            echo 'stub join failure' >&2
            exit 1
        fi
        ;;
    *) exit 2 ;;
esac
EOF
chmod +x "$work/bin/stub"
for tool in ember-app compose-rust-preview cargo osascript screencapture sips uv; do
    ln -s stub "$work/bin/$tool"
done

run_preview() {
    local out="$1" fail="$2"; shift 2
    PREVIEW_TEST_CALLS="$work/calls" PATH="$work/bin:$PATH" MOCKUP_DIR="$root/docs/design/mockup" EMBER_APP_BIN="$work/bin/ember-app" \
        OUT_DIR="$out" PREVIEW_TEST_JOIN_FAIL="$fail" SETTLE_SECS=0 WINDOW_TIMEOUT=2 \
        bash "$root/.github/scripts/preview/side-by-side.sh" "$@"
}

assert_matrix() {
    local output="$1" screen="$2" size theme name
    for size in 1440x900 1024x800 768x900 390x844; do
        for theme in light dark; do
            name="$screen-$size-$theme-pair.png"
            [[ -s "$output/pairs/$name" ]]
            grep -Fq "[$name](pairs/$name)" "$output/index.md"
        done
    done
    [[ "$(find "$output/pairs" -name '*.png' | wc -l | tr -d ' ')" == 8 ]]
}

run_preview "$work/complete" 0 --only files > "$work/complete.log" 2>&1 || { cat "$work/complete.log" >&2; exit 1; }
assert_matrix "$work/complete" files
[[ "$(wc -l < "$work/calls" | tr -d ' ')" == 1 ]]
[[ -z "$(ls "$work/complete/raw")" ]]
echo 'ok: a screen is drawn from its preview by one call, and all four sizes in both themes are linked from the index'

run_preview "$work/editor" 0 --only editor > "$work/editor.log" 2>&1 || { cat "$work/editor.log" >&2; exit 1; }
assert_matrix "$work/editor" editor
[[ "$(wc -l < "$work/calls" | tr -d ' ')" == 1 ]]
[[ "$(ls "$work/editor/raw" | wc -l | tr -d ' ')" == 8 ]]
echo 'ok: the editor is captured from its window, not drawn from a preview'

run_preview "$work/one" 0 --only home-dash --size 390 --theme dark > "$work/one.log" 2>&1 || { cat "$work/one.log" >&2; exit 1; }
[[ "$(ls "$work/one/pairs")" == home-dash-390x844-dark-pair.png ]]
tail -n 1 "$work/calls" | grep -Fq -- '--size 390x844 --scheme dark'
tail -n 1 "$work/calls" | grep -Fq -- '*::previews::home_dash'
echo 'ok: one size in one theme draws one picture'

rows() { bash "$root/.github/scripts/preview/side-by-side.sh" --rows "$1" --list; }
[[ "$(rows windows | tr '\n' ' ')" == 'editor editor-terminal ' ]]
[[ "$( (rows previews; rows windows) | sort)" == "$(rows all | sort)" ]]
echo 'ok: every row is drawn from a preview or captured from a window'

status=0
PREVIEW_TEST_UNDRAWN=390x844 run_preview "$work/undrawn" 0 --only files > "$work/undrawn.log" 2>&1 || status=$?
grep -Fq 'FAIL files-390x844-dark app: not-drawn' "$work/undrawn.log"
if [[ "$status" != 3 ]]; then
    echo "expected a preview without a picture to exit 3, got $status" >&2
    exit 1
fi
echo 'ok: a preview that leaves no picture fails the run'

status=0
run_preview "$work/failed" 1 --only files > "$work/failed.log" 2>&1 || status=$?
assert_matrix "$work/failed" files
grep -Fq 'stub join failure' "$work/failed/logs/join.log"
if [[ "$status" != 1 ]]; then
    echo "expected a failed join to exit 1, got $status" >&2
    exit 1
fi
echo 'ok: a failed join still writes the index and logs and exits 1'

# A client built without the review hooks opens the shell instead of the editor, so it fails (FR-L37).
status=0
PREVIEW_TEST_NO_HOOKS=1 run_preview "$work/plain" 0 --only editor > "$work/plain.log" 2>&1 || status=$?
grep -Fq 'no-review-hooks' "$work/plain.log"
if [[ "$status" != 3 ]]; then
    echo "expected a client without review hooks to exit 3, got $status" >&2
    exit 1
fi
echo 'ok: a client built without review-capture fails the run'

# The mockup renderer picks a full Chromium and never the headless shell, whose screenshots do
# not finish on macOS (#1447).
python3 -I - "$root/.github/scripts/preview" "$work/browsers" <<'PY'
import os, pathlib, sys
sys.path.insert(0, sys.argv[1])
import side_by_side as s

root = pathlib.Path(sys.argv[2])
def program(folder, *rest):
    path = root / folder / pathlib.Path(*rest)
    path.parent.mkdir(parents=True)
    path.touch()
    return str(path)
app = ("chrome-mac-arm64", "Chrome.app", "Contents", "MacOS", "Chrome")
program("chromium-9", *app)
newest = program("chromium-10", *app)
shell = program("chromium_headless_shell-11", "chrome-headless-shell-mac-arm64", "chrome-headless-shell")
env = {"PLAYWRIGHT_BROWSERS_PATH": str(root)}
assert s.find_browser(env) == newest, "the newest full Chromium of PLAYWRIGHT_BROWSERS_PATH"
assert s.find_browser({**env, "CHROME_BIN": "/x/chrome"}) == "/x/chrome", "CHROME_BIN comes first"
for bad in ({"CHROME_BIN": shell}, {"PLAYWRIGHT_BROWSERS_PATH": str(root / "none")}):
    try:
        found = s.find_browser(bad, chrome=str(root / "no-chrome"))
    except s.NoBrowser as e:
        assert "CHROME_BIN" in str(e)
    else:
        raise AssertionError(f"{bad} gave {found}")
PY
echo 'ok: the mockup renderer picks a full Chromium, never the headless shell'
