//! 把预处理后的 ShaderToy 风格 GLSL 改写成桌面 GLSL 450（片段 / 顶点），并保留每行来源。
//!
//! 统一 uniform 块布局（std140）：
//! - 0:   vec4 res  (xy = 分辨率, z = 1)
//! - 16:  vec4 time (x = iTime, y = iTimeDelta, z = iFrame, w = 0)
//! - 32:  vec4 mouse
//! - 48:  vec4 date (year, month, day, seconds)
//! - 64:  vec2 mouse_button (x 左键, y 右键, 按下为 1)
//! - 80:  vec3 ch_res[4]   （数组步长 16）
//! - 144: 自定义 `#iUniform` 字段（std140 对齐）
//! - 末尾: float ch_time[4] （数组步长 16；放在最后，避免 MSL 后端对步长 16 的标量数组
//!   按自然步长 4 排布后把后续字段后移）
//! 四个通道各有独立 texture + sampler 绑定（binding 1..4 与 5..8），
//! `#iKeyboard` 纹理与采样器在 binding 9、10。

use crate::directives::{CustomUniform, layout_uniforms, write_uniform_defaults};
use crate::preprocess::Preprocessed;
use crate::directives::TexType;
#[cfg(test)]
use crate::preprocess::FileResolver;
#[cfg(test)]
use std::path::Path;

pub const CHANNELS: usize = 4;
pub const RES_OFFSET: u32 = 0;
pub const TIME_OFFSET: u32 = 16;
pub const MOUSE_OFFSET: u32 = 32;
pub const DATE_OFFSET: u32 = 48;
pub const MOUSE_BUTTON_OFFSET: u32 = 64;
pub const CH_RES_OFFSET: u32 = 80;
pub const CUSTOM_OFFSET: u32 = 144;

/// 一个 pass 需要的额外渲染特性（由片段着色器的指令决定，顶点着色器共用）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Features {
    /// bit N 置位表示 `iChannelN` 是 CubeMap（声明为 `textureCube` / `samplerCube`）。
    pub cube_mask: u8,
    /// 是否注入 `#iKeyboard` 的常量与辅助函数。
    pub keyboard: bool,
}

impl Features {
    pub fn from_pre(pre: &Preprocessed) -> Self {
        let mut cube_mask = 0u8;
        for (channel, settings) in pre.channel_settings.iter().enumerate() {
            if settings.ty == Some(TexType::CubeMap) {
                cube_mask |= 1 << channel;
            }
        }
        Self {
            cube_mask,
            keyboard: pre.keyboard,
        }
    }
}

#[cfg(test)]
struct NoFiles;

#[cfg(test)]
impl FileResolver for NoFiles {
    fn read(&self, _path: &Path) -> Option<String> {
        None
    }
}

#[derive(Debug, Clone)]
pub struct Prepared {
    pub source: String,
    /// 每一行（0 起始）对应的原文件来源；注入的行为 `None`。
    pub line_map: Vec<Option<crate::diagnostics::LineOrigin>>,
    /// uniform 块模板（含自定义 uniform 默认值，基础字段为 0）。
    pub uniform_defaults: Vec<u8>,
    pub uniform_size: u32,
    /// 块内 `float ch_time[4]` 的偏移（随自定义 uniform 布局变化）。
    pub ch_time_offset: u32,
}

impl Prepared {
    /// 改写后源码的 1 起始行号 → 来源行。
    pub fn map_line(
        &self,
        prepared_line: u32,
    ) -> Option<&crate::diagnostics::LineOrigin> {
        self.line_map
            .get((prepared_line.saturating_sub(1)) as usize)
            .and_then(Option::as_ref)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransformError {
    pub message: String,
}

fn defines_main(body: &str) -> bool {
    let mut i = 0;
    while let Some(pos) = body[i..].find("main") {
        let at = i + pos;
        i = at + 4;
        let rest = &body[i..];
        if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
            continue;
        }
        if !body[..at].trim_end().ends_with("void") {
            continue;
        }
        if rest.trim_start().starts_with('(') {
            return true;
        }
    }
    false
}

fn is_ident(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 识别独立的 `out vec4 <ident>;` 输出声明，返回变量名。
fn out_declaration(trimmed: &str) -> Option<&str> {
    if !trimmed.starts_with("out ") || !trimmed.ends_with(';') {
        return None;
    }
    let mut parts = trimmed.split_whitespace();
    let (Some("out"), Some("vec4"), Some(name), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let name = name.strip_suffix(';')?;
    is_ident(name).then_some(name)
}

fn push_field(lines: &mut Vec<String>, uniform: &CustomUniform, name: &str) {
    lines.push(format!("    {} {name};", uniform.ty.glsl_type()));
}

fn uniform_block_fields(lines: &mut Vec<String>, uniforms: &[CustomUniform]) {
    lines.push("layout(set = 0, binding = 0, std140) uniform WstGlobals {".to_owned());
    lines.push("    vec4 res;".to_owned());
    lines.push("    vec4 time;".to_owned());
    lines.push("    vec4 mouse;".to_owned());
    lines.push("    vec4 date;".to_owned());
    lines.push("    vec2 mouse_button;".to_owned());
    lines.push("    vec3 ch_res[4];".to_owned());
    for uniform in uniforms {
        push_field(lines, uniform, &format!("wst_u_{}", uniform.name));
    }
    lines.push("    float ch_time[4];".to_owned());
    lines.push("} wst_g;".to_owned());
}

fn uniform_macros(lines: &mut Vec<String>, uniforms: &[CustomUniform]) {
    lines.push("#define iResolution (wst_g.res.xyz)".to_owned());
    lines.push("#define iTime (wst_g.time.x)".to_owned());
    lines.push("#define iTimeDelta (wst_g.time.y)".to_owned());
    lines.push("#define iFrame (int(wst_g.time.z))".to_owned());
    lines.push("#define iFrameRate 60.0".to_owned());
    lines.push("#define iMouse (wst_g.mouse)".to_owned());
    lines.push("#define iMouseButton (wst_g.mouse_button)".to_owned());
    lines.push("#define iDate (wst_g.date)".to_owned());
    lines.push("#define iSampleRate 44100.0".to_owned());
    lines.push("#define iChannelResolution wst_g.ch_res".to_owned());
    lines.push("#define iChannelTime wst_g.ch_time".to_owned());
    for uniform in uniforms {
        lines.push(format!(
            "#define {} (wst_g.wst_u_{})",
            uniform.name, uniform.name
        ));
    }
}

/// 与 VS Code shader-toy 扩展一致的 `#iKeyboard` 常量与辅助函数。
const KEYBOARD_PREAMBLE: &[&str] = &[
    "#define iKeyboard sampler2D(wst_keyboard_tex, wst_keyboard_smp)",
    "const int Key_Backspace = 8, Key_Tab = 9, Key_Enter = 13, Key_Shift = 16, Key_Ctrl = 17, Key_Alt = 18, Key_Pause = 19, Key_Caps = 20, Key_Escape = 27, Key_PageUp = 33, Key_PageDown = 34, Key_End = 35,",
    "    Key_Space = 32, Key_Home = 36, Key_LeftArrow = 37, Key_UpArrow = 38, Key_RightArrow = 39, Key_DownArrow = 40, Key_Insert = 45, Key_Delete = 46, Key_0 = 48, Key_1 = 49, Key_2 = 50, Key_3 = 51, Key_4 = 52,",
    "    Key_5 = 53, Key_6 = 54, Key_7 = 55, Key_8 = 56, Key_9 = 57, Key_A = 65, Key_B = 66, Key_C = 67, Key_D = 68, Key_E = 69, Key_F = 70, Key_G = 71, Key_H = 72,",
    "    Key_I = 73, Key_J = 74, Key_K = 75, Key_L = 76, Key_M = 77, Key_N = 78, Key_O = 79, Key_P = 80, Key_Q = 81, Key_R = 82, Key_S = 83, Key_T = 84, Key_U = 85,",
    "    Key_V = 86, Key_W = 87, Key_X = 88, Key_Y = 89, Key_Z = 90, Key_LeftWindow = 91, Key_RightWindows = 92, Key_Select = 93, Key_Numpad0 = 96, Key_Numpad1 = 97, Key_Numpad2 = 98, Key_Numpad3 = 99,",
    "    Key_Numpad4 = 100, Key_Numpad5 = 101, Key_Numpad6 = 102, Key_Numpad7 = 103, Key_Numpad8 = 104, Key_Numpad9 = 105, Key_NumpadMultiply = 106, Key_NumpadAdd = 107, Key_NumpadSubtract = 109, Key_NumpadPeriod = 110, Key_NumpadDivide = 111, Key_F1 = 112, Key_F2 = 113, Key_F3 = 114, Key_F4 = 115, Key_F5 = 116, Key_F6 = 117, Key_F7 = 118, Key_F8 = 119, Key_F9 = 120, Key_F10 = 121, Key_F11 = 122, Key_F12 = 123, Key_NumLock = 144, Key_ScrollLock = 145,",
    "    Key_SemiColon = 186, Key_Equal = 187, Key_Comma = 188, Key_Dash = 189, Key_Period = 190, Key_ForwardSlash = 191, Key_GraveAccent = 192, Key_OpenBracket = 219, Key_BackSlash = 220, Key_CloseBraket = 221, Key_SingleQuote = 222;",
    "bool isKeyDown(int key) {",
    "    vec2 uv = vec2(float(key) / 255.0, 0.125);",
    "    return texture(iKeyboard, uv).r > 0.0;",
    "}",
    "bool isKeyPressed(int key) {",
    "    vec2 uv = vec2(float(key) / 255.0, 0.375);",
    "    return texture(iKeyboard, uv).r > 0.0;",
    "}",
    "bool isKeyToggled(int key) {",
    "    vec2 uv = vec2(float(key) / 255.0, 0.625);",
    "    return texture(iKeyboard, uv).r > 0.0;",
    "}",
    "bool isKeyReleased(int key) {",
    "    vec2 uv = vec2(float(key) / 255.0, 0.875);",
    "    return texture(iKeyboard, uv).r > 0.0;",
    "}",
];

fn channel_bindings(lines: &mut Vec<String>, features: Features) {
    for channel in 0..CHANNELS {
        let ty = if features.cube_mask & (1 << channel) != 0 {
            "textureCube"
        } else {
            "texture2D"
        };
        lines.push(format!(
            "layout(set = 0, binding = {}) uniform {ty} wst_ch{channel}_tex;",
            channel + 1
        ));
    }
    for channel in 0..CHANNELS {
        lines.push(format!(
            "layout(set = 0, binding = {}) uniform sampler wst_ch{channel}_smp;",
            channel + 5
        ));
    }
    lines.push("layout(set = 0, binding = 9) uniform texture2D wst_keyboard_tex;".to_owned());
    lines.push("layout(set = 0, binding = 10) uniform sampler wst_keyboard_smp;".to_owned());
    lines.push("#define texture2D texture".to_owned());
    lines.push("#define textureCube texture".to_owned());
    for channel in 0..CHANNELS {
        let ctor = if features.cube_mask & (1 << channel) != 0 {
            "samplerCube"
        } else {
            "sampler2D"
        };
        lines.push(format!(
            "#define iChannel{channel} {ctor}(wst_ch{channel}_tex, wst_ch{channel}_smp)"
        ));
    }
    if features.keyboard {
        lines.extend(KEYBOARD_PREAMBLE.iter().map(|line| (*line).to_owned()));
    }
}

fn layout_and_defaults(uniforms: &[CustomUniform]) -> (Vec<u8>, u32, u32) {
    let (offsets, cursor) = layout_uniforms(uniforms, CUSTOM_OFFSET);
    let ch_time_offset = cursor.div_ceil(16) * 16;
    let size = ch_time_offset + 64;
    let mut bytes = vec![0u8; size as usize];
    write_uniform_defaults(&mut bytes, uniforms, &offsets);
    (bytes, size, ch_time_offset)
}

/// 收集顶点 `out` 与片段 `in` 的顶层 varying 声明名，按名字排序后分配 location。
/// Vulkan 目标要求用户 in/out 显式带 location。
pub fn varying_locations(
    vertex: Option<&Preprocessed>,
    fragment: &Preprocessed,
) -> std::collections::HashMap<String, u32> {
    let mut names: Vec<String> = Vec::new();
    if let Some(vertex) = vertex {
        for (line, _) in &vertex.lines {
            if let Some(name) = varying_name(line, "out") {
                names.push(name);
            }
        }
    }
    for (line, _) in &fragment.lines {
        if let Some(name) = varying_name(line, "in") {
            names.push(name);
        }
    }
    names.sort();
    names.dedup();
    names
        .into_iter()
        .enumerate()
        .map(|(index, name)| (name, index as u32))
        .collect()
}

fn varying_name(line: &str, direction: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.starts_with("layout") || trimmed.contains('(') || trimmed.contains('=') {
        return None;
    }
    let mut tokens = trimmed.split_whitespace();
    if tokens.next()? != direction {
        return None;
    }
    let last = trimmed.strip_suffix(';')?.split_whitespace().last()?;
    let is_ident = !last.is_empty()
        && last
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && last.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !is_ident || last == direction {
        return None;
    }
    Some(last.to_owned())
}

fn rewrite_varying(
    line: &str,
    direction: &str,
    locations: &std::collections::HashMap<String, u32>,
) -> Option<String> {
    let name = varying_name(line, direction)?;
    let location = locations.get(&name)?;
    let trimmed = line.trim();
    let indent = &line[..line.len() - line.trim_start().len()];
    Some(format!("{indent}layout(location = {location}) {trimmed}"))
}

const WRAPPER: &[&str] = &[
    "void main() {",
    "    vec4 wst_color = vec4(0.0, 0.0, 0.0, 1.0);",
    "    mainImage(wst_color, gl_FragCoord.xy);",
    "    wst_out = wst_color;",
    "}",
];

const VERTEX_FLIP: &[&str] = &[
    "#undef main",
    "void main() {",
    "    wst_user_main();",
    "    gl_Position.y = -gl_Position.y;",
    "}",
];

/// 由预处理结果生成片段着色器。
pub fn prepare_fragment(
    pre: &Preprocessed,
    locations: &std::collections::HashMap<String, u32>,
) -> Result<Prepared, TransformError> {
    let mut body_lines: Vec<(String, Option<crate::diagnostics::LineOrigin>)> = Vec::new();
    let mut extra_macros: Vec<String> = Vec::new();
    for (line, origin) in &pre.lines {
        if let Some(name) = out_declaration(line.trim()) {
            extra_macros.push(format!("#define {name} wst_out"));
            continue;
        }
        let text = rewrite_varying(line, "in", locations).unwrap_or_else(|| line.clone());
        body_lines.push((text, origin.clone()));
    }
    let body = pre.body();
    let has_main = defines_main(&body);
    let has_main_image = body.contains("mainImage");
    if !has_main && !has_main_image {
        return Err(TransformError {
            message: "no entry point: define `void main()` or `void mainImage(out vec4, in vec2)`"
                .to_owned(),
        });
    }

    let (uniform_defaults, uniform_size, ch_time_offset) = layout_and_defaults(&pre.uniforms);
    let features = Features::from_pre(pre);

    let mut preamble: Vec<String> = vec!["#version 450".to_owned()];
    uniform_block_fields(&mut preamble, &pre.uniforms);
    uniform_macros(&mut preamble, &pre.uniforms);
    preamble.push("layout(location = 0) out vec4 wst_out;".to_owned());
    preamble.push("#define gl_FragColor wst_out".to_owned());
    channel_bindings(&mut preamble, features);
    preamble.extend(extra_macros);

    let mut lines: Vec<String> = preamble;
    let mut line_map: Vec<Option<crate::diagnostics::LineOrigin>> = vec![None; lines.len()];
    for (text, origin) in body_lines {
        lines.push(text);
        line_map.push(origin);
    }
    if !has_main {
        for line in WRAPPER {
            lines.push((*line).to_owned());
            line_map.push(None);
        }
    }
    Ok(Prepared {
        source: lines.join("\n") + "\n",
        line_map,
        uniform_defaults,
        uniform_size,
        ch_time_offset,
    })
}

/// 由预处理后的顶点着色器生成 GLSL 450 顶点源码。
/// uniform 块与片段共用（`uniforms`、`uniform_defaults`、`uniform_size` 来自同一个 pass）。
pub fn prepare_vertex(
    pre: &Preprocessed,
    uniforms: &[CustomUniform],
    uniform_defaults: &[u8],
    uniform_size: u32,
    ch_time_offset: u32,
    locations: &std::collections::HashMap<String, u32>,
    features: Features,
) -> Prepared {
    let mut preamble: Vec<String> = vec!["#version 450".to_owned()];
    uniform_block_fields(&mut preamble, uniforms);
    uniform_macros(&mut preamble, uniforms);
    channel_bindings(&mut preamble, features);
    // Vulkan GLSL 的顶点索引内建名为 gl_VertexIndex / gl_InstanceIndex。
    preamble.push("#define gl_VertexID gl_VertexIndex".to_owned());
    preamble.push("#define gl_InstanceID gl_InstanceIndex".to_owned());
    preamble.push("#define main wst_user_main".to_owned());

    let mut lines: Vec<String> = preamble;
    let mut line_map: Vec<Option<crate::diagnostics::LineOrigin>> = vec![None; lines.len()];
    for (text, origin) in &pre.lines {
        let rewritten = rewrite_varying(text, "out", locations).unwrap_or_else(|| text.clone());
        lines.push(rewritten);
        line_map.push(origin.clone());
    }
    for line in VERTEX_FLIP {
        lines.push((*line).to_owned());
        line_map.push(None);
    }
    Prepared {
        source: lines.join("\n") + "\n",
        line_map,
        uniform_defaults: uniform_defaults.to_vec(),
        uniform_size,
        ch_time_offset,
    }
}

/// 仅做片段改写（单元测试的便捷入口）。
#[cfg(test)]
pub fn prepare(source: &str) -> Result<Prepared, TransformError> {
    let pre = crate::preprocess::expand(source, None, &NoFiles, true);
    prepare_fragment(&pre, &Default::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preprocess::expand;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    struct MapResolver(HashMap<PathBuf, String>);

    impl FileResolver for MapResolver {
        fn read(&self, path: &Path) -> Option<String> {
            self.0.get(path).cloned()
        }
    }

    #[test]
    fn strips_version_and_precision_and_maps_lines() {
        let source = "#version 300 es\nprecision highp float;\nvoid mainImage(out vec4 c, in vec2 p) {\n    c = vec4(p, 0.0, 1.0);\n}";
        let prepared = prepare(source).expect("prepared");
        assert!(prepared.source.starts_with("#version 450\n"));
        assert!(!prepared.source.contains("precision highp float;"));
        assert!(prepared.source.contains("void main() {"));
        let main_image_line = prepared
            .source
            .lines()
            .position(|line| line.contains("void mainImage"))
            .expect("mainImage line") as u32
            + 1;
        assert_eq!(
            prepared.map_line(main_image_line).map(|o| &o.origin),
            Some(&crate::diagnostics::Origin::Root(2))
        );
        assert_eq!(prepared.map_line(1), None);
        assert_eq!(
            prepared.map_line(main_image_line + 1).map(|o| &o.origin),
            Some(&crate::diagnostics::Origin::Root(3))
        );
    }

    #[test]
    fn wraps_only_main_image_shaders() {
        let with_main = prepare("void main() { gl_FragColor = vec4(1.0); }").expect("prepared");
        assert_eq!(
            with_main.source.matches("void main()").count(),
            1,
            "no wrapper expected"
        );
        let only_image = prepare("void mainImage(out vec4 c, in vec2 p) { c = vec4(0.0); }")
            .expect("prepared");
        assert!(only_image.source.contains("mainImage(wst_color, gl_FragCoord.xy);"));
    }

    #[test]
    fn maps_out_declaration_to_wst_out() {
        let prepared =
            prepare("#version 300 es\nout vec4 fragColor;\nvoid main() { fragColor = vec4(1.0); }")
                .expect("prepared");
        assert!(!prepared.source.contains("out vec4 fragColor;"));
        assert!(prepared.source.contains("#define fragColor wst_out"));
        let main_line = prepared
            .source
            .lines()
            .position(|line| line.contains("void main()"))
            .expect("main line") as u32
            + 1;
        assert_eq!(
            prepared.map_line(main_line).map(|o| &o.origin),
            Some(&crate::diagnostics::Origin::Root(2))
        );
    }

    #[test]
    fn rejects_missing_entry_point() {
        let error = prepare("float x = 1.0;").unwrap_err();
        assert!(error.message.contains("no entry point"));
    }

    #[test]
    fn declares_four_channels_and_custom_uniforms() {
        let resolver = MapResolver(HashMap::new());
        let text = "#iUniform float gain = 0.25\n#iUniform vec3 tint = vec3(1.0, 0.5, 0.25)\nvoid mainImage(out vec4 c, in vec2 p) { c = vec4(tint * gain, 1.0); }\n";
        let pre = expand(text, None, &resolver, true);
        let prepared = prepare_fragment(&pre, &Default::default()).expect("prepared");
        assert!(prepared.source.contains("uniform texture2D wst_ch3_tex;"));
        assert!(prepared.source.contains("uniform sampler wst_ch3_smp;"));
        assert!(prepared.source.contains("#define iChannel3 sampler2D(wst_ch3_tex, wst_ch3_smp)"));
        assert!(prepared.source.contains("#define gain (wst_g.wst_u_gain)"));
        assert!(prepared.source.contains("float wst_u_gain;"));
        assert!(prepared.source.contains("vec3 wst_u_tint;"));
        assert!(prepared.source.contains("#define iChannelResolution wst_g.ch_res"));
        // ch_res 结束于 144：gain float@144，tint vec3 对齐 16 → 160，ch_time 对齐 16 → 176，总长 240。
        assert_eq!(prepared.uniform_size, 240);
        assert_eq!(prepared.ch_time_offset, 176);
        assert_eq!(
            f32::from_le_bytes(prepared.uniform_defaults[144..148].try_into().unwrap()),
            0.25
        );
        assert_eq!(
            f32::from_le_bytes(prepared.uniform_defaults[160..164].try_into().unwrap()),
            1.0
        );
        assert_eq!(
            f32::from_le_bytes(prepared.uniform_defaults[168..172].try_into().unwrap()),
            0.25
        );
    }

    #[test]
    fn declares_cubemap_channels_and_keyboard_symbols() {
        let resolver = MapResolver(HashMap::new());
        let text = "#iChannel0 \"sky_{}.jpg\"\n#iChannel0::Type \"CubeMap\"\n#iKeyboard\nvoid mainImage(out vec4 c, in vec2 p) { c = texture(iChannel0, vec3(0.0, 0.0, 1.0)); c.r = isKeyDown(Key_Space) ? 1.0 : 0.0; }\n";
        let pre = expand(text, Some(Path::new("/work/main.glsl")), &resolver, true);
        assert!(pre.problems.is_empty(), "{:?}", pre.problems);
        assert!(pre.keyboard);
        let prepared = prepare_fragment(&pre, &Default::default()).expect("prepared");
        assert!(prepared.source.contains("uniform textureCube wst_ch0_tex;"));
        assert!(prepared.source.contains("uniform texture2D wst_ch1_tex;"));
        assert!(prepared.source.contains("#define iChannel0 samplerCube(wst_ch0_tex, wst_ch0_smp)"));
        assert!(prepared.source.contains("#define iChannel1 sampler2D(wst_ch1_tex, wst_ch1_smp)"));
        assert!(prepared.source.contains("#define iMouseButton (wst_g.mouse_button)"));
        assert!(prepared.source.contains("Key_Space = 32"));
        assert!(prepared.source.contains("bool isKeyDown(int key)"));
        assert!(prepared.source.contains("uniform texture2D wst_keyboard_tex;"));
        assert!(prepared.source.contains("#define iKeyboard sampler2D(wst_keyboard_tex, wst_keyboard_smp)"));
        // 未使用 #iKeyboard 时不注入键盘常量/函数。
        let plain = prepare("void main() { gl_FragColor = vec4(1.0); }").expect("plain");
        assert!(!plain.source.contains("isKeyDown"));
        assert!(!plain.source.contains("iKeyboard"));
    }

    #[test]
    fn vertex_preamble_flips_position_and_shares_uniforms() {
        let resolver = MapResolver(HashMap::new());
        let vertex = expand(
            "#version 300 es\nout vec2 vUV;\nvoid main() { vUV = vec2(0.0); gl_Position = vec4(0.0, 1.0, 0.0, 1.0); }\n",
            Some(Path::new("/work/v.glsl")),
            &resolver,
            true,
        );
        let fragment = expand(
            "#iUniform float gain = 2.0\nvoid mainImage(out vec4 c, in vec2 p) { c = vec4(gain); }\n",
            None,
            &resolver,
            true,
        );
        let locations = varying_locations(Some(&vertex), &fragment);
        let frag = prepare_fragment(&fragment, &locations).expect("fragment");
        let vert = prepare_vertex(
            &vertex,
            &fragment.uniforms,
            &frag.uniform_defaults,
            frag.uniform_size,
            frag.ch_time_offset,
            &locations,
            Features::from_pre(&fragment),
        );
        assert!(vert.source.starts_with("#version 450\n"));
        assert!(vert.source.contains("#define main wst_user_main"));
        assert!(vert.source.contains("gl_Position.y = -gl_Position.y;"));
        assert!(vert.source.contains("#define gain (wst_g.wst_u_gain)"));
        assert!(!vert.source.contains("wst_out"));
        assert!(vert.source.contains("#define iChannel0 sampler2D(wst_ch0_tex, wst_ch0_smp)"));
        // 顶点 out 与片段 in 得到相同的 location。
        assert!(vert.source.contains("layout(location = 0) out vec2 vUV;"));
        assert!(vert.source.contains("out vec2 vUV;"));
    }

    #[test]
    fn assigns_matching_locations_to_varyings() {
        let resolver = MapResolver(HashMap::new());
        let vertex = expand(
            "out vec3 vColor;\nout vec2 vUV;\nvoid main() {}\n",
            None,
            &resolver,
            true,
        );
        let fragment = expand(
            "in vec2 vUV;\nin vec3 vColor;\nvoid mainImage(out vec4 c, in vec2 p) { c = vec4(vUV, 0.0, 1.0); }\n",
            None,
            &resolver,
            true,
        );
        let locations = varying_locations(Some(&vertex), &fragment);
        // 按名字排序：vColor=0, vUV=1。
        assert_eq!(locations.get("vColor"), Some(&0));
        assert_eq!(locations.get("vUV"), Some(&1));
        let frag = prepare_fragment(&fragment, &locations).expect("fragment");
        let vert = prepare_vertex(
            &vertex,
            &[],
            &vec![0u8; frag.uniform_size as usize],
            frag.uniform_size,
            frag.ch_time_offset,
            &locations,
            Features::default(),
        );
        assert!(vert.source.contains("layout(location = 0) out vec3 vColor;"));
        assert!(vert.source.contains("layout(location = 1) out vec2 vUV;"));
        assert!(frag.source.contains("layout(location = 1) in vec2 vUV;"));
        assert!(frag.source.contains("layout(location = 0) in vec3 vColor;"));
    }
}
