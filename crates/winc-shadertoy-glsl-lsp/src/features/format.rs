//! 格式化：按行保留结构的空白规范化（缩进、运算符/逗号/括号间距），支持整文件与范围。
//!
//! 不重新排布换行；块注释内部与预处理行保持原样（仅去行尾空白）。

use lsp_types::{FormattingOptions, Position, Range, TextEdit};

use crate::analysis::Doc;

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Number(String),
    Str(String),
    Op(String),
    Punct(char),
    Comment(String),
    LineComment(String),
}

impl Tok {
    fn text(&self) -> &str {
        match self {
            Tok::Word(text)
            | Tok::Number(text)
            | Tok::Str(text)
            | Tok::Op(text)
            | Tok::Comment(text)
            | Tok::LineComment(text) => text,
            Tok::Punct(ch) => match ch {
                '(' => "(",
                ')' => ")",
                '[' => "[",
                ']' => "]",
                '{' => "{",
                '}' => "}",
                ',' => ",",
                ';' => ";",
                '.' => ".",
                ':' => ":",
                _ => "?",
            },
        }
    }
}

fn is_ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn tokenize_line(line: &str) -> (Vec<Tok>, bool) {
    const MULTI: &[&str] = &[
        "<<=", ">>=", "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "==", "!=",
        "<=", ">=", "&&", "||", "^^", "<<", ">>",
    ];
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut tokens = Vec::new();
    let mut open_block = false;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            let text: String = chars[i..].iter().collect();
            tokens.push(Tok::LineComment(text.trim_end().to_owned()));
            break;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'*') {
            let rest: String = chars[i..].iter().collect();
            if let Some(end) = rest[2..].find("*/") {
                tokens.push(Tok::Comment(rest[..2 + end + 2].to_owned()));
                i += rest[..2 + end + 2].chars().count();
            } else {
                tokens.push(Tok::Comment(rest.trim_end().to_owned()));
                open_block = true;
                break;
            }
            continue;
        }
        if ch == '"' {
            let mut j = i + 1;
            while j < chars.len() {
                if chars[j] == '\\' {
                    j += 2;
                    continue;
                }
                if chars[j] == '"' {
                    j += 1;
                    break;
                }
                j += 1;
            }
            let end = j.min(chars.len());
            tokens.push(Tok::Str(chars[i..end].iter().collect()));
            i = end;
            continue;
        }
        if ch.is_ascii_digit() || (ch == '.' && chars.get(i + 1).is_some_and(|c| c.is_ascii_digit()))
        {
            let mut j = i;
            if ch == '0' && matches!(chars.get(i + 1), Some('x' | 'X')) {
                j += 2;
                while j < chars.len() && chars[j].is_ascii_hexdigit() {
                    j += 1;
                }
            } else {
                while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '.') {
                    j += 1;
                }
                if matches!(chars.get(j), Some('e' | 'E')) {
                    j += 1;
                    if matches!(chars.get(j), Some('+' | '-')) {
                        j += 1;
                    }
                    while j < chars.len() && chars[j].is_ascii_digit() {
                        j += 1;
                    }
                }
            }
            while j < chars.len() && matches!(chars[j], 'u' | 'U' | 'f' | 'F' | 'l' | 'L') {
                j += 1;
            }
            tokens.push(Tok::Number(chars[i..j].iter().collect()));
            i = j;
            continue;
        }
        if is_ident_char(ch) {
            let mut j = i;
            while j < chars.len() && is_ident_char(chars[j]) {
                j += 1;
            }
            tokens.push(Tok::Word(chars[i..j].iter().collect()));
            i = j;
            continue;
        }
        let rest: String = chars[i..chars.len().min(i + 3)].iter().collect();
        if let Some(op) = MULTI.iter().find(|op| rest.starts_with(**op)) {
            tokens.push(Tok::Op((*op).to_owned()));
            i += op.chars().count();
            continue;
        }
        if matches!(ch, '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '.' | ':') {
            tokens.push(Tok::Punct(ch));
        } else {
            tokens.push(Tok::Op(ch.to_string()));
        }
        i += 1;
    }
    (tokens, open_block)
}

fn as_op(tok: &Tok) -> Option<&str> {
    match tok {
        Tok::Op(op) => Some(op.as_str()),
        _ => None,
    }
}

fn is_control_word(word: &str) -> bool {
    matches!(word, "if" | "for" | "while" | "switch" | "return" | "else" | "do")
}

fn render_tokens(tokens: &[Tok]) -> String {
    let mut out = String::new();
    let case_line = matches!(
        tokens.first(),
        Some(Tok::Word(word)) if word == "case" || word == "default"
    );
    let mut prev: Option<&Tok> = None;
    let mut prev_unary = false;
    let mut prev_postfix = false;
    for tok in tokens {
        let mut unary = false;
        let mut postfix = false;
        let space = match prev {
            None => false,
            Some(previous) => match (previous, tok) {
                (_, Tok::Punct(',' | ';' | ')' | ']' | '.')) => false,
                (Tok::Punct('.'), _) => false,
                (Tok::Punct('(' | '['), _) => false,
                (_, Tok::Punct('(')) => match previous {
                    Tok::Word(word) => is_control_word(word),
                    Tok::Punct(')' | ']') => false,
                    _ => true,
                },
                (_, Tok::Punct('[')) => false,
                (_, Tok::Punct('{')) => !matches!(previous, Tok::Punct('(' | '[')),
                (Tok::Punct('{'), _) => !matches!(tok, Tok::Punct('}')),
                (_, Tok::Punct('}')) => !matches!(previous, Tok::Punct('{')),
                (_, Tok::Punct(':')) => !case_line,
                (Tok::Punct(':'), _) => true,
                (_, Tok::Punct('?')) | (Tok::Punct('?'), _) => true,
                _ => {
                    if let Some(op) = as_op(tok) {
                        let can_be_unary =
                            matches!(op, "-" | "+" | "++" | "--" | "!" | "~");
                        let unary_position = match previous {
                            Tok::Punct('(' | '[' | '{' | ',' | ';' | '?' | ':' | ')') => true,
                            Tok::Op(_) => !prev_postfix,
                            Tok::Word(word) => matches!(word.as_str(), "return" | "case" | "else"),
                            _ => false,
                        };
                        if can_be_unary && matches!(op, "!" | "~") {
                            unary = true;
                            !matches!(previous, Tok::Punct('(' | '[' | '{' | ',' | ';' | '?'))
                                && !prev_unary
                        } else if can_be_unary && unary_position && !prev_unary {
                            unary = true;
                            !matches!(
                                previous,
                                Tok::Punct('(' | '[' | '{' | ',' | ';' | '?' | ':')
                            )
                        } else if matches!(op, "++" | "--") && !unary_position {
                            postfix = true;
                            false
                        } else if prev_unary {
                            false
                        } else {
                            true
                        }
                    } else if prev_unary {
                        false
                    } else if prev_postfix {
                        true
                    } else {
                        true
                    }
                }
            },
        };
        if space {
            out.push(' ');
        }
        out.push_str(tok.text());
        prev = Some(tok);
        prev_unary = unary;
        prev_postfix = postfix;
    }
    out.trim_end().to_owned()
}

/// 按行格式化，保留原有的换行结构。
pub fn format_lines(lines: &[&str], indent_unit: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut depth: i32 = 0;
    let mut in_block = false;
    for raw in lines {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let trimmed = line.trim();
        if in_block {
            if trimmed.contains("*/") {
                in_block = false;
            }
            out.push(line.trim_end().to_owned());
            continue;
        }
        if trimmed.is_empty() {
            out.push(String::new());
            continue;
        }
        if trimmed.starts_with('#') {
            out.push(trimmed.to_owned());
            continue;
        }
        if trimmed.starts_with("/*") && !trimmed.contains("*/") {
            in_block = true;
            out.push(line.trim_end().to_owned());
            continue;
        }
        let (tokens, open_block) = tokenize_line(line);
        if open_block {
            in_block = true;
        }
        if tokens.is_empty() {
            out.push(String::new());
            continue;
        }
        let leading_closes = tokens
            .iter()
            .take_while(|tok| matches!(tok, Tok::Punct('}')))
            .count() as i32;
        let line_depth = (depth - leading_closes).max(0) as usize;
        let opens = tokens
            .iter()
            .filter(|tok| matches!(tok, Tok::Punct('{')))
            .count() as i32;
        let closes = tokens
            .iter()
            .filter(|tok| matches!(tok, Tok::Punct('}')))
            .count() as i32;
        let rendered = render_tokens(&tokens);
        if rendered.is_empty() {
            out.push(String::new());
        } else {
            out.push(format!("{}{}", indent_unit.repeat(line_depth), rendered));
        }
        depth = (depth + opens - closes).max(0);
    }
    out
}

pub fn format_document(text: &str, indent_unit: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    format_lines(&lines, indent_unit).join("\n")
}

fn indent_unit(options: &FormattingOptions) -> String {
    if options.insert_spaces {
        " ".repeat(options.tab_size as usize)
    } else {
        "\t".to_owned()
    }
}

fn document_end(text: &str) -> Position {
    let line = text.matches('\n').count() as u32;
    let last = text.rsplit('\n').next().unwrap_or("");
    Position::new(line, last.chars().count() as u32)
}

pub fn formatting(doc: &Doc, options: &FormattingOptions) -> Vec<TextEdit> {
    let formatted = format_document(&doc.text, &indent_unit(options));
    if formatted == doc.text {
        return vec![];
    }
    vec![TextEdit {
        range: Range {
            start: Position::new(0, 0),
            end: document_end(&doc.text),
        },
        new_text: formatted,
    }]
}

pub fn range_formatting(doc: &Doc, range: Range, options: &FormattingOptions) -> Vec<TextEdit> {
    let lines: Vec<&str> = doc.text.split('\n').collect();
    if lines.is_empty() {
        return vec![];
    }
    let first = (range.start.line as usize).min(lines.len() - 1);
    let last = (range.end.line as usize).min(lines.len() - 1);
    if last < first {
        return vec![];
    }
    let formatted = format_lines(&lines, &indent_unit(options));
    let original: Vec<&str> = lines[first..=last].to_vec();
    let replacement: Vec<&str> = formatted[first..=last].iter().map(String::as_str).collect();
    if original == replacement {
        return vec![];
    }
    vec![TextEdit {
        range: Range {
            start: Position::new(first as u32, 0),
            end: Position::new(last as u32, lines[last].chars().count() as u32),
        },
        new_text: replacement.join("\n"),
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(text: &str) -> String {
        format_document(text, "    ")
    }

    #[test]
    fn indents_braces_and_preserves_lines() {
        let input = "#version 300 es\nvoid main() {\nvec2 uv=vec2(0.0);\nif(uv.x>0.5){\nfragColor=vec4(uv,0.0,1.0);\n}else{\ndiscard;\n}\n}\n";
        let expected = "#version 300 es\nvoid main() {\n    vec2 uv = vec2(0.0);\n    if (uv.x > 0.5) {\n        fragColor = vec4(uv, 0.0, 1.0);\n    } else {\n        discard;\n    }\n}\n";
        assert_eq!(fmt(input), expected);
    }

    #[test]
    fn normalizes_call_and_operator_spacing() {
        let input = "float d=max(dot(normalize(light.position),normal),0.0);\nreturn lightColor*light.intensity*d;\n";
        assert_eq!(
            fmt(input),
            "float d = max(dot(normalize(light.position), normal), 0.0);\nreturn lightColor * light.intensity * d;\n"
        );
    }

    #[test]
    fn handles_unary_and_for_loops() {
        let input = "for(int i=0;i<4;i++){\nfloat x=-1.0;\ny=x*-2.0;\n}\n";
        assert_eq!(
            fmt(input),
            "for (int i = 0; i < 4; i++) {\n    float x = -1.0;\n    y = x * -2.0;\n}\n"
        );
    }

    #[test]
    fn keeps_comments_and_preprocessor() {
        let input = "  #define PI 3.14\n// comment  \nfloat x; // trailing  \n/* multi\n   line */\nint y;\n";
        assert_eq!(
            fmt(input),
            "#define PI 3.14\n// comment\nfloat x; // trailing\n/* multi\n   line */\nint y;\n"
        );
    }

    #[test]
    fn is_idempotent() {
        let input = "struct Light{vec3 position;float intensity;};\nvoid main(){\nstruct Light l;\nif(l.intensity>.5){\nreturn;\n}\n}\n";
        let once = fmt(input);
        assert_eq!(fmt(&once), once);
    }

    #[test]
    fn handles_switch_and_ternary_colons() {
        let input = "switch(mode){\ncase 1:\nbreak;\ndefault:\nbreak;\n}\nfloat a=t>0.5?1.0:0.0;\n";
        let out = fmt(input);
        assert!(out.contains("    case 1:\n"), "{out}");
        assert!(out.contains("float a = t > 0.5 ? 1.0 : 0.0;"), "{out}");
    }
}
