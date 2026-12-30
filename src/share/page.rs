use codexbridge::SessionMessage;
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd, html};
use url::Url;

const CSS: &str = include_str!("../../ui/snapshot.css");
const SNAPSHOT: &str = include_str!("../../ui/snapshot.html");
const MESSAGE: &str = include_str!("../../ui/message.html");
const JUMP: &str = include_str!("../../ui/jump.html");

/// Render a self-contained, read-only view of the selected conversation messages.
pub(super) fn render(messages: &[SessionMessage]) -> String {
    let count = messages.len();
    let summary = format!("{count} message{}", if count == 1 { "" } else { "s" });
    let jump = if count > 2 {
        JUMP.trim().replace("{{count}}", &count.to_string())
    } else {
        String::new()
    };
    let mut transcript = String::new();
    for (index, message) in messages.iter().enumerate() {
        let number = index + 1;
        let mut body = String::new();
        let (role, speaker, class) = match message {
            SessionMessage::User(text) => {
                escape_html_into(&mut body, text);
                ("user", "User", "user-text")
            }
            SessionMessage::Assistant(text) => {
                render_markdown(&mut body, text);
                ("assistant", "Codex", "markdown")
            }
        };
        // Insert content last so literal strings like "{{number}}" in a
        // conversation can never be interpreted as template placeholders.
        transcript.push_str(
            &MESSAGE
                .replace("{{number}}", &number.to_string())
                .replace("{{label}}", &format!("{number:02}"))
                .replace("{{role}}", role)
                .replace("{{speaker}}", speaker)
                .replace("{{body_class}}", class)
                .replace("{{body}}", &body),
        );
    }
    SNAPSHOT
        .replace("{{css}}", CSS)
        .replace("{{summary}}", &summary)
        .replace("{{jump}}", &jump)
        .replace("{{messages}}", &transcript)
}

pub(super) fn render_markdown(output: &mut String, source: &str) {
    render_markdown_with_files(output, source, |_| None);
}

/// Resolve local Markdown destinations to approved file IDs without exposing
/// filesystem paths to the rendered page.
pub(super) fn render_markdown_with_files(
    output: &mut String,
    source: &str,
    mut resolve: impl FnMut(&str) -> Option<String>,
) {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let mut link_stack = Vec::new();
    let mut image_depth = 0usize;
    let events = Parser::new_ext(source, options).map(|event| match event {
        // The HTML writer otherwise passes raw HTML straight through.
        Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
        // Images are never loaded, even when their URL has an allowed scheme.
        Event::Start(Tag::Image { .. }) => {
            image_depth += 1;
            Event::Text(CowStr::Borrowed("[image: "))
        }
        Event::End(TagEnd::Image) => {
            image_depth = image_depth.saturating_sub(1);
            Event::Text(CowStr::Borrowed("]"))
        }
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => {
            let url = if image_depth > 0 {
                None
            } else {
                safe_link(&dest_url).or_else(|| {
                    local_link(&dest_url)
                        .then(|| resolve(&dest_url))
                        .flatten()
                        .and_then(|id| valid_file_id(&id).then(|| format!("/s/{id}/download")))
                })
            };
            if let Some(url) = url {
                link_stack.push(true);
                Event::Start(Tag::Link {
                    link_type,
                    dest_url: CowStr::from(url),
                    title,
                    id,
                })
            } else {
                link_stack.push(false);
                Event::Text(CowStr::Borrowed(""))
            }
        }
        Event::End(TagEnd::Link) => {
            if link_stack.pop().unwrap_or(false) {
                Event::End(TagEnd::Link)
            } else {
                Event::Text(CowStr::Borrowed(""))
            }
        }
        other => other,
    });
    html::push_html(output, events);
}

fn local_link(destination: &str) -> bool {
    if destination.is_empty()
        || destination.starts_with("//")
        || destination.starts_with("\\\\")
        || destination
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("%2f%2f"))
    {
        return false;
    }
    match Url::parse(destination) {
        Ok(url) if url.scheme() == "file" => url
            .host_str()
            .is_none_or(|host| host.eq_ignore_ascii_case("localhost")),
        Ok(url) if url.scheme() == "sandbox" => url.host_str().is_none(),
        Ok(_) => false,
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            let first = destination
                .split(['/', '?', '#'])
                .next()
                .unwrap_or_default();
            !first.contains(':') && !first.to_ascii_lowercase().contains("%3a")
        }
        Err(_) => false,
    }
}

fn valid_file_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn safe_link(destination: &str) -> Option<String> {
    let url = Url::parse(destination).ok()?;
    if matches!(url.scheme(), "https" | "http")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
    {
        Some(url.to_string())
    } else {
        None
    }
}

fn escape_html_into(output: &mut String, source: &str) {
    for character in source.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            _ => output.push(character),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_text_is_literal_and_escaped() {
        let page = render(&[SessionMessage::User(
            "# literal\n<script>alert('x')</script> & <b>hi</b>".into(),
        )]);
        assert!(page.contains(
            "# literal\n&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; &lt;b&gt;hi&lt;/b&gt;"
        ));
        assert!(!page.contains("<script>"));
        assert!(!page.contains("<b>hi</b>"));
        assert!(page.contains("1 message</p>"));
        assert!(page.contains("Message 1 from User"));
    }

    #[test]
    fn assistant_markdown_escapes_html_and_never_renders_images() {
        let page = render(&[SessionMessage::Assistant(
            "**hello** <img src=\"https://example.com/pixel\"> ![alt](https://example.com/pixel)\n\n<script>alert(1)</script>".into(),
        )]);
        assert!(page.contains("<strong>hello</strong>"));
        assert!(page.contains("&lt;img src="));
        assert!(page.contains("[image: alt]"));
        assert!(page.contains("&lt;script&gt;"));
        assert!(!page.contains("<img"));
        assert!(!page.contains("<script>"));
    }

    #[test]
    fn links_require_http_or_https() {
        let page = render(&[SessionMessage::Assistant(
            "[good](https://example.com/?x=1&y=2) [bad](javascript:alert%281%29) [local](file:///secret) [credentials](https://name:password@example.com/)".into(),
        )]);
        assert!(page.contains("href=\"https://example.com/?x=1&amp;y=2\""));
        assert!(!page.contains("href=\"javascript:"));
        assert!(!page.contains("href=\"file:"));
        assert!(!page.contains("href=\"https://name:password@"));
        assert!(page.contains("bad"));
        assert!(page.contains("local"));
    }

    #[test]
    fn supports_cjk_tables_and_code() {
        let page = render(&[
            SessionMessage::User("你好\n```literal```".into()),
            SessionMessage::Assistant(
                "| 项目 | 值 |\n| --- | --- |\n| 编码 | `测试` |\n\n```rust\nlet n = 1 < 2;\n```"
                    .into(),
            ),
        ]);
        assert!(page.contains("你好\n```literal```"));
        assert!(page.contains("<table>"));
        assert!(page.contains("<code>测试</code>"));
        assert!(page.contains("let n = 1 &lt; 2;"));
        assert!(page.contains("2 messages</p>"));
    }

    #[test]
    fn local_links_resolve_to_valid_file_ids_and_keep_labels() {
        let id = "0123456789abcdef0123456789abcdef";
        let source = "[**report**](reports/annual%20report.md) [absolute](/project/page.html) [sandbox](sandbox:/project/chart.svg) [file](file:///project/data.csv)";
        let mut destinations = Vec::new();
        let mut html = String::new();
        render_markdown_with_files(&mut html, source, |destination| {
            destinations.push(destination.to_owned());
            Some(id.to_owned())
        });
        assert_eq!(
            destinations,
            [
                "reports/annual%20report.md",
                "/project/page.html",
                "sandbox:/project/chart.svg",
                "file:///project/data.csv",
            ]
        );
        assert_eq!(
            html.matches(&format!("href=\"/s/{id}/download\"")).count(),
            4
        );
        assert!(html.contains("<strong>report</strong>"));
        assert!(html.contains(">absolute</a>"));
    }

    #[test]
    fn remote_and_unsafe_schemes_never_reach_file_resolver() {
        let source = "[web](https://example.com/path) [http](http://example.com/) [relative](//example.com/file) [js](javascript:alert%281%29) [mail](mailto:me@example.com) [data](data:text/plain,secret) [auth](https://user:secret@example.com/) [encoded](https%3A%2F%2Fevil.example/) [remote-file](file://evil.example/project/a.md) [remote-sandbox](sandbox://evil.example/project/a.md)";
        let mut seen = Vec::new();
        let mut html = String::new();
        render_markdown_with_files(&mut html, source, |destination| {
            seen.push(destination.to_owned());
            Some("0123456789abcdef0123456789abcdef".into())
        });
        assert!(seen.is_empty(), "unexpected local destinations: {seen:?}");
        assert!(html.contains("href=\"https://example.com/path\""));
        assert!(html.contains("href=\"http://example.com/\""));
        assert_eq!(html.matches("href=").count(), 2);
        assert!(html.contains("relative"));
        assert!(html.contains("js"));
    }

    #[test]
    fn invalid_ids_and_non_links_cannot_create_file_hrefs() {
        let source = "[bad](file:///project/a.md) ![image](file:///project/b.md) `code [x](file:///project/c.md)` <a href=\"file:///project/d.md\">raw</a>";
        for bad_id in [
            "ABCDEF0123456789abcdef0123456789",
            "../0123456789abcdef0123456789abcd",
            "short",
        ] {
            let mut seen = Vec::new();
            let mut html = String::new();
            render_markdown_with_files(&mut html, source, |destination| {
                seen.push(destination.to_owned());
                Some(bad_id.to_owned())
            });
            assert_eq!(seen, ["file:///project/a.md"]);
            assert!(!html.contains("href=\"/s/"));
            assert!(!html.contains("<img"));
            assert!(html.contains("[image: image]"));
            assert!(html.contains("&lt;a href="));
        }
    }
}
