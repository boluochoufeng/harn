//! Harn Markdown presentation style and muted 4-hue syntax highlighter matching `index.css`.

use std::ops::Range;

use gpui_kit::base::TextViewStyle;
use gpui_kit::{FontStyle, HighlightStyle};

use crate::theme::{HarnAppearance, HarnPalette};

/// Builds a [`TextViewStyle`] matching `apps/web/src/styles/index.css` Markdown tokens.
#[must_use]
pub(crate) fn harn_text_view_style(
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

/// Computes Harn's muted 4-hue syntax highlight runs (`kw`, `type`, `fn`, `str`, `comment`) for a
/// fenced code block.
#[must_use]
pub(crate) fn highlight_code_4hue(
    lang: Option<&str>,
    code: &str,
    palette: HarnPalette,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let is_code_like = matches!(
        lang.map(str::to_ascii_lowercase).as_deref(),
        Some(
            "rs" | "rust"
                | "ts"
                | "tsx"
                | "js"
                | "jsx"
                | "json"
                | "toml"
                | "sh"
                | "bash"
                | "zsh"
                | "sql"
        )
    );
    if !is_code_like {
        return Vec::new();
    }

    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut runs = Vec::new();
    let mut i = 0;

    while i < len {
        // Line comment (`//` or `#` for shell/toml).
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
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
    use super::highlight_code_4hue;
    use crate::theme::HarnPalette;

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
}
