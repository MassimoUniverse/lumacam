"""Потери кадров внутри настоящего OBS, когда картинку отдаёт LumaCam (нужен запущенный OBS).

Цепочка: tools/phone_emu.py --coded → LumaCam.exe --headless (relay на PORT, виртуальная камера)
→ временная сцена OBS с двумя источниками → короткая запись → подсчёт номеров кадров в записи.
После себя удаляет сцену, источники и запись. Если OBS пишет или стримит — не запускается.

    python tools/obs_check.py --port 47491 [--fps 60] [--seconds 8] [--no-vcam]
"""
from __future__ import annotations

import argparse
import os
import sys
import time
from pathlib import Path

import cv2
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))

import framecode  # noqa: E402
from obs_link import DROIDCAM_KIND, ObsError, ObsLink  # noqa: E402

SCENE = "LumaCam-test"
IN_RELAY = "LumaCam-test-relay"
IN_VCAM = "LumaCam-test-vcam"


def analyse(codes, fps_canvas: float, fps_content: float) -> str:
    seq = [c for c in codes if c is not None]
    if len(seq) < 20:
        return f"кадры не распознаны ({len(seq)} из {len(codes)})"
    arr = np.array(seq, dtype=np.int64)
    change = np.flatnonzero(np.diff(arr) != 0) + 1
    shown = arr[change]
    steps = np.diff(shown)
    lost = int((steps[steps > 1] - 1).sum())
    total = int(shown[-1] - shown[0])
    hold = np.diff(change)
    ideal = fps_canvas / fps_content
    uneven = float((np.abs(hold - ideal) > 0.6).mean() * 100) if len(hold) else 0.0
    return (f"распознано {len(seq)}/{len(codes)}, потеряно {lost} из {total} "
            f"({100.0 * lost / max(total, 1):.1f}%), неровных показов {uneven:.1f}%")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=47491, help="порт «режима телефона» LumaCam")
    ap.add_argument("--fps", type=int, default=60, help="частота кадров, которую отдаёт LumaCam")
    ap.add_argument("--seconds", type=float, default=8.0)
    ap.add_argument("--no-vcam", action="store_true")
    ap.add_argument("--keep", action="store_true")
    args = ap.parse_args()

    obs = ObsLink(timeout=5.0)
    try:
        obs.open()
    except ObsError as e:
        print("OBS:", e)
        return 1
    prev_scene = record_path = None
    canvas_fps = 60.0
    try:
        info = obs.info()
        canvas_fps = info["fps"]
        print(f"OBS {info['version']}, холст {info['canvas'][0]}x{info['canvas'][1]} @ {canvas_fps:.0f} к/с")
        if obs.call("GetRecordStatus").get("outputActive") or obs.call("GetStreamStatus").get("outputActive"):
            print("OBS сейчас пишет или стримит — тест не запускаю, чтобы не мешать.")
            return 2
        prev_scene = obs.call("GetCurrentProgramScene")["currentProgramSceneName"]
        scenes = [s["sceneName"] for s in obs.call("GetSceneList")["scenes"]]
        if SCENE not in scenes:
            obs.call("CreateScene", sceneName=SCENE)
        have = {i["inputName"] for i in obs.call("GetInputList")["inputs"]}
        if IN_RELAY not in have:
            obs.call("CreateInput", sceneName=SCENE, inputName=IN_RELAY, inputKind=DROIDCAM_KIND,
                     sceneItemEnabled=True, inputSettings={
                         "device_list": "dev_id_wifi", "wifi_ip": "127.0.0.1", "app_port": args.port,
                         "video_format": 1, "resolution_str": "1920x1080", "activated": True,
                         "cur_dev_id": "dev_id_wifi", "cur_dev_ip": "127.0.0.1", "cur_dev_type": 1,
                         "unbuffered_output": False})
        names = [(IN_RELAY, 0.0)]
        if not args.no_vcam:
            obs.add_vcam_input(SCENE, IN_VCAM)
            names.append((IN_VCAM, 960.0))
        for name, x in names:
            try:
                item = obs.call("GetSceneItemId", sceneName=SCENE, sourceName=name)["sceneItemId"]
            except ObsError:
                continue
            obs.call("SetSceneItemTransform", sceneName=SCENE, sceneItemId=item, sceneItemTransform={
                "positionX": x, "positionY": 0.0, "boundsType": "OBS_BOUNDS_STRETCH",
                "boundsWidth": 960.0, "boundsHeight": 540.0})
        obs.call("SetCurrentProgramScene", sceneName=SCENE)
        time.sleep(4.0)                       # источникам нужно время подключиться
        obs.call("StartRecord")
        time.sleep(args.seconds)
        record_path = obs.call("StopRecord").get("outputPath")
        stats = obs.call("GetStats")
        print(f"  OBS: пропущено кадров рендера {stats.get('renderSkippedFrames')}, кодера {stats.get('outputSkippedFrames')}")
    except ObsError as e:
        print("OBS:", e)
    finally:
        try:
            if prev_scene:
                obs.call("SetCurrentProgramScene", sceneName=prev_scene)
            for name in (IN_RELAY, IN_VCAM):
                try:
                    obs.call("RemoveInput", inputName=name)
                except ObsError:
                    pass
            try:
                obs.call("RemoveScene", sceneName=SCENE)
            except ObsError:
                pass
        finally:
            obs.close()
    if not record_path:
        return 1
    for _ in range(40):                       # дождаться, пока OBS допишет файл
        try:
            with open(record_path, "rb"):
                break
        except OSError:
            time.sleep(0.25)
    time.sleep(1.0)
    cap = cv2.VideoCapture(record_path)
    left, right = [], []
    while True:
        ok, frame = cap.read()
        if not ok:
            break
        h, w = frame.shape[:2]
        left.append(framecode.read(frame[: h // 2, : w // 2]))
        right.append(framecode.read(frame[: h // 2, w // 2:]))
    cap.release()
    skip = int(canvas_fps)                    # первая секунда записи — разгон
    print(f"  запись: {len(left)} кадров")
    print("  источник DroidCam через LumaCam:", analyse(left[skip:], canvas_fps, args.fps))
    if not args.no_vcam:
        print("  виртуальная камера как источник:", analyse(right[skip:], canvas_fps, args.fps))
    if not args.keep:
        try:
            os.remove(record_path)
        except OSError:
            pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
