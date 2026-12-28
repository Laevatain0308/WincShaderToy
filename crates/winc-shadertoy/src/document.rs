//! 订阅的文本文件：保存全文，并按 `winc/documentChanged` 的增量改动更新。

use std::path::PathBuf;

use serde_json::Value;

#[derive(Debug, Clone)]
pub struct Document {
    pub id: u64,
    pub revision: u64,
    pub path: Option<PathBuf>,
    pub text: String,
}

impl Document {
    pub fn from_opened(params: &Value) -> Option<Self> {
        let id = params.get("document")?.as_u64()?;
        let revision = params.get("revision").and_then(Value::as_u64).unwrap_or(0);
        let path = params
            .get("path")
            .and_then(Value::as_str)
            .map(PathBuf::from);
        let text = params.get("text").and_then(Value::as_str)?.to_owned();
        Some(Self {
            id,
            revision,
            path,
            text,
        })
    }

    /// 应用 `winc/documentChanged`：全文替换或按顺序应用增量改动。
    pub fn apply_changed(&mut self, params: &Value) {
        if let Some(revision) = params.get("revision").and_then(Value::as_u64) {
            self.revision = revision;
        }
        if let Some(text) = params.get("text").and_then(Value::as_str) {
            self.text = text.to_owned();
            return;
        }
        if let Some(changes) = params.get("changes").and_then(Value::as_array) {
            for change in changes {
                apply_change(&mut self.text, change);
            }
        }
    }
}

/// 一处改动：`start`/`end` 是改动前文本中的 1 起始行列（列按字符计）。
fn apply_change(text: &mut String, change: &Value) {
    let point = |key: &str| -> Option<(u64, u64)> {
        let value = change.get(key)?;
        Some((
            value.get("line")?.as_u64()?,
            value.get("column")?.as_u64()?,
        ))
    };
    let (Some((start_line, start_column)), Some((end_line, end_column)), Some(replacement)) = (
        point("start"),
        point("end"),
        change.get("text").and_then(Value::as_str),
    ) else {
        return;
    };
    let start = char_offset(text, start_line, start_column);
    let end = char_offset(text, end_line, end_column).max(start);
    text.replace_range(start..end, replacement);
}

/// 1 起始的行列（列按字符计）对应的字节偏移，越界时钳制到行尾或文本末尾。
fn char_offset(text: &str, line: u64, column: u64) -> usize {
    let line = line.max(1);
    let column = column.max(1);
    let mut current_line = 1u64;
    let mut line_start = 0usize;
    if line > 1 {
        for (index, ch) in text.char_indices() {
            if ch == '\n' {
                current_line += 1;
                line_start = index + 1;
                if current_line == line {
                    break;
                }
            }
        }
        if current_line < line {
            return text.len();
        }
    }
    let line_end = text[line_start..]
        .find('\n')
        .map_or(text.len(), |offset| line_start + offset);
    let mut offset = line_start;
    let mut seen = 1u64;
    for (index, _) in text[line_start..line_end].char_indices() {
        if seen == column {
            break;
        }
        seen += 1;
        offset = line_start + index + text[line_start + index..].chars().next().map_or(0, char::len_utf8);
    }
    offset.min(line_end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn applies_incremental_changes_sequentially() {
        let mut document = Document {
            id: 1,
            revision: 1,
            path: None,
            text: "🙂ab\ncd\n".to_owned(),
        };
        document.apply_changed(&json!({
            "revision": 3,
            "changes": [
                { "start": {"line": 1, "column": 2}, "end": {"line": 1, "column": 4}, "text": "X" },
                { "start": {"line": 2, "column": 1}, "end": {"line": 2, "column": 2}, "text": "C" }
            ]
        }));
        assert_eq!(document.text, "🙂X\nCd\n");
        assert_eq!(document.revision, 3);
    }

    #[test]
    fn replaces_full_text() {
        let mut document = Document {
            id: 1,
            revision: 1,
            path: None,
            text: "old".to_owned(),
        };
        document.apply_changed(&json!({ "revision": 2, "text": "new\ntext" }));
        assert_eq!(document.text, "new\ntext");
    }

    #[test]
    fn clamps_out_of_range_positions() {
        let mut text = "abc\ndef".to_owned();
        apply_change(
            &mut text,
            &json!({ "start": {"line": 2, "column": 99}, "end": {"line": 9, "column": 1}, "text": "!" }),
        );
        assert_eq!(text, "abc\ndef!");
    }
}
