//! glslang 错误日志解析、到来源文件坐标的映射，以及 `winc/setDiagnostics` 载荷。

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::transform::Prepared;

/// 预处理后某一行在原始输入中的来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// 根文档（被编译的文档 / 缓冲区 / 顶点着色器文件）的行（0 起始）。
    Root(u32),
    /// `#include` 进来的文件行；`via_root_line` 为根文档中触发包含的行（0 起始）。
    Included {
        path: PathBuf,
        line: u32,
        via_root_line: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineOrigin {
    pub origin: Origin,
    /// 该行字符数（用于整行诊断范围）。
    pub length: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlslIssue {
    /// 改写后源码中的 1 起始行号。
    pub line: u32,
    pub is_error: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub line: u32,
    pub end_line: u32,
    pub column: u32,
    pub end_column: u32,
    pub severity: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedProblem {
    pub origin: Origin,
    /// 坐标相对于 `origin` 所在文件（行号 1 起始）。
    pub problem: Problem,
    /// 该问题也由 GLSL 语言服务器覆盖；对应文件受 LSP 管理时不再由主进程重复报告。
    pub lsp_covered: bool,
}

impl LocatedProblem {
    pub fn from_line_origin(origin: &LineOrigin, severity: &'static str, message: String) -> Self {
        let line = match origin.origin {
            Origin::Root(index) | Origin::Included { line: index, .. } => index + 1,
        };
        Self {
            origin: origin.origin.clone(),
            problem: Problem {
                line,
                end_line: line,
                column: 1,
                end_column: origin.length + 1,
                severity,
                message,
            },
            lsp_covered: false,
        }
    }

    pub fn lsp_covered(mut self) -> Self {
        self.lsp_covered = true;
        self
    }
}

/// 解析 glslang 日志里的 `ERROR:` / `WARNING:` 行（形如 `ERROR: 0:15: 'x' : ...`）。
pub fn parse_glslang_log(log: &str) -> Vec<GlslIssue> {
    let mut issues = Vec::new();
    for raw in log.lines() {
        let line = raw.trim();
        let (is_error, rest) = if let Some(rest) = line.strip_prefix("ERROR:") {
            (true, rest)
        } else if let Some(rest) = line.strip_prefix("WARNING:") {
            (false, rest)
        } else {
            continue;
        };
        let mut parts = rest.splitn(3, ':');
        let _source = parts.next();
        let Some(line_number) = parts.next().and_then(|n| n.trim().parse::<u32>().ok()) else {
            continue;
        };
        let message = parts
            .next()
            .map(str::trim)
            .filter(|message| !message.is_empty())
            .unwrap_or("shader compilation error")
            .to_owned();
        // glslang 在真正错误后附带的汇总行，不构成独立问题。
        if message.contains("compilation terminated")
            || message.contains("compilation errors. No code generated")
        {
            continue;
        }
        issues.push(GlslIssue {
            line: line_number,
            is_error,
            message,
        });
    }
    issues
}

/// 把改写后源码的行号映射回原始来源，生成整行范围的诊断。
pub fn map_issues(issues: &[GlslIssue], prepared: &Prepared) -> Vec<LocatedProblem> {
    issues
        .iter()
        .map(|issue| {
            let severity = if issue.is_error { "error" } else { "warning" };
            match prepared.map_line(issue.line) {
                Some(line_origin) => LocatedProblem::from_line_origin(
                    line_origin,
                    severity,
                    issue.message.clone(),
                )
                .lsp_covered(),
                None => LocatedProblem {
                    origin: Origin::Root(0),
                    problem: Problem {
                        line: 1,
                        end_line: 1,
                        column: 1,
                        end_column: 1,
                        severity,
                        message: issue.message.clone(),
                    },
                    lsp_covered: true,
                },
            }
        })
        .collect()
}

/// 单个原文件问题的诊断（不经过改写，例如没有入口点）。
pub fn single_problem(message: &str) -> Problem {
    Problem {
        line: 1,
        end_line: 1,
        column: 1,
        end_column: 1,
        severity: "error",
        message: message.to_owned(),
    }
}

/// 一个文件的一组诊断：`revision` 为空时 Winc 按文档当前版本定位。
pub struct FileReport {
    pub path: String,
    pub revision: Option<u64>,
    pub problems: Vec<Problem>,
}

/// `winc/setDiagnostics` 的参数：按文件替换问题（行列 1 起始）。
pub fn payload(files: &[FileReport]) -> Value {
    let files: Vec<Value> = files
        .iter()
        .map(|file| {
            let items: Vec<Value> = file
                .problems
                .iter()
                .map(|problem| {
                    json!({
                        "start": { "line": problem.line, "column": problem.column },
                        "end": { "line": problem.end_line, "column": problem.end_column },
                        "severity": problem.severity,
                        "message": problem.message,
                    })
                })
                .collect();
            let mut entry = json!({ "path": file.path, "items": items });
            if let Some(revision) = file.revision {
                entry["revision"] = json!(revision);
            }
            entry
        })
        .collect();
    json!({ "files": files, "replace": false })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transform::prepare;

    #[test]
    fn parses_glslang_errors() {
        let log = "ERROR: 0:15: '' :  syntax error, unexpected IDENTIFIER\nERROR: 0:3: 'x' : undeclared identifier\nWARNING: 0:4: warning here\nERROR: 0:3: '' : compilation terminated\n";
        let issues = parse_glslang_log(log);
        assert_eq!(issues.len(), 3);
        assert_eq!(issues[0].line, 15);
        assert!(issues[0].is_error);
        assert_eq!(issues[2].message, "warning here");
        assert!(issues[0].message.contains("syntax error"));
        assert_eq!(issues[1].line, 3);
        assert!(!issues[2].is_error);
    }

    #[test]
    fn maps_prepared_lines_back_to_original() {
        let source = "#version 300 es\nprecision highp float;\nvoid mainImage(out vec4 c, in vec2 p) {\n    c = bad_name;\n}";
        let prepared = prepare(source).expect("prepared");
        let prepared_line = prepared
            .source
            .lines()
            .position(|line| line.contains("bad_name"))
            .expect("bad line") as u32
            + 1;
        let issues = vec![GlslIssue {
            line: prepared_line,
            is_error: true,
            message: "undeclared".into(),
        }];
        let problems = map_issues(&issues, &prepared);
        // 原文件的第 4 行（0 起始 3）。
        assert_eq!(problems[0].origin, Origin::Root(3));
        assert_eq!(problems[0].problem.line, 4);
        assert_eq!(problems[0].problem.end_line, 4);
        assert_eq!(
            problems[0].problem.end_column,
            source.lines().nth(3).unwrap().chars().count() as u32 + 1
        );
    }

    #[test]
    fn maps_injected_lines_to_first_line() {
        let source = "void main() { gl_FragColor = vec4(1.0); }";
        let prepared = prepare(source).expect("prepared");
        let issues = vec![GlslIssue {
            line: 1,
            is_error: true,
            message: "preamble error".into(),
        }];
        let problems = map_issues(&issues, &prepared);
        assert_eq!(problems[0].origin, Origin::Root(0));
        assert_eq!(problems[0].problem.line, 1);
    }

    #[test]
    fn builds_multifile_payload_without_revision() {
        let payload = payload(&[
            FileReport {
                path: "/a.glsl".into(),
                revision: Some(4),
                problems: vec![single_problem("bad")],
            },
            FileReport {
                path: "/b.glsl".into(),
                revision: None,
                problems: vec![],
            },
        ]);
        assert_eq!(payload["replace"], false);
        assert_eq!(payload["files"][0]["revision"], 4);
        assert!(payload["files"][1].get("revision").is_none());
        assert_eq!(payload["files"][1]["items"], json!([]));
    }
}
