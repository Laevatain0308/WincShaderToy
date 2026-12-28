//! wgpu 离屏渲染：glslang → SPIR-V → 管线（缓存于 Scene）→ Rgba8Unorm 帧回读。
//!
//! 支持 4 个通道（纹理 / 其他 pass / self 反馈）、自定义顶点着色器与多 pass 拓扑。

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc;

use crate::diagnostics::{GlslIssue, parse_glslang_log};
use crate::directives::{Filter, Wrap};

pub const CHANNELS: usize = 4;
const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

const VS_WGSL: &str = r#"
@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(pos[vi], 0.0, 1.0);
}
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Fragment,
    Vertex,
}

#[derive(Debug, Clone)]
pub enum ProgramError {
    /// glslang 编译失败，带改写后源码中的行号。
    Glsl { stage: Stage, issues: Vec<GlslIssue> },
    /// SPIR-V 翻译或管线创建失败（naga/wgpu 消息）。
    Shader(String),
}

pub struct Program {
    pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    /// 该 pass 对应的 bind group 布局（CubeMap 通道的纹理视图维度不同）。
    bgl: wgpu::BindGroupLayout,
    /// 通道 CubeMap 位图，决定未绑定通道用 2D 还是 Cube 占位纹理。
    cube_mask: u8,
}

pub struct FrameUniforms {
    pub time: f32,
    pub delta: f32,
    pub frame: u32,
    pub mouse: [f32; 4],
    pub mouse_button: [f32; 2],
    pub date: [f32; 4],
}

#[derive(Debug, Clone, Copy)]
pub struct SamplerDesc {
    pub mag: Filter,
    pub min: Filter,
    pub wrap: Wrap,
}

#[derive(Clone)]
pub struct LoadedTexture {
    pub view: Rc<wgpu::TextureView>,
    pub width: u32,
    pub height: u32,
}

pub enum PassChannel {
    /// 未绑定的通道：1×1 白色占位纹理。
    None,
    /// 另一个 pass（或自身反馈）的输出纹理。
    Buffer {
        pass: usize,
        sampler: Rc<wgpu::Sampler>,
    },
    Image {
        texture: LoadedTexture,
        sampler: Rc<wgpu::Sampler>,
    },
}

pub struct ScenePass {
    pub program: Program,
    /// uniform 块模板（基础字段占位 + 自定义 uniform 默认值）。
    pub uniform_template: Vec<u8>,
    /// 块内 `ch_time[4]` 的偏移。
    pub ch_time_offset: u32,
    pub channels: [PassChannel; CHANNELS],
    /// 任一通道引用自身（ping-pong 反馈）。
    pub feedback: bool,
}

struct TargetTexture {
    texture: wgpu::Texture,
    view: Rc<wgpu::TextureView>,
}

struct PassTargets {
    feedback: bool,
    textures: Vec<TargetTexture>,
    /// 最近一次写完（或初始）的纹理下标；非反馈 pass 恒为 0。
    current: usize,
}

pub struct Scene {
    pub passes: Vec<ScenePass>,
    pub root: usize,
    /// 渲染顺序：依赖在前，根 pass 在后。
    pub order: Vec<usize>,
    targets: Vec<PassTargets>,
    target_size: Option<(u32, u32)>,
}

impl Scene {
    pub fn new(passes: Vec<ScenePass>, root: usize, order: Vec<usize>) -> Self {
        let targets = passes
            .iter()
            .map(|pass| PassTargets {
                feedback: pass.feedback,
                textures: Vec::new(),
                current: 0,
            })
            .collect();
        Self {
            passes,
            root,
            order,
            targets,
            target_size: None,
        }
    }

}

struct Readback {
    width: u32,
    height: u32,
    buffer: wgpu::Buffer,
}

struct LayoutEntry {
    bgl: wgpu::BindGroupLayout,
    layout: wgpu::PipelineLayout,
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// 按通道 CubeMap 位图（0..16）缓存的 bind group 布局与管线布局。
    layouts: Vec<LayoutEntry>,
    vs: wgpu::ShaderModule,
    _placeholder: wgpu::Texture,
    placeholder_view: Rc<wgpu::TextureView>,
    _cube_placeholder: wgpu::Texture,
    cube_placeholder_view: Rc<wgpu::TextureView>,
    keyboard_texture: wgpu::Texture,
    keyboard_view: Rc<wgpu::TextureView>,
    keyboard_sampler: Rc<wgpu::Sampler>,
    default_sampler: Rc<wgpu::Sampler>,
    readback: Option<Readback>,
    image_cache: HashMap<(std::path::PathBuf, bool, bool), Result<LoadedTexture, String>>,
}

impl Renderer {
    pub fn new() -> Result<Self, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(
            instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
        )
        .map_err(|error| format!("no GPU adapter: {error}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("winc-shadertoy"),
            ..Default::default()
        }))
        .map_err(|error| format!("no GPU device: {error}"))?;

        let mut layouts = Vec::with_capacity(16);
        for mask in 0..16u8 {
            let mut entries = Vec::new();
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            });
            for channel in 0..CHANNELS {
                let view_dimension = if mask & (1 << channel) != 0 {
                    wgpu::TextureViewDimension::Cube
                } else {
                    wgpu::TextureViewDimension::D2
                };
                entries.push(wgpu::BindGroupLayoutEntry {
                    binding: (channel + 1) as u32,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension,
                        multisampled: false,
                    },
                    count: None,
                });
            }
            for channel in 0..CHANNELS {
                entries.push(wgpu::BindGroupLayoutEntry {
                    binding: (channel + 5) as u32,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                });
            }
            // `#iKeyboard` 纹理（binding 9）与采样器（binding 10）。
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: 9,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            });
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: 10,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            });
            let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("shadertoy-bgl"),
                entries: &entries,
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("shadertoy-layout"),
                bind_group_layouts: &[Some(&bgl)],
                immediate_size: 0,
            });
            layouts.push(LayoutEntry { bgl, layout });
        }
        let vs = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shadertoy-vs"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(VS_WGSL)),
        });
        let placeholder = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadertoy-placeholder"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &placeholder,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[255, 255, 255, 255],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let placeholder_view = Rc::new(
            placeholder.create_view(&wgpu::TextureViewDescriptor::default()),
        );
        let cube_placeholder = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadertoy-cube-placeholder"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 6,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        for layer in 0..6u32 {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &cube_placeholder,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: layer,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                &[255, 255, 255, 255],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4),
                    rows_per_image: Some(1),
                },
                wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
        }
        let cube_placeholder_view = Rc::new(cube_placeholder.create_view(&wgpu::TextureViewDescriptor {
            label: Some("shadertoy-cube-placeholder-view"),
            dimension: Some(wgpu::TextureViewDimension::Cube),
            array_layer_count: Some(6),
            ..Default::default()
        }));
        // 键盘纹理：256 键 × 4 行（按住 / 按下 / 切换 / 松开），最近邻采样。
        let keyboard_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadertoy-keyboard"),
            size: wgpu::Extent3d {
                width: 256,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let keyboard_view = Rc::new(keyboard_texture.create_view(&wgpu::TextureViewDescriptor::default()));
        let keyboard_sampler = Rc::new(device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadertoy-keyboard-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        }));
        let default_sampler = Rc::new(device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadertoy-sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        }));
        Ok(Self {
            device,
            queue,
            layouts,
            vs,
            _placeholder: placeholder,
            placeholder_view,
            _cube_placeholder: cube_placeholder,
            cube_placeholder_view,
            keyboard_texture,
            keyboard_view,
            keyboard_sampler,
            default_sampler,
            readback: None,
            image_cache: HashMap::new(),
        })
    }

    /// 上传 `#iKeyboard` 状态（4 行 × 256 键，每格 0 或 255）。
    pub fn update_keyboard(&self, rows: &[[u8; 256]; 4]) {
        let mut data = vec![0u8; 256 * 4 * 4];
        for (y, row) in rows.iter().enumerate() {
            for (x, &value) in row.iter().enumerate() {
                let offset = (y * 256 + x) * 4;
                data[offset] = value;
                data[offset + 1] = value;
                data[offset + 2] = value;
                data[offset + 3] = 255;
            }
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.keyboard_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256 * 4),
                rows_per_image: Some(4),
            },
            wgpu::Extent3d {
                width: 256,
                height: 4,
                depth_or_array_layers: 1,
            },
        );
    }

    pub fn create_sampler(&self, desc: SamplerDesc) -> Rc<wgpu::Sampler> {
        let address = match desc.wrap {
            Wrap::Clamp => wgpu::AddressMode::ClampToEdge,
            Wrap::Repeat => wgpu::AddressMode::Repeat,
            Wrap::Mirror => wgpu::AddressMode::MirrorRepeat,
        };
        let nearest = |filter: Filter| match filter {
            Filter::Nearest => wgpu::FilterMode::Nearest,
            _ => wgpu::FilterMode::Linear,
        };
        let mipmap = match desc.min {
            Filter::LinearMipmapLinear | Filter::NearestMipmapLinear => {
                wgpu::MipmapFilterMode::Linear
            }
            _ => wgpu::MipmapFilterMode::Nearest,
        };
        Rc::new(self.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadertoy-channel-sampler"),
            address_mode_u: address,
            address_mode_v: address,
            address_mode_w: address,
            mag_filter: nearest(desc.mag),
            min_filter: nearest(desc.min),
            mipmap_filter: mipmap,
            ..Default::default()
        }))
    }

    /// 加载图片为 RGBA8 纹理（上下翻转以匹配 ShaderToy 的 uv 原点），按需生成 mip 链。
    pub fn load_image(&mut self, path: &Path, min: Filter) -> Result<LoadedTexture, String> {
        let key = (path.to_path_buf(), min.uses_mipmaps(), false);
        if let Some(cached) = self.image_cache.get(&key) {
            return cached.clone();
        }
        let result = self.decode_image(path, min);
        self.image_cache.insert(key, result.clone());
        result
    }

    /// 加载 CubeMap：路径含单个 `{}` 占位，依次尝试 `e/w/u/d/n/s`、`east/west/up/down/north/south`、
    /// `px/nx/py/ny/pz/nz`、`posx/negx/posy/negy/posz/negz` 六面文件。
    /// 面按 +X、-X、+Y、-Y、+Z、-Z 的顺序写入 6 层纹理。
    pub fn load_cubemap(&mut self, pattern: &Path, min: Filter) -> Result<LoadedTexture, String> {
        let key = (pattern.to_path_buf(), min.uses_mipmaps(), true);
        if let Some(cached) = self.image_cache.get(&key) {
            return cached.clone();
        }
        let result = self.decode_cubemap(pattern, min);
        self.image_cache.insert(key, result.clone());
        result
    }

    fn decode_cubemap(&self, pattern: &Path, min: Filter) -> Result<LoadedTexture, String> {
        let faces = cubemap_faces(pattern).ok_or_else(|| {
            format!(
                "could not find all cubemap face files for \"{}\"",
                pattern.display()
            )
        })?;
        let mut decoded = Vec::with_capacity(6);
        for face in &faces {
            decoded.push(decode_rgba(face)?);
        }
        let (width, height) = (decoded[0].0, decoded[0].1);
        if decoded
            .iter()
            .any(|(w, h, _)| *w != width || *h != height)
        {
            return Err("cubemap faces have different sizes".to_owned());
        }
        let levels = mip_level_count(width, height, min.uses_mipmaps());
        let chains: Vec<Vec<(u32, u32, Vec<u8>)>> = decoded
            .into_iter()
            .map(|(w, h, pixels)| mip_chain(w, h, pixels, levels))
            .collect();
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadertoy-cubemap"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 6,
            },
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        for (layer, chain) in chains.iter().enumerate() {
            for (level, (w, h, data)) in chain.iter().enumerate() {
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: level as u32,
                        origin: wgpu::Origin3d {
                            x: 0,
                            y: 0,
                            z: layer as u32,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    data,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(w * 4),
                        rows_per_image: Some(*h),
                    },
                    wgpu::Extent3d {
                        width: *w,
                        height: *h,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        let view = Rc::new(texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("shadertoy-cubemap-view"),
            dimension: Some(wgpu::TextureViewDimension::Cube),
            array_layer_count: Some(6),
            ..Default::default()
        }));
        Ok(LoadedTexture {
            view,
            width,
            height,
        })
    }

    fn decode_image(&self, path: &Path, min: Filter) -> Result<LoadedTexture, String> {
        let (width, height, flipped) = decode_rgba(path)?;
        let levels = mip_level_count(width, height, min.uses_mipmaps());
        let mips = mip_chain(width, height, flipped, levels);
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadertoy-image"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: mips.len() as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        for (level, (w, h, data)) in mips.iter().enumerate() {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: level as u32,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w * 4),
                    rows_per_image: Some(*h),
                },
                wgpu::Extent3d {
                    width: *w,
                    height: *h,
                    depth_or_array_layers: 1,
                },
            );
        }
        let view = Rc::new(texture.create_view(&wgpu::TextureViewDescriptor::default()));
        Ok(LoadedTexture {
            view,
            width,
            height,
        })
    }

    /// 编译片段（与可选的自定义顶点）源码建管线与 uniform 缓冲。时间与管线创建耗时由调用方记录。
    pub fn build_program(
        &self,
        fragment_source: &str,
        vertex_source: Option<&str>,
        uniform_size: u32,
        cube_mask: u8,
    ) -> Result<Program, ProgramError> {
        let frag_spirv = compile_spirv(Stage::Fragment, fragment_source)?;
        let vertex_module = match vertex_source {
            Some(source) => {
                let spirv = compile_spirv(Stage::Vertex, source)?;
                Some(self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("shadertoy-custom-vs"),
                    source: wgpu::ShaderSource::SpirV(Cow::Owned(spirv)),
                }))
            }
            None => None,
        };
        let device = &self.device;
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let frag = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shadertoy-frag"),
            source: wgpu::ShaderSource::SpirV(Cow::Owned(frag_spirv)),
        });
        let vertex_module = vertex_module.as_ref().unwrap_or(&self.vs);
        let vertex_entry = if vertex_source.is_some() { "main" } else { "vs" };
        let layout_entry = &self.layouts[(cube_mask & 0x0f) as usize];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadertoy-pipeline"),
            layout: Some(&layout_entry.layout),
            vertex: wgpu::VertexState {
                module: vertex_module,
                entry_point: Some(vertex_entry),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &frag,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: TARGET_FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let scope_error = pollster::block_on(scope.pop());
        let info = pollster::block_on(frag.get_compilation_info());
        let messages: Vec<String> = info
            .messages
            .iter()
            .map(|message| format!("{:?}: {}", message.message_type, message.message))
            .collect();
        if let Some(error) = scope_error {
            return Err(ProgramError::Shader(format!(
                "{error}\n{}",
                messages.join("\n")
            )));
        }
        if info
            .messages
            .iter()
            .any(|message| message.message_type == wgpu::CompilationMessageType::Error)
        {
            return Err(ProgramError::Shader(messages.join("\n")));
        }
        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shadertoy-uniforms"),
            size: u64::from(uniform_size.max(16)),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Ok(Program {
            pipeline,
            uniform_buffer,
            bgl: layout_entry.bgl.clone(),
            cube_mask,
        })
    }

    fn ensure_targets(&mut self, scene: &mut Scene, width: u32, height: u32) {
        if scene.target_size == Some((width, height)) {
            return;
        }
        let feedbacks: Vec<bool> = scene.passes.iter().map(|pass| pass.feedback).collect();
        for (index, feedback) in feedbacks.into_iter().enumerate() {
            let count = if feedback { 2 } else { 1 };
            let mut textures = Vec::with_capacity(count);
            for _ in 0..count {
                let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("shadertoy-pass-target"),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: TARGET_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                });
                let view = Rc::new(texture.create_view(&wgpu::TextureViewDescriptor::default()));
                textures.push(TargetTexture { texture, view });
            }
            // 清成透明的黑色，保证反馈首帧与初始纹理的确定值。
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("shadertoy-clear-targets"),
                });
            for target in &textures {
                let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("shadertoy-clear"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            }
            self.queue.submit(Some(encoder.finish()));
            scene.targets[index] = PassTargets {
                feedback,
                textures,
                current: 0,
            };
        }
        scene.target_size = Some((width, height));
    }

    /// 渲染整个场景，返回紧排的 RGBA 像素（`width * height * 4` 字节，行 0 为画面顶部）。
    pub fn render_scene(
        &mut self,
        scene: &mut Scene,
        width: u32,
        height: u32,
        frame: &FrameUniforms,
    ) -> Result<Vec<u8>, String> {
        let width = width.max(1);
        let height = height.max(1);
        self.ensure_targets(scene, width, height);

        let order = scene.order.clone();
        for &pass_id in &order {
            let feedback = scene.targets[pass_id].feedback;
            let read_index = scene.targets[pass_id].current;
            let write_index = if feedback { 1 - read_index } else { 0 };

            // 收集该 pass 四个通道的纹理视图与采样器。
            let pass = &scene.passes[pass_id];
            let mut channel_resolutions = [[0.0f32; 3]; CHANNELS];
            let bind_group = {
                let mut texture_refs: Vec<&wgpu::TextureView> = Vec::with_capacity(CHANNELS);
                let mut sampler_refs: Vec<&wgpu::Sampler> = Vec::with_capacity(CHANNELS);
                for channel in 0..CHANNELS {
                    match &pass.channels[channel] {
                        PassChannel::None => {
                            let placeholder = if pass.program.cube_mask & (1 << channel) != 0 {
                                &self.cube_placeholder_view
                            } else {
                                &self.placeholder_view
                            };
                            texture_refs.push(placeholder);
                            sampler_refs.push(&self.default_sampler);
                        }
                        PassChannel::Buffer { pass: dep, sampler } => {
                            let dep_targets = &scene.targets[*dep];
                            let index = if *dep == pass_id {
                                read_index
                            } else {
                                dep_targets.current
                            };
                            texture_refs.push(&dep_targets.textures[index].view);
                            sampler_refs.push(sampler);
                            channel_resolutions[channel] =
                                [width as f32, height as f32, 1.0];
                        }
                        PassChannel::Image { texture, sampler } => {
                            texture_refs.push(&texture.view);
                            sampler_refs.push(sampler);
                            channel_resolutions[channel] = [
                                texture.width as f32,
                                texture.height as f32,
                                1.0,
                            ];
                        }
                    }
                }
                let mut entries = vec![wgpu::BindGroupEntry {
                    binding: 0,
                    resource: pass.program.uniform_buffer.as_entire_binding(),
                }];
                for (channel, view) in texture_refs.iter().enumerate() {
                    entries.push(wgpu::BindGroupEntry {
                        binding: (channel + 1) as u32,
                        resource: wgpu::BindingResource::TextureView(view),
                    });
                }
                for (channel, sampler) in sampler_refs.iter().enumerate() {
                    entries.push(wgpu::BindGroupEntry {
                        binding: (channel + 5) as u32,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    });
                }
                entries.push(wgpu::BindGroupEntry {
                    binding: 9,
                    resource: wgpu::BindingResource::TextureView(&self.keyboard_view),
                });
                entries.push(wgpu::BindGroupEntry {
                    binding: 10,
                    resource: wgpu::BindingResource::Sampler(&self.keyboard_sampler),
                });
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("shadertoy-pass-bind"),
                    layout: &pass.program.bgl,
                    entries: &entries,
                })
            };

            // 填充并上传 uniform 块。
            let mut uniforms = pass.uniform_template.clone();
            patch_uniforms(
                &mut uniforms,
                width,
                height,
                frame,
                &channel_resolutions,
                pass.ch_time_offset,
            );
            self.queue
                .write_buffer(&pass.program.uniform_buffer, 0, &uniforms);

            let write_view = scene.targets[pass_id].textures[write_index]
                .view
                .clone();
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("shadertoy-pass"),
                });
            {
                let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("shadertoy-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &write_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                render_pass.set_pipeline(&scene.passes[pass_id].program.pipeline);
                render_pass.set_bind_group(0, &bind_group, &[]);
                render_pass.draw(0..3, 0..1);
            }
            self.queue.submit(Some(encoder.finish()));
            drop(bind_group);

            if feedback {
                let targets = &mut scene.targets[pass_id];
                targets.current = write_index;
            }
        }

        // 根 pass 的输出回读。
        let root = scene.root;
        let root_index = scene.targets[root].current;
        let bytes_per_row = (width * 4).div_ceil(256) * 256;
        let need_readback = self.readback.as_ref().is_none_or(|readback| {
            readback.width != width || readback.height != height
        });
        if need_readback {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("shadertoy-readback"),
                size: u64::from(bytes_per_row) * u64::from(height),
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.readback = Some(Readback {
                width,
                height,
                buffer,
            });
        }
        let readback = self.readback.as_ref().expect("readback");
        let root_texture = &scene.targets[root].textures[root_index].texture;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("shadertoy-copy"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: root_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));

        let (tx, rx) = mpsc::channel();
        readback
            .buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()
            .map_err(|_| "map channel closed".to_owned())?
            .map_err(|error| format!("map failed: {error}"))?;

        let row_bytes = (width * 4) as usize;
        let mapped = readback
            .buffer
            .slice(..)
            .get_mapped_range()
            .map_err(|error| format!("map range: {error}"))?;
        let mut pixels = Vec::with_capacity(row_bytes * height as usize);
        // 上下翻转：渲染目标行 0 是 ShaderToy 的底部（fragCoord.y = 0），输出行 0 是画面顶部。
        for row in 0..height as usize {
            let source_row = height as usize - 1 - row;
            let start = source_row * bytes_per_row as usize;
            pixels.extend_from_slice(&mapped[start..start + row_bytes]);
        }
        drop(mapped);
        readback.buffer.unmap();
        Ok(pixels)
    }
}

/// CubeMap 路径模式是否含恰好一个 `{}` 占位符。
pub fn has_cubemap_wildcard(pattern: &Path) -> bool {
    pattern.to_string_lossy().matches("{}").count() == 1
}

const CUBEMAP_PREFIXES: [[&str; 6]; 4] = [
    ["e", "w", "u", "d", "n", "s"],
    ["east", "west", "up", "down", "north", "south"],
    ["px", "nx", "py", "ny", "pz", "nz"],
    ["posx", "negx", "posy", "negy", "posz", "negz"],
];

/// 按前缀方案找到六面文件：+X、-X、+Y、-Y、+Z、-Z。
fn cubemap_faces(pattern: &Path) -> Option<[std::path::PathBuf; 6]> {
    if !has_cubemap_wildcard(pattern) {
        return None;
    }
    let text = pattern.to_string_lossy();
    for prefixes in CUBEMAP_PREFIXES {
        let mut faces: Vec<std::path::PathBuf> = Vec::with_capacity(6);
        for prefix in prefixes {
            let candidate = std::path::PathBuf::from(text.replace("{}", prefix));
            if !candidate.is_file() {
                break;
            }
            faces.push(candidate);
        }
        if faces.len() == 6 {
            return faces.try_into().ok();
        }
    }
    None
}

/// 解码图片为 RGBA8，并翻转行序：纹理第 0 行 = 图片底部（ShaderToy/GL 的 v=0）。
fn decode_rgba(path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
    let bytes = std::fs::read(path).map_err(|error| format!("{error}"))?;
    let decoded = image::load_from_memory(&bytes).map_err(|error| format!("{error}"))?;
    let rgba = decoded.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return Err("image is empty".to_owned());
    }
    let source = rgba.into_raw();
    let row_bytes = width as usize * 4;
    let mut flipped = vec![0u8; source.len()];
    for row in 0..height as usize {
        let src = &source[row * row_bytes..(row + 1) * row_bytes];
        let dst_row = height as usize - 1 - row;
        flipped[dst_row * row_bytes..(dst_row + 1) * row_bytes].copy_from_slice(src);
    }
    Ok((width, height, flipped))
}

fn mip_level_count(width: u32, height: u32, mipmaps: bool) -> u32 {
    if mipmaps {
        (u32::BITS - width.max(height).leading_zeros()).max(1)
    } else {
        1
    }
}

fn mip_chain(width: u32, height: u32, pixels: Vec<u8>, levels: u32) -> Vec<(u32, u32, Vec<u8>)> {
    let mut mips: Vec<(u32, u32, Vec<u8>)> = Vec::with_capacity(levels as usize);
    mips.push((width, height, pixels));
    for _ in 1..levels {
        let (prev_w, prev_h, prev) = mips.last().unwrap();
        let (w, h) = ((prev_w + 1) / 2, (prev_h + 1) / 2);
        let mut next = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let sample = |sx: u32, sy: u32| -> [u32; 4] {
                    let sx = sx.min(prev_w - 1);
                    let sy = sy.min(prev_h - 1);
                    let offset = ((sy * prev_w + sx) * 4) as usize;
                    [
                        prev[offset] as u32,
                        prev[offset + 1] as u32,
                        prev[offset + 2] as u32,
                        prev[offset + 3] as u32,
                    ]
                };
                let a = sample(x * 2, y * 2);
                let b = sample(x * 2 + 1, y * 2);
                let c = sample(x * 2, y * 2 + 1);
                let d = sample(x * 2 + 1, y * 2 + 1);
                let offset = ((y * w + x) * 4) as usize;
                for channel in 0..4 {
                    next[offset + channel] =
                        ((a[channel] + b[channel] + c[channel] + d[channel] + 2) / 4) as u8;
                }
            }
        }
        mips.push((w, h, next));
    }
    mips
}

fn patch_uniforms(
    bytes: &mut [u8],
    width: u32,
    height: u32,
    frame: &FrameUniforms,
    channel_resolutions: &[[f32; 3]; CHANNELS],
    ch_time_offset: u32,
) {
    use crate::transform::*;
    let put = |bytes: &mut [u8], offset: u32, index: usize, value: f32| {
        let start = offset as usize + index * 4;
        bytes[start..start + 4].copy_from_slice(&value.to_le_bytes());
    };
    let base = [
        (RES_OFFSET, [width as f32, height as f32, 1.0, 0.0]),
        (
            TIME_OFFSET,
            [frame.time, frame.delta, frame.frame as f32, 0.0],
        ),
        (MOUSE_OFFSET, frame.mouse),
        (DATE_OFFSET, frame.date),
    ];
    if bytes.len() < CUSTOM_OFFSET as usize {
        return;
    }
    for (offset, values) in base {
        for (index, value) in values.into_iter().enumerate() {
            put(bytes, offset, index, value);
        }
    }
    for (index, value) in frame.mouse_button.into_iter().enumerate() {
        put(bytes, MOUSE_BUTTON_OFFSET, index, value);
    }
    for (channel, resolution) in channel_resolutions.iter().enumerate() {
        for (component, value) in resolution.iter().enumerate() {
            put(bytes, CH_RES_OFFSET + channel as u32 * 16, component, *value);
        }
        let time = if resolution[0] > 0.0 || resolution[1] > 0.0 {
            frame.time
        } else {
            0.0
        };
        put(bytes, ch_time_offset + channel as u32 * 16, 0, time);
    }
}

fn compile_spirv(stage: Stage, source: &str) -> Result<Vec<u32>, ProgramError> {
    let compiler = glslang::Compiler::acquire()
        .ok_or_else(|| ProgramError::Shader("glslang initialization failed".to_owned()))?;
    let src = glslang::ShaderSource::from(source.to_owned());
    let options = glslang::CompilerOptions::default();
    let fail = |error: String| {
        let issues = parse_glslang_log(&error);
        if issues.is_empty() {
            ProgramError::Glsl {
                stage,
                issues: vec![GlslIssue {
                    line: 1,
                    is_error: true,
                    message: error,
                }],
            }
        } else {
            ProgramError::Glsl { stage, issues }
        }
    };
    let glslang_stage = match stage {
        Stage::Fragment => glslang::ShaderStage::Fragment,
        Stage::Vertex => glslang::ShaderStage::Vertex,
    };
    let input = glslang::ShaderInput::new(
        &src,
        glslang_stage,
        &options,
        None::<&[(&str, Option<&str>)]>,
        None,
    )
    .map_err(|error| fail(error.to_string()))?;
    let shader = glslang::Shader::new(compiler, input)
        .parse()
        .map_err(|error| fail(error.to_string()))?;
    shader.compile().map_err(|error| fail(error.to_string()))
}

