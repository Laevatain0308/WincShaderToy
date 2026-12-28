//! ShaderToy 预处理指令解析：`#include`、`#iChannelN`、`#iChannelN::*`、`#iUniform`、`#iVertex`。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UniformType {
    Float,
    Int,
    Vec2,
    Vec3,
    Vec4,
    IVec2,
    IVec3,
    IVec4,
    Color3,
}

impl UniformType {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "float" => Self::Float,
            "int" => Self::Int,
            "vec2" => Self::Vec2,
            "vec3" => Self::Vec3,
            "vec4" => Self::Vec4,
            "ivec2" => Self::IVec2,
            "ivec3" => Self::IVec3,
            "ivec4" => Self::IVec4,
            "color3" => Self::Color3,
            _ => return None,
        })
    }

    pub fn glsl_type(self) -> &'static str {
        match self {
            Self::Float => "float",
            Self::Int => "int",
            Self::Vec2 => "vec2",
            Self::Vec3 | Self::Color3 => "vec3",
            Self::Vec4 => "vec4",
            Self::IVec2 => "ivec2",
            Self::IVec3 => "ivec3",
            Self::IVec4 => "ivec4",
        }
    }

    pub fn components(self) -> usize {
        match self {
            Self::Float | Self::Int => 1,
            Self::Vec2 | Self::IVec2 => 2,
            Self::Vec3 | Self::IVec3 | Self::Color3 => 3,
            Self::Vec4 | Self::IVec4 => 4,
        }
    }

    pub fn is_int(self) -> bool {
        matches!(self, Self::Int | Self::IVec2 | Self::IVec3 | Self::IVec4)
    }

    /// std140 对齐与占用字节数。
    pub fn std140(self) -> (u32, u32) {
        match self {
            Self::Float | Self::Int => (4, 4),
            Self::Vec2 | Self::IVec2 => (8, 8),
            Self::Vec3 | Self::IVec3 | Self::Color3 => (16, 12),
            Self::Vec4 | Self::IVec4 => (16, 16),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CustomUniform {
    pub name: String,
    pub ty: UniformType,
    /// 默认值（分量数等于 `ty.components()`）。
    pub default: Vec<f64>,
    pub min: Option<Vec<f64>>,
    pub max: Option<Vec<f64>>,
    /// 指令所在行（1 起始）。
    pub line: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Nearest,
    Linear,
    NearestMipmapNearest,
    NearestMipmapLinear,
    LinearMipmapNearest,
    LinearMipmapLinear,
}

impl Filter {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "Nearest" => Self::Nearest,
            "Linear" => Self::Linear,
            "NearestMipMapNearest" => Self::NearestMipmapNearest,
            "NearestMipMapLinear" => Self::NearestMipmapLinear,
            "LinearMipMapNearest" => Self::LinearMipmapNearest,
            "LinearMipMapLinear" => Self::LinearMipmapLinear,
            _ => return None,
        })
    }

    pub fn uses_mipmaps(self) -> bool {
        !matches!(self, Self::Nearest | Self::Linear)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrap {
    Clamp,
    Repeat,
    Mirror,
}

impl Wrap {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "Clamp" => Self::Clamp,
            "Repeat" => Self::Repeat,
            "Mirror" => Self::Mirror,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TexType {
    Texture2D,
    CubeMap,
}

impl TexType {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "Texture2D" => Self::Texture2D,
            "CubeMap" => Self::CubeMap,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelSetting {
    MagFilter,
    MinFilter,
    WrapMode,
    Type,
}

impl ChannelSetting {
    pub fn name(self) -> &'static str {
        match self {
            Self::MagFilter => "MagFilter",
            Self::MinFilter => "MinFilter",
            Self::WrapMode => "WrapMode",
            Self::Type => "Type",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Directive {
    Include(String),
    Channel { index: usize, path: String },
    ChannelSetting { index: usize, setting: ChannelSetting, value: String },
    Uniform(CustomUniform),
    Vertex(String),
    /// `#iKeyboard`：启用键盘纹理与 `isKeyDown` 等辅助函数。
    Keyboard,
    /// 已知但当前不支持的 ShaderToy 指令（`#iFirstPersonControls` 等）。
    Unsupported(String),
    /// 无影响、直接移除的指令（`#StrictCompatibility` 等）。
    Ignored,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedDirective {
    /// 1 起始行号。
    pub line: u32,
    pub directive: Directive,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub line: u32,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct Parsed {
    pub directives: Vec<ParsedDirective>,
    pub errors: Vec<ParseError>,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Number(f64),
    Str(String),
    LParen,
    RParen,
    LBrace,
    RBrace,
    Comma,
    Eq,
    Minus,
    Plus,
    ColonColon,
}

/// 逐行扫描以 `#` 开头的指令（跳过块注释内的行）。
pub fn parse(text: &str) -> Parsed {
    let mut parsed = Parsed::default();
    let mut in_block_comment = false;
    for (index, raw_line) in text.split('\n').enumerate() {
        let line_number = index as u32 + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let mut trimmed = line.trim_start();
        if in_block_comment {
            if let Some(end) = trimmed.find("*/") {
                in_block_comment = false;
                trimmed = &trimmed[end + 2..];
            } else {
                continue;
            }
        }
        // 去掉行首可能出现的块注释与空白。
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
        if in_block_comment {
            continue;
        }
        let Some(after_hash) = trimmed.strip_prefix('#') else {
            continue;
        };
        let after_hash = after_hash.trim_start();
        let keyword_len = after_hash
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after_hash.len());
        let keyword = &after_hash[..keyword_len];
        let rest = after_hash[keyword_len..].trim();
        if keyword.is_empty() {
            continue;
        }
        match keyword {
            "include" => match parse_single_string(rest) {
                Ok(path) => parsed.directives.push(ParsedDirective {
                    line: line_number,
                    directive: Directive::Include(path),
                }),
                Err(message) => parsed.errors.push(ParseError {
                    line: line_number,
                    message,
                }),
            },
            "iVertex" => match parse_single_string(rest) {
                Ok(path) => parsed.directives.push(ParsedDirective {
                    line: line_number,
                    directive: Directive::Vertex(path),
                }),
                Err(message) => parsed.errors.push(ParseError {
                    line: line_number,
                    message,
                }),
            },
            "iUniform" => match parse_uniform(rest, line_number) {
                Ok(uniform) => parsed.directives.push(ParsedDirective {
                    line: line_number,
                    directive: Directive::Uniform(uniform),
                }),
                Err(message) => parsed.errors.push(ParseError {
                    line: line_number,
                    message,
                }),
            },
            "iKeyboard" => parsed.directives.push(ParsedDirective {
                line: line_number,
                directive: Directive::Keyboard,
            }),
            "iFirstPersonControls" => parsed.directives.push(ParsedDirective {
                line: line_number,
                directive: Directive::Unsupported(
                    "#iFirstPersonControls is not supported".to_owned(),
                ),
            }),
            "StrictCompatibility" => parsed.directives.push(ParsedDirective {
                line: line_number,
                directive: Directive::Ignored,
            }),
            _ if keyword.starts_with("iChannel") => {
                match parse_channel(keyword, rest) {
                    Ok(directive) => parsed.directives.push(ParsedDirective {
                        line: line_number,
                        directive,
                    }),
                    Err(message) => parsed.errors.push(ParseError {
                        line: line_number,
                        message,
                    }),
                }
            }
            // 只把 `#iXxx` 视为未知 ShaderToy 指令；`#ifdef` / `#if` / `#include` 等保留给 GLSL 预处理器。
            _ if keyword.starts_with('i')
                && keyword
                    .chars()
                    .nth(1)
                    .is_some_and(|c| c.is_ascii_uppercase()) =>
            {
                parsed.errors.push(ParseError {
                    line: line_number,
                    message: format!("unknown ShaderToy directive #{keyword}"),
                })
            }
            _ => {}
        }
    }
    parsed
}

fn parse_single_string(rest: &str) -> Result<String, String> {
    let tokens = tokenize(rest)?;
    let first = tokens
        .first()
        .ok_or_else(|| "expected a quoted path".to_owned())?;
    match first {
        Tok::Str(value) => Ok(value.clone()),
        _ => Err("expected a quoted path".to_owned()),
    }
}

fn channel_index(name: &str) -> Result<usize, String> {
    let digits = &name["iChannel".len()..];
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("unknown ShaderToy directive #{name}"));
    }
    let index: usize = digits
        .parse()
        .map_err(|_| format!("invalid channel index in #{name}"))?;
    if index > 3 {
        return Err(format!(
            "#iChannel{index} is out of range (channels 0..3 are supported)"
        ));
    }
    Ok(index)
}

fn parse_channel(name: &str, rest: &str) -> Result<Directive, String> {
    let index = channel_index(name)?;
    if let Some(after) = rest.strip_prefix("::") {
        let after = after.trim_start();
        let setting_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let setting_name = &after[..setting_len];
        let value_rest = after[setting_len..].trim();
        let setting = match setting_name {
            "MagFilter" => ChannelSetting::MagFilter,
            "MinFilter" => ChannelSetting::MinFilter,
            "WrapMode" => ChannelSetting::WrapMode,
            "Type" => ChannelSetting::Type,
            _ => {
                return Err(format!(
                    "expected MinFilter, MagFilter, WrapMode or Type after \"{name}::\" but got \"{setting_name}\""
                ));
            }
        };
        let value = parse_single_string(value_rest)?;
        let ok = match setting {
            ChannelSetting::MagFilter => Filter::parse(&value).is_some(),
            ChannelSetting::MinFilter => Filter::parse(&value).is_some(),
            ChannelSetting::WrapMode => Wrap::parse(&value).is_some(),
            ChannelSetting::Type => TexType::parse(&value).is_some(),
        };
        if !ok {
            let expected = match setting {
                ChannelSetting::MagFilter => "\"Nearest\" or \"Linear\"",
                ChannelSetting::MinFilter => {
                    "\"Nearest\", \"Linear\", \"NearestMipMapNearest\", \"NearestMipMapLinear\", \"LinearMipMapNearest\" or \"LinearMipMapLinear\""
                }
                ChannelSetting::WrapMode => "\"Clamp\", \"Repeat\" or \"Mirror\"",
                ChannelSetting::Type => "\"Texture2D\" or \"CubeMap\"",
            };
            return Err(format!(
                "expected {expected} after \"{name}::{} \" but got \"{value}\"",
                setting.name()
            ));
        }
        Ok(Directive::ChannelSetting {
            index,
            setting,
            value,
        })
    } else {
        let path = parse_single_string(rest)?;
        Ok(Directive::Channel { index, path })
    }
}

fn tokenize(text: &str) -> Result<Vec<Tok>, String> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' && bytes.get(i + 1) == Some(&b'/') {
            break;
        }
        match c {
            '"' | '\'' => {
                let quote = c;
                i += 1;
                let mut value = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    let ch = bytes[i] as char;
                    if ch == '\\' && i + 1 < bytes.len() {
                        value.push(bytes[i + 1] as char);
                        i += 2;
                        continue;
                    }
                    if ch == quote {
                        closed = true;
                        i += 1;
                        break;
                    }
                    // 按 UTF-8 字符推进。
                    let ch = text[i..].chars().next().unwrap();
                    value.push(ch);
                    i += ch.len_utf8();
                }
                if !closed {
                    return Err("unterminated string".to_owned());
                }
                tokens.push(Tok::Str(value));
            }
            '(' => {
                tokens.push(Tok::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Tok::RParen);
                i += 1;
            }
            '{' => {
                tokens.push(Tok::LBrace);
                i += 1;
            }
            '}' => {
                tokens.push(Tok::RBrace);
                i += 1;
            }
            ',' => {
                tokens.push(Tok::Comma);
                i += 1;
            }
            '=' => {
                tokens.push(Tok::Eq);
                i += 1;
            }
            '-' => {
                tokens.push(Tok::Minus);
                i += 1;
            }
            '+' => {
                tokens.push(Tok::Plus);
                i += 1;
            }
            ':' if bytes.get(i + 1) == Some(&b':') => {
                tokens.push(Tok::ColonColon);
                i += 2;
            }
            _ if c.is_ascii_digit() || (c == '.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) => {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b'.' {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                    let save = i;
                    i += 1;
                    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    let digits_start = i;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == digits_start {
                        i = save;
                    }
                }
                let literal = &text[start..i];
                let value: f64 = literal
                    .parse()
                    .map_err(|_| format!("invalid number \"{literal}\""))?;
                tokens.push(Tok::Number(value));
            }
            _ if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                tokens.push(Tok::Ident(text[start..i].to_owned()));
            }
            _ => return Err(format!("unexpected character \"{c}\"")),
        }
    }
    Ok(tokens)
}

fn parse_uniform(rest: &str, line: u32) -> Result<CustomUniform, String> {
    let tokens = tokenize(rest)?;
    let mut cursor = 0;
    let type_name = match tokens.get(cursor) {
        Some(Tok::Ident(name)) => name.clone(),
        _ => return Err("expected a type after \"#iUniform\"".to_owned()),
    };
    cursor += 1;
    let Some(ty) = UniformType::parse(&type_name) else {
        return Err(format!(
            "unsupported #iUniform type \"{type_name}\" (expected float, int, vec2-4, ivec2-4 or color3)"
        ));
    };
    let name = match tokens.get(cursor) {
        Some(Tok::Ident(name)) => name.clone(),
        Some(other) => {
            return Err(format!(
                "expected an identifier after \"{type_name}\" but got {other:?}"
            ));
        }
        None => return Err(format!("expected an identifier after \"{type_name}\"")),
    };
    cursor += 1;
    let mut default: Option<Vec<f64>> = None;
    let mut min: Option<Vec<f64>> = None;
    let mut max: Option<Vec<f64>> = None;
    while cursor < tokens.len() {
        match tokens.get(cursor) {
            Some(Tok::Eq) => {
                cursor += 1;
                let values = parse_value(&tokens, &mut cursor)?;
                let components = ty.components();
                if values.len() != components {
                    return Err(format!(
                        "initializer for \"{name}\" has {} value(s), expected {components} for {type_name}",
                        values.len()
                    ));
                }
                default = Some(values);
            }
            Some(Tok::Ident(word)) if word == "in" => {
                cursor += 1;
                match tokens.get(cursor) {
                    Some(Tok::LBrace) | Some(Tok::LParen) => cursor += 1,
                    _ => return Err("expected \"{\" after \"in\"".to_owned()),
                }
                let mut values = parse_value(&tokens, &mut cursor)?;
                loop {
                    match tokens.get(cursor) {
                        Some(Tok::Comma) => {
                            cursor += 1;
                            values.extend(parse_value(&tokens, &mut cursor)?);
                        }
                        Some(Tok::RBrace) | Some(Tok::RParen) => {
                            cursor += 1;
                            break;
                        }
                        _ => return Err("expected \",\" or \"}\" in uniform range".to_owned()),
                    }
                }
                let components = ty.components();
                if values.len() == 2 * components {
                    min = Some(values[..components].to_vec());
                    max = Some(values[components..].to_vec());
                } else if values.len() == 2 {
                    // { min, max } 标量广播到各分量。
                    min = Some(vec![values[0]; components]);
                    max = Some(vec![values[1]; components]);
                } else {
                    return Err(format!(
                        "expected a minimum and a maximum for \"{name}\" (got {} value(s) for {type_name})",
                        values.len()
                    ));
                }
            }
            Some(Tok::Ident(word)) if word == "step" => {
                cursor += 1;
                let _ = parse_value(&tokens, &mut cursor)?;
            }
            Some(other) => return Err(format!("unexpected token {other:?} in #iUniform")),
            None => break,
        }
    }
    let default = match (default, min.as_ref()) {
        (Some(default), _) => default,
        (None, Some(min)) => min.clone(),
        (None, None) => {
            return Err(format!(
                "cannot deduce a default value for custom uniform \"{name}\": give a default or a range"
            ));
        }
    };
    Ok(CustomUniform {
        name,
        ty,
        default,
        min,
        max,
        line,
    })
}

fn parse_value(tokens: &[Tok], cursor: &mut usize) -> Result<Vec<f64>, String> {
    let mut negate = false;
    let mut saw_sign = false;
    while let Some(Tok::Minus | Tok::Plus) = tokens.get(*cursor) {
        if let Some(Tok::Minus) = tokens.get(*cursor) {
            negate = !negate;
        }
        saw_sign = true;
        *cursor += 1;
    }
    match tokens.get(*cursor) {
        Some(Tok::Number(value)) => {
            *cursor += 1;
            let value = if negate { -value } else { *value };
            Ok(vec![value])
        }
        Some(Tok::Ident(name)) if !saw_sign => {
            let components = match name.as_str() {
                "float" | "int" => 1,
                "vec2" | "ivec2" => 2,
                "vec3" | "ivec3" | "color3" => 3,
                "vec4" | "ivec4" => 4,
                _ => return Err(format!("unexpected identifier \"{name}\" in value")),
            };
            *cursor += 1;
            match tokens.get(*cursor) {
                Some(Tok::LParen) => *cursor += 1,
                _ => return Err(format!("expected \"(\" after \"{name}\"")),
            }
            if components == 1 && name != "float" && name != "int" {
                return Err(format!("unsupported constructor \"{name}\""));
            }
            let mut values = Vec::new();
            for component in 0..components {
                if component > 0 {
                    match tokens.get(*cursor) {
                        Some(Tok::Comma) => *cursor += 1,
                        _ => return Err(format!("expected \",\" in \"{name}(...)\"")),
                    }
                }
                values.extend(parse_value(tokens, cursor)?);
            }
            match tokens.get(*cursor) {
                Some(Tok::RParen) => *cursor += 1,
                _ => return Err(format!("expected \")\" after \"{name}(...)\"")),
            }
            if values.len() != components {
                return Err(format!(
                    "\"{name}(...)\" has {} value(s), expected {components}",
                    values.len()
                ));
            }
            Ok(values)
        }
        Some(other) => Err(format!("expected a number or constructor, got {other:?}")),
        None => Err("expected a value".to_owned()),
    }
}

/// std140 布局：返回每个自定义 uniform 在块内的偏移，以及块总字节数（16 对齐）。
pub fn layout_uniforms(uniforms: &[CustomUniform], start: u32) -> (Vec<u32>, u32) {
    let mut cursor = start;
    let mut offsets = Vec::with_capacity(uniforms.len());
    for uniform in uniforms {
        let (align, size) = uniform.ty.std140();
        cursor = cursor.div_ceil(align) * align;
        offsets.push(cursor);
        cursor += size;
    }
    (offsets, cursor.div_ceil(16) * 16)
}

/// 把自定义 uniform 的默认值写入 `bytes`（大小至少 `block_size`）。
pub fn write_uniform_defaults(
    bytes: &mut [u8],
    uniforms: &[CustomUniform],
    offsets: &[u32],
) {
    for (uniform, &offset) in uniforms.iter().zip(offsets) {
        let offset = offset as usize;
        for (component, value) in uniform.default.iter().enumerate() {
            if uniform.ty.is_int() {
                let value = *value as i32;
                bytes[offset + component * 4..offset + component * 4 + 4]
                    .copy_from_slice(&value.to_le_bytes());
            } else {
                let value = *value as f32;
                bytes[offset + component * 4..offset + component * 4 + 4]
                    .copy_from_slice(&value.to_le_bytes());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_include_and_channels() {
        let text = "#include \"common.glsl\"\n#iChannel0 \"tex.png\"\n#iChannel1 \"file://buf.glsl\"\n#iChannel0::WrapMode \"Clamp\"\n#iChannel2::MinFilter \"LinearMipMapLinear\"\n";
        let parsed = parse(text);
        assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
        assert_eq!(parsed.directives.len(), 5);
        assert_eq!(
            parsed.directives[0].directive,
            Directive::Include("common.glsl".into())
        );
        assert_eq!(
            parsed.directives[1].directive,
            Directive::Channel {
                index: 0,
                path: "tex.png".into()
            }
        );
        assert_eq!(
            parsed.directives[4].directive,
            Directive::ChannelSetting {
                index: 2,
                setting: ChannelSetting::MinFilter,
                value: "LinearMipMapLinear".into()
            }
        );
    }

    #[test]
    fn parses_uniforms_and_defaults() {
        let text = "#iUniform float roughness = 0.25 in { 0.01, 1.0 } step 0.001\n#iUniform color3 dcolor = color3(0.8, 0.4, 0.4)\n#iUniform int count in { 2, 8 }\n#iUniform vec3 tint in { vec3(0.1, 0.2, 0.3), vec3(0.9, 0.8, 0.7) }\n";
        let parsed = parse(text);
        assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
        let uniforms: Vec<&CustomUniform> = parsed
            .directives
            .iter()
            .filter_map(|d| match &d.directive {
                Directive::Uniform(u) => Some(u),
                _ => None,
            })
            .collect();
        assert_eq!(uniforms.len(), 4);
        assert_eq!(uniforms[0].ty, UniformType::Float);
        assert_eq!(uniforms[0].default, vec![0.25]);
        assert_eq!(uniforms[0].min, Some(vec![0.01]));
        assert_eq!(uniforms[0].max, Some(vec![1.0]));
        assert_eq!(uniforms[1].ty.glsl_type(), "vec3");
        assert_eq!(uniforms[1].default, vec![0.8, 0.4, 0.4]);
        // 缺省时取范围下限。
        assert_eq!(uniforms[2].default, vec![2.0]);
        assert_eq!(uniforms[3].min, Some(vec![0.1, 0.2, 0.3]));
        assert_eq!(uniforms[3].max, Some(vec![0.9, 0.8, 0.7]));
        assert_eq!(uniforms[3].default, vec![0.1, 0.2, 0.3]);

        let missing = parse("#iUniform vec2 off\n");
        assert!(missing.errors.iter().any(|e| e.message.contains("cannot deduce")));
    }

    #[test]
    fn reports_bad_directives() {
        let text = "#iChannel4 \"x.png\"\n#iChannel0::WrapMode \"Bounce\"\n#iBogus 1\n#iUniform mat4 m = 1.0\n";
        let parsed = parse(text);
        assert_eq!(parsed.errors.len(), 4, "{:?}", parsed.errors);
        assert!(parsed.errors[0].message.contains("out of range"));
        assert!(parsed.errors[1].message.contains("Clamp"));
        assert!(parsed.errors[2].message.contains("unknown"));
        assert!(parsed.errors[3].message.contains("unsupported"));
    }

    #[test]
    fn skips_directives_in_comments() {
        let text = "/*\n#iChannel0 \"no.png\"\n*/\n// #iChannel0 \"no.png\"\n#iChannel0 \"yes.png\"\n";
        let parsed = parse(text);
        assert!(parsed.errors.is_empty());
        assert_eq!(parsed.directives.len(), 1);
        assert_eq!(parsed.directives[0].line, 5);
        // GLSL 预处理器指令（#ifdef / #if 等）不是未知 ShaderToy 指令。
        let preprocessor = parse("#ifdef USE_TEXEL_FETCH\n#if 1\n#endif\n#endif\n");
        assert!(preprocessor.errors.is_empty(), "{:?}", preprocessor.errors);
        assert!(preprocessor.directives.is_empty());
    }

    #[test]
    fn lays_out_uniforms_std140() {
        let uniforms = vec![
            CustomUniform {
                name: "a".into(),
                ty: UniformType::Float,
                default: vec![1.0],
                min: None,
                max: None,
                line: 1,
            },
            CustomUniform {
                name: "b".into(),
                ty: UniformType::Vec2,
                default: vec![1.0, 2.0],
                min: None,
                max: None,
                line: 2,
            },
            CustomUniform {
                name: "c".into(),
                ty: UniformType::Vec3,
                default: vec![1.0, 2.0, 3.0],
                min: None,
                max: None,
                line: 3,
            },
            CustomUniform {
                name: "d".into(),
                ty: UniformType::Int,
                default: vec![7.0],
                min: None,
                max: None,
                line: 4,
            },
            CustomUniform {
                name: "e".into(),
                ty: UniformType::IVec4,
                default: vec![1.0, 2.0, 3.0, 4.0],
                min: None,
                max: None,
                line: 5,
            },
        ];
        let (offsets, size) = layout_uniforms(&uniforms, 192);
        assert_eq!(offsets, vec![192, 200, 208, 220, 224]);
        assert_eq!(size, 240);
        let mut bytes = vec![0u8; size as usize];
        write_uniform_defaults(&mut bytes, &uniforms, &offsets);
        assert_eq!(f32::from_le_bytes(bytes[192..196].try_into().unwrap()), 1.0);
        assert_eq!(i32::from_le_bytes(bytes[220..224].try_into().unwrap()), 7);
        assert_eq!(i32::from_le_bytes(bytes[236..240].try_into().unwrap()), 4);
    }
}
