#!/usr/bin/env python3
"""What the memory of one process is made of, by who holds it (SPEC NFR-L1). Linux and Windows.

It reads the address space and the state of each page, and prints two tables in MiB, largest working
set first: by owner, and by part (a file, or a size of allocation).

  committed    the size of the address range in use
  ws           its pages in RAM
  private_ws   of those, the ones no other process uses
  written      Linux: of those, the ones that differ from a file. private_ws without written is code
               and constants read from a file that only this process has open

Owners:
  program code, program constants, program data   the executable: pages that run, pages that are only
                       read, and its variables. On Linux, when the executable has symbols, each of them
                       by whose the symbol is: Kotlin, Skia and its libraries, Rust, the rest
  graphics libraries   Mesa and LLVM, or Direct3D, its software renderer and a card's driver
  other libraries      every other library
  fonts, shared memory, other files
  Kotlin heap          pages with the header Kotlin/Native 2.4's allocator writes. An object above 128
                       KiB has a page of its own with nothing to know it by, and is in `other private memory`
  C and Rust heap      malloc, which Rust, Skia, and the libraries share. Nothing tells them apart from
                       outside. On Windows an allocation above about 1 MiB is in `other private memory`
  thread stacks, generated code
  other private memory what is left, by the size of its allocation

What Skia's caches hold is not known from outside: it is part of the heap, or of the graphics memory.
On Windows a page of a DLL that was never written counts as shared even if only this process uses it.
Reading a heap page's header can bring pages back into RAM, so read the process's values first.

Usage: memmap.py <pid> [--top 40]. On Linux the process has to be a child of the caller, or the
caller root, because it reads the process's memory.
"""
import argparse
import bisect
import collections
import ctypes
import os
import re
import struct
import subprocess
import sys

PAGE = 4096
MIB = 1048576
ARENA = 64 * MIB  # glibc's malloc reserves this much, at a multiple of it, for each of its arenas.
NEXT_FIT = 256 * 1024
FIXED_BLOCKS = [k * 1024 for k in (16, 32, 64, 128, 256)]

GRAPHICS = re.compile(r"^(libLLVM|libgallium|lib(GL|EGL|GLX|GLdispatch|glapi|gbm|drm|vulkan)|.*_dri\.so|swrast"
                      r"|d3d|dxgi|dcomp|dxcore|dxcompiler|dxil|warp|opengl32|vulkan|nv|ati|amd|aticfx|ig[a-z0-9]*(umd|icd|dx|gmm|c)"
                      r"|vm3d)", re.I)
FONT = re.compile(r"(\.(ttf|otf|ttc|pfb|fon)$|/fontconfig/|\\fontcache)", re.I)
RUST = re.compile(r"^(_R|\.?L?anon\.|__rust)|17h[0-9a-f]{16}E")
KOTLIN = re.compile(r"^(_?k(fun|class|var|intf|type|ifacetable|methods|extoff|extname|assoc):|_?Kotlin_|_?kni|_?knbridge|_?[kK]onan|_ZN?K?6kotlin)")
SKIA = re.compile(r"^(org_jetbrains_skia|Java_org_jetbrains|_ZN?[KV]*\d*(Sk|Gr|skgpu|skia|skcms|icu|sksg|skottie|dng_)|icudt|u_|ubidi|ubrk|utext"
                  r"|hb_|FT_|png_|jpeg_|jsimd|WebP|VP8|skcms|expat|XML_)")

Part = collections.namedtuple("Part", "owner what committed ws private_ws written")


def size_class(size):
    """A name for a private allocation's size: the power of two it is below."""
    limit = 64 * 1024
    while size > limit:
        limit *= 2
    return "allocations to %s" % ("%d KiB" % (limit // 1024) if limit < MIB else "%d MiB" % (limit // MIB))


def add_up(parts, key):
    """[(key, committed, ws, private_ws, written)], largest working set first."""
    sums = collections.defaultdict(lambda: [0, 0, 0, 0])
    for part in parts:
        for i, value in enumerate(part[2:]):
            sums[key(part)][i] += value
    return sorted(((k, *v) for k, v in sums.items()), key=lambda row: (-row[2], row[0]))


def owners(parts):
    return add_up(parts, lambda part: part.owner)


def table(parts, top):
    """The text of both tables. What is not shown is counted in one row."""
    lines = []
    for heading, rows in (("owner", owners(parts)), ("part", add_up(parts, lambda p: "%s: %s" % (p.owner, p.what)))):
        shown, rest = rows[:top], rows[top:]
        if rest:
            shown = shown + [("%d more" % len(rest), *(sum(r[i] for r in rest) for i in range(1, 5)))]
        shown = shown + [("all", *(sum(r[i] for r in rows) for i in range(1, 5)))]
        lines.append("%-72s %9s %9s %10s %9s" % (heading, "committed", "ws", "private_ws", "written"))
        lines += ["%-72s %9.2f %9.2f %10.2f %9.2f" % (r[0], *(v / MIB for v in r[1:])) for r in shown]
        lines.append("")
    return "\n".join(lines)


def kotlin_page(read, at):
    """The size of the Kotlin/Native heap page at `at`, or 0. `read(at, n)` gives bytes, or fewer at an
    end. Both kinds are known by their own arithmetic: a page of equal blocks says where its last block
    ends, and a page of any blocks is a chain of sizes that ends exactly at the page's end."""
    head = read(at, 32)
    if len(head) < 32:
        return 0
    block, end = struct.unpack_from("<II", head, 24)
    if 1 <= block <= 128:
        for size in FIXED_BLOCKS:
            if end == (size - 32) // 8 // block * block:
                return size
    cells = (NEXT_FIT - 24) // 8
    # Most memory fails at the first block, so the whole page is read only when that one is right.
    chain, cell = read(at + 32, 8), 1
    while True:
        if len(chain) < 8:
            return 0
        used, count = struct.unpack("<II", chain)
        if used > 1 or not 1 <= count <= cells - cell:
            return 0
        if cell == 1:
            page = read(at, NEXT_FIT)
        cell += count
        if cell == cells:
            return NEXT_FIT
        chain = page[24 + 8 * cell:32 + 8 * cell]


# ---- Linux

def parse_smaps(text):
    """The mappings of /proc/<pid>/smaps, sizes in bytes."""
    out = []
    for line in text.splitlines():
        m = re.match(r"^([0-9a-f]+)-([0-9a-f]+) (\S+) \S+ \S+ \d+\s*(.*)$", line)
        if m:
            out.append(dict(start=int(m.group(1), 16), end=int(m.group(2), 16), perms=m.group(3), name=m.group(4),
                            Rss=0, Private_Clean=0, Private_Dirty=0))
            continue
        m = re.match(r"^(Rss|Private_Clean|Private_Dirty):\s+(\d+) kB$", line)
        if m:
            out[-1][m.group(1)] = int(m.group(2)) * 1024
    return out


def whose(name):
    """Whose code or data a symbol is, by its name."""
    for owner, pattern in (("Kotlin", KOTLIN), ("Rust", RUST), ("Skia and its libraries", SKIA)):
        if pattern.search(name):
            return owner
    return "other symbols"


def parse_nm(text):
    """(addresses, owners) in order, from `nm -n`."""
    found = [(int(m.group(1), 16), whose(m.group(2))) for m in re.finditer(r"^([0-9a-f]+) [A-Za-z] (.*)$", text, re.M)]
    return [a for a, _ in found], [o for _, o in found]


def linux_parts(maps, program, present, kotlin, symbols):
    """The parts of a process. `present(start, end)` gives the addresses of the pages in RAM,
    `kotlin(start, end)` [(address, size)] of the Kotlin heap's pages, `symbols` is parse_nm's."""
    parts = []
    base = next((m["start"] for m in maps if m["name"] == program), 0)
    previous = None
    for i, m in enumerate(maps):
        start, end, perms, name = m["start"], m["end"], m["perms"], m["name"]
        before, previous = previous, m
        after = maps[i + 1] if i + 1 < len(maps) else None
        file = os.path.basename(name.replace(" (deleted)", ""))
        values = (end - start if "r" in perms else 0, m["Rss"], m["Private_Clean"] + m["Private_Dirty"], m["Private_Dirty"])
        if "x" in perms:
            use = "code"
        else:
            use = "data" if "w" in perms else "constants"
        # Variables that start at zero have no place in the file: the mapping right after it.
        zeroed = not name and "w" in perms and before and before["end"] == start and before["name"] == program
        if name == program or zeroed:
            owner = "program " + use
            addresses, names = symbols
            if not addresses or zeroed:
                parts.append(Part(owner, "without a symbol", *values))
                continue
            pages = collections.Counter(
                names[max(0, bisect.bisect_right(addresses, at - base) - 1)] for at in present(start, end))
            parts.append(Part(owner, "not in RAM", values[0], 0, 0, 0))
            for who, count in pages.items():
                share = count / sum(pages.values())
                parts.append(Part(owner, who, 0, *(v * share for v in values[1:])))
            continue
        if name.startswith(("/dev/shm", "/memfd:", "/SYSV", "/dev/zero")):
            parts.append(Part("shared memory", file, *values))
        elif name.startswith("/"):
            library = ".so" in file
            owner = ("graphics libraries" if GRAPHICS.search(file) else "other libraries") if library else \
                "fonts" if FONT.search(name) else "graphics libraries" if name.startswith("/dev/dri") else "other files"
            parts.append(Part(owner, "%s %s" % (file, use) if library else file, *values))
        elif name == "[heap]":
            parts.append(Part("C and Rust heap", "the first", *values))
        elif name == "[stack]":
            parts.append(Part("thread stacks", "the first thread's", *values))
        elif name.startswith("[") and not name.startswith("[anon"):
            parts.append(Part("other files", name, *values))
        elif "x" in perms:
            parts.append(Part("generated code", "", *values))
        elif start % ARENA == 0 and (end - start == ARENA or after and after["start"] == end and after["end"] == start + ARENA
                                     and after["perms"].startswith("---")):
            parts.append(Part("C and Rust heap", "an arena of a thread", *values))
        elif "w" in perms:
            held = ws = 0
            for at, size in kotlin(start, end):
                held += size
                ws += PAGE * len(present(at, at + size))
            ws = min(ws, values[1])
            if held:
                parts.append(Part("Kotlin heap", "", held, ws, ws, ws))
            rest = (values[0] - held, values[1] - ws, max(0, values[2] - ws), max(0, values[3] - ws))
            guarded = before and before["end"] == start and before["perms"].startswith("---") and before["end"] - before["start"] <= MIB
            if guarded:
                parts.append(Part("thread stacks", "a thread's", *rest))
            else:
                parts.append(Part("other private memory", size_class(end - start), *rest))
        else:
            parts.append(Part("other private memory", "read only or reserved", *values))
    return parts


def read_linux(pid):
    with open("/proc/%d/smaps" % pid) as f:
        maps = parse_smaps(f.read())
    program = os.readlink("/proc/%d/exe" % pid)
    nm = subprocess.run(["nm", "-n", "--defined-only", program], capture_output=True, text=True)
    with open("/proc/%d/pagemap" % pid, "rb", buffering=0) as pagemap, open("/proc/%d/mem" % pid, "rb", buffering=0) as memory:
        def present(start, end):
            pagemap.seek(start // PAGE * 8)
            entries = pagemap.read((end - start) // PAGE * 8)
            return [start + i * PAGE for i, (entry,) in enumerate(struct.iter_unpack("<Q", entries)) if entry >> 63]

        def kotlin(start, end):
            def read(at, n):
                memory.seek(at)
                return memory.read(min(n, end - at))
            found, skip_to = [], start
            for at in present(start, end):
                if at >= skip_to:
                    size = kotlin_page(read, at)
                    if size and at + size <= end:
                        found.append((at, size))
                        skip_to = at + size
            return found
        return linux_parts(maps, program, present, kotlin, parse_nm(nm.stdout))


# ---- Windows

Region = collections.namedtuple("Region", "kind file allocation committed ws private_ws protect")
KINDS = {0x1000000: "image", 0x40000: "mapped", 0x20000: "private"}
GUARD = 0x100
# At 0x10 of each segment of a heap: the two kinds of heap Windows has.
HEAP_SIGNATURES = (0xFFEEFFEE, 0xDDEEDDEE)


def windows_parts(regions, heap_kind):
    """The parts of a process. `heap_kind(allocation)` is "heap", "kotlin" or None, asked once for each
    private allocation."""
    allocations = collections.defaultdict(list)
    for region in regions:
        if region.kind == "private":
            allocations[region.allocation].append(region)
    parts = []
    for allocation, own in allocations.items():
        size = sum(r.committed for r in own)
        if any(r.protect & GUARD for r in own):
            owner, what = "thread stacks", "a thread's"
        elif any(r.protect & 0xF0 for r in own):
            owner, what = "generated code", ""
        else:
            owner, what = {"heap": ("C and Rust heap", "segments"), "kotlin": ("Kotlin heap", "")}.get(
                heap_kind(allocation), ("other private memory", size_class(size)))
        parts.append(Part(owner, what, size, *(sum(r[i] for r in own) for i in (4, 5, 5))))
    for r in regions:
        if r.kind == "private":
            continue
        file = os.path.basename(r.file.replace("\\", "/"))
        values = (r.committed, r.ws, r.private_ws, r.private_ws)
        if r.kind == "image":
            use = "code" if r.protect & 0xF0 else "data" if r.protect & 0x0C else "constants"
            if file.lower().endswith(".exe"):
                parts.append(Part("program " + use, file, *values))
            else:
                parts.append(Part("graphics libraries" if GRAPHICS.search(file) else "other libraries", "%s %s" % (file, use), *values))
        else:
            owner = "shared memory" if not file else "fonts" if FONT.search(r.file) else "other files"
            parts.append(Part(owner, file or "(no file)", *values))
    return parts


def read_windows(pid):
    from ctypes import wintypes as w

    class Info(ctypes.Structure):
        _fields_ = [("base", ctypes.c_void_p), ("allocation", ctypes.c_void_p), ("allocation_protect", w.DWORD),
                    ("partition", w.WORD), ("size", ctypes.c_size_t), ("state", w.DWORD), ("protect", w.DWORD),
                    ("type", w.DWORD)]

    class Page(ctypes.Structure):
        _fields_ = [("address", ctypes.c_void_p), ("flags", ctypes.c_size_t)]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = w.HANDLE
    kernel.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
    kernel.CloseHandle.argtypes = [w.HANDLE]
    kernel.VirtualQueryEx.restype = ctypes.c_size_t
    kernel.VirtualQueryEx.argtypes = [w.HANDLE, ctypes.c_void_p, ctypes.POINTER(Info), ctypes.c_size_t]
    kernel.K32QueryWorkingSetEx.argtypes = [w.HANDLE, ctypes.c_void_p, w.DWORD]
    kernel.K32GetMappedFileNameW.argtypes = [w.HANDLE, ctypes.c_void_p, w.LPWSTR, w.DWORD]
    kernel.ReadProcessMemory.argtypes = [w.HANDLE, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t,
                                         ctypes.POINTER(ctypes.c_size_t)]
    process = kernel.OpenProcess(0x0400 | 0x0010, False, pid)  # query information, read memory
    if not process:
        raise ctypes.WinError(ctypes.get_last_error())
    regions, in_ram = [], set()
    try:
        at, info = 0, Info()
        while kernel.VirtualQueryEx(process, at, ctypes.byref(info), ctypes.sizeof(info)):
            base = info.base or 0
            if info.state == 0x1000:  # committed
                ws = private_ws = 0
                count = info.size // PAGE
                for first in range(0, count, 65536):
                    n = min(65536, count - first)
                    pages = (Page * n)(*[Page(base + (first + i) * PAGE, 0) for i in range(n)])
                    if not kernel.K32QueryWorkingSetEx(process, pages, ctypes.sizeof(pages)):
                        raise ctypes.WinError(ctypes.get_last_error())
                    for i, page in enumerate(pages):
                        if page.flags & 1:  # valid: in the working set
                            ws += PAGE
                            private_ws += 0 if page.flags >> 15 & 1 else PAGE
                            if first + i == 0:
                                in_ram.add(base)
                kind = KINDS.get(info.type, "private")
                name = ctypes.create_unicode_buffer(1024)
                if kind != "private":
                    kernel.K32GetMappedFileNameW(process, base, name, 1024)
                regions.append(Region(kind, name.value, info.allocation, info.size, ws, private_ws, info.protect))
            at = base + info.size

        def read(at, n):
            buffer, got = ctypes.create_string_buffer(n), ctypes.c_size_t()
            if not kernel.ReadProcessMemory(process, at, buffer, n, ctypes.byref(got)):
                return b""
            return buffer.raw[:got.value]

        def heap_kind(allocation):
            if allocation not in in_ram:
                return None
            head = read(allocation, 32)
            if len(head) == 32 and struct.unpack_from("<I", head, 16)[0] in HEAP_SIGNATURES:
                return "heap"
            return "kotlin" if kotlin_page(read, allocation) else None
        return windows_parts(regions, heap_kind)
    finally:
        kernel.CloseHandle(process)


def read(pid):
    if sys.platform == "win32":
        return read_windows(pid)
    if sys.platform == "linux":
        return read_linux(pid)
    raise RuntimeError("Linux and Windows only")


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("pid", type=int)
    ap.add_argument("--top", type=int, default=40)
    args = ap.parse_args(argv)
    print(table(read(args.pid), args.top))
    return 0


if __name__ == "__main__":
    sys.exit(main())
