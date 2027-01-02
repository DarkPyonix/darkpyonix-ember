#!/usr/bin/env python3
"""SPEC NFR-R2 (6), #1562: every client package holds the programs ember-app starts.

Opens each package of one release in a folder and fails when one lacks a program, naming the
format and the program. An installed Ember finds them beside itself, so all of them have to be in
the folder of ember-app. A file of a kind this script cannot open fails too, so that a new format
is not released unchecked.

Usage: check-client-packages.py <version> <folder>
"""

import io
import os
import pathlib
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile
from pathlib import PurePosixPath

ROOT = pathlib.Path(__file__).resolve().parents[3]
CLIENT = ROOT / "ember-units/ember-client"
# The CLI endpoint (SPEC FR-D5) is a client of its own: ember-app does not start it.
NOT_STARTED = {"ember"}


def programs() -> set[str]:
    """The programs of the client crate, so one added later cannot be left out unnoticed."""
    manifest = tomllib.loads((CLIENT / "Cargo.toml").read_text(encoding="utf-8"))
    return {b["name"] for b in manifest["bin"]} - NOT_STARTED


def run(*command: str, cwd: str | None = None, env: dict[str, str] | None = None) -> str:
    done = subprocess.run(command, cwd=cwd, env=env, capture_output=True, text=True)
    if done.returncode != 0:
        raise OSError(f"{command[0]} ended with {done.returncode}: {(done.stderr or done.stdout).strip()}")
    return done.stdout


def files_under(folder: pathlib.Path) -> list[str]:
    """Without links: a program started through one still finds itself, and what is beside it, in
    the folder of the file."""
    return [p.relative_to(folder).as_posix() for p in folder.rglob("*") if p.is_file() and not p.is_symlink()]


def in_zip(path: pathlib.Path) -> list[str]:
    """Also Setup.exe, which carries the update package behind its own code."""
    with zipfile.ZipFile(path) as z:
        names = z.namelist()
        image = next((n for n in names if n.endswith(".AppImage")), None)
        if image is None:
            return names
        with tempfile.TemporaryDirectory() as work:
            copy = pathlib.Path(work) / "app.AppImage"
            copy.write_bytes(z.read(image))
            return in_appimage(copy)


def in_appimage(path: pathlib.Path) -> list[str]:
    path.chmod(path.stat().st_mode | 0o100)
    with tempfile.TemporaryDirectory() as work:
        run(str(path.resolve()), "--appimage-extract", cwd=work)
        return files_under(pathlib.Path(work))


def in_deb(path: pathlib.Path) -> list[str]:
    data, at = path.read_bytes(), 8
    while at < len(data):
        name, size = data[at : at + 16].decode().strip(" /"), int(data[at + 48 : at + 58])
        if name.startswith("data.tar"):
            with tarfile.open(fileobj=io.BytesIO(data[at + 60 : at + 60 + size])) as tar:
                return tar.getnames()
        at += 60 + size + size % 2
    raise OSError("no data.tar in it")


def in_msi(path: pathlib.Path) -> list[str]:
    """The installer's database keeps its file names as plain text."""
    data = path.read_bytes()
    return [f"{p}.exe" for p in programs() if f"{p}.exe".encode() in data]


def in_dmg(path: pathlib.Path) -> list[str]:
    with tempfile.TemporaryDirectory() as at:
        run("hdiutil", "attach", str(path), "-readonly", "-mountpoint", at, "-nobrowse")
        try:
            apps = pathlib.Path(at).glob("*.app/Contents/MacOS/*")
            return [p.relative_to(at).as_posix() for p in apps]
        finally:
            run("hdiutil", "detach", at)


def in_flatpak(path: pathlib.Path) -> list[str]:
    """Installed into a folder of its own: building the bundle has installed the app for the user,
    and flatpak refuses a second one there. The files are all it needs, so not the runtime."""
    app = tomllib.loads((CLIENT / "Dioxus.toml").read_text(encoding="utf-8"))["bundle"]["identifier"]
    with tempfile.TemporaryDirectory() as own:
        env = {**os.environ, "FLATPAK_USER_DIR": own}
        run("flatpak", "--user", "install", "--noninteractive", "--no-deps", "--bundle", str(path.resolve()), env=env)
        return files_under(pathlib.Path(run("flatpak", "--user", "info", "--show-location", app, env=env).strip()))


# The first ending that fits a file's name.
FORMATS = {
    "Setup.exe": in_zip,
    ".zip": in_zip,
    ".msix": in_zip,
    ".nupkg": in_zip,
    ".AppImage": in_appimage,
    ".deb": in_deb,
    ".rpm": lambda path: run("rpm", "-qpl", str(path)).splitlines(),
    ".msi": in_msi,
    ".dmg": in_dmg,
    ".pkg": lambda path: run("pkgutil", "--payload-files", str(path)).splitlines(),
    ".flatpak": in_flatpak,
}


def lacking(names: list[str]) -> set[str]:
    """The programs that are not in the folder that holds ember-app, and in a macOS app the updater:
    without it the app never updates itself (NFR-R1, #1629)."""
    folders: dict[PurePosixPath, set[str]] = {}
    for name in names:
        path = PurePosixPath(name.replace("\\", "/"))
        folders.setdefault(path.parent, set()).add(path.name.removesuffix(".exe"))
    folder = next((at for at, held in folders.items() if "ember-app" in held), None)
    if folder is None:
        return programs()
    needed = programs() | ({"UpdateMac"} if folder.match("Contents/MacOS") else set())
    return needed - folders[folder]


def main(version: str, folder: pathlib.Path) -> int:
    errors, opened = [], 0
    for path in sorted(p for p in folder.iterdir() if p.is_file()):
        name = path.name
        if name.endswith((".sha256", ".json", "-delta.nupkg")):
            continue
        # Packages of earlier releases go up again with the new one.
        if name.endswith(".nupkg") and f"-{version}-" not in name:
            continue
        # The function names of the programs, not the programs (NFR-R1 (S), #1563).
        if name.endswith("-symbols.tar.gz"):
            continue
        ending = next((e for e in FORMATS if name.endswith(e)), None)
        if ending is None:
            errors.append(f"no way to open {name}: add its format to check-client-packages.py")
            continue
        opened += 1
        try:
            missing = lacking(FORMATS[ending](path))
        except (OSError, ValueError, tarfile.TarError, zipfile.BadZipFile) as error:
            errors.append(f"the {ending} {name} cannot be opened: {error}")
            continue
        if missing:
            errors.append(f"the {ending} {name} lacks {', '.join(sorted(missing))}")
        else:
            print(f"ok: the {ending} {name} holds {', '.join(sorted(programs()))}")
    if not opened:
        errors.append(f"no client package in {folder}")
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    sys.exit(main(sys.argv[1], pathlib.Path(sys.argv[2])))
