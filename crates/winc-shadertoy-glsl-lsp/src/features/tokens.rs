//! 语义高亮：遍历标识符叶子，按声明索引与作用域解析结果着色。

use std::collections::HashMap;

use lsp_types::{SemanticToken, SemanticTokens};
use shader_sense::position::ShaderPosition;
use shader_sense::symbols::symbols::{ShaderSymbolData, ShaderSymbolMode};

use crate::analysis::{
    Doc, MOD_DECLARATION, TOK_VARIABLE, classify, find_symbols_at, for_each_identifier,
    iter_symbols,
};

pub fn semantic_tokens(doc: &mut Doc) -> SemanticTokens {
    let path = doc.path.clone();
    let empty = SemanticTokens {
        result_id: None,
        data: vec![],
    };
    let Some(analysis) = doc.ensure_analysis() else {
        return empty;
    };
    let text = analysis.module.content.as_str();
    let mut declarations: HashMap<(u32, u32), (u32, u32)> = HashMap::new();
    for symbol in iter_symbols(&analysis.symbols) {
        if matches!(symbol.data, ShaderSymbolData::CallExpression { .. }) {
            continue;
        }
        let ShaderSymbolMode::Runtime(runtime) = &symbol.mode else {
            continue;
        };
        if runtime.file_path != path {
            continue;
        }
        let Some((ty, mods)) = classify(symbol) else { continue };
        declarations.insert(
            (runtime.range.start.line, runtime.range.start.pos),
            (ty, mods),
        );
        // 结构体成员的声明也上一份变量着色。
        if let ShaderSymbolData::Struct { members, .. } = &symbol.data {
            for member in members {
                if let Some(range) = &member.parameters.range {
                    declarations.insert(
                        (range.start.line, range.start.pos),
                        (TOK_VARIABLE, MOD_DECLARATION),
                    );
                }
            }
        }
    }
    let mut tokens: Vec<(u32, u32, u32, u32, u32)> = Vec::new();
    for_each_identifier(&analysis.module, text, &analysis.line_index, |word, start, end, _| {
        let len = end.pos - start.pos;
        if let Some(&(ty, mods)) = declarations.get(&(start.line, start.pos)) {
            tokens.push((start.line, start.pos, len, ty, mods));
            return;
        }
        let lookup = ShaderPosition::new(start.line, end.pos);
        let symbols = find_symbols_at(analysis, &path, word, lookup);
        if let Some(symbol) = symbols.first() {
            if let Some((ty, _)) = classify(symbol) {
                tokens.push((start.line, start.pos, len, ty, 0));
            }
        }
    });
    tokens.sort();
    tokens.dedup();
    let mut data = Vec::with_capacity(tokens.len());
    let mut prev_line = 0u32;
    let mut prev_col = 0u32;
    for (line, col, len, ty, mods) in tokens {
        let delta_line = line - prev_line;
        let delta_start = if delta_line == 0 { col - prev_col } else { col };
        data.push(SemanticToken {
            delta_line,
            delta_start,
            length: len,
            token_type: ty,
            token_modifiers_bitset: mods,
        });
        prev_line = line;
        prev_col = col;
    }
    SemanticTokens {
        result_id: None,
        data,
    }
}
