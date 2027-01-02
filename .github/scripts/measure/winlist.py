"""The top-level windows of a set of Windows processes, hidden ones too (SPEC NFR-L1). It only reads.

A window holds surfaces of its own size, so a hidden window or one larger than thought is part of
what an application costs, and a memory number without the window's size in pixels says little.
"""
import ctypes


def show(window):
    return "window process=%(pid)d class=%(cls)s title=%(title)r visible=%(visible)s px=%(width)dx%(height)d dpi=%(dpi)d" % dict(
        window, visible="yes" if window["visible"] else "no")


def read(pids):
    """[{pid, cls, title, visible, width, height, dpi}] of the windows of `pids`, the client area in real pixels."""
    from ctypes import wintypes as w
    user = ctypes.WinDLL("user32", use_last_error=True)
    callback = ctypes.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    user.SetThreadDpiAwarenessContext.restype = ctypes.c_void_p
    user.SetThreadDpiAwarenessContext.argtypes = [ctypes.c_void_p]
    user.GetDpiForWindow.argtypes = [w.HWND]
    user.EnumWindows.argtypes = [callback, w.LPARAM]
    user.GetWindowThreadProcessId.argtypes = [w.HWND, ctypes.POINTER(w.DWORD)]
    user.GetClientRect.argtypes = [w.HWND, ctypes.POINTER(w.RECT)]
    user.GetClassNameW.argtypes = user.GetWindowTextW.argtypes = [w.HWND, w.LPWSTR, ctypes.c_int]
    user.IsWindowVisible.argtypes = [w.HWND]
    found = []

    def one(handle, _):
        pid, area = w.DWORD(), w.RECT()
        user.GetWindowThreadProcessId(handle, ctypes.byref(pid))
        if pid.value in pids:
            cls, title = ctypes.create_unicode_buffer(256), ctypes.create_unicode_buffer(256)
            user.GetClassNameW(handle, cls, 256)
            user.GetWindowTextW(handle, title, 256)
            user.GetClientRect(handle, ctypes.byref(area))
            found.append(dict(pid=pid.value, cls=cls.value, title=title.value, visible=bool(user.IsWindowVisible(handle)),
                              width=area.right, height=area.bottom, dpi=user.GetDpiForWindow(handle)))
        return True

    # Per monitor, version 2: without it Windows answers in pixels scaled for this script.
    before = user.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4))
    try:
        if not user.EnumWindows(callback(one), 0):
            raise ctypes.WinError(ctypes.get_last_error())
    finally:
        if before:
            user.SetThreadDpiAwarenessContext(before)
    return found
