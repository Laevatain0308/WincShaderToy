//! Experiment: minimal GLSL LSP server in Rust on top of `shader-sense`.
//!
//! Validates that a Rust implementation can cover the webgl-glsl-editor feature set
//! on Winc's LSP client:
//! - position encoding `utf-32` (Winc negotiates it; shader-sense positions are char counts)
//! - semanticTokens with legend type/struct/function/variable + declaration/definition/readonly
//! - completion (intrinsics + scoped user symbols + swizzles + struct members)
//! - hover, signatureHelp, documentSymbol, foldingRange, definition, pull diagnostics

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use lsp_server::{Connection, Message, Notification, Request, Response};
use lsp_types::*;
use shader_sense::position::{ShaderFilePosition, ShaderPosition, ShaderRange};
use shader_sense::shader::{
    GlslShadingLanguageTag, GlslSpirvVersion, GlslTargetClient, ShaderParams, ShadingLanguage,
};
use shader_sense::shader_error::ShaderDiagnosticSeverity;
use shader_sense::symbols::intrinsics::ShaderIntrinsics;
use shader_sense::symbols::shader_module::ShaderModule;
use shader_sense::symbols::shader_module_parser::ShaderModuleParser;
use shader_sense::symbols::symbol_list::ShaderSymbolList;
use shader_sense::symbols::symbol_provider::{default_include_callback, SymbolProvider};
use shader_sense::symbols::symbols::{
    ShaderSymbol, ShaderSymbolData, ShaderSymbolMode, ShaderSymbolType,
};
use shader_sense::validator::validator::Validator;

thread_local! {
    static PROVIDER: SymbolProvider = SymbolProvider::glsl();
}

fn log(line: &str) {
    use std::io::Write as _;
    if let Ok(home) = std::env::var("HOME") {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(Path::new(&home).join("glsl-rust-lsp.log"))
        {
            let _ = writeln!(f, "{}", line);
        }
    }
}

struct Analysis {
    module: ShaderModule,
    symbols: ShaderSymbolList,
}

struct Doc {
    text: String,
    version: Option<i64>,
    path: PathBuf,
    analysis: Option<Analysis>,
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn build_analysis(path: &Path, text: &str) -> Option<Analysis> {
    let mut parser = ShaderModuleParser::glsl();
    let module = parser.create_module(path, text).ok()?;
    let params = ShaderParams::default();
    let mut include_cb = default_include_callback::<GlslShadingLanguageTag>;
    let symbols = PROVIDER
        .with(|provider| provider.query_symbols(&module, params.clone(), &mut include_cb, None))
        .ok()?;
    let mut list = ShaderIntrinsics::get(ShadingLanguage::Glsl)
        .get_intrinsics_symbol(&params.compilation)
        .to_owned();
    list.append(symbols.get_all_symbols().to_owned());
    Some(Analysis { module, symbols: list })
}

impl Doc {
    fn ensure_analysis(&mut self) -> Option<&Analysis> {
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

fn shader_range(range: &ShaderRange) -> Range {
    Range {
        start: Position::new(range.start.line, range.start.pos),
        end: Position::new(range.end.line, range.end.pos),
    }
}

fn file_position(path: &Path, pos: Position) -> ShaderFilePosition {
    ShaderFilePosition::new(path.to_path_buf(), pos.line, pos.character)
}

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
    let sig = symbol.format(ShadingLanguage::Glsl);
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

fn completion_item(symbol: &ShaderSymbol) -> CompletionItem {
    let sig = symbol.format(ShadingLanguage::Glsl);
    let detail: String = sig.chars().take(120).collect();
    CompletionItem {
        label: symbol.label.clone(),
        kind: Some(completion_kind(symbol)),
        detail: Some(detail),
        documentation: Some(completion_doc(symbol)),
        ..Default::default()
    }
}

fn system_command() -> Result<Vec<CompletionItem>, String> {
    Ok(vec![])
}

fn text_of(doc: &Doc, pos: Position) -> String {
    doc.text
        .lines()
        .nth(pos.line as usize)
        .map(|line| line.chars().take(pos.character as usize + 1).collect())
        .unwrap_or_default()
}

fn word_before_dot(text: &str, offset: usize) -> Option<String> {
    let before = &text[..offset];
    let without_partial = before.trim_end_matches(|c: char| c.is_alphanumeric() || c == '_');
    let stem = without_partial.strip_suffix('.')?.trim_end();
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

fn member_completions(doc: &mut Doc, pos: Position) -> Option<Vec<CompletionItem>> {
    let offset = ShaderPosition::new(pos.line, pos.character)
        .to_byte_offset(&doc.text)
        .ok()?;
    let base = word_before_dot(&doc.text, offset)?;
    let path = doc.path.clone();
    let analysis = doc.ensure_analysis()?;
    let file_pos = file_position(&path, pos);
    let list = analysis.symbols.as_ref();
    let symbols = list.find_symbols_at(&base, &file_pos);
    let ty_name = symbols.iter().find_map(|symbol| match &symbol.data {
        ShaderSymbolData::Variables { ty, .. } | ShaderSymbolData::Parameter { ty, .. } => {
            Some(ty.clone())
        }
        ShaderSymbolData::Constants { ty, .. } => Some(ty.clone()),
        _ => None,
    })?;
    let mut items = Vec::new();
    // Vector swizzles: xyzw all lengths, rgba/stpq length 1..=2.
    let vector_prefix = |ty: &str| -> Option<(usize, &'static str)> {
        let stripped = ty.strip_prefix('i').or_else(|| ty.strip_prefix('u')).or_else(|| ty.strip_prefix('b')).unwrap_or(ty);
        match stripped {
            "vec2" => Some((2, "vec")),
            "vec3" => Some((3, "vec")),
            "vec4" => Some((4, "vec")),
            _ => {
                // Keep int/bool vectors simple: still a vector of same size.
                match stripped {
                    "vec2" => None,
                    _ => None,
                }
            }
        }
    };
    if let Some((n, _)) = vector_prefix(&ty_name) {
        let prefix = if ty_name.starts_with('i') {
            "ivec"
        } else if ty_name.starts_with('u') {
            "uvec"
        } else if ty_name.starts_with('b') {
            "bvec"
        } else {
            "vec"
        };
        let sets: [(&str, usize); 3] = [("xyzw", n), ("rgba", n), ("stpq", n)];
        for (set, max_len) in sets {
            let chars: Vec<char> = set.chars().collect();
            let mut current = Vec::new();
            fn generate(
                chars: &[char],
                n: usize,
                max_len: usize,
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
                if current.len() == max_len {
                    return;
                }
                for i in 0..n {
                    current.push(chars[i]);
                    generate(chars, n, max_len, prefix, current, items);
                    current.pop();
                }
            }
            generate(&chars, n, max_len, prefix, &mut current, &mut items);
        }
        return Some(items);
    }
    // Struct members.
    if let Some(symbol) = list.find_type_symbol(&ty_name) {
        if let ShaderSymbolData::Struct { members, methods, .. } = &symbol.data {
            for member in members {
                items.push(CompletionItem {
                    label: member.parameters.label.clone(),
                    kind: Some(CompletionItemKind::FIELD),
                    detail: Some(member.parameters.ty.clone()),
                    documentation: Some(Documentation::String(member.parameters.description.clone())),
                    ..Default::default()
                });
            }
            for method in methods {
                items.push(CompletionItem {
                    label: method.label.clone(),
                    kind: Some(CompletionItemKind::METHOD),
                    detail: Some(method.signature.format(&method.label, ShadingLanguage::Glsl)),
                    ..Default::default()
                });
            }
        }
    }
    Some(items)
}

fn completion(doc: &mut Doc, pos: Position) -> Vec<CompletionItem> {
    if let Some(items) = member_completions(doc, pos) {
        return items;
    }
    let path = doc.path.clone();
    let Some(analysis) = doc.ensure_analysis() else {
        return vec![];
    };
    let file_pos = file_position(&path, pos);
    let mut list = analysis.symbols.as_ref();
    list.retain_scoped_symbol(&file_pos);
    list.iter()
        .filter(|symbol| {
            !symbol.is_transient() && !matches!(symbol.data, ShaderSymbolData::Include { .. })
        })
        .map(completion_item)
        .collect()
}

fn hover(doc: &mut Doc, pos: Position) -> Option<Hover> {
    let path = doc.path.clone();
    let analysis = doc.ensure_analysis()?;
    let shader_pos = ShaderPosition::new(pos.line, pos.character);
    let word = PROVIDER
        .with(|provider| provider.get_word_range_at_position(&analysis.module, &shader_pos))
        .ok()?;
    let list = analysis.symbols.as_ref();
    let symbols = word.find_symbol_from_parent(path.clone(), &list);
    let symbol = symbols.first()?;
    let mut value = format!("```glsl\n{}\n```", symbol.format(ShadingLanguage::Glsl));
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
        if signatures.len() > 1 {
            for sig in &signatures[1..] {
                value.push_str(&format!("\n`{}`", sig.format(&symbol.label, ShadingLanguage::Glsl)));
            }
        }
    }
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: Some(shader_range(word.get_range())),
    })
}

/// Find the enclosing call's function name and active parameter index.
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

fn signature_help(doc: &mut Doc, pos: Position) -> Option<SignatureHelp> {
    let text = doc.text.clone();
    let path = doc.path.clone();
    let (name_pos, active) = call_context(&text, pos)?;
    let analysis = doc.ensure_analysis()?;
    let file_pos = ShaderFilePosition::new(path.clone(), name_pos.line, name_pos.pos);
    let list = analysis.symbols.as_ref();
    let symbols = list.find_symbols_at(
        &{
            let offset = name_pos.to_byte_offset(&text).ok()?;
            let rest = &text[offset..];
            rest.chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect::<String>()
        },
        &file_pos,
    );
    let mut out_sigs: Vec<SignatureInformation> = Vec::new();
    let mut active_signature = 0u32;
    for symbol in &symbols {
        let (sigs, context) = match &symbol.data {
            ShaderSymbolData::Functions { signatures } => (signatures, None),
            ShaderSymbolData::Types { constructors } => (constructors, None),
            ShaderSymbolData::Struct { constructors, .. } => (constructors, None),
            ShaderSymbolData::Method { context, signatures } => (signatures, Some(context)),
            _ => continue,
        };
        for sig in sigs {
            let label = match context {
                Some(ctx) => sig.format_with_context(&symbol.label, ctx, ShadingLanguage::Glsl),
                None => sig.format(&symbol.label, ShadingLanguage::Glsl),
            };
            let parameters = sig
                .parameters
                .iter()
                .map(|p| ParameterInformation {
                    label: ParameterLabel::Simple(p.format()),
                    documentation: if p.description.is_empty() {
                        None
                    } else {
                        Some(Documentation::String(p.description.clone()))
                    },
                })
                .collect::<Vec<_>>();
            if (active as usize) < parameters.len() {
                active_signature = out_sigs.len() as u32;
            }
            let mut documentation = sig.description.clone();
            if let ShaderSymbolMode::Intrinsic(intrinsic) = &symbol.mode {
                if documentation.is_empty() {
                    documentation.clone_from(&intrinsic.description);
                }
            }
            out_sigs.push(SignatureInformation {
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
                active_parameter: Some(active.min(sig.parameters.len().saturating_sub(1) as u32)),
            });
        }
    }
    if out_sigs.is_empty() {
        return None;
    }
    let active_signature = active_signature.min(out_sigs.len() as u32 - 1);
    Some(SignatureHelp {
        signatures: out_sigs,
        active_signature: Some(active_signature),
        active_parameter: Some(active),
    })
}

const TOK_TYPE: u32 = 0;
const TOK_STRUCT: u32 = 1;
const TOK_FUNCTION: u32 = 2;
const TOK_VARIABLE: u32 = 3;
const MOD_DECLARATION: u32 = 1 << 0;
const MOD_DEFINITION: u32 = 1 << 1;
const MOD_READONLY: u32 = 1 << 2;

fn classify(symbol: &ShaderSymbol) -> Option<(u32, u32)> {
    let declaration = matches!(symbol.mode, ShaderSymbolMode::Runtime(_));
    let modifier = |m: u32| if declaration { m } else { 0 };
    match &symbol.data {
        ShaderSymbolData::Struct { .. } => Some((TOK_STRUCT, modifier(MOD_DECLARATION | MOD_DEFINITION))),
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
        ShaderSymbolData::Keyword {} | ShaderSymbolData::Include { .. } | ShaderSymbolData::Macro { .. } => None,
        ShaderSymbolData::Enum { .. } => Some((TOK_TYPE, modifier(MOD_DECLARATION))),
        ShaderSymbolData::Method { .. } => Some((TOK_FUNCTION, modifier(MOD_DECLARATION))),
    }
}

fn semantic_tokens(doc: &mut Doc) -> SemanticTokens {
    let path = doc.path.clone();
    let text = doc.text.clone();
    let empty = SemanticTokens { result_id: None, data: vec![] };
    let Some(analysis) = doc.ensure_analysis() else {
        return empty;
    };
    // Declaration ranges with their types/modifiers.
    let mut declarations: HashMap<(u32, u32), (u32, u32)> = HashMap::new();
    {
        let list = analysis.symbols.as_ref();
        for symbol in list.iter() {
            let Some((ty, mods)) = classify(symbol) else { continue };
            let ShaderSymbolMode::Runtime(runtime) = &symbol.mode else { continue };
            if runtime.file_path != path {
                continue;
            }
            declarations.insert((runtime.range.start.line, runtime.range.start.pos), (ty, mods));
        }
    }
    let mut tokens: Vec<(u32, u32, u32, u32, u32)> = Vec::new();
    let list = analysis.symbols.as_ref();
    let root_id = analysis.module.tree.root_node().id();
    let mut cursor = analysis.module.tree.walk();
    'walk: loop {
        let node = cursor.node();
        if node.child_count() == 0 {
            let kind = node.kind();
            if matches!(kind, "identifier" | "type_identifier" | "primitive_type" | "field_identifier")
            {
                let range = node.byte_range();
                let word = &text[range.clone()];
                if !word.is_empty() {
                    if let (Ok(start), Ok(end)) = (
                        ShaderPosition::from_byte_offset(&text, range.start),
                        ShaderPosition::from_byte_offset(&text, range.end),
                    ) {
                        if start.line == end.line && end.pos > start.pos {
                            let len = end.pos - start.pos;
                            if let Some(&(ty, mods)) = declarations.get(&(start.line, start.pos)) {
                                tokens.push((start.line, start.pos, len, ty, mods));
                            } else {
                                let file_pos =
                                    ShaderFilePosition::new(path.clone(), start.line, start.pos);
                                let symbols = list.find_symbols_at(word, &file_pos);
                                if let Some(symbol) = symbols.first() {
                                    if let Some((ty, _)) = classify(symbol) {
                                        tokens.push((start.line, start.pos, len, ty, 0));
                                    }
                                }
                            }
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
    SemanticTokens { result_id: None, data }
}

fn document_symbols(doc: &mut Doc) -> Vec<DocumentSymbol> {
    #[allow(deprecated)]
    fn make(name: String, detail: Option<String>, kind: SymbolKind, range: Range) -> DocumentSymbol {
        DocumentSymbol {
            name,
            detail,
            kind,
            tags: None,
            deprecated: None,
            range,
            selection_range: range,
            children: None,
        }
    }
    let path = doc.path.clone();
    let Some(analysis) = doc.ensure_analysis() else {
        return vec![];
    };
    let mut symbols = Vec::new();
    let list = analysis.symbols.as_ref();
    for symbol in list.iter() {
        if symbol.label.is_empty() || matches!(symbol.data, ShaderSymbolData::CallExpression { .. }) {
            continue;
        }
        let ShaderSymbolMode::Runtime(runtime) = &symbol.mode else {
            continue;
        };
        if runtime.file_path != path {
            continue;
        }
        let range = shader_range(&runtime.range);
        let kind = match &symbol.data {
            ShaderSymbolData::Functions { .. } => SymbolKind::FUNCTION,
            ShaderSymbolData::Struct { .. } | ShaderSymbolData::Types { .. } => SymbolKind::STRUCT,
            ShaderSymbolData::Constants { .. } | ShaderSymbolData::Variables { .. } => {
                SymbolKind::VARIABLE
            }
            ShaderSymbolData::Parameter { .. } => SymbolKind::TYPE_PARAMETER,
            _ => continue,
        };
        let detail = Some(symbol.format(ShadingLanguage::Glsl).chars().take(100).collect());
        symbols.push(make(symbol.label.clone(), detail, kind, range));
    }
    symbols.sort_by_key(|s| (s.range.start.line, s.range.start.character));
    symbols
}

fn folding_ranges(doc: &Doc) -> Vec<FoldingRange> {
    let mut stack = Vec::new();
    let mut ranges = Vec::new();
    for (index, line) in doc.text.lines().enumerate() {
        for ch in line.chars() {
            match ch {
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
        }
    }
    ranges
}

fn definition(doc: &mut Doc, pos: Position) -> Option<Location> {
    let path = doc.path.clone();
    let analysis = doc.ensure_analysis()?;
    let shader_pos = ShaderPosition::new(pos.line, pos.character);
    let word = PROVIDER
        .with(|provider| provider.get_word_range_at_position(&analysis.module, &shader_pos))
        .ok()?;
    let list = analysis.symbols.as_ref();
    let symbols = word.find_symbol_from_parent(path.clone(), &list);
    for symbol in symbols {
        if let ShaderSymbolMode::Runtime(runtime) = &symbol.mode {
            if let Ok(uri) = Url::from_file_path(&runtime.file_path) {
                return Some(Location {
                    uri,
                    range: shader_range(&runtime.range),
                });
            }
        }
    }
    None
}

fn diagnostics(doc: &Doc) -> Vec<Diagnostic> {
    let validator = Validator::glsl();
    let mut params = ShaderParams::default();
    params.compilation.glsl.client = GlslTargetClient::None;
    params.compilation.glsl.spirv = GlslSpirvVersion::None;
    let mut include_cb = |path: &Path| -> Option<String> { std::fs::read_to_string(path).ok() };
    let started = std::time::Instant::now();
    let result = validator.validate_shader(&doc.text, &doc.path, &params, &mut include_cb);
    let items = match result {
        Ok((_compilation, list)) => list
            .diagnostics
            .into_iter()
            .filter(|diagnostic| canonical(&diagnostic.range.file_path) == doc.path)
            .map(|diagnostic| Diagnostic {
                range: shader_range(&diagnostic.range.range),
                severity: Some(match diagnostic.severity {
                    ShaderDiagnosticSeverity::Error => DiagnosticSeverity::ERROR,
                    ShaderDiagnosticSeverity::Warning => DiagnosticSeverity::WARNING,
                    ShaderDiagnosticSeverity::Information => DiagnosticSeverity::INFORMATION,
                    ShaderDiagnosticSeverity::Hint => DiagnosticSeverity::HINT,
                }),
                source: Some("winc-glsl-lsp-proto".into()),
                message: diagnostic.error,
                ..Default::default()
            })
            .collect(),
        Err(error) => {
            log(&format!("validate error: {error:?}"));
            vec![]
        }
    };
    log(&format!(
        "diagnostics {} -> {} items in {:.1} ms",
        doc.path.display(),
        items.len(),
        started.elapsed().as_secs_f64() * 1000.0
    ));
    items
}

fn capabilities() -> ServerCapabilities {
    ServerCapabilities {
        position_encoding: Some(PositionEncodingKind::UTF32),
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(vec![".".into(), "(".into()]),
            resolve_provider: Some(false),
            ..Default::default()
        }),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(vec!["(".into(), ",".into()]),
            ..Default::default()
        }),
        definition_provider: Some(OneOf::Left(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        diagnostic_provider: Some(DiagnosticServerCapabilities::Options(DiagnosticOptions {
            identifier: Some("winc-glsl-lsp-proto".into()),
            inter_file_dependencies: false,
            workspace_diagnostics: false,
            work_done_progress_options: Default::default(),
        })),
        semantic_tokens_provider: Some(
            SemanticTokensServerCapabilities::SemanticTokensOptions(SemanticTokensOptions {
                legend: SemanticTokensLegend {
                    token_types: vec![
                        SemanticTokenType::TYPE,
                        SemanticTokenType::STRUCT,
                        SemanticTokenType::FUNCTION,
                        SemanticTokenType::VARIABLE,
                    ],
                    token_modifiers: vec![
                        SemanticTokenModifier::DECLARATION,
                        SemanticTokenModifier::DEFINITION,
                        SemanticTokenModifier::READONLY,
                    ],
                },
                full: Some(SemanticTokensFullOptions::Bool(true)),
                ..Default::default()
            }),
        ),
        ..Default::default()
    }
}

fn main() {
    log("START");
    let (connection, io_threads) = Connection::stdio();
    let server_capabilities = serde_json::to_value(capabilities()).unwrap();
    let init = connection.initialize(server_capabilities).expect("initialize");
    let init: InitializeParams = serde_json::from_value(init).unwrap_or_default();
    log(&format!(
        "initialized client_caps_present={} root={:?}",
        init.capabilities.text_document.is_some(),
        init.root_uri.as_ref().map(|u| u.to_string())
    ));

    let mut docs: HashMap<Url, Doc> = HashMap::new();
    for message in &connection.receiver {
        match message {
            Message::Request(request) => {
                if connection.handle_shutdown(&request).unwrap_or(false) {
                    break;
                }
                let started = std::time::Instant::now();
                let result = handle_request(&mut docs, &request);
                log(&format!(
                    "request {} -> ok={} ({:.1} ms)",
                    request.method,
                    result.is_ok(),
                    started.elapsed().as_secs_f64() * 1000.0
                ));
                let response = match result {
                    Ok(value) => Response::new_ok(request.id, value),
                    Err(message) => Response::new_err(request.id, -32603, message),
                };
                connection.sender.send(Message::Response(response)).ok();
            }
            Message::Notification(notification) => handle_notification(&mut docs, &notification),
            Message::Response(_) => {}
        }
    }
    io_threads.join().ok();
    log("END");
}

fn doc_mut<'a>(docs: &'a mut HashMap<Url, Doc>, uri: &Url) -> Option<&'a mut Doc> {
    docs.get_mut(uri)
}

fn handle_request(
    docs: &mut HashMap<Url, Doc>,
    request: &Request,
) -> Result<serde_json::Value, String> {
    let params = request.params.clone();
    let value = match request.method.as_str() {
        "textDocument/diagnostic" => {
            let params: DocumentDiagnosticParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
            let items = match docs.get_mut(&params.text_document.uri) {
                Some(doc) => diagnostics(doc),
                None => vec![],
            };
            serde_json::to_value(DocumentDiagnosticReportResult::Report(
                DocumentDiagnosticReport::Full(RelatedFullDocumentDiagnosticReport {
                    related_documents: None,
                    full_document_diagnostic_report: FullDocumentDiagnosticReport {
                        result_id: None,
                        items,
                    },
                }),
            ))
            .map_err(|e| e.to_string())?
        }
        "textDocument/semanticTokens/full" => {
            let params: SemanticTokensParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
            let tokens = match docs.get_mut(&params.text_document.uri) {
                Some(doc) => semantic_tokens(doc),
                None => SemanticTokens { result_id: None, data: vec![] },
            };
            serde_json::to_value(SemanticTokensResult::Tokens(tokens)).map_err(|e| e.to_string())?
        }
        "textDocument/completion" => {
            let params: CompletionParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
            let items = match docs.get_mut(&params.text_document_position.text_document.uri) {
                Some(doc) => completion(doc, params.text_document_position.position),
                None => vec![],
            };
            log(&format!("completion items={}", items.len()));
            serde_json::to_value(CompletionResponse::Array(items)).map_err(|e| e.to_string())?
        }
        "textDocument/hover" => {
            let params: HoverParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
            let result = match docs.get_mut(&params.text_document_position_params.text_document.uri) {
                Some(doc) => hover(doc, params.text_document_position_params.position),
                None => None,
            };
            serde_json::to_value(result).map_err(|e| e.to_string())?
        }
        "textDocument/signatureHelp" => {
            let params: SignatureHelpParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
            let result = match docs.get_mut(&params.text_document_position_params.text_document.uri) {
                Some(doc) => signature_help(doc, params.text_document_position_params.position),
                None => None,
            };
            serde_json::to_value(result).map_err(|e| e.to_string())?
        }
        "textDocument/documentSymbol" => {
            let params: DocumentSymbolParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
            let items = match docs.get_mut(&params.text_document.uri) {
                Some(doc) => document_symbols(doc),
                None => vec![],
            };
            serde_json::to_value(DocumentSymbolResponse::Nested(items)).map_err(|e| e.to_string())?
        }
        "textDocument/foldingRange" => {
            let params: FoldingRangeParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
            let items = match docs.get_mut(&params.text_document.uri) {
                Some(doc) => folding_ranges(doc),
                None => vec![],
            };
            serde_json::to_value(items).map_err(|e| e.to_string())?
        }
        "textDocument/definition" => {
            let params: GotoDefinitionParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
            let location = match docs.get_mut(&params.text_document_position_params.text_document.uri) {
                Some(doc) => definition(doc, params.text_document_position_params.position),
                None => None,
            };
            serde_json::to_value(location.map(GotoDefinitionResponse::Scalar)).map_err(|e| e.to_string())?
        }
        "textDocument/inlayHint" => serde_json::json!([]),
        other => return Err(format!("unhandled request {other}")),
    };
    Ok(value)
}

fn handle_notification(docs: &mut HashMap<Url, Doc>, notification: &Notification) {
    let params = notification.params.clone();
    match notification.method.as_str() {
        "textDocument/didOpen" => {
            if let Ok(params) = serde_json::from_value::<DidOpenTextDocumentParams>(params) {
                let document = params.text_document;
                if let Ok(path) = document.uri.to_file_path() {
                    let path = canonical(&path);
                    log(&format!("didOpen {} lang={} version={}", path.display(), document.language_id, document.version));
                    docs.insert(
                        document.uri,
                        Doc {
                            text: document.text,
                            version: Some(i64::from(document.version)),
                            path,
                            analysis: None,
                        },
                    );
                }
            }
        }
        "textDocument/didChange" => {
            if let Ok(params) = serde_json::from_value::<DidChangeTextDocumentParams>(params) {
                if let Some(doc) = doc_mut(docs, &params.text_document.uri) {
                    if let Some(change) = params.content_changes.into_iter().last() {
                        doc.text = change.text;
                        doc.version = Some(i64::from(params.text_document.version));
                        doc.analysis = None;
                    }
                }
            }
        }
        "textDocument/didClose" => {
            if let Ok(params) = serde_json::from_value::<DidCloseTextDocumentParams>(params) {
                docs.remove(&params.text_document.uri);
            }
        }
        "textDocument/didSave" => {}
        _ => {}
    }
}
