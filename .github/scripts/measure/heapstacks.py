#!/usr/bin/env python3
"""Who allocated the C and Rust heap of a Windows program (SPEC NFR-L1). It only reads.

Starts the program on its main screen with Windows' own allocation stacks on, waits, and asks UMDH
(Debugging Tools for Windows) for every allocation that is still held. The stacks cost memory of
their own, so the memory of this run is never a result of NFR-L1: only the sizes asked for count.

Writes to --out: `heap.txt`, UMDH's answer as it is, and `modules.txt`, where each module lies.

Usage: heapstacks.py --app <program.exe> --out <folder> [--wait 30]. Needs an administrator, because
Windows keeps the setting in the registry; it is taken away again at the end.
"""
import argparse
import ctypes
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
UMDH = r"C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\umdh.exe"
OPTIONS = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options"
STACKS = 0x1000  # FLG_USER_STACK_TRACE_DB


def modules(pid):
    """[(base, size, path)] of the modules of `pid`."""
    from ctypes import wintypes as w

    class Info(ctypes.Structure):
        _fields_ = [("base", ctypes.c_void_p), ("size", w.DWORD), ("entry", ctypes.c_void_p)]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = w.HANDLE
    kernel.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
    kernel.CloseHandle.argtypes = [w.HANDLE]
    kernel.K32EnumProcessModulesEx.argtypes = [w.HANDLE, ctypes.c_void_p, w.DWORD, ctypes.POINTER(w.DWORD), w.DWORD]
    kernel.K32GetModuleInformation.argtypes = [w.HANDLE, w.HMODULE, ctypes.POINTER(Info), w.DWORD]
    kernel.K32GetModuleFileNameExW.argtypes = [w.HANDLE, w.HMODULE, w.LPWSTR, w.DWORD]
    process = kernel.OpenProcess(0x0400 | 0x0010, False, pid)  # query information, read memory
    if not process:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        handles, needed = (w.HMODULE * 2048)(), w.DWORD()
        if not kernel.K32EnumProcessModulesEx(process, handles, ctypes.sizeof(handles), ctypes.byref(needed), 3):
            raise ctypes.WinError(ctypes.get_last_error())
        out = []
        for handle in handles[:needed.value // ctypes.sizeof(w.HMODULE)]:
            info, path = Info(), ctypes.create_unicode_buffer(1024)
            kernel.K32GetModuleInformation(process, handle, ctypes.byref(info), ctypes.sizeof(info))
            kernel.K32GetModuleFileNameExW(process, handle, path, 1024)
            out.append((info.base, info.size, path.value))
        return sorted(out)
    finally:
        kernel.CloseHandle(process)


def main(argv=None):
    import winreg
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--app", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--wait", type=float, default=30.0, help="seconds after the first frame")
    args = ap.parse_args(argv)
    spec = importlib.util.spec_from_file_location("nfr_l1", os.path.join(HERE, "nfr-l1.py"))
    nfr = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(nfr)
    os.makedirs(args.out, exist_ok=True)
    root = tempfile.mkdtemp(prefix="heapstacks-")
    key = OPTIONS + "\\" + os.path.basename(args.app)
    log_path, proc = os.path.join(root, "app.log"), None
    with winreg.CreateKeyEx(winreg.HKEY_LOCAL_MACHINE, key) as k:
        winreg.SetValueEx(k, "GlobalFlag", 0, winreg.REG_DWORD, STACKS)
        winreg.SetValueEx(k, "StackTraceDatabaseSizeInMb", 0, winreg.REG_DWORD, 256)
    try:
        env = dict(os.environ, EMBER_SERVER_URL="http://127.0.0.1:%d" % nfr.free_port(), EMBER_SERVER_TOKEN="",
                   EMBER_DATA_DIR=os.path.join(root, "data"), EMBER_KEYSTORE="file")
        os.makedirs(env["EMBER_DATA_DIR"])
        with open(log_path, "wb") as log:
            started = time.monotonic()
            proc = subprocess.Popen([args.app], env=env, stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
            nfr.wait_first_frame(proc, log_path, started, 120)
            time.sleep(args.wait)
            with open(os.path.join(args.out, "modules.txt"), "w", encoding="utf-8") as f:
                for base, size, path in modules(proc.pid):
                    f.write("%x %x %s\n" % (base, size, os.path.basename(path)))
            # UMDH finds Windows' own table of stacks through the symbols of ntdll.
            symbols = "srv*%s*https://msdl.microsoft.com/download/symbols" % os.path.join(root, "symbols")
            heap = os.path.join(args.out, "heap.txt")
            done = subprocess.run([UMDH, "-p:%d" % proc.pid, "-f:" + heap], env=dict(os.environ, _NT_SYMBOL_PATH=symbols),
                                  capture_output=True, text=True, errors="replace", timeout=600)
            print(done.stdout[-3000:], done.stderr[-3000:])
            size = os.path.getsize(heap) if os.path.exists(heap) else 0
            print("heapstacks app=%s exit=%d bytes=%d" % (os.path.basename(args.app), done.returncode, size))
            return 1 if done.returncode or size < 10000 else 0
    finally:
        if proc:
            nfr.stop(proc)
        winreg.DeleteKey(winreg.HKEY_LOCAL_MACHINE, key)
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
