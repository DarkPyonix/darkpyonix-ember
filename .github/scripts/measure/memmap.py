#!/usr/bin/env python3
"""What the memory of one Windows process is made of (SPEC NFR-L1). It only reads.

Walks the process's address space (VirtualQueryEx) and asks for the state of every committed page
(QueryWorkingSetEx). Prints, largest working set first, in MiB:

  kind  what  committed  ws  private_ws

  image    pages of an exe or DLL, by module: code, data and the graphics driver's libraries
  mapped   pages of a mapped file, by file; `(no file)` is memory shared between processes, where
           the textures and back buffers a driver shares can be
  private  heaps, stacks and what a garbage collector or a driver reserved for this process, by the
           size of its allocation, because Windows keeps no name for them

Usage: memmap.py <pid> [--top 40]
"""
import argparse
import collections
import ctypes
import os
import sys

PAGE = 4096
MIB = 1048576
KINDS = {0x1000000: "image", 0x40000: "mapped", 0x20000: "private"}


def size_class(size):
    """A name for a private allocation's size: the power of two it is below."""
    limit = 64 * 1024
    while size > limit:
        limit *= 2
    return "allocations to %s" % ("%d KiB" % (limit // 1024) if limit < MIB else "%d MiB" % (limit // MIB))


def group(regions):
    """[(kind, what, committed, ws, private_ws)] in bytes, from (kind, file, allocation, committed, ws,
    private_ws) per region. A private allocation is named by the size of all its committed regions."""
    sizes = collections.Counter()
    for kind, _, allocation, committed, _, _ in regions:
        if kind == "private":
            sizes[allocation] += committed
    sums = collections.defaultdict(lambda: [0, 0, 0])
    for kind, file, allocation, *values in regions:
        what = size_class(sizes[allocation]) if kind == "private" else (os.path.basename(file.replace("\\", "/")) or "(no file)")
        for i, v in enumerate(values):
            sums[kind, what][i] += v
    return sorted(((k, w, *v) for (k, w), v in sums.items()), key=lambda row: -row[3])


def table(rows, top):
    lines = ["kind what committed ws private_ws (MiB)"]
    shown = rows[:top]
    rest = rows[top:]
    if rest:
        shown = shown + [("other", "%d more" % len(rest), *(sum(r[i] for r in rest) for i in (2, 3, 4)))]
    shown = shown + [("all", "", *(sum(r[i] for r in rows) for i in (2, 3, 4)))]
    lines += ["%-8s %-40s %8.2f %8.2f %8.2f" % (k, w, c / MIB, ws / MIB, p / MIB) for k, w, c, ws, p in shown]
    return "\n".join(lines)


def read(pid):
    from ctypes import wintypes as w

    class Region(ctypes.Structure):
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
    kernel.VirtualQueryEx.argtypes = [w.HANDLE, ctypes.c_void_p, ctypes.POINTER(Region), ctypes.c_size_t]
    kernel.K32QueryWorkingSetEx.argtypes = [w.HANDLE, ctypes.c_void_p, w.DWORD]
    kernel.K32GetMappedFileNameW.argtypes = [w.HANDLE, ctypes.c_void_p, w.LPWSTR, w.DWORD]
    process = kernel.OpenProcess(0x0400 | 0x0010, False, pid)  # query information, read memory
    if not process:
        raise ctypes.WinError(ctypes.get_last_error())
    regions = []
    try:
        at, region = 0, Region()
        while kernel.VirtualQueryEx(process, at, ctypes.byref(region), ctypes.sizeof(region)):
            base = region.base or 0
            if region.state == 0x1000:  # committed
                ws = private_ws = 0
                count = region.size // PAGE
                for first in range(0, count, 65536):
                    n = min(65536, count - first)
                    pages = (Page * n)(*[Page(base + (first + i) * PAGE, 0) for i in range(n)])
                    if not kernel.K32QueryWorkingSetEx(process, pages, ctypes.sizeof(pages)):
                        raise ctypes.WinError(ctypes.get_last_error())
                    for page in pages:
                        if page.flags & 1:  # valid: in the working set
                            ws += PAGE
                            private_ws += 0 if page.flags >> 15 & 1 else PAGE
                kind = KINDS.get(region.type, "private")
                name = ctypes.create_unicode_buffer(1024)
                if kind != "private":
                    kernel.K32GetMappedFileNameW(process, base, name, 1024)
                regions.append((kind, name.value, region.allocation, region.size, ws, private_ws))
            at = base + region.size
    finally:
        kernel.CloseHandle(process)
    return regions


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("pid", type=int)
    ap.add_argument("--top", type=int, default=40)
    args = ap.parse_args(argv)
    if sys.platform != "win32":
        ap.error("Windows only")
    print(table(group(read(args.pid)), args.top))
    return 0


if __name__ == "__main__":
    sys.exit(main())
