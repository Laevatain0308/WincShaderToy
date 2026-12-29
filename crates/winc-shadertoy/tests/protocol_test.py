#!/usr/bin/env python3
"""Protocol-level test of the renderer host process (winc-shadertoy) with a fake Winc peer.

Usage: python3 crates/winc-shadertoy/tests/protocol_test.py [path/to/binary]
"""
import json
import os
import queue
import subprocess
import sys
import tempfile
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target", "debug", "winc-shadertoy")

WAVE = """void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    float t = iTime * 0.7;
    float v = sin(uv.x * 8.0 + t) * cos(uv.y * 8.0 - t);
    vec3 col = 0.5 + 0.5 * cos(t + uv.xyx + vec3(0.0, 2.0, 4.0));
    col *= 0.6 + 0.4 * v;
    fragColor = vec4(col, 1.0);
}
"""


class FakeWinc:
    def __init__(self, workdir):
        env = dict(os.environ)
        env["WST_LOG"] = os.path.join(workdir, "host.log")
        self.proc = subprocess.Popen(
            [BIN], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env, cwd=workdir
        )
        self.inbox = queue.Queue()
        self.next_id = 100
        self.workdir = workdir
        threading.Thread(target=self._reader, daemon=True).start()

    def _reader(self):
        stream = self.proc.stdout
        while True:
            length = None
            while True:
                line = stream.readline()
                if not line:
                    self.inbox.put(None)
                    return
                line = line.strip()
                if not line:
                    break
                name, _, value = line.partition(b":")
                if name.lower() == b"content-length":
                    length = int(value)
            if length is None:
                continue
            message = json.loads(stream.read(length))
            message["_t"] = time.perf_counter()
            self.inbox.put(message)

    def send(self, message):
        body = json.dumps(message).encode()
        self.proc.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        self.proc.stdin.flush()

    def notify(self, method, params):
        self.send({"jsonrpc": "2.0", "method": method, "params": params})

    def request(self, method, params):
        rid = self.next_id
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        deadline = time.perf_counter() + 5
        held = []
        while time.perf_counter() < deadline:
            message = self.inbox.get(timeout=max(0.01, deadline - time.perf_counter()))
            if message is None:
                raise RuntimeError("host closed")
            if message.get("id") == rid:
                for item in held:
                    self.inbox.put(item)
                return message
            held.append(message)
        raise TimeoutError(method)

    def wait_for(self, predicate, timeout=3.0):
        deadline = time.perf_counter() + timeout
        held = []
        while time.perf_counter() < deadline:
            try:
                message = self.inbox.get(timeout=max(0.01, deadline - time.perf_counter()))
            except queue.Empty:
                break
            if message is None:
                break
            if predicate(message):
                for item in held:
                    self.inbox.put(item)
                return message
            held.append(message)
        for item in held:
            self.inbox.put(item)
        return None

    def drain(self):
        items = []
        while True:
            try:
                items.append(self.inbox.get_nowait())
            except queue.Empty:
                return items


def stats(pixels):
    count = len(pixels) // 4
    if count == 0:
        return 0.0, 0.0, 0
    lit = sum(1 for i in range(0, len(pixels), 4) if max(pixels[i], pixels[i + 1], pixels[i + 2]) > 8)
    total = sum(pixels[i] for i in range(0, len(pixels), 4)) / count
    return lit / count, total, len(set(pixels))


def pixel(data, width, x, y):
    index = (y * width + x) * 4
    if index + 4 > len(data):
        return (0, 0, 0, 0)
    return tuple(data[index:index + 4])


def near(rgb, expected, tol=4):
    return all(abs(rgb[i] - expected[i]) <= tol for i in range(3))


def make_png(path, width, height, rows):
    import struct
    import zlib

    raw = b"".join(
        b"\x00" + b"".join(bytes(pixel_value) for pixel_value in row) for row in rows
    )

    def chunk(tag, data):
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        )

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    open(path, "wb").write(
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(raw))
        + chunk(b"IEND", b"")
    )


def main():
    failed = []

    def check(name, cond, detail=""):
        print(f"[{'PASS' if cond else 'FAIL'}] {name} {detail}")
        if not cond:
            failed.append(name)

    with tempfile.TemporaryDirectory(prefix="winc-shadertoy-test-") as workdir:
        doc_path = os.path.join(workdir, "wave.glsl")
        open(doc_path, "w").write(WAVE)
        winc = FakeWinc(workdir)

        winc.notify("winc/initialize", {
            "protocol": 1, "version": "0.4.0", "plugin": "laevatain.shadertoy", "locale": "zh-CN",
            "capabilities": {"canvas": {"version": 1}}, "settings": {"maxDimension": 256, "fps": 60},
            "workspace": None, "folders": [], "window": 1,
        })
        winc.notify("winc/documentOpened", {
            "document": 1, "revision": 1, "name": "wave.glsl", "path": doc_path, "remote": None,
            "language": "glsl", "readOnly": False, "modified": False, "text": WAVE,
        })
        winc.notify("winc/pageOpened", {
            "page": "preview", "tab": 2, "width": 500.0, "height": 600.0, "path": None, "remote": None,
            "preview": {"document": 1, "revision": 1, "language": "glsl"},
        })

        render = winc.wait_for(lambda m: m.get("method") == "winc/render")
        nodes = (render or {}).get("params", {}).get("nodes", [])
        canvas = next((node for node in nodes if node.get("type") == "canvas"), None)
        check("page.renderCanvas", canvas is not None and canvas.get("id") == "canvas" and canvas.get("formats") == ["rgbaFile"] and "height" not in canvas, str(canvas))
        check("page.canvasOnly", len(nodes) == 1 and all(node.get("type") == "canvas" for node in nodes), str(nodes))

        manifest = json.load(open(os.path.join(ROOT, "..", "..", "plugin.json")))
        check("manifest.noButtons", not manifest.get("contributes", {}).get("buttons"), str(manifest.get("contributes", {}).get("buttons")))

        frame_path = os.path.join(workdir, "frame1.rgba")
        reply = winc.request("winc/canvasFrame", {
            "page": "preview", "tab": 2, "id": "canvas", "width": 400, "height": 300, "scale": 1.0,
            "initial": True, "events": [], "format": "rgbaFile",
            "target": {"path": frame_path, "token": 7, "remote": None},
        })
        result = reply.get("result", {})
        check("frame.response", result.get("token") == 7 and result.get("width") == 256 and result.get("height") == 192 and result.get("bytes") == 256 * 192 * 4, str(result))
        pixels = open(frame_path, "rb").read() if os.path.exists(frame_path) else b""
        lit, avg, distinct = stats(pixels)
        check("frame.pixels", len(pixels) == 256 * 192 * 4 and lit > 0.9 and distinct > 100, f"lit={lit:.2f} avg={avg:.1f} distinct={distinct}")
        hash1 = hash(pixels)

        redraw = winc.wait_for(lambda m: m.get("method") == "winc/redrawCanvas", timeout=1.0)
        check("redraw.scheduled", redraw is not None and redraw["params"]["tab"] == 2 and redraw["params"]["id"] == "canvas", "")
        if redraw:
            sent = redraw["_t"]
            reply2 = winc.request("winc/canvasFrame", {
                "page": "preview", "tab": 2, "id": "canvas", "width": 400, "height": 300, "scale": 1.0,
                "initial": False, "events": [], "format": "rgbaFile",
                "target": {"path": os.path.join(workdir, "frame2.rgba"), "token": 8, "remote": None},
            })
            check("frame.second", "result" in reply2 and reply2["result"].get("token") == 8, str(reply2.get("result")))
            pixels2 = open(os.path.join(workdir, "frame2.rgba"), "rb").read()
            check("frame.animates", hash(pixels2) != hash1, "")

        # 渲染循环持续：取完一帧后还会继续调度下一帧。
        next_redraw = winc.wait_for(lambda m: m.get("method") == "winc/redrawCanvas", timeout=1.0)
        check("redraw.continuous", next_redraw is not None, "")

        # 根文档的静态 GLSL 错误由语言服务器经 Winc 的 LSP 诊断显示；主进程不重复报告。
        broken = "void mainImage(out vec4 c, in vec2 p) {\n    c = vec4(undeclared_symbol, 0.0, 0.0, 1.0);\n}\n"
        winc.notify("winc/documentChanged", {"document": 1, "revision": 2, "modified": True, "text": broken})
        time.sleep(0.16)
        reply4 = winc.request("winc/canvasFrame", {
            "page": "preview", "tab": 2, "id": "canvas", "width": 200, "height": 150, "scale": 1.0,
            "initial": False, "events": [], "format": "rgbaFile",
            "target": {"path": os.path.join(workdir, "frame4.rgba"), "token": 10, "remote": None},
        })
        duplicate = winc.wait_for(
            lambda m: m.get("method") == "winc/setDiagnostics" and m["params"]["files"][0].get("revision") == 2,
            timeout=0.35,
        )
        check("diagnostics.rootErrorsDeferredToLsp", duplicate is None, str(duplicate))
        check("diagnostics.stillRendersLastProgram", "result" in reply4, "")
        page_redraw = winc.wait_for(lambda m: m.get("method") == "winc/render", timeout=0.3)
        check("diagnostics.noPreviewStatus", page_redraw is None, str(page_redraw))

        # 增量改动修复后渲染恢复；主进程同样不发送重复的静态诊断。
        winc.notify("winc/documentChanged", {
            "document": 1, "revision": 3, "modified": True, "baseRevision": 2,
            "changes": [{"start": {"line": 2, "column": 14}, "end": {"line": 2, "column": 31}, "text": "0.5"}],
        })
        time.sleep(0.16)
        reply5 = winc.request("winc/canvasFrame", {
            "page": "preview", "tab": 2, "id": "canvas", "width": 200, "height": 150, "scale": 1.0,
            "initial": False, "events": [], "format": "rgbaFile",
            "target": {"path": os.path.join(workdir, "frame5.rgba"), "token": 11, "remote": None},
        })
        fixed_dup = winc.wait_for(
            lambda m: m.get("method") == "winc/setDiagnostics" and m["params"]["files"][0].get("revision") == 3,
            timeout=0.25,
        )
        check("diagnostics.fixedStaysQuiet", fixed_dup is None, str(fixed_dup))
        pixels5 = open(os.path.join(workdir, "frame5.rgba"), "rb").read()
        lit5, _, _ = stats(pixels5)
        check("incremental.fixedRenders", "result" in reply5 and lit5 > 0.5, f"lit={lit5:.2f}")

        # 主进程只报告渲染侧问题（例如缺失纹理），行号经 #version / precision / 指令行映射回原文件。
        versioned = "#version 300 es\nprecision highp float;\nvoid mainImage(out vec4 c, in vec2 p) {\n    vec2 uv = p / iResolution.xy;\n    c = vec4(texture(iChannel0, uv).rgb, 1.0);\n}\n#iChannel0 \"missing_texture.png\"\n"
        winc.notify("winc/documentChanged", {"document": 1, "revision": 4, "modified": True, "text": versioned})
        time.sleep(0.16)
        winc.request("winc/canvasFrame", {
            "page": "preview", "tab": 2, "id": "canvas", "width": 200, "height": 150, "scale": 1.0,
            "initial": False, "events": [], "format": "rgbaFile",
            "target": {"path": os.path.join(workdir, "frame6.rgba"), "token": 12, "remote": None},
        })
        diag6 = winc.wait_for(
            lambda m: m.get("method") == "winc/setDiagnostics" and m["params"]["files"][0].get("revision") == 4 and m["params"]["files"][0]["items"],
            timeout=1.0,
        )
        items6 = diag6["params"]["files"][0]["items"] if diag6 else []
        check("diagnostics.hostLineMappingWithVersion",
              bool(items6) and items6[0]["start"]["line"] == 7 and "failed to load texture" in items6[0]["message"]
              and items6[0]["severity"] == "error", str(items6[:1]))

        # ---- Phase 2：ShaderToy 指令（#iChannelN / 多 pass / self 反馈 / #iUniform / #include / #iVertex）----
        winc.notify("winc/pageClosed", {"page": "preview", "tab": 2})
        winc.notify("winc/documentClosed", {"document": 1})
        time.sleep(0.05)
        winc.drain()

        next_doc = [10]
        next_tab = [20]

        def open_scene(text, filename):
            doc_id = next_doc[0]
            next_doc[0] += 1
            tab = next_tab[0]
            next_tab[0] += 1
            path = os.path.join(workdir, filename)
            open(path, "w").write(text)
            winc.notify("winc/documentOpened", {
                "document": doc_id, "revision": 1, "name": filename, "path": path, "remote": None,
                "language": "glsl", "readOnly": False, "modified": False, "text": text,
            })
            winc.notify("winc/pageOpened", {
                "page": "preview", "tab": tab, "width": 500.0, "height": 600.0, "path": None, "remote": None,
                "preview": {"document": doc_id, "revision": 1, "language": "glsl"},
            })
            winc.wait_for(lambda m: m.get("method") == "winc/render" and m["params"]["tab"] == tab, timeout=2.0)
            return doc_id, tab, path

        def close_scene(doc_id, tab):
            winc.notify("winc/pageClosed", {"page": "preview", "tab": tab})
            winc.notify("winc/documentClosed", {"document": doc_id})
            time.sleep(0.03)
            winc.drain()

        def grab(tab, name, token, events=None, width=200, height=150, scale=1.0):
            out = os.path.join(workdir, name)
            reply = winc.request("winc/canvasFrame", {
                "page": "preview", "tab": tab, "id": "canvas", "width": width, "height": height, "scale": scale,
                "initial": False, "events": events or [], "format": "rgbaFile",
                "target": {"path": out, "token": token, "remote": None},
            })
            data = open(out, "rb").read() if os.path.exists(out) else b""
            result = reply.get("result", {})
            return data, result.get("width", 0), result.get("height", 0)

        # 1) 坐标原点 / iFrame 从 0 开始。
        orientation_shader = """void mainImage(out vec4 c, in vec2 p) {
    vec3 col = p.y < iResolution.y * 0.5 ? vec3(1.0, 0.0, 0.0) : vec3(0.0, 0.0, 1.0);
    if (iFrame == 0 && p.x < iResolution.x * 0.5) col = vec3(0.0, 1.0, 0.0);
    c = vec4(col, 1.0);
}
"""
        doc_id, tab, _ = open_scene(orientation_shader, "orientation.glsl")
        data1, w1, h1 = grab(tab, "p2_orient1.rgba", 100)
        top_left = pixel(data1, w1, 20, 20)
        top_right = pixel(data1, w1, w1 - 20, 20)
        bottom_left = pixel(data1, w1, 20, h1 - 20)
        bottom_right = pixel(data1, w1, w1 - 20, h1 - 20)
        check("shadertoy.orientation",
              near(top_right, (0, 0, 255)) and near(bottom_right, (255, 0, 0)) and near(top_left, (0, 255, 0)),
              f"tl={top_left} tr={top_right} bl={bottom_left} br={bottom_right}")
        data2, w2, _ = grab(tab, "p2_orient2.rgba", 101)
        check("shadertoy.iframeStartsAtZero", near(top_left, (0, 255, 0)) and near(pixel(data2, w2, 20, 20), (0, 0, 255)),
              f"frame0={top_left} frame1={pixel(data2, w2, 20, 20)}")
        close_scene(doc_id, tab)

        # 2) #iUniform：std140 布局与默认值。
        uniform_shader = """#iUniform float a = 1.0
#iUniform vec2 b = vec2(0.5, 0.25)
#iUniform vec3 c = vec3(0.1, 0.2, 0.3)
#iUniform float d = 0.75
#iUniform int n = 2
void mainImage(out vec4 o, in vec2 p) {
    o = vec4(b.x, c.z, d, float(n) / 4.0);
}
"""
        doc_id, tab, _ = open_scene(uniform_shader, "uniforms.glsl")
        data, w, h = grab(tab, "p2_uniform.rgba", 102)
        color = pixel(data, w, w // 2, h // 2)
        check("uniform.defaults", near(color, (128, 77, 191), 5), str(color))
        close_scene(doc_id, tab)

        # 3) #include：读取相对路径的包含文件。
        os.makedirs(os.path.join(workdir, "lib"), exist_ok=True)
        open(os.path.join(workdir, "lib", "common.glsl"), "w").write(
            "vec3 included_tint() {\n    return vec3(0.0, 0.5, 1.0);\n}\n"
        )
        include_shader = """#include "lib/common.glsl"
void mainImage(out vec4 c, in vec2 p) {
    c = vec4(included_tint(), 1.0);
}
"""
        doc_id, tab, _ = open_scene(include_shader, "include_main.glsl")
        data, w, h = grab(tab, "p2_include.rgba", 103)
        check("include.render", near(pixel(data, w, w // 2, h // 2), (0, 128, 255), 5), str(pixel(data, w, w // 2, h // 2)))
        close_scene(doc_id, tab)

        missing_include = """#include "does_not_exist.glsl"
void mainImage(out vec4 c, in vec2 p) { c = vec4(1.0); }
"""
        doc_id, tab, path = open_scene(missing_include, "include_missing.glsl")
        data, w, h = grab(tab, "p2_include_missing.rgba", 104)
        # 缺失 #include 由语言服务器通过 Winc 的 LSP 诊断报告；主进程不重复发送。
        dup = winc.wait_for(lambda m: m.get("method") == "winc/setDiagnostics", timeout=0.35)
        check("include.missingDeferredToLsp", dup is None, str(dup))
        close_scene(doc_id, tab)

        # 4) 图片纹理、采样设置与 iChannelResolution。
        make_png(os.path.join(workdir, "checker.png"), 2, 2, [
            [(0, 255, 0, 255), (255, 0, 0, 255)],
            [(0, 0, 255, 255), (255, 255, 0, 255)],
        ])
        texture_shader = """#iChannel0 "checker.png"
#iChannel0::MinFilter "Nearest"
#iChannel0::MagFilter "Nearest"
void mainImage(out vec4 c, in vec2 p) {
    vec2 uv = p / iResolution.xy;
    vec4 tex = texture(iChannel0, uv);
    vec2 res = iChannelResolution[0].xy;
    float ok = (abs(res.x - 2.0) < 0.5 && abs(res.y - 2.0) < 0.5) ? 1.0 : 0.0;
    c = vec4(tex.rgb * ok, 1.0);
}
"""
        doc_id, tab, _ = open_scene(texture_shader, "texture.glsl")
        data, w, h = grab(tab, "p2_texture.rgba", 105)
        t_tl = pixel(data, w, 10, 10)
        t_tr = pixel(data, w, w - 11, 10)
        t_bl = pixel(data, w, 10, h - 11)
        t_br = pixel(data, w, w - 11, h - 11)
        check("texture.samplesAndOrientation",
              near(t_tl, (0, 255, 0), 8) and near(t_tr, (255, 0, 0), 8)
              and near(t_bl, (0, 0, 255), 8) and near(t_br, (255, 255, 0), 8),
              f"tl={t_tl} tr={t_tr} bl={t_bl} br={t_br}")
        close_scene(doc_id, tab)

        # 5) 多 pass：缓冲区筛选与依赖顺序（buf_b 依赖 buf_a，主 pass 依赖两者）。
        open(os.path.join(workdir, "buf_a.glsl"), "w").write(
            "void mainImage(out vec4 c, in vec2 p) {\n    c = vec4(0.25, 0.5, 0.75, 1.0);\n}\n"
        )
        open(os.path.join(workdir, "buf_b.glsl"), "w").write(
            "#iChannel0 \"buf_a.glsl\"\nvoid mainImage(out vec4 c, in vec2 p) {\n    c = texture(iChannel0, p / iResolution.xy) * 2.0;\n}\n"
        )
        multipass_shader = """#iChannel0 "buf_a.glsl"
#iChannel1 "buf_b.glsl"
void mainImage(out vec4 c, in vec2 p) {
    vec2 uv = p / iResolution.xy;
    vec4 a = texture(iChannel0, uv);
    vec4 b = texture(iChannel1, uv);
    c = vec4(a.g, b.r, b.b, 1.0);
}
"""
        doc_id, tab, _ = open_scene(multipass_shader, "multipass.glsl")
        data, w, h = grab(tab, "p2_multipass.rgba", 106)
        check("multipass.chain", near(pixel(data, w, w // 2, h // 2), (128, 128, 255), 5),
              str(pixel(data, w, w // 2, h // 2)))
        close_scene(doc_id, tab)

        # 6) self 反馈：缓冲 pass 乒乓读写上一帧。
        open(os.path.join(workdir, "buf_fb.glsl"), "w").write(
            """#iChannel0 "self"
void mainImage(out vec4 c, in vec2 p) {
    vec4 prev = texture(iChannel0, p / iResolution.xy);
    if (iFrame == 0) c = vec4(0.1, 0.0, 0.0, 1.0);
    else c = vec4(min(prev.r + 0.1, 1.0), 0.0, 0.0, 1.0);
}
"""
        )
        feedback_shader = """#iChannel0 "buf_fb.glsl"
void mainImage(out vec4 c, in vec2 p) {
    c = vec4(texture(iChannel0, p / iResolution.xy).rgb, 1.0);
}
"""
        doc_id, tab, _ = open_scene(feedback_shader, "feedback.glsl")
        f0, w, h = grab(tab, "p2_feedback0.rgba", 107)
        f1, _, _ = grab(tab, "p2_feedback1.rgba", 108)
        f2, _, _ = grab(tab, "p2_feedback2.rgba", 109)
        r0 = pixel(f0, w, w // 2, h // 2)
        r1 = pixel(f1, w, w // 2, h // 2)
        r2 = pixel(f2, w, w // 2, h // 2)
        check("feedback.accumulates",
              near(r0, (26, 0, 0), 4) and near(r1, (51, 0, 0), 4) and near(r2, (77, 0, 0), 4),
              f"f0={r0} f1={r1} f2={r2}")
        close_scene(doc_id, tab)

        # 7) #iVertex：自定义顶点着色器与 varying 传递。
        open(os.path.join(workdir, "vshader.glsl"), "w").write(
            """#version 300 es
out vec2 vUV;
void main() {
    int id = gl_VertexID % 3;
    vec2 ndc;
    if (id == 0) ndc = vec2(-1.0, -1.0);
    else if (id == 1) ndc = vec2(3.0, -1.0);
    else ndc = vec2(-1.0, 3.0);
    vUV = ndc * 0.5 + 0.5;
    gl_Position = vec4(ndc, 0.0, 1.0);
}
"""
        )
        vertex_shader = """#iVertex "vshader.glsl"
in vec2 vUV;
void mainImage(out vec4 c, in vec2 p) {
    c = vec4(vUV, 0.0, 1.0);
}
"""
        doc_id, tab, _ = open_scene(vertex_shader, "vertex_main.glsl")
        data, w, h = grab(tab, "p2_vertex.rgba", 110)
        v_tl = pixel(data, w, 20, 20)
        v_tr = pixel(data, w, w - 21, 20)
        v_bl = pixel(data, w, 20, h - 21)
        v_br = pixel(data, w, w - 21, h - 21)
        def uv_expected(x, y):
            return (round((x + 0.5) / w * 255), round((h - y - 0.5) / h * 255), 0)
        check("vertex.varyingAndOrientation",
              near(v_tl, uv_expected(20, 20), 6) and near(v_tr, uv_expected(w - 21, 20), 6)
              and near(v_bl, uv_expected(20, h - 21), 6) and near(v_br, uv_expected(w - 21, h - 21), 6),
              f"tl={v_tl} tr={v_tr} bl={v_bl} br={v_br}")
        close_scene(doc_id, tab)

        # 8) 主进程独有的渲染侧诊断：缺失缓冲/纹理、非法指令、未打开顶点文件的编译错误。
        missing_texture = """#iChannel0 "missing.png"
void mainImage(out vec4 c, in vec2 p) {
    c = vec4(texture(iChannel0, p).rgb, 1.0);
}
"""
        doc_id, tab, path = open_scene(missing_texture, "missing_texture.glsl")
        grab(tab, "p2_missing_texture.rgba", 111)
        diag = winc.wait_for(
            lambda m: m.get("method") == "winc/setDiagnostics"
            and any(entry.get("path") == path and entry.get("items") for entry in m["params"]["files"]),
            timeout=1.0,
        )
        entry = next((e for e in (diag["params"]["files"] if diag else []) if e.get("path") == path), {})
        item = (entry.get("items") or [{}])[0]
        check("host.missingTextureDiagnostic",
              "failed to load texture" in item.get("message", "") and item.get("start", {}).get("line") == 1
              and entry.get("revision") == 1 and item.get("severity") == "error", str(item))
        close_scene(doc_id, tab)

        missing_buffer = """#iChannel0 "no_such_buffer.glsl"
void mainImage(out vec4 c, in vec2 p) {
    c = vec4(texture(iChannel0, p).rgb, 1.0);
}
"""
        doc_id, tab, path = open_scene(missing_buffer, "missing_buffer_main.glsl")
        grab(tab, "p2_missing_buffer.rgba", 112)
        diag = winc.wait_for(
            lambda m: m.get("method") == "winc/setDiagnostics"
            and any(entry.get("path") == path and entry.get("items") for entry in m["params"]["files"]),
            timeout=1.0,
        )
        entry = next((e for e in (diag["params"]["files"] if diag else []) if e.get("path") == path), {})
        item = (entry.get("items") or [{}])[0]
        check("host.missingBufferDiagnostic",
              "could not open buffer shader" in item.get("message", "") and item.get("start", {}).get("line") == 1,
              str(item))
        close_scene(doc_id, tab)

        bad_directive = """#iChannel9 "x.png"
void mainImage(out vec4 c, in vec2 p) { c = vec4(1.0); }
"""
        doc_id, tab, path = open_scene(bad_directive, "bad_directive.glsl")
        grab(tab, "p2_bad_directive.rgba", 113)
        diag = winc.wait_for(
            lambda m: m.get("method") == "winc/setDiagnostics"
            and any(entry.get("path") == path and any("out of range" in i.get("message", "") for i in entry.get("items", [])) for entry in m["params"]["files"]),
            timeout=1.0,
        )
        item = next(
            (i for e in (diag["params"]["files"] if diag else []) if e.get("path") == path for i in e.get("items", []) if "out of range" in i.get("message", "")),
            {},
        )
        check("host.directiveErrorDiagnostic", item.get("start", {}).get("line") == 1 and item.get("severity") == "error", str(item))
        close_scene(doc_id, tab)

        # 未打开的顶点着色器文件：主进程报告其编译错误（无 revision，Winc 按路径记录）。
        vertex_path = os.path.join(workdir, "bad_vertex.glsl")
        vertex_text = """#version 300 es
out vec2 vUV;
void main() {
    vUV = vec2(0.0);
    gl_Position = vec4(missing_vertex_symbol);
}
"""
        open(vertex_path, "w").write(vertex_text)
        vertex_root = """#iVertex "bad_vertex.glsl"
void mainImage(out vec4 c, in vec2 p) { c = vec4(1.0); }
"""
        doc_id, tab, _ = open_scene(vertex_root, "bad_vertex_main.glsl")
        grab(tab, "p2_bad_vertex.rgba", 114)
        diag = winc.wait_for(
            lambda m: m.get("method") == "winc/setDiagnostics"
            and any(entry.get("path", "").endswith("bad_vertex.glsl") and entry.get("items") for entry in m["params"]["files"]),
            timeout=1.0,
        )
        entry = next((e for e in (diag["params"]["files"] if diag else []) if e.get("path", "").endswith("bad_vertex.glsl")), {})
        item = (entry.get("items") or [{}])[0]
        check("vertex.closedFileDiagnostic",
              "missing_vertex_symbol" in item.get("message", "") and item.get("start", {}).get("line") == 5
              and "revision" not in entry, str(entry)[:200])
        # 打开顶点文件后由语言服务器接管，主进程撤下对它的报告。
        winc.notify("winc/documentOpened", {
            "document": 901, "revision": 1, "name": "bad_vertex.glsl", "path": vertex_path, "remote": None,
            "language": "glsl", "readOnly": False, "modified": False, "text": vertex_text,
        })
        cleared = winc.wait_for(
            lambda m: m.get("method") == "winc/setDiagnostics"
            and any(entry.get("path") == vertex_path and entry.get("items") == [] and entry.get("revision") == 1 for entry in m["params"]["files"]),
            timeout=1.0,
        )
        check("vertex.openClearsHostDiagnostic", cleared is not None, str(cleared)[:200])
        winc.notify("winc/documentClosed", {"document": 901})
        close_scene(doc_id, tab)

        # 顶点文件一开始就打开时主进程直接不报告它的编译错误。
        winc.notify("winc/documentOpened", {
            "document": 902, "revision": 1, "name": "bad_vertex.glsl", "path": vertex_path, "remote": None,
            "language": "glsl", "readOnly": False, "modified": False, "text": vertex_text,
        })
        doc_id, tab, _ = open_scene(vertex_root, "bad_vertex_main2.glsl")
        grab(tab, "p2_bad_vertex2.rgba", 115)
        suppressed = winc.wait_for(
            lambda m: m.get("method") == "winc/setDiagnostics"
            and any(entry.get("path", "").endswith("bad_vertex.glsl") and entry.get("items") for entry in m["params"]["files"]),
            timeout=0.35,
        )
        check("vertex.openSuppressed", suppressed is None, str(suppressed)[:200])
        close_scene(doc_id, tab)
        winc.notify("winc/documentClosed", {"document": 902})
        time.sleep(0.03)
        winc.drain()

        # ---- Phase 3：输入事件（iMouse / iMouseButton / #iKeyboard）与 CubeMap ----
        mouse_shader = """void mainImage(out vec4 c, in vec2 p) {
    vec2 uv = p / iResolution.xy;
    if (p.y > iResolution.y * 0.5 && p.x < iResolution.x * 0.5) {
        c = vec4(iMouse.xy / iResolution.xy, 0.0, 1.0);
    } else if (p.y > iResolution.y * 0.5) {
        c = vec4(abs(iMouse.zw) / iResolution.xy, 0.0, 1.0);
    } else if (p.x < iResolution.x * 0.5) {
        c = vec4(iMouse.z > 0.0 ? 1.0 : 0.0, iMouse.w > 0.0 ? 1.0 : 0.0, 0.0, 1.0);
    } else {
        c = vec4(iMouseButton, 0.0, 1.0);
    }
}
"""
        doc_id, tab, _ = open_scene(mouse_shader, "mouse.glsl")
        # 请求 400x300、scale=2 → 逻辑画布 200x150，渲染输出 256x192（maxDimension=256）。
        d0, w, h = grab(tab, "p3_mouse0.rgba", 120, [], 400, 300, 2.0)
        check("mouse.initial", (w, h) == (256, 192) and near(pixel(d0, w, 20, 20), (0, 0, 0)),
              f"size={w}x{h} tl={pixel(d0, w, 20, 20)}")
        d1, w, h = grab(tab, "p3_mouse1.rgba", 121, [
            {"type": "down", "button": "left", "clicks": 1, "x": 50.0, "y": 30.0, "buttons": ["left"], "modifiers": []},
            {"type": "move", "x": 150.0, "y": 75.0, "buttons": ["left"], "modifiers": []},
        ], 400, 300, 2.0)
        m_tl = pixel(d1, w, 20, 20)
        m_tr = pixel(d1, w, w - 21, 20)
        m_bl = pixel(d1, w, 20, h - 21)
        m_br = pixel(d1, w, w - 21, h - 21)
        check("mouse.dragWhileDown",
              near(m_tl, (191, 128, 0), 4) and near(m_tr, (64, 204, 0), 5)
              and near(m_bl, (255, 255, 0), 4) and near(m_br, (255, 0, 0), 4),
              f"xy={m_tl} click={m_tr} sign={m_bl} button={m_br}")
        d2, w, h = grab(tab, "p3_mouse2.rgba", 122, [
            {"type": "up", "button": "left", "x": 150.0, "y": 75.0, "buttons": [], "modifiers": []},
        ], 400, 300, 2.0)
        m_bl2 = pixel(d2, w, 20, h - 21)
        m_br2 = pixel(d2, w, w - 21, h - 21)
        check("mouse.releaseNegatesClick",
              near(pixel(d2, w, 20, 20), (191, 128, 0), 4)
              and near(pixel(d2, w, w - 21, 20), (64, 204, 0), 5)
              and near(m_bl2, (0, 0, 0), 4) and near(m_br2, (0, 0, 0), 4),
              f"xy={pixel(d2, w, 20, 20)} sign={m_bl2} button={m_br2}")
        d3, w, h = grab(tab, "p3_mouse3.rgba", 123, [
            {"type": "down", "button": "right", "clicks": 1, "x": 100.0, "y": 75.0, "buttons": ["right"], "modifiers": []},
        ], 400, 300, 2.0)
        check("mouse.rightButton",
              near(pixel(d3, w, 20, 20), (128, 128, 0), 4)
              and near(pixel(d3, w, w - 21, h - 21), (0, 255, 0), 4),
              f"xy={pixel(d3, w, 20, 20)} button={pixel(d3, w, w - 21, h - 21)}")
        close_scene(doc_id, tab)

        keyboard_shader = """#iKeyboard
void mainImage(out vec4 c, in vec2 p) {
    if (p.y > iResolution.y * 0.5 && p.x < iResolution.x * 0.5) {
        c = vec4(isKeyDown(Key_Space) ? 1.0 : 0.0);
    } else if (p.y > iResolution.y * 0.5) {
        c = vec4(isKeyPressed(Key_Space) ? 1.0 : 0.0);
    } else if (p.x < iResolution.x * 0.5) {
        c = vec4(isKeyToggled(Key_Space) ? 1.0 : 0.0);
    } else {
        c = vec4(isKeyReleased(Key_Space) ? 1.0 : 0.0);
    }
}
"""
        doc_id, tab, _ = open_scene(keyboard_shader, "keyboard.glsl")
        k0, w, h = grab(tab, "p3_kbd0.rgba", 124)
        check("keyboard.idleZero", all(near(pixel(k0, w, x, y), (0, 0, 0), 4) for x, y in [(20, 20), (w - 21, 20), (20, h - 21), (w - 21, h - 21)]),
              f"tl={pixel(k0, w, 20, 20)}")
        k1, w, h = grab(tab, "p3_kbd1.rgba", 125, [{"type": "key", "key": "Space", "modifiers": []}])
        check("keyboard.pressPulse",
              near(pixel(k1, w, 20, 20), (255, 255, 255), 4) and near(pixel(k1, w, w - 21, 20), (255, 255, 255), 4)
              and near(pixel(k1, w, 20, h - 21), (255, 255, 255), 4) and near(pixel(k1, w, w - 21, h - 21), (0, 0, 0), 4),
              f"down={pixel(k1, w, 20, 20)} pressed={pixel(k1, w, w - 21, 20)} toggled={pixel(k1, w, 20, h - 21)} released={pixel(k1, w, w - 21, h - 21)}")
        k2, w, h = grab(tab, "p3_kbd2.rgba", 126)
        check("keyboard.releasePulseAndToggle",
              near(pixel(k2, w, 20, 20), (0, 0, 0), 4) and near(pixel(k2, w, w - 21, 20), (0, 0, 0), 4)
              and near(pixel(k2, w, 20, h - 21), (255, 255, 255), 4) and near(pixel(k2, w, w - 21, h - 21), (255, 255, 255), 4),
              f"down={pixel(k2, w, 20, 20)} toggled={pixel(k2, w, 20, h - 21)} released={pixel(k2, w, w - 21, h - 21)}")
        k3, w, h = grab(tab, "p3_kbd3.rgba", 127)
        check("keyboard.togglePersists",
              near(pixel(k3, w, 20, 20), (0, 0, 0), 4) and near(pixel(k3, w, 20, h - 21), (255, 255, 255), 4)
              and near(pixel(k3, w, w - 21, h - 21), (0, 0, 0), 4),
              f"down={pixel(k3, w, 20, 20)} toggled={pixel(k3, w, 20, h - 21)} released={pixel(k3, w, w - 21, h - 21)}")
        close_scene(doc_id, tab)

        cube_colors = {
            "px": (255, 0, 0, 255), "nx": (0, 255, 0, 255), "py": (0, 0, 255, 255),
            "ny": (255, 255, 0, 255), "pz": (255, 0, 255, 255), "nz": (0, 255, 255, 255),
        }
        for prefix, color in cube_colors.items():
            make_png(os.path.join(workdir, f"sky_{prefix}.png"), 2, 2, [[color, color], [color, color]])
        cubemap_shader = """#iChannel0 "sky_{}.png"
#iChannel0::Type "CubeMap"
#iChannel0::MagFilter "Nearest"
#iChannel0::MinFilter "Nearest"
void mainImage(out vec4 c, in vec2 p) {
    vec2 q = p / iResolution.xy;
    vec3 dir;
    if (q.y > 0.5) {
        if (q.x < 1.0 / 3.0) dir = vec3(1.0, 0.0, 0.0);
        else if (q.x < 2.0 / 3.0) dir = vec3(-1.0, 0.0, 0.0);
        else dir = vec3(0.0, 1.0, 0.0);
    } else {
        if (q.x < 1.0 / 3.0) dir = vec3(0.0, -1.0, 0.0);
        else if (q.x < 2.0 / 3.0) dir = vec3(0.0, 0.0, 1.0);
        else dir = vec3(0.0, 0.0, -1.0);
    }
    vec3 res = iChannelResolution[0];
    float ok = (abs(res.x - 2.0) < 0.5 && abs(res.y - 2.0) < 0.5) ? 1.0 : 0.0;
    c = vec4(texture(iChannel0, dir).rgb * ok, 1.0);
}
"""
        doc_id, tab, _ = open_scene(cubemap_shader, "cubemap.glsl")
        cube, w, h = grab(tab, "p3_cubemap.rgba", 128)
        faces = [
            ("+X", pixel(cube, w, w // 6, h // 4), (255, 0, 0)),
            ("-X", pixel(cube, w, w // 2, h // 4), (0, 255, 0)),
            ("+Y", pixel(cube, w, 5 * w // 6, h // 4), (0, 0, 255)),
            ("-Y", pixel(cube, w, w // 6, 3 * h // 4), (255, 255, 0)),
            ("+Z", pixel(cube, w, w // 2, 3 * h // 4), (255, 0, 255)),
            ("-Z", pixel(cube, w, 5 * w // 6, 3 * h // 4), (0, 255, 255)),
        ]
        check("cubemap.samplesSixFaces", all(near(rgb, expected, 8) for _, rgb, expected in faces), str(faces))
        close_scene(doc_id, tab)

        missing_cube = """#iChannel0 "missing_{}.png"
#iChannel0::Type "CubeMap"
void mainImage(out vec4 c, in vec2 p) {
    c = vec4(texture(iChannel0, vec3(0.0, 0.0, 1.0)).rgb, 1.0);
}
"""
        doc_id, tab, path = open_scene(missing_cube, "missing_cubemap.glsl")
        grab(tab, "p3_missing_cube.rgba", 129)
        diag = winc.wait_for(
            lambda m: m.get("method") == "winc/setDiagnostics"
            and any(entry.get("path") == path and entry.get("items") for entry in m["params"]["files"]),
            timeout=1.0,
        )
        entry = next((e for e in (diag["params"]["files"] if diag else []) if e.get("path") == path), {})
        item = (entry.get("items") or [{}])[0]
        check("cubemap.missingFacesDiagnostic",
              "could not find all cubemap face files" in item.get("message", "") and item.get("start", {}).get("line") == 1
              and item.get("severity") == "error", str(item))
        close_scene(doc_id, tab)

        infinity_shader = """const float INF = 1.0 / 0.0;
const float NEG_INF = -1.0 / 0.0;
void mainImage(out vec4 c, in vec2 p) {
    c = vec4(INF > 1e38 ? 1.0 : 0.0, NEG_INF < -1e38 ? 1.0 : 0.0, 0.0, 1.0);
}
"""
        doc_id, tab, _ = open_scene(infinity_shader, "infinity.glsl")
        inf_data, w, h = grab(tab, "p3_infinity.rgba", 130)
        inf_pixel = pixel(inf_data, w, w // 2, h // 2)
        check("shadertoy.infiniteLiterals", near(inf_pixel, (255, 255, 0), 4), str(inf_pixel))
        close_scene(doc_id, tab)

        # 纹理文件变化后重新加载；缺失纹理在文件补齐后恢复（错误结果不缓存）。
        reload_shader = """#iChannel0 "reload.png"
#iChannel0::MagFilter "Nearest"
#iChannel0::MinFilter "Nearest"
void mainImage(out vec4 c, in vec2 p) {
    c = vec4(texture(iChannel0, p / iResolution.xy).rgb, 1.0);
}
"""
        green = (0, 255, 0, 255)
        red = (255, 0, 0, 255)
        make_png(os.path.join(workdir, "reload.png"), 2, 2, [[green, green], [green, green]])
        doc_id, tab, reload_path = open_scene(reload_shader, "reload_texture.glsl")
        r0, w, h = grab(tab, "p3_reload0.rgba", 131)
        check("texture.reloadsInitial", near(pixel(r0, w, w // 2, h // 2), (0, 255, 0), 6), str(pixel(r0, w, w // 2, h // 2)))
        time.sleep(0.05)
        make_png(os.path.join(workdir, "reload.png"), 2, 2, [[red, red], [red, red]])
        winc.notify("winc/documentChanged", {"document": doc_id, "revision": 2, "modified": True, "text": reload_shader + "\n// reload\n"})
        time.sleep(0.16)
        r1, w, h = grab(tab, "p3_reload1.rgba", 132)
        check("texture.reloadsWhenFileChanges", near(pixel(r1, w, w // 2, h // 2), (255, 0, 0), 6), str(pixel(r1, w, w // 2, h // 2)))
        close_scene(doc_id, tab)

        recover_shader = """#iChannel0 "recover.png"
void mainImage(out vec4 c, in vec2 p) {
    c = vec4(texture(iChannel0, p / iResolution.xy).rgb, 1.0);
}
"""
        doc_id, tab, recover_path = open_scene(recover_shader, "recover_texture.glsl")
        grab(tab, "p3_recover0.rgba", 133)
        diag = winc.wait_for(
            lambda m: m.get("method") == "winc/setDiagnostics"
            and any(entry.get("path") == recover_path and entry.get("items") for entry in m["params"]["files"]),
            timeout=1.0,
        )
        check("texture.missingReported", diag is not None, str(diag)[:120])
        make_png(os.path.join(workdir, "recover.png"), 2, 2, [[green, green], [green, green]])
        winc.notify("winc/documentChanged", {"document": doc_id, "revision": 2, "modified": True, "text": recover_shader + "\n// added texture\n"})
        time.sleep(0.16)
        r2, w, h = grab(tab, "p3_recover1.rgba", 134)
        check("texture.missingRecoversWhenFileAppears", near(pixel(r2, w, w // 2, h // 2), (0, 255, 0), 6), str(pixel(r2, w, w // 2, h // 2)))
        cleared = winc.wait_for(
            lambda m: m.get("method") == "winc/setDiagnostics"
            and any(entry.get("path") == recover_path and entry.get("items") == [] for entry in m["params"]["files"]),
            timeout=0.5,
        )
        check("texture.missingDiagnosticCleared", cleared is not None, str(cleared)[:120])
        close_scene(doc_id, tab)

        # 编辑无关文档不应重编译当前预览场景。
        unrelated_shader = "void mainImage(out vec4 c, in vec2 p) { c = vec4(0.0, 0.0, 1.0, 1.0); }\n"
        doc_id, tab, page_path = open_scene(
            "void mainImage(out vec4 c, in vec2 p) { c = vec4(iTime, 0.0, 0.0, 1.0); }\n",
            "preview_page.glsl",
        )
        grab(tab, "p3_dep0.rgba", 135)
        log_file = os.path.join(workdir, "host.log")
        def compile_count():
            if not os.path.exists(log_file):
                return 0
            return sum(1 for line in open(log_file) if "compiled pass=0" in line and "preview_page.glsl" in line)
        before = compile_count()
        winc.notify("winc/documentOpened", {
            "document": 950, "revision": 1, "name": "unrelated.glsl", "path": None, "remote": None,
            "language": "glsl", "readOnly": False, "modified": False, "text": unrelated_shader,
        })
        winc.notify("winc/documentChanged", {"document": 950, "revision": 2, "modified": True, "text": unrelated_shader + "// edit\n"})
        time.sleep(0.16)
        grab(tab, "p3_dep1.rgba", 136)
        after = compile_count()
        check("recompile.unrelatedDocumentIgnored", before >= 1 and after == before, f"before={before} after={after}")
        winc.notify("winc/documentClosed", {"document": 950})
        close_scene(doc_id, tab)

        winc.notify("winc/pageClosed", {"page": "preview", "tab": 2})
        winc.notify("winc/exit", {})
        try:
            code = winc.proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            winc.proc.kill()
            code = -1
        check("exit.clean", code == 0, str(code))

    print("FAILED:", failed if failed else "none")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
