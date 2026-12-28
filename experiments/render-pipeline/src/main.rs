//! 实验 1：GLSL(ShaderToy 风格) → glslang → SPIR-V → wgpu 离屏渲染 → RGBA 帧。
//!
//! 对每个 shader：去掉/改写 #version，注入 ShaderToy uniform 的 std140 block，
//! 包一层 main（mainImage 风格），再用 glslang 编译成 SPIR-V，交给 wgpu 的
//! `ShaderSource::SpirV`（naga SPIR-V 前端）离屏渲染成 Rgba8Unorm 帧并回读。

use std::borrow::Cow;
use std::fs::{self, File};
use std::path::Path;
use std::sync::mpsc;
use std::time::Instant;

use serde_json::{Map, Value, json};

const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// ShaderToy uniform 统一放进一个 std140 uniform block（成员全是 vec4，偏移 0/16/32）。
const PREAMBLE: &str = r#"#version 450
layout(set = 0, binding = 0) uniform WstGlobals {
    vec4 res;
    vec4 time;
    vec4 mouse;
} wst_g;
#define iResolution (wst_g.res.xyz)
#define iTime (wst_g.time.x)
#define iTimeDelta (wst_g.time.y)
#define iFrame (int(wst_g.time.z))
#define iMouse (wst_g.mouse)
layout(location = 0) out vec4 wst_out;
#define gl_FragColor wst_out
layout(set = 0, binding = 1) uniform texture2D wst_ch0_tex;
layout(set = 0, binding = 2) uniform sampler wst_ch0_sampler;
#define texture2D texture
#define iChannel0 sampler2D(wst_ch0_tex, wst_ch0_sampler)
"#;

const WRAP: &str = r#"
void main() {
    vec4 wst_color = vec4(0.0, 0.0, 0.0, 1.0);
    mainImage(wst_color, gl_FragCoord.xy);
    wst_out = wst_color;
}
"#;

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

/// 把 ShaderToy 风格的源码改写成桌面 GLSL 450 可编译的片段着色器。
fn prepare(src: &str) -> Result<String, String> {
    let mut body = String::new();
    let mut removed_version = false;
    for line in src.lines() {
        let t = line.trim();
        if !removed_version && t.starts_with("#version") {
            removed_version = true;
            continue;
        }
        if t.starts_with("precision ") && t.ends_with(';') {
            continue;
        }
        body.push_str(line);
        body.push('\n');
    }
    let has_main = defines_main(&body);
    let has_main_image = body.contains("mainImage");
    if !has_main && !has_main_image {
        return Err("no entry point (main or mainImage)".to_owned());
    }
    let mut full = String::with_capacity(PREAMBLE.len() + body.len() + WRAP.len());
    full.push_str(PREAMBLE);
    full.push_str(&body);
    if !has_main {
        full.push_str(WRAP);
    }
    Ok(full)
}

fn compile_spirv(source: &str) -> Result<Vec<u32>, String> {
    let compiler = glslang::Compiler::acquire().ok_or("glslang initialization failed")?;
    let src = glslang::ShaderSource::from(source.to_owned());
    let options = glslang::CompilerOptions::default();
    let input = glslang::ShaderInput::new(
        &src,
        glslang::ShaderStage::Fragment,
        &options,
        None::<&[(&str, Option<&str>)]>,
        None,
    )
    .map_err(|e| format!("input: {e}"))?;
    let shader = glslang::Shader::new(compiler, input)
        .parse()
        .map_err(|e| format!("parse: {e}"))?;
    shader.compile().map_err(|e| format!("compile: {e}"))
}

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    layout: wgpu::PipelineLayout,
    bind_group: wgpu::BindGroup,
    vs: wgpu::ShaderModule,
    uniforms: wgpu::Buffer,
}

impl Gpu {
    fn new() -> Self {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(
            instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
        )
        .expect("no GPU adapter");
        let info = adapter.get_info();
        println!(
            "adapter: {} ({:?}, driver={} {})",
            info.name, info.backend, info.driver, info.driver_info
        );
        let features = adapter.features();
        println!(
            "features: FLOAT32_FILTERABLE={} FLOAT32_BLENDABLE={}",
            features.contains(wgpu::Features::FLOAT32_FILTERABLE),
            features.contains(wgpu::Features::FLOAT32_BLENDABLE)
        );
        for format in [
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureFormat::Rgba32Float,
        ] {
            let f = adapter.get_texture_format_features(format);
            println!(
                "format {:?}: render_attachment={} filterable={}",
                format,
                f.allowed_usages
                    .contains(wgpu::TextureUsages::RENDER_ATTACHMENT),
                f.flags
                    .contains(wgpu::TextureFormatFeatureFlags::FILTERABLE)
            );
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("wst-exp"),
            ..Default::default()
        }))
        .expect("device");

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let vs = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vs"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(VS_WGSL)),
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: 48,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear-repeat"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("channel0"),
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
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
        let mut pixels = Vec::with_capacity(64 * 64 * 4);
        for y in 0..64 {
            for x in 0..64 {
                let c = if ((x / 8) + (y / 8)) % 2 == 0 {
                    [255u8, 64, 64, 255]
                } else {
                    [32u8, 96, 255, 255]
                };
                pixels.extend_from_slice(&c);
            }
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(64 * 4),
                rows_per_image: Some(64),
            },
            wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
        );
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bind"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        Self {
            device,
            queue,
            layout,
            bind_group,
            vs,
            uniforms,
        }
    }

    fn pipeline(&self, words: &[u32]) -> Result<wgpu::RenderPipeline, String> {
        let device = &self.device;
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let frag = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("frag"),
            source: wgpu::ShaderSource::SpirV(Cow::Owned(words.to_vec())),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pipeline"),
            layout: Some(&self.layout),
            vertex: wgpu::VertexState {
                module: &self.vs,
                entry_point: Some("vs"),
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
            .map(|m| format!("{:?}: {}", m.message_type, m.message))
            .collect();
        if let Some(e) = scope_error {
            return Err(format!("{e}\n{}", messages.join("\n")));
        }
        if info
            .messages
            .iter()
            .any(|m| m.message_type == wgpu::CompilationMessageType::Error)
        {
            return Err(messages.join("\n"));
        }
        Ok(pipeline)
    }
}

struct Target {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    readback: wgpu::Buffer,
    bytes_per_row: u32,
    width: u32,
    height: u32,
}

impl Target {
    fn new(device: &wgpu::Device, width: u32, height: u32) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TARGET_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bytes_per_row = (width * 4).div_ceil(256) * 256;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(bytes_per_row) * u64::from(height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            texture,
            view,
            readback,
            bytes_per_row,
            width,
            height,
        }
    }
}

/// 渲染一帧，返回 (RGBA 像素, 编码到回读完成的毫秒数)。
fn render_frame(
    gpu: &Gpu,
    pipeline: &wgpu::RenderPipeline,
    target: &Target,
    time: f32,
    frame: u32,
) -> Result<(Vec<u8>, f64), String> {
    let mut u = Vec::with_capacity(48);
    for v in [
        target.width as f32,
        target.height as f32,
        1.0,
        0.0,
        time,
        1.0 / 60.0,
        frame as f32,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
    ] {
        u.extend_from_slice(&v.to_ne_bytes());
    }
    gpu.queue.write_buffer(&gpu.uniforms, 0, &u);

    let started = Instant::now();
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("frame"),
        });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &gpu.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target.texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &target.readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(target.bytes_per_row),
                rows_per_image: Some(target.height),
            },
        },
        wgpu::Extent3d {
            width: target.width,
            height: target.height,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit(Some(encoder.finish()));

    let (tx, rx) = mpsc::channel();
    target
        .readback
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
    let _ = gpu.device.poll(wgpu::PollType::wait_indefinitely());
    rx.recv()
        .map_err(|_| "map channel closed".to_owned())?
        .map_err(|e| format!("map failed: {e}"))?;

    let row_bytes = (target.width * 4) as usize;
    let mapped = target
        .readback
        .slice(..)
        .get_mapped_range()
        .map_err(|e| format!("map range: {e}"))?;
    let mut pixels = Vec::with_capacity(row_bytes * target.height as usize);
    for row in 0..target.height as usize {
        let start = row * target.bytes_per_row as usize;
        pixels.extend_from_slice(&mapped[start..start + row_bytes]);
    }
    drop(mapped);
    target.readback.unmap();
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    Ok((pixels, elapsed))
}

fn stats(pixels: &[u8]) -> (f64, [f64; 3], u64) {
    let mut non_black = 0usize;
    let mut sum = [0f64; 3];
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for px in pixels.chunks_exact(4) {
        if px[0] > 8 || px[1] > 8 || px[2] > 8 {
            non_black += 1;
        }
        for c in 0..3 {
            sum[c] += f64::from(px[c]);
        }
        for &b in px {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    let count = (pixels.len() / 4).max(1) as f64;
    (
        non_black as f64 / count,
        [sum[0] / count, sum[1] / count, sum[2] / count],
        hash,
    )
}

fn save_png(path: &Path, width: u32, height: u32, pixels: &[u8]) -> Result<(), String> {
    let file = File::create(path).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(pixels).map_err(|e| e.to_string())
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out_dir = root.join("out");
    fs::create_dir_all(&out_dir).expect("out dir");

    let gpu = Gpu::new();
    let sizes = [(512u32, 512u32), (1024, 1024)];
    let targets: Vec<Target> = sizes
        .iter()
        .map(|&(w, h)| Target::new(&gpu.device, w, h))
        .collect();

    let mut shaders: Vec<_> = fs::read_dir(root.join("shaders"))
        .expect("shaders dir")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "glsl"))
        .collect();
    shaders.sort();

    let mut report = Vec::<Value>::new();
    for path in &shaders {
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let src = fs::read_to_string(path).expect("read shader");
        let mut entry = Map::new();
        entry.insert("shader".into(), json!(name));

        let prepared = match prepare(&src) {
            Ok(s) => s,
            Err(e) => {
                println!("[{name}] prepare failed: {e}");
                entry.insert("prepare_error".into(), json!(e));
                report.push(Value::Object(entry));
                continue;
            }
        };
        fs::write(out_dir.join(format!("{name}.prepared.glsl")), &prepared).ok();

        let t = Instant::now();
        let spirv = match compile_spirv(&prepared) {
            Ok(w) => w,
            Err(e) => {
                println!("[{name}] glslang failed:\n{e}");
                entry.insert("glslang_error".into(), json!(e));
                report.push(Value::Object(entry));
                continue;
            }
        };
        let compile_ms = t.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[{name}] glslang ok: {} SPIR-V words in {:.2} ms",
            spirv.len(),
            compile_ms
        );
        entry.insert("glslang_ms".into(), json!(compile_ms));
        entry.insert("spirv_words".into(), json!(spirv.len()));

        let t = Instant::now();
        let pipeline = match gpu.pipeline(&spirv) {
            Ok(p) => p,
            Err(e) => {
                println!("[{name}] naga/wgpu pipeline failed:\n{e}");
                entry.insert("pipeline_error".into(), json!(e));
                report.push(Value::Object(entry));
                continue;
            }
        };
        let pipeline_ms = t.elapsed().as_secs_f64() * 1000.0;
        println!("[{name}] naga/wgpu pipeline ok in {pipeline_ms:.2} ms");
        entry.insert("pipeline_ms".into(), json!(pipeline_ms));

        let mut frames = Vec::new();
        for (si, &(w, h)) in sizes.iter().enumerate() {
            let target = &targets[si];
            let mut last_pixels = Vec::new();
            let mut times = Vec::new();
            let mut hash_a = 0u64;
            let mut hash_b = 0u64;
            for frame in 0..8u32 {
                let time = if frame < 4 { 0.0 } else { 1.5 };
                match render_frame(&gpu, &pipeline, target, time, frame) {
                    Ok((pixels, ms)) => {
                        if frame >= 3 {
                            times.push(ms);
                        }
                        let (_, _, hash) = stats(&pixels);
                        if frame == 3 {
                            hash_a = hash;
                        }
                        if frame == 7 {
                            hash_b = hash;
                        }
                        last_pixels = pixels;
                    }
                    Err(e) => {
                        println!("[{name}] render {w}x{h} failed: {e}");
                        entry.insert("render_error".into(), json!(e));
                        break;
                    }
                }
            }
            if last_pixels.is_empty() {
                continue;
            }
            let (non_black, mean, hash) = stats(&last_pixels);
            let avg_ms = times.iter().sum::<f64>() / times.len().max(1) as f64;
            let min_ms = times.iter().cloned().fold(f64::INFINITY, f64::min);
            println!(
                "[{name}] {w}x{h}: avg {avg_ms:.2} ms, min {min_ms:.2} ms, non_black={non_black:.3}, mean={mean:.1?}, time_changes_output={}",
                hash_a != hash_b
            );
            save_png(&out_dir.join(format!("{name}_{w}x{h}.png")), w, h, &last_pixels).ok();
            frames.push(json!({
                "size": [w, h],
                "avg_ms": avg_ms,
                "min_ms": min_ms,
                "non_black": non_black,
                "mean_rgb": mean,
                "hash": hash.to_string(),
                "time_changes_output": hash_a != hash_b,
            }));
        }
        entry.insert("frames".into(), Value::Array(frames));
        report.push(Value::Object(entry));
    }

    let report_path = out_dir.join("report.json");
    fs::write(
        &report_path,
        serde_json::to_string_pretty(&report).expect("json"),
    )
    .expect("write report");
    println!("report: {}", report_path.display());
}
