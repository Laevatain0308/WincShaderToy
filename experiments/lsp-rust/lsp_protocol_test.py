#!/usr/bin/env python3
"""Protocol-level test of the Rust GLSL LSP prototype (winc-glsl-lsp-proto)."""
import json
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.abspath(__file__))
BIN = os.path.join(ROOT, "target", "debug", "winc-glsl-lsp-proto")
WORKSPACE = os.path.join(ROOT, "workspace")
HOME = "/tmp/winc-exp-lsp-rust/home"


class Client:
    def __init__(self):
        env = dict(os.environ)
        env["HOME"] = HOME
        self.proc = subprocess.Popen(
            [BIN], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env
        )
        self.next_id = 1

    def send(self, msg):
        body = json.dumps(msg).encode("utf-8")
        self.proc.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        self.proc.stdin.flush()

    def read(self):
        length = None
        while True:
            line = self.proc.stdout.readline()
            if not line:
                raise EOFError("server closed")
            line = line.strip()
            if not line:
                break
            name, _, value = line.partition(b":")
            if name.lower() == b"content-length":
                length = int(value)
        return json.loads(self.proc.stdout.read(length))

    def request(self, method, params):
        rid = self.next_id
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        while True:
            msg = self.read()
            if msg.get("id") == rid:
                if "error" in msg:
                    raise RuntimeError(f"{method}: {msg['error']}")
                return msg.get("result")

    def notify(self, method, params):
        self.send({"jsonrpc": "2.0", "method": method, "params": params})

    def close(self):
        try:
            self.request("shutdown", None)
            self.notify("exit", None)
        except Exception:
            pass
        self.proc.terminate()


def pos(text, needle, occurrence=0, offset=0):
    """Return zero-based (line, character) of the n-th occurrence of needle, plus offset chars."""
    index = -1
    for _ in range(occurrence + 1):
        index = text.find(needle, index + 1)
        assert index >= 0, f"needle {needle!r} not found"
    index += offset
    line = text.count("\n", 0, index)
    line_start = text.rfind("\n", 0, index) + 1
    return {"line": line, "character": index - line_start}


def main():
    failed = []
    def check(name, cond, detail=""):
        status = "PASS" if cond else "FAIL"
        print(f"[{status}] {name} {detail}")
        if not cond:
            failed.append(name)

    probe = open(os.path.join(WORKSPACE, "probe.glsl")).read()
    broken = open(os.path.join(WORKSPACE, "broken.glsl")).read()
    probe_uri = "file://" + os.path.join(WORKSPACE, "probe.glsl")
    broken_uri = "file://" + os.path.join(WORKSPACE, "broken.glsl")

    c = Client()
    init = c.request("initialize", {
        "processId": os.getpid(),
        "rootUri": "file://" + WORKSPACE,
        "capabilities": {"general": {"positionEncodings": ["utf-32", "utf-16"]}},
        "workspaceFolders": [{"uri": "file://" + WORKSPACE, "name": "workspace"}],
    })
    caps = init["capabilities"]
    check("initialize.positionEncoding", caps.get("positionEncoding") == "utf-32", caps.get("positionEncoding"))
    legend = caps["semanticTokensProvider"]["legend"]
    check("initialize.semanticLegend", legend["tokenTypes"] == ["type", "struct", "function", "variable"] and legend["tokenModifiers"] == ["declaration", "definition", "readonly"], str(legend))
    check("initialize.capabilities", all(k in caps for k in ("completionProvider", "hoverProvider", "signatureHelpProvider", "definitionProvider", "documentSymbolProvider", "foldingRangeProvider", "diagnosticProvider")))
    c.notify("initialized", {})

    c.notify("textDocument/didOpen", {"textDocument": {"uri": probe_uri, "languageId": "glsl", "version": 1, "text": probe}})

    # diagnostics: clean file -> none
    diag = c.request("textDocument/diagnostic", {"textDocument": {"uri": probe_uri}})
    check("diagnostic.clean", diag["kind"] == "full" and len(diag["items"]) == 0, str(diag.get("items")))

    # documentSymbol
    syms = c.request("textDocument/documentSymbol", {"textDocument": {"uri": probe_uri}})
    names = [s["name"] for s in syms]
    check("documentSymbol", all(n in names for n in ("Light", "mainLight", "brightness", "shade", "main")), str(names))

    # semanticTokens/full
    tokens = c.request("textDocument/semanticTokens/full", {"textDocument": {"uri": probe_uri}})
    data = tokens["data"]
    check("semanticTokens", len(data) >= 10 and len(data) % 5 == 0, f"{len(data)//5} tokens")
    decoded = []
    line = col = 0
    for i in range(0, len(data), 5):
        dl, ds, ln, ty, mods = data[i:i+5]
        line += dl
        col = ds if dl else col + ds
        decoded.append((line, col, ln, ty, mods))
    kinds = {ty for _, _, _, ty, _ in decoded}
    check("semanticTokens.kinds", kinds >= {0, 1, 2, 3}, str(sorted(kinds)))
    check("semanticTokens.declarations", sum(1 for _, _, _, _, m in decoded if m & 1) >= 8)

    # hover on user function call `shade(`
    hp = pos(probe, "shade(", occurrence=1, offset=1)
    h = c.request("textDocument/hover", {"textDocument": {"uri": probe_uri}, "position": hp})
    check("hover.userFunction", h is not None and "vec3 shade(Light light, vec3 normal)" in h["contents"]["value"], (h or {}).get("contents", {}).get("value", "")[:80])

    # hover on builtin `normalize`
    hp = pos(probe, "normalize(", occurrence=1, offset=2)
    h = c.request("textDocument/hover", {"textDocument": {"uri": probe_uri}, "position": hp})
    hv = (h or {}).get("contents", {}).get("value", "")
    check("hover.builtin", h is not None and "normalize" in hv and "```" in hv, hv[:80].replace("\n", " "))

    # definition of `mainLight` usage in main
    dp = pos(probe, "mainLight", occurrence=1, offset=2)
    d = c.request("textDocument/definition", {"textDocument": {"uri": probe_uri}, "position": dp})
    check("definition", d is not None and d["uri"] == probe_uri and d["range"]["start"]["line"] == probe.splitlines().index("uniform Light mainLight;"), str(d))

    # signatureHelp inside shade(mainLight, n)
    sp = pos(probe, "shade(mainLight, n", offset=len("shade(mainLight, n"))
    s = c.request("textDocument/signatureHelp", {"textDocument": {"uri": probe_uri}, "position": sp})
    check("signatureHelp.user", s is not None and any("vec3 shade(Light light, vec3 normal)" in x["label"] for x in s["signatures"]) and s["activeParameter"] == 1, str((s or {}).get("signatures", [{}])[0].get("label")))
    sp = pos(probe, "max(dot(normalize(light.position), normal), 0.0)", offset=len("max(dot(normalize(light.position), normal), "))
    s = c.request("textDocument/signatureHelp", {"textDocument": {"uri": probe_uri}, "position": sp})
    check("signatureHelp.builtin", s is not None and any("max" in x["label"] for x in s["signatures"]) and s["activeParameter"] == 1, str((s or {}).get("signatures", [{}])[0].get("label")))

    # completion: plain identifier context after typing `bri`
    edited = probe + "\nvoid extra() {\n    bri\n}\n"
    c.notify("textDocument/didChange", {"textDocument": {"uri": probe_uri, "version": 2}, "contentChanges": [{"text": edited}]})
    cp = pos(edited, "bri\n", offset=3)
    items = c.request("textDocument/completion", {"textDocument": {"uri": probe_uri}, "position": cp, "context": {"triggerKind": 1}})
    labels = [i["label"] for i in items]
    check("completion.symbols", "brightness" in labels and "shade" in labels, f"{len(labels)} items")
    check("completion.intrinsics", "normalize" in labels and "texture" in labels and "sin" in labels, "")
    bri = next((i for i in items if i["label"] == "brightness"), None)
    check("completion.userDocumentation", bri is not None and bri.get("kind") == 3 and "float brightness(vec3 color)" in (bri.get("detail") or ""), str((bri or {}).get("detail")))
    sin_item = next((i for i in items if i["label"] == "sin"), None)
    check("completion.intrinsicDoc", sin_item is not None and "Online documentation" in (sin_item.get("documentation") or {}).get("value", ""), str((sin_item or {}).get("detail")))
    check("completion.keywords", "uniform" in labels and "layout" in labels and "precision" in labels, "")

    # completion: struct member after `mainLight.`
    edited2 = probe + "\nvoid extra2() {\n    mainLight.\n}\n"
    c.notify("textDocument/didChange", {"textDocument": {"uri": probe_uri, "version": 3}, "contentChanges": [{"text": edited2}]})
    cp = pos(edited2, "mainLight.\n", offset=len("mainLight."))
    items = c.request("textDocument/completion", {"textDocument": {"uri": probe_uri}, "position": cp, "context": {"triggerKind": 2, "triggerCharacter": "."}})
    labels = [i["label"] for i in items]
    check("completion.structMembers", "position" in labels and "intensity" in labels, str(labels))

    # completion: swizzle after `n.`
    edited3 = probe + "\nvoid extra3() {\n    vec3 n;\n    n.\n}\n"
    c.notify("textDocument/didChange", {"textDocument": {"uri": probe_uri, "version": 4}, "contentChanges": [{"text": edited3}]})
    cp = pos(edited3, "n.\n", offset=2)
    items = c.request("textDocument/completion", {"textDocument": {"uri": probe_uri}, "position": cp, "context": {"triggerKind": 2, "triggerCharacter": "."}})
    labels = [i["label"] for i in items]
    check("completion.swizzle", "x" in labels and "xy" in labels and "rgb" in labels and "xyz" in labels, f"{len(labels)} items")
    xy = next((i for i in items if i["label"] == "xy"), None)
    check("completion.swizzleType", xy is not None and xy.get("detail") == "vec2", str((xy or {}).get("detail")))

    # folding ranges
    ranges = c.request("textDocument/foldingRange", {"textDocument": {"uri": probe_uri}})
    check("foldingRange", len(ranges) >= 3, f"{len(ranges)} ranges")

    # diagnostics: broken file -> items
    c.notify("textDocument/didOpen", {"textDocument": {"uri": broken_uri, "languageId": "glsl", "version": 1, "text": broken}})
    diag = c.request("textDocument/diagnostic", {"textDocument": {"uri": broken_uri}})
    items = diag["items"]
    check("diagnostic.errors", len(items) >= 1 and any("undeclared" in i["message"] or "not declared" in i["message"] or "error" in i["message"].lower() for i in items), str(items[:2])[:300])

    c.close()
    print("FAILED:", failed if failed else "none")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
