#!/usr/bin/env python3
"""Randomized differential fuzz for the Rust wire port.

Generates commands in the same op space as corpus/wire.jsonl, feeds them to the
C++ oracle and the Rust twin, and reports the first line that differs.
Run ./run.sh once first so both binaries exist.

    ./fuzz.py --seed 7 --count 4000
"""

import argparse
import json
import random
import shutil
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ORACLE = HERE / ".build" / "oracle"
TWIN = HERE / "target" / "release" / "difftest"

FRAME_RATES = [30, 60, 120, 144]
PLATFORMS = ["windows", "macos", "linux", "ios", "android", "harmonyos", "unknown", "", "future-os"]
TYPES = list(range(22)) + [99, -1]


def dumps(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def run(binary, lines):
    # A private working directory: a session with no directory writes to "."
    # and the two implementations must not see each other's files.
    workdir = tempfile.mkdtemp(prefix="cacrremote-fuzz-")
    try:
        result = subprocess.run(
            [str(binary)],
            input="\n".join(lines) + "\n",
            capture_output=True,
            text=True,
            cwd=workdir,
        )
    finally:
        shutil.rmtree(workdir, ignore_errors=True)
    if result.returncode != 0:
        sys.exit(f"{binary} exited {result.returncode}: {result.stderr[:2000]}")
    return result.stdout.splitlines()


def rnd_float(rng):
    return rng.choice(
        [0.0, 0.5, 1.0, -1.0, 0.25, 1e-3, 123.456, 1e10, "nan", "inf", "-inf",
         f"bits:{rng.randrange(1 << 32):08x}"]
    )


def rnd_unit(rng):
    return rng.choice([0.0, 0.25, 0.5, 0.75, 1.0, round(rng.random(), 4)])


def rnd_text(rng, limit=8):
    alphabet = "abcXYZ019 _-./字世"
    return "".join(rng.choice(alphabet) for _ in range(rng.randrange(limit + 1)))


def rnd_ascii(rng, limit=8):
    alphabet = "abcXYZ019 _-./"
    return "".join(rng.choice(alphabet) for _ in range(rng.randrange(limit + 1)))


def rnd_resolution(rng):
    return {"width": rng.choice([1, 2, 640, 1920, 2560, 32768]), "height": rng.choice([1, 2, 480, 1080, 1600, 32768])}


def maybe(rng, probability=0.5):
    return rng.random() < probability


def rnd_resolution_info(rng):
    info = {
        "display_id": rng.randrange(32),
        "display_key": rng.choice(["built-in", "ext", "S1", rnd_text(rng, 4)]),
        "width": rnd_resolution(rng)["width"],
        "height": rnd_resolution(rng)["height"],
    }
    if maybe(rng):
        info["pixel_size"] = rnd_resolution(rng)
    if maybe(rng):
        info["modes"] = [rnd_resolution(rng) for _ in range(rng.randrange(4))]
    return info


def rnd_preference(rng):
    preference = {
        "display_key": rng.choice(["built-in", "ext", "S1"]),
        "width": rnd_resolution(rng)["width"],
        "height": rnd_resolution(rng)["height"],
    }
    if maybe(rng):
        preference["pixel_size"] = rnd_resolution(rng)
    return preference


def rnd_contacts(rng):
    count = rng.randrange(11)
    ids = rng.sample(range(32), count)
    contacts = []
    for index in range(count):
        contact = {"id": ids[index], "phase": rng.randrange(4), "x": rnd_unit(rng), "y": rnd_unit(rng)}
        contacts.append(contact)
    if count == 1 and maybe(rng):
        contacts[0]["pen"] = {
            "pressure": rnd_unit(rng),
            "tilt_x": rng.randrange(-90, 91),
            "tilt_y": rng.randrange(-90, 91),
            "flags": rng.randrange(4),
        }
    return contacts


def rnd_host_info(rng):
    info = {
        "host_name": rng.choice(["Host", "Test Mac", rnd_ascii(rng, 60)]),
        "app_version": rng.choice(["", "1.5.3", "1.5.3-2-20260928", "2.0.0-1"]),
        "platform": rng.choice(PLATFORMS),
        "displays": [
            {"name": rnd_text(rng, 10), "left": rng.randrange(-5000, 5000), "top": rng.randrange(-5000, 5000),
             "right": rng.randrange(0, 8000), "bottom": rng.randrange(0, 8000)}
            for _ in range(rng.randrange(3))
        ],
    }
    for flag in [
        "supports_privacy_screen", "supports_video_settings", "supports_microphone",
        "supports_high_frame_rate", "supports_video_codec_status", "supports_text_input",
        "supports_relative_mouse", "supports_precise_wheel", "supports_display_windows",
        "supports_display_input", "supports_separate_display_cursor", "supports_native_touch",
        "supports_native_pen", "uses_wayland_pointer", "supports_deskhub_preview",
        "supports_deskhub_resolution", "supports_deskhub_fps15", "supports_deskhub_bandwidth",
        "supports_file_browser", "supports_chunked_clipboard_text", "supports_file_clipboard",
        "supports_cursor_image", "wayland_share_ended",
    ]:
        info[flag] = maybe(rng, 0.3)
    info["file_clipboard_version"] = rng.randrange(4)
    return info


def rnd_cursor_state(rng):
    state = {"seq": rng.randrange(1 << 32), "visible": maybe(rng), "shape": rng.randrange(29)}
    if maybe(rng):
        state["position_valid"] = maybe(rng)
    state["x"] = rnd_float(rng) if maybe(rng, 0.3) else rnd_unit(rng)
    state["y"] = rnd_float(rng) if maybe(rng, 0.3) else rnd_unit(rng)
    if maybe(rng):
        state["visual_offset_x"] = rnd_float(rng)
    if maybe(rng):
        state["visual_offset_y"] = rnd_float(rng)
    if maybe(rng):
        state["display_id"] = rng.randrange(-1, 32)
    if maybe(rng):
        state["position_update"] = maybe(rng)
    if maybe(rng):
        state["render_mode"] = rng.randrange(5)
    if maybe(rng):
        state["hidden_reason"] = rng.randrange(6)
    if maybe(rng):
        state["image_id"] = rng.choice([0, 1, rng.randrange(1 << 64)])
    return state


def rnd_encode_spec(rng):
    kind = rng.choice(TYPES)
    spec = {"type": kind}
    if maybe(rng, 0.3):
        spec["pointer_sequence"] = rng.randrange(1 << 32)
    if maybe(rng, 0.3):
        spec["mouse_display"] = rng.randrange(-1, 32)
    if maybe(rng, 0.2):
        spec["separate_display_cursor"] = maybe(rng)
    if kind == 0:
        mouse = {
            "x": rnd_unit(rng) if maybe(rng, 0.8) else rnd_float(rng),
            "y": rnd_unit(rng) if maybe(rng, 0.8) else rnd_float(rng),
            "s": rng.randrange(-2, 3),
            "flag": rng.randrange(9),
        }
        if maybe(rng):
            mouse["relative"] = maybe(rng)
        if maybe(rng):
            mouse["dx"] = rnd_float(rng)
            mouse["dy"] = rnd_float(rng)
        if maybe(rng):
            mouse["wheel_delta"] = rng.randrange(-240, 241)
        spec["mouse"] = mouse
    elif kind == 1:
        spec["keyboard"] = {
            "key_value": rng.choice([0, 65, 0xA3, rng.randrange(1 << 32), rng.randrange(1 << 64)]),
            "scan_code": rng.randrange(1 << 16),
            "extended": maybe(rng),
            "flag": rng.randrange(2),
        }
    elif kind == 7:
        spec["keyboard_state"] = {
            "seq": rng.randrange(1 << 32),
            "pressed_keys": [
                {"key_value": rng.randrange(1 << 32), "scan_code": rng.randrange(1 << 16), "extended": maybe(rng)}
                for _ in range(rng.randrange(40))
            ],
        }
    elif kind == 8:
        spec["cursor_state"] = rnd_cursor_state(rng)
    elif kind == 20:
        width = rng.randrange(1, 257)
        height = rng.randrange(1, 257)
        spec["cursor_bitmap"] = {
            "image_id": rng.choice([1, rng.randrange(1 << 32), rng.randrange(1 << 64)]),
            "width": width,
            "height": height,
            "hotspot_x": rng.randrange(0, width + 1),
            "hotspot_y": rng.randrange(0, height + 1),
            "scale_factor": rng.choice([1.0, 1.5, 2.0, f"bits:{rng.randrange(1 << 32):08x}"]),
            "data": rng.choice(["AAAA", "aGVsbG8=", "A" * rng.randrange(1, 64)]),
        }
    elif kind == 3:
        spec["host_info"] = rnd_host_info(rng)
        if maybe(rng, 0.3):
            spec["display_resolutions"] = [rnd_resolution_info(rng) for _ in range(rng.randrange(3))]
        if maybe(rng, 0.3):
            spec["preferred_display_resolutions"] = [rnd_preference(rng) for _ in range(rng.randrange(3))]
    elif kind == 2:
        spec["audio_capture"] = maybe(rng)
    elif kind == 4:
        spec["display_id"] = rng.randrange(-1, 64)
    elif kind == 5:
        spec["service_status"] = {"available": maybe(rng), "interactive_stage": rnd_ascii(rng, 40)}
    elif kind == 6:
        spec["service_command"] = {"flag": rng.randrange(2)}
    elif kind == 9:
        spec["privacy_command"] = {"flag": rng.randrange(4), "block_local_input": maybe(rng)}
    elif kind == 10:
        spec["privacy_status"] = {
            "state": rng.randrange(6),
            "supported": maybe(rng),
            "input_block_supported": maybe(rng),
            "overlay_active": maybe(rng),
            "input_blocked": maybe(rng),
            "remote_paused": maybe(rng),
            "revision": rng.randrange(1 << 32),
            "reason": rnd_ascii(rng, 20),
            "local_unlock_revision": rng.randrange(1 << 32),
        }
    elif kind in (11, 12):
        spec["video_settings"] = {
            "quality": rng.randrange(3),
            "frame_rate": rng.choice(FRAME_RATES),
            "preference": rng.randrange(3),
            "request_id": rng.randrange(1, 1 << 32),
            "accepted": maybe(rng),
        }
    elif kind == 13:
        spec["text"] = rng.choice(["hello", "hello 世界", rnd_text(rng, 20)]) or "x"
    elif kind == 14:
        codec = {"encoder": rng.choice(["h264", "hevc", "av1"])}
        if maybe(rng):
            codec["hevc_timeout_stream"] = rng.choice(["stream-1", "s"])
        spec["video_codec"] = codec
    elif kind in (15, 16):
        spec["resolution_change"] = {
            "display_id": rng.randrange(32),
            "display_key": rng.choice(["built-in", "ext", "S1"]),
            "width": rnd_resolution(rng)["width"],
            "height": rnd_resolution(rng)["height"],
            "request_id": rng.randrange(1, 1 << 32),
            "accepted": maybe(rng),
        }
        if kind == 16 and maybe(rng, 0.7):
            spec["display_resolutions"] = [rnd_resolution_info(rng) for _ in range(rng.randrange(3))]
    elif kind == 17:
        spec["touch_display"] = rng.randrange(4)
        spec["contacts"] = rnd_contacts(rng)
    elif kind in (18, 19):
        spec["microphone"] = {"request_id": rng.randrange(1, 1 << 32), "state": rng.randrange(4)}
    elif kind == 21:
        slots = sorted(rng.sample(range(32), rng.randrange(6)))
        spec["window_displays"] = slots
    return spec


def rnd_version(rng):
    return rng.choice(
        ["1.5.3", "v1.5.3", "V2.0.0", "1.5", "1", "0.0.1", "1.5.3-2-20260928",
         "1.5.3+4", "1.5.3.4", "10.20.30", "1.5.3.2", "abc", "",
         f"{rng.randrange(5)}.{rng.randrange(10)}.{rng.randrange(10)}"]
    )


def rnd_version_info(rng):
    info = {}
    if maybe(rng):
        info["latest_version"] = rnd_version(rng)
    if maybe(rng):
        info["version"] = rnd_version(rng)
    info["releaseName"] = rnd_text(rng, 10)
    info["releaseNotes"] = rnd_text(rng, 10)
    info["releaseDate"] = rng.choice(["", "2026-09-28", "2025-01-01"])
    if maybe(rng):
        info["patch"] = rng.choice([-1, 0, 1, 2, 99])
    return info


KEYS = ([32, 16, 17, 18, 9, 13, 27, 37, 38, 39, 40] + list(range(65, 91))
        + list(range(48, 58)) + list(range(112, 136)) + list(range(96, 106))
        + [106, 107, 109, 110, 111, 8, 20, 45, 46, 36, 35, 33, 34,
           192, 189, 187, 219, 221, 220, 186, 222, 188, 190, 191])
BUTTON_KEYS = KEYS + [-1, -2, -3]


def rnd_placement(rng):
    if maybe(rng, 0.35):
        placement = [-1, -1]
    else:
        placement = [rng.choice([0, 1, 500, 999, 1000]), rng.choice([0, 1, 500, 999, 1000])]
    if maybe(rng, 0.5):
        placement.append(rng.choice([50, 75, 100, 150, 200, 300]))
    return placement


def rnd_profile(rng):
    return {
        "name": rng.choice(["WASD", "P1", "中文", "玩家", "😀", rnd_text(rng, 20), "n" * rng.randrange(1, 70)]),
        "dirs": rng.choice([[87, 65, 83, 68], [rng.choice(KEYS) for _ in range(4)],
                            [65, 66], [65, 66, 67, 68, 69]]),
        "stick": rnd_placement(rng),
        "buttons": [[rng.choice(BUTTON_KEYS), *rnd_placement(rng)]
                    for _ in range(rng.randrange(14))],
    }


def rnd_library(rng):
    count = rng.choice([0, 1, 1, 2, 3, 12, 13])
    profiles = [rnd_profile(rng) for _ in range(count)]
    active = rng.choice([0, 0, 1, count, count - 1, -1])
    return {"active": active, "profiles": profiles}


def rnd_layout_request(rng):
    request = {}
    if maybe(rng, 0.7):
        request["w"] = rng.choice([0, 1, 1.5, 320, 360, 640, 999, 4096, 5000, -10])
    if maybe(rng, 0.7):
        request["h"] = rng.choice([0, 1, 1.5, 240, 360, 640, 999, 4096, 5000, -10])
    if maybe(rng, 0.5):
        library = rnd_library(rng)
        request["saved"] = dumps(library)
    elif maybe(rng, 0.2):
        request["saved"] = rng.choice(["", "{}", "[]", "not json", "null", "{\"active\":0}"])
    if maybe(rng, 0.2):
        request["first"] = rng.choice(KEYS + [0, 7, 1000])
    if maybe(rng, 0.2):
        request["second"] = rng.choice(KEYS + [0, 7, 1000])
    op = rng.choice([None, None, "select", "copy", "rename", "deleteProfile",
                     "direction", "add", "bind", "remove", "move", "resize"])
    if op is not None:
        request["op"] = op
        request["id"] = rng.choice([-1, 0, 1, 2, 3, 4, 5, 14, 15, 20])
        if op in ("direction", "add", "bind") or maybe(rng, 0.5):
            request["key"] = rng.choice(BUTTON_KEYS + [7, 0, 1000])
        if op in ("copy", "rename"):
            request["name"] = rng.choice(["", "P1", "WASD", "Two", "中文", "😀", "n" * 64, "n" * 65])
        if op == "move":
            request["x"] = rng.choice([-1000.0, 0.0, 123.456, 640.0, 1e6])
            request["y"] = rng.choice([-1000.0, 0.0, 56.7, 360.0, 1e6])
        if op == "resize":
            request["size"] = rng.choice([0, 49, 50, 100, 150, 300, 301])
    return request


def rnd_game_events(rng):
    events = []
    for _ in range(rng.randrange(10)):
        event = {
            "control": rng.choice([0, 1, 2, 3, 4, 5, 6, rng.randrange(3, 15)]),
            "x": rng.choice([0, 0.1, -0.1, 0.5, -0.5, 1.0, -1.0,
                             round(rng.uniform(-1.5, 1.5), 3), "nan", "inf"]),
            "y": rng.choice([0, 0.1, -0.1, 0.5, -0.5, 1.0, -1.0,
                             round(rng.uniform(-1.5, 1.5), 3), "nan", "-inf"]),
            "binding": rng.choice([0, 65, 87, -1, -2, -3, 255, 256, -4,
                                   int.from_bytes(b"WASD", "little"),
                                   int.from_bytes(b"WWWW", "little"),
                                   rng.randrange(-5, 300)]),
        }
        if maybe(rng, 0.4):
            event["pointer"] = {
                "relative": maybe(rng),
                "x": rng.choice([0.0, 0.5, 1.0]),
                "y": rng.choice([0.0, 0.5, 1.0]),
            }
        events.append(event)
    return {"op": "game_input_events", "events": events}


def rnd_display_scale(rng):
    width = rng.randrange(0, 41)
    height = rng.randrange(0, 41)
    rgba = bytearray(width * height * 4)
    for index in range(width * height):
        if maybe(rng, 0.3):
            rgba[index * 4 + 3] = rng.randrange(1, 256)
    return {"op": "cursor_display_scale", "width": width, "height": height, "rgba": rgba.hex()}


def rnd_device_trust(rng):
    nonce = "".join(rng.choice("0123456789abcdef") for _ in range(64))
    challenge = {"type": "device_trust_challenge", "version": 1, "nonce": nonce}
    if maybe(rng, 0.4):
        challenge["version"] = rng.choice([0, 1, 1, 2, "1", 1.0, None])
    if maybe(rng, 0.3):
        challenge["nonce"] = rng.choice([nonce, nonce.upper(), "0" * 62, "", 7, None])
    if maybe(rng, 0.15):
        challenge["type"] = rng.choice(["other", 1, None])
    text = rng.choice([dumps(challenge), dumps(challenge), dumps([challenge]),
                       "nope", "", "x" * rng.choice([2047, 2048, 2049]), "{}"])
    label = lambda: rng.choice(["id", "设备", "Phone", "", "n" * 128, "n" * 129,
                                "bad\nlabel", "del\x7f", "tab\t", "😀"])
    seed = ("".join(rng.choice("0123456789abcdef") for _ in range(64))
            if maybe(rng, 0.75)
            else rng.choice(["", "A" * 64, "g" * 64, "0" * 63, "0" * 65, "0" * 62 + "  "]))
    command = {"op": "device_trust", "seed": seed, "device_id": label(), "name": label(),
               "challenges": [text], "checks": [text for _ in range(rng.randrange(4))],
               "secret": rng.choice(["", "s", "x" * 40])}
    if maybe(rng, 0.5):
        command["host"] = rng.choice(['{"a":1}', "null", "[]", '"x"', "1", "{}",
                                      dumps({"device_trust_version": 9, "k": rng.choice([1, "中"])})])
    return command



def ft_chunk(file_id, offset, total, payload, name=None, first=False, last=False):
    raw_name = (name or "").encode()
    flags = (1 if first else 0) | (2 if last else 0)
    head = struct.pack("<IIQQIHB", 0x4A4E544D, file_id, offset, total,
                       len(payload), len(raw_name), flags)
    return (head + raw_name + payload).hex()


def ft_ack(file_id, acked, total, flags):
    return struct.pack("<IIQQI", 0x4A4E5443, file_id, acked, total, flags).hex()


def rnd_ft_session(rng):
    files = {}
    if maybe(rng, 0.8):
        files["src/a.bin"] = bytes(rng.randrange(256)
                                    for _ in range(rng.randrange(50))).hex()
    if maybe(rng, 0.2):
        files["out/report.txt"] = "6f6c64"
    command = {"op": "ft_session", "files": files, "list": ["out", "picked", "src"]}
    if maybe(rng, 0.4):
        command["receive_subdirectory"] = maybe(rng)
    if maybe(rng, 0.2):
        command["remove_source"] = maybe(rng)
    if maybe(rng, 0.2):
        command["max_incoming"] = rng.choice([0, 1, 2])
    steps = []
    ids = [rng.randrange(1, 50) for _ in range(3)]
    for _ in range(rng.randrange(12)):
        what = rng.choice(["start", "pump", "pump", "ack", "receive_fields",
                           "receive_fields", "receive", "cancel_receive",
                           "cancel_send", "set_directory", "reserve",
                           "snapshot", "cancel"])
        step = {"do": what, "now": rng.randrange(0, 40000)}
        if what == "start":
            step.update({"path": rng.choice(["src/a.bin", "src/missing.bin", "src"]),
                         "name": rng.choice(["a.bin", "a.txt", "", "x" * 70, "中文.txt"]),
                         "id": rng.choice([0, 0, 7, 9])})
        elif what == "ack":
            step["hex"] = ft_ack(rng.choice(ids + [0, 7]),
                                 rng.choice([0, 1, 5, 40, 100]),
                                 rng.choice([0, 5, 40]),
                                 rng.choice([0, 1, 2, 3, 4, 0xFFFFFFFF]))
        elif what == "receive_fields":
            total = rng.choice([0, 1, 5, 10, 40])
            offset = rng.choice([0, 0, 5, total])
            payload = bytes(rng.randrange(256)
                            for _ in range(rng.randrange(0, 12)))
            first = maybe(rng)
            last = maybe(rng)
            step.update({"file_id": rng.choice(ids), "offset": offset,
                         "total": total, "payload": payload.hex(),
                         "name": rng.choice(["a.txt", "../evil:name?.bin",
                                             "", ".partial", "中文.txt"]),
                         "first": first, "last": last})
        elif what == "receive":
            total = rng.choice([0, 1, 5, 10])
            offset = rng.choice([0, 0, 3])
            payload = bytes(rng.randrange(256) for _ in range(rng.randrange(8)))
            step["hex"] = rng.choice([
                ft_chunk(rng.choice(ids), offset, total, payload,
                         rng.choice(["a.txt", None, "x/y.txt"]),
                         maybe(rng), maybe(rng)),
                ft_chunk(rng.choice(ids), 0, 0, b"", None, False, True),
                "",
                "00" * 31,
            ])
        elif what == "cancel_receive":
            step["id"] = rng.choice(ids)
        elif what == "set_directory":
            step["dir"] = rng.choice(["out", "picked", ""])
        elif what == "reserve":
            step.update({"id": rng.choice(ids), "dir": rng.choice(["picked", "out"])})
        steps.append(step)
    command["steps"] = steps
    return command



def rnd_term_status(rng):
    def text(limit=40):
        if maybe(rng, 0.3):
            return bytes(rng.randrange(256) for _ in range(rng.randrange(limit)))
        return rng.choice(["", "Connected", "60 fps", "中文", "x" * rng.randrange(200)]).encode()

    bar = {key: text().hex() for key in
           ["progress", "compact_progress", "error", "view", "network", "fps"]}
    bar["op"] = "term_status"
    bar["columns"] = rng.choice([1, 2, 10, 12, 20, 40, 62, 63, 80, 89, 99, 120, 240,
                                 300, -5, rng.randrange(-10, 260)])
    bar["control"] = maybe(rng)
    bar["command_mode"] = maybe(rng)
    return bar


def rnd_term_metrics(rng):
    events = []
    for _ in range(rng.randrange(8)):
        if maybe(rng, 0.3):
            events.append({"do": "begin"})
        elif maybe(rng, 0.9):
            if maybe(rng, 0.5):
                body = "%d;%d;%d" % (rng.choice([4, 6, 8, 7]),
                                     rng.randrange(-2, 1100),
                                     rng.randrange(-2, 1100))
            else:
                body = rng.choice(["6;18", "6;18;9u", "6;18;9;", "6;0;9",
                                   "6;1025;10", "6;10;2"])
            events.append({"do": "report",
                           "hex": (chr(27) + "[" + body + "t").encode().hex()})
        else:
            events.append({"do": "report",
                           "hex": bytes(rng.randrange(256)
                                        for _ in range(rng.randrange(12))).hex()})
    return {"op": "term_metrics", "events": events,
            "columns": rng.choice([0, 1, 10, 80, 300, -3, rng.randrange(-5, 100)]),
            "rows": rng.choice([0, 1, 23, 200, -1, rng.randrange(-5, 100)])}


def rnd_term_render(rng):
    def viewport():
        return {
            "columns": rng.choice([0, 1, 2, 5, 10, 16, 40, 80, 241, rng.randrange(-3, 60)]),
            "rows": rng.choice([0, 1, 3, 5, 8, 23, 101, rng.randrange(-3, 30)]),
            "cell_aspect": rng.choice([0.1, 0.2, 0.5, 0.75, 1.0, 1.5, 2.0, 2.5]),
            "utf8": maybe(rng),
            "colors": rng.choice([2, 8, 16, 24, 256, 0]),
            "detail": rng.choice([0, 1]),
            "zoom": rng.choice([0.5, 1.0, 1.5, 2.0, 32.0, 33.0]),
            "center_x": rng.choice([0.0, 0.5, 1.0, -0.1, 1.1]),
            "center_y": rng.choice([0.0, 0.5, 1.0, -0.1, 1.1]),
            "pixel_width": rng.choice([0, 1, 100, 5000, -1]),
            "pixel_height": rng.choice([0, 1, 80, 5000, -1]),
            "native": maybe(rng),
            "pixel_mode": maybe(rng),
            "row_offset": rng.choice([0, 3, 100, 101, -1]),
        }

    command = {
        "op": "term_render",
        "width": rng.choice([0, 1, 2, 16, 32, 64, 128, 8194]),
        "height": rng.choice([0, 1, 2, 16, 24, 48, 96, 8194]),
        "seed": rng.randrange(1 << 32),
        "viewport": viewport(),
    }
    if maybe(rng, 0.6):
        command["points"] = [[rng.randrange(-2, 12), rng.randrange(-2, 12)]
                             for _ in range(rng.randrange(5))]
    if maybe(rng, 0.4):
        command["previous_seed"] = rng.randrange(1 << 32)
        if maybe(rng, 0.5):
            command["previous_viewport"] = viewport()
    if maybe(rng, 0.2):
        command["image"] = True
    return command


def rnd_term_sixel(rng):
    return {
        "op": "term_sixel",
        "width": rng.choice([0, 1, 2, 16, 32, 64, 128, 8194]),
        "height": rng.choice([0, 1, 2, 16, 24, 48, 96, 8194]),
        "seed": rng.randrange(1 << 32),
        "viewport": {
            "columns": rng.choice([0, 1, 2, 4, 10, 20, 241, rng.randrange(-2, 30)]),
            "rows": rng.choice([0, 1, 2, 3, 5, 101, rng.randrange(-2, 12)]),
            "cell_aspect": rng.choice([0.2, 0.5, 1.0, 2.0, 2.5]),
            "pixel_width": rng.choice([0, 1, 40, 120, 5000, -1]),
            "pixel_height": rng.choice([0, 1, 40, 90, 5000, -1]),
            "native": maybe(rng),
            "pixel_mode": maybe(rng),
            "row_offset": rng.choice([0, 2, 100, 101, -1]),
        },
    }


def rnd_sixel_reply(rng):
    if maybe(rng, 0.5):
        params = [rng.randrange(0, 8) for _ in range(rng.randrange(4))]
        body = ";".join(str(v) for v in params)
        data = ("\x1b[?" + body + "c").encode()
    else:
        data = bytes(rng.randrange(256) for _ in range(rng.randrange(24)))
    return {"op": "sixel_reply", "hex": data.hex()}


def rnd_kitty(rng):
    return {
        "op": "kitty",
        "width": rng.choice([0, 1, 2, 16, 32, 64, 128, 8194]),
        "height": rng.choice([0, 1, 2, 16, 24, 48, 96, 8194]),
        "seed": rng.randrange(1 << 32),
        "alternate": maybe(rng),
        "viewport": {
            "columns": rng.choice([0, 1, 2, 4, 10, 20, 241, rng.randrange(-2, 24)]),
            "rows": rng.choice([0, 1, 2, 3, 5, 101, rng.randrange(-2, 10)]),
            "cell_aspect": rng.choice([0.2, 0.5, 1.0, 2.0, 2.5]),
            "pixel_width": rng.choice([0, 1, 40, 120, -1]),
            "pixel_height": rng.choice([0, 1, 40, 90, -1]),
            "native": maybe(rng),
            "zoom": rng.choice([0.5, 1.0, 2.0, 33.0]),
            "center_x": rng.choice([0.0, 0.5, 1.0, -0.1, 1.1]),
            "center_y": rng.choice([0.0, 0.5, 1.0, -0.1, 1.1]),
            "row_offset": rng.choice([0, 2, 100, 101, -1]),
        },
    }


def rnd_kitty_ack(rng):
    if maybe(rng, 0.6):
        params = []
        if maybe(rng):
            params.append("i=%d" % rng.choice([0, 1, 31, 32, 4294967295, 4294967296,
                                               rng.randrange(0, 5)]))
        if maybe(rng, 0.4):
            params.append("p=%d" % rng.choice([0, 1, 2]))
        if maybe(rng, 0.3):
            params.append("a=t")
        entry = ",".join(params)
        line = ("\x1b_G" + entry + ";" + rng.choice(["OK", "ENOENT", "", "x"])).encode()
        if maybe(rng, 0.9):
            line += b"\x1b\\"
        return {"op": "kitty_ack", "hex": line.hex()}
    return {"op": "kitty_ack",
            "hex": bytes(rng.randrange(256) for _ in range(rng.randrange(30))).hex()}


def rnd_term_input(rng):
    def step():
        kind = rng.choice(["byte", "byte", "seq", "text", "mouse", "paste"])
        if kind == "byte":
            return bytes([rng.choice([0, 1, 3, 9, 13, 26, 27, 29, 63, 99, 127,
                                      ord("+"), ord("-"), ord("f"), ord("i"),
                                      ord("j"), ord("k"), ord("l"), ord("?")])])
        if kind == "seq":
            return rng.choice([b"\x1b[A", b"\x1bOB", b"\x1b[3~", b"\x1b[5~",
                               b"\x1b[H", b"\x1b[O", b"\x1b_Gi=31;OK\x1b\\",
                               b"\x1b[16;18;9t", b"\x1b[<0;10;5M",
                               b"\x1b[<0;10;5m", b"\x1b[<64;10;5M",
                               b"\x1b[M  !", b"\x1b[200~hi\x1b[201~"])
        if kind == "text":
            return rng.choice([b"hello", b"\xe4\xb8\xad", b"x", b"ab"])
        if kind == "mouse":
            return ("\x1b[<%d;%d;%d%s" % (rng.randrange(0, 130), rng.randrange(0, 40),
                                          rng.randrange(0, 20), rng.choice("Mm"))).encode()
        return b"\x1b[200~" + rng.choice([b"hi", b"", b"a" * 10]) + b"\x1b[201~"

    command = {
        "op": "term_input",
        "steps": [step().hex() for _ in range(rng.randrange(1, 6))],
        "pointer_ok": maybe(rng),
        "text_ok": maybe(rng),
    }
    if maybe(rng, 0.7):
        command["grid"] = True
        command["width"] = rng.choice([16, 32, 64, 128])
        command["height"] = rng.choice([16, 24, 48, 96])
        command["seed"] = rng.randrange(1 << 32)
        command["viewport"] = {
            "columns": rng.choice([1, 2, 4, 10, 20, 241]),
            "rows": rng.choice([1, 2, 3, 8, 101]),
            "cell_aspect": rng.choice([0.2, 0.5, 1.0, 2.0]),
            "pixel_width": rng.choice([0, 60, 120]),
            "pixel_height": rng.choice([0, 60, 90]),
            "native": maybe(rng),
            "detail": rng.choice([0, 1]),
            "zoom": rng.choice([0.5, 1.0, 2.0, 33.0]),
            "row_offset": rng.choice([0, 2, 101]),
        }
        command["init"] = {
            "control": maybe(rng),
            "command_mode": maybe(rng),
            "native": maybe(rng),
            "zoom": rng.choice([1.0, 2.0, 4.0]),
            "center_x": rng.choice([0.2, 0.5, 0.8]),
            "center_y": rng.choice([0.2, 0.5, 0.8]),
        }
    return command


def rnd_cursor(rng):
    alphabet = "ab01:_-+./"
    return "".join(rng.choice(alphabet) for _ in range(rng.randrange(0, 70)))


def rnd_text_value(rng):
    kind = rng.randrange(5)
    if kind == 0:
        return rng.choice([1, 0, -1, 1.5, True, False, None])
    if kind == 1:
        return [rnd_ascii(rng, 4) for _ in range(rng.randrange(3))]
    if kind == 2:
        return {"x": rnd_ascii(rng, 4)}
    if kind == 3:
        return "x" * rng.choice([0, 1, 100, 4095, 4096, 4097])
    return "".join(rng.choice("ab\x00字 ") for _ in range(rng.randrange(8)))


def rnd_relative(rng):
    alphabet = "ab/\\._-"
    return "".join(rng.choice(alphabet) for _ in range(rng.randrange(0, 12)))


def rnd_fb_page(rng):
    count = rng.randrange(0, 24)
    entries = [
        {"name": rnd_ascii(rng, 12), "directory": maybe(rng), "size": rng.randrange(1 << 20),
         "modified": "", "modified_ms": None, "link": maybe(rng)}
        for _ in range(count)
    ]
    return {"op": "fb_page",
            "listing": {"path": "/p", "parent": "/", "entries": entries},
            "offset": rng.choice([0, 1, count, count + 1, count + 5]),
            "snapshot": rng.choice(["", "s", "tok", "x" * 65])}



def rnd_input_geometry(rng):
    width = rng.choice([1, 2, 3, 10, 100, 640, 1920, 0, -4])
    height = rng.choice([1, 2, 3, 10, 50, 480, 1080, 0, -4])
    region = {"x": rng.choice([0, 1, -5, 17, 4000]),
              "y": rng.choice([0, 1, -5, 23, 4000]),
              "width": rng.choice([0, 1, width, 1000, -2]),
              "height": rng.choice([0, 1, height, 1000, -2])}
    return {"width": width, "height": height,
            "source_width": rng.choice([width, 1, 2, 3840, 0]),
            "source_height": rng.choice([height, 1, 2, 2160, 0]),
            "region": region}


AUTOMATION_KEYS = ["A", "Z", "0", "9", "ENTER", "ESC", "F1", "F24", "SPACE",
                   "META", "CTRL", "SHIFT", "ALT", "QUOTE", "NUMPAD7",
                   "UNKNOWN", "a", "", "ENTER\u0000"]
AUTOMATION_BUTTONS = ["left", "right", "middle", "side", ""]
AUTOMATION_MODIFIERS = ["CTRL", "ALT", "SHIFT", "META", "BOGUS", "A"]


def rnd_coord(rng):
    return rng.choice([0, 0.5, 1, 2, 0.25, 99, 100, 1919, 1e6, -1, 1.5, 0.0])


def rnd_modifiers(rng):
    return [rng.choice(AUTOMATION_MODIFIERS) for _ in range(rng.randrange(0, 6))]


def rnd_automation_action(rng):
    kind = rng.choice(["move", "click", "click", "double_click", "mouse_down",
                       "mouse_up", "key_down", "key_up", "key_press", "key_press",
                       "hotkey", "type_text", "type_text", "scroll", "scroll",
                       "drag", "drag", "sequence", "bogus"])
    action = {"type": kind}
    if kind in ("move", "click", "double_click", "mouse_down", "mouse_up", "scroll"):
        action["x"] = rnd_coord(rng)
        action["y"] = rnd_coord(rng)
    if kind in ("click", "double_click", "mouse_down", "mouse_up", "drag"):
        if maybe(rng, 0.8):
            action["button"] = rng.choice(AUTOMATION_BUTTONS)
    if kind in ("move", "click", "double_click", "scroll", "drag", "key_press"):
        if maybe(rng, 0.4):
            action["modifiers"] = rnd_modifiers(rng)
    if kind in ("key_down", "key_up", "key_press"):
        action["key"] = rng.choice(AUTOMATION_KEYS)
        if maybe(rng, 0.3):
            action["duration_ms"] = rng.choice([-1, 0, 9, 10, 40, 30000, 30001])
    if kind == "hotkey":
        action["keys"] = [rng.choice(AUTOMATION_KEYS)
                          for _ in range(rng.choice([0, 1, 2, 3, 6, 7]))]
        if maybe(rng, 0.3):
            action["duration_ms"] = rng.choice([9, 10, 30, 30000, 30001])
    if kind == "type_text":
        action["text"] = rng.choice(["", "hello", "\u4e16\u754c", "a b", "x" * 16384,
                                      "x" * 16385, "line\nbreak", "nul\u0000inside"])
    if kind == "scroll":
        action["direction"] = rng.choice(["up", "down", "left", "right", "side", ""])
        if maybe(rng, 0.7):
            action["ticks"] = rng.choice([0, 1, 5, 10, 11])
    if kind == "drag":
        count = rng.choice([0, 1, 2, 3, 5, 128, 129])
        action["path"] = [{"x": rnd_coord(rng), "y": rnd_coord(rng)} for _ in range(count)]
        if maybe(rng, 0.6):
            action["duration_ms"] = rng.choice([99, 100, 500, 30000, 30001])
    if kind == "sequence":
        action["actions"] = [{"type": rng.choice(["click", "type_text", "key_press",
                                                  "key_down", "sequence"]),
                              "x": rnd_coord(rng), "y": rnd_coord(rng),
                              "text": "ab", "key": "A"}
                             for _ in range(rng.randrange(0, 10))]
        if maybe(rng, 0.4):
            action["interval_ms"] = rng.choice([-1, 0, 100, 500, 501])
    if maybe(rng, 0.12):
        action[rng.choice(["extra", "modifiers", "actions"])] = rng.choice([1, "x", [1]])
    return action


def rnd_automation(rng, op):
    if op == "auto_unlock":
        secret = rng.choice(["", "secret", "p\u00e4ss\u5b57", "x" * 255, "x" * 256,
                             "x" * 257, "tab\there", "nul\u0000here", "\r\n"])
        return {"op": op, "secret": secret, "macos": maybe(rng)}
    if op == "auto_sequence":
        actions = []
        for _ in range(rng.choice([0, 1, 2, 3, 8, 9])):
            if maybe(rng, 0.15):
                actions.append({"type": rng.choice(["sequence", "key_down", "key_up",
                                                    "mouse_down", "mouse_up"])})
            else:
                actions.append(rnd_automation_action(rng))
        action = {"type": "sequence", "actions": actions}
        if maybe(rng, 0.5):
            action["interval_ms"] = rng.choice([-1, 0, 50, 100, 500, 501])
        return {"op": op, "action": action, "geometry": rnd_input_geometry(rng)}
    return {"op": op, "action": rnd_automation_action(rng),
            "geometry": rnd_input_geometry(rng)}

def rnd_command(rng):
    op = rng.choice(
        ["ra_encode"] * 4 + ["ra_make_host", "ver_parse", "ver_valid", "ver_newer",
         "ver_available", "ver_platform", "ver_numeric", "ver_date", "ver_newer_date",
         "file_encode_chunk", "file_decode_chunk", "file_cancel", "file_ack_encode",
         "file_ack_decode", "preview_parse", "preview_to_json", "prefs_parse",
         "webclip_valid", "webclip_send", "webclip_receive", "stream_resolve",
         "stream_registered", "cursor_events", "retry_events", "ra_relative_mouse",
         "layout_update", "layout_update", "layout_update",
         "relative_mouse_events", "relative_mouse_events", "video_timing",
         "proto_privacy", "proto_sas", "proto_relative_mouse",
         "proto_video_settings", "proto_resolution", "game_input_events",
         "game_input_events", "game_input_events", "cursor_display_scale",
         "device_trust", "device_trust",
         "ft_session", "ft_session", "ft_session",
         "term_status", "term_status", "term_metrics", "term_metrics",
         "term_render", "term_render", "term_render",
         "term_sixel", "term_sixel", "sixel_reply",
         "kitty", "kitty", "kitty_ack",
         "term_input", "term_input", "term_input",
         "fb_cursor", "fb_cursor", "fb_text", "fb_text", "fb_wire",
         "fb_page", "fb_page", "fb_page",
         "auto_steps", "auto_steps", "auto_steps", "auto_steps",
         "auto_sequence", "auto_sequence", "auto_unlock", "auto_unlock"]
    )
    if op == "relative_mouse_events":
        return {"op": op, "moves": [[rnd_float(rng), rnd_float(rng)]
                                    for _ in range(rng.randrange(8))]}
    if op == "video_timing":
        return {"op": op, "captured_us": rng.randrange(0, 10_000_000),
                "received_us": rng.randrange(0, 10_000_000),
                "submitted_us": rng.randrange(-1_000, 10_000_000)}
    if op == "proto_privacy":
        return {"op": op, "flag": rng.choice([-1, 0, 1, 2, 3, 4, rng.randrange(-10, 10)]),
                "block_local_input": maybe(rng)}
    if op == "proto_sas":
        return {"op": op}
    if op == "proto_relative_mouse":
        return {"op": op, "flag": rng.choice([-1, 0, 1, 7, 8, 9, rng.randrange(-2, 10)]),
                "dx": rnd_float(rng), "dy": rnd_float(rng), "wheel": rng.randrange(-240, 241)}
    if op == "proto_video_settings":
        return {"op": op, "quality": rng.randrange(-1, 4), "frame_rate": rng.choice(FRAME_RATES),
                "preference": rng.randrange(0, 4), "request_id": rng.randrange(1 << 32)}
    if op == "proto_resolution":
        return {"op": op, "display_id": rng.randrange(-1, 32),
                "display_key": rng.choice(["", "built-in", "ext", rnd_text(rng, 8)]),
                "width": rng.choice([0, 1, 1920, 2560, 32768, -1]),
                "height": rng.choice([0, 1, 1080, 1600, 32768, -1]),
                "request_id": rng.randrange(1 << 32)}
    if op == "game_input_events":
        return rnd_game_events(rng)
    if op == "cursor_display_scale":
        return rnd_display_scale(rng)
    if op == "device_trust":
        return rnd_device_trust(rng)
    if op == "ft_session":
        return rnd_ft_session(rng)
    if op == "term_status":
        return rnd_term_status(rng)
    if op == "term_metrics":
        return rnd_term_metrics(rng)
    if op == "term_render":
        return rnd_term_render(rng)
    if op == "term_sixel":
        return rnd_term_sixel(rng)
    if op == "sixel_reply":
        return rnd_sixel_reply(rng)
    if op == "kitty":
        return rnd_kitty(rng)
    if op == "kitty_ack":
        return rnd_kitty_ack(rng)
    if op == "term_input":
        return rnd_term_input(rng)
    if op == "fb_cursor":
        return {"op": op, "cursor": rnd_cursor(rng)}
    if op == "fb_text":
        return {"op": op, "key": "a", "value": {"a": rnd_text_value(rng)}}
    if op == "fb_wire":
        return {"op": op, "relative": rnd_relative(rng), "windows": maybe(rng)}
    if op == "fb_page":
        return rnd_fb_page(rng)
    if op in ("auto_steps", "auto_sequence", "auto_unlock"):
        return rnd_automation(rng, op)
    if op == "layout_update":
        return {"op": op, "request": dumps(rnd_layout_request(rng))}
    if op == "ra_encode":
        return {"op": op, "spec": rnd_encode_spec(rng)}
    if op == "ra_make_host":
        return {"op": op, "host_name": rng.choice(["Host", "字" * rng.randrange(1, 20), rnd_text(rng, 60)]),
                "displays": [{"name": rnd_text(rng, 10), "left": 0, "top": 0, "right": 1920, "bottom": 1080}
                             for _ in range(rng.randrange(3))],
                "supports_privacy_screen": maybe(rng), "app_version": rng.choice(["", "1.5.3", "1.5.3-2-20260928"]),
                "platform": rng.choice(PLATFORMS)}
    if op == "ver_parse":
        return {"op": op, "json": dumps(rnd_version_info(rng))}
    if op == "ver_valid":
        return {"op": op, "version": rnd_version(rng)}
    if op == "ver_newer":
        return {"op": op, "current": rnd_version(rng), "latest": rnd_version(rng),
                "date": rng.choice(["", "2026-09-28"]), "patch": rng.choice([-1, 0, 1, 2])}
    if op == "ver_available":
        return {"op": op, "current": rnd_version(rng),
                "latest": {"version": rnd_version(rng), "release_date": "2026-09-28", "patch": rng.choice([-1, 0, 1])}}
    if op == "ver_platform":
        manifest = dumps({"downloads": {p: rnd_version_info(rng) for p in ["ios", "android", "harmonyos"]}})
        return {"op": op, "current": rnd_version(rng), "manifest": manifest, "platform": rng.choice(["ios", "android", "harmonyos", "windows"])}
    if op in ("ver_numeric", "ver_date"):
        return {"op": op, "version": rnd_version(rng)}
    if op == "ver_newer_date":
        return {"op": op, "a": rng.choice(["", "2026-09-28", "2025-01-01"]), "b": rng.choice(["", "2026-09-28", "2025-01-01"])}
    if op == "file_encode_chunk":
        total = rng.randrange(64)
        offset = rng.randrange(total + 1)
        size = rng.randrange(total - offset + 1)
        return {"op": op, "file_id": rng.randrange(1 << 32), "offset": offset, "total": total,
                "data": bytes(rng.randrange(256) for _ in range(size)).hex(),
                "name": rng.choice([None, "a.txt", "文件.txt", rnd_text(rng, 8)]),
                "first": maybe(rng), "last": maybe(rng)}
    if op == "file_decode_chunk":
        total = rng.randrange(64)
        offset = rng.randrange(total + 1)
        size = rng.randrange(total - offset + 1)
        data = bytes(rng.randrange(256) for _ in range(size))
        name = bytes(rng.randrange(256) for _ in range(rng.randrange(8)))
        first, last = maybe(rng), maybe(rng)
        flags = (1 if first else 0) | (2 if last else 0)
        header = struct.pack("<IIQQIHB", 0x4A4E544D, rng.randrange(1 << 32), offset, total, len(data), len(name), flags)
        raw = header + name + data
        if maybe(rng, 0.2):
            raw = raw[: rng.randrange(len(raw) + 1)]
        return {"op": op, "hex": raw.hex()}
    if op == "file_cancel":
        return {"op": op, "file_id": rng.randrange(1 << 32), "total": rng.randrange(1 << 40)}
    if op == "file_ack_encode":
        return {"op": op, "magic": rng.choice([0x4A4E5443, 0, rng.randrange(1 << 32)]),
                "file_id": rng.randrange(1 << 32), "acked_offset": rng.randrange(1 << 40),
                "total_size": rng.randrange(1 << 40), "flags": rng.randrange(1 << 32)}
    if op == "file_ack_decode":
        raw = struct.pack("<IIQQI", rng.choice([0x4A4E5443, 0, rng.randrange(1 << 32)]),
                          rng.randrange(1 << 32), rng.randrange(1 << 40), rng.randrange(1 << 40), rng.randrange(1 << 32))
        if maybe(rng, 0.2):
            raw = raw[: rng.randrange(len(raw) + 1)]
        return {"op": op, "hex": raw.hex()}
    if op == "preview_parse":
        version = rng.choice([1, 2, 3])
        sub = {"type": rng.choice(["deskhub_preview", "other"]), "version": version,
               "request_id": rng.choice([0, 1, rng.randrange(1 << 32)]),
               "fps": rng.choice([0, 1, 8, 15, 60, 7]),
               "quality": rng.choice([0, 1, 2, 3]),
               "frame_rate": rng.choice(FRAME_RATES + [45]),
               "preference": rng.choice([0, 1, 2, 3])}
        if version == 2:
            sub["width"] = rng.choice([0, 1, 2, 2560, 16384, 20000])
            sub["height"] = rng.choice([0, 1, 2, 1600, 16384, 20000])
        if maybe(rng):
            sub["audio"] = maybe(rng)
        if maybe(rng):
            sub["max_bitrate_bps"] = rng.choice([0, 8_000_000, 100_000_001])
        return {"op": op, "json": dumps(sub)}
    if op == "preview_to_json":
        sub = {"request_id": rng.randrange(1 << 32), "fps": rng.choice([0, 1, 8, 15, 60]),
               "quality": rng.randrange(3), "frame_rate": rng.choice(FRAME_RATES),
               "preference": rng.randrange(3), "audio": maybe(rng), "version": rng.choice([1, 2])}
        if sub["version"] == 2:
            sub["width"] = rng.choice([0, 2, 2560])
            sub["height"] = rng.choice([0, 2, 1600])
        if maybe(rng):
            sub["max_bitrate_bps"] = rng.choice([0, 8_000_000, None])
        return {"op": op, "sub": sub}
    if op == "prefs_parse":
        values = [rnd_preference(rng) for _ in range(rng.randrange(4))]
        if maybe(rng, 0.1):
            values.append(dict(values[0]) if values else rnd_preference(rng))
        return {"op": op, "text": dumps(values) if maybe(rng, 0.9) else "{}"}
    if op == "webclip_valid":
        raw = bytes(rng.randrange(256) for _ in range(rng.randrange(12)))
        if maybe(rng, 0.5):
            raw = rng.choice(["hello", "世界", "a" * 40]).encode()
        command = {"op": op, "hex": raw.hex()}
        if maybe(rng):
            command["limit"] = rng.choice([0, 1, 5, 100, 128 * 1024])
        return command
    if op == "webclip_send":
        text = rng.choice(["hello", "世界", "", "a" * 100, rnd_text(rng, 30)]).encode()
        return {"op": op, "text": text.hex(), "id": rng.randrange(1 << 32),
                "message_limit": rng.choice([0, 16, 17, 100, 65536])}
    if op == "webclip_receive":
        frames = []
        for _ in range(rng.randrange(4)):
            kind = rng.choice([1, 1, 1, 8, 4])
            payload = bytes(rng.randrange(256) for _ in range(rng.randrange(8)))
            frames.append((struct.pack("<IIII", kind, rng.randrange(1 << 32),
                                       rng.randrange(20), rng.randrange(20)) + payload).hex())
        command = {"op": op, "frames": frames}
        if maybe(rng):
            command["limit"] = rng.choice([0, 1, 10, 128 * 1024])
        return command
    if op == "stream_resolve":
        return {"op": op, "reported": rng.choice([None, "", "Display1", "Display2", "invalid"]),
                "count": rng.randrange(4), "preferred": rng.randrange(-1, 4),
                "previous": rng.choice(["", "Display1", "Display2", "invalid"])}
    if op == "stream_registered":
        return {"op": op, "id": rng.choice(["", "Display1", "Display2", "Display3", "display1"]), "count": rng.randrange(4)}
    if op == "cursor_events":
        events = []
        for _ in range(rng.randrange(8)):
            kind = rng.choice(["observe", "note_input", "resolve"])
            event = {"op": kind, "now": rng.randrange(6000)}
            if kind == "observe":
                event["state"] = rnd_cursor_state(rng)
            if kind == "resolve":
                event["platform"] = rng.choice(PLATFORMS)
            events.append(event)
        return {"op": op, "events": events}
    if op == "retry_events":
        return {"op": op, "events": [{"now": rng.randrange(40000), "waiting": maybe(rng)}
                                     for _ in range(rng.randrange(10))]}
    return {"op": op}


OPTIONAL_KEYS = {
    "seq", "relative", "dx", "dy", "display", "wheel_delta", "position_valid",
    "render_mode", "hidden_reason", "image_id", "accepted", "audio",
    "max_bitrate_bps", "hevc_timeout_stream", "pixel_size", "modes",
    "separate_cursor", "local_unlock_revision", "interactive_stage", "reason",
    "app_version", "platform", "position_update", "display_id", "visible", "x",
    "y", "visual_offset_x", "visual_offset_y", "scale_factor", "host_name",
    "display_num", "displays", "preferred_display_resolutions",
}


def drop_optional(rng, value, probability=0.15):
    if isinstance(value, dict):
        return {
            key: drop_optional(rng, item, probability)
            for key, item in value.items()
            if not (key in OPTIONAL_KEYS and maybe(rng, probability))
        }
    if isinstance(value, list):
        return [drop_optional(rng, item, probability) for item in value]
    return value


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--count", type=int, default=3000)
    args = parser.parse_args()
    if not ORACLE.exists() or not TWIN.exists():
        sys.exit("build first: ./run.sh")

    rng = random.Random(args.seed)
    commands = [rnd_command(rng) for _ in range(args.count)]
    lines = [dumps(command) for command in commands]
    oracle_lines = run(ORACLE, lines)

    # Feed the oracle's own encodings back as decode inputs, with optional
    # fields dropped at random to exercise defaults.
    decode_lines = []
    for command, out in zip(commands, oracle_lines):
        if command.get("op") != "ra_encode":
            continue
        try:
            wire = json.loads(out).get("out", "")
        except json.JSONDecodeError:
            continue
        if not wire:
            continue
        for _ in range(2):
            value = drop_optional(rng, json.loads(wire))
            decode_lines.append(dumps({"op": "ra_decode", "json": dumps(value)}))

    all_lines = lines + decode_lines
    expected = run(ORACLE, all_lines)
    actual = run(TWIN, all_lines)
    if len(expected) != len(all_lines) or len(actual) != len(all_lines):
        sys.exit(f"line count mismatch: input {len(all_lines)} oracle {len(expected)} rust {len(actual)}")
    for index, (want, got) in enumerate(zip(expected, actual)):
        if want != got:
            print(f"mismatch at line {index + 1}", file=sys.stderr)
            print(f"  command: {all_lines[index]}", file=sys.stderr)
            print(f"  oracle:  {want}", file=sys.stderr)
            print(f"  rust:    {got}", file=sys.stderr)
            sys.exit(1)
    print(f"fuzz: seed {args.seed}, {len(all_lines)} commands, all lines identical")


if __name__ == "__main__":
    main()
