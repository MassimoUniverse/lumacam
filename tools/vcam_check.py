"""Виртуальная камера «глазами» обычного приложения (DirectShow), когда кадры в неё кладёт LumaCam.

Цепочка: tools/phone_emu.py --coded → LumaCam.exe --headless → «OBS Virtual Camera» → этот скрипт.
Кадры эмулятора пронумерованы, поэтому видно, сколько из них повторилось и сколько потерялось.

    python tools/vcam_check.py [--ask 1280x720] [--ask-fps 60] [--seconds 8]
"""
from __future__ import annotations

import argparse
import sys
import time
from pathlib import Path

import cv2
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import framecode  # noqa: E402


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--ask", default="")
    ap.add_argument("--ask-fps", type=int, default=0)
    ap.add_argument("--seconds", type=float, default=8.0)
    ap.add_argument("--save", default="")
    args = ap.parse_args()
    index = -1
    for i in range(6):
        cap = cv2.VideoCapture(i, cv2.CAP_DSHOW)
        if cap.isOpened():
            index = i
            break
        cap.release()
    if index < 0:
        print("камера не открылась ни под одним номером")
        return 1
    if args.ask:
        w, h = (int(v) for v in args.ask.lower().split("x"))
        cap.set(cv2.CAP_PROP_FRAME_WIDTH, w)
        cap.set(cv2.CAP_PROP_FRAME_HEIGHT, h)
    if args.ask_fps:
        cap.set(cv2.CAP_PROP_FPS, args.ask_fps)
    got = (int(cap.get(cv2.CAP_PROP_FRAME_WIDTH)), int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT)))
    # первые кадры после открытия — из буфера камеры, они старые: пропускаем
    t_flush = time.perf_counter() + 0.8
    while time.perf_counter() < t_flush:
        cap.read()
    codes, times, frames, last = [], [], 0, None
    deadline = time.perf_counter() + args.seconds
    while time.perf_counter() < deadline:
        ok, frame = cap.read()
        now = time.perf_counter()
        if not ok:
            continue
        frames += 1
        last = frame
        code = framecode.read(frame)
        if code is not None:
            codes.append(code)
            times.append(now)
    cap.release()
    if last is not None and args.save:
        cv2.imwrite(args.save, last)
    head = f"устройство №{index}, формат {got[0]}x{got[1]}, кадров {frames}"
    if last is not None:
        head += f", средняя яркость {last.mean():.0f}"
    if len(codes) < 5:
        print(f"{head}; номера кадров не читаются ({len(codes)})")
        return 0 if frames else 2
    d = np.diff(np.array(codes, dtype=np.int64))
    d = np.where(d < -30000, d + 65536, d)
    dt = np.diff(np.array(times)) * 1000.0
    from collections import Counter
    steps = dict(sorted(Counter(int(x) for x in d).items()))
    unique = int((d > 0).sum()) + 1
    span = int(d[d > 0].sum()) + 1
    print(f"{head}; {(len(codes) - 1) / (times[-1] - times[0]):.1f} к/с у приложения, "
          f"разных кадров {unique} из {span} отправленных (потеряно {100 * (span - unique) / span:.1f}%), "
          f"повторов {100 * float((d == 0).mean()):.1f}%, разброс интервалов ±{float(np.std(dt)):.1f} мс; "
          f"шаги номеров {steps}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
