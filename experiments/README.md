# WincShaderToy 最小实验（Phase 0）

三个最小实验，用于验证实现前最关键的三个未知量。环境：macOS（Apple M5），Rust 1.99.1，
Winc debug 构建（0.4.0，`/Users/laevatain/Documents/Code/Winc/target/debug/winc`），
Python 3.9，wgpu 31.0.1 / naga 31.0.1 / glslang crate 0.9（glslang 11.1.0-1366）。

三个 Winc 实验都跑在隔离的 HOME 里（`/tmp/winc-exp*`），没有动用户真实的 Winc 配置，
用户自己的 Winc（pid 52049）全程未受影响。

---

## 实验 1：GLSL(ShaderToy 风格) → glslang → SPIR-V → wgpu 离屏渲染

代码：`render-pipeline/`；产物：`render-pipeline/out/`（`report.json`、4 个 shader × 2 个尺寸的 PNG、改写后的 `.prepared.glsl`）。

做法：读取 `shaders/*.glsl`，去掉 `#version` 行和 `precision` 语句，注入 preamble：

- `#version 450` + std140 uniform block `WstGlobals { vec4 res; vec4 time; vec4 mouse; }`
  配 `#define iResolution (wst_g.res.xyz)`、`iTime`、`iTimeDelta`、`iFrame`、`iMouse`；
- `layout(location = 0) out vec4 wst_out;`、`#define gl_FragColor wst_out`、`#define texture2D texture`；
- 纹理用 Vulkan 风格分离绑定：`uniform texture2D wst_ch0_tex`（binding 1）+ `uniform sampler wst_ch0_sampler`（binding 2），
  `#define iChannel0 sampler2D(wst_ch0_tex, wst_ch0_sampler)`；
- 只有 `mainImage` 没有 `main` 时追加包装 `void main() { mainImage(wst_color, gl_FragCoord.xy); wst_out = wst_color; }`。

用 glslang crate 在进程内编成 SPIR-V（Target::Vulkan 1.0 / SPIRV 1.0），交给
`wgpu::ShaderSource::SpirV`（wgpu `spirv` feature → naga spv-in），离屏渲染到 Rgba8Unorm
并回读成 RGBA，统计均值/非黑比例/哈希并写 PNG。

结果（4 个 shader 全部通过）：

| shader | 风格 | glslang（首次/稳定） | naga+wgpu 建管线 | 512² 帧+回读 | 1024² 帧+回读 |
| --- | --- | --- | --- | --- | --- |
| wave | mainImage + iTime + iResolution，无 #version | 42–55 / 0.7 ms | 5–9 ms | 0.50 ms | 0.75–0.79 ms |
| tunnel300 | `#version 300 es` + 16 次循环 + fwidth | 0.7–0.8 ms | 5.7–11 ms | 1.2 ms | 1.0–1.3 ms |
| plasma | `main()` + gl_FragColor + 数组 + 循环 | 0.7 ms | 18–27 ms | 0.55 ms | 0.94 ms |
| sampled | `texture(iChannel0, uv)` 双采样 | 0.7 ms | 85 ms（首次） | 0.51 ms | 0.70 ms |

关键发现：

- **naga 31 的 SPIR-V 前端不接受 glslang 对 `uniform sampler2D` 生成的 `OpTypeSampledImage` 变量**
  （`InvalidId(48)`）。改成「分离 texture + sampler + `sampler2D(tex, smp)` 宏」后 SPIR-V 是普通的
  image/sampler 变量，naga 正常映射成 binding 1 纹理 / binding 2 采样器，采样结果正确（见 `out/sampled_512x512.png`）。
- 本机（Apple M5，Metal）`Rgba16Float`、`Rgba32Float` 均可作为 render attachment 且可线性过滤（`FLOAT32_FILTERABLE=true`），
  浮点 FBO（多 pass/ping-pong）不需要降级。
- 编译耗时主要在首次调用和建管线；重编一个 shader 约 0.7–0.8 ms，热帧渲染+回读约 0.5–1.3 ms。
- `#version 300 es` 改成 `#version 450` 时直接删掉 `precision ...;` 更省事；`fwidth` 等导数函数正常。

## 实验 2：languageServers 分发链路（最小插件 + dummy LSP）

代码：`lsp-chain/plugin/plugin.json`（declarative，`languageServers: [{language: "glsl", command: "winc-exp-lsp"}]`）、
`lsp-chain/bin/winc-exp-lsp`（Python 写的假 LSP，记录所有消息）；结果：`lsp-chain/results/lsp-probe.log`、`winc-win.png`。

- `winc plugin check`：合法清单 0 错误。
- 负向验证：把 `languageServers.command` 写成 `${plugin:dir}/bin/winc-exp-lsp` →
  `「command」中的 ${plugin:dir} 不能用于语言服务器命令，这里只能引用 ${setting:<key>}`。与源码推断一致。
- 真实链路：隔离 HOME 中用 `plugins.dev` + `state.developmentPlugins`（含批准记录）注册开发插件，
  把 `winc-exp-lsp` 放进 PATH，`winc --new-instance hello.glsl` 启动后：
  1. Winc 自动发现 PATH 上的服务器并启动（无需交互确认，`lsp.autoStart` 未开也能起）。
  2. 收到 `initialize`（Winc 的 client capabilities，与 `client/writer.rs` 一致）→ 回 capabilities。
  3. 收到 `initialized` → `textDocument/didOpen`（`languageId=glsl`，version=1，全文）。
  4. Winc 主动请求：`textDocument/diagnostic`（pull）、`inlayHint`、`semanticTokens/full`、`documentSymbol`、`foldingRange`。
  5. 假 LSP 推的 `publishDiagnostics` 和 inlay hint 都在界面上生效：状态栏显示服务器名 `winc-exp-lsp` 与「问题 2」，
     第 2 行有红色波浪线，第 3 行显示 `probe:` 内联提示。
- 注意：同时声明 `diagnosticProvider` 又 `publishDiagnostics` 会出现**重复诊断**（截图里「问题 2」是同一条经两条通道各来一次）。
  正式 LSP 应二选一（建议 pull，Winc 打开就会拉）。
- 未覆盖：交互式 `completion`/`hover`/`signatureHelp`/格式化（需要真实按键或鼠标；osascript 无辅助功能权限）。

## 实验 3：canvas 帧吞吐与 redraw 节奏

代码：`canvas-throughput/plugin/`（Python 主进程：收到 `winc/pageOpened` → `winc/render` 发 canvas 节点 →
应答 `winc/canvasFrame` → 发 `winc/redrawCanvas` 续帧；支持 `WST_CANVAS_FORMAT`/`CAP`/`PACE_MS` 环境变量）；
结果：`canvas-throughput/results/canvas-win.png`。

- 用 `state.previewDefaults: [{pattern: "*.glsl", provider: {plugin, page: "preview"}, mode: "split"}]`
  让 `.glsl` 文档自动以 split 方式显示 `where: "preview"` + `preview: {languages: ["glsl"]}` 的页面——
  效果与 VSCode shader-toy 的分屏预览一致（左编辑器右画布）。
- **代码插件还需要批准 `codeActivation` 权限**（Winc 按 main 命令、`documents`、`pages` 生成一个签名，放进
  `permissions`/`granted`）；只批准 `process` 时插件停在 pending、不会启动。
- 协商到的 canvas 能力：`canvases=8`、`pixelSide=8192`、`maxHeight=4096`、`minHeight=96`、
  `inlineFrameBytes=778240`（760 KiB）、`frameBytes=64 MiB`、`placements` 含 `preview`。
- 预览窗格逻辑尺寸 569×716（窗口 1280×820、scale=2）→ `canvasFrame` 请求 1266×1496 物理像素、`scale=2`，
  `rgbaFile` 模式给 `target: {path, token}`，插件写文件后回 `{width, height, token, bytes}`。
- 实测（Python 主进程，纯色帧，不含渲染成本）：

| 模式 | 回帧尺寸 | 每帧字节 | 插件应答耗时（写文件/base64） | 平均间隔 | 吞吐 |
| --- | --- | --- | --- | --- | --- |
| rgbaFile，无节拍 | 433×511（cap 512） | 0.84 MiB | 0.11 ms | 3.88 ms | **257.7 fps** |
| rgbaFile，无节拍 | 866×1023（cap 1024） | 3.4 MiB | 0.33 ms | 5.09 ms | **196.5 fps** |
| rgbaFile，无节拍 | 1266×1496（原生） | 7.2 MiB | 0.70 ms | 5.66 ms | **176.7 fps** |
| rgbaFile，pace 10 ms | 433×511 | 0.84 MiB | 0.18 ms | 12.9 ms | 77.5 fps |
| rgbaFile，pace 16.7 ms | 433×511 | 0.84 MiB | 0.20 ms | 21.3 ms | 46.9 fps |
| rgbaBase64（Winc 自动把请求缩到 405×479） | 405×479 | 0.74 MiB | **2.25 ms** | 18.0 ms | **55.5 fps** |

关键发现：

- **必须用 `rgbaFile`**：`rgbaBase64` 有 760 KiB 上限（Winc 会把请求尺寸自动缩小到能塞下），且 Python 里
  base64+管道传输 1 MiB 级回复平均 2.25 ms，吞吐封顶 ~55 fps，连 60 fps 都到不了。
- `rgbaFile` 的传输完全不是瓶颈：原生 1266×1496（7.2 MiB/帧）无节拍还能跑 176.7 fps，插件侧写文件+JSON 仅 0.7 ms。
- 加节拍后间隔 ≈ sleep + (3–4.5 ms) 的 Winc 回路开销（睡 10 ms → 12.9 ms；睡 16.7 ms → 21.3 ms）。
  要稳定 60 fps，应该用「目标时刻 = 上一帧 + 16.67 ms」的 deadline 调度，或者直接 12–13 ms pace 再按实测微调。
- 拉取式：插件不发 `winc/redrawCanvas` Winc 就不再要帧；画布不可见时 Winc 也会停止请求，不需要自己判断可见性。
- 截图确认最后一帧的颜色（frame 239 → rgb(137,35,19)）正确显示在右侧预览区。

---

> **正式实现已落到 `crates/winc-shadertoy-glsl-lsp/`**（见其 README）：在原型的九项能力上补齐了
> references/rename/documentHighlight、declaration/typeDefinition/implementation、层级 documentSymbol、
> inlayHint、格式化/范围格式化、ShaderToy 注入与诊断清理、控制流关键字补全；协议级检查 70 项全过。
> 本节保留原型的验证记录。

## 实验 4：GLSL LSP 的 Rust 实现验证（原型）

代码：`lsp-rust/`（crate `winc-glsl-lsp-proto`，`src/main.rs` 930 行；依赖 `shader-sense 2.1.1`、
`lsp-server 0.7.8`、`lsp-types 0.95`、`tree-sitter 0.25`）；协议级测试 `lsp-rust/lsp_protocol_test.py`；
Winc 端到端夹具 `lsp-rust/winc-plugin/`；产物 `lsp-rust/results/`（两张截图、会话日志）。

### 生态调研

| crate | 是什么 | 结论 |
| --- | --- | --- |
| `shader-sense` 2.1.1（MIT，2026-12 更新） | 符号检查用 tree-sitter-glsl，校验用进程内 glslang；自带 1.08 MB `glsl-intrinsics.json`（87 类型、161 函数重载、28 常量、10 变量、30 关键字、14 宏，带签名/描述/需求字段） | **选作原型底座** |
| `shader_language_server` 2.1.1（同仓库） | 现成 LSP：completion/hover/signature/semanticTokens/inlayHint/formatting/goto/documentSymbol/diagnostics/workspaceSymbol | 可参考（MIT）：semanticTokens legend 只有 macro/parameter/enum_member/enum，格式化依赖外部 clang-format，无 rename/references |
| `glslint` 0.9.0 | tower-lsp 的 checker + LSP，带 ShaderToy preset（prelude + `mainImage→main` epilogue） | 校验外调 glslangValidator，符号是行级扫描，功能面窄；可借鉴 ShaderToy preset 思路 |
| `tree-sitter-glsl` 0.2 | 158 行 grammar（扩展 tree-sitter-c），支持 precision/attribute/varying/layout、有错误恢复 | 被 shader-sense 使用，质量足够 |
| `glsl` 7 / `glsl-lang` 0.8 | 桌面 GLSL 4.5/4.6 完整 AST/LALR 解析器 | 不适合 ES 语义与不完整代码，未采用 |

### 原型实现与验证结果

- **位置编码**：服务器声明 `positionEncoding: "utf-32"`，Winc 接受（`crates/winc-lsp/src/protocol.rs:792` 明确支持
  utf-32/utf-16），而 shader-sense 的列号本来就是 Unicode 字符数，零转换——省掉一整套 UTF-16 适配。
- **已实现特性**：initialize、全量同步、pull 诊断（glslang in-process，`GlslTargetClient::None` → WebGL 语义，
  ES 300 正常校验）、`semanticTokens/full`（legend [type,struct,function,variable] + [declaration,definition,readonly]；
  用 tree-sitter 遍历 identifier/type_identifier/primitive_type 节点 + 作用域解析，probe 文件 45 个 token，覆盖用户符号与内置类型/函数）、
  completion（内置库 340 项 + 作用域内用户符号；`.` 触发 struct 成员 `position`/`intensity` 与 vec swizzle：vec3 生成 117 项并带结果类型；
  每项带 markdown 签名/描述/在线文档链接）、hover（用户函数签名 + 内置函数签名/描述/链接）、signatureHelp（用户/内置重载、activeParameter）、
  definition、documentSymbol（平铺）、foldingRange（花括号）、inlayHint 占位返回空。
- **协议级测试**：`python3 experiments/lsp-rust/lsp_protocol_test.py` **22/22 通过**。
- **Winc 端到端**：与实验 2 同法的隔离 HOME + 声明式插件，把 release 二进制放到 PATH 作为 `winc-glsl-lsp-proto`。
  打开 `probe.glsl`：initialize → didOpen → diagnostic(0 项) → inlayHint → semanticTokens/full → documentSymbol → foldingRange 全部 ok；
  截图 `lsp-rust/results/winc-probe.png` 状态栏显示 `winc-glsl-lsp-proto`，语义着色生效。
  打开 `broken.glsl`：pull 诊断 5 项，编辑器红色波浪线 + 状态栏 ⊗5（`results/winc-broken.png`、`results/winc-broken-session.log`）。
- **性能**（Apple M5，debug 构建）：第一次 analyze（编译 tree-sitter query + 解析）约 100–140 ms，热身后编辑重分析 1.4–1.6 ms；
  第一次 glslang 校验约 25–34 ms，之后 1–2 ms；semanticTokens/documentSymbol/folding 请求 <1–3 ms；340 项补全 2.5 ms。
- **体积与构建**：release 二进制 15.7 MB（含 glslang + tree-sitter + shader-sense + 1MB 内置数据），release 构建 48.6 s（依赖已编译）；
  依赖树里带 HLSL/WGSL 部分（hassle-rs/naga/wesl），如果精简可只 vendor shader-sense 的 GLSL 部分。

### 对照 webgl-glsl-editor 还缺什么

- 未实现、需要补：references / rename+prepareRename / documentHighlight（可复用原型里「tree-sitter 标识符 + 作用域解析」的同一条路径，预计 150–250 行）；
  documentSymbol 层级与函数参数子节点；inlayHint（参数名）；格式化（上游 shader-language-server 依赖外部 clang-format，
  需要移植 TS 的 token 流格式化器或写简化版，估 300–600 行）；`#extension`/`#version`/stage 门控
  （shader-sense 的 `RequirementParameter::is_met` 对 GLSL 版本与扩展是 TODO 直接放行，需自己启用）；
  内置关键字表缺 `return`/`continue`/`discard`/`do`/`case`/`default`/`true`/`false` 等，需补数据；
  unused 符号 Hint；codeAction（预处理器输出）；ShaderToy 注入（preamble 可经 `GlslCompilationParams.preamble_content`，
  `mainImage→main` 的 epilogue 需自己包装）；glslang 消息行首空格清理。
- 未在真实 GUI 里验证交互触发（completion/hover/signatureHelp 需要真实按键或鼠标；协议级已全部验证）。

**结论**：Rust LSP 路线成立，建议列为正式首选——与渲染主进程同语言、单二进制、无 Node 运行时依赖；
九项核心能力 ~930 行原型即跑通并接入 Winc；补齐全套对齐预计再加 1500–2500 行。分发仍受
`languageServers` 不能用 `${plugin:dir}` 的约束，用 npm 预编译二进制包（per-platform optionalDependencies，类似 glslint）
或 `cargo install`/brew 走 `install` 机制即可。

## 对正式插件的直接结论

1. 渲染后端：Rust 主进程 + glslang(crate) → SPIR-V → wgpu `ShaderSource::SpirV`，在 Apple M5 上四个典型 shader 全部通过；
   纹理通道从第一天起就按「分离 texture + sampler + `sampler2D(tex, smp)` 宏」设计。
2. 帧传输：canvas 节点只声明 `rgbaFile`；插件自己节流到 60 fps（deadline 调度），帧分辨率可按需回传小于请求尺寸。
3. LSP：`languageServers` 走 PATH/npm/localBin 分发（不能用 `${plugin:dir}`），`glsl` 文档一打开 Winc 就会拉起；
   诊断只走 pull 或 push 一条通道；打开文档时 Winc 自动请求 semanticTokens/inlayHint/documentSymbol/foldingRange，补全/悬停按需触发。
   实现语言选 **Rust**（实验 4 原型已验证）：基于 `shader-sense`，声明 `utf-32` 位置编码，单二进制、无 Node 依赖；
   分发用 npm 预编译二进制包或 cargo/brew 安装命令。
4. 插件清单：`type: code` 主进程 + `pages`（`where: "preview"`、`preview.languages: ["glsl"]`）+ `languageServers` 可以放在同一个插件里；
   开发/测试时注意 `codeActivation` 权限的签名要一起批准。

## 未覆盖 / 下一步可验证

- 实验 1 的 wgpu 渲染与实验 3 的文件传输已在正式主进程（`crates/winc-shadertoy`）合并并在真实 Winc
  中跑通单 pass 预览（详见 `crates/winc-shadertoy/README.md`）；LSP 已正式化为 `crates/winc-shadertoy-glsl-lsp`（二进制 `winc-shadertoy-glsl-lsp`）。
- Phase 2 已在 `crates/winc-shadertoy` 实现：`#iChannelN` 多 pass / self 反馈 / 图片纹理与采样设置、`#include`、`#iUniform`、`#iVertex`、多文件诊断；块外用户 uniform 仍不支持（改用 `#iUniform`）。
- Phase 3 已实现：`winc/canvasFrame.events` 的 `down`/`move`/`up`/`cancel` 映射到 `iMouse` / `iMouseButton`（含 `scale` 逻辑像素到渲染像素换算与 zw 正负号），`#iKeyboard`（键盘纹理 + `Key_*` 常量 + `isKeyDown` 等辅助函数，LSP 同步注入声明），`CubeMap` 通道（`#iChannelN::Type "CubeMap"` + 单个 `{}` 占位符六面文件）。协议级 FakeWinc 测试覆盖事件与 CubeMap 六面采样，真实 Winc 中验证了 CubeMap 与 `keyboard.glsl` 渲染（`winc-cubemap.png`、`winc-keyboard.png`）。
  尚未覆盖：Winc 不转发按键松开（`#iKeyboard` 以单帧脉冲近似按住/松开）、画布 `wheel`/`pinch` 未映射、`#iFirstPersonControls`、音频、远程 `https://` 纹理、`#iUniform` 交互滑条；真实窗口中未用人工指针/键盘输入验证（协议级已覆盖）。
- 交互式 LSP 请求（completion/hover/signatureHelp/formatting）在真实窗口里未触发（协议级测试已覆盖）；`winc/lspRequest` 转发未测。
- 仅在 macOS（Apple M5 / Metal）上测过；Linux/Windows 的 wgpu 后端与 8 位/16 位浮点 FBO 支持需要后续在对应平台确认。
