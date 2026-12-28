#!/usr/bin/env python3
"""Experiment 3 main process: a preview page with a canvas node; measures frame loop throughput.

Environment:
  WST_CANVAS_FORMAT = rgbaFile | rgbaBase64
  WST_CANVAS_FRAMES = number of frames to request (default 240)
  WST_CANVAS_HALF   = "1" to reply with half resolution (Winc scales up)
  WST_CANVAS_CAP    = cap the longest side of the replied frame
  WST_CANVAS_PACE_MS = sleep between frames (default 0)
"""
import base64
import json
import os
import sys
import time

LOG_PATH = os.path.join(os.environ.get("HOME", "/tmp"), "canvas-probe.log")
FORMAT = os.environ.get("WST_CANVAS_FORMAT", "rgbaFile")
MAX_FRAMES = int(os.environ.get("WST_CANVAS_FRAMES", "240"))
HALF = os.environ.get("WST_CANVAS_HALF", "") == "1"
CAP = int(os.environ.get("WST_CANVAS_CAP", "0"))
PACE_MS = float(os.environ.get("WST_CANVAS_PACE_MS", "0"))
LOG = open(LOG_PATH, "a", buffering=1)


def log(msg):
    LOG.write(f"{time.time():.3f} {msg}\n")


def read_message():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        name, _, value = line.partition(b":")
        if name.lower() == b"content-length":
            length = int(value)
    if length is None:
        return None
    return json.loads(sys.stdin.buffer.read(length))


def send(msg):
    body = json.dumps(msg, separators=(",", ":")).encode("utf-8")
    out = sys.stdout.buffer
    out.write(b"Content-Length: %d\r\n\r\n" % len(body))
    out.write(body)
    out.flush()


state = {
    "page": None,
    "tab": None,
    "frames": 0,
    "start": None,
    "last_recv": None,
    "intervals": [],
    "latencies": [],
    "events": 0,
    "first": None,
    "summarized": False,
}


def summary():
    iv = state["intervals"]
    lat = state["latencies"]
    if iv:
        avg = sum(iv) / len(iv)
        log(
            "SUMMARY frames={} size={}x{} format={} half={} pace_ms={} avg_interval_ms={:.3f} "
            "min={:.3f} max={:.3f} fps={:.1f} avg_reply_ms={:.3f} max_reply_ms={:.3f} events={}".format(
                state["frames"],
                state["first"][0],
                state["first"][1],
                FORMAT,
                HALF,
                PACE_MS,
                avg * 1000,
                min(iv) * 1000,
                max(iv) * 1000,
                len(iv) / sum(iv),
                sum(lat) / len(lat) * 1000,
                max(lat) * 1000,
                state["events"],
            )
        )


def main():
    log(f"START pid={os.getpid()} format={FORMAT} frames={MAX_FRAMES} half={HALF} pace_ms={PACE_MS}")
    while True:
        msg = read_message()
        if msg is None:
            log("EOF")
            return
        method = msg.get("method")
        mid = msg.get("id")
        params = msg.get("params") or {}
        if method == "winc/initialize":
            caps = params.get("capabilities") or {}
            log("initialize protocol={} version={} canvas_cap={}".format(
                params.get("protocol"), params.get("version"),
                json.dumps(caps.get("canvas"), ensure_ascii=False)[:800]))
        elif method == "winc/pageOpened":
            state["page"] = params.get("page")
            state["tab"] = params.get("tab")
            log("pageOpened {}".format(json.dumps(params, ensure_ascii=False)[:500]))
            send({
                "jsonrpc": "2.0",
                "method": "winc/render",
                "params": {
                    "page": state["page"],
                    "tab": state["tab"],
                    "nodes": [{"type": "canvas", "id": "main", "version": 1, "formats": [FORMAT]}],
                },
            })
            log("sent winc/render (canvas formats=[{}])".format(FORMAT))
        elif method == "winc/pageClosed":
            log("pageClosed")
        elif method == "winc/canvasFrame":
            now = time.perf_counter()
            if state["start"] is None:
                state["start"] = now
            if state["last_recv"] is not None:
                state["intervals"].append(now - state["last_recv"])
            state["last_recv"] = now
            n = state["frames"]
            state["frames"] = n + 1
            w = int(params["width"])
            h = int(params["height"])
            fmt = params.get("format")
            canvas_id = params.get("id", "main")
            events = params.get("events") or []
            state["events"] += len(events)
            if state["first"] is None:
                state["first"] = (w, h)
                log("first canvasFrame params {}".format(json.dumps(params, ensure_ascii=False)[:500]))
            if HALF:
                rw, rh = max(1, w // 2), max(1, h // 2)
            elif CAP > 0 and max(w, h) > CAP:
                scale = CAP / max(w, h)
                rw, rh = max(1, int(w * scale)), max(1, int(h * scale))
            else:
                rw, rh = w, h
            pixels = bytes(((n * 7) % 256, (n * 13) % 256, (n * 29) % 256, 255)) * (rw * rh)
            if fmt == "rgbaFile":
                target = params["target"]
                with open(target["path"], "wb") as f:
                    f.write(pixels)
                result = {"width": rw, "height": rh, "token": target["token"], "bytes": len(pixels)}
            else:
                result = {"width": rw, "height": rh, "data": base64.b64encode(pixels).decode("ascii")}
            send({"jsonrpc": "2.0", "id": mid, "result": result})
            latency = time.perf_counter() - now
            state["latencies"].append(latency)
            if n < 3 or n % 60 == 0:
                log(f"frame {n} {w}x{h}->{rw}x{rh} fmt={fmt} reply_ms={latency * 1000:.2f} events={len(events)}")
            if state["frames"] < MAX_FRAMES:
                if PACE_MS > 0:
                    time.sleep(PACE_MS / 1000.0)
                send({"jsonrpc": "2.0", "method": "winc/redrawCanvas",
                      "params": {"page": state["page"], "tab": state["tab"], "id": canvas_id}})
            elif not state["summarized"]:
                state["summarized"] = True
                summary()
        elif method == "winc/exit":
            log("exit")
            return
        elif mid is not None:
            log(f"unhandled request {method}")
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "unhandled"}})
        else:
            if method not in ("winc/settingsChanged", "winc/activeEditorChanged", "winc/focused", "winc/scrolled"):
                log(f"notification {method}")


main()
