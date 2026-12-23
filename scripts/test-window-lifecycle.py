"""Windows E2E probe for the native caption, single UI host and last-window exit."""
import argparse
import ctypes as ct
from ctypes import wintypes as wt
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
user = ct.WinDLL("user32", use_last_error=True)
# ClientToScreen and GetClientRect must use the same physical pixels as GPUI.
user.SetThreadDpiAwarenessContext.argtypes = [wt.HANDLE]
user.SetThreadDpiAwarenessContext.restype = wt.HANDLE
if not user.SetThreadDpiAwarenessContext(-4):  # PER_MONITOR_AWARE_V2
    raise ct.WinError(ct.get_last_error())
enum_cb = ct.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
user.EnumWindows.argtypes = [enum_cb, wt.LPARAM]
user.GetWindowThreadProcessId.argtypes = [wt.HWND, ct.POINTER(wt.DWORD)]
user.GetWindowTextW.argtypes = [wt.HWND, wt.LPWSTR, ct.c_int]
user.GetClientRect.argtypes = [wt.HWND, ct.POINTER(wt.RECT)]
user.ClientToScreen.argtypes = [wt.HWND, ct.POINTER(wt.POINT)]
user.GetDpiForWindow.argtypes = [wt.HWND]
user.IsZoomed.argtypes = [wt.HWND]
user.IsIconic.argtypes = [wt.HWND]
user.IsWindowVisible.argtypes = [wt.HWND]
user.PostMessageW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM]
user.SendMessageTimeoutW.argtypes = [
    wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM, wt.UINT, wt.UINT, ct.POINTER(ct.c_size_t)
]


def windows(pid):
    found = set()

    @enum_cb
    def collect(hwnd, _):
        owner = wt.DWORD()
        user.GetWindowThreadProcessId(hwnd, ct.byref(owner))
        if owner.value == pid:
            title = ct.create_unicode_buffer(128)
            user.GetWindowTextW(hwnd, title, len(title))
            if title.value == "ForgeDesk":
                found.add(hwnd)
        return True

    user.EnumWindows(collect, 0)
    return found


def post(hwnd, message, wparam=0, lparam=0):
    if not user.PostMessageW(hwnd, message, wparam, lparam):
        raise ct.WinError(ct.get_last_error())


def caption_point(hwnd, right):
    rect = wt.RECT()
    if not user.GetClientRect(hwnd, ct.byref(rect)):
        raise ct.WinError(ct.get_last_error())
    scale = user.GetDpiForWindow(hwnd) / 96
    point = wt.POINT(rect.right - round(right * scale), round(25 * scale))
    if not user.ClientToScreen(hwnd, ct.byref(point)):
        raise ct.WinError(ct.get_last_error())
    return (point.y << 16) | (point.x & 65535)


def caption_hit(hwnd, right, expected):
    # GPUI resolves WM_NCHITTEST against the most recent pointer hitboxes.
    # Send events only to this test HWND, never move the system pointer.
    hit = ct.c_size_t()
    for attempt in range(30):
        # Caption traffic is WM_NCMOUSEMOVE with screen coordinates. GPUI
        # suppresses repeated client WM_MOUSEMOVE messages with identical points.
        if attempt:
            time.sleep(0.05)
        # Initial placement can change after the window becomes visible.
        screen = caption_point(hwnd, right)
        if not user.SendMessageTimeoutW(hwnd, 0xA0, 0, screen, 2, 1000, ct.byref(hit)):
            continue
        if user.SendMessageTimeoutW(hwnd, 0x84, 0, screen, 2, 1000, ct.byref(hit)) and hit.value == expected:
            return screen
    raise RuntimeError(f"expected hit {expected} at {right} DIP from right, got {hit.value}")


def caption_click(hwnd, right, expected):
    screen = caption_hit(hwnd, right, expected)
    post(hwnd, 0xA1, expected, screen)
    post(hwnd, 0xA2, expected, screen)


def client_click(hwnd, right):
    """Fast client-area path: do not prime the previous non-client hit test."""
    rect = wt.RECT()
    if not user.GetClientRect(hwnd, ct.byref(rect)):
        raise ct.WinError(ct.get_last_error())
    scale = user.GetDpiForWindow(hwnd) / 96
    position = (round(25 * scale) << 16) | (rect.right - round(right * scale))
    post(hwnd, 0x200, 0, position)
    post(hwnd, 0x201, 1, position)
    post(hwnd, 0x202, 0, position)


def exercise_caption(hwnd):
    def wait_state(query, wanted):
        for _ in range(1500):
            if bool(query(hwnd)) == wanted:
                return
            time.sleep(0.002)
        raise RuntimeError(f"{query.__name__} did not reach {wanted}")

    zoomed = bool(user.IsZoomed(hwnd))
    # Check the outer and inner edges as well as the glyphs, without clicking
    # adjacent controls. 8/38 DIP also leave room for DPI rounding.
    for i, hit in enumerate((20, 9, 8)):
        for offset in (8, 23, 38):
            caption_hit(hwnd, i * 46 + offset, hit)
    caption_click(hwnd, 46 + 8, 9)
    wait_state(user.IsZoomed, not zoomed)
    caption_click(hwnd, 46 + 38, 9)
    wait_state(user.IsZoomed, zoomed)
    caption_click(hwnd, 92 + 38, 8)
    wait_state(user.IsIconic, True)
    post(hwnd, 0x112, 0xF120)  # WM_SYSCOMMAND, SC_RESTORE
    wait_state(user.IsIconic, False)
    for right, query, wanted in ((69, user.IsZoomed, not zoomed),
                                 (69, user.IsZoomed, zoomed),
                                 (115, user.IsIconic, True)):
        time.sleep(0.3)  # settle the previous Windows transition
        start = time.perf_counter()
        client_click(hwnd, right)
        wait_state(query, wanted)
        print(f"Client {query.__name__}={wanted}: {(time.perf_counter()-start)*1000:.0f} ms")
    post(hwnd, 0x112, 0xF120)
    wait_state(user.IsIconic, False)
    # Cross directly from a neighbour without delivering a move at the new
    # location. Windows may still return the previous button for the press.
    time.sleep(0.3)
    for previous, expected, wanted in ((115, 8, not zoomed), (23, 20, zoomed)):
        caption_hit(hwnd, previous, expected)
        screen = caption_point(hwnd, 69)
        hit = ct.c_size_t()
        if not user.SendMessageTimeoutW(hwnd, 0x84, 0, screen, 2, 1000, ct.byref(hit)):
            raise ct.WinError(ct.get_last_error())
        post(hwnd, 0xA1, hit.value, screen)
        post(hwnd, 0xA2, 9, screen)
        wait_state(user.IsZoomed, wanted)
        time.sleep(0.09)
    for wanted in (not zoomed, zoomed, not zoomed, zoomed):
        client_click(hwnd, 69)
        wait_state(user.IsZoomed, wanted)
        time.sleep(0.08)
    if user.IsIconic(hwnd) or not user.IsWindowVisible(hwnd):
        raise RuntimeError("rapid caption clicks affected the wrong control")
    print("Caption hit zones, cross-button clicks, repeated zoom and minimize passed.")


def test_binary(profile):
    result = sp.run(
        ["cargo", "test", "--locked", "--profile", profile, "--no-run", "--features", "ui-tests,dev-reload",
         "--message-format=json"],
        cwd=ROOT, check=True, stdout=sp.PIPE, text=True, encoding="utf-8",
    )
    for line in result.stdout.splitlines():
        item = json.loads(line)
        if item.get("executable") and item["target"]["name"] == "forge-desk" and item["profile"]["test"]:
            return item["executable"]
    raise RuntimeError("missing desktop test binary")


def exercise(binary, root, close_last_by_caption):
    def start(project):
        folder = root / project
        folder.mkdir(exist_ok=True)
        env = dict(os.environ, FORGEDESK_PROBE_ROOT=str(root), FORGEDESK_PROBE_PROJECT=str(folder))
        return sp.Popen([binary, "--exact", "tests::native_desktop_host", "--nocapture"],
                        env=env, cwd=ROOT, creationflags=sp.CREATE_NO_WINDOW)

    host = start("one")

    def await_count(count):
        for _ in range(200):
            if host.poll() is not None:
                raise RuntimeError(f"host exited early with {host.returncode}")
            found = windows(host.pid)
            if len(found) == count:
                return found
            time.sleep(0.05)
        raise RuntimeError(f"expected {count} windows, found {len(found)}")

    try:
        first, = await_count(1)
        exercise_caption(first)
        for project in ("one", "two"):
            other = start(project)
            try:
                if other.wait(timeout=12) != 0:
                    raise RuntimeError("launch handoff failed")
            finally:
                if other.poll() is None:
                    other.kill()
                    other.wait()
        second, = await_count(2) - {first}
        if close_last_by_caption:
            time.sleep(0.35)
            client_click(second, 23)
        else:
            caption_click(second, 8, 20)
        if await_count(1) != {first}:
            raise RuntimeError("wrong window closed")
        print("Second desk closed, original host retained.")
        if close_last_by_caption:
            caption_click(first, 38, 20)
        else:
            post(first, 0x10)  # WM_CLOSE
        start = time.perf_counter()
        for _ in range(1000):
            if not user.IsWindowVisible(first):
                break
            time.sleep(0.002)
        print(f"Close to hidden: {(time.perf_counter()-start)*1000:.0f} ms")
        if host.wait(timeout=10) != 0:
            raise RuntimeError("nonzero host exit")
        if (root / "sessions.desktop.link").exists():
            raise RuntimeError("desktop endpoint left behind")
        print("Last window closed via", "caption" if close_last_by_caption else "WM_CLOSE", "and endpoint released.")
    finally:
        if host.poll() is None:
            for hwnd in windows(host.pid):
                post(hwnd, 0x10)
            try:
                host.wait(timeout=4)
            except sp.TimeoutExpired:
                host.kill()
                host.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", default="test", choices=["test", "release", "compact"])
    exe = test_binary(parser.parse_args().profile)
    with tempfile.TemporaryDirectory(prefix="forge-window-test-") as temp:
        exercise(exe, Path(temp), False)
        exercise(exe, Path(temp), True)
