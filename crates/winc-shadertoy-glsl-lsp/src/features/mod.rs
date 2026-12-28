//! LSP 功能实现，每个文件对应一组相关请求。

pub mod completion;
pub mod edits;
pub mod format;
pub mod hover;
pub mod inlay;
pub mod signature;
pub mod symbols;
pub mod tokens;

use lsp_types::{Position, Range};
use shader_sense::position::{ShaderPosition, ShaderRange};
use shader_sense::shader::ShadingLanguage;

pub fn language() -> ShadingLanguage {
    ShadingLanguage::Glsl
}

pub fn shader_range(range: &ShaderRange) -> Range {
    Range {
        start: Position::new(range.start.line, range.start.pos),
        end: Position::new(range.end.line, range.end.pos),
    }
}

pub fn position_in_range(pos: &ShaderPosition, range: &Range) -> bool {
    let p = Position::new(pos.line, pos.pos);
    p >= range.start && p <= range.end
}
