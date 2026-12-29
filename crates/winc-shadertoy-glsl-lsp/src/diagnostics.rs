//! 诊断：进程内 glslang 校验（WebGL 语义），ShaderToy 风格文件注入隐式 uniform 与入口包装。

use std::path::Path;
use std::time::Instant;

use lsp_types::{Diagnostic, DiagnosticSeverity, Position, Range};
use shader_sense::shader::{GlslSpirvVersion, GlslTargetClient, ShaderParams, ShaderStage};
use shader_sense::shader_error::ShaderDiagnosticSeverity;
use shader_sense::validator::validator::Validator;

use crate::analysis::{Doc, canonical};
use crate::log::log;
use crate::shadertoy;

fn severity(value: ShaderDiagnosticSeverity) -> DiagnosticSeverity {
    match value {
        ShaderDiagnosticSeverity::Error => DiagnosticSeverity::ERROR,
        ShaderDiagnosticSeverity::Warning => DiagnosticSeverity::WARNING,
        ShaderDiagnosticSeverity::Information => DiagnosticSeverity::INFORMATION,
        ShaderDiagnosticSeverity::Hint => DiagnosticSeverity::HINT,
    }
}

thread_local! {
    /// 复用 glslang 验证器，避免每次拉取诊断都重新构造并编译两条正则。
    static VALIDATOR: Validator = Validator::glsl();
}

pub fn diagnostics(doc: &Doc) -> Vec<Diagnostic> {
    VALIDATOR.with(|validator| {
        let mut params = ShaderParams::default();
        params.compilation.glsl.client = GlslTargetClient::None;
        params.compilation.glsl.spirv = GlslSpirvVersion::None;
        params.compilation.shader_stage = if shadertoy::looks_like_vertex_shader(&doc.text) {
            Some(ShaderStage::Vertex)
        } else {
            crate::analysis::stage_for_path(&doc.path)
        };
        let validation = shadertoy::validation_source(&doc.text, &doc.path);
        let mut include_cb = |_path: &Path| -> Option<String> { None };
        let started = Instant::now();
        let result = validator.validate_shader(
            &validation.source,
            &doc.path,
            &params,
            &mut include_cb,
        );
        let items: Vec<Diagnostic> = match result {
            Ok((_compilation, list)) => list
                .diagnostics
                .into_iter()
                .filter_map(|diagnostic| {
                    if canonical(&diagnostic.range.file_path) != doc.path {
                        return None;
                    }
                    let start_line = validation.map_line(diagnostic.range.range.start.line)?;
                    let end_line = validation
                        .map_line(diagnostic.range.range.end.line)
                        .unwrap_or(start_line);
                    let message = diagnostic.error.trim().to_owned();
                    if message.is_empty() {
                        return None;
                    }
                    Some(Diagnostic {
                        range: Range {
                            start: Position::new(start_line, diagnostic.range.range.start.pos),
                            end: Position::new(end_line, diagnostic.range.range.end.pos),
                        },
                        severity: Some(severity(diagnostic.severity)),
                        source: Some("winc-shadertoy-glsl-lsp".to_owned()),
                        message,
                        ..Default::default()
                    })
                })
                .collect(),
            Err(error) => {
                log(&format!("validate error: {error:?}"));
                vec![]
            }
        };
        log(&format!(
            "diagnostics {} -> {} items in {:.1} ms",
            doc.path.display(),
            items.len(),
            started.elapsed().as_secs_f64() * 1000.0
        ));
        items
    })
}
