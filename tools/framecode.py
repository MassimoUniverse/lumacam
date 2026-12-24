"""Кадры с машинно-читаемым номером — для измерения задержки и пропусков.

Номер кадра рисуется полосой из 16 чёрно-белых блоков во всю ширину кадра, поэтому
читается после любого масштабирования, смены формата (NV12/JPEG/H.264) и зеркала.
"""
from __future__ import annotations

import cv2
import numpy as np

BITS = 16


def make(counter: int, w: int = 1280, h: int = 720) -> np.ndarray:
    img = np.full((h, w, 3), 96, dtype=np.uint8)
    # движущаяся полоса — чтобы плавность была видна и глазами
    x = int((counter * 12) % w)
    cv2.rectangle(img, (x, h // 2 - 60), (min(w, x + 40), h // 2 + 60), (40, 200, 255), -1)
    cv2.putText(img, f"{counter:06d}", (40, h - 60), cv2.FONT_HERSHEY_SIMPLEX,
                h / 360.0, (255, 255, 255), 3, cv2.LINE_AA)
    bar_h = h // 8
    bw = w // BITS
    for i in range(BITS):
        bit = (counter >> (BITS - 1 - i)) & 1
        img[0:bar_h, i * bw:(i + 1) * bw] = 255 if bit else 0
    # контрольная полоса: чётность + инверсия, чтобы отличать код от случайной картинки
    parity = bin(counter & 0xFFFF).count("1") & 1
    img[bar_h:bar_h + bar_h // 2, : w // 2] = 255 if parity else 0
    img[bar_h:bar_h + bar_h // 2, w // 2:] = 0 if parity else 255
    return img


def read(img: np.ndarray, mirrored: bool = False) -> int | None:
    """Номер кадра или None, если это не наш кадр."""
    if img is None or img.ndim < 2:
        return None
    if mirrored:
        img = img[:, ::-1]
    h, w = img.shape[:2]
    gray = img if img.ndim == 2 else img[..., 1]
    bar_h = h // 8
    y0, y1 = bar_h // 4, bar_h * 3 // 4
    value = 0
    for i in range(BITS):
        x0 = int((i + 0.3) * w / BITS)
        x1 = int((i + 0.7) * w / BITS)
        m = float(gray[y0:y1, x0:x1].mean())
        if 70 < m < 185:
            return None
        value = (value << 1) | (1 if m >= 128 else 0)
    cy0, cy1 = bar_h + bar_h // 8, bar_h + bar_h * 3 // 8
    left = float(gray[cy0:cy1, w // 8: w * 3 // 8].mean())
    right = float(gray[cy0:cy1, w * 5 // 8: w * 7 // 8].mean())
    parity = bin(value).count("1") & 1
    if abs(left - right) < 100 or (left > right) != bool(parity):
        return None
    return value
