//! 内联提示：函数调用实参前的参数名。

use lsp_types::{InlayHint, InlayHintKind, InlayHintLabel, InlayHintTooltip, Position, Range};
use shader_sense::symbols::symbols::{ShaderSymbolData, ShaderSymbolMode};

use super::position_in_range;
use crate::analysis::{Doc, find_symbols_at};

pub fn inlay_hints(doc: &mut Doc, range: Range) -> Vec<InlayHint> {
    let path = doc.path.clone();
    let Some(analysis) = doc.ensure_analysis() else {
        return vec![];
    };
    let mut hints = Vec::new();
    for symbol in &analysis.symbols.call_expression {
        let ShaderSymbolData::CallExpression { label, parameters, .. } = &symbol.data else {
            continue;
        };
        let ShaderSymbolMode::Runtime(runtime) = &symbol.mode else {
            continue;
        };
        if runtime.file_path != path {
            continue;
        }
        // 只有调用实参落在请求范围内时才生成提示。
        let relevant: Vec<_> = parameters
            .iter()
            .filter(|(_, arg_range)| position_in_range(&arg_range.start, &range))
            .collect();
        if relevant.is_empty() {
            continue;
        }
        let functions = find_symbols_at(&analysis.symbols, &path, label, runtime.range.end.clone());
        let Some(function) = functions
            .iter()
            .find(|function| matches!(function.data, ShaderSymbolData::Functions { .. }))
        else {
            continue;
        };
        let ShaderSymbolData::Functions { signatures } = &function.data else {
            continue;
        };
        let Some(signature) = signatures.first() else {
            continue;
        };
        for (index, _) in parameters.iter().enumerate() {
            let Some((_, arg_range)) = parameters.get(index) else {
                continue;
            };
            if !position_in_range(&arg_range.start, &range) {
                continue;
            }
            let Some(param) = signature.parameters.get(index) else {
                continue;
            };
            if param.label.is_empty() {
                continue;
            }
            hints.push(InlayHint {
                position: Position::new(arg_range.start.line, arg_range.start.pos),
                label: InlayHintLabel::String(format!("{}:", param.label)),
                kind: Some(InlayHintKind::PARAMETER),
                text_edits: None,
                tooltip: if param.description.is_empty() {
                    None
                } else {
                    Some(InlayHintTooltip::String(param.description.clone()))
                },
                padding_left: Some(false),
                padding_right: Some(true),
                data: None,
            });
        }
    }
    hints.sort_by_key(|hint| (hint.position.line, hint.position.character));
    hints
}
