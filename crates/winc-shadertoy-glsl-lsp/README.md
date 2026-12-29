# winc-shadertoy-glsl-lsp

WincShaderToy 的 GLSL 语言服务器（LSP over stdio），二进制名 `winc-shadertoy-glsl-lsp`。
基于 [`shader-sense`](https://github.com/antaalt/shader-sense)（tree-sitter-glsl 符号表 + 进程内 glslang 校验 +
1 MB GLSL 内置符号库），MIT 许可。

## 已实现能力

| 能力 | LSP 方法 | 说明 |
| --- | --- | --- |
| 位置编码 | `initialize` | 声明 `utf-32`（Winc 客户端支持；shader-sense 列号即 Unicode 标量数，零转换） |
| 文档同步 | `textDocument/didOpen/didChange/didClose` | 全量同步 |
| 诊断 | `textDocument/diagnostic`（pull） | 进程内 glslang，WebGL 语义（`GlslTargetClient::None`），只走 pull 一条通道；消息已去首尾空白 |
| 语义高亮 | `textDocument/semanticTokens/full` | legend `[type, struct, function, variable]` + `[declaration, definition, readonly]`；tree-sitter 遍历全部标识符 + 声明索引 + 作用域解析，覆盖用户符号、参数、内置类型/函数、结构体成员 |
| 补全 | `textDocument/completion` | 作用域内用户符号与内置库（含签名/描述/在线文档链接）、控制流关键字补全、`.` 触发结构体成员与向量 swizzle（带结果类型） |
| 悬停 | `textDocument/hover` | 用户/内置函数签名、参数与类型、内置描述与链接 |
| 签名帮助 | `textDocument/signatureHelp` | 用户函数与内置重载，`activeParameter` 定位 |
| 跳转 | `definition` / `declaration` / `typeDefinition` / `implementation` | 定义与声明、变量到类型声明、函数到自身定义 |
| 引用与高亮 | `references` / `documentHighlight` | 单文件内按声明身份匹配（含函数参数）；区分读/写 |
| 重命名 | `prepareRename` / `rename` | 校验标识符、保留字、`gl_` 前缀、`__` 与同文件重名冲突；内置符号不可重命名 |
| 文档符号 | `textDocument/documentSymbol` | 层级：结构体 → 成员，函数 → 参数与局部变量，全局变量/常量 |
| 折叠 | `textDocument/foldingRange` | 花括号块、跨行块注释、连续单行注释 |
| 内联提示 | `textDocument/inlayHint` | 函数调用实参参数名（`light:`、`normal:`…），按请求范围过滤 |
| 格式化 | `textDocument/formatting` / `rangeFormatting` | 保留换行的空白规范化：缩进、运算符/逗号/括号间距；尊重 `tabSize`/`insertSpaces` |
| ShaderToy 支持 | — | 检测 `mainImage` 风格文件：校验时注入隐式 uniform + `main` 包装（行号正确映射回原文件，不会报缺少 `main`/未声明 `iResolution` 等）；识别并改写 ShaderToy 指令：`#iChannelN`（含 `::` 设置）、`#iVertex`、`#iKeyboard`、`#StrictCompatibility` 等行被剥离，`#iUniform` 改写为 `uniform` 声明并登记为符号（补全/悬停/语义高亮可用），未知 `#iXxx` 指令行被剥离（由主进程给出针对性诊断），`#include` 递归展开并把包含文件的错误映射到 `#include` 行；`#iChannelN::Type "CubeMap"` 把该通道声明为 `samplerCube`（含包含文件中的指令），`#iKeyboard` 注入 `iKeyboard` 纹理与 `Key_*` 常量、`isKeyDown`/`isKeyPressed`/`isKeyToggled`/`isKeyReleased` 辅助函数，使这些写法校验无假错误；独立顶点着色器文件（含 `gl_Position`/`gl_VertexID` 等且无片段特征）按顶点阶段校验、不注入片段 preamble；补全/悬停提供 `iResolution`、`iTime`、`iMouse`、`iKeyboard`、`iChannel0..3` 等符号 |

## 目录

```
crates/winc-shadertoy-glsl-lsp/
├── src/
│   ├── main.rs            # 连接、能力声明、请求分发、通知处理
│   ├── analysis.rs        # 文档分析：符号表（内置库+参数+ShaderToy uniform）、声明索引、符号解析、标识符遍历
│   ├── diagnostics.rs     # glslang 校验与诊断映射
│   ├── shadertoy.rs       # ShaderToy 指令预处理与 #include 展开、风格检测注入与行号映射、隐式 uniform 与 #iUniform 符号
│   ├── log.rs             # GLSL_LSP_LOG 环境变量开启的文件日志
│   └── features/          # completion / hover / signature / symbols / tokens / edits / inlay / format
├── tests/
│   ├── protocol_test.py   # 76 项协议级检查（需先 cargo build）
│   ├── fixtures/          # probe.glsl、broken.glsl、shadertoy.glsl
│   ├── winc-plugin/       # 声明式插件夹具（languageServers → 本服务器）
│   └── results/           # Winc 端到端截图与会话日志
└── Cargo.toml
```

## 运行与测试

```bash
# 在 Winc 插件清单里声明（languageServers 命令须在 PATH 上，不能用 ${plugin:dir}）
# { "language": "glsl", "command": "winc-shadertoy-glsl-lsp" }

cargo test                     # 16 项单元测试（格式化、ShaderToy 指令预处理/包含展开/行号映射、行索引、main() 兼容注入、#iKeyboard/CubeMap 声明注入、顶点着色器识别）
cargo build && python3 tests/protocol_test.py                 # 76 项协议检查（debug）
cargo build --release && python3 tests/protocol_test.py target/release/winc-shadertoy-glsl-lsp
```

设置 `GLSL_LSP_LOG=/path/to/log` 可记录请求与耗时（`tests/winc-plugin/plugin.json` 用它把日志写到 `/tmp`）。

性能要点：`Analysis` 缓存预计算的行起始偏移（`LineIndex`）、按标签分组的符号索引与声明位置索引，`find_symbols_at` 只检查同名候选并按 shader-sense 的规则做作用域过滤，不再对每个标识符扫描整张符号表或从文件头计算行列；`occurrences`/重命名直接使用索引与字节偏移，无分配拼接源码切片；诊断复用 thread-local 的 glslang `Validator`，请求参数直接移动而非克隆整份 JSON 喵。

实测（Apple M5，release，优化后）：二进制 15.98 MB；RayTracing.glsl（8.5 KB）首次诊断约 44–53 ms（含 glslang 初始化），热诊断 1.3 ms；`semanticTokens` 首次 27–29 ms、热 0.34 ms；rename/references/highlight 0.2 ms；completion（391 项）1.0 ms；编辑后诊断 1.37 ms、首次 semanticTokens 3.0 ms。80 KB 合成文件（900 个函数）`semanticTokens` 热 7.3 ms（优化前 242 ms）、rename 5.8 ms（优化前 243 ms）；每文档分析约占 1 MB RSS，LSP 常驻基线约 72 MB physical footprint。Winc 端到端截图见 `tests/results/`。

## 已知限制（对照 raczzalan.webgl-glsl-editor）

- **版本/扩展门控**：shader-sense 的 `RequirementParameter::is_met` 对 GLSL 的 `min_version`/`extension` 是 TODO（直接放行），
  内置库也偏桌面 GLSL（`min_version` 多为 110–460，扩展数据几乎只有 mesh shader）。`#version 300 es` 与 `#extension`
  精确过滤尚未实现；stage 过滤已接入（按扩展名传入 `shader_stage`），但内置库的 `stages` 字段大多为空。
- **格式化**：空白规范化器，不重新换行/重排（不折长行）；块注释内部原样保留；不读取外部配置。
- **跨文件**：符号解析支持 `#include` 关联（shader-sense），但 references/rename 只作用于当前文件（与 webgl-glsl-editor 一致）。
- **ShaderToy 指令**：校验时 `#include` 从磁盘相对路径展开（未保存的其它缓冲区内容不可见），包含文件中的错误统一标在 `#include` 行；`#iUniform` 声明行本身位于预处理指令行上，tree-sitter 不产生普通标识符，悬停/跳转在声明行处无效，在正文使用处正常。
- **documentSymbol**：函数内局部变量平铺在函数下（不按嵌套块再分组）。
- **inlayHint**：只为函数调用的实参生成参数名提示（不为构造函数生成）。
- 未实现：codeAction、callHierarchy/typeHierarchy（Winc 客户端不支持 callHierarchy；webgl-glsl-editor 有 callHierarchy）。
- 不适用：colorProvider（Winc 客户端不请求）；webgl-glsl-editor 的离线 docs.gl webview / 预处理器虚拟文档 / codeLens
  在 Winc 无对应机制。
