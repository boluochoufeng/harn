//! Harn Markdown presentation style and muted 4-hue syntax highlighter matching `index.css`.

use std::ops::Range;

use gpui_kit::base::TextViewStyle;
use gpui_kit::{FontStyle, HighlightStyle};

use super::theme::{HarnAppearance, HarnPalette};

/// Builds a [`TextViewStyle`] matching `apps/web/src/styles/index.css` Markdown tokens.
#[must_use]
pub(super) fn harn_text_view_style(
    palette: HarnPalette,
    appearance: HarnAppearance,
) -> TextViewStyle {
    TextViewStyle::default()
        .with_foreground(palette.fg)
        .with_muted_foreground(palette.fg_muted)
        .with_link(palette.fg)
        .with_selection(palette.selection)
        .with_code_background(palette.code_bg)
        .with_border(palette.border)
        .with_inline_code(HighlightStyle {
            background_color: Some(palette.elevated_2),
            color: Some(palette.fg),
            ..Default::default()
        })
        .with_dark(appearance == HarnAppearance::Dark)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineCommentSyntax {
    DoubleSlash,
    Hash,
    DoubleDash,
}

impl LineCommentSyntax {
    fn for_lang(lang: &str) -> Option<Self> {
        match lang.to_ascii_lowercase().as_str() {
            "rs" | "rust" | "ts" | "tsx" | "typescript" | "js" | "jsx" | "javascript" | "json" => {
                Some(Self::DoubleSlash)
            }
            "sh" | "bash" | "zsh" | "toml" => Some(Self::Hash),
            "sql" => Some(Self::DoubleDash),
            _ => None,
        }
    }

    fn starts_at(self, bytes: &[u8], index: usize) -> bool {
        match self {
            Self::DoubleSlash => {
                index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'/'
            }
            Self::Hash => bytes[index] == b'#',
            Self::DoubleDash => {
                index + 1 < bytes.len() && bytes[index] == b'-' && bytes[index + 1] == b'-'
            }
        }
    }
}

/// Computes Harn's muted 4-hue syntax highlight runs (`kw`, `type`, `fn`, `str`, `comment`) for a
/// fenced code block.
#[must_use]
pub(crate) fn highlight_code_4hue(
    lang: Option<&str>,
    code: &str,
    palette: HarnPalette,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let Some(comment_syntax) = lang.and_then(LineCommentSyntax::for_lang) else {
        return Vec::new();
    };

    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut runs = Vec::new();
    let mut i = 0;

    while i < len {
        // Line comment (`//`, `#`, or `--` depending on the fenced language).
        if comment_syntax.starts_at(bytes, i) {
            let start = i;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            runs.push((
                start..i,
                HighlightStyle {
                    color: Some(palette.syn_comment),
                    font_style: Some(FontStyle::Italic),
                    ..Default::default()
                },
            ));
            continue;
        }

        // Double-quoted string literal.
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' {
                    break;
                }
                i += 1;
            }
            runs.push((
                start..i,
                HighlightStyle {
                    color: Some(palette.syn_str),
                    ..Default::default()
                },
            ));
            continue;
        }

        // Numeric literal.
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            runs.push((
                start..i,
                HighlightStyle {
                    color: Some(palette.syn_fn),
                    ..Default::default()
                },
            ));
            continue;
        }

        // Identifier / keyword / type / function call.
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &code[start..i];
            if is_keyword(word) {
                runs.push((
                    start..i,
                    HighlightStyle {
                        color: Some(palette.syn_kw),
                        ..Default::default()
                    },
                ));
            } else if i < len && bytes[i] == b'(' {
                runs.push((
                    start..i,
                    HighlightStyle {
                        color: Some(palette.syn_fn),
                        ..Default::default()
                    },
                ));
            } else if word.as_bytes().first().is_some_and(u8::is_ascii_uppercase) {
                runs.push((
                    start..i,
                    HighlightStyle {
                        color: Some(palette.syn_type),
                        ..Default::default()
                    },
                ));
            }
            continue;
        }

        i += 1;
    }

    runs
}

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "pub"
            | "fn"
            | "let"
            | "mut"
            | "if"
            | "else"
            | "match"
            | "return"
            | "struct"
            | "enum"
            | "impl"
            | "trait"
            | "for"
            | "in"
            | "while"
            | "loop"
            | "use"
            | "mod"
            | "const"
            | "async"
            | "await"
            | "move"
            | "self"
            | "Self"
            | "true"
            | "false"
            | "function"
            | "export"
            | "import"
            | "from"
            | "type"
            | "interface"
    )
}

#[cfg(test)]
mod tests {
    use super::super::theme::HarnPalette;
    use super::highlight_code_4hue;

    #[test]
    fn highlights_rust_keywords_types_functions_strings_and_comments() {
        let palette = HarnPalette::dark();
        let code =
            "pub fn toggle(x: Option<usize>) -> bool { // ok\n    let s = \"hi\";\n    run(1)\n}";
        let runs = highlight_code_4hue(Some("rust"), code, palette);
        assert!(
            runs.iter()
                .any(|(_, style)| style.color == Some(palette.syn_kw))
        );
        assert!(
            runs.iter()
                .any(|(_, style)| style.color == Some(palette.syn_type))
        );
        assert!(
            runs.iter()
                .any(|(_, style)| style.color == Some(palette.syn_fn))
        );
        assert!(
            runs.iter()
                .any(|(_, style)| style.color == Some(palette.syn_str))
        );
        assert!(
            runs.iter()
                .any(|(_, style)| style.color == Some(palette.syn_comment))
        );
    }

    #[test]
    fn highlights_shell_and_toml_hash_comments_and_ignores_rust_hash_attributes() {
        let palette = HarnPalette::dark();
        let shell = "# run desktop tests\ncargo test --offline # inline";
        let shell_runs = highlight_code_4hue(Some("sh"), shell, palette);
        let shell_comments: Vec<&str> = shell_runs
            .iter()
            .filter(|(_, style)| style.color == Some(palette.syn_comment))
            .map(|(range, _)| &shell[range.clone()])
            .collect();
        assert_eq!(shell_comments, vec!["# run desktop tests", "# inline"]);

        let toml = "[package]\nname = \"harn\" # crate name";
        let toml_runs = highlight_code_4hue(Some("toml"), toml, palette);
        let toml_comments: Vec<&str> = toml_runs
            .iter()
            .filter(|(_, style)| style.color == Some(palette.syn_comment))
            .map(|(range, _)| &toml[range.clone()])
            .collect();
        assert_eq!(toml_comments, vec!["# crate name"]);

        let rust = "#[cfg(test)]\nmod tests {} // ok";
        let rust_runs = highlight_code_4hue(Some("rust"), rust, palette);
        let rust_comments: Vec<&str> = rust_runs
            .iter()
            .filter(|(_, style)| style.color == Some(palette.syn_comment))
            .map(|(range, _)| &rust[range.clone()])
            .collect();
        assert_eq!(rust_comments, vec!["// ok"]);
    }

    #[test]
    fn highlights_sql_double_dash_comments_and_skips_unknown_languages() {
        let palette = HarnPalette::dark();
        let sql = "-- query active threads\nselect count(*) from threads;";
        let sql_runs = highlight_code_4hue(Some("sql"), sql, palette);
        let sql_comments: Vec<&str> = sql_runs
            .iter()
            .filter(|(_, style)| style.color == Some(palette.syn_comment))
            .map(|(range, _)| &sql[range.clone()])
            .collect();
        assert_eq!(sql_comments, vec!["-- query active threads"]);

        assert!(highlight_code_4hue(Some("plaintext"), "// not highlighted", palette).is_empty());
        assert!(highlight_code_4hue(None, "fn main() {}", palette).is_empty());
    }

    #[test]
    fn highlights_normalized_typescript_and_javascript_language_names() {
        let palette = HarnPalette::dark();
        let ts = "export const label = \"harn\"; // ts comment";
        let js = "function run() { return \"ok\"; } // js comment";

        for (lang, src, comment) in [
            ("typescript", ts, "// ts comment"),
            ("javascript", js, "// js comment"),
        ] {
            let runs = highlight_code_4hue(Some(lang), src, palette);
            assert!(
                !runs.is_empty(),
                "expected syntax highlight runs for {lang}"
            );
            assert!(
                runs.iter().any(|(range, style)| {
                    style.color == Some(palette.syn_comment) && &src[range.clone()] == comment
                }),
                "expected comment highlight for {lang}"
            );
            assert!(
                runs.iter()
                    .any(|(_, style)| style.color == Some(palette.syn_str)),
                "expected string highlight for {lang}"
            );
        }
    }
}
