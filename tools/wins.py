"""Окна процесса: показать список или вежливо попросить закрыться (WM_CLOSE).

    python tools/wins.py <pid>                  список окон верхнего уровня
    python tools/wins.py <pid> close <часть заголовка>
"""
import ctypes
import sys
from ctypes import wintypes

user32 = ctypes.windll.user32
WM_CLOSE = 0x0010


def windows(pid: int):
    out = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def cb(hwnd, _):
        p = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(p))
        if p.value == pid:
            title = ctypes.create_unicode_buffer(512)
            user32.GetWindowTextW(hwnd, title, 512)
            cls = ctypes.create_unicode_buffer(256)
            user32.GetClassNameW(hwnd, cls, 256)
            out.append((hwnd, bool(user32.IsWindowVisible(hwnd)), title.value, cls.value))
        return True

    user32.EnumWindows(cb, 0)
    return out


def main() -> int:
    pid = int(sys.argv[1])
    ws = windows(pid)
    if len(sys.argv) >= 4 and sys.argv[2] == "close":
        needle = sys.argv[3].lower()
        n = 0
        for hwnd, vis, title, cls in ws:
            if needle in title.lower() and title:
                user32.PostMessageW(hwnd, WM_CLOSE, 0, 0)
                print(f"WM_CLOSE -> {title!r} (visible={vis})")
                n += 1
        return 0 if n else 1
    for hwnd, vis, title, cls in ws:
        if title:
            print(f"{'vis' if vis else 'hid'} {title!r} [{cls}]")
    return 0


if __name__ == "__main__":
    sys.exit(main())
