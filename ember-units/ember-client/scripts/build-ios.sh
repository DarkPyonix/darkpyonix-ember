#!/usr/bin/env bash
# Usage: ./scripts/build-ios.sh [--target sim|device] [--release] [--locked] [--bundle-id <id>]
#
# Builds the Ember client as an iOS application bundle, the way compose-rust builds
# its iOS samples (renderer/desktop/scripts/build-sample-ios.sh), not with dx:
#
#   target/ios/<sim|device>/<profile>/Ember.app
#
# The renderer is a Kotlin/Native static archive, so the crate is built as a staticlib and the
# two are linked into one executable with the C `main` in ios/main.c. The renderer is never
# built here: the XCFramework for the pinned compose-rust's schema and renderer/ code is
# downloaded from compose-rust's renderer-dev pre-release and checked against its .sha256.
#
#   --target sim      aarch64-apple-ios-sim, ad-hoc signed (the simulator checks no
#                     signature). The default.
#   --target device   aarch64-apple-ios. The bundle is left unsigned: a device takes only a
#                     bundle signed by a certificate Apple issued, and that signing waits for
#                     the owner's Apple team (darkpyonix#141).
#   --release         the release profile. A release build ignores the launch settings
#                     (EMBER_CR_SHELL and the others), so CI's simulator launch uses a debug build.
#   --locked          passed to cargo.
#   --bundle-id <id>  CFBundleIdentifier. Default: $EMBER_IOS_BUNDLE_ID, else the placeholder
#                     below.
#
# Environment:
#   EMBER_IOS_RENDERER_RELEASE   the compose-rust release to download from (default
#                                renderer-dev, which keeps develop's current renderer and
#                                every released version's)
#   EMBER_IOS_RENDERER           an .xcframework to use instead of downloading one
#
# Needs Xcode (xcrun, the iOS SDKs), the Rust target, curl, jq and shasum.
#
# compose-rust has no packaging script for an application outside its samples yet, so this one
# is Ember's and stays minimal: the reusable path is compose-rust#1172.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
crate_dir="$PWD"

# PLACEHOLDER: the bundle id waits for the owner (darkpyonix#141). It is good for the
# simulator only; replace it once the owner names the real one.
placeholder_bundle_id="dev.darkpyonix.ember.placeholder"

die() {
    echo "error: $1" >&2
    shift
    local line
    for line in "$@"; do echo "       $line" >&2; done
    exit 1
}

kind=sim
profile=debug
cargo_profile=dev
cargo_flags=()
bundle_id="${EMBER_IOS_BUNDLE_ID:-$placeholder_bundle_id}"
while [[ $# -gt 0 ]]; do
    case "$1" in
        --target)
            [[ $# -ge 2 ]] || die "--target needs sim or device"
            kind="$2"
            shift 2
            ;;
        --release) profile=release; cargo_profile=release; shift ;;
        --locked) cargo_flags+=(--locked); shift ;;
        --bundle-id)
            [[ $# -ge 2 && -n "$2" ]] || die "--bundle-id needs a value"
            bundle_id="$2"
            shift 2
            ;;
        *) die "unknown argument $1" "usage: $0 [--target sim|device] [--release] [--locked] [--bundle-id <id>]" ;;
    esac
done

case "$kind" in
    sim)
        rust_target=aarch64-apple-ios-sim
        sdk=iphonesimulator
        clang_target=arm64-apple-ios15.0-simulator
        ;;
    device)
        rust_target=aarch64-apple-ios
        sdk=iphoneos
        clang_target=arm64-apple-ios15.0
        ;;
    *) die "--target is sim or device, not $kind" ;;
esac

for tool in xcrun curl jq shasum tar; do
    command -v "$tool" >/dev/null || die "$tool is not on PATH"
done
sdk_path="$(xcrun --sdk "$sdk" --show-sdk-path)" ||
    die "no $sdk SDK" "fix: install Xcode, then xcodebuild -downloadPlatform iOS"

if [[ "$bundle_id" == "$placeholder_bundle_id" ]]; then
    echo "warning: bundle id $bundle_id is a placeholder until the owner names one (darkpyonix#141)" >&2
fi

# The renderer for the compose-rust Cargo.lock pins: its schema-hash.txt and its
# renderer-tree.txt (the git tree of the renderer/ code) sit beside its manifest. The schema
# alone does not name a renderer, because a fix to the renderer can leave the schema as it was.
compose_manifest="$(cargo metadata --locked --format-version 1 |
    jq -r '.packages[] | select(.name == "compose-rust") | .manifest_path')"
[[ -n "$compose_manifest" && -f "$compose_manifest" ]] || die "cargo metadata names no compose-rust package"
hash_file="$(dirname "$compose_manifest")/schema-hash.txt"
[[ -f "$hash_file" ]] || die "no schema-hash.txt beside $compose_manifest"
hash="$(tr -d '[:space:]' < "$hash_file" | tr '[:upper:]' '[:lower:]')"
digits="${hash#0x}"
[[ "$digits" =~ ^[0-9a-f]{16}$ ]] || die "schema-hash.txt holds $hash, not a 64-bit hash"
tree_file="$(dirname "$compose_manifest")/renderer-tree.txt"
[[ -f "$tree_file" ]] || die "no renderer-tree.txt beside $compose_manifest"
tree="$(tr -d '[:space:]' < "$tree_file" | tr '[:upper:]' '[:lower:]')"
[[ "$tree" =~ ^[0-9a-f]{40}$ ]] || die "renderer-tree.txt holds $tree, not a git tree id"

if [[ -n "${EMBER_IOS_RENDERER:-}" ]]; then
    xcframework="$EMBER_IOS_RENDERER"
    [[ -d "$xcframework" ]] || die "EMBER_IOS_RENDERER is $xcframework, which is not a directory"
else
    release="${EMBER_IOS_RENDERER_RELEASE:-renderer-dev}"
    asset="compose-rust-renderer-schema-${digits}-${tree:0:12}-ios.tar.gz"
    url="https://github.com/DarkPyonix/compose-rust/releases/download/$release/$asset"
    cache="$crate_dir/target/ios/renderer/$digits-${tree:0:12}"
    mkdir -p "$cache"
    if [[ ! -f "$cache/$asset" || ! -f "$cache/$asset.sha256" ]]; then
        echo "==> downloading $asset from $release"
        curl -fsSL --retry 4 --retry-delay 5 -o "$cache/$asset.sha256.part" "$url.sha256" ||
            die "no $asset.sha256 on compose-rust's $release release" \
                "the renderer for schema $hash and renderer tree $tree is published by compose-rust's publish-schema-renderer.yml"
        curl -fsSL --retry 4 --retry-delay 5 -o "$cache/$asset.part" "$url" || die "could not download $url"
        mv "$cache/$asset.sha256.part" "$cache/$asset.sha256"
        mv "$cache/$asset.part" "$cache/$asset"
    fi
    # The checksum file names the archive as it was packaged, so only the sum is compared.
    expected="$(awk '{print $1; exit}' "$cache/$asset.sha256")"
    actual="$(shasum -a 256 "$cache/$asset" | awk '{print $1}')"
    if [[ "$expected" != "$actual" ]]; then
        rm -f "$cache/$asset" "$cache/$asset.sha256"
        die "$asset does not match its .sha256 ($actual, expected $expected); it was removed"
    fi
    unpacked="$cache/unpacked"
    rm -rf "$unpacked"
    mkdir -p "$unpacked"
    tar -xzf "$cache/$asset" -C "$unpacked"
    xcframework="$(find "$unpacked" -maxdepth 1 -name '*.xcframework' -type d | head -1)"
    [[ -n "$xcframework" ]] || die "$asset holds no .xcframework"
fi

# xcodebuild names the slices ios-arm64 and ios-arm64-simulator (or ios-arm64_x86_64-simulator).
archive=""
for slice in "$xcframework"/ios-*; do
    [[ -f "$slice/libcompose_rust_renderer.a" ]] || continue
    case "$kind:$(basename "$slice")" in
        sim:*-simulator) archive="$slice/libcompose_rust_renderer.a" ;;
        device:*-simulator) ;;
        device:*) archive="$slice/libcompose_rust_renderer.a" ;;
    esac
done
[[ -n "$archive" ]] || die "no $kind slice in $xcframework"

echo "==> building the client for $rust_target"
cargo rustc ${cargo_flags[@]+"${cargo_flags[@]}"} --lib --crate-type staticlib \
    --target "$rust_target" --profile "$cargo_profile"
host="$crate_dir/target/$rust_target/$profile/libember_client.a"
[[ -f "$host" ]] || die "no static library at $host"

name="$(sed -n '/^\[application\]/,/^\[/s/^name = "\(.*\)"$/\1/p' Dioxus.toml | head -1)"
[[ -n "$name" ]] || die "Dioxus.toml has no [application] name"
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
[[ -n "$version" ]] || die "Cargo.toml has no version"

executable="$name"
app="$crate_dir/target/ios/$kind/$profile/$executable.app"
rm -rf "$app"
mkdir -p "$app"

echo "==> linking $executable against the renderer"
# -export_dynamic keeps the Host's boundary functions in the executable's dynamic symbol table.
# The renderer resolves them with dlsym at run time, and without this the linker has no reason
# to keep functions nothing in the image references.
xcrun clang \
    -target "$clang_target" \
    -isysroot "$sdk_path" \
    -O2 \
    -o "$app/$executable" \
    "$crate_dir/ios/main.c" \
    "$host" \
    "$archive" \
    -Wl,-export_dynamic \
    -lc++ -lsqlite3 -lz -liconv \
    -framework UIKit -framework Foundation -framework CoreGraphics -framework CoreText \
    -framework CoreFoundation -framework QuartzCore -framework Metal -framework MetalKit \
    -framework CoreServices -framework ImageIO -framework UniformTypeIdentifiers \
    -framework AudioToolbox -framework AVFoundation -framework CoreMedia -framework Security \
    -framework SystemConfiguration -framework UserNotifications

sed -e "s|@EXECUTABLE@|$executable|g" \
    -e "s|@BUNDLE_ID@|$bundle_id|g" \
    -e "s|@NAME@|$name|g" \
    -e "s|@VERSION@|$version|g" \
    ios/Info.plist > "$app/Info.plist"
plutil -lint "$app/Info.plist" >/dev/null || die "the Info.plist written from ios/Info.plist is not valid"

if [[ "$kind" == sim ]]; then
    codesign --force --sign - "$app" >/dev/null || die "ad-hoc signing failed"
else
    echo "note: $app is unsigned; a device needs the owner's Apple certificate (darkpyonix#141)" >&2
fi

echo "$app"
