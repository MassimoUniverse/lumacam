"""Эмулятор телефона для замеров LumaCam: 60 к/с, джиттер сети, кадры с номерами.

    python tools/phone_emu.py --port 47471 --fps 60 --size 1280x720 --jitter 10 [--coded]

Использует эмулятор из старой (Python) версии LumaCam — tools/fake_droidcam.py.
"""
from __future__ import annotations

import argparse
import random
import struct
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import fake_droidcam as fd  # noqa: E402

try:
    import av
except Exception:
    av = None


class CachedScene:
    """«Плохая» картинка из старого эмулятора, заранее отрисованная — чтобы успевать 60 к/с."""

    def __init__(self, w: int, h: int, image: str | None, count: int = 48):
        self.inner = fd.Scene(w, h, image, 0.0)
        self.w, self.h = w, h
        self.frames = [self.inner.frame() for _ in range(count)]
        self.n = 0
        self.info = self.inner.info
        self.commands = self.inner.commands
        self.sent: dict[int, float] = {}

    @property
    def af_commands(self):
        return self.inner.af_commands

    def on_command(self, text: str) -> None:
        self.inner.on_command(text)

    def frame(self):
        f = self.frames[self.n % len(self.frames)]
        self.n += 1
        return f


class Phone(fd.FakeDroidCam):
    def _obs(self, conn, codec: str) -> None:
        t0, n = time.monotonic(), 0
        enc = None
        if codec != "jpg" and av is not None:
            enc = av.CodecContext.create("libx264", "w")
            enc.width, enc.height = self.scene.w, self.scene.h
            enc.pix_fmt = "yuv420p"
            enc.framerate = self.fps
            enc.gop_size = self.fps
            enc.options = {"preset": "ultrafast", "tune": "zerolatency",
                           "x264-params": "repeat-headers=1:annexb=1"}
        while self.running:
            frame = self.scene.frame()
            pts = int(n * 1_000_000 / self.fps)       # время «съёмки» — строго по сетке
            if enc is None:
                import cv2
                packets = [cv2.imencode(".jpg", frame, [cv2.IMWRITE_JPEG_QUALITY, 85])[1].tobytes()]
            else:
                vf = av.VideoFrame.from_ndarray(frame, format="bgr24")
                vf.pts = n
                packets = [bytes(p) for p in enc.encode(vf)]
            if self.jitter_ms:
                time.sleep(random.uniform(0, self.jitter_ms / 1000.0))
            for data in packets:
                conn.sendall(struct.pack(">QI", pts, len(data)) + data)
            n += 1
            self._pace(n, t0)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=47471)
    ap.add_argument("--fps", type=int, default=60)
    ap.add_argument("--size", default="1280x720")
    ap.add_argument("--jitter", type=float, default=0.0)
    ap.add_argument("--coded", action="store_true", help="кадры с номерами (замер потерь)")
    ap.add_argument("--image", default=None)
    ap.add_argument("--only", default="obs,classic,mjpeg")
    ap.add_argument("--seconds", type=float, default=0.0)
    args = ap.parse_args()
    w, h = (int(x) for x in args.size.lower().split("x"))
    scene = fd.CodedScene(w, h) if args.coded else CachedScene(w, h, args.image)
    phone = Phone(args.port, scene, set(args.only.split(",")), fps=args.fps)
    phone.jitter_ms = args.jitter
    phone.start()
    print(f"phone emulator on 127.0.0.1:{args.port} {w}x{h}@{args.fps}", flush=True)
    t0 = time.monotonic()
    try:
        while not args.seconds or time.monotonic() - t0 < args.seconds:
            time.sleep(0.2)
    except KeyboardInterrupt:
        pass
    phone.stop()
    print(f"af_commands={scene.af_commands} commands={scene.commands[-5:]}", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
