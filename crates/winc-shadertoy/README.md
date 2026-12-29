# winc-shadertoy（渲染主进程：Phase 1–3）

Winc 的 ShaderToy 插件的 code-plugin 主进程：接收 Winc 的文档与页面事件，解析 ShaderToy
指令（`#include` / `#iChannelN` 多 pass 与 2D / CubeMap 纹理 / `#iUniform` / `#iVertex` /
`#iKeyboard`），处理画布的指针与键盘输入事件（`iMouse` / `iMouseButton` / `iKeyboard`），用
glslang → SPIR-V → wgpu 离屏渲染 GLSL，把 RGBA 帧写回 Winc 画布，并把编译错误通过
`winc/setDiagnostics` 映射回各文件行号。

## 运行方式

插件清单在仓库根目录 [`plugin.json`](../../plugin.json)，主进程二进制位于
`.winc-bin/winc-shadertoy`，由 [`scripts/dev-build.sh`](../../scripts/dev-build.sh) 构建并安装：

```bash
./scripts/dev-build.sh debug    # 开发迭代
./scripts/dev-build.sh release  # 真实 Winc 使用（编译/首帧/LSP 响应明显更快）
```

`dev-build.sh` 同时构建 `crates/winc-shadertoy-glsl-lsp` 并复制到 `target/bin/winc-shadertoy-glsl-lsp`，
需要把该目录加入 PATH 供 Winc 的 `languageServers` 拉起。

开发时常驻环境变量：

| 变量 | 作用 |
| --- | --- |
| `WST_LOG` | 日志文件路径（追加写入：初始化、每 pass 编译耗时、诊断数、每 120 帧 fps 统计） |

CLI：

```bash
winc-shadertoy --version     # winc-shadertoy 0.1.0
winc-shadertoy --selftest    # 无 Winc 环境下编译并渲染内置 shader（256²，t=0/1，10 帧均时）
winc-shadertoy --selftest path/to/shader.glsl     # 指令按文件所在目录解析
```

## 代码结构

| 文件 | 职责 |
| --- | --- |
| `src/main.rs` | 入口：`--version` / `--selftest`；否则启动 stdin 读线程与 `App::run`；GPU 初始化失败以退出码 1 报错 |
| `src/protocol.rs` | `Content-Length` 帧读写：`spawn_reader()`、`send()`、`notification()`、`response()`、`error_response()` |
| `src/document.rs` | `Document`：从 `winc/documentOpened` / `winc/documentChanged` 维护全文，支持全文替换与按顺序增量（1 起始行列，列按字符） |
| `src/directives.rs` | ShaderToy 指令词法/语法解析：`#include`、`#iChannelN` 与 `::MagFilter/MinFilter/WrapMode/Type`、`#iUniform`、`#iVertex`；std140 自定义 uniform 布局与默认值写入 |
| `src/preprocess.rs` | 单文件预处理：展开 `#include`（相对路径、循环/缺失检测、行来源追踪）、收集通道/纹理设置/自定义 uniform/顶点文件、剥离指令行与 `#version`/`precision` |
| `src/transform.rs` | 生成 GLSL 450（片段 / 顶点）：统一 `WstGlobals` std140 块、`iResolution/iTime/iTimeDelta/iFrame/iMouse/iDate/iSampleRate/iChannelResolution/iChannelTime` 与 `iChannel0..3` 宏、`gl_FragColor`/`texture2D` 宏、`out vec4` 别名、`mainImage` wrapper；顶点 `gl_VertexID` 映射、`gl_Position.y` 翻转、按名字给 varying 分配 location |
| `src/scene.rs` | 场景构建：递归发现缓冲区 pass、拓扑排序（依赖在前）、编译每个 pass 的管线、加载纹理、生成多文件诊断；出错时保留上一份有效场景 |
| `src/render.rs` | wgpu 渲染层：4 通道 bind group（binding 0 uniform；1..4 纹理；5..8 采样器）、每 pass 离屏目标（反馈 pass 乒乓双纹理）、图片解码/翻转/Mip 链、按顺序渲染并回读根 pass（行序翻转到 Winc 顶部） |
| `src/diagnostics.rs` | 解析 glslang 日志（过滤 `compilation terminated` 汇总行）、按行来源映射回根文档/包含文件/缓冲区/顶点文件、生成多文件 `winc/setDiagnostics` 载荷 |
| `src/input.rs` | 画布输入事件：指针拖动状态（`iMouse` / `iMouseButton` 归一化坐标与正负号）、Winc 按键名 → 浏览器 keyCode、`#iKeyboard` 四行状态（按住/按下/切换/松开） |
| `src/app.rs` | 状态机：文档/页面表、编辑防抖（120 ms，任何文档改动都会触发重编译）、`winc/redrawCanvas` 调度与 60 fps 节拍控制器、按文档跟踪已报告诊断的文件、每帧应用输入事件并上传键盘纹理 |
| `src/log.rs` | `WST_LOG` 文件日志 |

## 与 Winc 的协议

接收：

- 通知：`winc/initialize`（读取 `settings.maxDimension` / `settings.fps`）、`winc/settingsChanged`、
  `winc/documentOpened`、`winc/documentChanged`、`winc/documentClosed`、`winc/pageOpened`、
  `winc/pageMoved`（画布自动铺满页面，忽略）、`winc/pageClosed`、`winc/exit`。
- 请求：`winc/canvasFrame` → 按顺序应用 `events`（指针/键盘输入）、渲染一帧（或复用上一份有效场景）、
  写 `target.path`、回复 `{width, height, token, bytes}`。`width/height/scale` 用于把事件的逻辑像素坐标
  换算为渲染像素坐标与 `#iKeyboard` 状态；`wheel` / `pinch` 事件暂不映射到内建量。

发送：

- `winc/render`：页面节点只有一个画布（`rgbaFile`，不设 `height`，自动铺满整个页面）；
  没有工具栏、按钮或状态文本，预览区只显示渲染结果。
- `winc/redrawCanvas`：有打开的预览页面时，按 fps 间隔减去处理耗时持续发出下一次重绘请求。
- `winc/setDiagnostics`：只补充主进程独有的渲染侧问题（见「诊断与 Winc 设置」）。按文件列出路径、
  可选 `revision` 与整行范围问题；打开的文档带当前 `revision`，未打开的缓冲区 / 包含文件只带路径。
  之前报告过、本次已消失的文件会收到空列表。

## 诊断与 Winc 设置

诊断的展示完全交给 Winc：波浪线、行号栏圆点、文件树徽标、状态栏计数、问题面板，以及
`editor.inlineDiagnostics` 控制的行内浅色与行尾说明，都由 Winc 按其主题和设置绘制；插件不自己实现
编辑器或预览区的诊断样式。

- **静态诊断走 Winc 的 LSP 管道**：GLSL 语法/编译错误、`#iUniform`/`#include` 等指令问题由
  `winc-shadertoy-glsl-lsp` 通过 `textDocument/diagnostic` 提供，和 Winc 里其它语言一样受 Winc 诊断设置控制。
  主进程不再重复发送这些错误，因此同一个错误只显示一次（文件树徽标、状态栏与行内说明一致，
  行内诊断不会出现 `+1`）。
- **主进程只补充 LSP 覆盖不到的渲染侧问题**，经 `winc/setDiagnostics` 交给 Winc 以同一套设置显示：
  缺失纹理 / 缓冲区 / 顶点文件、纹理解码失败、缓冲区环、非法或不支持的指令、无入口点、GPU 管线
  （naga/wgpu）错误，以及**未打开**的缓冲区 / 顶点着色器文件的编译错误。
- 已打开在编辑器里的缓冲区 / 顶点文件由 LSP 校验；主进程不重复报告。文件在 Winc 中打开时，主进程
  立即发送空列表撤下之前对它的报告，改由 LSP 接管。包含文件中的编译错误由 LSP 标在根文档的
  `#include` 行，主进程同样不重复发送。

## ShaderToy 指令（Phase 2）

指令写在文件行首（允许前导空白，忽略块注释内的行），指令行在编译前被剥离/改写；行来源单独
追踪，所以错误行号仍指向原文件。

| 指令 | 说明 |
| --- | --- |
| `#include "path"` | 相对当前文件目录（支持 `file://` / `buf://` 前缀）；循环与缺失会报错；错误定位到包含文件或包含指令行。打开文档优先于磁盘内容，编辑缓冲区/包含文件会触发根文档重编译。 |
| `#iChannelN "path"` | `N` 为 0..3。`.png` / `.jpg` / `.jpeg` 作为图片纹理（RGBA8，按 ShaderToy 约定上下翻转上传）；其它路径作为**缓冲区 pass**（另一个 GLSL 文件，按相同分辨率离屏渲染后供采样）；`"self"` / `"file://self"`（或指向自身文件的路径）为反馈乒乓：读取上一帧、写另一张纹理。图片缓存以 `(路径, mtime, 字节数, mip, cube)` 为键，源文件改动后重编译即重新解码，缺失/错误结果不缓存；缓存按 128 MiB 解码字节预算 LRU 淘汰。 |
| `#iChannelN::MagFilter "Nearest"\|"Linear"` | 采样器放大过滤。 |
| `#iChannelN::MinFilter "Nearest"\|"Linear"\|"NearestMipMapNearest"\|"NearestMipMapLinear"\|"LinearMipMapNearest"\|"LinearMipMapLinear"` | 缩小过滤；带 `MipMap` 时图片会生成完整 Mip 链。 |
| `#iChannelN::WrapMode "Clamp"\|"Repeat"\|"Mirror"` | 采样器寻址模式。默认：图片 `Repeat`，缓冲区/反馈 `Clamp`。 |
| `#iChannelN::Type "Texture2D"\|"CubeMap"` | `CubeMap` 要求通道路径含恰好一个 `{}` 占位符，按 `e/w/u/d/n/s`、`east/west/up/down/north/south`、`px/nx/py/ny/pz/nz`、`posx/negx/posy/negy/posz/negz` 的顺序尝试找齐六面文件，并按 +X、-X、+Y、-Y、+Z、-Z 写入立方体贴图；着色器里 `iChannelN` 声明为 `samplerCube`（`texture(iChannelN, vec3)`）。六面尺寸需一致；缺面、路径无占位符或用于 `self` 时在指令行报错。 |
| `#iUniform <type> <name> [= value] [in {min, max}] [step v]` | 自定义 uniform。`type` 支持 `float/int/vec2-4/ivec2-4/color3`；值可写 `1.0`、`vec3(1.0, 0.5, 0.25)` 等；缺省值取 `in` 的下限，两者都缺报错。注入 uniform 块并用宏暴露名字；当前只使用默认值，没有交互滑条。 |
| `#iVertex "file.glsl"` / `#iVertex "default"` | 自定义顶点着色器文件（`#version` 会被剥离）。`gl_VertexID` 映射到 Vulkan 的 `gl_VertexIndex`，`gl_Position.y` 在包装里翻转以匹配 ShaderToy 的上方为 +y；`out`/`in` varying 按名字在两阶段间分配相同 `location`；错误报到顶点文件。 |
| `#iKeyboard` | 启用键盘输入：提供 `iKeyboard` 纹理（256 键 × 4 行：按住 / 本帧按下 / 切换 / 本帧松开）、`Key_*` 常量与 `isKeyDown` / `isKeyPressed` / `isKeyToggled` / `isKeyReleased` 辅助函数（与 VS Code shader-toy 扩展一致，另补 `Key_Space`）。 |
| `#iFirstPersonControls` | 识别但不支持：报 warning 并剥离指令行。 |
| `#StrictCompatibility` | 识别并忽略。 |

其它未识别的 `#i...`（`i` 后跟大写字母）指令与参数错误（越界通道、非法过滤/寻址值、重复
`#iUniform` 等）会作为诊断报到指令行；`#ifdef` / `#if` / `#else` / `#endif` 等 GLSL 预处理器行保持不变。

### 坐标系与内建量

- 片段 `gl_FragCoord` 采用 ShaderToy / WebGL 约定（原点左下），回读根 pass 时翻转行序；
  渲染目标之间的纹理 uv 一致（`uv = fragCoord / iResolution.xy` 采样同位置），因此缓冲区/反馈
  采样与 ShaderToy 一致。
- `iFrame` 从每次场景成功编译后的第一帧起为 0（反馈/缓冲区的 `iFrame == 0` 初始化分支可用）；
  编译失败保留旧场景与旧帧计数。
- `iResolution` = `(w, h, 1)`；`iTime` 为进程启动以来秒数；`iTimeDelta` 为上一帧到当前帧的间隔
  （首帧为 `1/fps`，上限 0.25 s）；`iDate` 为 UTC `(year, month 0-11, day, seconds)`；
  `iSampleRate` = 44100；`iFrameRate` = 60；`iChannelResolution[i]` 为通道来源尺寸（CubeMap 为单面尺寸，
  未绑定为 0）；`iChannelTime[i]` 为绑定通道的当前时间（未绑定为 0）。
- `iMouse` / `iMouseButton` 见「Phase 3：输入与交互」；`iKeyboard` 仅在 `#iKeyboard` 时注入常量与辅助函数。
- 四个通道固定声明；未绑定通道是 1×1 白色占位纹理（CubeMap 通道为 1×1×6 白色立方体）。

### Uniform 块布局（std140）

| 偏移 | 字段 |
| --- | --- |
| 0 | `vec4 res`（xy 分辨率，z = 1） |
| 16 | `vec4 time`（x iTime，y iTimeDelta，z iFrame） |
| 32 | `vec4 mouse` |
| 48 | `vec4 date` |
| 64 | `vec2 mouse_button`（x 左键，y 右键，按下为 1） |
| 80 | `vec3 ch_res[4]`（步长 16） |
| 144 | 自定义 `#iUniform` 字段（按 std140 对齐） |
| 末尾（对齐 16） | `float ch_time[4]`（步长 16） |

`ch_time` 放在块末尾是为了避开 naga MSL 后端对「步长 16 的标量数组」按自然步长 4 排布的问题：
若其后还有字段，Metal 上偏移会整体前移。自定义 uniform 的 `float`/`vec2`/`vec4` 以及被
`packed_float3` 处理的 `vec3` 与 std140 对齐一致。

## Phase 3：输入与交互

### 指针：`iMouse` / `iMouseButton`

`winc/canvasFrame.events` 中的 `down` / `move` / `up` / `cancel` 按顺序应用；坐标是画布左上角起算的
逻辑像素，插件用请求里的 `scale` 与 `width` / `height` 换算到当前渲染分辨率与 ShaderToy 的左下原点。

- `iMouse.xy`：当前拖动位置（左键或右键按住时随移动更新，松开时取最后位置）。
- `iMouse.zw`：按下位置；按住时为正，松开（最后一个按键松开）或 `cancel` 后取负；绝对值为最近一次按下的坐标。
  未按下过时为 `(0, 0, 0, 0)`。
- `iMouseButton`：`x` 为左键、`y` 为右键，按住为 1、松开为 0（扩展自 VS Code shader-toy 的额外 uniform）。
- 画布节点未开启 `hover`，因此未按键的指针移动不会更新 `iMouse`（与 ShaderToy 一致）；中键与滚轮不参与。

### 键盘：`#iKeyboard`

- 画布获得焦点后 Winc 转发方向键、`Home` / `End` / `PageUp` / `PageDown`、`Space`、`Enter` 与单个字符
  （带 `Ctrl` / `Alt` / `Cmd` 的按键不会送达）；插件按浏览器 `keyCode` 映射（字母大写、数字、标点、导航键），
  对应 `Key_*` 常量。
- 纹理 256×4：行 0「按住」、行 1「本帧按下」、行 2「切换」（每次按下翻转并保持）、行 3「本帧松开」。
  `isKeyDown` / `isKeyPressed` / `isKeyToggled` / `isKeyReleased` 按扩展的 uv 采样；也可直接
  `texelFetch(iKeyboard, ivec2(key, row), 0)`。
- **Winc 只转发按键按下，不转发松开**：插件把每次 `key` 事件当作一次点击——当帧「按住/按下」为 1，
  下一帧「松开」脉冲为 1、随后清零；「切换」持久。按住不放时系统的自动重复会作为新的按下事件送达
  （与 VS Code 扩展能区分按住状态不同）。

## 帧节拍

Winc 是拉模型：插件发 `winc/redrawCanvas`，Winc 再以 `winc/canvasFrame` 取帧。渲染器用三部分
抵消各段开销以稳住 60 fps：

1. 实测 `redrawCanvas` 发出到 `canvasFrame` 到达的 EWMA（Winc 侧开销）；
2. 积分控制器把「实际帧间隔 − 目标间隔」的偏差累加进休眠补偿 `sleep_bias_ms`（本机 `recv_timeout`
   会多睡约 3 ms，控制器自动收敛到 ~3 ms 抵消）；
3. 调度提前量 = Winc 开销 + 休眠补偿。

共享的测试环境上实测 60.0 ± 0.3 fps（见 `tests/results/host.log` 的 `fps stats`）。

## 资源复用与重编译

- 每个 pass 的 bind group 按通道引用的目标层缓存（反馈 pass 最多两份），不再每帧重建；所有 pass 与根 pass 回读记录在同一个 `CommandEncoder` 中一次提交；uniform 块就地打补丁上传，输出像素缓冲与回读映射通道复用喵。
- 文档改动只把自身与依赖它的文档标脏（依赖来自上次构建的缓冲区、顶点着色器、`#include` 与纹理路径）；编辑无关文档不会触发当前预览重编译喵。
- 预览页关闭且没有其它页面引用该文档时立即释放 Scene（管线、uniform 缓冲与全部 GPU 渲染目标），下次打开预览时重新编译喵。

## 设置项（`plugin.json` → `contributes.settings`）

| 键 | 默认 | 范围 | 含义 |
| --- | --- | --- | --- |
| `maxDimension` | 1024 | 128–4096 | 渲染输出长边上限；按请求尺寸等比缩放，所有 pass 使用同一渲染尺寸 |
| `fps` | 60 | 1–120 | 预览目标帧率 |

## 测试

```bash
cd crates/winc-shadertoy
cargo test                               # 28 个单元测试（指令解析/布局、预处理与包含映射、变换/varying/CubeMap/键盘、输入状态、诊断、文档增量）
python3 tests/protocol_test.py           # 48 项协议级检查（FakeWinc 模拟 Winc 对端），debug/release 均可
python3 tests/protocol_test.py ../../target/release/winc-shadertoy
```

协议测试覆盖：页面节点只有画布且无高度、清单不含按钮贡献、首帧像素（非黑、色彩丰富）、
帧调度与持续重绘、动画变化、出错时不重发页面状态节点、保留上一份有效程序继续渲染；
诊断分工：根文档编译错误与缺失 `#include` 不重复发送（交给 LSP），主进程独有诊断（缺失纹理 /
缓冲区、非法指令、未打开顶点文件的编译错误及 `#version` 行号映射）正确上报，顶点文件打开后
主进程撤下报告并在已打开时直接不报告；Phase 2 渲染：ShaderToy 坐标原点与 `iFrame` 从 0 开始、
`#iUniform` std140 默认值、`#include` 渲染、图片纹理采样/翻转/`iChannelResolution`、多 pass
链式依赖、`self` 反馈逐帧累积、`#iVertex` varying 与顶点翻转；Phase 3：`iMouse` 拖动/松开符号与
`scale` 坐标换算、`iMouseButton` 右键、`#iKeyboard` 的按下/松开脉冲与切换、CubeMap 六面采样与
缺面诊断；纹理文件变更后重新加载、缺失纹理补齐后恢复并清除诊断、编辑无关文档不触发重编译；以及退出干净。

真实 Winc 端到端（macOS，`winc 0.4.0` 调试构建，隔离的 `HOME`）截图：

- `tests/results/winc-wave.png`：`wave.glsl` 编辑区（LSP 语义高亮 + inlay hints）与右侧铺满页面的
  实时预览（预览区只有渲染结果）。
- `tests/results/winc-broken.png`：关闭 `editor.inlineDiagnostics` 时的 `broken_render.glsl`：第 4 行
  红波浪线、行号栏圆点、状态栏问题数 1（与文件树徽标一致）；预览区只显示渲染结果（错误时保留上一份
  有效帧或深灰占位）。
- `tests/results/winc-multipass.png`：Phase 2 多 pass + 图片纹理 + 通道过滤设置（`#iChannel1`
  指向缓冲区 pass，`#iChannel0` 指向本地 JPG）；对应编译日志与 60.0 fps 统计见
  `tests/results/host-multipass.log`。
- `tests/results/winc-inline.png`：开启 `editor.inlineDiagnostics` 时的 `broken_short.glsl`：Winc 按
  自己的设置在行内铺浅色并在行尾写出 `'nope' : undeclared identifier`，没有重复计数（`+1`）。
- `tests/results/winc-cubemap.png`：Phase 3 CubeMap 着色器（`#iChannel0 "faces/sky_{}.png"` +
  `::Type "CubeMap"`）在真实 Winc 中渲染六面立方体贴图，LSP 无诊断；编译/帧率日志见
  `tests/results/host-cubemap.log`。
- `tests/results/winc-keyboard.png`：参考扩展的 `keyboard.glsl` 演示（`#iKeyboard` + `Key_*` +
  `isKeyDown`）在真实 Winc 中编译渲染、LSP 无诊断；日志见 `tests/results/host-keyboard.log`。

## 已知限制

- `#iFirstPersonControls` 不支持（报 warning 并剥离）；音频输入与 `http(s)://` 远程纹理不支持
  （报 warning 并使用占位/空通道）；`#iUniform` 仅使用默认值（预览页只保留渲染结果，没有交互滑条）。
- Winc 不转发按键松开：`#iKeyboard` 每次按键按一次点击处理（按住/松开是单帧脉冲，切换持久），
  系统自动重复会作为新按下；键盘事件只在画布获得焦点时送达，组合键（Ctrl/Alt/Cmd）不送达。
- CubeMap 只支持本地路径 + 单个 `{}` 占位符的六面文件（按面固有色与 2D 图片一样翻转行序上传）；
  六面尺寸必须一致；滚轮/捏合事件不参与 `iMouse`。
- 图片仅解码 PNG/JPEG。
- 缓冲区 pass 之间除 `self` 外不能形成环；循环会在指令行报错。包含文件里的错误统一映射到根
  文档的 `#include` 行；未打开的缓冲区/顶点文件诊断只带路径、不带 `revision`。
- glslang 以 Vulkan 目标编译：用户直接写的块外非不透明 uniform（如 `uniform float foo;`）仍会被拒绝，
  请改用 ShaderToy 的 `#iUniform`。
- 静态 GLSL 编译错误由语言服务器显示；若 LSP 被禁用或未启动，主进程只报告渲染侧问题，
  编辑器里不会出现语法波浪线（预览仍回退到上一份有效帧或深灰占位）。
- 预览页没有暂停/重置入口（按需求移除了 Pause/Reset 按钮与页面内诊断文字）。
- 诊断范围为整行；仅 macOS/Metal 上实测过。
