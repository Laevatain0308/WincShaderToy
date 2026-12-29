//! 主进程状态机：文档订阅、页面节点、画布帧循环、场景编译与诊断。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::diagnostics::{self, FileReport, Problem};
use crate::document::Document;
use crate::input::InputState;
use crate::log::log;
use crate::preprocess::{FileResolver, normalize_path};
use crate::protocol;
use crate::render::{FrameUniforms, Renderer, Scene};
use crate::scene;

const CANVAS_ID: &str = "canvas";
const DEBOUNCE: Duration = Duration::from_millis(120);
const DEFAULT_MAX_DIMENSION: u32 = 1024;
const DEFAULT_FPS: u32 = 60;
const DEFAULT_WINC_OVERHEAD_MS: f64 = 3.0;

struct DocRuntime {
    doc: Document,
    scene: Option<Scene>,
    dirty: bool,
    last_change: Instant,
    /// 当前场景的帧计数（重新编译后从 0 开始）。
    frame_index: u32,
    last_frame_at: Option<Instant>,
    /// 当前由本文档场景报告过诊断的文件（规范化绝对路径）。
    diagnosed: Vec<PathBuf>,
    /// 上次构建场景引用到的文件（规范化绝对路径）。
    dependencies: Vec<PathBuf>,
}

struct Page {
    page: String,
    tab: u64,
    document: u64,
}

struct OpenDocs<'a> {
    docs: &'a HashMap<u64, DocRuntime>,
}

impl FileResolver for OpenDocs<'_> {
    fn read(&self, path: &Path) -> Option<String> {
        let target = normalize_path(path);
        for runtime in self.docs.values() {
            if let Some(doc_path) = &runtime.doc.path
                && normalize_path(doc_path) == target
            {
                return Some(runtime.doc.text.clone());
            }
        }
        std::fs::read_to_string(path).ok()
    }

    fn is_open(&self, path: &Path) -> bool {
        let target = normalize_path(path);
        self.docs.values().any(|runtime| {
            runtime
                .doc
                .path
                .as_ref()
                .is_some_and(|doc_path| normalize_path(doc_path) == target)
        })
    }
}

pub struct App {
    renderer: Renderer,
    docs: HashMap<u64, DocRuntime>,
    pages: HashMap<u64, Page>,
    started: Instant,
    max_dimension: u32,
    fps: u32,
    pending_redraw: Option<Instant>,
    last_redraw_sent: Option<Instant>,
    overhead_ms: f64,
    input: InputState,
    frame_buffer: Vec<u8>,
    stat_frames: u32,
    stat_since: Instant,
    stat_last_start: Option<Instant>,
    stat_interval_ms: f64,
    stat_proc_ms: f64,
    last_reply_at: Option<Instant>,
    stat_gap_ms: f64,
    stat_sleep_ms: f64,
    sleep_bias_ms: f64,
}

impl App {
    pub fn new() -> Result<Self, String> {
        let renderer = Renderer::new()?;
        Ok(Self {
            renderer,
            docs: HashMap::new(),
            pages: HashMap::new(),
            started: Instant::now(),
            max_dimension: DEFAULT_MAX_DIMENSION,
            fps: DEFAULT_FPS,
            pending_redraw: None,
            last_redraw_sent: None,
            overhead_ms: DEFAULT_WINC_OVERHEAD_MS,
            input: InputState::new(),
            frame_buffer: Vec::new(),
            stat_frames: 0,
            stat_since: Instant::now(),
            stat_last_start: None,
            stat_interval_ms: 0.0,
            stat_proc_ms: 0.0,
            last_reply_at: None,
            stat_gap_ms: 0.0,
            stat_sleep_ms: 0.0,
            sleep_bias_ms: 0.0,
        })
    }

    pub fn run(&mut self, rx: Receiver<Value>) {
        loop {
            let timeout = self
                .pending_redraw
                .map(|at| at.saturating_duration_since(Instant::now()));
            let message = match timeout {
                Some(duration) => match rx.recv_timeout(duration) {
                    Ok(message) => Some(message),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(message) => Some(message),
                    Err(_) => break,
                },
            };
            match message {
                None => self.on_redraw_due(),
                Some(message) => {
                    if self.handle(message) {
                        break;
                    }
                }
            }
        }
        log("END");
    }

    fn current_time(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    fn on_redraw_due(&mut self) {
        self.pending_redraw = None;
        if self.pages.is_empty() {
            return;
        }
        if let Some(reply_at) = self.last_reply_at.take() {
            self.stat_gap_ms += reply_at.elapsed().as_secs_f64() * 1000.0;
        }
        for page in self.pages.values() {
            let _ = protocol::send(&protocol::notification(
                "winc/redrawCanvas",
                json!({ "page": page.page, "tab": page.tab, "id": CANVAS_ID }),
            ));
        }
        self.last_redraw_sent = Some(Instant::now());
    }

    /// 处理一条 Winc 消息，返回 `true` 表示退出。
    fn handle(&mut self, mut message: Value) -> bool {
        let Some(method) = message
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return false;
        };
        let params = message
            .get_mut("params")
            .map(Value::take)
            .unwrap_or(Value::Null);
        if let Some(id) = message.get("id").cloned() {
            match method.as_str() {
                "winc/canvasFrame" => self.on_canvas_frame(&id, &params),
                other => {
                    let _ = protocol::send(&protocol::error_response(
                        &id,
                        -32601,
                        &format!("unsupported request: {other}"),
                    ));
                }
            }
            return false;
        }
        match method.as_str() {
            "winc/initialize" => {
                self.apply_settings(params.get("settings"));
                log(&format!(
                    "initialize protocol={} version={} settings={}",
                    params.get("protocol").and_then(Value::as_u64).unwrap_or(0),
                    params.get("version").and_then(Value::as_str).unwrap_or("?"),
                    params.get("settings").cloned().unwrap_or(Value::Null)
                ));
            }
            "winc/settingsChanged" => self.apply_settings(params.get("settings")),
            "winc/documentOpened" => {
                if let Some(document) = Document::from_opened(&params) {
                    log(&format!(
                        "documentOpened id={} revision={} path={:?} len={}",
                        document.id,
                        document.revision,
                        document.path,
                        document.text.len()
                    ));
                    let opened_path = document.path.clone().map(|path| normalize_path(&path));
                    let id = document.id;
                    self.docs.insert(
                        id,
                        DocRuntime {
                            doc: document,
                            scene: None,
                            dirty: true,
                            last_change: Instant::now() - DEBOUNCE,
                            frame_index: 0,
                            last_frame_at: None,
                            diagnosed: Vec::new(),
                            dependencies: Vec::new(),
                        },
                    );
                    // 新打开的文档改由语言服务器提供静态诊断：撤下主进程之前对它的报告。
                    if let Some(path) = opened_path {
                        let mut cleared = false;
                        for runtime in self.docs.values_mut() {
                            let before = runtime.diagnosed.len();
                            runtime.diagnosed.retain(|entry| *entry != path);
                            cleared |= runtime.diagnosed.len() != before;
                        }
                        if cleared {
                            let report = self.report_for(&path, Vec::new());
                            let _ = protocol::send(&protocol::notification(
                                "winc/setDiagnostics",
                                diagnostics::payload(&[report]),
                            ));
                        }
                        // 依赖该文件的场景（缓冲区 / 顶点 / 包含文件）需要重新编译。
                        let now = Instant::now();
                        for (other_id, runtime) in self.docs.iter_mut() {
                            if *other_id != id && runtime.dependencies.contains(&path) {
                                runtime.dirty = true;
                                runtime.last_change = now - DEBOUNCE;
                            }
                        }
                    }
                }
            }
            "winc/documentChanged" => {
                let id = params.get("document").and_then(Value::as_u64).unwrap_or(0);
                if let Some(runtime) = self.docs.get_mut(&id) {
                    runtime.doc.apply_changed(&params);
                }
                let changed_path = self
                    .docs
                    .get(&id)
                    .and_then(|runtime| runtime.doc.path.as_ref())
                    .map(|path| normalize_path(path));
                // 只有被改动文档本身以及引用它的场景需要重编译。
                let now = Instant::now();
                for (doc_id, runtime) in self.docs.iter_mut() {
                    let affected = *doc_id == id
                        || changed_path
                            .as_ref()
                            .is_some_and(|path| runtime.dependencies.contains(path));
                    if affected {
                        runtime.dirty = true;
                        runtime.last_change = now;
                    }
                }
            }
            "winc/documentClosed" => {
                let id = params.get("document").and_then(Value::as_u64).unwrap_or(0);
                let closing = self.docs.get(&id).map(|runtime| {
                    (
                        runtime.diagnosed.clone(),
                        runtime
                            .doc
                            .path
                            .as_ref()
                            .map(|path| normalize_path(path)),
                    )
                });
                if let Some((diagnosed, closing_path)) = closing {
                    if !diagnosed.is_empty() {
                        let files: Vec<FileReport> = diagnosed
                            .iter()
                            .map(|path| self.report_for(path, Vec::new()))
                            .collect();
                        let _ = protocol::send(&protocol::notification(
                            "winc/setDiagnostics",
                            diagnostics::payload(&files),
                        ));
                    }
                    self.docs.remove(&id);
                    let now = Instant::now();
                    for runtime in self.docs.values_mut() {
                        if closing_path
                            .as_ref()
                            .is_some_and(|path| runtime.dependencies.contains(path))
                        {
                            runtime.dirty = true;
                            runtime.last_change = now - DEBOUNCE;
                        }
                    }
                }
            }
            "winc/pageOpened" => self.on_page_opened(&params),
            // 画布是唯一根节点，尺寸跟随页面，无需在移动后重新提交布局。
            "winc/pageMoved" => {}
            "winc/pageClosed" => {
                let tab = params.get("tab").and_then(Value::as_u64).unwrap_or(0);
                if let Some(page) = self.pages.remove(&tab)
                    && !self.pages.values().any(|other| other.document == page.document)
                    && let Some(runtime) = self.docs.get_mut(&page.document)
                {
                    // 不再有预览页引用该文档：释放渲染目标与管线，下次预览时重新编译。
                    runtime.scene = None;
                    runtime.dirty = true;
                    runtime.last_change = Instant::now() - DEBOUNCE;
                    runtime.last_frame_at = None;
                }
                if self.pages.is_empty() {
                    self.pending_redraw = None;
                }
                log(&format!("pageClosed tab={tab}"));
            }
            "winc/exit" => return true,
            _ => {}
        }
        false
    }

    fn apply_settings(&mut self, settings: Option<&Value>) {
        let Some(settings) = settings else { return };
        if let Some(value) = settings.get("maxDimension").and_then(Value::as_u64) {
            self.max_dimension = value.clamp(64, 4096) as u32;
        }
        if let Some(value) = settings.get("fps").and_then(Value::as_u64) {
            self.fps = value.clamp(1, 120) as u32;
        }
    }

    fn on_page_opened(&mut self, params: &Value) {
        let page = params
            .get("page")
            .and_then(Value::as_str)
            .unwrap_or("preview")
            .to_owned();
        let tab = params.get("tab").and_then(Value::as_u64).unwrap_or(0);
        let document = params
            .get("preview")
            .and_then(|preview| preview.get("document"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let width = params.get("width").and_then(Value::as_f64).unwrap_or(640.0);
        let height = params.get("height").and_then(Value::as_f64).unwrap_or(480.0);
        log(&format!(
            "pageOpened page={page} tab={tab} document={document} size={width}x{height}"
        ));
        self.pages.insert(
            tab,
            Page {
                page,
                tab,
                document,
            },
        );
        self.render_page(tab);
    }

    fn render_page(&self, tab: u64) {
        let Some(page) = self.pages.get(&tab) else {
            return;
        };
        // 唯一根画布不设 height，自动铺满页面。
        let nodes = json!([
            {
                "type": "canvas",
                "id": CANVAS_ID,
                "version": 1,
                "formats": ["rgbaFile"]
            }
        ]);
        let _ = protocol::send(&protocol::notification(
            "winc/render",
            json!({ "page": page.page, "tab": page.tab, "nodes": nodes }),
        ));
    }

    /// 把规范化路径映射回打开的文档路径与版本；未打开的文件不带 revision。
    fn report_for(&self, path: &Path, problems: Vec<Problem>) -> FileReport {
        let target = normalize_path(path);
        if let Some(runtime) = self.docs.values().find(|runtime| {
            runtime
                .doc
                .path
                .as_ref()
                .is_some_and(|doc_path| normalize_path(doc_path) == target)
        }) {
            let doc_path = runtime.doc.path.as_ref().expect("matched path");
            FileReport {
                path: doc_path.to_string_lossy().into_owned(),
                revision: Some(runtime.doc.revision),
                problems,
            }
        } else {
            FileReport {
                path: target.to_string_lossy().into_owned(),
                revision: None,
                problems,
            }
        }
    }

    /// 重新构建 `doc_id` 的场景并发送多文件诊断；失败时保留上一份有效场景。
    fn compile_doc(&mut self, doc_id: u64) {
        let Some((text, path, old_paths)) = self.docs.get(&doc_id).map(|runtime| {
            (
                runtime.doc.text.clone(),
                runtime.doc.path.clone(),
                runtime.diagnosed.clone(),
            )
        }) else {
            return;
        };
        let built = {
            let resolver = OpenDocs { docs: &self.docs };
            scene::build(&text, path.as_deref(), &resolver, &mut self.renderer)
        };
        let compiled = built.scene.is_some();
        let dependencies = built.dependencies.clone();
        let mut files: Vec<FileReport> = Vec::new();
        let mut new_paths: Vec<PathBuf> = Vec::new();
        let mut problem_count = 0usize;
        for (file_path, problems) in &built.problems {
            if problems.is_empty() {
                continue;
            }
            problem_count += problems.len();
            files.push(self.report_for(file_path, problems.clone()));
            new_paths.push(file_path.clone());
        }
        for old in &old_paths {
            if !new_paths.contains(old) {
                files.push(self.report_for(old, Vec::new()));
            }
        }
        if !files.is_empty() {
            let _ = protocol::send(&protocol::notification(
                "winc/setDiagnostics",
                diagnostics::payload(&files),
            ));
        }
        if let Some(runtime) = self.docs.get_mut(&doc_id) {
            runtime.dirty = false;
            runtime.diagnosed = new_paths;
            runtime.dependencies = dependencies;
            if let Some(scene) = built.scene {
                runtime.scene = Some(scene);
                runtime.frame_index = 0;
                runtime.last_frame_at = None;
            }
        }
        log(&format!(
            "diagnostics doc={doc_id} path={:?} files={} problems={} compiled={compiled}",
            path,
            files.len(),
            problem_count,
        ));
        for problem in &built.unattached {
            log(&format!(
                "unattached problem: {} ({})",
                problem.message, problem.severity
            ));
        }
    }

    fn on_canvas_frame(&mut self, id: &Value, params: &Value) {
        if let Some(sent) = self.last_redraw_sent.take() {
            let measured = sent.elapsed().as_secs_f64() * 1000.0;
            if measured < 250.0 {
                self.overhead_ms = self.overhead_ms * 0.8 + measured * 0.2;
            }
        }
        let tab = params.get("tab").and_then(Value::as_u64).unwrap_or(0);
        let Some(page_document) = self.pages.get(&tab).map(|page| page.document) else {
            let _ = protocol::send(&protocol::error_response(
                id,
                -32001,
                "canvas page is not open",
            ));
            return;
        };
        let now = Instant::now();
        let target_interval_ms = 1000.0 / f64::from(self.fps);
        if let Some(last) = self.stat_last_start {
            let actual_ms = (now - last).as_secs_f64() * 1000.0;
            self.stat_interval_ms += actual_ms;
            if actual_ms < 500.0 {
                // 积分校正：把每帧实际间隔与目标间隔的偏差累加进休眠补偿。
                self.sleep_bias_ms =
                    (self.sleep_bias_ms + (actual_ms - target_interval_ms) * 0.15)
                        .clamp(-4.0, 14.0);
            }
        }
        self.stat_last_start = Some(now);
        self.stat_frames += 1;
        if self.stat_frames >= 120 {
            let elapsed = self.stat_since.elapsed().as_secs_f64();
            log(&format!(
                "fps stats: {} frames in {:.1} ms ({:.1} fps), interval_avg={:.2} ms, proc_avg={:.2} ms, gap_avg={:.2} ms, sleep_avg={:.2} ms, overhead_ewma={:.2} ms, bias={:.2} ms",
                self.stat_frames,
                elapsed * 1000.0,
                f64::from(self.stat_frames) / elapsed,
                self.stat_interval_ms / 119.0,
                self.stat_proc_ms / 120.0,
                self.stat_gap_ms / 119.0,
                self.stat_sleep_ms / 120.0,
                self.overhead_ms,
                self.sleep_bias_ms
            ));
            self.stat_frames = 0;
            self.stat_since = Instant::now();
            self.stat_interval_ms = 0.0;
            self.stat_proc_ms = 0.0;
            self.stat_gap_ms = 0.0;
            self.stat_sleep_ms = 0.0;
        }
        let time = self.current_time();

        // 防抖后重新编译。
        let needs_compile = self.docs.get(&page_document).is_some_and(|runtime| {
            runtime.dirty
                && (runtime.scene.is_none()
                    || now.duration_since(runtime.last_change) >= DEBOUNCE)
        });
        if needs_compile {
            self.compile_doc(page_document);
        }
        let (frame_number, delta) = match self.docs.get_mut(&page_document) {
            Some(runtime) => {
                let delta = runtime
                    .last_frame_at
                    .map(|last| (now - last).as_secs_f64())
                    .unwrap_or(1.0 / self.fps as f64);
                runtime.last_frame_at = Some(now);
                let frame = runtime.frame_index;
                runtime.frame_index = runtime.frame_index.wrapping_add(1);
                (frame, delta)
            }
            None => (0, 1.0 / self.fps as f64),
        };

        let requested_width = params
            .get("width")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .max(1) as u32;
        let requested_height = params
            .get("height")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .max(1) as u32;
        let longest = requested_width.max(requested_height);
        let (width, height) = if longest > self.max_dimension {
            let scale = f64::from(self.max_dimension) / f64::from(longest);
            (
                ((f64::from(requested_width) * scale).floor() as u32).max(1),
                ((f64::from(requested_height) * scale).floor() as u32).max(1),
            )
        } else {
            (requested_width, requested_height)
        };

        let scale = params
            .get("scale")
            .and_then(Value::as_f64)
            .filter(|scale| *scale > 0.0)
            .unwrap_or(1.0);
        let logical_width = requested_width as f32 / scale as f32;
        let logical_height = requested_height as f32 / scale as f32;
        self.input.begin_frame();
        self.input.apply_events(
            params.get("events").unwrap_or(&Value::Null),
            logical_width,
            logical_height,
        );
        if let Some(rows) = self.input.take_keyboard() {
            self.renderer.update_keyboard(rows);
        }
        let (mouse, mouse_button) = self.input.frame_mouse(width, height);
        let uniforms = FrameUniforms {
            time: time as f32,
            delta: (delta as f32).min(0.25),
            frame: frame_number,
            mouse,
            mouse_button,
            date: date_now(),
        };
        let mut pixels = std::mem::take(&mut self.frame_buffer);
        let rendered = match self
            .docs
            .get_mut(&page_document)
            .and_then(|runtime| runtime.scene.as_mut())
        {
            Some(scene) => {
                self.renderer
                    .render_scene(scene, width, height, &uniforms, &mut pixels)
            }
            None => {
                fill_fallback(&mut pixels, width, height);
                Ok(())
            }
        };
        if let Err(error) = rendered {
            log(&format!("render failed: {error}"));
            fill_fallback(&mut pixels, width, height);
        }

        let target = params.get("target");
        let token = target
            .and_then(|target| target.get("token"))
            .cloned()
            .unwrap_or(Value::Null);
        let bytes = pixels.len();
        if let Some(path) = target
            .and_then(|target| target.get("path"))
            .and_then(Value::as_str)
        {
            if let Err(error) = std::fs::write(path, &pixels) {
                log(&format!("write frame failed: {error}"));
            }
        }
        let _ = protocol::send(&protocol::response(
            id,
            json!({
                "width": width,
                "height": height,
                "token": token,
                "bytes": bytes,
            }),
        ));
        self.frame_buffer = pixels;
        self.input.end_frame();
        self.stat_proc_ms += now.elapsed().as_secs_f64() * 1000.0;
        self.last_reply_at = Some(Instant::now());

        if !self.pages.is_empty() {
            let interval = Duration::from_secs_f64(1.0 / f64::from(self.fps));
            let compensation_ms = (self.overhead_ms + self.sleep_bias_ms).max(0.0);
            let compensation = Duration::from_secs_f64(compensation_ms / 1000.0);
            let target = now + interval;
            let wake = target.checked_sub(compensation).unwrap_or(Instant::now());
            let sleep = wake.saturating_duration_since(Instant::now());
            self.stat_sleep_ms += sleep.as_secs_f64() * 1000.0;
            self.pending_redraw = Some(Instant::now() + sleep);
        } else {
            self.pending_redraw = None;
        }
    }
}

/// 无场景或渲染失败时的深灰占位帧。
fn fill_fallback(pixels: &mut Vec<u8>, width: u32, height: u32) {
    let count = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    pixels.clear();
    pixels.reserve(count);
    for _ in 0..width.saturating_mul(height) {
        pixels.extend_from_slice(&[30, 30, 30, 255]);
    }
}

/// ShaderToy `iDate`：UTC 的 (年, 月 0-11, 日, 当天秒数)。
fn date_now() -> [f32; 4] {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let seconds_of_day = secs.rem_euclid(86_400) as f32;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as i64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as f32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (year + i64::from(month <= 2)) as f32;
    [year, (month - 1) as f32, day, seconds_of_day]
}
