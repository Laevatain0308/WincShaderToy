//! 引用、文档高亮、重命名与准备重命名。

use std::collections::HashMap;

use lsp_types::{
    DocumentHighlight, DocumentHighlightKind, Location, Position, PrepareRenameResponse, Range,
    TextEdit, Url, WorkspaceEdit,
};
use shader_sense::position::ShaderPosition;
use shader_sense::symbols::symbols::ShaderSymbolMode;

use super::shader_range;
use crate::analysis::{Doc, SymbolKey, iter_symbols, key_of, occurrences, symbol_at};

const RESERVED: &[&str] = &[
    "attribute", "const", "uniform", "varying", "buffer", "shared", "coherent", "volatile",
    "restrict", "readonly", "writeonly", "atomic_uint", "layout", "centroid", "flat", "smooth",
    "noperspective", "patch", "sample", "break", "continue", "do", "for", "while", "switch",
    "case", "default", "if", "else", "subroutine", "in", "out", "inout", "float", "double",
    "int", "void", "bool", "true", "false", "invariant", "precise", "discard", "return", "struct",
    "lowp", "mediump", "highp", "precision",
];

fn is_valid_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    !RESERVED.contains(&name) && !name.starts_with("gl_") && !name.contains("__")
}

fn user_target(doc: &mut Doc, pos: Position) -> Option<(SymbolKey, String, Range)> {
    let path = doc.path.clone();
    let analysis = doc.ensure_analysis()?;
    let (symbol, range) = symbol_at(analysis, &path, ShaderPosition::new(pos.line, pos.character))?;
    let key = key_of(&symbol)?;
    if !matches!(&key, SymbolKey::User { path: file, .. } if *file == path) {
        return None;
    }
    Some((key, symbol.label.clone(), shader_range(&range)))
}

pub fn references(doc: &mut Doc, pos: Position, include_declaration: bool) -> Vec<Location> {
    let path = doc.path.clone();
    let Some((key, _, _)) = user_target(doc, pos) else {
        return vec![];
    };
    let Ok(uri) = Url::from_file_path(&path) else {
        return vec![];
    };
    let Some(analysis) = doc.ensure_analysis() else {
        return vec![];
    };
    occurrences(analysis, &path, &key)
        .into_iter()
        .filter(|occurrence| include_declaration || !occurrence.declaration)
        .map(|occurrence| Location {
            uri: uri.clone(),
            range: shader_range(&occurrence.range),
        })
        .collect()
}

pub fn document_highlights(doc: &mut Doc, pos: Position) -> Vec<DocumentHighlight> {
    let path = doc.path.clone();
    let Some((key, _, _)) = user_target(doc, pos) else {
        return vec![];
    };
    let Some(analysis) = doc.ensure_analysis() else {
        return vec![];
    };
    occurrences(analysis, &path, &key)
        .into_iter()
        .map(|occurrence| DocumentHighlight {
            range: shader_range(&occurrence.range),
            kind: Some(if occurrence.write {
                DocumentHighlightKind::WRITE
            } else {
                DocumentHighlightKind::READ
            }),
        })
        .collect()
}

pub fn prepare_rename(doc: &mut Doc, pos: Position) -> Option<PrepareRenameResponse> {
    let (_, label, range) = user_target(doc, pos)?;
    if label.starts_with("gl_") || label.is_empty() {
        return None;
    }
    Some(PrepareRenameResponse::RangeWithPlaceholder {
        range,
        placeholder: label,
    })
}

pub fn rename(doc: &mut Doc, pos: Position, new_name: &str) -> Option<WorkspaceEdit> {
    if !is_valid_identifier(new_name) {
        return None;
    }
    let (key, old_name, _) = user_target(doc, pos)?;
    if old_name == new_name {
        return None;
    }
    let path = doc.path.clone();
    let uri = Url::from_file_path(&path).ok()?;
    let analysis = doc.ensure_analysis()?;
    // 不能与同文件中已有的其他声明重名。
    let collision = iter_symbols(&analysis.symbols).any(|symbol| {
        symbol.label == new_name
            && matches!(&symbol.mode, ShaderSymbolMode::Runtime(runtime) if runtime.file_path == path)
            && key_of(symbol).as_ref() != Some(&key)
    });
    if collision {
        return None;
    }
    let edits: Vec<TextEdit> = occurrences(analysis, &path, &key)
        .into_iter()
        .map(|occurrence| TextEdit {
            range: shader_range(&occurrence.range),
            new_text: new_name.to_owned(),
        })
        .collect();
    if edits.is_empty() {
        return None;
    }
    let mut changes: HashMap<Url, Vec<TextEdit>> = HashMap::new();
    changes.insert(uri, edits);
    Some(WorkspaceEdit {
        changes: Some(changes),
        ..Default::default()
    })
}
