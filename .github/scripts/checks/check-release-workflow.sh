#!/usr/bin/env bash
# SPEC NFR-R1: the release workflow follows the CI naming rule (AGENTS.md "CI names") and keeps
# the properties a release needs: tag trigger, locked builds, checksums, no em-dash.
set -euo pipefail
f=.github/workflows/publish-release.yml
fail=0
need() { grep -Eq -e "$1" "$f" || { echo "error: $f: $2" >&2; fail=1; }; }
[ -f "$f" ] || { echo "error: $f missing" >&2; exit 1; }
need '^name: Publish to [A-Za-z]' 'workflow name must be "Publish to <target>"'
need 'tags: \["v\*"\]' 'must trigger on v* tags'
need 'cargo build --release --locked' 'builds must use --locked'
need 'macos-arm64' 'macOS arm64 target missing'
need 'linux-x86_64' 'Linux x86_64 target missing'
need 'SHA256SUMS' 'SHA256SUMS missing'
need '--verify-tag' 'release must verify the tag'
need '^ *bash "\$check" server .* --start$' 'the packed server must be checked and started (check-program-archives.sh, FR-S8, #1544)'
need '^ *bash "\$check" node ' 'the packed node must be checked (check-program-archives.sh, #1544)'
need '^ *run: python \.github/scripts/release/check-client-packages\.py "\$\{TAG#v\}" dist$' 'every client package must be opened (check-client-packages.py, #1562)'
# Linux programs are compiled in and run on the oldest supported Linux (NFR-R3, #1566).
for unit in server node; do
    need "^ *\\(cd ember-units/ember-$unit && .*oldest.* cargo build --release --locked" "ember-$unit must be compiled with oldest-linux.sh on Linux"
done
[ "$(grep -c 'cd ember-units/ember-client && \${OLDEST_LINUX:-} cargo build --release --locked' "$f")" = 3 ] \
    || { echo "error: $f: the three client programs must be compiled with oldest-linux.sh on Linux" >&2; fail=1; }
[ "$(grep -c '^ *python3 \.github/scripts/checks/elf-glibc\.py ' "$f")" = 3 ] \
    || { echo "error: $f: elf-glibc.py must read the server's, the node's and the client's programs and the Linux packager" >&2; fail=1; }
need 'check-oldest-linux\.sh programs ' 'the server and the node must be run on the oldest supported Linux'
need 'check-oldest-linux\.sh client ' 'the client must be run on the oldest supported Linux'
# The function names are kept before the first package is made (NFR-R1 (S), #1563).
line() { grep -nE -e "$1" "$f" | head -1 | cut -d: -f1; }
taken="$(line '^ *bash \.github/scripts/release/take-symbols\.sh "\$TARGET" "dist/ember-app-\$TAG-\$TARGET-symbols\.tar\.gz"')"
[ -n "$taken" ] && [ "$(line 'cargo build .* --bin ember-web-window')" -lt "$taken" ] && [ "$taken" -lt "$(line '^ *- name: Package the client')" ] \
    || { echo "error: $f: take-symbols.sh must run after the three client programs are built and before the first package" >&2; fail=1; }
need 'ember-units/ember-client' 'client job must build ember-units/ember-client'
need 'ember-app' 'client binary ember-app missing'
[ -f ember-units/ember-client/Dioxus.toml ] || { echo 'error: ember-units/ember-client/Dioxus.toml missing' >&2; fail=1; }
need '^  client:' 'client app job missing'
need 'EMBER_CLIENT_RELEASE' 'client job must be gated by EMBER_CLIENT_RELEASE'
for fmt in 'dmg' 'zip msix msi' 'AppImage deb rpm flatpak' 'AppImage deb rpm'; do need "formats: \"$fmt\"" "client format list '$fmt' missing"; done
need 'scripts/packager-windows/Cargo\.toml' 'Windows packager path missing'
need 'scripts/packager-linux/appimage\.sh' 'Linux packager path missing'
need 'dist/\*\.dmg' 'release must upload .dmg'
need 'dist/\*\.AppImage' 'release must upload .AppImage'
need 'dist/\*\.msix' 'release must upload .msix'
# .msi, .deb, .rpm and Flatpak (NFR-R1, #1222): each is made by compose-rust's packagers and uploaded.
need 'dist/\*\.msi' 'release must upload .msi'
need 'dist/\*\.deb' 'release must upload .deb'
need 'dist/\*\.rpm' 'release must upload .rpm'
need 'dist/\*\.flatpak' 'release must upload .flatpak'
need 'COMPOSE_RUST_REF: [0-9a-f]{40}' 'compose-rust ref must be a full commit'
# The packagers come from the compose-rust rev the client links, so the two move together.
ref="$(sed -n 's/^ *COMPOSE_RUST_REF: *\([0-9a-f]\{40\}\).*/\1/p' "$f")"
pin="$(sed -n 's/^compose-rust = .*rev = "\([0-9a-f]\{40\}\)".*/\1/p' ember-units/ember-client/Cargo.toml)"
[ -n "$pin" ] && [ "$ref" = "$pin" ] \
    || { echo "error: $f: COMPOSE_RUST_REF is ${ref:-missing}, but ember-units/ember-client/Cargo.toml pins compose-rust ${pin:-nothing}; move them together" >&2; fail=1; }
# The .deb names the packages of the system it is laid out on (NFR-R3, compose-rust#1323).
need '^ *"\$OLDEST_LINUX" cargo build .* -p packager-linux$' 'packager-linux must be compiled with oldest-linux.sh, where it lays out the .deb'
# Whoever builds it first decides its glibc: compose-rust's scripts build it on the machine themselves
# unless PACKAGER_LINUX names it.
[ "$(grep -nE '^ *echo "PACKAGER_LINUX=\$packager" >> "\$GITHUB_ENV"$' "$f" | cut -d: -f1)" -lt "$(grep -nE '^ *compose-rust/scripts/packager-linux/appimage\.sh' "$f" | head -1 | cut -d: -f1)" ] 2>/dev/null \
    || { echo "error: $f: the Linux packager must be built, and named in PACKAGER_LINUX, before appimage.sh runs" >&2; fail=1; }
! grep -nE 'apt-get install' "$f" >&2 || { echo "error: $f: install packages with apt-install.sh, which reads the package list first" >&2; fail=1; }
need '^ *"\$OLDEST_LINUX" "\$PACKAGER_LINUX" deb ' '.deb must be laid out by packager-linux deb with oldest-linux.sh'
need 'dpkg-deb --root-owner-group .*--build' '.deb must be built with dpkg-deb'
need '"\$PACKAGER_LINUX" rpm ' '.rpm must be laid out by packager-linux rpm'
need 'rpmbuild --define' '.rpm must be built with rpmbuild'
need 'scripts/packager-linux/flatpak\.sh' 'Flatpak packager path missing'
need 'flatpak build-bundle' 'Flatpak must be exported as a bundle'
need 'ember-app-\$TAG-\$TARGET\.(deb|rpm|flatpak)' 'package names must be ember-app-<tag>-<target>.<ext>'
grep -q -- '--msi' .github/scripts/release/pack-velopack.sh 2>/dev/null \
    || { echo 'error: pack-velopack.sh must pass --msi on Windows' >&2; fail=1; }
grep -q 'dist/\*' "$f" && grep -Eq 'files=\(.*dist/\*\.msi.*dist/\*\.deb.*dist/\*\.rpm.*dist/\*\.flatpak' "$f" \
    || { echo "error: $f: the release file list must hold .msi, .deb, .rpm and .flatpak" >&2; fail=1; }
# Velopack packaging and the feed (NFR-R1, NFR-R2, #880).
need 'release/check-tag-version\.sh' 'tag version check missing'
need 'release/pack-velopack\.sh' 'Velopack packaging step missing'
need 'VPK_VERSION: "[0-9]+\.[0-9]+\.[0-9]+"' 'vpk version must be pinned'
for ch in osx-arm64 win-x64 linux-x64 linux-arm64; do need "channel: $ch" "Velopack channel $ch missing"; done
need 'dist/\*-Setup\.exe' 'release must upload Setup.exe'
need 'dist/\*\.nupkg' 'release must upload the .nupkg files'
need 'dist/releases\.\*\.json' 'release must upload releases.<channel>.json'
# Dry run (#880, leader 2026-11-15): a manual dispatch packs without publishing; only a v* tag push
# reaches the publish job, and the summary checks every expected file.
need 'workflow_dispatch:' 'dry run (workflow_dispatch) missing'
need "if: \\$\\{\\{ github\\.event_name == 'push' && startsWith\\(github\\.ref, 'refs/tags/v'\\)" 'publish job must run only on a v* tag push'
need 'name: Dry run summary' 'dry run summary job missing'
need 'release/dry-run-summary\.sh' 'dry run summary script missing'
# Android APK (NFR-R1, FR-L36, #880, leader 2026-11-15): its own job under the client gate, built with
# the repository's script, uploaded under the client artifact prefix and attached to the release.
need '^  android:' 'Android client job missing'
need 'name: Client app \(android-arm64\)' 'Android job must be named "Client app (android-arm64)"'
need 'scripts/build-android\.sh --release --cargo-args=--locked' 'Android job must build with build-android.sh --release and --locked'
need 'DX_VERSION: "[0-9]+\.[0-9]+\.[0-9]+"' 'dioxus-cli version must be pinned'
need 'targets: aarch64-linux-android' 'Android job needs the aarch64-linux-android target'
need '^ *python3 \.github/scripts/release/check-apk\.py "\$\{TAG#v\}" "\$apk"$' 'Android job must check the version code and the libraries of the APK (check-apk.py)'
need 'apksigner" verify --print-certs' 'Android job must report how the APK is signed'
need 'ember-app-\$TAG-android-arm64\.apk' 'APK must be named ember-app-<tag>-android-arm64.apk'
need 'name: dpx-ember-app-android-arm64' 'Android artifact dpx-ember-app-android-arm64 missing'
need 'needs: \[version, build, client, android\]' 'publish and dry run must need the Android job'
need "needs\.android\.result == 'success' \|\| needs\.android\.result == 'skipped'" 'publish must accept a skipped Android job and refuse a failed one'
need 'dist/\*\.apk' 'release must upload the .apk'
need 'debug-signed' 'release notes must say when the APK is debug-signed'
[ "$(grep -c 'needs: \[version, build, client, android\]' "$f")" = 2 ] \
    || { echo "error: $f: both the publish and the dry run summary jobs must need android" >&2; fail=1; }
android_if="$(sed -n '/^  android:/,/^  [a-z-]*:$/p' "$f" | grep -m1 '^    if:' || true)"
client_if="$(sed -n '/^  client:/,/^  [a-z-]*:$/p' "$f" | grep -m1 '^    if:' || true)"
[ -n "$android_if" ] && [ "$android_if" = "$client_if" ] \
    || { echo "error: $f: the Android job must run under the client job's condition" >&2; fail=1; }
grep -q 'proguard-keep\.pro' ember-units/ember-client/Dioxus.toml 2>/dev/null \
    || { echo 'error: ember-units/ember-client/Dioxus.toml must name android/proguard-keep.pro (R8 in a signed build)' >&2; fail=1; }
# The app icon (#1206): Dioxus.toml names the brand icon as a 1024 px PNG (macOS .dmg,
# Linux) and an .ico (Windows Setup.exe), and both files exist, so every packager reads the same
# icon from the manifest and no step rasterises the SVG on its own.
for icon in assets/brand/app-icon.png assets/brand/app-icon.ico; do
    grep -Eq "^icon = \[.*\"$icon\"" ember-units/ember-client/Dioxus.toml 2>/dev/null \
        || { echo "error: ember-units/ember-client/Dioxus.toml [bundle] icon must list $icon" >&2; fail=1; }
    [ -f "ember-units/ember-client/$icon" ] || { echo "error: ember-units/ember-client/$icon missing" >&2; fail=1; }
done
# The Linux packagers refuse a size the hicolor theme has no directory for (16 to 512 px), so every
# Linux --icon names the 512 px PNG, never the 1024 px one.
linux_icon=ember-units/ember-client/assets/brand/app-icon-512.png
[ -f "$linux_icon" ] || { echo "error: $linux_icon missing" >&2; fail=1; }
if grep -q -- '--icon ember-units/ember-client/assets/brand/app-icon.png' "$f"; then
    echo "error: $f: a Linux packager is given the 1024 px icon; pass $linux_icon" >&2; fail=1
fi
if [ -f "$linux_icon" ] && command -v python3 >/dev/null 2>&1; then
    size=$(python3 -c 'import struct,sys; d=open(sys.argv[1],"rb").read(24); print(struct.unpack(">II",d[16:24]))' "$linux_icon")
    [ "$size" = "(512, 512)" ] || { echo "error: $linux_icon is $size, not 512x512" >&2; fail=1; }
fi
if grep -q 'rsvg-convert' "$f"; then echo "error: $f: the icon comes from Dioxus.toml, not a rasterising step" >&2; fail=1; fi
if git ls-files 2>/dev/null | grep -Eiq '\.(jks|keystore)$'; then
    echo 'error: a keystore is committed; it belongs in the EMBER_ANDROID_* secrets' >&2; fail=1
fi
[ "$(grep -c 'contents: write' "$f")" = 1 ] || { echo "error: $f: only the publish job may have contents: write" >&2; fail=1; }
need 'cp ember-units/ember-node/scripts/install-bwrap\.sh "stage/\$name/"' 'Linux node archives must bundle install-bwrap.sh'
need 'cp "ember-units/ember-server/service/\$service" "stage/\$name/"' 'server archives must bundle their service file (FR-S8)'
for s in .github/scripts/release/check-tag-version.sh .github/scripts/release/check-program-archives.sh \
         .github/scripts/release/check-client-packages.py .github/scripts/release/pack-velopack.sh \
         .github/scripts/release/take-symbols.sh \
         .github/scripts/release/oldest-linux.sh .github/scripts/release/oldest-linux.Dockerfile \
         .github/scripts/release/check-oldest-linux.sh .github/scripts/checks/elf-glibc.py \
         .github/scripts/release/dry-run-summary.sh ember-units/ember-client/scripts/build-android.sh \
         ember-units/ember-node/scripts/install-bwrap.sh \
         .github/scripts/ose/VERSION; do
    [ -f "$s" ] || { echo "error: $s missing" >&2; fail=1; }
done
grep -q 'scripts/package-velopack\.py' .github/scripts/release/pack-velopack.sh 2>/dev/null \
    || { echo 'error: pack-velopack.sh must call compose-rust scripts/package-velopack.py' >&2; fail=1; }
grep -q -- '--extra-executable' .github/scripts/release/pack-velopack.sh 2>/dev/null \
    || { echo 'error: pack-velopack.sh must pack the programs ember-app starts (--extra-executable)' >&2; fail=1; }
# Every program ember-app starts from beside itself, one path a line under EXTRA_EXECUTABLES.
extra="$(sed -n '/^ *EXTRA_EXECUTABLES: |$/,/^ *run: /p' "$f")"
for program in ember-ide-webview ember-web-window; do
    grep -Eq "^ *ember-units/ember-client/target/release/$program\\$" <<<"$extra" \
        || { echo "error: $f: the Velopack packages must hold $program (EXTRA_EXECUTABLES)" >&2; fail=1; }
done
if grep -q "pull_request\|branches:" "$f"; then echo "error: $f must be tag-only" >&2; fail=1; fi

# OSE release publishing invariants (FR-W4 acceptance step 6, #83).
ose_pub=.github/workflows/publish-ose.yml
ose_test=.github/workflows/test-ose.yml
need_in() { grep -Eq -e "$2" "$1" || { echo "error: $1: $3" >&2; fail=1; }; }
for wf in "$ose_pub" "$ose_test"; do
    [ -f "$wf" ] || { echo "error: $wf missing" >&2; fail=1; }
done
if [ -f "$ose_pub" ]; then
    need_in "$ose_pub" 'workflows: \["OSE build"\]' 'must trigger on "OSE build" workflow_run'
    need_in "$ose_pub" "startsWith\\(github\\.event\\.workflow_run\\.head_branch, 'ose-v'\\)" 'publish job must run only on an ose-v* tag'
    need_in "$ose_pub" 'repos/\$GITHUB_REPOSITORY/commits/\$TAG' 'publish job must verify the tag commit SHA'
    need_in "$ose_pub" '"\$tagged" != "\$SHA"' 'publish job must fail when the tag SHA moved'
    need_in "$ose_pub" 'sha256sum -c \./\*\.sha256' 'publish job must verify .sha256 checksums'
    need_in "$ose_pub" 'cat \./\*\.sha256 > SHA256SUMS' 'publish job must generate SHA256SUMS'
    need_in "$ose_pub" 'gh release create "\$TAG" dist/\*\.tar\.gz dist/SHA256SUMS' 'publish job must upload tar.gz archives and SHA256SUMS'
    need_in "$ose_pub" '--verify-tag' 'OSE release must verify the tag'
    [ "$(grep -c 'contents: write' "$ose_pub")" = 1 ] \
        || { echo "error: $ose_pub: only the publish job may have contents: write" >&2; fail=1; }
    if sed -n '1,/^jobs:/p' "$ose_pub" | grep -q 'contents: write'; then
        echo "error: $ose_pub: top-level permissions must not grant contents: write" >&2; fail=1
    fi
    sed -n '/^  publish:/,/^  [a-z-]*:$/p' "$ose_pub" | grep -q 'contents: write' \
        || { echo "error: $ose_pub: publish job must hold contents: write" >&2; fail=1; }
fi
if [ -f "$ose_test" ]; then
    need_in "$ose_test" '^name: OSE build$' 'workflow name must be "OSE build" to match publish-ose.yml'
    need_in "$ose_test" 'tags: \["ose-v\*"\]' 'must trigger on ose-v* tags'
fi
exit "$fail"
