"""Эмулятор приложения DroidCam для тестов без телефона.

    python tools/fake_droidcam.py --port 4747 [--only obs,classic,mjpeg] [--image face.jpg]

Отдаёт нарочно «плохую» картинку (темно, жёлтый оттенок, шум), а через несколько
секунд «теряет фокус» — до тех пор, пока клиент не пришлёт команду автофокуса.
"""
from __future__ import annotations

import argparse
import json
import socket
import struct
import threading
import time

import cv2
import numpy as np

try:
    import av
except Exception:
    av = None

NO_PTS = 0xFFFFFFFFFFFFFFFF


class Scene:
    def __init__(self, w: int, h: int, image: str | None = None, defocus_after: float = 0.0):
        self.w, self.h = w, h
        self.t0 = time.monotonic()
        self.defocus_after = defocus_after
        self.blurred = False
        self.af_commands = 0
        self.torch = False
        self.commands: list[str] = []
        self.info = {"active": 1, "focusMode": 0, "mfValue": 0.6, "mfMin": 0.0, "mfMax": 1.0,
                     "wbMode": 0, "wbValue": 4000.0, "wbLock": 0, "wbMin": 2000.0,
                     "wbMax": 8000.0, "zmValue": 1.0, "zmMin": 1.0, "zmMax": 6.0,
                     "evValue": 0.0, "evMin": -8.0, "evMax": 8.0, "aeLock": 0, "led_on": 0}
        self.photo = None
        if image:
            pic = cv2.imdecode(np.fromfile(image, dtype=np.uint8), cv2.IMREAD_COLOR)
            if pic is not None:
                k = (h * 0.62) / pic.shape[0]
                self.photo = cv2.resize(pic, None, fx=k, fy=k, interpolation=cv2.INTER_AREA)
        ys = np.linspace(0, 1, h, dtype=np.float32)[:, None]
        xs = np.linspace(0, 1, w, dtype=np.float32)[None, :]
        wall = 150 + 50 * xs - 30 * ys
        self.bg = cv2.merge([wall, wall, wall]).astype(np.uint8)
        colors = [(40, 40, 200), (40, 180, 40), (200, 60, 40), (30, 200, 220),
                  (200, 60, 200), (235, 235, 235), (128, 128, 128), (25, 25, 25)]
        for i, c in enumerate(colors):
            x = 40 + i * (w - 80) // len(colors)
            cv2.rectangle(self.bg, (x, h - 140), (x + (w - 80) // len(colors) - 12, h - 50), c, -1)
        cv2.putText(self.bg, "LumaCam test stream", (40, 70), cv2.FONT_HERSHEY_SIMPLEX,
                    1.4, (20, 20, 20), 3, cv2.LINE_AA)
        for i in range(0, w, 16):   # мелкая «мира» для проверки резкости
            cv2.line(self.bg, (i, 100), (i, 150), (30, 30, 30), 1)

    def on_command(self, text: str) -> None:
        self.commands.append(text)
        path = text.split()[1] if text.startswith("PUT ") else ""
        for key, field in (("/v3/camera/zoom/", "zmValue"), ("/v3/camera/ev/", "evValue"),
                           ("/v3/camera/mf/", "mfValue"), ("/v3/camera/wb/", "wbValue"),
                           ("/v1/camera/autofocus_mode/", "focusMode"),
                           ("/v1/camera/active/", "active")):
            if path.startswith(key):
                try:
                    self.info[field] = float(path[len(key):])
                except ValueError:
                    pass
        for key, field in (("el_toggle", "aeLock"), ("wbl_toggle", "wbLock"),
                           ("torch_toggle", "led_on")):
            if path.endswith(key):
                self.info[field] = 0 if self.info[field] else 1
        if "ctl?8" in text or path.endswith("/autofocus"):
            self.af_commands += 1
            self.blurred = False
            self.t0 = time.monotonic()
        if "ctl?9" in text or "torch" in text:
            self.torch = not self.torch

    def frame(self) -> np.ndarray:
        t = time.monotonic() - self.t0
        img = self.bg.copy()
        h, w = self.h, self.w
        cx = int(w * (0.5 + 0.3 * np.sin(t * 0.7)))
        if self.photo is not None:
            ph, pw = self.photo.shape[:2]
            x0 = min(max(0, cx - pw // 2), w - pw)
            y0 = (h - ph) // 2 - 20
            img[y0:y0 + ph, x0:x0 + pw] = self.photo
        else:
            cv2.circle(img, (cx, h // 2), 70, (60, 120, 220), -1, cv2.LINE_AA)
        cv2.putText(img, f"{t:6.2f}s", (w - 240, 70), cv2.FONT_HERSHEY_SIMPLEX, 1.2,
                    (20, 20, 20), 3, cv2.LINE_AA)
        if self.defocus_after and t > self.defocus_after:
            self.blurred = True
        if self.blurred:
            img = cv2.GaussianBlur(img, (0, 0), 6)
        # «плохая камера»: темно, тёплый оттенок, шум
        f = img.astype(np.float32) * (0.75 if self.torch else 0.42)
        f *= np.array([0.72, 0.95, 1.12], dtype=np.float32)
        f += np.random.normal(0, 5.0, f.shape).astype(np.float32)
        return np.clip(f, 0, 255).astype(np.uint8)


class CodedScene:
    """Кадры с номером (tools/framecode.py) — для измерения потерь и задержки."""

    def __init__(self, w: int, h: int):
        import framecode
        self._make = framecode.make
        self.w, self.h = w, h
        self.n = 0
        self.sent: dict[int, float] = {}
        self.info: dict = {}
        self.commands: list[str] = []
        self.af_commands = 0

    def on_command(self, text: str) -> None:
        self.commands.append(text)

    def frame(self) -> np.ndarray:
        img = self._make(self.n, self.w, self.h)
        self.sent[self.n & 0xFFFF] = time.perf_counter()
        self.n += 1
        return img


class FakeDroidCam:
    def __init__(self, port: int, scene: Scene, only: set[str], fps: int = 30):
        self.port, self.scene, self.only, self.fps = port, scene, only, fps
        self.sock = socket.socket()
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind(("127.0.0.1", port))
        self.sock.listen(8)
        self.running = True
        self.jitter_ms = 0.0          # имитация неравномерной доставки по Wi-Fi
        self.served: list[str] = []

    def serve(self) -> None:
        while self.running:
            try:
                conn, _ = self.sock.accept()
            except OSError:
                break
            threading.Thread(target=self._client, args=(conn,), daemon=True).start()

    def start(self) -> "FakeDroidCam":
        threading.Thread(target=self.serve, daemon=True).start()
        return self

    def stop(self) -> None:
        self.running = False
        try:
            self.sock.close()
        except OSError:
            pass

    def _client(self, conn: socket.socket) -> None:
        try:
            conn.settimeout(3.0)
            req = conn.recv(1024)
            text = req.decode(errors="replace")
            if text.startswith("GET /battery"):
                conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n87")
            elif text.startswith("GET /v1/camera/info"):
                body = json.dumps(self.scene.info).encode()
                conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: " + str(len(body)).encode()
                             + b"\r\n\r\n" + body)
            elif text.startswith("GET /v1/camera/camera_list"):
                conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nFront\nBack")
            elif text.startswith("PUT /v1/camera/zoom_level"):
                conn.sendall(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
            elif text.startswith(("PUT /v1/", "PUT /v3/")):
                self.scene.on_command(text.split("\r\n")[0])
                conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            elif text.startswith("GET /v5/video/") and "obs" in self.only:
                self.served.append("obs")
                self._obs(conn, text.split("/")[3])
            elif text.startswith("CMD /v3/video/") and "classic" in self.only:
                self.served.append("classic")
                self._classic(conn)
            elif text.startswith("GET /video") and "mjpeg" in self.only:
                self.served.append("mjpeg")
                self._mjpeg(conn)
        except OSError:
            pass
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def _pace(self, n: int, t0: float) -> None:
        delay = t0 + n / self.fps - time.monotonic()
        if delay > 0:
            time.sleep(delay)

    def _jpeg(self) -> bytes:
        return cv2.imencode(".jpg", self.scene.frame(), [cv2.IMWRITE_JPEG_QUALITY, 80])[1].tobytes()

    def _obs(self, conn: socket.socket, codec: str) -> None:
        t0, n = time.monotonic(), 0
        if codec == "jpg" or av is None:
            import random
            while self.running:
                data = self._jpeg()
                pts = int(n * 1_000_000 / self.fps)       # время «съёмки» — строго по сетке
                if self.jitter_ms:
                    time.sleep(random.uniform(0, self.jitter_ms / 1000.0))
                conn.sendall(struct.pack(">QI", pts, len(data)) + data)
                n += 1
                self._pace(n, t0)
            return
        enc = av.CodecContext.create("libx264", "w")
        enc.width, enc.height = self.scene.w, self.scene.h
        enc.pix_fmt = "yuv420p"
        enc.framerate = self.fps
        enc.gop_size = 30
        enc.options = {"preset": "ultrafast", "tune": "zerolatency",
                       "x264-params": "repeat-headers=0:annexb=1"}
        enc.flags |= av.codec.context.Flags.global_header if hasattr(
            av.codec.context.Flags, "global_header") else 0
        sent_config = False
        while self.running:
            vf = av.VideoFrame.from_ndarray(self.scene.frame(), format="bgr24")
            vf.pts = n
            for pkt in enc.encode(vf):
                if not sent_config and enc.extradata:
                    cfg = bytes(enc.extradata)
                    conn.sendall(struct.pack(">QI", NO_PTS, len(cfg)) + cfg)
                    sent_config = True
                data = bytes(pkt)
                conn.sendall(struct.pack(">QI", n * 33333, len(data)) + data)
            n += 1
            self._pace(n, t0)

    def _classic(self, conn: socket.socket) -> None:
        conn.sendall(struct.pack(">HH", self.scene.w, self.scene.h) + b"\x00" * 5)
        conn.setblocking(False)
        t0, n = time.monotonic(), 0
        while self.running:
            try:
                cmd = conn.recv(256)
                if cmd:
                    self.scene.on_command(cmd.decode(errors="replace"))
            except BlockingIOError:
                pass
            data = self._jpeg()
            conn.setblocking(True)
            conn.sendall(struct.pack("<I", len(data)) + data)
            conn.setblocking(False)
            n += 1
            self._pace(n, t0)

    def _mjpeg(self, conn: socket.socket) -> None:
        conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; "
                     b"boundary=frame\r\n\r\n")
        t0, n = time.monotonic(), 0
        while self.running:
            data = self._jpeg()
            conn.sendall(b"--frame\r\nContent-Type: image/jpeg\r\nContent-Length: "
                         + str(len(data)).encode() + b"\r\n\r\n" + data + b"\r\n")
            n += 1
            self._pace(n, t0)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=4747)
    ap.add_argument("--only", default="obs,classic,mjpeg")
    ap.add_argument("--image", default=None, help="фото с лицом для проверки авто-кадра")
    ap.add_argument("--size", default="1280x720")
    ap.add_argument("--defocus", type=float, default=0.0,
                    help="через сколько секунд «потерять фокус» (0 — никогда)")
    args = ap.parse_args()
    w, h = (int(v) for v in args.size.split("x"))
    scene = Scene(w, h, args.image, args.defocus)
    server = FakeDroidCam(args.port, scene, set(args.only.split(",")))
    print(f"Fake DroidCam on 127.0.0.1:{args.port} ({args.only})")
    try:
        server.serve()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
