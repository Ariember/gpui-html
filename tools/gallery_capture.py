"""Capture only the gallery window supplied by gallery-visual.ps1 and compare its first viewport."""

import argparse
import ctypes as ct
from ctypes import wintypes as wt
from hashlib import sha256
from io import BytesIO
import json
from pathlib import Path

import numpy as np
from PIL import Image
from playwright.sync_api import sync_playwright


class BitmapInfo(ct.Structure):
    _fields_ = [
        ("size", wt.DWORD), ("width", wt.LONG), ("height", wt.LONG),
        ("planes", wt.WORD), ("depth", wt.WORD), ("unused", wt.DWORD * 6),
    ]


def capture(pid, window, width, height):
    user = ct.WinDLL("user32", use_last_error=True)
    gdi = ct.WinDLL("gdi32", use_last_error=True)
    for fn in (gdi.CreateCompatibleDC, gdi.CreateDIBSection, gdi.SelectObject):
        fn.restype = wt.HANDLE
    if not user.SetThreadDpiAwarenessContext(ct.c_void_p(-4)):  # per-monitor V2
        raise ct.WinError(ct.get_last_error())
    hwnd = wt.HWND(window)
    owner = wt.DWORD()
    user.GetWindowThreadProcessId(hwnd, ct.byref(owner))
    if owner.value != pid or not user.IsWindowVisible(hwnd) or user.IsIconic(hwnd):
        raise RuntimeError("Gallery PID/window mismatch or window minimized")
    bounds = wt.RECT()
    if not user.GetClientRect(hwnd, ct.byref(bounds)):
        raise ct.WinError(ct.get_last_error())
    if (bounds.right, bounds.bottom) != (width, height):
        raise RuntimeError("Client area does not match the physical preview; refusing to crop")
    if not 0 < width * height <= 16_000_000:
        raise ValueError("Invalid gallery size")
    # A memory DC with a top-down 32-bit DIB. No desktop DC or screen copy.
    dc = wt.HANDLE(gdi.CreateCompatibleDC(None))
    if not dc:
        raise ct.WinError(ct.get_last_error())
    try:
        header = BitmapInfo(ct.sizeof(BitmapInfo), width, -height, 1, 32)
        data = ct.c_void_p()
        bitmap = wt.HANDLE(gdi.CreateDIBSection(dc, ct.byref(header), 0, ct.byref(data), None, 0))
        if not bitmap:
            raise ct.WinError(ct.get_last_error())
        try:
            old = wt.HANDLE(gdi.SelectObject(dc, bitmap))
            if not old:
                raise ct.WinError(ct.get_last_error())
            try:
                # PW_CLIENTONLY | PW_RENDERFULLCONTENT. Never fall back to a desktop screenshot.
                if not user.PrintWindow(hwnd, dc, 3):
                    raise ct.WinError(ct.get_last_error())
                pixels = ct.string_at(data, width * height * 4)
                return Image.frombytes("RGB", (width, height), pixels, "raw", "BGRX")
            finally:
                gdi.SelectObject(dc, old)
        finally:
            gdi.DeleteObject(bitmap)
    finally:
        gdi.DeleteDC(dc)


def reference(html, out, size, scale):
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(headless=True)
        try:
            page = browser.new_page(
                viewport={"width": size[0], "height": size[1]},
                device_scale_factor=scale, color_scheme="light", locale="zh-CN",
                offline=True, java_script_enabled=False, service_workers="block",
            )
            page.goto(html.resolve().as_uri(), wait_until="load")
            if page.locator('link[rel="stylesheet"]').count() and not page.evaluate(
                "Array.from(document.querySelectorAll('link[rel=stylesheet]')).every(el => !!el.sheet)"
            ):
                raise RuntimeError("Chromium could not load a fixture stylesheet")
            page.evaluate("document.fonts.ready.then(() => true)")
            png = page.screenshot(path=out / "chromium.png", scale="device")
            return Image.open(BytesIO(png)), browser.version
        finally:
            browser.close()


def compare(args):
    size = (args.width, args.height)
    scale = args.scale_milli / 1000
    css_size = tuple(round(side / scale) for side in size)
    native = capture(args.pid, args.hwnd, *size)
    native.save(args.out / "gallery.png")
    chromium, version = reference(args.html, args.out, css_size, scale)
    if chromium.size != size or chromium.mode not in ("RGB", "RGBA"):
        raise RuntimeError(f"Unexpected Chromium output: {chromium.size} {chromium.mode}")
    if any(all(low == high for low, high in image.getextrema()[:3]) for image in (native, chromium)):
        raise RuntimeError("Uniform capture; check GPU and PrintWindow support")
    delta = np.abs(np.asarray(native, dtype=np.int16) - np.asarray(chromium)[:, :, :3])
    return {
        "entry": args.html.as_posix(), "html_sha256": sha256(args.html.read_bytes()).hexdigest(),
        "directory": args.out.name,
        "physical_px": size, "viewport_css_px": css_size, "device_scale_milli": args.scale_milli,
        "chromium_version": version,
        "gallery_sha256": sha256((args.out / "gallery.png").read_bytes()).hexdigest(),
        "chromium_sha256": sha256((args.out / "chromium.png").read_bytes()).hexdigest(),
        "pixels": args.width * args.height,
        "changed_pixels": int(np.count_nonzero(np.any(delta, axis=2))),
        "mean_absolute_rgb_error_255": float(delta.mean()),
        "max_channel_error_255": int(delta.max()),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("html", type=Path)
    parser.add_argument("out", type=Path)
    for field in ("pid", "hwnd", "width", "height", "scale_milli"):
        parser.add_argument(field, type=int)
    print(json.dumps(compare(parser.parse_args())))
