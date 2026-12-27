#!/usr/bin/env python3
"""SPEC FR-L36 (2), #1625: the packed Android app says which version it is and where it runs.

Reads the APK itself, with no Android SDK: the version code must follow the version, the version
name must be the version, and native libraries may be there only for arm64-v8a, the app included.

Usage: check-apk.py <version> <apk>
"""

import re
import struct
import sys
import zipfile

ABI = "arm64-v8a"
# The resource ids of android:versionCode and android:versionName.
VERSION_CODE, VERSION_NAME = 0x0101021B, 0x0101021C
STRING_POOL, RESOURCE_IDS, START_ELEMENT = 0x0001, 0x0180, 0x0102
UTF8 = 1 << 8


def version_code(version):
    """The code for a version: the same rule as android/buildSrc/src/main/groovy/ember-package.gradle."""
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise ValueError(f"version {version} is not three numbers")
    major, minor, patch = map(int, version.split("."))
    if minor > 999 or patch > 999:
        raise ValueError(f"version {version} has a minor or patch above 999")
    return major * 1_000_000 + minor * 1_000 + patch


def strings(chunk):
    """The strings of a string pool chunk."""
    count, _, flags, start = struct.unpack_from("<4I", chunk, 8)
    found = []
    for offset in struct.unpack_from(f"<{count}I", chunk, 28):
        at = start + offset
        if flags & UTF8:
            # Two lengths, in characters and in bytes; one above 127 takes two bytes.
            at += 2 if chunk[at] & 0x80 else 1
            size = chunk[at]
            at += 1
            if size & 0x80:
                size = (size & 0x7F) << 8 | chunk[at]
                at += 1
            found.append(chunk[at : at + size].decode("utf-8"))
        else:
            (size,) = struct.unpack_from("<H", chunk, at)
            at += 2
            if size & 0x8000:
                size = (size & 0x7FFF) << 16 | struct.unpack_from("<H", chunk, at)[0]
                at += 2
            found.append(chunk[at : at + 2 * size].decode("utf-16-le"))
    return found


def manifest_versions(xml):
    """The version code and name in a binary AndroidManifest.xml, None where one is missing."""
    pool, ids, at = [], (), struct.unpack_from("<H", xml, 2)[0]
    while at < len(xml):
        kind, header, size = struct.unpack_from("<HHI", xml, at)
        chunk = xml[at : at + size]
        if kind == STRING_POOL:
            pool = strings(chunk)
        elif kind == RESOURCE_IDS:
            ids = struct.unpack_from(f"<{(size - header) // 4}I", chunk, header)
        elif kind == START_ELEMENT:
            # The first element is <manifest>, which holds both.
            start, step, count = struct.unpack_from("<3H", chunk, header + 8)
            found = {}
            for n in range(count):
                _, name, _, _, _, _, value = struct.unpack_from("<IIIHBBI", chunk, header + start + n * step)
                if name < len(ids):
                    found[ids[name]] = value
            name = found.get(VERSION_NAME)
            return found.get(VERSION_CODE), None if name is None else pool[name]
        at += size
    return None, None


def check(version, apk):
    errors = []
    with zipfile.ZipFile(apk) as package:
        files = package.namelist()
        code, name = manifest_versions(package.read("AndroidManifest.xml"))
    try:
        wanted = version_code(version)
        if code != wanted:
            errors.append(f"version code is {code}, not {wanted}")
    except ValueError as error:
        errors.append(str(error))
    if name != version:
        errors.append(f"version name is {name}, not {version}")
    if f"lib/{ABI}/libmain.so" not in files:
        errors.append(f"no lib/{ABI}/libmain.so, which is the app")
    others = sorted({f.split("/")[1] for f in files if re.fullmatch(r"lib/[^/]+/.+", f)} - {ABI})
    if others:
        errors.append(f"it also holds libraries for {', '.join(others)}, where the app cannot start")
    return code, errors


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    code, errors = check(sys.argv[1], sys.argv[2])
    for error in errors:
        print(f"::error::{sys.argv[2]}: {error}", file=sys.stderr)
    if errors:
        sys.exit(1)
    print(f"ok: {sys.argv[2]} is {sys.argv[1]}, version code {code}, for {ABI} only")
