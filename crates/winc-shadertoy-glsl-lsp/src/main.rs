//! GLSL language server for WincShaderToy.
//!
//! Speaks LSP over stdio. Position encoding is `utf-32` (Winc supports it and
//! shader-sense positions are Unicode scalar counts, so no conversion is needed).

mod analysis;
mod diagnostics;
mod features;
mod log;
mod shadertoy;

use std::collections::HashMap;

use lsp_server::{Connection, Message, Notification, Request, Response};
use lsp_types::*;

use crate::analysis::{Doc, canonical};
use crate::diagnostics::diagnostics;
use crate::features::{completion, edits, format, hover, inlay, signature, symbols, tokens};
use crate::log::log;

const SERVER_NAME: &str = "winc-shadertoy-glsl-lsp";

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
        declaration_provider: Some(DeclarationCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        type_definition_provider: Some(TypeDefinitionProviderCapability::Simple(true)),
        implementation_provider: Some(ImplementationProviderCapability::Simple(true)),
        references_provider: Some(OneOf::Left(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: Default::default(),
        })),
        document_symbol_provider: Some(OneOf::Left(true)),
        folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        diagnostic_provider: Some(DiagnosticServerCapabilities::Options(DiagnosticOptions {
            identifier: Some(SERVER_NAME.to_owned()),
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
        document_formatting_provider: Some(OneOf::Left(true)),
        document_range_formatting_provider: Some(OneOf::Left(true)),
        ..Default::default()
    }
}

fn main() {
    if std::env::args().any(|arg| arg == "--version") {
        println!("winc-shadertoy-glsl-lsp {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    log("START");
    let (connection, io_threads) = Connection::stdio();
    let server_capabilities = serde_json::to_value(capabilities()).expect("capabilities");
    let init = connection
        .initialize(server_capabilities)
        .expect("initialize handshake");
    let init: InitializeParams = serde_json::from_value(init).unwrap_or_default();
    let _ = init;
    log("initialized");

    let mut docs: HashMap<Url, Doc> = HashMap::new();
    while let Ok(message) = connection.receiver.recv() {
        match message {
            Message::Request(mut request) => {
                if connection.handle_shutdown(&request).unwrap_or(false) {
                    break;
                }
                let started = std::time::Instant::now();
                let params = std::mem::take(&mut request.params);
                let result = handle_request(&mut docs, &request, params);
                let ok = result.is_ok();
                log(&format!(
                    "request {} -> ok={} ({:.1} ms)",
                    request.method,
                    ok,
                    started.elapsed().as_secs_f64() * 1000.0
                ));
                let response = match result {
                    Ok(value) => Response::new_ok(request.id, value),
                    Err((code, message)) => Response::new_err(request.id, code, message),
                };
                if connection.sender.send(Message::Response(response)).is_err() {
                    break;
                }
            }
            Message::Notification(mut notification) => {
                let params = std::mem::take(&mut notification.params);
                handle_notification(&mut docs, &notification, params);
            }
            Message::Response(_) => {}
        }
    }
    io_threads.join().ok();
    log("END");
}

fn handle_notification(
    docs: &mut HashMap<Url, Doc>,
    notification: &Notification,
    params: serde_json::Value,
) {
    match notification.method.as_str() {
        "textDocument/didOpen" => {
            if let Ok(params) = serde_json::from_value::<DidOpenTextDocumentParams>(params) {
                let document = params.text_document;
                if let Ok(path) = document.uri.to_file_path() {
                    let path = canonical(&path);
                    log(&format!(
                        "didOpen {} lang={} version={}",
                        path.display(),
                        document.language_id,
                        document.version
                    ));
                    docs.insert(
                        document.uri,
                        Doc::new(document.text, Some(i64::from(document.version)), path),
                    );
                }
            }
        }
        "textDocument/didChange" => {
            if let Ok(params) = serde_json::from_value::<DidChangeTextDocumentParams>(params) {
                if let Some(doc) = docs.get_mut(&params.text_document.uri) {
                    if let Some(change) = params.content_changes.into_iter().last() {
                        doc.invalidate(change.text, Some(i64::from(params.text_document.version)));
                    }
                }
            }
        }
        "textDocument/didClose" => {
            if let Ok(params) = serde_json::from_value::<DidCloseTextDocumentParams>(params) {
                docs.remove(&params.text_document.uri);
            }
        }
        "textDocument/didSave" | "workspace/didChangeConfiguration" | "$/cancelRequest" => {}
        other => log(&format!("ignored notification {other}")),
    }
}

fn bad_params(error: serde_json::Error) -> (i32, String) {
    (-32602, format!("invalid params: {error}"))
}

fn handle_request(
    docs: &mut HashMap<Url, Doc>,
    request: &Request,
    params: serde_json::Value,
) -> Result<serde_json::Value, (i32, String)> {
    let json = |value: serde_json::Value| Ok(value);
    match request.method.as_str() {
        "textDocument/diagnostic" => {
            let params: DocumentDiagnosticParams =
                serde_json::from_value(params).map_err(bad_params)?;
            let items = match docs.get(&params.text_document.uri) {
                Some(doc) => diagnostics(doc),
                None => vec![],
            };
            let report = DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(
                RelatedFullDocumentDiagnosticReport {
                    related_documents: None,
                    full_document_diagnostic_report: FullDocumentDiagnosticReport {
                        result_id: None,
                        items,
                    },
                },
            ));
            json(serde_json::to_value(report).map_err(internal)?)
        }
        "textDocument/semanticTokens/full" => {
            let params: SemanticTokensParams =
                serde_json::from_value(params).map_err(bad_params)?;
            let tokens = match docs.get_mut(&params.text_document.uri) {
                Some(doc) => tokens::semantic_tokens(doc),
                None => SemanticTokens {
                    result_id: None,
                    data: vec![],
                },
            };
            json(
                serde_json::to_value(SemanticTokensResult::Tokens(tokens))
                    .map_err(internal)?,
            )
        }
        "textDocument/completion" => {
            let params: CompletionParams = serde_json::from_value(params).map_err(bad_params)?;
            let items = match docs.get_mut(&params.text_document_position.text_document.uri) {
                Some(doc) => completion::completion(doc, params.text_document_position.position),
                None => vec![],
            };
            log(&format!("completion items={}", items.len()));
            json(serde_json::to_value(CompletionResponse::Array(items)).map_err(internal)?)
        }
        "textDocument/hover" => {
            let params: HoverParams = serde_json::from_value(params).map_err(bad_params)?;
            let result = match docs.get_mut(&params.text_document_position_params.text_document.uri) {
                Some(doc) => hover::hover(doc, params.text_document_position_params.position),
                None => None,
            };
            json(serde_json::to_value(result).map_err(internal)?)
        }
        "textDocument/signatureHelp" => {
            let params: SignatureHelpParams = serde_json::from_value(params).map_err(bad_params)?;
            let result = match docs.get_mut(&params.text_document_position_params.text_document.uri) {
                Some(doc) => {
                    signature::signature_help(doc, params.text_document_position_params.position)
                }
                None => None,
            };
            json(serde_json::to_value(result).map_err(internal)?)
        }
        "textDocument/documentSymbol" => {
            let params: DocumentSymbolParams =
                serde_json::from_value(params).map_err(bad_params)?;
            let items = match docs.get_mut(&params.text_document.uri) {
                Some(doc) => symbols::document_symbols(doc),
                None => vec![],
            };
            json(serde_json::to_value(DocumentSymbolResponse::Nested(items)).map_err(internal)?)
        }
        "textDocument/foldingRange" => {
            let params: FoldingRangeParams = serde_json::from_value(params).map_err(bad_params)?;
            let items = match docs.get(&params.text_document.uri) {
                Some(doc) => symbols::folding_ranges(doc),
                None => vec![],
            };
            json(serde_json::to_value(items).map_err(internal)?)
        }
        "textDocument/definition" | "textDocument/declaration" => {
            let params: GotoDefinitionParams = serde_json::from_value(params).map_err(bad_params)?;
            let location = match docs
                .get_mut(&params.text_document_position_params.text_document.uri)
            {
                Some(doc) => hover::definition(doc, params.text_document_position_params.position),
                None => None,
            };
            json(serde_json::to_value(location.map(GotoDefinitionResponse::Scalar)).map_err(internal)?)
        }
        "textDocument/typeDefinition" => {
            let params: GotoDefinitionParams = serde_json::from_value(params).map_err(bad_params)?;
            let location = match docs
                .get_mut(&params.text_document_position_params.text_document.uri)
            {
                Some(doc) => {
                    hover::type_definition(doc, params.text_document_position_params.position)
                }
                None => None,
            };
            json(serde_json::to_value(location.map(GotoDefinitionResponse::Scalar)).map_err(internal)?)
        }
        "textDocument/implementation" => {
            let params: GotoDefinitionParams = serde_json::from_value(params).map_err(bad_params)?;
            let location = match docs
                .get_mut(&params.text_document_position_params.text_document.uri)
            {
                Some(doc) => {
                    hover::implementation(doc, params.text_document_position_params.position)
                }
                None => None,
            };
            json(serde_json::to_value(location.map(GotoDefinitionResponse::Scalar)).map_err(internal)?)
        }
        "textDocument/references" => {
            let params: ReferenceParams = serde_json::from_value(params).map_err(bad_params)?;
            let items = match docs.get_mut(&params.text_document_position.text_document.uri) {
                Some(doc) => edits::references(
                    doc,
                    params.text_document_position.position,
                    params.context.include_declaration,
                ),
                None => vec![],
            };
            json(serde_json::to_value(items).map_err(internal)?)
        }
        "textDocument/documentHighlight" => {
            let params: DocumentHighlightParams =
                serde_json::from_value(params).map_err(bad_params)?;
            let items = match docs.get_mut(&params.text_document_position_params.text_document.uri) {
                Some(doc) => {
                    edits::document_highlights(doc, params.text_document_position_params.position)
                }
                None => vec![],
            };
            json(serde_json::to_value(items).map_err(internal)?)
        }
        "textDocument/prepareRename" => {
            let params: TextDocumentPositionParams =
                serde_json::from_value(params).map_err(bad_params)?;
            let result = match docs.get_mut(&params.text_document.uri) {
                Some(doc) => edits::prepare_rename(doc, params.position),
                None => None,
            };
            json(serde_json::to_value(result).map_err(internal)?)
        }
        "textDocument/rename" => {
            let params: RenameParams = serde_json::from_value(params).map_err(bad_params)?;
            let result = match docs.get_mut(&params.text_document_position.text_document.uri) {
                Some(doc) => edits::rename(
                    doc,
                    params.text_document_position.position,
                    &params.new_name,
                ),
                None => None,
            };
            json(serde_json::to_value(result).map_err(internal)?)
        }
        "textDocument/inlayHint" => {
            let params: InlayHintParams = serde_json::from_value(params).map_err(bad_params)?;
            let items = match docs.get_mut(&params.text_document.uri) {
                Some(doc) => inlay::inlay_hints(doc, params.range),
                None => vec![],
            };
            json(serde_json::to_value(items).map_err(internal)?)
        }
        "textDocument/formatting" => {
            let params: DocumentFormattingParams =
                serde_json::from_value(params).map_err(bad_params)?;
            let edits = match docs.get(&params.text_document.uri) {
                Some(doc) => format::formatting(doc, &params.options),
                None => vec![],
            };
            json(serde_json::to_value(edits).map_err(internal)?)
        }
        "textDocument/rangeFormatting" => {
            let params: DocumentRangeFormattingParams =
                serde_json::from_value(params).map_err(bad_params)?;
            let edits = match docs.get(&params.text_document.uri) {
                Some(doc) => format::range_formatting(doc, params.range, &params.options),
                None => vec![],
            };
            json(serde_json::to_value(edits).map_err(internal)?)
        }
        other => {
            log(&format!("unhandled request {other}"));
            Err((-32601, format!("method not found: {other}")))
        }
    }
}

fn internal(error: serde_json::Error) -> (i32, String) {
    (-32603, format!("serialization error: {error}"))
}
