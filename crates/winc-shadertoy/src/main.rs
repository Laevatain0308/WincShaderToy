//! WincShaderToy 渲染主进程：由 Winc 按需启动，经 stdin/stdout 的 JSON-RPC 与 Winc 通信。

mod app;
mod diagnostics;
mod directives;
mod document;
mod input;
mod log;
mod preprocess;
mod protocol;
mod render;
mod scene;
mod transform;

use std::path::Path;
use std::time::Instant;

use crate::app::App;
use crate::log::log;
use crate::preprocess::FileResolver;
use crate::render::Renderer;

struct DiskFiles;

impl FileResolver for DiskFiles {
    fn read(&self, path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }
}

const SELFTEST_SHADER: &str = "\
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    fragColor = vec4(uv, 0.5 + 0.5 * sin(iTime), 1.0);
}";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--version") {
        println!("winc-shadertoy {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if let Some(index) = args.iter().position(|arg| arg == "--selftest") {
        std::process::exit(selftest(&args[index + 1..]));
    }
    log("START");
    let rx = protocol::spawn_reader();
    match App::new() {
        Ok(mut app) => app.run(rx),
        Err(error) => {
            log(&format!("fatal: {error}"));
            eprintln!("winc-shadertoy: {error}");
            std::process::exit(1);
        }
    }
}

fn stats(pixels: &[u8]) -> (f64, [f64; 3], u64) {
    let mut non_black = 0usize;
    let mut sum = [0f64; 3];
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for pixel in pixels.chunks_exact(4) {
        if pixel[0] > 8 || pixel[1] > 8 || pixel[2] > 8 {
            non_black += 1;
        }
        for channel in 0..3 {
            sum[channel] += f64::from(pixel[channel]);
        }
        for byte in pixel {
            hash ^= u64::from(*byte);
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

fn selftest(paths: &[String]) -> i32 {
    let mut renderer = match Renderer::new() {
        Ok(renderer) => renderer,
        Err(error) => {
            println!("renderer failed: {error}");
            return 1;
        }
    };
    let sources: Vec<(String, String)> = if paths.is_empty() {
        vec![("builtin".to_owned(), SELFTEST_SHADER.to_owned())]
    } else {
        paths
            .iter()
            .map(|path| {
                (
                    path.clone(),
                    std::fs::read_to_string(path).unwrap_or_default(),
                )
            })
            .collect()
    };
    let mut failed = 0;
    for (name, source) in sources {
        let path = if paths.is_empty() {
            None
        } else {
            Some(Path::new(name.as_str()))
        };
        let started = Instant::now();
        let built = scene::build(&source, path, &DiskFiles, &mut renderer);
        let compile_ms = started.elapsed().as_secs_f64() * 1000.0;
        let Some(mut scene) = built.scene else {
            println!("[{name}] compile failed:");
            for (file, problems) in &built.problems {
                for problem in problems {
                    println!("  {}:{}: {}", file.display(), problem.line, problem.message);
                }
            }
            for problem in &built.unattached {
                println!("  {}", problem.message);
            }
            failed += 1;
            continue;
        };
        let mut first_pixels = Vec::new();
        let first = renderer.render_scene(
            &mut scene,
            256,
            256,
            &scene::simple_frame(0.0, 0.016, 0),
            &mut first_pixels,
        );
        let mut pixels = Vec::new();
        let second = renderer.render_scene(
            &mut scene,
            256,
            256,
            &scene::simple_frame(1.0, 0.016, 1),
            &mut pixels,
        );
        match (first, second) {
            (Ok(()), Ok(())) => {
                let (non_black, mean, hash) = stats(&pixels);
                let (_, _, hash_first) = stats(&first_pixels);
                println!(
                    "[{name}] OK compile={compile_ms:.1}ms non_black={non_black:.3} mean={mean:.1?} time_changes={}",
                    hash != hash_first
                );
                let started = Instant::now();
                for frame in 0..10u32 {
                    let _ = renderer.render_scene(
                        &mut scene,
                        256,
                        256,
                        &scene::simple_frame(0.5, 0.016, frame + 2),
                        &mut pixels,
                    );
                }
                println!(
                    "[{name}] frame_avg={:.2}ms",
                    started.elapsed().as_secs_f64() * 100.0
                );
            }
            (first, second) => {
                println!("[{name}] render failed: {:?} {:?}", first.err(), second.err());
                failed += 1;
            }
        }
    }
    if failed > 0 { 1 } else { 0 }
}
