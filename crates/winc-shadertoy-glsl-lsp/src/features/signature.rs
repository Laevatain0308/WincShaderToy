//! 签名帮助：定位光标所在函数调用的名字与活动参数下标。

use lsp_types::{
    Documentation, MarkupContent, MarkupKind, ParameterInformation, ParameterLabel, Position,
    SignatureHelp, SignatureInformation,
};
use shader_sense::position::ShaderPosition;
use shader_sense::symbols::symbols::{ShaderSymbolData, ShaderSymbolMode};

use super::language;
use crate::analysis::{Doc, find_symbols_at};

/// 找到光标所在调用的函数名起始位置与当前参数下标。
fn call_context(text: &str, pos: Position) -> Option<(ShaderPosition, u32)> {
    let offset = ShaderPosition::new(pos.line, pos.character)
        .to_byte_offset(text)
        .ok()?;
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut commas = 0u32;
    let mut open = None;
    let mut i = offset;
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' | b']' => depth += 1,
            b'(' if depth == 0 => {
                open = Some(i);
                break;
            }
            b'(' | b'[' => depth -= 1,
            b',' if depth == 0 => commas += 1,
            _ => {}
        }
    }
    let open = open?;
    let before = text[..open].trim_end();
    let name_len = before
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .count();
    if name_len == 0 {
        return None;
    }
    let start = before.len() - name_len;
    let name_pos = ShaderPosition::from_byte_offset(text, start).ok()?;
    Some((name_pos, commas))
}

pub fn signature_help(doc: &mut Doc, pos: Position) -> Option<SignatureHelp> {
    let (name_pos, active, name) = {
        let text = doc.text.as_str();
        let (name_pos, active) = call_context(text, pos)?;
        let offset = name_pos.to_byte_offset(text).ok()?;
        let name: String = text[offset..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if name.is_empty() {
            return None;
        }
        (name_pos, active, name)
    };
    let path = doc.path.clone();
    let analysis = doc.ensure_analysis()?;
    let lookup_pos = ShaderPosition::new(name_pos.line, name_pos.pos + name.chars().count() as u32);
    let symbols = find_symbols_at(analysis, &path, &name, lookup_pos);
    let mut out: Vec<SignatureInformation> = Vec::new();
    let mut active_signature = 0u32;
    for symbol in &symbols {
        let (signatures, context) = match &symbol.data {
            ShaderSymbolData::Functions { signatures } => (signatures, None),
            ShaderSymbolData::Types { constructors } => (constructors, None),
            ShaderSymbolData::Struct { constructors, .. } => (constructors, None),
            ShaderSymbolData::Method { context, signatures } => (signatures, Some(context)),
            _ => continue,
        };
        for signature in signatures {
            let label = match context {
                Some(context) => {
                    signature.format_with_context(&symbol.label, context, language())
                }
                None => signature.format(&symbol.label, language()),
            };
            let parameters = signature
                .parameters
                .iter()
                .map(|param| ParameterInformation {
                    label: ParameterLabel::Simple(param.format()),
                    documentation: if param.description.is_empty() {
                        None
                    } else {
                        Some(Documentation::String(param.description.clone()))
                    },
                })
                .collect::<Vec<_>>();
            if (active as usize) < parameters.len() {
                active_signature = out.len() as u32;
            }
            let mut documentation = signature.description.clone();
            if let ShaderSymbolMode::Intrinsic(intrinsic) = &symbol.mode {
                if documentation.is_empty() {
                    documentation.clone_from(&intrinsic.description);
                }
            }
            out.push(SignatureInformation {
                label,
                documentation: if documentation.is_empty() {
                    None
                } else {
                    Some(Documentation::MarkupContent(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: documentation,
                    }))
                },
                parameters: Some(parameters),
                active_parameter: Some(
                    active.min(signature.parameters.len().saturating_sub(1) as u32),
                ),
            });
        }
    }
    if out.is_empty() {
        return None;
    }
    let active_signature = active_signature.min(out.len() as u32 - 1);
    Some(SignatureHelp {
        signatures: out,
        active_signature: Some(active_signature),
        active_parameter: Some(active),
    })
}
