"""Насколько источник камеры в OBS отстаёт от того, что LumaCam ему отдаёт.

Ничего в OBS не меняет: берёт маленькие снимки источника через obs-websocket и одновременно
читает те же кадры из «режима телефона» LumaCam. Для каждого снимка ищется самый похожий кадр —
разница во времени и есть задержка внутри OBS (плагин + буфер источника + один кадр отрисовки).
Нужно движение в кадре: на неподвижной картинке кадры неразличимы.
"""
from __future__ import annotations

import argparse
import base64
import socket
import struct
import sys
import threading
import time
from pathlib import Path

import cv2
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
from obs_link import ObsLink  # noqa: E402

W, H = 64, 36


def feat(gray: np.ndarray) -> np.ndarray:
    v = cv2.resize(gray, (W, H), interpolation=cv2.INTER_AREA).astype(np.float32).ravel()
    v -= v.mean()
    return v / (np.linalg.norm(v) + 1e-6)


def recv_exact(s: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        part = s.recv(n - len(buf))
        if not part:
            raise ConnectionError("поток закрыт")
        buf += part
    return bytes(buf)


def reader(port: int, size: str, stop: threading.Event, out: list) -> None:
    s = socket.create_connection(("127.0.0.1", port), 3)
    s.settimeout(5)
    s.sendall(f"GET /v5/video/jpg/{size}/port/{port}/os/test/obs/31/client/251/hdr/0/nonce/1/".encode())
    while not stop.is_set():
        pts, n = struct.unpack(">QI", recv_exact(s, 12))
        data = recv_exact(s, n)
        t = time.perf_counter()
        g = cv2.imdecode(np.frombuffer(data, np.uint8), cv2.IMREAD_REDUCED_GRAYSCALE_8)
        if g is not None:
            out.append((t, pts, feat(g)))
    s.close()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=4747)
    ap.add_argument("--size", default="1920x1080")
    ap.add_argument("--source", default="DroidCam OBS")
    ap.add_argument("--seconds", type=float, default=12.0)
    ap.add_argument("--window", type=float, default=4.0, help="на сколько секунд назад искать кадр")
    args = ap.parse_args()

    frames: list = []
    stop = threading.Event()
    th = threading.Thread(target=reader, args=(args.port, args.size, stop, frames), daemon=True)
    th.start()
    shots = []
    with ObsLink() as obs:
        time.sleep(args.window + 0.5)  # накопить историю кадров
        t_end = time.perf_counter() + args.seconds
        while time.perf_counter() < t_end:
            t0 = time.perf_counter()
            r = obs.call("GetSourceScreenshot", sourceName=args.source, imageFormat="png", imageWidth=192)
            t1 = time.perf_counter()
            raw = base64.b64decode(r["imageData"].split(",", 1)[1])
            g = cv2.imdecode(np.frombuffer(raw, np.uint8), cv2.IMREAD_GRAYSCALE)
            if g is not None:
                shots.append((t0, t1, feat(g)))
            time.sleep(0.05)
    time.sleep(0.3)
    stop.set()
    if not shots or len(frames) < 30:
        print(f"мало данных: снимков {len(shots)}, кадров {len(frames)}")
        return 1
    ft = np.array([f[0] for f in frames])
    fv = np.stack([f[2] for f in frames])
    span = ft[-1] - ft[0]
    print(f"кадров из LumaCam: {len(frames)} за {span:.1f} с ({len(frames) / span:.1f} к/с), снимков OBS: {len(shots)}, запрос снимка в среднем {np.mean([b - a for a, b, _ in shots]) * 1000:.0f} мс")
    lags, sharp = [], []
    for t0, t1, v in shots:
        lo = np.searchsorted(ft, t0 - args.window)
        hi = np.searchsorted(ft, t1)
        if hi - lo < 20:
            continue
        d = 1.0 - fv[lo:hi] @ v
        k = int(np.argmin(d))
        # насколько найденный кадр лучше «типичного» в окне: чем больше, тем увереннее
        sharp.append(float(np.median(d) / (d[k] + 1e-9)))
        lags.append(((t0 + t1) / 2 - ft[lo + k]) * 1000)
    lags = np.array(lags)
    sharp = np.array(sharp)
    print(f"уверенность совпадений: медиана {np.median(sharp):.1f} (1 = кадры неразличимы, нет движения)")
    # снимок годится, только если найденный кадр заметно ближе остальных — иначе в кадре ничего не двигалось
    good = sharp > 3.0
    if good.sum() < max(10, len(sharp) // 5):
        print(f"в кадре почти нет движения (годных снимков {int(good.sum())} из {len(sharp)}) — задержку по такой картинке не измерить")
        return 2
    for name, x in (("все снимки", lags), ("уверенные", lags[good])):
        if len(x):
            p = np.percentile(x, [10, 50, 90])
            print(f"задержка в OBS, {name}: медиана {p[1]:.0f} мс (10–90 %: {p[0]:.0f}–{p[2]:.0f} мс), n={len(x)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
