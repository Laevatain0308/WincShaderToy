//! 悬停提示与跳转类请求：definition / declaration / typeDefinition / implementation。

use lsp_types::{
    Hover, HoverContents, Location, MarkupContent, MarkupKind, Position, Url,
};
use shader_sense::position::ShaderPosition;
use shader_sense::symbols::symbols::{ShaderSymbol, ShaderSymbolData, ShaderSymbolMode};

use super::{language, shader_range};
use crate::analysis::{Doc, symbol_at};

pub fn hover(doc: &mut Doc, pos: Position) -> Option<Hover> {
    let path = doc.path.clone();
    let analysis = doc.ensure_analysis()?;
    let (symbol, range) = symbol_at(analysis, &path, ShaderPosition::new(pos.line, pos.character))?;
    let mut value = format!("```glsl\n{}\n```", symbol.format(language()));
    if let ShaderSymbolMode::Intrinsic(intrinsic) = &symbol.mode {
        if !intrinsic.description.is_empty() {
            value.push_str("\n\n");
            value.push_str(&intrinsic.description);
        }
        if let Some(link) = &intrinsic.link {
            value.push_str(&format!("\n\n[Online documentation]({link})"));
        }
    }
    if let ShaderSymbolData::Functions { signatures } = &symbol.data {
        for signature in signatures.iter().skip(1) {
            value.push_str(&format!(
                "\n`{}`",
                signature.format(&symbol.label, language())
            ));
        }
    }
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: Some(shader_range(&range)),
    })
}

fn runtime_location(symbol: &ShaderSymbol) -> Option<Location> {
    let ShaderSymbolMode::Runtime(runtime) = &symbol.mode else {
        return None;
    };
    let uri = Url::from_file_path(&runtime.file_path).ok()?;
    Some(Location {
        uri,
        range: shader_range(&runtime.range),
    })
}

/// `textDocument/definition` 与 `textDocument/declaration`。
pub fn definition(doc: &mut Doc, pos: Position) -> Option<Location> {
    let path = doc.path.clone();
    let analysis = doc.ensure_analysis()?;
    let (symbol, _) = symbol_at(analysis, &path, ShaderPosition::new(pos.line, pos.character))?;
    runtime_location(&symbol)
}

/// `textDocument/typeDefinition`：变量/常量/参数跳到其类型的声明。
pub fn type_definition(doc: &mut Doc, pos: Position) -> Option<Location> {
    let path = doc.path.clone();
    let analysis = doc.ensure_analysis()?;
    let (symbol, _) = symbol_at(analysis, &path, ShaderPosition::new(pos.line, pos.character))?;
    let ty = match &symbol.data {
        ShaderSymbolData::Variables { ty, .. }
        | ShaderSymbolData::Parameter { ty, .. }
        | ShaderSymbolData::Constants { ty, .. } => ty.as_str(),
        _ => return None,
    };
    let list = analysis.symbols.as_ref();
    let ty_symbol = list.find_type_symbol(ty)?;
    runtime_location(ty_symbol)
}

/// `textDocument/implementation`：函数跳到自身定义（单文件内定义即实现）。
pub fn implementation(doc: &mut Doc, pos: Position) -> Option<Location> {
    let path = doc.path.clone();
    let analysis = doc.ensure_analysis()?;
    let (symbol, _) = symbol_at(analysis, &path, ShaderPosition::new(pos.line, pos.character))?;
    if !matches!(symbol.data, ShaderSymbolData::Functions { .. }) {
        return None;
    }
    runtime_location(&symbol)
}
