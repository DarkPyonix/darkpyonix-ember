#!/usr/bin/env bash
# Tests .github/scripts/release/check-client-packages.py (SPEC NFR-R2 (6), #1562): each package
# format is opened, and one that lacks a program ember-app starts fails by format and program.
# rpm, dmg, pkg and Flatpak are read by the system's own tool, which a stand-in on PATH plays here.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
script="$root/.github/scripts/release/check-client-packages.py"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir "$work/bin"
stand_in() { printf '#!/bin/sh\n%s\n' "$2" > "$work/bin/$1"; chmod +x "$work/bin/$1"; }
stand_in rpm 'for f; do :; done; sed "s|^|/usr/bin/|" "$f"'
stand_in pkgutil 'for f; do :; done; sed "s|^|./Ember.app/Contents/MacOS/|" "$f"'
stand_in hdiutil '[ "$1" = attach ] || exit 0
at="${5:?}/Ember.app/Contents/MacOS"; mkdir -p "$at"; while read -r p; do : > "$at/$p"; done < "$2"'
# The packager puts the programs in lib/ember-app and a link to ember-app in bin.
# As the real one: an app that is installed already is refused, and a bundle needs its runtime
# unless --no-deps. The release job has the app installed, because building the Flatpak does that.
stand_in flatpak 'at="${FLATPAK_USER_DIR:-$(dirname "$0")/../flatpak}/app"
case "$*" in
  *uninstall*) rm -rf "$at" ;;
  *install*) [ ! -d "$at" ] || { echo "Error: already installed" >&2; exit 1; }
     case "$*" in *--no-deps*) ;; *) echo "error: requires the runtime" >&2; exit 1 ;; esac
     for f; do :; done; mkdir -p "$at/files/lib/ember-app" "$at/files/bin"
     ln -s ../lib/ember-app/ember-app "$at/files/bin/ember-app"
     while read -r p; do : > "$at/files/lib/ember-app/$p"; done < "$f" ;;
  *--show-location*) echo "$at" ;;
esac'
mkdir -p "$work/flatpak/app/files/lib/ember-app"
: > "$work/flatpak/app/files/lib/ember-app/built-here"
export PATH="$work/bin:$PATH"

# pack <folder> <program>...: every format of version 9.8.7, holding the programs.
cat > "$work/pack.py" <<'P'
import io, pathlib, stat, sys, tarfile, zipfile
out, programs = pathlib.Path(sys.argv[1]), sys.argv[2:]
out.mkdir()
def zipped(name, folder, suffix="", before=b""):
    data = io.BytesIO()
    with zipfile.ZipFile(data, "w") as z:
        for p in programs:
            z.writestr(folder + p + suffix, "x")
    (out / name).write_bytes(before + data.getvalue())
zipped("ember-app-v9.8.7-windows-x86_64.zip", "", ".exe")
zipped("Ember_9.8.7.0_x64.msix", "", ".exe")
zipped("dev.darkpyonix.ember-win-x64-Portable.zip", "current/", ".exe")
zipped("dev.darkpyonix.ember-win-x64-Setup.exe", "lib/app/", ".exe", b"MZ stub")
zipped("dev.darkpyonix.ember-9.8.7-win-x64-full.nupkg", "lib/app/", ".exe")
(out / "dev.darkpyonix.ember-win-x64.msi").write_bytes(b"\xd0\xcf" + b"".join(p.encode() + b".exe" for p in programs))
for name in ("ember-app-v9.8.7-linux-x86_64.rpm", "ember-app-v9.8.7-linux-x86_64.flatpak"):
    (out / name).write_text("".join(p + "\n" for p in programs))
# On macOS the updater stands beside the programs (NFR-R1, #1629).
for name in ("Ember.pkg", "Ember-9.8.7-macos-arm64.dmg"):
    (out / name).write_text("".join(p + "\n" for p in [*programs, "UpdateMac"]))
with zipfile.ZipFile(out / "dev.darkpyonix.ember-9.8.7-osx-arm64-full.nupkg", "w") as z:
    for p in [*programs, "UpdateMac"]:
        z.writestr("lib/app/Contents/MacOS/" + p, "x")
data = io.BytesIO()
with tarfile.open(fileobj=data, mode="w:xz") as t:
    for p in programs:
        t.addfile(tarfile.TarInfo("./usr/bin/" + p))
def member(name, body):
    return f"{name:<16}{0:<12}{0:<6}{0:<6}{100644:<8}{len(body):<10}`\n".encode() + body + b"\n" * (len(body) % 2)
(out / "ember-app-v9.8.7-linux-x86_64.deb").write_bytes(
    b"!<arch>\n" + member("debian-binary", b"2.0\n") + member("data.tar.xz", data.getvalue()))
image = "#!/bin/sh\nmkdir -p squashfs-root/usr/bin\ncd squashfs-root/usr/bin\ntouch " + " ".join(programs) + "\n"
path = out / "dev.darkpyonix.ember-linux-x64.AppImage"
path.write_text(image)
path.chmod(path.stat().st_mode | stat.S_IXUSR)
with zipfile.ZipFile(out / "dev.darkpyonix.ember-9.8.7-linux-x64-full.nupkg", "w") as z:
    z.writestr("lib/app/dev.darkpyonix.ember.AppImage", image)
# What a release also uploads: older packages, deltas, the feed, checksums and the function names.
for name in ("dev.darkpyonix.ember-9.8.6-win-x64-full.nupkg", "dev.darkpyonix.ember-9.8.7-win-x64-delta.nupkg",
             "releases.win-x64.json", "Ember-9.8.7-macos-arm64.dmg.sha256",
             "ember-app-v9.8.7-linux-x86_64-symbols.tar.gz"):
    (out / name).write_text("not opened")
P
pack() { rm -rf "$work/dist"; python3 "$work/pack.py" "$work/dist" "$@"; }
check() { python3 "$script" 9.8.7 "$work/dist" >"$work/out" 2>"$work/err"; }

pack ember-app ember-ide-webview ember-web-window
check || fail "complete packages refused: $(cat "$work/err")"
[ "$(grep -c '^ok: ' "$work/out")" = 14 ] || fail "not every package was opened: $(cat "$work/out")"
[ -f "$work/flatpak/app/files/lib/ember-app/built-here" ] || fail "the check removed the installed app"
echo "ok    complete packages pass, each format opened"

pack ember-app ember-web-window
if check; then fail "packages without ember-ide-webview passed"; fi
for format in .zip .msix Setup.exe .nupkg .msi .rpm .flatpak .pkg .dmg .deb .AppImage; do
    grep -Eq "^error: the ${format//./\\.} .* lacks ember-ide-webview\$" "$work/err" || fail "$format not named: $(cat "$work/err")"
done
[ "$(grep -c '^error: ' "$work/err")" = 14 ] || fail "$(cat "$work/err")"
echo "ok    each format that lacks a program fails by name"

# NFR-R1 (#1629): an app without the updater would never update itself.
pack ember-app ember-ide-webview ember-web-window
printf 'ember-app\nember-ide-webview\nember-web-window\n' > "$work/dist/Ember-9.8.7-macos-arm64.dmg"
python3 - "$work/dist" <<'Z'
import sys, zipfile
for name, folder in (("ember-app-v9.8.7-macos-arm64.app.zip", "Ember.app/Contents/MacOS/"),
                     ("dev.darkpyonix.ember-9.8.7-osx-arm64-full.nupkg", "lib/app/Contents/MacOS/")):
    with zipfile.ZipFile(sys.argv[1] + "/" + name, "w") as z:
        for p in ("ember-app", "ember-ide-webview", "ember-web-window"):
            z.writestr(folder + p, "x")
Z
if check; then fail "macOS apps without the updater passed"; fi
grep -q '^error: the .dmg Ember-9.8.7-macos-arm64.dmg lacks UpdateMac$' "$work/err" || fail "$(cat "$work/err")"
grep -q '^error: the .zip ember-app-v9.8.7-macos-arm64.app.zip lacks UpdateMac$' "$work/err" || fail "$(cat "$work/err")"
grep -q '^error: the .nupkg dev.darkpyonix.ember-9.8.7-osx-arm64-full.nupkg lacks UpdateMac$' "$work/err" || fail "$(cat "$work/err")"
[ "$(grep -c '^error: ' "$work/err")" = 3 ] || fail "$(cat "$work/err")"
echo "ok    a macOS app without the updater fails"

pack ember-app ember-ide-webview ember-web-window
echo x > "$work/dist/ember-app-v9.8.7.snap"
if check; then fail "a file of an unknown kind passed"; fi
grep -q 'no way to open ember-app-v9.8.7.snap' "$work/err" || fail "$(cat "$work/err")"
rm -rf "$work/dist"; mkdir "$work/dist"
if check; then fail "an empty folder passed"; fi
echo "ok    an unknown kind of file and an empty folder fail"
