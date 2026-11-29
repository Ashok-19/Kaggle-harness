//! A small, allocation-light code highlighter.
//!
//! It is a single-pass lexer with per-language keyword lists (Python, Rust, shell, JS/TS, C/C++,
//! SQL, JSON/TOML/YAML): no data files, no regex compilation, no C dependency. syntect was
//! measured as an alternative on the target laptop (2026-11-29, release build, `default-syntaxes`,
//! `default-themes`, onig): 0.7 ms to load the syntax set, 1.4 ms with themes, about 2 ms for
//! the first highlighted block of a language (lazy regex compile) and +2.5 MB RSS. That is light
//! enough to swap in later if grammar-accurate highlighting matters; this lexer is the default
//! because it is allocation-light and has no build-time C code (oniguruma).
//! Unknown languages get strings, comments and numbers only.

use crate::doc::{Inline, Run, Syn};

struct Lang {
    keywords: &'static [&'static str],
    line_comment: &'static [&'static str],
    block_comment: bool,
    triple_quotes: bool,
    types_capitalized: bool,
}

const PY: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield", "self", "print",
];
const RS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe",
    "use", "where", "while",
];
const SH: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "case", "esac",
    "function", "return", "export", "local", "echo", "cd", "set",
];
const JS: &[&str] = &[
    "break", "case", "catch", "class", "const", "continue", "default", "delete", "do", "else",
    "export", "extends", "false", "finally", "for", "function", "if", "import", "in", "instanceof",
    "let", "new", "null", "return", "super", "switch", "this", "throw", "true", "try", "typeof",
    "undefined", "var", "void", "while", "yield", "async", "await", "interface", "type", "from",
];
const C: &[&str] = &[
    "auto", "break", "case", "char", "const", "continue", "default", "do", "double", "else", "enum",
    "extern", "float", "for", "goto", "if", "int", "long", "return", "short", "signed", "sizeof",
    "static", "struct", "switch", "typedef", "union", "unsigned", "void", "while", "class",
    "namespace", "template", "public", "private", "include", "define", "true", "false", "nullptr",
];
const SQL: &[&str] = &[
    "select", "from", "where", "group", "by", "order", "join", "left", "right", "inner", "on",
    "as", "and", "or", "not", "insert", "into", "values", "update", "set", "delete", "create",
    "table", "limit", "having", "union", "with", "case", "when", "then", "else", "end", "null",
    "SELECT", "FROM", "WHERE", "GROUP", "BY", "ORDER", "JOIN", "ON", "AS", "AND", "OR", "LIMIT",
];
const DATA: &[&str] = &["true", "false", "null"];

fn lang(name: &str) -> Lang {
    let l = |keywords, line_comment, block_comment, triple_quotes, types_capitalized| Lang {
        keywords,
        line_comment,
        block_comment,
        triple_quotes,
        types_capitalized,
    };
    match name.to_ascii_lowercase().as_str() {
        "py" | "python" | "python3" => l(PY, &["#"], false, true, true),
        "rs" | "rust" => l(RS, &["//"], true, false, true),
        "sh" | "bash" | "shell" | "zsh" | "console" => l(SH, &["#"], false, false, false),
        "js" | "javascript" | "ts" | "typescript" | "jsx" | "tsx" => l(JS, &["//"], true, false, true),
        "c" | "cpp" | "c++" | "h" | "hpp" | "cuda" => l(C, &["//"], true, false, true),
        "sql" => l(SQL, &["--"], true, false, false),
        "json" => l(DATA, &[], false, false, false),
        "toml" | "yaml" | "yml" | "ini" => l(DATA, &["#"], false, false, false),
        _ => l(&[], &["#", "//"], false, false, false),
    }
}

/// Highlight `code` written in `lang`, returning runs that cover `code` exactly.
pub fn runs(lang_name: &str, code: &str) -> Vec<Run> {
    let lang = lang(lang_name);
    let b = code.as_bytes();
    let mut out: Vec<Run> = Vec::new();
    let mut push = |s: usize, e: usize, syn: Option<Syn>| {
        if s >= e {
            return;
        }
        let style = Inline { syn, ..Default::default() };
        if let Some(last) = out.last_mut() {
            if last.style == style && last.end as usize == s {
                last.end = e as u32;
                return;
            }
        }
        out.push(Run { start: s as u32, end: e as u32, style });
    };
    let mut i = 0;
    let mut plain_from = 0;
    while i < b.len() {
        let c = b[i];
        let tok: Option<(usize, Syn)> = if lang.line_comment.iter().any(|p| code[i..].starts_with(p)) {
            let e = code[i..].find('\n').map_or(b.len(), |n| i + n);
            Some((e, Syn::Comment))
        } else if lang.block_comment && code[i..].starts_with("/*") {
            let e = code[i + 2..].find("*/").map_or(b.len(), |n| i + 2 + n + 2);
            Some((e, Syn::Comment))
        } else if c == b'"' || c == b'\'' || c == b'`' {
            let q = c;
            if lang.triple_quotes && b.get(i + 1) == Some(&q) && b.get(i + 2) == Some(&q) {
                let pat = [q, q, q];
                let pat = std::str::from_utf8(&pat).unwrap_or("\"\"\"");
                let e = code[i + 3..].find(pat).map_or(b.len(), |n| i + 3 + n + 3);
                Some((e, Syn::String))
            } else {
                let mut j = i + 1;
                while j < b.len() && b[j] != q && b[j] != b'\n' {
                    if b[j] == b'\\' {
                        j += 1;
                    }
                    j += 1;
                }
                Some(((j + 1).min(b.len()), Syn::String))
            }
        } else if c.is_ascii_digit() && (i == 0 || !is_ident(b[i - 1])) {
            let mut j = i + 1;
            while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'.' || b[j] == b'_') {
                j += 1;
            }
            Some((j, Syn::Number))
        } else if is_ident_start(c) && (i == 0 || !is_ident(b[i - 1])) {
            let mut j = i + 1;
            while j < b.len() && is_ident(b[j]) {
                j += 1;
            }
            let w = &code[i..j];
            let syn = if lang.keywords.contains(&w) {
                Some(Syn::Keyword)
            } else if b.get(j) == Some(&b'(') {
                Some(Syn::Function)
            } else if lang.types_capitalized && w.as_bytes()[0].is_ascii_uppercase() && w.len() > 1 {
                Some(Syn::Type)
            } else {
                None
            };
            match syn {
                Some(s) => Some((j, s)),
                None => {
                    i = j;
                    continue;
                }
            }
        } else {
            None
        };
        match tok {
            Some((e, syn)) => {
                push(plain_from, i, None);
                push(i, e, Some(syn));
                i = e;
                plain_from = e;
            }
            None => {
                // advance one char (keep UTF-8 boundaries)
                i += 1;
                while i < b.len() && !code.is_char_boundary(i) {
                    i += 1;
                }
            }
        }
    }
    push(plain_from, b.len(), None);
    out
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}
fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classes(lang: &str, code: &str) -> Vec<(String, Option<Syn>)> {
        runs(lang, code).iter().map(|r| (code[r.start as usize..r.end as usize].to_string(), r.style.syn)).collect()
    }

    #[test]
    fn python() {
        let c = classes("python", "def f(x):  # hi\n    return \"s\" + 42");
        assert!(c.contains(&("def".into(), Some(Syn::Keyword))));
        assert!(c.contains(&("f".into(), Some(Syn::Function))));
        assert!(c.contains(&("# hi".into(), Some(Syn::Comment))));
        assert!(c.contains(&("\"s\"".into(), Some(Syn::String))));
        assert!(c.contains(&("42".into(), Some(Syn::Number))));
    }

    #[test]
    fn covers_exactly_and_utf8() {
        for (l, code) in [("rs", "let é = \"ü\"; /* c */ x1"), ("zz", "plain ✓ text"), ("py", "'''doc\nx'''")] {
            let r = runs(l, code);
            let mut at = 0;
            for run in &r {
                assert_eq!(run.start, at);
                assert!(code.is_char_boundary(run.end as usize));
                at = run.end;
            }
            assert_eq!(at as usize, code.len());
        }
    }
}
