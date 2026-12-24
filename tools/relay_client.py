"""Клиент «режима телефона» LumaCam — проверяет, что LumaCam отвечает как приложение DroidCam.

    python tools/relay_client.py --port 4747 --proto obs --size 1920x1080 --seconds 5 [--save кадр.jpg]
"""
from __future__ import annotations

import argparse
import socket
import struct
import sys
import time


def recv_exact(s: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = s.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("соединение закрыто")
        buf += chunk
    return bytes(buf)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=4747)
    ap.add_argument("--proto", default="obs", choices=["obs", "classic", "mjpeg"])
    ap.add_argument("--size", default="1280x720")
    ap.add_argument("--seconds", type=float, default=5.0)
    ap.add_argument("--save", default="")
    args = ap.parse_args()
    s = socket.create_connection(("127.0.0.1", args.port), 3)
    s.settimeout(5)
    frames, nbytes, first, pts_list = 0, 0, None, []
    t0 = time.perf_counter()
    arrivals = []
    if args.proto == "obs":
        s.sendall(f"GET /v5/video/jpg/{args.size}/port/{args.port}/os/test/obs/31/client/251/hdr/0/nonce/1/".encode())
        while time.perf_counter() - t0 < args.seconds:
            pts, n = struct.unpack(">QI", recv_exact(s, 12))
            data = recv_exact(s, n)
            first = first or data
            frames += 1
            nbytes += n
            pts_list.append(pts)
            arrivals.append(time.perf_counter())
    elif args.proto == "classic":
        s.sendall(f"CMD /v3/video/jpg/{args.size}".encode())
        w, h = struct.unpack(">HH", recv_exact(s, 9)[:4])
        print(f"заголовок: {w}x{h}")
        while time.perf_counter() - t0 < args.seconds:
            n = struct.unpack("<I", recv_exact(s, 4))[0]
            data = recv_exact(s, n)
            first = first or data
            frames += 1
            nbytes += n
            arrivals.append(time.perf_counter())
    else:
        s.sendall(b"GET /video HTTP/1.1\r\nHost: x\r\n\r\n")
        buf = b""
        while time.perf_counter() - t0 < args.seconds:
            buf += s.recv(65536)
            while True:
                a = buf.find(b"\xff\xd8")
                b = buf.find(b"\xff\xd9", a + 2) if a >= 0 else -1
                if a < 0 or b < 0:
                    break
                first = first or buf[a:b + 2]
                frames += 1
                nbytes += b + 2 - a
                arrivals.append(time.perf_counter())
                buf = buf[b + 2:]
    dt = time.perf_counter() - t0
    size = "?"
    if first:
        import cv2
        import numpy as np
        img = cv2.imdecode(np.frombuffer(first, np.uint8), cv2.IMREAD_COLOR)
        if img is not None:
            size = f"{img.shape[1]}x{img.shape[0]} mean={img.mean():.0f}"
        if args.save:
            open(args.save, "wb").write(first)
    gaps = [b - a for a, b in zip(arrivals, arrivals[1:])]
    mean = sum(gaps) / len(gaps) if gaps else 0
    dev = (sum((g - mean) ** 2 for g in gaps) / len(gaps)) ** 0.5 if gaps else 0
    mono = all(b > a for a, b in zip(pts_list, pts_list[1:]))
    print(f"{args.proto}: {frames} кадров, {frames / dt:.1f} к/с, {nbytes / max(frames, 1) / 1024:.0f} КБ/кадр, "
          f"кадр {size}, интервал {mean * 1000:.2f}±{dev * 1000:.2f} мс"
          + (f", метки времени {'по порядку' if mono else 'НЕ по порядку'}" if pts_list else ""))
    return 0 if frames else 1


if __name__ == "__main__":
    sys.exit(main())
