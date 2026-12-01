use teloxide::utils::html::expandable_blockquote;

pub const DEFAULT_COLLAPSE_LINES: usize = 5;
pub(crate) const BLOCKQUOTE_OPEN: &str = "<blockquote>";
pub(crate) const BLOCKQUOTE_CLOSE: &str = "</blockquote>";
const PREFORMATTED_OPEN: &str = "<pre>";
const PREFORMATTED_CLOSE: &str = "</pre>";
pub(crate) const MAX_TEXT_LENGTH: usize = 4096;

struct HtmlTag {
    opening: String,
    closing: &'static str,
}

#[derive(Default)]
pub(crate) struct HtmlWriter {
    html: String,
    text: String,
    newlines: usize,
    content_lines: usize,
    collapse_lines: usize,
    tags: Vec<HtmlTag>,
}

pub(crate) struct RenderedText {
    pub(crate) html: String,
    pub(crate) text: String,
}

pub(crate) fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

impl HtmlWriter {
    pub(crate) fn new(collapse_lines: usize) -> Self {
        Self {
            collapse_lines,
            ..Self::default()
        }
    }

    pub(crate) fn text(&mut self, text: &str) {
        self.text.push_str(text);
        for character in text.chars() {
            match character {
                '&' => self.html.push_str("&amp;"),
                '<' => self.html.push_str("&lt;"),
                '>' => self.html.push_str("&gt;"),
                '"' => self.html.push_str("&quot;"),
                _ => self.html.push(character),
            }
            if character == '\n' {
                self.newlines += 1;
            }
            if !character.is_whitespace() {
                self.content_lines = self.newlines + 1;
            }
        }
    }

    pub(crate) fn open(&mut self, opening: impl Into<String>, closing: &'static str) {
        let opening = opening.into();
        self.html.push_str(&opening);
        self.tags.push(HtmlTag { opening, closing });
    }

    pub(crate) fn close(&mut self) {
        if let Some(tag) = self.tags.pop() {
            self.html.push_str(tag.closing);
        }
    }

    pub(crate) fn code(&mut self, text: &str, block: bool) {
        let suspended = std::mem::take(&mut self.tags);
        for tag in suspended.iter().rev() {
            self.html.push_str(tag.closing);
        }
        if block {
            self.open(PREFORMATTED_OPEN, PREFORMATTED_CLOSE);
        } else {
            self.open("<code>", "</code>");
        }
        self.text(text);
        self.close();
        for tag in suspended {
            self.open(tag.opening, tag.closing);
        }
    }

    pub(crate) fn finish(mut self) -> Option<RenderedText> {
        if self.content_lines == 0 {
            return None;
        }
        for tag in self.tags.iter().rev() {
            self.html.push_str(tag.closing);
        }
        if self.collapse_lines != 0 && self.content_lines > self.collapse_lines {
            // Telegram Desktop ends the expandable region when a preformatted
            // block starts. Keep its escaped text inside the quote.
            self.html = expandable_blockquote(
                &self
                    .html
                    .replace(BLOCKQUOTE_OPEN, "")
                    .replace(BLOCKQUOTE_CLOSE, "")
                    .replace(PREFORMATTED_OPEN, "")
                    .replace(PREFORMATTED_CLOSE, ""),
            );
        }
        Some(RenderedText {
            html: self.html,
            text: self.text,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{HtmlWriter, escape_html};

    #[test]
    fn escapes_text_and_link_attributes() {
        let mut writer = HtmlWriter::default();
        writer.text("<tag> & \"text\"");
        let rendered = writer.finish().unwrap();
        assert_eq!(rendered.html, "&lt;tag&gt; &amp; &quot;text&quot;");
        assert_eq!(rendered.text, "<tag> & \"text\"");
        assert_eq!(escape_html("a\"&<b>"), "a&quot;&amp;&lt;b&gt;");
    }

    #[test]
    fn omits_empty_output_and_empty_formatting() {
        let mut writer = HtmlWriter::default();
        writer.open("<b>", "</b>");
        writer.close();
        assert!(writer.finish().is_none());
    }

    #[test]
    fn omits_whitespace_only_messages() {
        let mut writer = HtmlWriter::default();
        writer.text("  \n\t");
        assert!(writer.finish().is_none());
    }

    #[test]
    fn suspends_other_formatting_around_code() {
        let mut writer = HtmlWriter::default();
        writer.open("<b>", "</b>");
        writer.text("Run ");
        writer.code("a < b", false);
        writer.text(" now");
        writer.close();
        assert_eq!(
            writer.finish().unwrap().html,
            "<b>Run </b><code>a &lt; b</code><b> now</b>"
        );
    }
}
