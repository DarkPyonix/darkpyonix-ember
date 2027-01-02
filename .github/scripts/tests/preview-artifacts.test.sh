#!/usr/bin/env bash
# Exercise the macOS preview pipeline with stub capture tools and no app build.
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
        echo "editor server: ${EMBER_CR_OSE:-none}"
        [[ "${PREVIEW_TEST_NO_FILE:-0}" == 1 ]] || echo 'the editor shows the asked line'
        exec sleep 20
        ;;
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
for tool in ember-app osascript screencapture sips uv; do
    ln -s stub "$work/bin/$tool"
done

run_preview() {
    PATH="$work/bin:$PATH" MOCKUP_DIR="$root/docs/design/mockup" EMBER_APP_BIN="$work/bin/ember-app" \
        OUT_DIR="$1" PREVIEW_TEST_JOIN_FAIL="$2" SETTLE_SECS=0 WINDOW_TIMEOUT=2 \
        bash "$root/.github/scripts/preview/side-by-side.sh" --only files
}

assert_matrix() {
    local output="$1" size theme name
    for size in 1440x900 1024x800 768x900 390x844; do
        for theme in light dark; do
            name="files-$size-$theme-pair.png"
            [[ -s "$output/pairs/$name" ]]
            grep -Fq "[$name](pairs/$name)" "$output/index.md"
        done
    done
    [[ "$(find "$output/pairs" -name '*.png' | wc -l | tr -d ' ')" == 8 ]]
}

run_preview "$work/complete" 0 > "$work/complete.log" 2>&1 || { cat "$work/complete.log" >&2; exit 1; }
assert_matrix "$work/complete"
echo 'ok: all four sizes in both themes are linked from the artifact index'

status=0
run_preview "$work/failed" 1 > "$work/failed.log" 2>&1 || status=$?
assert_matrix "$work/failed"
grep -Fq 'stub join failure' "$work/failed/logs/join.log"
if [[ "$status" != 1 ]]; then
    echo "expected a failed join to exit 1, got $status" >&2
    exit 1
fi
echo 'ok: a failed join still writes the index and logs and exits 1'

# A client built without the review hooks shows the same screen for every row, so it fails (FR-L37).
status=0
PREVIEW_TEST_NO_HOOKS=1 run_preview "$work/plain" 0 > "$work/plain.log" 2>&1 || status=$?
grep -Fq 'no-review-hooks' "$work/plain.log"
if [[ "$status" != 3 ]]; then
    echo "expected a client without review hooks to exit 3, got $status" >&2
    exit 1
fi
echo 'ok: a client built without review-capture fails the run'

# With an editor server the editor row connects to it, and fails when its file never shows
# (FR-L37 (e)). The rows without a mockup and the other screens do not get it.
run_editor() {
    PATH="$work/bin:$PATH" MOCKUP_DIR="$root/docs/design/mockup" EMBER_APP_BIN="$work/bin/ember-app" \
        OUT_DIR="$1" PREVIEW_TEST_NO_FILE="$2" OSE_ADDR=127.0.0.1:47711 SETTLE_SECS=0 WINDOW_TIMEOUT=1 \
        bash "$root/.github/scripts/preview/side-by-side.sh" --only editor,editor-terminal,files --size 1024 --theme dark
}
run_editor "$work/ose" 0 > "$work/ose.log" 2>&1 || { cat "$work/ose.log" >&2; exit 1; }
grep -Fq 'editor server: 127.0.0.1:47711' "$work/ose/logs/editor-1024x800-dark.log"
grep -Fq 'editor server: none' "$work/ose/logs/editor-terminal-1024x800-dark.log"
grep -Fq 'editor server: none' "$work/ose/logs/files-1024x800-dark.log"
status=0
run_editor "$work/no-file" 1 > "$work/no-file.log" 2>&1 || status=$?
grep -Fq 'FAIL editor-1024x800-dark app: no-editor-file' "$work/no-file.log"
if [[ "$status" != 3 ]]; then
    echo "expected an editor without its file to exit 3, got $status" >&2
    exit 1
fi
echo 'ok: the editor row connects to the editor server and fails without its file'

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
