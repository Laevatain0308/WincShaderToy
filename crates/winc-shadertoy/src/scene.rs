//! 从根文档构建多 pass 场景：解析指令与包含文件、递归发现缓冲区 pass、编译管线与纹理。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::diagnostics::{LineOrigin, LocatedProblem, Origin, Problem, map_issues, single_problem};
use crate::directives::{Filter, TexType, Wrap};
use crate::log::log;
use crate::preprocess::{self, ChannelSettings, ChannelSource, FileResolver};
use crate::render::{
    self, CHANNELS, FrameUniforms, PassChannel, ProgramError, Renderer, SamplerDesc, Scene,
    ScenePass, Stage,
};
use crate::transform::{self, Features, Prepared};

#[derive(Default)]
struct Problems {
    by_file: BTreeMap<PathBuf, Vec<Problem>>,
    unattached: Vec<Problem>,
    has_error: bool,
}

impl Problems {
    fn push_located(&mut self, owner: Option<&Path>, located: LocatedProblem) {
        if located.problem.severity == "error" {
            self.has_error = true;
        }
        let path = match &located.origin {
            Origin::Root(_) => owner.map(Path::to_path_buf),
            Origin::Included { path, .. } => Some(path.clone()),
        };
        match path {
            Some(path) => self
                .by_file
                .entry(path)
                .or_default()
                .push(located.problem),
            None => self.unattached.push(located.problem),
        }
    }

    fn push_at_owner(&mut self, owner: Option<&Path>, problem: Problem) {
        if problem.severity == "error" {
            self.has_error = true;
        }
        match owner {
            Some(path) => self
                .by_file
                .entry(path.to_path_buf())
                .or_default()
                .push(problem),
            None => self.unattached.push(problem),
        }
    }
}

#[derive(Clone)]
enum ChannelSpec {
    None,
    SelfFeedback,
    Buffer { pass: usize },
    Image { path: PathBuf },
    CubeMap { pattern: PathBuf },
}

struct PassPlan {
    owner: Option<PathBuf>,
    fragment: Prepared,
    vertex: Option<(PathBuf, Prepared)>,
    features: Features,
    channels: [ChannelSpec; CHANNELS],
    settings: [ChannelSettings; CHANNELS],
    origins: [Option<LineOrigin>; CHANNELS],
    feedback: bool,
}

struct Planner<'a> {
    resolver: &'a dyn FileResolver,
    plans: Vec<Option<PassPlan>>,
    keys: Vec<Option<PathBuf>>,
    by_key: HashMap<PathBuf, usize>,
    problems: Problems,
    stack: Vec<PathBuf>,
    references: Vec<PathBuf>,
}

impl<'a> Planner<'a> {
    fn discover(&mut self, text: &str, key: Option<PathBuf>, is_root: bool) -> usize {
        let index = self.plans.len();
        self.plans.push(None);
        self.keys.push(key.clone());
        if let Some(path) = &key {
            self.by_key.insert(path.clone(), index);
        }

        let pre = preprocess::expand(text, key.as_deref(), self.resolver, true);
        let features = Features::from_pre(&pre);
        let owner = key.as_deref();
        if let Some(path) = &key {
            self.references.push(path.clone());
        }
        self.references.extend(pre.included.iter().cloned());
        if let Some(vertex) = &pre.vertex {
            self.references.push(vertex.clone());
        }
        for decl in pre.channels.iter().flatten() {
            if let ChannelSource::File(path) = &decl.source {
                self.references.push(path.clone());
            }
        }
        // 根文档与打开在编辑器里的缓冲区/顶点文件由语言服务器提供静态诊断。
        let lsp_covers_pass = is_root
            || key
                .as_ref()
                .is_some_and(|path| self.resolver.is_open(path));
        for located in &pre.problems {
            if lsp_covers_pass && located.lsp_covered {
                continue;
            }
            self.problems.push_located(owner, located.clone());
        }

        // 先预处理顶点着色器文件，再统一给 varying 分配 location。
        let mut vertex_source: Option<(PathBuf, crate::preprocess::Preprocessed)> = None;
        if let Some(vertex_path) = &pre.vertex {
            match self.resolver.read(vertex_path) {
                None => {
                    let mut problem = single_problem(&format!(
                        "could not open vertex shader \"{}\"",
                        vertex_path.display()
                    ));
                    if let Some(origin) = &pre.vertex_origin {
                        let line = match origin.origin {
                            Origin::Root(line) | Origin::Included { line, .. } => line + 1,
                        };
                        problem.line = line;
                        problem.end_line = line;
                        problem.end_column = origin.length + 1;
                    }
                    self.problems.push_at_owner(owner, problem);
                }
                Some(vertex_text) => {
                    let vertex_pre = preprocess::expand(
                        &vertex_text,
                        Some(vertex_path),
                        self.resolver,
                        true,
                    );
                    let vertex_covered = self.resolver.is_open(vertex_path);
                    for located in &vertex_pre.problems {
                        if vertex_covered && located.lsp_covered {
                            continue;
                        }
                        self.problems
                            .push_located(Some(vertex_path), located.clone());
                    }
                    vertex_source = Some((vertex_path.clone(), vertex_pre));
                }
            }
        }
        let locations = transform::varying_locations(
            vertex_source.as_ref().map(|(_, pre)| pre),
            &pre,
        );
        let fragment = match transform::prepare_fragment(&pre, &locations) {
            Ok(prepared) => prepared,
            Err(error) => {
                self.problems
                    .push_at_owner(owner, single_problem(&error.message));
                Prepared {
                    source: "void main() {}\n".to_owned(),
                    line_map: Vec::new(),
                    uniform_defaults: vec![0u8; 256],
                    uniform_size: 256,
                    ch_time_offset: 192,
                }
            }
        };
        let vertex = vertex_source.map(|(vertex_path, vertex_pre)| {
            let prepared = transform::prepare_vertex(
                &vertex_pre,
                &pre.uniforms,
                &fragment.uniform_defaults,
                fragment.uniform_size,
                fragment.ch_time_offset,
                &locations,
                features,
            );
            (vertex_path, prepared)
        });

        let mut channels: [ChannelSpec; CHANNELS] = std::array::from_fn(|_| ChannelSpec::None);
        let mut origins: [Option<LineOrigin>; CHANNELS] = std::array::from_fn(|_| None);
        let settings = pre.channel_settings;
        let mut feedback = false;
        for channel in 0..CHANNELS {
            let Some(decl) = &pre.channels[channel] else {
                continue;
            };
            origins[channel] = Some(decl.origin.clone());
            if settings[channel].ty == Some(TexType::CubeMap) {
                match &decl.source {
                    ChannelSource::SelfFeedback => {
                        self.channel_error(
                            owner,
                            &decl.origin,
                            format!(
                                "CubeMap textures require a local path pattern with a single \"{{}}\" wildcard; #iChannel{channel} cannot use self feedback"
                            ),
                        );
                        continue;
                    }
                    ChannelSource::File(path)
                        if render::has_cubemap_wildcard(path) =>
                    {
                        channels[channel] = ChannelSpec::CubeMap {
                            pattern: path.clone(),
                        };
                        continue;
                    }
                    ChannelSource::File(path) => {
                        self.channel_error(
                            owner,
                            &decl.origin,
                            format!(
                                "CubeMap textures require a local path pattern with a single \"{{}}\" wildcard (got \"{}\")",
                                path.display()
                            ),
                        );
                        continue;
                    }
                }
            }
            match &decl.source {
                ChannelSource::SelfFeedback => {
                    channels[channel] = ChannelSpec::SelfFeedback;
                    feedback = true;
                }
                ChannelSource::File(path) => {
                    let is_image = path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| {
                            matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg")
                        });
                    if is_image {
                        channels[channel] = ChannelSpec::Image { path: path.clone() };
                        continue;
                    }
                    if self.keys[index].as_ref() == Some(path) {
                        channels[channel] = ChannelSpec::SelfFeedback;
                        feedback = true;
                        continue;
                    }
                    if self.stack.contains(path) {
                        let mut located = LocatedProblem::from_line_origin(
                            &decl.origin,
                            "error",
                            format!("buffer shader cycle: \"{}\"", path.display()),
                        );
                        located.origin = decl.origin.origin.clone();
                        self.problems.push_located(owner, located);
                        continue;
                    }
                    if let Some(&existing) = self.by_key.get(path) {
                        channels[channel] = ChannelSpec::Buffer { pass: existing };
                        continue;
                    }
                    match self.resolver.read(path) {
                        Some(buffer_text) => {
                            self.stack.push(path.clone());
                            let pass =
                                self.discover(&buffer_text, Some(path.clone()), false);
                            self.stack.pop();
                            channels[channel] = ChannelSpec::Buffer { pass };
                        }
                        None => {
                            let mut located = LocatedProblem::from_line_origin(
                                &decl.origin,
                                "error",
                                format!("could not open buffer shader \"{}\"", path.display()),
                            );
                            located.origin = decl.origin.origin.clone();
                            self.problems.push_located(owner, located);
                        }
                    }
                }
            }
        }

        self.plans[index] = Some(PassPlan {
            owner: key,
            fragment,
            vertex,
            features,
            channels,
            settings,
            origins,
            feedback,
        });
        index
    }

    fn channel_error(&mut self, owner: Option<&Path>, origin: &LineOrigin, message: String) {
        let mut located = LocatedProblem::from_line_origin(origin, "error", message);
        located.origin = origin.origin.clone();
        self.problems.push_located(owner, located);
    }
}

fn visit_order(
    index: usize,
    plans: &[Option<PassPlan>],
    state: &mut [u8],
    order: &mut Vec<usize>,
) {
    if state[index] != 0 {
        return;
    }
    state[index] = 1;
    if let Some(plan) = &plans[index] {
        for channel in &plan.channels {
            if let ChannelSpec::Buffer { pass } = channel
                && *pass != index
            {
                visit_order(*pass, plans, state, order);
            }
        }
    }
    state[index] = 2;
    order.push(index);
}

fn sampler_desc(settings: ChannelSettings, is_image: bool) -> SamplerDesc {
    SamplerDesc {
        mag: settings.mag.unwrap_or(Filter::Linear),
        min: settings.min.unwrap_or(Filter::Linear),
        wrap: settings
            .wrap
            .unwrap_or(if is_image { Wrap::Repeat } else { Wrap::Clamp }),
    }
}

/// 从 wgpu/naga 的多行错误链中取出一行可读的摘要。
fn shader_error_message(message: &str) -> String {
    let lines: Vec<&str> = message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if let Some(primary) = lines
        .iter()
        .find(|line| line.contains("Shader validation error:"))
    {
        if let Some(detail) = lines.iter().find_map(|line| line.strip_prefix("= ")) {
            return format!("{primary} ({detail})");
        }
        return (*primary).to_owned();
    }
    lines.first().copied().unwrap_or("shader error").to_owned()
}

fn texture_problem(problems: &mut Problems, plan: &PassPlan, channel: usize, message: String) {
    let problem = match &plan.origins[channel] {
        Some(origin) => {
            let line = match origin.origin {
                Origin::Root(line) | Origin::Included { line, .. } => line + 1,
            };
            Problem {
                line,
                end_line: line,
                column: 1,
                end_column: origin.length + 1,
                severity: "error",
                message,
            }
        }
        None => single_problem(&message),
    };
    problems.push_at_owner(plan.owner.as_deref(), problem);
}

pub struct BuiltScene {
    pub scene: Option<Scene>,
    /// 规范化绝对路径 → 该文件的问题（成功时也可能带警告）。
    pub problems: BTreeMap<PathBuf, Vec<Problem>>,
    /// 没有路径的根文档的问题（无法通过 `winc/setDiagnostics` 发送）。
    pub unattached: Vec<Problem>,
    /// 构建过程中引用到的文件（根文档、缓冲区、顶点、`#include`、纹理）。
    pub dependencies: Vec<PathBuf>,
}

/// 构建根文档的场景。任何错误都会使 `scene` 为 `None`（调用方保留上一份有效场景）。
pub fn build(
    root_text: &str,
    root_path: Option<&Path>,
    resolver: &dyn FileResolver,
    renderer: &mut Renderer,
) -> BuiltScene {
    let root_key = root_path.map(preprocess::normalize_path);
    let mut planner = Planner {
        resolver,
        plans: Vec::new(),
        keys: Vec::new(),
        by_key: HashMap::new(),
        problems: Problems::default(),
        stack: root_key.clone().into_iter().collect(),
        references: Vec::new(),
    };
    planner.discover(root_text, root_key, true);
    let plans = planner.plans;
    let mut problems = planner.problems;
    let mut dependencies = planner.references;
    dependencies.sort();
    dependencies.dedup();

    let mut state = vec![0u8; plans.len()];
    let mut order = Vec::new();
    visit_order(0, &plans, &mut state, &mut order);

    let mut compiled: Vec<Option<ScenePass>> = Vec::with_capacity(plans.len());
    for (index, plan) in plans.iter().enumerate() {
        let Some(plan) = plan else {
            compiled.push(None);
            continue;
        };
        let started = Instant::now();
        let program = match renderer.build_program(
            &plan.fragment.source,
            plan.vertex.as_ref().map(|(_, vertex)| vertex.source.as_str()),
            plan.fragment.uniform_size,
            plan.features.cube_mask,
        ) {
            Ok(program) => {
                log(&format!(
                    "compiled pass={index} file={:?} lines={} in {:.1} ms",
                    plan.owner,
                    plan.fragment.source.lines().count(),
                    started.elapsed().as_secs_f64() * 1000.0
                ));
                program
            }
            Err(ProgramError::Glsl { stage, issues }) => {
                // 语言服务器已校验当前打开文档的 GLSL 编译错误；只保留它覆盖不到的文件/阶段，
                // 避免同一错误在 Winc 的诊断/行内诊断里出现两次。
                match stage {
                    Stage::Fragment => {
                        let covered = index == 0
                            || plan
                                .owner
                                .as_ref()
                                .is_some_and(|path| resolver.is_open(path));
                        for located in map_issues(&issues, &plan.fragment) {
                            if covered && located.lsp_covered {
                                continue;
                            }
                            problems.push_located(plan.owner.as_deref(), located);
                        }
                    }
                    Stage::Vertex => {
                        if let Some((vertex_path, vertex_prepared)) = &plan.vertex {
                            let covered = resolver.is_open(vertex_path);
                            for located in map_issues(&issues, vertex_prepared) {
                                if covered && located.lsp_covered {
                                    continue;
                                }
                                problems.push_located(Some(vertex_path), located);
                            }
                        } else {
                            for located in map_issues(&issues, &plan.fragment) {
                                problems.push_located(plan.owner.as_deref(), located);
                            }
                        }
                    }
                }
                compiled.push(None);
                continue;
            }
            Err(ProgramError::Shader(message)) => {
                log(&format!("program error: {message}"));
                let message = shader_error_message(&message);
                problems.push_at_owner(plan.owner.as_deref(), single_problem(&message));
                compiled.push(None);
                continue;
            }
        };

        let mut error_loading = false;
        let mut channels: [PassChannel; CHANNELS] = std::array::from_fn(|_| PassChannel::None);
        for channel in 0..CHANNELS {
            let settings = plan.settings[channel];
            channels[channel] = match &plan.channels[channel] {
                ChannelSpec::None => PassChannel::None,
                ChannelSpec::SelfFeedback => PassChannel::Buffer {
                    pass: index,
                    sampler: renderer.create_sampler(sampler_desc(settings, false)),
                },
                ChannelSpec::Buffer { pass } => PassChannel::Buffer {
                    pass: *pass,
                    sampler: renderer.create_sampler(sampler_desc(settings, false)),
                },
                ChannelSpec::Image { path } => {
                    match renderer.load_image(path, settings.min.unwrap_or(Filter::Linear)) {
                        Ok(texture) => PassChannel::Image {
                            texture,
                            sampler: renderer.create_sampler(sampler_desc(settings, true)),
                        },
                        Err(error) => {
                            error_loading = true;
                            let message =
                                format!("failed to load texture \"{}\": {error}", path.display());
                            texture_problem(&mut problems, plan, channel, message);
                            PassChannel::None
                        }
                    }
                }
                ChannelSpec::CubeMap { pattern } => {
                    match renderer.load_cubemap(pattern, settings.min.unwrap_or(Filter::Linear)) {
                        Ok(texture) => PassChannel::Image {
                            texture,
                            sampler: renderer.create_sampler(sampler_desc(settings, true)),
                        },
                        Err(error) => {
                            error_loading = true;
                            let message = format!(
                                "failed to load cubemap \"{}\": {error}",
                                pattern.display()
                            );
                            texture_problem(&mut problems, plan, channel, message);
                            PassChannel::None
                        }
                    }
                }
            };
        }
        if error_loading {
            compiled.push(None);
            continue;
        }
        compiled.push(Some(ScenePass::new(
            program,
            plan.fragment.uniform_defaults.clone(),
            plan.fragment.ch_time_offset,
            channels,
            plan.feedback,
        )));
    }

    let scene = if problems.has_error || compiled.iter().any(Option::is_none) {
        None
    } else {
        let passes: Vec<ScenePass> = compiled.into_iter().flatten().collect();
        Some(Scene::new(passes, 0, order))
    };

    BuiltScene {
        scene,
        problems: problems.by_file,
        unattached: problems.unattached,
        dependencies,
    }
}

/// 构造单 pass 的帧 uniform（供 `--selftest` 使用）。
pub fn simple_frame(time: f32, delta: f32, frame: u32) -> FrameUniforms {
    FrameUniforms {
        time,
        delta,
        frame,
        mouse: [0.0; 4],
        mouse_button: [0.0; 2],
        date: [0.0; 4],
    }
}
