//! ShaderToy 风格文件（只有 `mainImage`、没有 `main`）的支持：
//! 注入隐式 uniform 与入口包装用于校验，并提供隐式 uniform 的符号供补全/悬停。

use std::path::{Path, PathBuf};

use shader_sense::symbols::symbols::{
    ShaderSymbol, ShaderSymbolArray, ShaderSymbolData, ShaderSymbolIntrinsic, ShaderSymbolMode,
};

const BASE_UNIFORMS: &str = "\
uniform vec3 iResolution;
uniform float iTime;
uniform float iTimeDelta;
uniform float iFrameRate;
uniform int iFrame;
uniform vec4 iMouse;
uniform vec4 iDate;
uniform float iSampleRate;
uniform vec3 iChannelResolution[4];
uniform float iChannelTime[4];
";

/// `#iKeyboard` 的常量与辅助函数，与 VS Code shader-toy 扩展和主进程一致。
const KEYBOARD_PREAMBLE: &str = "\
const int Key_Backspace = 8, Key_Tab = 9, Key_Enter = 13, Key_Shift = 16, Key_Ctrl = 17, Key_Alt = 18, Key_Pause = 19, Key_Caps = 20, Key_Escape = 27, Key_PageUp = 33, Key_PageDown = 34, Key_End = 35,
    Key_Space = 32, Key_Home = 36, Key_LeftArrow = 37, Key_UpArrow = 38, Key_RightArrow = 39, Key_DownArrow = 40, Key_Insert = 45, Key_Delete = 46, Key_0 = 48, Key_1 = 49, Key_2 = 50, Key_3 = 51, Key_4 = 52,
    Key_5 = 53, Key_6 = 54, Key_7 = 55, Key_8 = 56, Key_9 = 57, Key_A = 65, Key_B = 66, Key_C = 67, Key_D = 68, Key_E = 69, Key_F = 70, Key_G = 71, Key_H = 72,
    Key_I = 73, Key_J = 74, Key_K = 75, Key_L = 76, Key_M = 77, Key_N = 78, Key_O = 79, Key_P = 80, Key_Q = 81, Key_R = 82, Key_S = 83, Key_T = 84, Key_U = 85,
    Key_V = 86, Key_W = 87, Key_X = 88, Key_Y = 89, Key_Z = 90, Key_LeftWindow = 91, Key_RightWindows = 92, Key_Select = 93, Key_Numpad0 = 96, Key_Numpad1 = 97, Key_Numpad2 = 98, Key_Numpad3 = 99,
    Key_Numpad4 = 100, Key_Numpad5 = 101, Key_Numpad6 = 102, Key_Numpad7 = 103, Key_Numpad8 = 104, Key_Numpad9 = 105, Key_NumpadMultiply = 106, Key_NumpadAdd = 107, Key_NumpadSubtract = 109, Key_NumpadPeriod = 110, Key_NumpadDivide = 111, Key_F1 = 112, Key_F2 = 113, Key_F3 = 114, Key_F4 = 115, Key_F5 = 116, Key_F6 = 117, Key_F7 = 118, Key_F8 = 119, Key_F9 = 120, Key_F10 = 121, Key_F11 = 122, Key_F12 = 123, Key_NumLock = 144, Key_ScrollLock = 145,
    Key_SemiColon = 186, Key_Equal = 187, Key_Comma = 188, Key_Dash = 189, Key_Period = 190, Key_ForwardSlash = 191, Key_GraveAccent = 192, Key_OpenBracket = 219, Key_BackSlash = 220, Key_CloseBraket = 221, Key_SingleQuote = 222;
bool isKeyDown(int key) {
    vec2 uv = vec2(float(key) / 255.0, 0.125);
    return texture(iKeyboard, uv).r > 0.0;
}
bool isKeyPressed(int key) {
    vec2 uv = vec2(float(key) / 255.0, 0.375);
    return texture(iKeyboard, uv).r > 0.0;
}
bool isKeyToggled(int key) {
    vec2 uv = vec2(float(key) / 255.0, 0.625);
    return texture(iKeyboard, uv).r > 0.0;
}
bool isKeyReleased(int key) {
    vec2 uv = vec2(float(key) / 255.0, 0.875);
    return texture(iKeyboard, uv).r > 0.0;
}
";

/// 从 ShaderToy 指令中收集校验所需的额外声明。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Features {
    pub cube_channels: [bool; 4],
    pub keyboard: bool,
}

fn uniforms(features: &Features) -> Vec<String> {
    let mut lines: Vec<String> = BASE_UNIFORMS.lines().map(str::to_owned).collect();
    for channel in 0..4 {
        let ty = if features.cube_channels[channel] {
            "samplerCube"
        } else {
            "sampler2D"
        };
        lines.push(format!("uniform {ty} iChannel{channel};"));
    }
    if features.keyboard {
        lines.push("uniform sampler2D iKeyboard;".to_owned());
        lines.extend(KEYBOARD_PREAMBLE.lines().map(str::to_owned));
    }
    lines
}

const EPILOGUE: &str = "\
void main() {
    vec4 wst_toy_color = vec4(0.0, 0.0, 0.0, 1.0);
    mainImage(wst_toy_color, gl_FragCoord.xy);
}
";

/// `#iUniform` 指令声明的自定义 uniform（供符号表补全/悬停）。
#[derive(Debug, Clone)]
pub struct UniformDirective {
    /// 0 起始行号。
    pub line: u32,
    /// 名字在该行的起始字符列。
    pub column: u32,
    pub name: String,
    pub ty: String,
}

fn directive_keyword(trimmed: &str) -> Option<(&str, &str)> {
    let after_hash = trimmed.strip_prefix('#')?.trim_start();
    let len = after_hash
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(after_hash.len());
    let keyword = &after_hash[..len];
    if keyword.is_empty() {
        return None;
    }
    Some((keyword, after_hash[len..].trim()))
}

fn map_uniform_type(name: &str) -> Option<&'static str> {
    Some(match name {
        "float" => "float",
        "int" => "int",
        "vec2" => "vec2",
        "vec3" => "vec3",
        "vec4" => "vec4",
        "ivec2" => "ivec2",
        "ivec3" => "ivec3",
        "ivec4" => "ivec4",
        "color3" => "vec3",
        _ => return None,
    })
}

/// 解析一行 `#iUniform <type> <name> ...`，返回 (glsl 类型, 名字, 名字起始字节)。
fn parse_uniform_directive(rest: &str) -> Option<(&'static str, String, usize)> {
    let type_start = rest.find(|c: char| !c.is_whitespace())?;
    let after_type = &rest[type_start..];
    let type_len = after_type
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(after_type.len());
    let ty = map_uniform_type(&after_type[..type_len])?;
    let after_type_rest = &after_type[type_len..];
    let name_rel = after_type_rest.find(|c: char| !c.is_whitespace())?;
    let after_name = &after_type_rest[name_rel..];
    let name_len = after_name
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(after_name.len());
    let name = &after_name[..name_len];
    if name.is_empty() || !name.chars().next()?.is_ascii_alphabetic() && !name.starts_with('_') {
        return None;
    }
    let name_byte = type_start + type_len + name_rel;
    Some((ty, name.to_owned(), name_byte))
}

/// 扫描 ShaderToy 指令行并改写为可校验的 GLSL（行数不变）：
/// - `#iUniform <type> <name> ...` → `uniform <glsltype> <name>;`
/// - `#iChannelN` / `#iChannelN::*` / `#iVertex` / `#iKeyboard` / `#iFirstPersonControls` /
///   `#StrictCompatibility` → 空行
/// - `#include` 等其它行保持不变（交给校验器的 include 回调）。
pub fn preprocess_directives(text: &str) -> (String, Vec<UniformDirective>) {
    let mut uniforms = Vec::new();
    let mut in_block_comment = false;
    let mut out_lines: Vec<String> = Vec::new();
    for (index, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let mut trimmed = line.trim_start();
        if in_block_comment {
            if let Some(end) = trimmed.find("*/") {
                in_block_comment = false;
                trimmed = &trimmed[end + 2..];
            } else {
                out_lines.push(line.to_owned());
                continue;
            }
        }
        loop {
            let t = trimmed.trim_start();
            if let Some(rest) = t.strip_prefix("/*") {
                if let Some(end) = rest.find("*/") {
                    trimmed = &rest[end + 2..];
                    continue;
                }
                in_block_comment = true;
                break;
            }
            trimmed = t;
            break;
        }
        if in_block_comment || !trimmed.starts_with('#') {
            out_lines.push(line.to_owned());
            continue;
        }
        let Some((keyword, rest)) = directive_keyword(trimmed) else {
            out_lines.push(line.to_owned());
            continue;
        };
        if keyword == "iUniform" {
            match parse_uniform_directive(rest) {
                Some((ty, name, name_byte)) => {
                    let indent = &line[..line.len() - line.trim_start().len()];
                    let rest_offset = rest.as_ptr() as usize - line.as_ptr() as usize;
                    let name_offset = rest_offset + name_byte;
                    let column = line[..name_offset].chars().count() as u32;
                    uniforms.push(UniformDirective {
                        line: index as u32,
                        column,
                        name: name.clone(),
                        ty: ty.to_owned(),
                    });
                    out_lines.push(format!("{indent}uniform {ty} {name};"));
                }
                None => out_lines.push(String::new()),
            }
        } else if keyword.starts_with("iChannel")
            || matches!(keyword, "iVertex" | "iKeyboard" | "iFirstPersonControls" | "StrictCompatibility")
        {
            out_lines.push(String::new());
        } else {
            out_lines.push(line.to_owned());
        }
    }
    (out_lines.join("\n"), uniforms)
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

/// 是否按 ShaderToy 风格处理：定义了 `mainImage` 且没有定义 `main`。
pub fn is_shadertoy(text: &str) -> bool {
    text.contains("mainImage") && !defines_main(text)
}

/// 隐式 uniform 的符号（内在符号，没有源码位置），供补全与悬停使用。
pub fn builtin_symbols() -> Vec<ShaderSymbol> {
    let entries: [(&str, &str, Option<u32>, &str); 13] = [
        ("iResolution", "vec3", None, "Viewport resolution in pixels (x, y, pixel aspect)."),
        ("iTime", "float", None, "Shader playback time in seconds."),
        ("iTimeDelta", "float", None, "Time since the previous frame in seconds."),
        ("iFrameRate", "float", None, "Frames per second of the playback."),
        ("iFrame", "int", None, "Current frame number."),
        ("iMouse", "vec4", None, "Mouse state: xy current, zw click position."),
        ("iDate", "vec4", None, "Date: x year, y month, z day, w seconds in day."),
        ("iSampleRate", "float", None, "Audio sample rate in Hz."),
        ("iChannelResolution", "vec3", Some(4), "Resolution of the iChannel textures."),
        ("iChannelTime", "float", Some(4), "Playback time of the iChannel videos."),
        ("iChannel0", "sampler2D", None, "Input texture channel 0."),
        ("iChannel1", "sampler2D", None, "Input texture channel 1."),
        ("iKeyboard", "sampler2D", None, "Keyboard state texture (with #iKeyboard)."),
    ];
    let mut symbols: Vec<ShaderSymbol> = entries
        .iter()
        .map(|(label, ty, count, description)| ShaderSymbol {
            label: (*label).to_owned(),
            requirement: None,
            data: ShaderSymbolData::Variables {
                ty: (*ty).to_owned(),
                count: count.map(ShaderSymbolArray::Fixed),
            },
            mode: ShaderSymbolMode::Intrinsic(ShaderSymbolIntrinsic::new(
                (*description).to_owned(),
                Some("https://www.shadertoy.com/howto".to_owned()),
            )),
        })
        .collect();
    for (label, description) in [
        ("iChannel2", "Input texture channel 2."),
        ("iChannel3", "Input texture channel 3."),
    ] {
        symbols.push(ShaderSymbol {
            label: label.to_owned(),
            requirement: None,
            data: ShaderSymbolData::Variables {
                ty: "sampler2D".to_owned(),
                count: None,
            },
            mode: ShaderSymbolMode::Intrinsic(ShaderSymbolIntrinsic::new(
                description.to_owned(),
                Some("https://www.shadertoy.com/howto".to_owned()),
            )),
        });
    }
    symbols
}

/// 校验源码及其行映射（0 起始行号 → 原文件 0 起始行号）。
#[derive(Debug, Clone)]
pub struct ValidationSource {
    pub source: String,
    pub line_map: Vec<Option<u32>>,
}

impl ValidationSource {
    /// 校验源码的 0 起始行号 → 原文件 0 起始行号。
    pub fn map_line(&self, line: u32) -> Option<u32> {
        self.line_map.get(line as usize).copied().flatten()
    }
}

struct RawLine {
    text: String,
    origin: Option<u32>,
}

fn parse_include_path(rest: &str) -> Option<String> {
    let rest = rest.trim();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let after = &rest[1..];
    let end = after.find(quote)?;
    Some(after[..end].to_owned())
}

fn resolve_include(base: &Path, raw: &str) -> std::path::PathBuf {
    let raw = raw.trim_start_matches("file://").trim_start_matches("buf://");
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.parent().map_or_else(|| path.to_path_buf(), |dir| dir.join(path))
    }
}

/// 展开一行内的 `#include`，并改写 ShaderToy 指令（`#iUniform` → uniform 声明，其余指令行清空）。
/// 包含文件里的行统一映射到根文件的 `#include` 行。
fn channel_directive_index(keyword: &str) -> Option<usize> {
    let digits = keyword.strip_prefix("iChannel")?;
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse::<usize>().ok().filter(|index| *index < 4)
}

fn is_cubemap_type_directive(rest: &str) -> bool {
    let Some(after) = rest.trim_start().strip_prefix("::") else {
        return false;
    };
    let after = after.trim_start();
    let Some(after) = after.strip_prefix("Type") else {
        return false;
    };
    if !after.starts_with(|c: char| c.is_whitespace()) {
        return false;
    }
    let after = after.trim_start();
    let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else {
        return false;
    };
    after[1..].split(quote).next() == Some("CubeMap")
}

fn expand_lines(
    text: &str,
    path: &Path,
    fixed_origin: Option<u32>,
    is_root: bool,
    stack: &mut Vec<PathBuf>,
    out: &mut Vec<RawLine>,
    features: &mut Features,
) {
    let mut in_block_comment = false;
    for (index, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let origin = fixed_origin.or(if is_root { Some(index as u32) } else { None });
        let mut trimmed = line.trim_start();
        let mut comment_ended_here = false;
        if in_block_comment {
            if let Some(end) = trimmed.find("*/") {
                in_block_comment = false;
                trimmed = &trimmed[end + 2..];
                comment_ended_here = true;
            } else {
                out.push(RawLine { text: line.to_owned(), origin });
                continue;
            }
        }
        if !comment_ended_here {
            loop {
                let t = trimmed.trim_start();
                if let Some(rest) = t.strip_prefix("/*") {
                    if let Some(end) = rest.find("*/") {
                        trimmed = &rest[end + 2..];
                        continue;
                    }
                    in_block_comment = true;
                    break;
                }
                trimmed = t;
                break;
            }
        }
        if in_block_comment || !trimmed.starts_with('#') {
            out.push(RawLine { text: line.to_owned(), origin });
            continue;
        }
        let Some((keyword, rest)) = directive_keyword(trimmed) else {
            out.push(RawLine { text: line.to_owned(), origin });
            continue;
        };
        match keyword {
            "include" => {
                let include_origin = fixed_origin.or(Some(index as u32));
                let Some(name) = parse_include_path(rest) else {
                    out.push(RawLine {
                        text: "#error malformed #include directive".to_owned(),
                        origin: include_origin,
                    });
                    continue;
                };
                let resolved = resolve_include(path, &name);
                let canon = std::fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());
                if stack.contains(&canon) {
                    out.push(RawLine {
                        text: format!("#error include cycle: {name}"),
                        origin: include_origin,
                    });
                    continue;
                }
                match std::fs::read_to_string(&resolved) {
                    Ok(include_text) => {
                        stack.push(canon);
                        expand_lines(
                            &include_text,
                            &resolved,
                            include_origin,
                            false,
                            stack,
                            out,
                            features,
                        );
                        stack.pop();
                    }
                    Err(_) => {
                        out.push(RawLine {
                            text: format!("#error could not open include file: {name}"),
                            origin: include_origin,
                        });
                    }
                }
            }
            "iUniform" => match parse_uniform_directive(rest) {
                Some((ty, name, _)) => out.push(RawLine {
                    text: format!("uniform {ty} {name};"),
                    origin,
                }),
                None => out.push(RawLine {
                    text: String::new(),
                    origin,
                }),
            },
            keyword
                if keyword.starts_with("iChannel")
                    || matches!(keyword, "iVertex" | "iKeyboard" | "iFirstPersonControls" | "StrictCompatibility") =>
            {
                if keyword == "iKeyboard" {
                    features.keyboard = true;
                } else if let Some(index) = channel_directive_index(keyword)
                    && is_cubemap_type_directive(rest)
                {
                    features.cube_channels[index] = true;
                }
                out.push(RawLine {
                    text: String::new(),
                    origin,
                });
            }
            "version" if !is_root => out.push(RawLine {
                text: String::new(),
                origin,
            }),
            // 未识别的 ShaderToy 风格指令（#iSomething）不在校验器里报预处理错误；
            // 主进程会给出针对性的指令诊断。
            keyword
                if keyword.starts_with('i')
                    && keyword
                        .chars()
                        .nth(1)
                        .is_some_and(|c| c.is_ascii_uppercase()) =>
            {
                out.push(RawLine {
                    text: String::new(),
                    origin,
                });
            }
            _ => out.push(RawLine {
                text: line.to_owned(),
                origin,
            }),
        }
    }
}

/// 构造校验源码：展开 `#include`、改写 ShaderToy 指令，并为 ShaderToy 风格文件注入隐式 uniform
/// 与 `main` 包装。行映射把校验行号换回原文件坐标。
/// 是否是独立的顶点着色器文件（包含顶点内建且不包含片段特征）。
pub fn looks_like_vertex_shader(text: &str) -> bool {
    let mut stripped = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            stripped.push(bytes[i] as char);
            i += 1;
        }
    }
    let has = |names: &[&str]| names.iter().any(|name| stripped.contains(name));
    has(&["gl_Position", "gl_VertexID", "gl_InstanceID", "gl_PointSize"])
        && !has(&["mainImage", "gl_FragCoord", "gl_FragColor", "GLSL_FRAGCOLOR"])
}

fn uses_shadertoy_names(body: &str) -> bool {
    const NAMES: &[&str] = &[
        "mainImage",
        "iResolution",
        "iTime",
        "iTimeDelta",
        "iFrame",
        "iFrameRate",
        "iMouse",
        "iDate",
        "iSampleRate",
        "iChannel",
        "gl_FragColor",
        "texture2D",
    ];
    NAMES.iter().any(|name| body.contains(name))
}

const COMPAT: &str = "\
out vec4 wst_out;
#define gl_FragColor wst_out
#define texture2D texture
#define textureCube texture";

/// 构造校验源码：展开 `#include`、改写 ShaderToy 指令；对 ShaderToy 风格（或使用 ShaderToy
/// 名称 / 指令）的文件注入隐式 uniform 与兼容宏，只有 `mainImage` 且无 `main` 时追加 `main` 包装。
/// 行映射把校验行号换回原文件坐标。
pub fn validation_source(text: &str, path: &Path) -> ValidationSource {
    let mut raw = Vec::new();
    let mut stack = Vec::new();
    let mut features = Features::default();
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    stack.push(canon);
    expand_lines(text, path, None, true, &mut stack, &mut raw, &mut features);
    let body: String = raw
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let vertex = looks_like_vertex_shader(text);
    let shadertoy = !vertex && is_shadertoy(&body);
    let needs_preamble = shadertoy
        || uses_shadertoy_names(&body)
        || features.keyboard
        || features.cube_channels.iter().any(|&cube| cube);
    let compat: &str = if vertex {
        "#define texture2D texture\n#define textureCube texture"
    } else {
        COMPAT
    };

    let mut out_lines: Vec<String> = Vec::new();
    let mut line_map: Vec<Option<u32>> = Vec::new();
    let mut body_iter = raw.into_iter().peekable();
    let first_is_version = body_iter
        .peek()
        .is_some_and(|line| line.text.trim_start().starts_with("#version"));
    // 明确指定顶点阶段时校验器不再自动补 #version，这里补一个与主进程一致的 450。
    if vertex && !first_is_version {
        out_lines.push("#version 450".to_owned());
        line_map.push(None);
    }

    if needs_preamble {
        let has_version = first_is_version;
        let mut prefix: Vec<String> = Vec::new();
        if has_version {
            let version_line = body_iter.next().expect("version line");
            let es = version_line.text.contains(" es");
            prefix.push(version_line.text.clone());
            line_map.push(version_line.origin);
            let mut has_precision = false;
            while let Some(next) = body_iter.peek() {
                if next.text.trim_start().starts_with("precision ") {
                    let line = body_iter.next().expect("precision line");
                    has_precision |= line.text.trim_start().starts_with("precision highp float");
                    prefix.push(line.text);
                    line_map.push(line.origin);
                } else {
                    break;
                }
            }
            if es && !has_precision {
                out_lines.extend(prefix);
                out_lines.push("precision highp float;".to_owned());
                out_lines.push("precision highp int;".to_owned());
                line_map.push(None);
                line_map.push(None);
            } else {
                out_lines.extend(prefix);
            }
        }
        for line in uniforms(&features) {
            out_lines.push(line);
            line_map.push(None);
        }
        for line in compat.lines() {
            out_lines.push(line.to_owned());
            line_map.push(None);
        }
    }
    for line in body_iter {
        out_lines.push(line.text);
        line_map.push(line.origin);
    }
    if shadertoy {
        for line in EPILOGUE.lines() {
            out_lines.push(line.to_owned());
            line_map.push(None);
        }
    }
    ValidationSource {
        source: out_lines.join("\n") + "\n",
        line_map,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_shadertoy_style() {
        assert!(is_shadertoy("void mainImage(out vec4 c, in vec2 p) {}"));
        assert!(!is_shadertoy("void mainImage(out vec4 c, in vec2 p) {}\nvoid main() {}"));
        assert!(!is_shadertoy("void main() {}"));
    }

    #[test]
    fn maps_versioned_injection_lines() {
        let text = "#version 300 es\nprecision highp float;\nvoid mainImage(out vec4 c, in vec2 p) {}";
        let vs = validation_source(text, Path::new("/tmp/shadertoy_test.glsl"));
        assert!(vs.source.starts_with("#version 300 es\nprecision highp float;\nuniform vec3 iResolution;"));
        assert!(vs.source.contains("void main() {\n    vec4 wst_toy_color"));
        let inserted = (uniforms(&Features::default()).len() + COMPAT.lines().count()) as u32;
        // 原第 2 行（mainImage，0 起始 2）在注入后后移 inserted 行。
        assert_eq!(vs.map_line(2 + inserted), Some(2));
        assert_eq!(vs.map_line(1), Some(1));
        assert_eq!(vs.map_line(2), None);
    }

    #[test]
    fn maps_unversioned_injection_lines() {
        let text = "void mainImage(out vec4 c, in vec2 p) {}";
        let vs = validation_source(text, Path::new("/tmp/shadertoy_test.glsl"));
        assert!(vs.source.starts_with("uniform vec3 iResolution;"));
        let inserted = (uniforms(&Features::default()).len() + COMPAT.lines().count()) as u32;
        assert_eq!(vs.map_line(inserted), Some(0));
        assert_eq!(vs.map_line(0), None);
        assert_eq!(vs.map_line(inserted + 10), None);
    }

    #[test]
    fn detects_and_skips_fragment_preamble_for_vertex_shaders() {
        let text = "#version 300 es\nout vec2 vUV;\nvoid main() {\n    int id = gl_VertexID % 3;\n    vUV = vec2(0.0);\n    gl_Position = vec4(0.0);\n}\n";
        assert!(looks_like_vertex_shader(text));
        assert!(!looks_like_vertex_shader("void mainImage(out vec4 c, in vec2 p) { c = vec4(gl_FragCoord.xy, 0.0, 1.0); }"));
        let vs = validation_source(text, Path::new("/tmp/vertex_test.glsl"));
        assert!(!vs.source.contains("out vec4 wst_out"));
        assert!(!vs.source.contains("uniform vec3 iResolution"));
        assert_eq!(vs.map_line(0), Some(0));
    }

    #[test]
    fn injects_preamble_for_main_files_using_shadertoy_names() {
        let text = "#iChannel0 \"tex.png\"\nvoid main() { gl_FragColor = texture2D(iChannel0, gl_FragCoord.xy / iResolution.xy); }\n";
        let vs = validation_source(text, Path::new("/tmp/shadertoy_main_test.glsl"));
        assert!(vs.source.contains("uniform vec3 iResolution;"));
        assert!(vs.source.contains("#define gl_FragColor wst_out"));
        assert!(vs.source.contains("uniform sampler2D iChannel0;"));
        assert!(!vs.source.contains("void main() {\n    vec4 wst_toy_color"), "no wrapper for explicit main");
        let main_line = vs.source.lines().position(|line| line.contains("void main()")).unwrap() as u32;
        assert_eq!(vs.map_line(main_line), Some(1));
    }

    #[test]
    fn expands_includes_and_maps_them_to_include_line() {
        let dir = std::env::temp_dir().join(format!("winc-shadertoy-glsl-lsp-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("lib.glsl"), "#version 300 es\nvec3 helper() { return vec3(1.0); }\n").unwrap();
        let main_path = dir.join("main.glsl");
        let text = "#iChannel0 \"tex.png\"\n#include \"lib.glsl\"\nvoid main() { gl_FragColor = vec4(helper(), 1.0); }\n";
        std::fs::write(&main_path, text).unwrap();
        let vs = validation_source(text, &main_path);
        assert!(vs.source.contains("vec3 helper()"));
        assert!(!vs.source.contains("#include"));
        let helper_line = vs.source.lines().position(|line| line.contains("vec3 helper()")).unwrap() as u32;
        assert_eq!(vs.map_line(helper_line), Some(1));
        let main_line = vs.source.lines().position(|line| line.contains("void main()")).unwrap() as u32;
        assert_eq!(vs.map_line(main_line), Some(2));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn preprocesses_directives_keeping_line_count() {
        let text = "#iUniform float gain = 0.5\n#iChannel0 \"tex.png\"\n#iChannel0::WrapMode \"Clamp\"\n#iVertex \"default\"\nvoid mainImage(out vec4 c, in vec2 p) { c = vec4(gain); }\n";
        let (out, uniforms) = preprocess_directives(text);
        assert_eq!(out.split('\n').count(), text.split('\n').count());
        let lines: Vec<&str> = out.split('\n').collect();
        assert_eq!(lines[0], "uniform float gain;");
        assert_eq!(lines[1], "");
        assert_eq!(lines[2], "");
        assert_eq!(lines[3], "");
        assert!(lines[4].starts_with("void mainImage"));
        assert_eq!(uniforms.len(), 1);
        assert_eq!(uniforms[0].name, "gain");
        assert_eq!(uniforms[0].ty, "float");
        assert_eq!(uniforms[0].line, 0);
        assert_eq!(uniforms[0].column, "#iUniform float ".len() as u32);
    }

    #[test]
    fn injects_cubemap_and_keyboard_declarations() {
        let text = "#iChannel0 \"sky_{}.jpg\"\n#iChannel0::Type \"CubeMap\"\n#iKeyboard\nvoid mainImage(out vec4 c, in vec2 p) {\n    c = texture(iChannel0, vec3(0.0, 0.0, 1.0));\n    c.r = isKeyDown(Key_Space) ? 1.0 : 0.0;\n}\n";
        let vs = validation_source(text, Path::new("/tmp/cube_keyboard_test.glsl"));
        assert!(vs.source.contains("uniform samplerCube iChannel0;"));
        assert!(vs.source.contains("uniform sampler2D iChannel1;"));
        assert!(vs.source.contains("uniform sampler2D iKeyboard;"));
        assert!(vs.source.contains("bool isKeyDown(int key)"));
        assert!(vs.source.contains("Key_Space = 32"));
        let inserted = (uniforms(&Features { cube_channels: [true, false, false, false], keyboard: true }).len()
            + COMPAT.lines().count()) as u32;
        let main_image = vs
            .source
            .lines()
            .position(|line| line.contains("void mainImage"))
            .unwrap() as u32;
        assert_eq!(vs.map_line(main_image), Some(3));
        assert!(inserted > 0);
    }

    #[test]
    fn keeps_include_lines_and_skips_comments() {
        let text = "#include \"lib.glsl\"\n/*\n#iChannel0 \"x.png\"\n*/\n// #iChannel1 \"y.png\"\n#iChannel2 \"z.png\"\n";
        let (out, uniforms) = preprocess_directives(text);
        let lines: Vec<&str> = out.split('\n').collect();
        assert_eq!(lines[0], "#include \"lib.glsl\"");
        assert_eq!(lines[2], "#iChannel0 \"x.png\"");
        assert_eq!(lines[4], "// #iChannel1 \"y.png\"");
        assert_eq!(lines[5], "");
        assert!(uniforms.is_empty());
    }

}
