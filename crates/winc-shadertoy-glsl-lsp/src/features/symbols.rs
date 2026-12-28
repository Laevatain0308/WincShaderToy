//! 文档符号（带函数参数与结构体成员的层级）与折叠范围。

use std::collections::HashSet;

use lsp_types::{DocumentSymbol, FoldingRange, SymbolKind};
use shader_sense::position::{ShaderPosition, ShaderRange};
use shader_sense::symbols::symbols::{ShaderSymbolData, ShaderSymbolMode};

use super::{language, shader_range};
use crate::analysis::Doc;

struct Node {
    name: String,
    detail: Option<String>,
    kind: SymbolKind,
    selection: ShaderRange,
    full: ShaderRange,
    children: Vec<Node>,
}

fn min_position(a: &ShaderPosition, b: &ShaderPosition) -> ShaderPosition {
    if (a.line, a.pos) <= (b.line, b.pos) {
        a.clone()
    } else {
        b.clone()
    }
}

fn max_position(a: &ShaderPosition, b: &ShaderPosition) -> ShaderPosition {
    if (a.line, a.pos) >= (b.line, b.pos) {
        a.clone()
    } else {
        b.clone()
    }
}

fn contains(outer: &ShaderRange, pos: &ShaderPosition) -> bool {
    (pos.line, pos.pos) >= (outer.start.line, outer.start.pos)
        && (pos.line, pos.pos) <= (outer.end.line, outer.end.pos)
}

impl Node {
    fn sort(&mut self) {
        self.children
            .sort_by(|a, b| (a.selection.start.line, a.selection.start.pos).cmp(&(b.selection.start.line, b.selection.start.pos)));
        for child in &mut self.children {
            child.sort();
            self.full.end = max_position(&self.full.end, &child.full.end);
        }
        self.full.start = min_position(&self.full.start, &self.selection.start);
        self.full.end = max_position(&self.full.end, &self.selection.end);
    }

    #[allow(deprecated)]
    fn into_lsp(self) -> DocumentSymbol {
        DocumentSymbol {
            name: self.name,
            detail: self.detail,
            kind: self.kind,
            tags: None,
            deprecated: None,
            range: shader_range(&self.full),
            selection_range: shader_range(&self.selection),
            children: if self.children.is_empty() {
                None
            } else {
                Some(self.children.into_iter().map(Node::into_lsp).collect())
            },
        }
    }
}

pub fn document_symbols(doc: &mut Doc) -> Vec<DocumentSymbol> {
    let path = doc.path.clone();
    let Some(analysis) = doc.ensure_analysis() else {
        return vec![];
    };
    let mut nodes: Vec<Node> = Vec::new();
    let mut function_ranges: Vec<ShaderRange> = Vec::new();
    let mut param_ranges: HashSet<(u32, u32)> = HashSet::new();

    // 函数（含参数与函数体内的局部变量）。
    for symbol in &analysis.symbols.functions {
        let ShaderSymbolMode::Runtime(runtime) = &symbol.mode else {
            continue;
        };
        if runtime.file_path != path || symbol.label.is_empty() {
            continue;
        }
        let ShaderSymbolData::Functions { signatures } = &symbol.data else {
            continue;
        };
        let mut full = runtime.range.clone();
        if let Some(scope) = &runtime.scope {
            full.start = min_position(&full.start, &scope.range.start);
            full.end = max_position(&full.end, &scope.range.end);
        }
        let mut children: Vec<Node> = Vec::new();
        for signature in signatures {
            for param in &signature.parameters {
                let Some(range) = &param.range else { continue };
                if param.label.is_empty() {
                    continue;
                }
                param_ranges.insert((range.start.line, range.start.pos));
                children.push(Node {
                    name: param.label.clone(),
                    detail: Some(param.ty.clone()),
                    kind: SymbolKind::VARIABLE,
                    selection: range.clone(),
                    full: range.clone(),
                    children: Vec::new(),
                });
            }
        }
        function_ranges.push(full.clone());
        nodes.push(Node {
            name: symbol.label.clone(),
            detail: Some(symbol.format(language()).chars().take(100).collect()),
            kind: SymbolKind::FUNCTION,
            selection: runtime.range.clone(),
            full,
            children,
        });
    }

    // 结构体与 uniform block（成员作为子节点）。
    for symbol in &analysis.symbols.types {
        let ShaderSymbolMode::Runtime(runtime) = &symbol.mode else {
            continue;
        };
        if runtime.file_path != path || symbol.label.is_empty() {
            continue;
        }
        let ShaderSymbolData::Struct { members, .. } = &symbol.data else {
            continue;
        };
        let children: Vec<Node> = members
            .iter()
            .filter_map(|member| {
                let range = member.parameters.range.clone()?;
                Some(Node {
                    name: member.parameters.label.clone(),
                    detail: Some(member.parameters.ty.clone()),
                    kind: SymbolKind::FIELD,
                    selection: range.clone(),
                    full: range,
                    children: Vec::new(),
                })
            })
            .collect();
        nodes.push(Node {
            name: symbol.label.clone(),
            detail: Some("struct".to_owned()),
            kind: SymbolKind::STRUCT,
            selection: runtime.range.clone(),
            full: runtime.range.clone(),
            children,
        });
    }

    // 全局变量/常量；函数体内的局部变量并入所属函数。
    for symbol in analysis
        .symbols
        .variables
        .iter()
        .chain(analysis.symbols.constants.iter())
    {
        let ShaderSymbolMode::Runtime(runtime) = &symbol.mode else {
            continue;
        };
        if runtime.file_path != path || symbol.label.is_empty() {
            continue;
        }
        if param_ranges.contains(&(runtime.range.start.line, runtime.range.start.pos)) {
            continue;
        }
        let kind = match &symbol.data {
            ShaderSymbolData::Constants { .. } => SymbolKind::CONSTANT,
            _ => SymbolKind::VARIABLE,
        };
        let node = Node {
            name: symbol.label.clone(),
            detail: Some(symbol.format(language()).chars().take(100).collect()),
            kind,
            selection: runtime.range.clone(),
            full: runtime.range.clone(),
            children: Vec::new(),
        };
        let parent = function_ranges
            .iter()
            .position(|range| contains(range, &runtime.range.start));
        match parent {
            Some(index) => nodes[index].children.push(node),
            None => nodes.push(node),
        }
    }

    // 更新函数范围：先排好顺序再计算最终范围。
    nodes.sort_by(|a, b| {
        (a.selection.start.line, a.selection.start.pos)
            .cmp(&(b.selection.start.line, b.selection.start.pos))
    });
    nodes.into_iter().map(|mut node| {
        node.sort();
        node.into_lsp()
    }).collect()
}

pub fn folding_ranges(doc: &Doc) -> Vec<FoldingRange> {
    let mut ranges: Vec<FoldingRange> = Vec::new();
    let lines: Vec<&str> = doc.text.split('\n').collect();
    // 括号块。
    let mut stack: Vec<u32> = Vec::new();
    let mut in_block = false;
    let mut in_string = false;
    for (index, line) in lines.iter().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if in_block {
                if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    in_block = false;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if in_string {
                if chars[i] == '\\' {
                    i += 2;
                    continue;
                }
                if chars[i] == '"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }
            match chars[i] {
                '/' if chars.get(i + 1) == Some(&'/') => break,
                '/' if chars.get(i + 1) == Some(&'*') => {
                    in_block = true;
                    i += 2;
                    continue;
                }
                '"' => in_string = true,
                '{' => stack.push(index as u32),
                '}' => {
                    if let Some(start) = stack.pop() {
                        if index as u32 > start {
                            ranges.push(FoldingRange {
                                start_line: start,
                                end_line: index as u32,
                                ..Default::default()
                            });
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
    // 跨行块注释。
    let mut comment_start: Option<u32> = None;
    for (index, line) in lines.iter().enumerate() {
        let mut rest = *line;
        loop {
            match comment_start {
                None => match rest.find("/*") {
                    Some(at) => {
                        comment_start = Some(index as u32);
                        rest = &rest[at + 2..];
                    }
                    None => break,
                },
                Some(start) => match rest.find("*/") {
                    Some(at) => {
                        if index as u32 > start {
                            ranges.push(FoldingRange {
                                start_line: start,
                                end_line: index as u32,
                                ..Default::default()
                            });
                        }
                        comment_start = None;
                        rest = &rest[at + 2..];
                    }
                    None => break,
                },
            }
        }
    }
    // 连续单行注释。
    let mut run_start: Option<u32> = None;
    let mut run_end: u32 = 0;
    for (index, line) in lines.iter().enumerate() {
        let is_comment = line.trim_start().starts_with("//");
        if is_comment {
            if run_start.is_none() {
                run_start = Some(index as u32);
            }
            run_end = index as u32;
        } else {
            if let Some(start) = run_start.take() {
                if run_end > start {
                    ranges.push(FoldingRange {
                        start_line: start,
                        end_line: run_end,
                        ..Default::default()
                    });
                }
            }
        }
    }
    if let Some(start) = run_start {
        if run_end > start {
            ranges.push(FoldingRange {
                start_line: start,
                end_line: run_end,
                ..Default::default()
            });
        }
    }
    ranges.sort_by_key(|range| (range.start_line, range.end_line));
    ranges.dedup_by_key(|range| (range.start_line, range.end_line));
    ranges
}
