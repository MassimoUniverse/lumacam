"""Связь с OBS Studio через встроенный obs-websocket (v5).

Нужна, чтобы одной кнопкой завести LumaCam в OBS с правильными настройками:
  * если в сценах уже есть источник «DroidCam OBS» — перенаправить его на «режим телефона»
    LumaCam (позиция, размер и фильтры источника при этом не трогаются);
  * иначе — добавить «Устройство захвата видео» с виртуальной камерой без буферизации.
Исходные настройки источников сохраняются и возвращаются кнопкой «Вернуть как было».
"""
from __future__ import annotations

import base64
import hashlib
import json
import os
import time
from pathlib import Path


def app_dir() -> Path:
    p = Path(os.environ.get("APPDATA", ".")) / "LumaCam"
    p.mkdir(parents=True, exist_ok=True)
    return p


try:
    import websocket  # пакет websocket-client
except Exception:  # pragma: no cover
    websocket = None

OBS_CONFIG = Path(os.environ.get("APPDATA", "")) / "obs-studio/plugin_config/obs-websocket/config.json"
BACKUP = "obs_backup.json"
VCAM_INPUT = "LumaCam"
DROIDCAM_KIND = "droidcam_obs"
# ключи настроек плагина DroidCam OBS, которые мы меняем и потом возвращаем
DROIDCAM_KEYS = ("device_list", "wifi_ip", "app_port", "video_format", "cur_dev_id",
                 "cur_dev_ip", "cur_dev_type", "unbuffered_output")
FORMAT_MJPG = 1
DEV_WIFI = "dev_id_wifi"


class ObsError(Exception):
    pass


class ObsLink:
    def __init__(self, timeout: float = 3.0):
        self.timeout = timeout
        self._ws = None
        self._n = 0

    # ---- соединение ---------------------------------------------------------
    @staticmethod
    def installed() -> bool:
        return websocket is not None and OBS_CONFIG.is_file()

    def __enter__(self) -> "ObsLink":
        self.open()
        return self

    def __exit__(self, *_):
        self.close()

    def open(self) -> None:
        if websocket is None:
            raise ObsError("Не установлен пакет websocket-client")
        try:
            cfg = json.loads(OBS_CONFIG.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            raise ObsError("OBS Studio не найден на этом компьютере")
        if not cfg.get("server_enabled", False):
            raise ObsError("В OBS выключен сервер WebSocket: Сервис → Настройки сервера "
                           "WebSocket → «Включить сервер WebSocket»")
        port = int(cfg.get("server_port", 4455))
        try:
            ws = websocket.create_connection(f"ws://127.0.0.1:{port}", timeout=self.timeout)
        except Exception:
            raise ObsError("OBS не запущен")
        try:
            hello = json.loads(ws.recv())
            ident = {"rpcVersion": 1, "eventSubscriptions": 0}
            auth = hello.get("d", {}).get("authentication")
            if auth:
                secret = base64.b64encode(hashlib.sha256(
                    (cfg.get("server_password", "") + auth["salt"]).encode()).digest())
                ident["authentication"] = base64.b64encode(hashlib.sha256(
                    secret + auth["challenge"].encode()).digest()).decode()
            ws.send(json.dumps({"op": 1, "d": ident}))
            reply = json.loads(ws.recv())
            if reply.get("op") != 2:
                raise ObsError("OBS отклонил подключение")
        except ObsError:
            ws.close()
            raise
        except Exception as e:
            ws.close()
            raise ObsError(f"Не удалось договориться с OBS: {e}")
        self._ws = ws

    def close(self) -> None:
        ws, self._ws = self._ws, None
        if ws is not None:
            try:
                ws.close()
            except Exception:
                pass

    def call(self, request: str, **data) -> dict:
        if self._ws is None:
            raise ObsError("нет соединения с OBS")
        self._n += 1
        rid = f"lumacam-{self._n}"
        try:
            self._ws.send(json.dumps({"op": 6, "d": {"requestType": request, "requestId": rid,
                                                     "requestData": data}}))
            deadline = time.monotonic() + self.timeout + 4
            while time.monotonic() < deadline:
                msg = json.loads(self._ws.recv())
                if msg.get("op") == 7 and msg["d"].get("requestId") == rid:
                    status = msg["d"].get("requestStatus", {})
                    if not status.get("result"):
                        raise ObsError(f"{request}: {status.get('comment') or status.get('code')}")
                    return msg["d"].get("responseData") or {}
        except ObsError:
            raise
        except Exception as e:
            raise ObsError(f"OBS не ответил на {request}: {e}")
        raise ObsError(f"OBS не ответил на {request}")

    # ---- сведения ---------------------------------------------------------------
    def info(self) -> dict:
        ver = self.call("GetVersion")
        video = self.call("GetVideoSettings")
        fps = video.get("fpsNumerator", 30) / max(1, video.get("fpsDenominator", 1))
        inputs = self.call("GetInputList").get("inputs", [])
        droid = [i["inputName"] for i in inputs if i.get("inputKind") == DROIDCAM_KIND]
        attached = []
        for name in droid:
            st = self.call("GetInputSettings", inputName=name).get("inputSettings", {})
            if st.get("cur_dev_ip") == "127.0.0.1" or st.get("wifi_ip") == "127.0.0.1":
                attached.append(name)
        return {
            "version": ver.get("obsVersion", ""),
            "fps": fps,
            "canvas": (video.get("baseWidth", 0), video.get("baseHeight", 0)),
            "droidcam_inputs": droid,
            "droidcam_attached": attached,
            "vcam_input": any(i["inputName"] == VCAM_INPUT for i in inputs),
            "has_droidcam_plugin": DROIDCAM_KIND in self.call("GetInputKindList",
                                                             unversioned=True).get("inputKinds", []),
        }

    # ---- источник «DroidCam OBS» → LumaCam ----------------------------------------
    def _reactivate(self, name: str) -> None:
        """Плагин читает адрес только по кнопке «Activate» — нажимаем её за пользователя."""
        st = self.call("GetInputSettings", inputName=name).get("inputSettings", {})
        if st.get("activated"):
            self.call("PressInputPropertiesButton", inputName=name, propertyName="connect")
            time.sleep(0.25)
        self.call("PressInputPropertiesButton", inputName=name, propertyName="connect")

    def attach_droidcam(self, port: int) -> list[str]:
        names = self.info()["droidcam_inputs"]
        backup = _load_backup()
        done = []
        for name in names:
            st = self.call("GetInputSettings", inputName=name).get("inputSettings", {})
            if st.get("wifi_ip") == "127.0.0.1" and st.get("app_port") == port \
                    and st.get("cur_dev_ip") == "127.0.0.1" and st.get("activated"):
                done.append(name)
                continue
            if name not in backup.get("droidcam", {}):
                backup.setdefault("droidcam", {})[name] = {k: st.get(k) for k in DROIDCAM_KEYS}
                _save_backup(backup)
            self.call("SetInputSettings", inputName=name, overlay=True, inputSettings={
                "device_list": DEV_WIFI, "wifi_ip": "127.0.0.1", "app_port": int(port),
                "video_format": FORMAT_MJPG,
                # без буфера: с буфером OBS после каждой заминки сети отстаёт на её длину
                # навсегда (замер под CS2: 370 мс против 33 мс без буфера)
                "unbuffered_output": True})
            self._reactivate(name)
            done.append(name)
        return done

    def restore_droidcam(self) -> list[str]:
        backup = _load_backup()
        saved = backup.get("droidcam", {})
        existing = set(self.info()["droidcam_inputs"])
        done = []
        for name, old in list(saved.items()):
            if name in existing:
                cur = self.call("GetInputSettings", inputName=name).get("inputSettings", {})
                new = {k: v for k, v in cur.items() if k not in DROIDCAM_KEYS}
                new.update({k: v for k, v in old.items() if v is not None})
                self.call("SetInputSettings", inputName=name, overlay=False, inputSettings=new)
                self._reactivate(name)
                done.append(name)
            del saved[name]
        _save_backup(backup)
        return done

    # ---- виртуальная камера как «Устройство захвата видео» --------------------------
    def add_vcam_input(self, scene: str | None = None, name: str = VCAM_INPUT) -> str:
        scene = scene or self.call("GetCurrentProgramScene").get(
            "sceneName") or self.call("GetCurrentProgramScene").get("currentProgramSceneName")
        inputs = self.call("GetInputList").get("inputs", [])
        if not any(i["inputName"] == name for i in inputs):
            self.call("CreateInput", sceneName=scene, inputName=name, inputKind="dshow_input",
                      inputSettings={}, sceneItemEnabled=True)
        items = self.call("GetInputPropertiesListPropertyItems", inputName=name,
                          propertyName="video_device_id").get("propertyItems", [])
        device = next((i["itemValue"] for i in items
                       if "obs virtual camera" in str(i.get("itemName", "")).lower()), None)
        if device is None:
            raise ObsError("OBS не видит устройство «OBS Virtual Camera»")
        self.call("SetInputSettings", inputName=name, overlay=True, inputSettings={
            "video_device_id": device,
            "res_type": 0,                 # разрешение и FPS — как отдаёт LumaCam
            "buffering": 0,                # 0 = авто. Замер: с выключенной (2) OBS теряет
                                           # 1–4 % кадров на 60 к/с, с авто — 0–0.3 %
            "deactivate_when_not_showing": False,
            "active": True})
        return scene


def _load_backup() -> dict:
    try:
        data = json.loads((app_dir() / BACKUP).read_text(encoding="utf-8"))
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def _save_backup(data: dict) -> None:
    try:
        (app_dir() / BACKUP).write_text(json.dumps(data, ensure_ascii=False, indent=2),
                                        encoding="utf-8")
    except OSError:
        pass


def has_backup() -> bool:
    return bool(_load_backup().get("droidcam"))
