//! Cleans terminal output across chunk boundaries and retains a UTF-8 display tail.

/// Matches the daemon's per-call live output window.
pub(crate) const TOOL_BYTES: usize = 64 * 1024;

#[derive(Debug, Default, PartialEq, Eq)]
enum Parser {
    #[default]
    Text,
    Escape,
    Csi,
    Osc,
    OscEscape,
}

/// Carries escape and line state between output fragments.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ToolOutput {
    text: String,
    escape: Parser,
    carriage_return: bool,
    truncated: bool,
}

impl ToolOutput {
    /// Returns the cleaned display and copy text.
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// Indicates that earlier output left the display window.
    pub(crate) fn truncated(&self) -> bool {
        self.truncated
    }

    pub(super) fn append(&mut self, chunk: &str) {
        // Bound retained allocation even for a single oversized provider fragment.
        let mut rest = chunk;
        while !rest.is_empty() {
            let (part, next) = rest.split_at(rest.floor_char_boundary(TOOL_BYTES));
            self.clean(part);
            if self.text.len() > TOOL_BYTES {
                let start = self.text.ceil_char_boundary(self.text.len() - TOOL_BYTES);
                self.text.drain(..start);
                self.truncated = true;
            }
            rest = next;
        }
    }

    pub(super) fn persisted(raw: &str) -> String {
        let mut output = Self::default();
        output.clean(raw);
        output.text
    }

    fn clean(&mut self, chunk: &str) {
        use Parser::*;
        for ch in chunk.chars() {
            self.escape = match (&self.escape, ch) {
                (Osc | OscEscape, '\x07' | '\u{9c}') | (OscEscape, '\\') => Text,
                (Osc | OscEscape, '\x1b') => OscEscape,
                (Osc | OscEscape, _) => Osc,
                (_, '\x1b') => Escape,
                (Escape, '[') | (_, '\u{9b}') => Csi,
                (Escape, ']') | (_, '\u{9d}') => Osc,
                (Escape, ' '..='/') => Escape,
                (Escape, _) | (Csi, '@'..='~') => Text,
                (Csi, _) => Csi,
                (Text, '\r') => {
                    self.carriage_return = true;
                    Text
                }
                (Text, '\n') => {
                    self.carriage_return = false;
                    self.text.push(ch);
                    Text
                }
                (Text, _) => {
                    if ch == '\t' || !ch.is_control() {
                        // Defer erasure until printable text distinguishes overwrite from CRLF.
                        if self.carriage_return {
                            self.text
                                .truncate(self.text.rfind('\n').map_or(0, |i| i + 1));
                            self.carriage_return = false;
                        }
                        self.text.push(ch);
                    }
                    Text
                }
            }
        }
    }
}
