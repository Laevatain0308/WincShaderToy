#!/usr/bin/env python3
"""Protocol-level tests for the production GLSL language server (winc-shadertoy-glsl-lsp).

Usage: python3 crates/winc-shadertoy-glsl-lsp/tests/protocol_test.py [path/to/binary]
"""
import json
import os
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))  # crates/winc-shadertoy-glsl-lsp
BIN = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target", "debug", "winc-shadertoy-glsl-lsp")
FIXTURES = os.path.join(ROOT, "tests", "fixtures")
HOME = "/tmp/winc-shadertoy-glsl-lsp-protocol-test"


class Client:
    def __init__(self):
        env = dict(os.environ)
        env["HOME"] = HOME
        env.pop("GLSL_LSP_LOG", None)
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
    index = -1
    for _ in range(occurrence + 1):
        index = text.find(needle, index + 1)
        assert index >= 0, f"needle {needle!r} not found"
    index += offset
    line = text.count("\n", 0, index)
    line_start = text.rfind("\n", 0, index) + 1
    return {"line": line, "character": index - line_start}


def line_of(text, needle, occurrence=0):
    return pos(text, needle, occurrence)["line"]


def find_symbol(symbols, name):
    for symbol in symbols:
        if symbol["name"] == name:
            return symbol
        found = find_symbol(symbol.get("children") or [], name)
        if found:
            return found
    return None


def child_names(symbol):
    return [child["name"] for child in symbol.get("children") or []]


def main():
    failed = []

    def check(name, cond, detail=""):
        print(f"[{'PASS' if cond else 'FAIL'}] {name} {detail}")
        if not cond:
            failed.append(name)

    probe = open(os.path.join(FIXTURES, "probe.glsl")).read()
    broken = open(os.path.join(FIXTURES, "broken.glsl")).read()
    shadertoy = open(os.path.join(FIXTURES, "shadertoy.glsl")).read()
    probe_uri = "file://" + os.path.join(FIXTURES, "probe.glsl")
    broken_uri = "file://" + os.path.join(FIXTURES, "broken.glsl")
    shadertoy_uri = "file://" + os.path.join(FIXTURES, "shadertoy.glsl")

    c = Client()
    init = c.request("initialize", {
        "processId": os.getpid(),
        "rootUri": "file://" + FIXTURES,
        "capabilities": {"general": {"positionEncodings": ["utf-32", "utf-16"]}},
        "workspaceFolders": [{"uri": "file://" + FIXTURES, "name": "fixtures"}],
    })
    caps = init["capabilities"]
    check("initialize.positionEncoding", caps.get("positionEncoding") == "utf-32", caps.get("positionEncoding"))
    legend = caps["semanticTokensProvider"]["legend"]
    check("initialize.semanticLegend",
          legend["tokenTypes"] == ["type", "struct", "function", "variable"] and
          legend["tokenModifiers"] == ["declaration", "definition", "readonly"], str(legend))
    for key in ("completionProvider", "hoverProvider", "signatureHelpProvider", "definitionProvider",
                "declarationProvider", "typeDefinitionProvider", "implementationProvider",
                "referencesProvider", "documentHighlightProvider", "renameProvider",
                "documentSymbolProvider", "foldingRangeProvider", "diagnosticProvider",
                "inlayHintProvider", "documentFormattingProvider", "documentRangeFormattingProvider"):
        check(f"initialize.{key}", key in caps and caps[key] not in (None, False), str(caps.get(key))[:60])
    check("initialize.renamePrepare", caps["renameProvider"].get("prepareProvider") is True)
    c.notify("initialized", {})

    c.notify("textDocument/didOpen", {"textDocument": {"uri": probe_uri, "languageId": "glsl", "version": 1, "text": probe}})

    # diagnostics: clean
    diag = c.request("textDocument/diagnostic", {"textDocument": {"uri": probe_uri}})
    check("diagnostic.clean", diag["kind"] == "full" and len(diag["items"]) == 0, str(diag.get("items")))

    # documentSymbol hierarchy
    syms = c.request("textDocument/documentSymbol", {"textDocument": {"uri": probe_uri}})
    shade = find_symbol(syms, "shade")
    light = find_symbol(syms, "Light")
    main_fn = find_symbol(syms, "main")
    check("documentSymbol.structMembers", light is not None and set(child_names(light)) == {"position", "intensity"}, str(light and child_names(light)))
    check("documentSymbol.functionParamsAndLocals",
          shade is not None and {"light", "normal", "d"} <= set(child_names(shade)) and
          main_fn is not None and {"n", "color", "b"} <= set(child_names(main_fn)),
          str(shade and child_names(shade)) + " / " + str(main_fn and child_names(main_fn)))
    check("documentSymbol.types", find_symbol(syms, "brightness")["kind"] == 12 and find_symbol(syms, "Light")["kind"] == 23)

    # semanticTokens
    tokens = c.request("textDocument/semanticTokens/full", {"textDocument": {"uri": probe_uri}})
    data = tokens["data"]
    kinds = set()
    line = col = 0
    declarations = 0
    for i in range(0, len(data), 5):
        dl, ds, ln, ty, mods = data[i:i + 5]
        line += dl
        col = ds if dl else col + ds
        kinds.add(ty)
        declarations += 1 if mods & 1 else 0
    check("semanticTokens", len(data) % 5 == 0 and len(data) >= 150, f"{len(data)//5} tokens")
    check("semanticTokens.kinds", kinds == {0, 1, 2, 3}, str(sorted(kinds)))
    check("semanticTokens.declarations", declarations >= 10, str(declarations))

    # hover
    hp = pos(probe, "shade(", occurrence=1, offset=1)
    h = c.request("textDocument/hover", {"textDocument": {"uri": probe_uri}, "position": hp})
    check("hover.userFunction", h is not None and "vec3 shade(Light light, vec3 normal)" in h["contents"]["value"], "")
    builtin_pos = pos(probe, "normalize(", occurrence=1, offset=2)
    h = c.request("textDocument/hover", {"textDocument": {"uri": probe_uri}, "position": builtin_pos})
    check("hover.builtin", h is not None and "normalize" in h["contents"]["value"] and "```" in h["contents"]["value"], "")
    hp = pos(probe, "light.position", offset=1)
    h = c.request("textDocument/hover", {"textDocument": {"uri": probe_uri}, "position": hp})
    check("hover.parameter", h is not None and "Light light" in h["contents"]["value"], (h or {}).get("contents", {}).get("value", "")[:60])

    # definition / declaration / typeDefinition / implementation
    dp = pos(probe, "mainLight", occurrence=1, offset=2)
    d = c.request("textDocument/definition", {"textDocument": {"uri": probe_uri}, "position": dp})
    main_light_line = line_of(probe, "uniform Light mainLight;")
    check("definition", d is not None and d["range"]["start"]["line"] == main_light_line, str(d and d["range"]["start"]))
    d = c.request("textDocument/declaration", {"textDocument": {"uri": probe_uri}, "position": dp})
    check("declaration", d is not None and d["range"]["start"]["line"] == main_light_line, str(d and d["range"]["start"]))
    t = c.request("textDocument/typeDefinition", {"textDocument": {"uri": probe_uri}, "position": dp})
    check("typeDefinition", t is not None and t["range"]["start"]["line"] == line_of(probe, "struct Light {"), str(t and t["range"]["start"]))
    ip = pos(probe, "shade(mainLight", offset=1)
    impl = c.request("textDocument/implementation", {"textDocument": {"uri": probe_uri}, "position": ip})
    check("implementation", impl is not None and impl["range"]["start"]["line"] == line_of(probe, "vec3 shade("), str(impl and impl["range"]["start"]))

    # references
    rp = pos(probe, "brightness", occurrence=1, offset=2)
    refs = c.request("textDocument/references", {"textDocument": {"uri": probe_uri}, "position": rp, "context": {"includeDeclaration": True}})
    ref_lines = sorted(r["range"]["start"]["line"] for r in refs)
    check("references.function", ref_lines == sorted([line_of(probe, "float brightness("), line_of(probe, "= brightness(")]), str(ref_lines))
    refs = c.request("textDocument/references", {"textDocument": {"uri": probe_uri}, "position": rp, "context": {"includeDeclaration": False}})
    check("references.noDeclaration", len(refs) == 1, str(len(refs)))
    pp = pos(probe, "light.position", offset=1)
    refs = c.request("textDocument/references", {"textDocument": {"uri": probe_uri}, "position": pp, "context": {"includeDeclaration": True}})
    param_lines = sorted(r["range"]["start"]["line"] for r in refs)
    check("references.parameter", param_lines == sorted([line_of(probe, "vec3 shade(Light light"), line_of(probe, "light.position"), line_of(probe, "light.intensity")]), str(param_lines))
    refs = c.request("textDocument/references", {"textDocument": {"uri": probe_uri}, "position": builtin_pos, "context": {"includeDeclaration": True}})
    check("references.builtinEmpty", refs == [], str(refs))

    # documentHighlight
    hl = c.request("textDocument/documentHighlight", {"textDocument": {"uri": probe_uri}, "position": dp})
    kinds_hl = sorted((h["range"]["start"]["line"], h.get("kind", 1)) for h in hl)
    check("documentHighlight", kinds_hl == [(main_light_line, 3), (line_of(probe, "shade(mainLight"), 2)], str(kinds_hl))

    # prepareRename / rename
    pr = c.request("textDocument/prepareRename", {"textDocument": {"uri": probe_uri}, "position": dp})
    check("prepareRename", pr is not None and pr.get("placeholder") == "mainLight" and pr["range"]["start"]["line"] == line_of(probe, "shade(mainLight"), str(pr))
    pr = c.request("textDocument/prepareRename", {"textDocument": {"uri": probe_uri}, "position": builtin_pos})
    check("prepareRename.builtinNull", pr is None, str(pr))
    ed = c.request("textDocument/rename", {"textDocument": {"uri": probe_uri}, "position": dp, "newName": "keyLight"})
    edits = list((ed or {}).get("changes", {}).values())[0] if ed and ed.get("changes") else []
    edit_lines = sorted(e["range"]["start"]["line"] for e in edits)
    check("rename", len(edits) == 2 and all(e["newText"] == "keyLight" for e in edits) and edit_lines == sorted([main_light_line, line_of(probe, "shade(mainLight")]), str(edit_lines))
    for bad in ("lightColor", "2bad", "gl_Foo", "uniform", "a__b"):
        ed = c.request("textDocument/rename", {"textDocument": {"uri": probe_uri}, "position": dp, "newName": bad})
        check(f"rename.invalid({bad})", ed is None, str(ed))

    # inlayHint
    hints = c.request("textDocument/inlayHint", {"textDocument": {"uri": probe_uri}, "range": {"start": {"line": 0, "character": 0}, "end": {"line": len(probe.splitlines()), "character": 0}}})
    by_pos = {(h["position"]["line"], h["position"]["character"]): h["label"] for h in hints}
    arg_light = pos(probe, "shade(mainLight", offset=len("shade("))
    arg_normal = pos(probe, "shade(mainLight, n", offset=len("shade(mainLight, "))
    arg_brightness = pos(probe, "brightness(color)", offset=len("brightness("))
    check("inlayHint.userParams",
          by_pos.get((arg_light["line"], arg_light["character"])) == "light:" and
          by_pos.get((arg_normal["line"], arg_normal["character"])) == "normal:" and
          by_pos.get((arg_brightness["line"], arg_brightness["character"])) == "color:", str(by_pos))
    hint_kinds = {h.get("kind") for h in hints}
    check("inlayHint.kind", hint_kinds == {2}, str(hint_kinds))
    hints = c.request("textDocument/inlayHint", {"textDocument": {"uri": probe_uri}, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 1, "character": 0}}})
    check("inlayHint.rangeFilter", hints == [], str(hints))

    # signatureHelp
    sp = pos(probe, "shade(mainLight, n", offset=len("shade(mainLight, n"))
    s = c.request("textDocument/signatureHelp", {"textDocument": {"uri": probe_uri}, "position": sp})
    check("signatureHelp.user", s is not None and any("vec3 shade(Light light, vec3 normal)" in x["label"] for x in s["signatures"]) and s["activeParameter"] == 1, "")
    sp = pos(probe, "max(dot(normalize(light.position), normal), 0.0)", offset=len("max(dot(normalize(light.position), normal), "))
    s = c.request("textDocument/signatureHelp", {"textDocument": {"uri": probe_uri}, "position": sp})
    check("signatureHelp.builtin", s is not None and any("max" in x["label"] for x in s["signatures"]) and s["activeParameter"] == 1, "")

    # completion
    edited = probe + "\nvoid extra() {\n    bri\n}\n"
    c.notify("textDocument/didChange", {"textDocument": {"uri": probe_uri, "version": 2}, "contentChanges": [{"text": edited}]})
    cp = pos(edited, "bri\n", offset=3)
    items = c.request("textDocument/completion", {"textDocument": {"uri": probe_uri}, "position": cp, "context": {"triggerKind": 1}})
    labels = [i["label"] for i in items]
    check("completion.symbols", "brightness" in labels and "shade" in labels, f"{len(labels)} items")
    check("completion.intrinsics", "normalize" in labels and "texture" in labels and "sin" in labels, "")
    check("completion.extraKeywords", "return" in labels and "discard" in labels and "true" in labels, "")
    check("completion.keywords", "uniform" in labels and "layout" in labels and "precision" in labels, "")
    bri = next((i for i in items if i["label"] == "brightness"), None)
    check("completion.userDocumentation", bri is not None and bri.get("kind") == 3 and "float brightness(vec3 color)" in (bri.get("detail") or ""), str((bri or {}).get("detail")))
    sin_item = next((i for i in items if i["label"] == "sin"), None)
    check("completion.intrinsicDoc", sin_item is not None and "Online documentation" in (sin_item.get("documentation") or {}).get("value", ""), "")

    edited2 = probe + "\nvoid extra2() {\n    mainLight.\n}\n"
    c.notify("textDocument/didChange", {"textDocument": {"uri": probe_uri, "version": 3}, "contentChanges": [{"text": edited2}]})
    cp = pos(edited2, "mainLight.\n", offset=len("mainLight."))
    items = c.request("textDocument/completion", {"textDocument": {"uri": probe_uri}, "position": cp, "context": {"triggerKind": 2, "triggerCharacter": "."}})
    labels = [i["label"] for i in items]
    check("completion.structMembers", "position" in labels and "intensity" in labels, str(labels))

    edited3 = probe + "\nvoid extra3() {\n    vec3 n;\n    n.\n}\n"
    c.notify("textDocument/didChange", {"textDocument": {"uri": probe_uri, "version": 4}, "contentChanges": [{"text": edited3}]})
    cp = pos(edited3, "n.\n", offset=2)
    items = c.request("textDocument/completion", {"textDocument": {"uri": probe_uri}, "position": cp, "context": {"triggerKind": 2, "triggerCharacter": "."}})
    labels = [i["label"] for i in items]
    check("completion.swizzle", "x" in labels and "xy" in labels and "rgb" in labels and "xyz" in labels and len(labels) == 117, f"{len(labels)} items")
    xy = next((i for i in items if i["label"] == "xy"), None)
    check("completion.swizzleType", xy is not None and xy.get("detail") == "vec2", "")

    # folding
    ranges = c.request("textDocument/foldingRange", {"textDocument": {"uri": probe_uri}})
    check("foldingRange", len(ranges) >= 5, f"{len(ranges)} ranges")

    # formatting
    messy = "void main(){\nfloat x=1.0+2.0;\nif(x>0.5){\ndiscard;\n}\n}\n"
    formatted_expected = "void main() {\n    float x = 1.0 + 2.0;\n    if (x > 0.5) {\n        discard;\n    }\n}\n"
    c.notify("textDocument/didChange", {"textDocument": {"uri": probe_uri, "version": 5}, "contentChanges": [{"text": messy}]})
    edits = c.request("textDocument/formatting", {"textDocument": {"uri": probe_uri}, "options": {"tabSize": 4, "insertSpaces": True}})
    check("formatting", len(edits) == 1 and edits[0]["newText"] == formatted_expected, str(edits)[:200])
    c.notify("textDocument/didChange", {"textDocument": {"uri": probe_uri, "version": 6}, "contentChanges": [{"text": formatted_expected}]})
    edits = c.request("textDocument/formatting", {"textDocument": {"uri": probe_uri}, "options": {"tabSize": 4, "insertSpaces": True}})
    check("formatting.idempotent", edits == [], str(edits)[:120])
    c.notify("textDocument/didChange", {"textDocument": {"uri": probe_uri, "version": 7}, "contentChanges": [{"text": messy}]})
    edits = c.request("textDocument/rangeFormatting", {
        "textDocument": {"uri": probe_uri},
        "range": {"start": {"line": 1, "character": 0}, "end": {"line": 3, "character": 0}},
        "options": {"tabSize": 4, "insertSpaces": True},
    })
    expected_range = "    float x = 1.0 + 2.0;\n    if (x > 0.5) {\n        discard;"
    check("rangeFormatting", len(edits) == 1 and edits[0]["newText"] == expected_range and edits[0]["range"]["start"]["line"] == 1 and edits[0]["range"]["end"]["line"] == 3, str(edits)[:200])
    c.notify("textDocument/didChange", {"textDocument": {"uri": probe_uri, "version": 8}, "contentChanges": [{"text": probe}]})

    # diagnostics: broken file (message trimmed)
    c.notify("textDocument/didOpen", {"textDocument": {"uri": broken_uri, "languageId": "glsl", "version": 1, "text": broken}})
    diag = c.request("textDocument/diagnostic", {"textDocument": {"uri": broken_uri}})
    items = diag["items"]
    check("diagnostic.errors", len(items) >= 2 and any("undeclared" in i["message"] for i in items), str(items[:2])[:200])
    check("diagnostic.trimmed", all(i["message"] == i["message"].strip() and i["message"] for i in items), "")

    # ShaderToy style injection: diagnostics clean + implicit uniforms complete + hover
    c.notify("textDocument/didOpen", {"textDocument": {"uri": shadertoy_uri, "languageId": "glsl", "version": 1, "text": shadertoy}})
    diag = c.request("textDocument/diagnostic", {"textDocument": {"uri": shadertoy_uri}})
    check("shadertoy.diagnosticClean", len(diag["items"]) == 0, str(diag["items"])[:300])
    cp = pos(shadertoy, "fragCoord / iResolution", offset=len("fragCoord / "))
    items = c.request("textDocument/completion", {"textDocument": {"uri": shadertoy_uri}, "position": cp, "context": {"triggerKind": 1}})
    labels = [i["label"] for i in items]
    check("shadertoy.completion", "iResolution" in labels and "iTime" in labels and "iChannel0" in labels and "mainImage" in labels, f"{len(labels)} items")
    hp = pos(shadertoy, "iTime", offset=2)
    h = c.request("textDocument/hover", {"textDocument": {"uri": shadertoy_uri}, "position": hp})
    check("shadertoy.hover", h is not None and "playback time" in h["contents"]["value"].lower(), (h or {}).get("contents", {}).get("value", "")[:80])
    syms = c.request("textDocument/documentSymbol", {"textDocument": {"uri": shadertoy_uri}})
    main_image = find_symbol(syms, "mainImage")
    check("shadertoy.documentSymbol", main_image is not None and {"fragColor", "fragCoord"} <= set(child_names(main_image)), str(main_image and child_names(main_image)))

    # ShaderToy 指令：#iUniform / #iChannelN / #iVertex 不报错，#include 可解析。
    with tempfile.TemporaryDirectory(prefix="winc-shadertoy-glsl-lsp-directives-") as workdir:
        open(os.path.join(workdir, "common.glsl"), "w").write(
            "vec3 included_color() {\n    return vec3(0.25, 0.5, 0.75);\n}\n"
        )
        directives_text = """#iUniform float gain = 0.5
#iChannel0 "tex.png"
#iChannel0::WrapMode "Clamp"
#iVertex "default"
#iKeyboard
#iBogus 1
#include "common.glsl"
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    fragColor = vec4(included_color() * gain, 1.0);
}
"""
        directives_path = os.path.join(workdir, "directives.glsl")
        open(directives_path, "w").write(directives_text)
        directives_uri = "file://" + directives_path
        c.notify("textDocument/didOpen", {"textDocument": {"uri": directives_uri, "languageId": "glsl", "version": 1, "text": directives_text}})
        diag = c.request("textDocument/diagnostic", {"textDocument": {"uri": directives_uri}})
        check("directives.diagnosticClean", len(diag["items"]) == 0, str(diag["items"])[:300])
        cp = pos(directives_text, "* gain", offset=len("* "))
        items = c.request("textDocument/completion", {"textDocument": {"uri": directives_uri}, "position": cp, "context": {"triggerKind": 1}})
        labels = [i["label"] for i in items]
        check("directives.uniformCompletion", "gain" in labels, f"{len(labels)} items")
        hp = pos(directives_text, "* gain", offset=3)
        hov = c.request("textDocument/hover", {"textDocument": {"uri": directives_uri}, "position": hp})
        value = (hov or {}).get("contents", {}).get("value", "")
        check("directives.uniformHover", "gain" in value and "float" in value, value[:120])
        c.notify("textDocument/didClose", {"textDocument": {"uri": directives_uri}})
        vertex_text = """out vec2 vUV;
void main() {
    int id = gl_VertexID % 3;
    vUV = vec2(0.0);
    gl_Position = vec4(float(id), 0.0, 0.0, 1.0);
}
"""
        vertex_path = os.path.join(workdir, "vertex.glsl")
        open(vertex_path, "w").write(vertex_text)
        vertex_uri = "file://" + vertex_path
        c.notify("textDocument/didOpen", {"textDocument": {"uri": vertex_uri, "languageId": "glsl", "version": 1, "text": vertex_text}})
        vdiag = c.request("textDocument/diagnostic", {"textDocument": {"uri": vertex_uri}})
        check("directives.vertexStageClean", len(vdiag["items"]) == 0, str(vdiag["items"])[:300])
        c.notify("textDocument/didClose", {"textDocument": {"uri": vertex_uri}})
        keyboard_text = """#iKeyboard
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    bool held = isKeyDown(Key_Space) || isKeyPressed(Key_LeftArrow) || isKeyToggled(Key_A) || isKeyReleased(Key_Z);
    fragColor = vec4(held ? 1.0 : 0.0);
}
"""
        keyboard_path = os.path.join(workdir, "keyboard.glsl")
        open(keyboard_path, "w").write(keyboard_text)
        keyboard_uri = "file://" + keyboard_path
        c.notify("textDocument/didOpen", {"textDocument": {"uri": keyboard_uri, "languageId": "glsl", "version": 1, "text": keyboard_text}})
        kdiag = c.request("textDocument/diagnostic", {"textDocument": {"uri": keyboard_uri}})
        check("directives.keyboardClean", len(kdiag["items"]) == 0, str(kdiag["items"])[:300])
        c.notify("textDocument/didClose", {"textDocument": {"uri": keyboard_uri}})
        cubemap_text = """#iChannel0 "sky_{}.jpg"
#iChannel0::Type "CubeMap"
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec3 dir = normalize(vec3(fragCoord, 1.0));
    fragColor = vec4(texture(iChannel0, dir).rgb, 1.0);
}
"""
        cubemap_path = os.path.join(workdir, "cubemap.glsl")
        open(cubemap_path, "w").write(cubemap_text)
        cubemap_uri = "file://" + cubemap_path
        c.notify("textDocument/didOpen", {"textDocument": {"uri": cubemap_uri, "languageId": "glsl", "version": 1, "text": cubemap_text}})
        cdiag = c.request("textDocument/diagnostic", {"textDocument": {"uri": cubemap_uri}})
        check("directives.cubemapClean", len(cdiag["items"]) == 0, str(cdiag["items"])[:300])
        c.notify("textDocument/didClose", {"textDocument": {"uri": cubemap_uri}})

    c.close()
    print("FAILED:", failed if failed else "none")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
