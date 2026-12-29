//! 文档分析：tree-sitter 符号表（含内置库、函数参数、ShaderToy 隐式 uniform）、
//! 声明索引、符号解析与标识符遍历。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use shader_sense::position::{ShaderFilePosition, ShaderPosition, ShaderRange};
use shader_sense::shader::{
    GlslShadingLanguageTag, ShaderParams, ShaderStage, ShadingLanguage,
};
use shader_sense::symbols::intrinsics::ShaderIntrinsics;
use shader_sense::symbols::shader_module::ShaderModule;
use shader_sense::symbols::shader_module_parser::ShaderModuleParser;
use shader_sense::symbols::symbol_list::ShaderSymbolList;
use shader_sense::symbols::symbol_provider::{default_include_callback, SymbolProvider};
use shader_sense::symbols::symbols::{
    ShaderSymbol, ShaderSymbolData, ShaderSymbolIntrinsic, ShaderSymbolMode, ShaderSymbolRuntime,
};

use crate::log::log;
use crate::shadertoy;

thread_local! {
    static PROVIDER: SymbolProvider = SymbolProvider::glsl();
}

pub const TOK_TYPE: u32 = 0;
pub const TOK_STRUCT: u32 = 1;
pub const TOK_FUNCTION: u32 = 2;
pub const TOK_VARIABLE: u32 = 3;
pub const MOD_DECLARATION: u32 = 1 << 0;
pub const MOD_DEFINITION: u32 = 1 << 1;
pub const MOD_READONLY: u32 = 1 << 2;

pub fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn stage_for_path(path: &Path) -> Option<ShaderStage> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "vert" | "vs" => ShaderStage::Vertex,
        "frag" | "fs" => ShaderStage::Fragment,
        "comp" => ShaderStage::Compute,
        "geom" => ShaderStage::Geometry,
        "tesc" => ShaderStage::TesselationControl,
        "tese" => ShaderStage::TesselationEvaluation,
        _ => return None,
    })
}

pub struct Doc {
    pub text: String,
    pub version: Option<i64>,
    pub path: PathBuf,
    pub analysis: Option<Analysis>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolCategory {
    Types,
    Constants,
    Variables,
    CallExpression,
    Functions,
    Keywords,
    Macros,
    Includes,
}

const CATEGORY_ORDER: [SymbolCategory; 8] = [
    SymbolCategory::Types,
    SymbolCategory::Constants,
    SymbolCategory::Variables,
    SymbolCategory::CallExpression,
    SymbolCategory::Functions,
    SymbolCategory::Keywords,
    SymbolCategory::Macros,
    SymbolCategory::Includes,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SymbolRef {
    category: SymbolCategory,
    index: usize,
}

impl SymbolRef {
    fn symbol<'a>(self, list: &'a ShaderSymbolList) -> &'a ShaderSymbol {
        let slice = match self.category {
            SymbolCategory::Types => &list.types,
            SymbolCategory::Constants => &list.constants,
            SymbolCategory::Variables => &list.variables,
            SymbolCategory::CallExpression => &list.call_expression,
            SymbolCategory::Functions => &list.functions,
            SymbolCategory::Keywords => &list.keywords,
            SymbolCategory::Macros => &list.macros,
            SymbolCategory::Includes => &list.includes,
        };
        &slice[self.index]
    }
}

/// 预计算的行起始字节偏移，避免每次标识符都从文件开头扫描（shader-sense 的
/// `ShaderPosition::from_byte_offset` 每次都会从文件开头逐行计数）。
pub struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    pub fn new(text: &str) -> Self {
        let mut starts = vec![0];
        for (index, byte) in text.as_bytes().iter().enumerate() {
            if *byte == b'\n' {
                starts.push(index + 1);
            }
        }
        Self { starts }
    }

    pub fn position(&self, text: &str, byte_offset: usize) -> Option<ShaderPosition> {
        if byte_offset > text.len() || !text.is_char_boundary(byte_offset) {
            return None;
        }
        let line = match self.starts.binary_search(&byte_offset) {
            Ok(index) => index,
            Err(index) => index.saturating_sub(1),
        };
        let start = *self.starts.get(line)?;
        if start > byte_offset {
            return None;
        }
        let column = text[start..byte_offset].chars().count() as u32;
        Some(ShaderPosition::new(line as u32, column))
    }
}

pub struct Analysis {
    pub module: ShaderModule,
    pub symbols: ShaderSymbolList,
    pub line_index: LineIndex,
    /// 标签 → 符号引用索引，避免每次查找都扫描全部内置与用户符号。
    labels: HashMap<String, Vec<SymbolRef>>,
    /// 当前文件声明位置 → 符号引用索引。
    declarations: HashMap<(u32, u32), SymbolRef>,
}

impl Analysis {
    pub fn symbol(&self, reference: SymbolRef) -> &ShaderSymbol {
        reference.symbol(&self.symbols)
    }

    pub fn declaration_at(&self, line: u32, column: u32) -> Option<&ShaderSymbol> {
        self.declarations
            .get(&(line, column))
            .map(|reference| self.symbol(*reference))
    }
}

fn build_indices(
    list: &ShaderSymbolList,
    path: &Path,
) -> (HashMap<String, Vec<SymbolRef>>, HashMap<(u32, u32), SymbolRef>) {
    let mut labels: HashMap<String, Vec<SymbolRef>> = HashMap::new();
    let mut declarations: HashMap<(u32, u32), SymbolRef> = HashMap::new();
    for category in CATEGORY_ORDER {
        let slice: &[ShaderSymbol] = match category {
            SymbolCategory::Types => &list.types,
            SymbolCategory::Constants => &list.constants,
            SymbolCategory::Variables => &list.variables,
            SymbolCategory::CallExpression => &list.call_expression,
            SymbolCategory::Functions => &list.functions,
            SymbolCategory::Keywords => &list.keywords,
            SymbolCategory::Macros => &list.macros,
            SymbolCategory::Includes => &list.includes,
        };
        for (index, symbol) in slice.iter().enumerate() {
            let reference = SymbolRef { category, index };
            if !symbol.is_transient() {
                labels
                    .entry(symbol.label.clone())
                    .or_default()
                    .push(reference);
            }
            if category == SymbolCategory::CallExpression {
                continue;
            }
            if let ShaderSymbolMode::Runtime(runtime) = &symbol.mode
                && runtime.file_path == path
            {
                declarations
                    .entry((runtime.range.start.line, runtime.range.start.pos))
                    .or_insert(reference);
            }
        }
    }
    (labels, declarations)
}

/// 与 shader-sense `is_symbol_defined_at` 相同的可见性规则。
fn symbol_visible_at(
    symbol: &ShaderSymbol,
    file_path: &Path,
    position: &ShaderPosition,
    cursor_namespace: &[String],
) -> bool {
    if symbol.is_transient() {
        return false;
    }
    match &symbol.mode {
        ShaderSymbolMode::Intrinsic(_) | ShaderSymbolMode::RuntimeContext(_) => true,
        ShaderSymbolMode::Runtime(runtime) => {
            let mut namespace = cursor_namespace.iter();
            let is_in_namespace = runtime
                .scope_stack
                .iter()
                .filter_map(|scope| scope.namespace.as_ref())
                .all(|scope_namespace| namespace.next() == Some(scope_namespace));
            if !is_in_namespace {
                return false;
            }
            if runtime.file_path.as_os_str() == file_path.as_os_str() {
                let defined_before = if runtime.range.start.line == position.line {
                    position.pos > runtime.range.start.pos
                } else {
                    position.line > runtime.range.start.line
                };
                defined_before
                    && runtime
                        .scope_stack
                        .iter()
                        .filter(|scope| scope.namespace.is_none())
                        .all(|scope| {
                            let start = (scope.range.start.line, scope.range.start.pos);
                            let end = (scope.range.end.line, scope.range.end.pos);
                            let at = (position.line, position.pos);
                            at >= start && at <= end
                        })
            } else {
                runtime
                    .scope_stack
                    .iter()
                    .all(|scope| scope.namespace.is_some())
            }
        }
    }
}

/// 按标签索引 + 作用域可见性查找符号，不扫描整个符号表。
pub fn find_symbols_at<'a>(
    analysis: &'a Analysis,
    file_path: &Path,
    label: &str,
    position: ShaderPosition,
) -> Vec<&'a ShaderSymbol> {
    let Some(candidates) = analysis.labels.get(label) else {
        return Vec::new();
    };
    let namespace = if analysis.symbols.namespaces.is_empty() {
        Vec::new()
    } else {
        let file_pos = ShaderFilePosition::new(
            file_path.to_path_buf(),
            position.line,
            position.pos,
        );
        analysis.symbols.as_ref().find_namespace_at(&file_pos)
    };
    candidates
        .iter()
        .filter_map(|reference| {
            let symbol = analysis.symbol(*reference);
            symbol_visible_at(symbol, file_path, &position, &namespace).then_some(symbol)
        })
        .collect()
}

impl Doc {
    pub fn new(text: String, version: Option<i64>, path: PathBuf) -> Self {
        Self {
            text,
            version,
            path,
            analysis: None,
        }
    }

    pub fn invalidate(&mut self, text: String, version: Option<i64>) {
        self.text = text;
        self.version = version;
        self.analysis = None;
    }

    pub fn ensure_analysis(&mut self) -> Option<&Analysis> {
        if self.analysis.is_none() {
            let started = std::time::Instant::now();
            self.analysis = build_analysis(&self.path, &self.text);
            log(&format!(
                "analyze {} ok={} in {:.1} ms",
                self.path.display(),
                self.analysis.is_some(),
                started.elapsed().as_secs_f64() * 1000.0
            ));
        }
        self.analysis.as_ref()
    }
}

pub fn build_analysis(path: &Path, text: &str) -> Option<Analysis> {
    let started = std::time::Instant::now();
    let mut parser = ShaderModuleParser::glsl();
    let module = parser.create_module(path, text).ok()?;
    let mut params = ShaderParams::default();
    params.compilation.shader_stage = stage_for_path(path);
    let mut include_cb = default_include_callback::<GlslShadingLanguageTag>;
    let symbols = PROVIDER
        .with(|provider| provider.query_symbols(&module, params.clone(), &mut include_cb, None))
        .ok()?;
    let mut list = ShaderIntrinsics::get(ShadingLanguage::Glsl)
        .get_intrinsics_symbol(&params.compilation)
        .to_owned();
    list.append(symbols.get_all_symbols().to_owned());
    augment_parameters(&mut list);
    let shadertoy = shadertoy::is_shadertoy(text);
    if shadertoy {
        for symbol in shadertoy::builtin_symbols() {
            list.variables.push(symbol);
        }
    }
    for uniform in shadertoy::preprocess_directives(text).1 {
        let start = ShaderPosition::new(uniform.line, uniform.column);
        let end = ShaderPosition::new(
            uniform.line,
            uniform.column + uniform.name.chars().count() as u32,
        );
        list.variables.push(ShaderSymbol {
            label: uniform.name,
            requirement: None,
            data: ShaderSymbolData::Variables {
                ty: uniform.ty,
                count: None,
            },
            mode: ShaderSymbolMode::Runtime(ShaderSymbolRuntime::global(
                path.to_path_buf(),
                ShaderRange::new(start, end),
            )),
        });
    }
    add_missing_keywords(&mut list);
    log(&format!(
        "build_analysis {} in {:.1} ms ({} symbols)",
        path.display(),
        started.elapsed().as_secs_f64() * 1000.0,
        list.variables.len() + list.functions.len() + list.types.len()
    ));
    let line_index = LineIndex::new(&module.content);
    let (labels, declarations) = build_indices(&list, path);
    Some(Analysis {
        module,
        symbols: list,
        line_index,
        labels,
        declarations,
    })
}

/// 把函数参数也登记为作用域内的变量符号，让 hover/补全/语义高亮/重命名能找到参数。
fn augment_parameters(list: &mut ShaderSymbolList) {
    let mut extra: Vec<ShaderSymbol> = Vec::new();
    for function in &list.functions {
        let ShaderSymbolMode::Runtime(runtime) = &function.mode else {
            continue;
        };
        let ShaderSymbolData::Functions { signatures } = &function.data else {
            continue;
        };
        for signature in signatures {
            for param in &signature.parameters {
                let Some(range) = &param.range else { continue };
                if param.label.is_empty() || param.ty.is_empty() {
                    continue;
                }
                let mut scope_stack = runtime.scope_stack.clone();
                if let Some(scope) = &runtime.scope {
                    scope_stack.push(scope.clone());
                }
                extra.push(ShaderSymbol {
                    label: param.label.clone(),
                    requirement: None,
                    data: ShaderSymbolData::Variables {
                        ty: param.ty.clone(),
                        count: None,
                    },
                    mode: ShaderSymbolMode::Runtime(ShaderSymbolRuntime::new(
                        runtime.file_path.clone(),
                        range.clone(),
                        None,
                        scope_stack,
                    )),
                });
            }
        }
    }
    list.variables.extend(extra);
}

/// 内置关键字表缺的控制流关键字补进符号表。
fn add_missing_keywords(list: &mut ShaderSymbolList) {
    const EXTRA: &[(&str, &str)] = &[
        ("return", "Return from the current function."),
        ("continue", "Skip to the next iteration of the loop."),
        ("do", "Start of a do-while loop."),
        ("discard", "Discard the current fragment."),
        ("case", "Switch label."),
        ("default", "Default switch label."),
        ("true", "Boolean true."),
        ("false", "Boolean false."),
        ("void", "No type."),
    ];
    for (label, description) in EXTRA {
        let exists = list
            .keywords
            .iter()
            .chain(list.types.iter())
            .chain(list.constants.iter())
            .any(|symbol| symbol.label == *label);
        if !exists {
            list.keywords.push(ShaderSymbol {
                label: (*label).to_owned(),
                requirement: None,
                data: ShaderSymbolData::Keyword {},
                mode: ShaderSymbolMode::Intrinsic(ShaderSymbolIntrinsic::new(
                    (*description).to_owned(),
                    None,
                )),
            });
        }
    }
}

/// 符号的着色分类：(token 类型, 声明类修饰位)。修饰位只在 `Runtime` 符号上生效。
pub fn classify(symbol: &ShaderSymbol) -> Option<(u32, u32)> {
    let declaration = matches!(symbol.mode, ShaderSymbolMode::Runtime(_));
    let modifier = |m: u32| if declaration { m } else { 0 };
    match &symbol.data {
        ShaderSymbolData::Struct { .. } => {
            Some((TOK_STRUCT, modifier(MOD_DECLARATION | MOD_DEFINITION)))
        }
        ShaderSymbolData::Types { .. } => Some((TOK_TYPE, modifier(MOD_DECLARATION))),
        ShaderSymbolData::Functions { .. } => {
            Some((TOK_FUNCTION, modifier(MOD_DECLARATION | MOD_DEFINITION)))
        }
        ShaderSymbolData::CallExpression { .. } => Some((TOK_FUNCTION, 0)),
        ShaderSymbolData::Constants { .. } => {
            Some((TOK_VARIABLE, modifier(MOD_DECLARATION | MOD_READONLY)))
        }
        ShaderSymbolData::Variables { .. } | ShaderSymbolData::Parameter { .. } => {
            Some((TOK_VARIABLE, modifier(MOD_DECLARATION)))
        }
        ShaderSymbolData::Method { .. } => {
            Some((TOK_FUNCTION, modifier(MOD_DECLARATION)))
        }
        ShaderSymbolData::Enum { .. } => Some((TOK_TYPE, modifier(MOD_DECLARATION))),
        ShaderSymbolData::Keyword {}
        | ShaderSymbolData::Include { .. }
        | ShaderSymbolData::Macro { .. } => None,
    }
}

/// 返回光标处的单词与范围。
pub fn word_info(module: &ShaderModule, pos: ShaderPosition) -> Option<(String, ShaderRange)> {
    let word = PROVIDER
        .with(|provider| provider.get_word_range_at_position(module, &pos))
        .ok()?;
    Some((word.get_word().to_owned(), word.get_range().clone()))
}

/// 遍历符号表各分类的符号。
pub fn iter_symbols(symbols: &ShaderSymbolList) -> impl Iterator<Item = &ShaderSymbol> {
    symbols
        .types
        .iter()
        .chain(symbols.constants.iter())
        .chain(symbols.variables.iter())
        .chain(symbols.call_expression.iter())
        .chain(symbols.functions.iter())
        .chain(symbols.keywords.iter())
        .chain(symbols.macros.iter())
        .chain(symbols.includes.iter())
}

/// 在符号表中按位置解析词法单元对应的符号（声明处优先，其次按作用域解析）。
pub fn symbol_at(
    analysis: &Analysis,
    path: &Path,
    pos: ShaderPosition,
) -> Option<(ShaderSymbol, ShaderRange)> {
    let (word, range) = word_info(&analysis.module, pos)?;
    if let Some(symbol) = analysis.declaration_at(range.start.line, range.start.pos) {
        return Some((symbol.clone(), range));
    }
    let lookup = ShaderPosition::new(range.start.line, range.end.pos);
    let symbols = find_symbols_at(analysis, path, &word, lookup);
    let symbol = symbols
        .iter()
        .copied()
        .find(|symbol| {
            matches!(&symbol.mode, ShaderSymbolMode::Runtime(runtime) if runtime.file_path == path)
        })
        .or_else(|| symbols.first().copied())?;
    Some((symbol.clone(), range))
}

/// 符号的身份：用户符号按声明位置，内置符号按名字。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SymbolKey {
    User { path: PathBuf, line: u32, col: u32 },
    Intrinsic { label: String },
}

pub fn key_of(symbol: &ShaderSymbol) -> Option<SymbolKey> {
    match &symbol.mode {
        ShaderSymbolMode::Runtime(runtime) => {
            if matches!(symbol.data, ShaderSymbolData::CallExpression { .. }) {
                return None;
            }
            Some(SymbolKey::User {
                path: runtime.file_path.clone(),
                line: runtime.range.start.line,
                col: runtime.range.start.pos,
            })
        }
        ShaderSymbolMode::Intrinsic(_) | ShaderSymbolMode::RuntimeContext(_) => {
            Some(SymbolKey::Intrinsic {
                label: symbol.label.clone(),
            })
        }
    }
}

/// 不分配 `SymbolKey` 地判断符号是否就是 `target`。
fn matches_target(symbol: &ShaderSymbol, target: &SymbolKey) -> bool {
    match (&symbol.mode, target) {
        (ShaderSymbolMode::Runtime(runtime), SymbolKey::User { path, line, col }) => {
            !matches!(symbol.data, ShaderSymbolData::CallExpression { .. })
                && runtime.file_path == *path
                && runtime.range.start.line == *line
                && runtime.range.start.pos == *col
        }
        (ShaderSymbolMode::Intrinsic(_) | ShaderSymbolMode::RuntimeContext(_), SymbolKey::Intrinsic { label }) => {
            symbol.label == *label
        }
        _ => false,
    }
}

/// 遍历语法树中的标识符叶子节点，回调 (文本, 起止位置, 结束字节偏移)。
pub fn for_each_identifier(
    module: &ShaderModule,
    text: &str,
    line_index: &LineIndex,
    mut visit: impl FnMut(&str, ShaderPosition, ShaderPosition, usize),
) {
    let root_id = module.tree.root_node().id();
    let mut cursor = module.tree.walk();
    'walk: loop {
        let node = cursor.node();
        if node.child_count() == 0 {
            let kind = node.kind();
            if matches!(
                kind,
                "identifier" | "type_identifier" | "primitive_type" | "field_identifier"
            ) {
                let range = node.byte_range();
                if !range.is_empty() {
                    let end_byte = range.end;
                    if let (Some(start), Some(end)) = (
                        line_index.position(text, range.start),
                        line_index.position(text, end_byte),
                    ) {
                        if start.line == end.line && end.pos > start.pos {
                            visit(&text[range], start, end, end_byte);
                        }
                    }
                }
            }
        }
        if cursor.goto_first_child() {
            continue 'walk;
        }
        loop {
            if cursor.goto_next_sibling() {
                continue 'walk;
            }
            if cursor.goto_parent() {
                if cursor.node().id() == root_id {
                    break 'walk;
                }
            } else {
                break 'walk;
            }
        }
    }
}

/// 一个标识符出现点在文件中的位置与读写属性。
#[derive(Debug, Clone)]
pub struct Occurrence {
    pub range: ShaderRange,
    pub declaration: bool,
    pub write: bool,
}

/// 找出与 `target` 指向同一声明的所有标识符出现位置（当前文件）。
pub fn occurrences(
    analysis: &Analysis,
    path: &Path,
    target: &SymbolKey,
) -> Vec<Occurrence> {
    let text = &analysis.module.content;
    let mut found: Vec<Occurrence> = Vec::new();
    for_each_identifier(&analysis.module, text, &analysis.line_index, |word, start, end, end_byte| {
        let declaration_symbol = analysis.declaration_at(start.line, start.pos);
        let declaration = declaration_symbol.is_some();
        let matches = match declaration_symbol {
            Some(symbol) => matches_target(symbol, target),
            None => {
                let mut lookup = start.clone();
                lookup.pos = end.pos;
                find_symbols_at(analysis, path, word, lookup)
                    .first()
                    .is_some_and(|symbol| matches_target(symbol, target))
            }
        };
        if !matches {
            return;
        }
        let write = declaration || is_assignment_target(text, end_byte);
        found.push(Occurrence {
            range: ShaderRange::new(start, end),
            declaration,
            write,
        });
    });
    found.sort_by(|a, b| {
        (a.range.start.line, a.range.start.pos).cmp(&(b.range.start.line, b.range.start.pos))
    });
    found.dedup_by(|a, b| {
        a.range.start.line == b.range.start.line && a.range.start.pos == b.range.start.pos
    });
    found
}

/// 标识符之后是否紧跟赋值号（`=` 而不是 `==`），视为写入。
fn is_assignment_target(text: &str, end_byte: usize) -> bool {
    let Some(rest) = text.get(end_byte..) else {
        return false;
    };
    let rest = rest.split('\n').next().unwrap_or("").trim_start();
    (rest.starts_with('=') && !rest.starts_with("=="))
        || rest.starts_with("+=")
        || rest.starts_with("-=")
        || rest.starts_with("*=")
        || rest.starts_with("/=")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_index_maps_byte_offsets_to_line_and_char_column() {
        let text = "alpha\nβeta\nx";
        let index = LineIndex::new(text);
        assert_eq!(index.position(text, 0), Some(ShaderPosition::new(0, 0)));
        assert_eq!(index.position(text, 5), Some(ShaderPosition::new(0, 5)));
        assert_eq!(index.position(text, 6), Some(ShaderPosition::new(1, 0)));
        // β 占 2 个 UTF-8 字节，但列号按 Unicode 标量计。
        assert_eq!(index.position(text, 8), Some(ShaderPosition::new(1, 1)));
        assert_eq!(index.position(text, 11), Some(ShaderPosition::new(1, 4)));
        assert_eq!(index.position(text, text.len()), Some(ShaderPosition::new(2, 1)));
        assert_eq!(index.position(text, text.len() + 1), None);
        // 落在 UTF-8 字符中间时返回 None。
        assert_eq!(index.position(text, 7), None);
    }
}
