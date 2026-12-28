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

pub struct Analysis {
    pub module: ShaderModule,
    pub symbols: ShaderSymbolList,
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
    Some(Analysis {
        module,
        symbols: list,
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

pub fn find_symbols_at(
    symbols: &ShaderSymbolList,
    path: &Path,
    label: &str,
    pos: ShaderPosition,
) -> Vec<ShaderSymbol> {
    let file_pos = ShaderFilePosition::new(path.to_path_buf(), pos.line, pos.pos);
    let list = symbols.as_ref();
    list.find_symbols_at(label, &file_pos)
        .into_iter()
        .cloned()
        .collect()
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
    let decls = declarations(&analysis.symbols, path);
    if let Some(symbol) = decls.get(&(range.start.line, range.start.pos)) {
        return Some(((*symbol).clone(), range));
    }
    let lookup = ShaderPosition::new(range.start.line, range.end.pos);
    let symbols = find_symbols_at(&analysis.symbols, path, &word, lookup);
    let symbol = symbols
        .iter()
        .find(|symbol| {
            matches!(&symbol.mode, ShaderSymbolMode::Runtime(runtime) if runtime.file_path == path)
        })
        .or_else(|| symbols.first())?
        .clone();
    Some((symbol, range))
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

/// 声明位置到符号的索引。为 `Analysis` 缓存一份，避免每次请求重建。
pub struct Declarations<'a> {
    map: HashMap<(u32, u32), &'a ShaderSymbol>,
}

impl<'a> Declarations<'a> {
    pub fn get(&self, key: &(u32, u32)) -> Option<&'a ShaderSymbol> {
        self.map.get(key).copied()
    }
}

pub fn declarations<'a>(
    symbols: &'a ShaderSymbolList,
    path: &Path,
) -> Declarations<'a> {
    let mut map: HashMap<(u32, u32), &'a ShaderSymbol> = HashMap::new();
    for symbol in iter_symbols(symbols) {
        if matches!(symbol.data, ShaderSymbolData::CallExpression { .. }) {
            continue;
        }
        if let ShaderSymbolMode::Runtime(runtime) = &symbol.mode {
            if runtime.file_path == path {
                map.entry((runtime.range.start.line, runtime.range.start.pos))
                    .or_insert(symbol);
            }
        }
    }
    Declarations { map }
}

/// 遍历语法树中的标识符叶子节点，回调 (文本, 起止位置)。
pub fn for_each_identifier(
    module: &ShaderModule,
    text: &str,
    mut visit: impl FnMut(&str, ShaderPosition, ShaderPosition),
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
                    if let (Ok(start), Ok(end)) = (
                        ShaderPosition::from_byte_offset(text, range.start),
                        ShaderPosition::from_byte_offset(text, range.end),
                    ) {
                        if start.line == end.line && end.pos > start.pos {
                            visit(&text[range], start, end);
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
    let declarations = declarations(&analysis.symbols, path);
    let text = &analysis.module.content;
    let mut found: Vec<Occurrence> = Vec::new();
    for_each_identifier(&analysis.module, text, |word, start, end| {
        let range = ShaderRange::new(start.clone(), end.clone());
        let declaration = declarations.get(&(start.line, start.pos)).is_some();
        let key = if let Some(symbol) = declarations.get(&(start.line, start.pos)) {
            key_of(symbol)
        } else {
            let mut lookup = start.clone();
            lookup.pos = end.pos;
            find_symbols_at(&analysis.symbols, path, word, lookup)
                .first()
                .and_then(key_of)
        };
        if key.as_ref() != Some(target) {
            return;
        }
        let write = declaration || is_assignment_target(text, &end);
        found.push(Occurrence {
            range,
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
fn is_assignment_target(text: &str, end: &ShaderPosition) -> bool {
    let Some(line) = text.lines().nth(end.line as usize) else {
        return false;
    };
    let rest: String = line.chars().skip(end.pos as usize).collect();
    let rest = rest.trim_start();
    rest.starts_with('=')
        && !rest.starts_with("==")
        || rest.starts_with("+=")
        || rest.starts_with("-=")
        || rest.starts_with("*=")
        || rest.starts_with("/=")
}
