//! ShaderToy 指令预处理：展开 `#include`，收集 `#iChannelN` / `#iUniform` / `#iVertex`，
//! 剥离 `#version`、`precision` 与指令行，并为每一行保留来源（根文档或包含文件）。

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use crate::diagnostics::{LineOrigin, LocatedProblem, Origin};
use crate::directives::{self, ChannelSetting, CustomUniform, Directive, Filter, TexType, Wrap};

pub const CHANNELS: usize = 4;
const MAX_INCLUDE_DEPTH: usize = 32;

pub trait FileResolver {
    /// 读取文件文本（打开的文档优先，其次磁盘）。
    fn read(&self, path: &Path) -> Option<String>;

    /// 该路径是否是当前打开在 Winc 编辑器里的文档（由语言服务器提供诊断）。
    fn is_open(&self, _path: &Path) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelSource {
    SelfFeedback,
    File(PathBuf),
}

#[derive(Debug, Clone)]
pub struct ChannelDecl {
    pub source: ChannelSource,
    pub origin: LineOrigin,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChannelSettings {
    pub mag: Option<Filter>,
    pub min: Option<Filter>,
    pub wrap: Option<Wrap>,
    pub ty: Option<TexType>,
}

pub struct Preprocessed {
    /// 预处理后的源码行及其来源（注入/剥离后的行不会出现，指令行不保留）。
    pub lines: Vec<(String, Option<LineOrigin>)>,
    pub channels: [Option<ChannelDecl>; CHANNELS],
    pub channel_settings: [ChannelSettings; CHANNELS],
    pub uniforms: Vec<CustomUniform>,
    pub vertex: Option<PathBuf>,
    pub vertex_origin: Option<LineOrigin>,
    /// 是否出现 `#iKeyboard`。
    pub keyboard: bool,
    /// 展开过程中读取/引用的文件（`#include` 等），用于文档改动时的依赖判断。
    pub included: Vec<PathBuf>,
    pub problems: Vec<LocatedProblem>,
}

impl Preprocessed {
    pub fn body(&self) -> String {
        let mut text = self
            .lines
            .iter()
            .map(|(line, _)| line.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        text.push('\n');
        text
    }
}

/// 词法正规化：转绝对路径并消去 `.` / `..`（不要求文件存在）。
pub fn normalize_path(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 把指令里的路径解析为绝对路径：支持 `file://`、`buf://` 前缀与相对引用文件的路径。
pub fn resolve_path(base_file: Option<&Path>, raw: &str) -> Option<PathBuf> {
    let raw = raw
        .strip_prefix("file://")
        .or_else(|| raw.strip_prefix("buf://"))
        .unwrap_or(raw);
    let path = Path::new(raw);
    if path.is_absolute() {
        return Some(normalize_path(path));
    }
    let dir = base_file?.parent()?;
    Some(normalize_path(&dir.join(path)))
}

pub fn problem_at(origin: &LineOrigin, severity: &'static str, message: String) -> LocatedProblem {
    LocatedProblem::from_line_origin(origin, severity, message)
}

struct Expander<'a> {
    resolver: &'a dyn FileResolver,
    lines: Vec<(String, Option<LineOrigin>)>,
    channels: [Option<ChannelDecl>; CHANNELS],
    settings: [ChannelSettings; CHANNELS],
    uniforms: Vec<CustomUniform>,
    vertex: Option<PathBuf>,
    vertex_origin: Option<LineOrigin>,
    keyboard: bool,
    included: Vec<PathBuf>,
    problems: Vec<LocatedProblem>,
    stack: Vec<PathBuf>,
}

impl<'a> Expander<'a> {
    fn problem(&mut self, origin: &LineOrigin, severity: &'static str, message: String) {
        self.problems
            .push(problem_at(origin, severity, message));
    }

    /// `#include` 相关问题由语言服务器同样报告。
    fn include_problem(&mut self, origin: &LineOrigin, message: String) {
        self.problems
            .push(problem_at(origin, "error", message).lsp_covered());
    }

    fn expand_text(
        &mut self,
        text: &str,
        file: Option<&Path>,
        via_root_line: Option<u32>,
        is_root: bool,
    ) {
        let parsed = directives::parse(text);
        let mut directives_by_line: HashMap<u32, Vec<Directive>> = HashMap::new();
        for entry in parsed.directives {
            directives_by_line
                .entry(entry.line)
                .or_default()
                .push(entry.directive);
        }
        let mut errors_by_line: HashMap<u32, Vec<String>> = HashMap::new();
        for error in parsed.errors {
            errors_by_line
                .entry(error.line)
                .or_default()
                .push(error.message);
        }

        let file_path = file.map(normalize_path);
        for (index, raw_line) in text.split('\n').enumerate() {
            let line_number = index as u32 + 1;
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let origin = LineOrigin {
                origin: if is_root {
                    Origin::Root(index as u32)
                } else {
                    Origin::Included {
                        path: file_path.clone().unwrap_or_default(),
                        line: index as u32,
                        via_root_line: via_root_line.unwrap_or(0),
                    }
                },
                length: line.chars().count() as u32,
            };

            if let Some(errors) = errors_by_line.get(&line_number) {
                let is_include = line.trim_start().starts_with("#include");
                for message in errors {
                    if is_include {
                        self.include_problem(&origin, message.clone());
                    } else {
                        self.problem(&origin, "error", message.clone());
                    }
                }
                continue;
            }
            if let Some(directives) = directives_by_line.get(&line_number) {
                for directive in directives {
                    self.apply(directive, &origin, file, line_number, via_root_line, is_root);
                }
                continue;
            }

            let trimmed = line.trim();
            if trimmed.starts_with("#version") {
                continue;
            }
            if trimmed.starts_with("precision ") && trimmed.ends_with(';') {
                continue;
            }
            self.lines.push((line.to_owned(), Some(origin)));
        }
    }

    fn apply(
        &mut self,
        directive: &Directive,
        origin: &LineOrigin,
        file: Option<&Path>,
        line_number: u32,
        via_root_line: Option<u32>,
        is_root: bool,
    ) {
        match directive {
            Directive::Include(path) => {
                let Some(resolved) = resolve_path(file, path) else {
                    self.include_problem(
                        origin,
                        format!("cannot resolve #include \"{path}\" without a document path"),
                    );
                    return;
                };
                self.included.push(resolved.clone());
                if self.stack.contains(&resolved) {
                    self.include_problem(origin, format!("include cycle: \"{path}\""));
                    return;
                }
                let Some(text) = self.resolver.read(&resolved) else {
                    self.include_problem(origin, format!("could not open include file \"{path}\""));
                    return;
                };
                if self.stack.len() >= MAX_INCLUDE_DEPTH {
                    self.include_problem(origin, "include nesting is too deep".to_owned());
                    return;
                }
                let root_line = if is_root {
                    line_number - 1
                } else {
                    via_root_line.unwrap_or(line_number - 1)
                };
                self.stack.push(resolved.clone());
                self.expand_text(&text, Some(&resolved), Some(root_line), false);
                self.stack.pop();
            }
            Directive::Channel { index, path } => {
                let stripped = path
                    .strip_prefix("file://")
                    .or_else(|| path.strip_prefix("buf://"))
                    .unwrap_or(path);
                let source = if stripped == "self" {
                    Some(ChannelSource::SelfFeedback)
                } else if path.starts_with("http://") || path.starts_with("https://") {
                    self.problem(
                        origin,
                        "warning",
                        format!("remote channel textures are not supported: \"{path}\""),
                    );
                    None
                } else if let Some(resolved) = resolve_path(file, path) {
                    Some(ChannelSource::File(resolved))
                } else {
                    self.problem(
                        origin,
                        "error",
                        format!("cannot resolve #iChannel{index} \"{path}\" without a document path"),
                    );
                    None
                };
                if let Some(source) = source {
                    self.channels[*index] = Some(ChannelDecl {
                        source,
                        origin: origin.clone(),
                    });
                }
            }
            Directive::ChannelSetting {
                index,
                setting,
                value,
            } => {
                let settings = &mut self.settings[*index];
                match setting {
                    ChannelSetting::MagFilter => settings.mag = Filter::parse(value),
                    ChannelSetting::MinFilter => settings.min = Filter::parse(value),
                    ChannelSetting::WrapMode => settings.wrap = Wrap::parse(value),
                    ChannelSetting::Type => settings.ty = TexType::parse(value),
                }
            }
            Directive::Uniform(uniform) => {
                if self
                    .uniforms
                    .iter()
                    .any(|existing| existing.name == uniform.name)
                {
                    self.problem(
                        origin,
                        "error",
                        format!("duplicate #iUniform \"{}\"", uniform.name),
                    );
                    return;
                }
                let mut uniform = uniform.clone();
                uniform.line = line_number;
                self.uniforms.push(uniform);
            }
            Directive::Vertex(path) => {
                let stripped = path
                    .strip_prefix("file://")
                    .or_else(|| path.strip_prefix("buf://"))
                    .unwrap_or(path);
                if stripped == "default" {
                    self.vertex = None;
                    self.vertex_origin = None;
                    return;
                }
                match resolve_path(file, path) {
                    Some(resolved) => {
                        self.vertex = Some(resolved);
                        self.vertex_origin = Some(origin.clone());
                    }
                    None => {
                        self.problem(
                            origin,
                            "error",
                            format!("cannot resolve #iVertex \"{path}\" without a document path"),
                        );
                    }
                }
            }
            Directive::Keyboard => {
                self.keyboard = true;
            }
            Directive::Unsupported(message) => {
                self.problem(origin, "warning", message.clone());
            }
            Directive::Ignored => {}
        }
    }
}

/// 解析并预处理一个文件。`origin_for_root_line(length, index) -> LineOrigin` 决定根文件行的来源。
pub fn expand(
    text: &str,
    path: Option<&Path>,
    resolver: &dyn FileResolver,
    as_root: bool,
) -> Preprocessed {
    let mut expander = Expander {
        resolver,
        lines: Vec::new(),
        channels: std::array::from_fn(|_| None),
        settings: [ChannelSettings::default(); CHANNELS],
        uniforms: Vec::new(),
        vertex: None,
        vertex_origin: None,
        keyboard: false,
        included: Vec::new(),
        problems: Vec::new(),
        stack: path.map(normalize_path).into_iter().collect(),
    };
    expander.expand_text(text, path, None, as_root);
    Preprocessed {
        lines: expander.lines,
        channels: expander.channels,
        channel_settings: expander.settings,
        uniforms: expander.uniforms,
        vertex: expander.vertex,
        vertex_origin: expander.vertex_origin,
        keyboard: expander.keyboard,
        included: expander.included,
        problems: expander.problems,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct MapResolver(HashMap<PathBuf, String>);

    impl FileResolver for MapResolver {
        fn read(&self, path: &Path) -> Option<String> {
            self.0.get(path).cloned()
        }
    }

    #[test]
    fn expands_includes_and_maps_origins() {
        let root = Path::new("/work/main.glsl");
        let mut files = HashMap::new();
        files.insert(
            PathBuf::from("/work/lib/common.glsl"),
            "#version 300 es\nfloat helper(float x) { return x * 2.0; }\n".to_owned(),
        );
        let resolver = MapResolver(files);
        let text = "// header\n#include \"lib/common.glsl\"\nvoid mainImage(out vec4 c, in vec2 p) {\n    c = vec4(helper(p.x));\n}\n";
        let pre = expand(text, Some(root), &resolver, true);
        assert!(pre.problems.is_empty(), "{:?}", pre.problems);
        assert_eq!(pre.included, vec![PathBuf::from("/work/lib/common.glsl")]);
        let body = pre.body();
        assert!(body.contains("float helper"));
        assert!(body.contains("void mainImage"));
        assert!(!body.contains("#include"));
        // helper 行来源是包含文件第 2 行；mainImage 行来源是根文件第 3 行（0 起始 2）。
        let helper_line = pre
            .lines
            .iter()
            .position(|(line, _)| line.contains("float helper"))
            .unwrap();
        match &pre.lines[helper_line].1.as_ref().unwrap().origin {
            Origin::Included { path, line, via_root_line } => {
                assert_eq!(path, &PathBuf::from("/work/lib/common.glsl"));
                assert_eq!(*line, 1);
                assert_eq!(*via_root_line, 1);
            }
            other => panic!("unexpected origin {other:?}"),
        }
        let main_line = pre
            .lines
            .iter()
            .position(|(line, _)| line.contains("void mainImage"))
            .unwrap();
        assert_eq!(pre.lines[main_line].1.as_ref().unwrap().origin, Origin::Root(2));
    }

    #[test]
    fn reports_missing_and_cyclic_includes() {
        let root = Path::new("/work/main.glsl");
        let mut files = HashMap::new();
        files.insert(
            PathBuf::from("/work/a.glsl"),
            "#include \"b.glsl\"\nfloat a();\n".to_owned(),
        );
        files.insert(
            PathBuf::from("/work/b.glsl"),
            "#include \"a.glsl\"\nfloat b();\n".to_owned(),
        );
        let resolver = MapResolver(files);
        let text = "#include \"missing.glsl\"\n#include \"a.glsl\"\n";
        let pre = expand(text, Some(root), &resolver, true);
        assert!(pre.problems.iter().any(|p| p.problem.severity == "error"));
        assert!(pre.problems.iter().any(|p| p.problem.message.contains("missing.glsl")));
        assert!(pre.problems.iter().any(|p| p.problem.message.contains("cycle")));
    }

    #[test]
    fn collects_channels_settings_uniforms_and_vertex() {
        let root = Path::new("/work/main.glsl");
        let resolver = MapResolver(HashMap::new());
        let text = "#iChannel0 \"self\"\n#iChannel1 \"tex.png\"\n#iChannel1::WrapMode \"Clamp\"\n#iChannel1::MinFilter \"LinearMipMapLinear\"\n#iChannel1::Type \"CubeMap\"\n#iChannel2 \"file://self\"\n#iVertex \"v.glsl\"\n#iUniform float gain = 0.5\n#StrictCompatibility\n#iKeyboard\nfloat x;\n";
        let pre = expand(text, Some(root), &resolver, true);
        assert!(pre.keyboard);
        assert!(!pre.problems.iter().any(|p| p.problem.message.contains("#iKeyboard")));
        assert!(!pre.problems.iter().any(|p| p.problem.severity == "error"));
        match &pre.channels[0].as_ref().unwrap().source {
            ChannelSource::SelfFeedback => {}
            other => panic!("unexpected {other:?}"),
        }
        match &pre.channels[2].as_ref().unwrap().source {
            ChannelSource::SelfFeedback => {}
            other => panic!("unexpected {other:?}"),
        }
        match &pre.channels[1].as_ref().unwrap().source {
            ChannelSource::File(path) => assert_eq!(path, &PathBuf::from("/work/tex.png")),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(pre.channel_settings[1].wrap, Some(Wrap::Clamp));
        assert_eq!(pre.channel_settings[1].min, Some(Filter::LinearMipmapLinear));
        assert_eq!(pre.channel_settings[1].ty, Some(TexType::CubeMap));
        assert_eq!(pre.vertex, Some(PathBuf::from("/work/v.glsl")));
        assert_eq!(pre.uniforms.len(), 1);
        assert_eq!(pre.uniforms[0].default, vec![0.5]);
        assert_eq!(pre.body().trim(), "float x;");
    }
}
