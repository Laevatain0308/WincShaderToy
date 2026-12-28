//! 补全：作用域内的用户符号与内置符号、结构体成员、向量 swizzle。

use lsp_types::{
    CompletionItem, CompletionItemKind, Documentation, MarkupContent, MarkupKind, Position,
};
use shader_sense::position::ShaderPosition;
use shader_sense::symbols::symbols::{
    ShaderSymbol, ShaderSymbolData, ShaderSymbolMode, ShaderSymbolType,
};

use super::language;
use crate::analysis::{Doc, find_symbols_at};

fn completion_kind(symbol: &ShaderSymbol) -> CompletionItemKind {
    match symbol.get_type() {
        ShaderSymbolType::Types => CompletionItemKind::STRUCT,
        ShaderSymbolType::Constants => CompletionItemKind::CONSTANT,
        ShaderSymbolType::Variables => CompletionItemKind::VARIABLE,
        ShaderSymbolType::Functions => CompletionItemKind::FUNCTION,
        ShaderSymbolType::Keyword => CompletionItemKind::KEYWORD,
        ShaderSymbolType::Macros => CompletionItemKind::CONSTANT,
        ShaderSymbolType::Include => CompletionItemKind::FILE,
        ShaderSymbolType::CallExpression => CompletionItemKind::FUNCTION,
    }
}

fn completion_doc(symbol: &ShaderSymbol) -> Documentation {
    let sig = symbol.format(language());
    let mut value = format!("```glsl\n{sig}\n```");
    if let ShaderSymbolMode::Intrinsic(intrinsic) = &symbol.mode {
        if !intrinsic.description.is_empty() {
            value.push_str("\n\n");
            value.push_str(&intrinsic.description);
        }
        if let Some(link) = &intrinsic.link {
            value.push_str(&format!("\n\n[Online documentation]({link})"));
        }
    }
    Documentation::MarkupContent(MarkupContent {
        kind: MarkupKind::Markdown,
        value,
    })
}

pub fn completion_item(symbol: &ShaderSymbol) -> CompletionItem {
    let sig = symbol.format(language());
    let detail: String = sig.chars().take(120).collect();
    CompletionItem {
        label: symbol.label.clone(),
        kind: Some(completion_kind(symbol)),
        detail: Some(detail),
        documentation: Some(completion_doc(symbol)),
        ..Default::default()
    }
}

fn word_before_dot(text: &str, offset: usize) -> Option<String> {
    let before = &text[..offset];
    let stem = before
        .trim_end_matches(|c: char| c.is_alphanumeric() || c == '_')
        .strip_suffix('.')?
        .trim_end();
    let base: String = stem
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    if base.is_empty() { None } else { Some(base) }
}

fn vector_components(ty: &str) -> Option<(usize, &'static str)> {
    let (prefix, size) = if let Some(rest) = ty.strip_prefix('i') {
        ("ivec", rest)
    } else if let Some(rest) = ty.strip_prefix('u') {
        ("uvec", rest)
    } else if let Some(rest) = ty.strip_prefix('b') {
        ("bvec", rest)
    } else {
        ("vec", ty)
    };
    let n = match size {
        "vec2" => 2,
        "vec3" => 3,
        "vec4" => 4,
        _ => return None,
    };
    Some((n, prefix))
}

fn generate_swizzles(
    chars: &[char],
    n: usize,
    prefix: &str,
    current: &mut Vec<char>,
    items: &mut Vec<CompletionItem>,
) {
    if !current.is_empty() {
        let label: String = current.iter().collect();
        let ty = match current.len() {
            1 => "float".to_owned(),
            len => format!("{prefix}{len}"),
        };
        items.push(CompletionItem {
            label,
            kind: Some(CompletionItemKind::FIELD),
            detail: Some(ty),
            sort_text: Some(format!("0{}", 100 - current.len())),
            ..Default::default()
        });
    }
    if current.len() == n {
        return;
    }
    for &ch in chars {
        current.push(ch);
        generate_swizzles(chars, n, prefix, current, items);
        current.pop();
    }
}

fn member_completions(doc: &mut Doc, pos: Position) -> Option<Vec<CompletionItem>> {
    let offset = ShaderPosition::new(pos.line, pos.character)
        .to_byte_offset(&doc.text)
        .ok()?;
    let base = word_before_dot(&doc.text, offset)?;
    let path = doc.path.clone();
    let analysis = doc.ensure_analysis()?;
    let symbols = find_symbols_at(
        &analysis.symbols,
        &path,
        &base,
        ShaderPosition::new(pos.line, pos.character),
    );
    let ty_name = symbols.iter().find_map(|symbol| match &symbol.data {
        ShaderSymbolData::Variables { ty, .. } | ShaderSymbolData::Parameter { ty, .. } => {
            Some(ty.clone())
        }
        ShaderSymbolData::Constants { ty, .. } => Some(ty.clone()),
        _ => None,
    })?;
    let mut items = Vec::new();
    if let Some((n, prefix)) = vector_components(&ty_name) {
        for set in ["xyzw", "rgba", "stpq"] {
            let chars: Vec<char> = set.chars().take(n).collect();
            generate_swizzles(&chars, n, prefix, &mut Vec::new(), &mut items);
        }
        return Some(items);
    }
    let ty_symbol = {
        let list = analysis.symbols.as_ref();
        list.find_type_symbol(&ty_name).cloned()
    };
    if let Some(symbol) = ty_symbol {
        if let ShaderSymbolData::Struct { members, methods, .. } = &symbol.data {
            for member in members {
                items.push(CompletionItem {
                    label: member.parameters.label.clone(),
                    kind: Some(CompletionItemKind::FIELD),
                    detail: Some(member.parameters.ty.clone()),
                    documentation: Some(Documentation::String(
                        member.parameters.description.clone(),
                    )),
                    ..Default::default()
                });
            }
            for method in methods {
                items.push(CompletionItem {
                    label: method.label.clone(),
                    kind: Some(CompletionItemKind::METHOD),
                    detail: Some(
                        method
                            .signature
                            .format(&method.label, language()),
                    ),
                    ..Default::default()
                });
            }
        }
    }
    Some(items)
}

pub fn completion(doc: &mut Doc, pos: Position) -> Vec<CompletionItem> {
    if let Some(items) = member_completions(doc, pos) {
        return items;
    }
    let path = doc.path.clone();
    let Some(analysis) = doc.ensure_analysis() else {
        return vec![];
    };
    let file_pos =
        shader_sense::position::ShaderFilePosition::new(path, pos.line, pos.character);
    let mut list = analysis.symbols.as_ref();
    list.retain_scoped_symbol(&file_pos);
    list.iter()
        .filter(|symbol| {
            !symbol.label.is_empty()
                && !symbol.is_transient()
                && !matches!(symbol.data, ShaderSymbolData::Include { .. })
        })
        .map(completion_item)
        .collect()
}
