//! Harn Markdown presentation style and muted 4-hue syntax highlighter matching `index.css`.

use std::ops::Range;

use gpui_kit::base::TextViewStyle;
use gpui_kit::{FontStyle, HighlightStyle, StyleRefinement, Styled as _, px};

use super::theme::{HarnAppearance, HarnFonts, HarnPalette};

/// Builds a [`TextViewStyle`] matching `apps/web/src/styles/index.css` Markdown tokens.
#[must_use]
pub(super) fn harn_text_view_style(palette: &HarnPalette) -> TextViewStyle {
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
        .with_dark(palette.appearance == HarnAppearance::Dark)
}

/// Computes diff line foreground and background highlight runs for captured unified patches.
#[must_use]
pub(crate) fn highlight_diff_lines(
    code: &str,
    palette: &HarnPalette,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut runs = Vec::new();
    let mut offset = 0usize;
    let mut in_hunk = false;

    for segment in code.split_inclusive('\n') {
        let trimmed_end = segment.trim_end_matches(['\r', '\n']);
        let line_len = trimmed_end.len();
        let range = offset..(offset + line_len);
        offset += segment.len();

        if line_len == 0 {
            continue;
        }
        if trimmed_end.starts_with("@@") {
            in_hunk = true;
            runs.push((
                range,
                HighlightStyle {
                    color: Some(palette.fg_muted),
                    background_color: Some(palette.elevated),
                    ..Default::default()
                },
            ));
        } else if !in_hunk
            && (trimmed_end.starts_with("+++ ")
                || trimmed_end.starts_with("--- ")
                || trimmed_end.starts_with("diff ")
                || trimmed_end.starts_with("index "))
        {
            runs.push((
                range,
                HighlightStyle {
                    color: Some(palette.fg_muted),
                    ..Default::default()
                },
            ));
        } else if trimmed_end.starts_with('+') && !trimmed_end.starts_with("+++ ") {
            runs.push((
                range,
                HighlightStyle {
                    color: Some(palette.diff_add_fg),
                    background_color: Some(palette.diff_add_bg),
                    ..Default::default()
                },
            ));
        } else if trimmed_end.starts_with('-') && !trimmed_end.starts_with("--- ") {
            runs.push((
                range,
                HighlightStyle {
                    color: Some(palette.diff_del_fg),
                    background_color: Some(palette.diff_del_bg),
                    ..Default::default()
                },
            ));
        } else {
            runs.push((
                range,
                HighlightStyle {
                    color: Some(palette.fg_2),
                    ..Default::default()
                },
            ));
        }
    }

    runs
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
    palette: &HarnPalette,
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

fn external(url: &str) -> bool {
    let Some((scheme, authority)) = url.split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        && !authority.starts_with(['/', '?', '#'])
        && !url.contains(['\\', ' '])
        && !url.chars().any(char::is_control)
        && url::Url::parse(url).is_ok_and(|u| u.has_host())
}

/// Displays literal tool output with selection, compact borderless padding, and no code actions.
pub(crate) fn read_only_code_drawer(
    view: &gpui_kit::Entity<gpui_kit::base::TextViewState>,
    palette: &HarnPalette,
) -> gpui_kit::base::TextView {
    let style = harn_text_view_style(palette).with_code_block(
        StyleRefinement::default()
            .px(px(12.))
            .py(px(8.))
            .border_0()
            .rounded(px(0.)),
    );
    gpui_kit::base::TextView::new(view)
        .style(style)
        .selectable(true)
        .markdown_raw_html(false)
        .link(|_, _| None)
        .image_source(|_| gpui_kit::ImageSource::Custom(std::sync::Arc::new(|_, _| None)))
}

/// Displays captured per-file unified diffs with red/green line highlighting, selection, and search
/// highlight support.
pub(crate) fn read_only_diff_drawer(
    view: &gpui_kit::Entity<gpui_kit::base::TextViewState>,
    palette: &HarnPalette,
) -> gpui_kit::base::TextView {
    let palette = *palette;
    read_only_code_drawer(view, &palette)
        .code_block_highlighter(move |block| highlight_diff_lines(block.code().as_ref(), &palette))
}

/// Applies Harn Markdown styling with top clearance for floating code-block actions and disables
/// implicit resource access.
pub(crate) fn read_only_markdown(
    view: &gpui_kit::Entity<gpui_kit::base::TextViewState>,
    palette: &HarnPalette,
) -> gpui_kit::base::TextView {
    use gpui_kit::component::{Icon, IconName, h_flex};
    use gpui_kit::{
        ClipboardItem, InteractiveElement as _, ParentElement as _,
        StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div, px,
    };
    let style = harn_text_view_style(palette).with_code_block(
        StyleRefinement::default()
            .pt(px(30.))
            .pb(px(12.))
            .px(px(14.))
            .rounded(px(8.)),
    );
    let fg = palette.fg;
    let fg_muted = palette.fg_muted;
    let ready_fg = palette.ready_fg;
    let hover = palette.hover;
    gpui_kit::base::TextView::new(view)
        .style(style)
        .selectable(true)
        .markdown_raw_html(false)
        .link(|link, _| external(&link.url).then(|| link.clone()))
        .on_link_click(|url, _, _, cx| {
            if external(url) {
                cx.open_url(url)
            }
        })
        .image_source(|_| gpui_kit::ImageSource::Custom(std::sync::Arc::new(|_, _| None)))
        .code_block_actions(move |block, window, cx| {
            let code = block.code();
            let mono_font = HarnFonts::global(cx).mono;
            let feedback =
                window.use_keyed_state("copy-feedback", cx, |_, _| None::<gpui_kit::Task<()>>);
            let copied = feedback.read(cx).is_some();
            let lang = block
                .lang()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.to_string());
            h_flex()
                .gap(px(6.))
                .items_center()
                .children(lang.map(|lang| {
                    div()
                        .font_family(mono_font.clone())
                        .text_size(px(11.))
                        .text_color(fg_muted)
                        .px(px(4.))
                        .child(lang)
                }))
                .child(
                    h_flex()
                        .id("copy-code")
                        .aria_label(if copied { "Copied" } else { "Copy code" })
                        .test_support()
                        .h(px(22.))
                        .px(px(6.))
                        .gap(px(4.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(if copied { ready_fg } else { fg_muted })
                        .hover(move |s| s.bg(hover).text_color(fg))
                        .child(if copied {
                            Icon::new(IconName::Check)
                                .size(px(11.))
                                .text_color(ready_fg)
                        } else {
                            Icon::new(IconName::Copy).size(px(11.)).text_color(fg_muted)
                        })
                        .child(if copied { "Copied" } else { "Copy" })
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()));
                            feedback.update(cx, |timer, cx| {
                                *timer = Some(cx.spawn(async move |this, cx| {
                                    cx.background_executor()
                                        .timer(std::time::Duration::from_millis(1200))
                                        .await;
                                    let _ = this.update(cx, |timer, cx| {
                                        *timer = None;
                                        cx.notify()
                                    });
                                }));
                                cx.notify();
                            });
                        }),
                )
        })
}

/// Exposes only finished, pointer-positioned selections to a conversation owner.
pub(crate) fn selectable_markdown(
    view: &gpui_kit::Entity<gpui_kit::base::TextViewState>,
    palette: &HarnPalette,
    report: impl Fn(
        Option<(String, gpui_kit::Point<gpui_kit::Pixels>)>,
        &mut gpui_kit::Window,
        &mut gpui_kit::App,
    ) + 'static,
) -> gpui_kit::base::TextView {
    read_only_markdown(view, palette).on_selection_change(move |selection, w, cx| {
        report(
            selection
                .filter(|s| !s.text.is_empty())
                .and_then(|s| Some((s.text.clone(), s.position?))),
            w,
            cx,
        );
    })
}

#[cfg(test)]
mod tests {
    use super::super::theme::HarnPalette;
    use super::{external, highlight_code_4hue, highlight_diff_lines};

    #[test]
    fn highlights_rust_keywords_types_functions_strings_and_comments() {
        let palette = HarnPalette::dark();
        let code =
            "pub fn toggle(x: Option<usize>) -> bool { // ok\n    let s = \"hi\";\n    run(1)\n}";
        let runs = highlight_code_4hue(Some("rust"), code, &palette);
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
        let shell_runs = highlight_code_4hue(Some("sh"), shell, &palette);
        let shell_comments: Vec<&str> = shell_runs
            .iter()
            .filter(|(_, style)| style.color == Some(palette.syn_comment))
            .map(|(range, _)| &shell[range.clone()])
            .collect();
        assert_eq!(shell_comments, vec!["# run desktop tests", "# inline"]);

        let toml = "[package]\nname = \"harn\" # crate name";
        let toml_runs = highlight_code_4hue(Some("toml"), toml, &palette);
        let toml_comments: Vec<&str> = toml_runs
            .iter()
            .filter(|(_, style)| style.color == Some(palette.syn_comment))
            .map(|(range, _)| &toml[range.clone()])
            .collect();
        assert_eq!(toml_comments, vec!["# crate name"]);

        let rust = "#[cfg(test)]\nmod tests {} // ok";
        let rust_runs = highlight_code_4hue(Some("rust"), rust, &palette);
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
        let sql_runs = highlight_code_4hue(Some("sql"), sql, &palette);
        let sql_comments: Vec<&str> = sql_runs
            .iter()
            .filter(|(_, style)| style.color == Some(palette.syn_comment))
            .map(|(range, _)| &sql[range.clone()])
            .collect();
        assert_eq!(sql_comments, vec!["-- query active threads"]);

        assert!(highlight_code_4hue(Some("plaintext"), "// not highlighted", &palette).is_empty());
        assert!(highlight_code_4hue(None, "fn main() {}", &palette).is_empty());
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
            let runs = highlight_code_4hue(Some(lang), src, &palette);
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

    #[test]
    fn diff_highlighter_colors_hunks_additions_deletions_and_context() {
        let palette = HarnPalette::dark();
        let patch = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n ctx\n";
        let runs = highlight_diff_lines(patch, &palette);
        assert!(runs.iter().any(|(range, style)| {
            &patch[range.clone()] == "@@ -1,2 +1,2 @@"
                && style.background_color == Some(palette.elevated)
        }));
        assert!(runs.iter().any(|(range, style)| {
            &patch[range.clone()] == "+new"
                && style.color == Some(palette.diff_add_fg)
                && style.background_color == Some(palette.diff_add_bg)
        }));
        assert!(runs.iter().any(|(range, style)| {
            &patch[range.clone()] == "-old"
                && style.color == Some(palette.diff_del_fg)
                && style.background_color == Some(palette.diff_del_bg)
        }));
        assert!(runs.iter().any(|(range, style)| {
            &patch[range.clone()] == " ctx"
                && style.color == Some(palette.fg_2)
                && style.background_color.is_none()
        }));
    }

    #[test]
    fn markdown_only_opens_absolute_web_links() {
        for link in ["https://example.com/a?q=b", "HTTP://localhost:8090"] {
            assert!(external(link));
        }
        for link in [
            "data:text/html,x",
            "javascript:alert(1)",
            "file:///tmp/a",
            "http:example.com",
            "https:///example.com",
            "https://",
            "/relative",
            "https://bad host",
            "https://x\\y",
        ] {
            assert!(!external(link), "{link}");
        }
    }
}
