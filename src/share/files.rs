//! A bounded set of selected files and files produced by shared Codex turns.
//! File paths never appear in HTTP routes; each visible file gets its own capability.

use std::{
    io,
    io::Read,
    ops::Range,
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

use axum::{
    body::{Body, Bytes},
    http::{StatusCode, header},
    response::Response,
};
use cap_std::{ambient_authority, fs::Dir};
use percent_encoding::percent_decode_str;
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use serde::Serialize;
use serde_json::{Value, json};

const MAX_FILES: usize = 24;
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const PREVIEW_CSP: &str = "sandbox allow-scripts; default-src 'none'; img-src data: blob:; script-src 'unsafe-inline'; style-src 'unsafe-inline'; font-src data:; connect-src 'none'; media-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";
const PREVIEW_HTML: &str = include_str!("../../ui/file-preview.html");

pub(super) struct Files {
    root: PathBuf,
    dir: Dir,
    started: SystemTime,
    entries: Vec<Entry>,
}

/// Links a code block in the original answer to the latest file in the viewer.
/// Plain HTML answers have no fenced block and use the entire answer.
#[derive(Serialize)]
pub(super) struct Attachment {
    id: String,
    block: Option<usize>,
}

struct Entry {
    token: String,
    name: String,
    source: Source,
    content: Option<Bytes>,
    stamp: Option<Stamp>,
    version: u64,
}

#[derive(PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
}

enum ReadResult {
    Unchanged,
    Content(Vec<u8>, Stamp),
    Unavailable,
}

enum Source {
    Disk { path: PathBuf, access: DiskAccess },
    Answer,
}

enum DiskAccess {
    Selected,
    Live(SystemTime),
    During(Range<SystemTime>),
}

impl DiskAccess {
    fn accepts(&self, modified: SystemTime) -> bool {
        match self {
            Self::Selected => true,
            Self::Live(start) => modified >= *start,
            Self::During(window) => window.contains(&modified),
        }
    }
}

impl Files {
    pub(super) fn new(root: PathBuf, selected: &[PathBuf]) -> io::Result<Self> {
        let root = root.canonicalize()?;
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "share root is not a directory",
            ));
        }
        let dir = Dir::open_ambient_dir(&root, ambient_authority())?;
        let mut this = Self {
            root,
            dir,
            started: SystemTime::now(),
            entries: Vec::new(),
        };
        for path in selected {
            this.track(path, false)?;
        }
        this.refresh();
        Ok(this)
    }

    pub(super) fn has_disk_files(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| matches!(entry.source, Source::Disk { .. }))
    }

    pub(super) fn refresh(&mut self) -> bool {
        let mut changed = false;
        let mut total = self
            .entries
            .iter()
            .filter(|entry| matches!(entry.source, Source::Answer))
            .map(|entry| entry.content.as_ref().map_or(0, Bytes::len))
            .sum::<usize>();
        for entry in &mut self.entries {
            let Source::Disk { path, access } = &entry.source else {
                continue;
            };
            let remaining = MAX_TOTAL_BYTES.saturating_sub(total);
            match read_safe(
                &self.dir,
                path,
                remaining.min(MAX_FILE_BYTES),
                access,
                entry.stamp.as_ref(),
            ) {
                ReadResult::Unchanged => {}
                ReadResult::Content(bytes, stamp) => {
                    if entry.content.as_deref() != Some(bytes.as_slice()) {
                        entry.content = Some(Bytes::from(bytes));
                        entry.version = entry.version.saturating_add(1);
                        changed = true;
                    }
                    entry.stamp = Some(stamp);
                }
                ReadResult::Unavailable => {
                    entry.stamp = None;
                    if entry.content.take().is_some() {
                        entry.version = entry.version.saturating_add(1);
                        changed = true;
                    }
                }
            }
            total += entry.content.as_ref().map_or(0, Bytes::len);
        }
        changed
    }

    pub(super) fn changed(&mut self, paths: &[PathBuf]) -> bool {
        let mut added = false;
        for path in paths {
            added |= self.track(path, true).unwrap_or(false);
        }
        self.refresh() || added
    }

    /// A command can create a file without emitting a Codex fileChange. Only
    /// consider exact links in a visible answer, never arbitrary command output.
    /// A link alone cannot grant access to a pre-existing project file.
    pub(super) fn resolve_link(
        &mut self,
        destination: &str,
        generated: Option<&Range<SystemTime>>,
    ) -> Option<String> {
        let relative = self.relative_path(&link_path(destination)?).ok()?;
        let existing = self.disk_index(&relative);
        if let Some(index) = existing {
            let entry = &self.entries[index];
            if entry.content.is_some()
                || matches!(
                    entry.source,
                    Source::Disk {
                        access: DiskAccess::Selected,
                        ..
                    }
                )
            {
                return Some(entry.token.clone());
            }
        }
        let window = generated?;
        if existing.is_none() && self.entries.len() >= MAX_FILES {
            return None;
        }
        let name = relative.file_name()?.to_str()?;
        if kind(name) == "download" {
            return None;
        }
        let limit = MAX_FILE_BYTES.min(MAX_TOTAL_BYTES.saturating_sub(self.bytes_used()));
        let during = DiskAccess::During(window.clone());
        let ReadResult::Content(bytes, stamp) =
            read_safe(&self.dir, &relative, limit, &during, None)
        else {
            return None;
        };
        // Continue watching new exports. A restored file stays restricted to
        // its original turn until a new turn exports or edits it again.
        let access = if window.start >= self.started {
            DiskAccess::Live(window.start)
        } else {
            during
        };
        let entry = match existing {
            Some(index) => {
                self.entries[index].source = Source::Disk {
                    path: relative,
                    access,
                };
                &mut self.entries[index]
            }
            None => {
                self.entries.push(disk_entry(relative, access).ok()?);
                self.entries.last_mut()?
            }
        };
        entry.content = Some(Bytes::from(bytes));
        entry.stamp = Some(stamp);
        entry.version = entry.version.saturating_add(1);
        Some(entry.token.clone())
    }

    pub(super) fn capture_answer(&mut self, text: &str) -> Vec<Attachment> {
        if text.len() > MAX_TOTAL_BYTES {
            return Vec::new();
        }
        let mut artifacts = Vec::new();
        let trimmed = text.trim();
        if is_complete_html(trimmed) {
            artifacts.push((None, "index.html".to_owned(), trimmed.as_bytes().to_vec()));
        }

        let mut block = 0;
        let mut info = None;
        let mut body = String::new();
        let mut oversized = false;
        for (event, range) in Parser::new(text).into_offset_iter() {
            match event {
                Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(fence))) => {
                    info = text.get(range).and_then(|opening| {
                        let line = opening.trim_start().as_bytes();
                        let marker = *line.first()?;
                        let width = line.iter().take_while(|byte| **byte == marker).count();
                        (width >= 3).then(|| (fence.to_string(), marker, width))
                    });
                    body.clear();
                    oversized = false;
                }
                Event::Text(chunk) if info.is_some() => {
                    if body.len().saturating_add(chunk.len()) <= MAX_FILE_BYTES {
                        body.push_str(&chunk);
                    } else {
                        oversized = true;
                    }
                }
                Event::End(TagEnd::CodeBlock) => {
                    if let Some((fence, marker, width)) = info.take() {
                        let closed = text.get(range).is_some_and(|block| {
                            block
                                .lines()
                                .rev()
                                .find(|line| !line.trim().is_empty())
                                .is_some_and(|line| {
                                    let line = line.trim();
                                    line.len() >= width && line.bytes().all(|byte| byte == marker)
                                })
                        });
                        if closed && !oversized {
                            if let Some(name) = artifact_name(&fence) {
                                let bytes = body.as_bytes();
                                if !bytes.is_empty() && bytes.len() <= MAX_FILE_BYTES {
                                    artifacts.push((Some(block), name, bytes.to_vec()));
                                }
                            }
                        }
                    }
                    // Include ordinary and indented blocks in the index, just
                    // as the Markdown renderer does when it emits <pre> tags.
                    block += 1;
                }
                _ => {}
            }
        }
        let mut attachments = Vec::new();
        for (block, name, content) in artifacts {
            let used = self.bytes_used();
            if let Some(entry) = self
                .entries
                .iter_mut()
                .find(|entry| matches!(entry.source, Source::Answer) && entry.name == name)
            {
                if entry.content.as_deref() != Some(content.as_slice()) {
                    let old_len = entry.content.as_ref().map_or(0, Bytes::len);
                    if used.saturating_sub(old_len).saturating_add(content.len()) > MAX_TOTAL_BYTES
                    {
                        continue;
                    }
                    entry.content = Some(Bytes::from(content));
                    entry.version = entry.version.saturating_add(1);
                }
                attachments.push(Attachment {
                    id: entry.token.clone(),
                    block,
                });
            } else if self.entries.len() < MAX_FILES
                && used.saturating_add(content.len()) <= MAX_TOTAL_BYTES
            {
                if let Ok(token) = random_token() {
                    attachments.push(Attachment {
                        id: token.clone(),
                        block,
                    });
                    self.entries.push(Entry {
                        token,
                        name,
                        source: Source::Answer,
                        content: Some(Bytes::from(content)),
                        stamp: None,
                        version: 1,
                    });
                }
            }
        }
        attachments
    }

    pub(super) fn list(&self) -> Value {
        Value::Array(
            self.entries
                .iter()
                .filter_map(|entry| {
                    let content = entry.content.as_ref()?;
                    Some(json!({
                        "id": entry.token,
                        "name": entry.name,
                        "origin": if matches!(entry.source, Source::Answer) { "answer" } else { "project" },
                        "kind": kind(&entry.name),
                        "version": entry.version,
                        "size": content.len(),
                        "url": format!("/s/{}", entry.token),
                    }))
                })
                .collect(),
        )
    }

    pub(super) fn response(&self, token: &str, action: &str) -> Response {
        let Some(entry) = self.entries.iter().find(|entry| entry.token == token) else {
            return not_found();
        };
        let Some(content) = entry.content.as_ref() else {
            return not_found();
        };
        let file_kind = kind(&entry.name);
        let (mime, bytes) = match action {
            "preview" if file_kind == "html" => ("text/html; charset=utf-8", content.clone()),
            "preview" if file_kind == "markdown" => {
                let source = String::from_utf8_lossy(content);
                let (before, after) = PREVIEW_HTML
                    .split_once("<!--CONTENT-->")
                    .expect("preview template has a content slot");
                let mut rendered = String::with_capacity(PREVIEW_HTML.len() + source.len());
                rendered.push_str(before);
                super::page::render_markdown(&mut rendered, &source);
                rendered.push_str(after);
                ("text/html; charset=utf-8", Bytes::from(rendered))
            }
            "preview" if file_kind == "image" => (image_mime(&entry.name), content.clone()),
            "preview" if file_kind == "text" => ("text/plain; charset=utf-8", content.clone()),
            "source" if matches!(file_kind, "html" | "markdown" | "text") => {
                ("text/plain; charset=utf-8", content.clone())
            }
            "download" => ("application/octet-stream", content.clone()),
            _ => return not_found(),
        };
        let mut response = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::CACHE_CONTROL, "private, no-store")
            .header(header::REFERRER_POLICY, "no-referrer")
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::CONTENT_SECURITY_POLICY, PREVIEW_CSP);
        if action == "download" {
            response = response.header(header::CONTENT_DISPOSITION, download_header(&entry.name));
        }
        response
            .body(Body::from(bytes))
            .unwrap_or_else(|_| not_found())
    }

    fn relative_path(&self, requested: &Path) -> io::Result<PathBuf> {
        let path = if requested.is_absolute() {
            requested.to_path_buf()
        } else {
            self.root.join(requested)
        };
        let relative = path.strip_prefix(&self.root).map_err(|_| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "file path is outside share root",
            )
        })?;
        let relative = normalize_relative(relative).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "file path is not shareable",
            )
        })?;
        if relative.as_os_str().is_empty() || !safe_relative(&relative) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "file path is not shareable",
            ));
        }
        Ok(relative)
    }

    fn disk_index(&self, relative: &Path) -> Option<usize> {
        self.entries.iter().position(
            |entry| matches!(&entry.source, Source::Disk { path, .. } if path == relative),
        )
    }

    fn track(&mut self, requested: &Path, automatic: bool) -> io::Result<bool> {
        let relative = self.relative_path(requested)?;
        if let Some(index) = self.disk_index(&relative) {
            if let Source::Disk { access, .. } = &mut self.entries[index].source {
                if automatic && matches!(access, DiskAccess::During(_)) {
                    *access = DiskAccess::Live(self.started);
                }
            }
            return Ok(false);
        }
        if self.entries.len() >= MAX_FILES {
            return Err(io::Error::other("too many shared files"));
        }
        let access = if automatic {
            DiskAccess::Live(self.started)
        } else {
            DiskAccess::Selected
        };
        self.entries.push(disk_entry(relative, access)?);
        Ok(true)
    }

    fn bytes_used(&self) -> usize {
        self.entries
            .iter()
            .map(|entry| entry.content.as_ref().map_or(0, Bytes::len))
            .sum()
    }
}

fn disk_entry(path: PathBuf, access: DiskAccess) -> io::Result<Entry> {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    if !matches!(access, DiskAccess::Selected) && kind(&name) == "download" {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "generated file type is not previewable",
        ));
    }
    Ok(Entry {
        token: random_token()?,
        name,
        source: Source::Disk { path, access },
        content: None,
        stamp: None,
        version: 0,
    })
}

fn link_path(destination: &str) -> Option<PathBuf> {
    // Decode exactly once. URL path normalization would erase ../ segments
    // before we can reject them against the workspace root.
    let path = destination.split(['?', '#']).next()?;
    let path = if let Some((scheme, rest)) = path.split_once(':') {
        let file = scheme.eq_ignore_ascii_case("file");
        if !file && !scheme.eq_ignore_ascii_case("sandbox") {
            return None;
        }
        if let Some(authority) = rest.strip_prefix("//") {
            let (host, _) = authority.split_once('/')?;
            if !host.is_empty() && !(file && host.eq_ignore_ascii_case("localhost")) {
                return None;
            }
            &authority[host.len()..]
        } else {
            rest
        }
    } else {
        path
    };
    let decoded = percent_decode_str(path).decode_utf8().ok()?;
    if decoded.is_empty()
        || decoded.starts_with("//")
        || decoded.ends_with('/')
        || decoded.contains(['\\', ':'])
        || decoded.chars().any(char::is_control)
    {
        return None;
    }
    Some(PathBuf::from(decoded.as_ref()))
}

fn read_safe(
    dir: &Dir,
    path: &Path,
    limit: usize,
    access: &DiskAccess,
    previous: Option<&Stamp>,
) -> ReadResult {
    let Some(relative) = dir.canonicalize(path).ok() else {
        return ReadResult::Unavailable;
    };
    if relative != path || !safe_relative(&relative) {
        return ReadResult::Unavailable;
    }
    // The open is confined to the directory capability. A named pipe can
    // replace a selected path between refreshes, so never block on its writer.
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let Some(file) = dir.open_with(path, &options).ok() else {
        return ReadResult::Unavailable;
    };
    let Some(metadata) = file.metadata().ok() else {
        return ReadResult::Unavailable;
    };
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return ReadResult::Unavailable;
    }
    if !matches!(access, DiskAccess::Selected) {
        if !metadata
            .modified()
            .is_ok_and(|time| access.accepts(time.into_std()))
        {
            return ReadResult::Unavailable;
        }
        #[cfg(unix)]
        {
            use cap_std::fs::MetadataExt;
            if metadata.nlink() != 1 {
                return ReadResult::Unavailable;
            }
        }
    }
    let stamp = Stamp {
        path: relative,
        size: metadata.len(),
        modified: metadata.modified().ok().map(|time| time.into_std()),
    };
    if previous == Some(&stamp) {
        return ReadResult::Unchanged;
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    if file
        .take(limit.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() > limit
    {
        return ReadResult::Unavailable;
    }
    ReadResult::Content(bytes, stamp)
}

fn safe_relative(path: &Path) -> bool {
    path.components().all(|component| match component {
        Component::Normal(name) => {
            let name = name.to_string_lossy();
            !name.starts_with('.')
                && !name.is_empty()
                && !name.contains(':')
                && !name.chars().any(char::is_control)
                && !sensitive_name(&name)
        }
        _ => false,
    })
}

fn sensitive_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("credential")
        || lower.contains("secret")
        || matches!(
            lower.as_str(),
            "id_rsa" | "id_ed25519" | "config.toml" | "config.json" | "token" | "token.json"
        )
        || [".pem", ".key", ".p12", ".pfx", ".kdbx"]
            .iter()
            .any(|suffix| lower.ends_with(suffix))
}

fn normalize_relative(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(name) => normalized.push(name),
            _ => return None,
        }
    }
    Some(normalized)
}

fn artifact_name(info: &str) -> Option<String> {
    let (language, attributes) = info.split_once(char::is_whitespace).unwrap_or((info, ""));
    let language = language.to_ascii_lowercase();
    let default = match language.as_str() {
        "html" | "htm" => Some("index.html"),
        "markdown" | "md" => Some("document.md"),
        _ => None,
    };
    let name = if let Some((_, value)) = attributes.split_once("filename=") {
        match value.chars().next()? {
            quote @ ('"' | '\'') => value[1..].split_once(quote)?.0,
            _ => value.split_whitespace().next()?,
        }
    } else {
        default?
    };
    if name.is_empty()
        || name.len() > 120
        || name != name.trim()
        || name.starts_with('.')
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
        || !matches!(kind(name), "html" | "markdown" | "text")
    {
        return None;
    }
    Some(name.to_owned())
}

fn is_complete_html(text: &str) -> bool {
    if text.len() > MAX_FILE_BYTES {
        return false;
    }
    let start = text.to_ascii_lowercase();
    (start.starts_with("<!doctype html") || start.starts_with("<html"))
        && start.trim_end().ends_with("</html>")
}

fn kind(name: &str) -> &'static str {
    match Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" => "html",
        "md" | "markdown" => "markdown",
        "txt" | "css" | "js" | "ts" | "tsx" | "jsx" | "json" | "yaml" | "yml" | "toml" | "rs"
        | "py" | "sh" | "xml" | "csv" | "log" => "text",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "avif" => "image",
        _ => "download",
    }
}

fn image_mime(name: &str) -> &'static str {
    match Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        _ => "application/octet-stream",
    }
}

fn download_header(name: &str) -> String {
    let fallback = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .take(120)
        .collect::<String>();
    let encoded = url::form_urlencoded::byte_serialize(name.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

fn random_token() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

fn not_found() -> Response {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::empty())
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Duration};

    fn fixture() -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("codebridge-files-{}", random_token().unwrap()));
        fs::create_dir(&path).unwrap();
        path
    }

    // The filesystem clock can be coarser than SystemTime::now(). Put test
    // files on explicit sides of the cutoff, even on a very fast filesystem.
    fn write_at(path: &Path, text: &str, modified: SystemTime) {
        use std::io::Write;
        let mut file = fs::File::create(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
        file.set_modified(modified).unwrap();
    }

    #[test]
    fn selected_future_file_refreshes_and_removal_revokes_it() {
        let root = fixture();
        let path = root.join("index.html");
        let mut files = Files::new(root.clone(), &[PathBuf::from("index.html")]).unwrap();
        assert_eq!(files.list().as_array().unwrap().len(), 0);
        write_at(&path, "<h1>one</h1>", files.started);
        assert!(files.refresh());
        let first = files.list();
        let token = first[0]["id"].as_str().unwrap();
        assert_eq!(first[0]["version"], 1);
        assert_eq!(files.response(token, "preview").status(), StatusCode::OK);
        write_at(
            &path,
            "<h1>two</h1>",
            files.started + Duration::from_secs(5),
        );
        assert!(files.refresh());
        assert_eq!(files.list()[0]["version"], 2);
        fs::remove_file(&path).unwrap();
        assert!(files.refresh());
        assert_eq!(
            files.response(token, "preview").status(),
            StatusCode::NOT_FOUND
        );
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn generated_html_and_markdown_are_kept_in_memory() {
        let root = fixture();
        let mut files = Files::new(root.clone(), &[]).unwrap();
        let attachments = files.capture_answer(
            "```html filename=demo.html\n<h1>Hello</h1>\n```\n\n```markdown\n# Notes\n```",
        );
        assert_eq!(attachments.len(), 2);
        assert_eq!(attachments[0].block, Some(0));
        assert_eq!(attachments[1].block, Some(1));
        assert_eq!(files.list().as_array().unwrap().len(), 2);
        assert_eq!(files.list()[0]["name"], "demo.html");
        assert_eq!(files.list()[1]["name"], "document.md");
        let same = files.capture_answer("```html filename=demo.html\n<h1>Hello</h1>\n```");
        assert_eq!(same[0].id, attachments[0].id);
        assert_eq!(files.list()[0]["version"], 1);
        assert_eq!(
            files.capture_answer("<!doctype html><html><body>Done</body></html>")[0].block,
            None
        );
        assert_eq!(files.list().as_array().unwrap().len(), 3);
        assert!(
            files
                .capture_answer("```html filename=unfinished.html\n<h1>Incomplete")
                .is_empty()
        );
        assert_eq!(files.list().as_array().unwrap().len(), 3);
        fs::remove_dir(root).unwrap();
    }

    #[tokio::test]
    async fn artifact_routes_are_capabilities_with_sandboxed_previews() {
        let root = fixture();
        let mut files = Files::new(root.clone(), &[]).unwrap();
        assert_eq!(files.capture_answer("```html filename=demo.html\n<script>ok()</script>\n```\n\n```css filename=site.css\nbody{color:red}\n```").len(), 2);
        let list = files.list();
        let token = list[0]["id"].as_str().unwrap();
        assert_ne!(token, list[1]["id"].as_str().unwrap());
        assert!(list[0]["url"].as_str().unwrap().starts_with("/s/"));
        let preview = files.response(token, "preview");
        assert_eq!(preview.status(), StatusCode::OK);
        assert!(
            preview.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("sandbox allow-scripts")
        );
        let source = files.response(token, "source");
        assert_eq!(
            source.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        assert_eq!(
            axum::body::to_bytes(source.into_body(), MAX_FILE_BYTES)
                .await
                .unwrap(),
            "<script>ok()</script>\n"
        );
        let download = files.response(token, "download");
        assert!(
            download.headers()[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .contains("attachment")
        );
        assert_eq!(
            files.response("wrong", "preview").status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            files.response(token, "write").status(),
            StatusCode::NOT_FOUND
        );
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn file_references_match_code_blocks_and_keep_unicode_filenames_on_download() {
        let root = fixture();
        let mut files = Files::new(root.clone(), &[]).unwrap();
        let references = files.capture_answer(
            "    ordinary code\n\n~~~rust\nlet x = 1;\n~~~\n\n~~~html filename=\"周报 1.html\"\n<h1>本周</h1>\n~~~"
        );
        assert_eq!(references.len(), 1);
        assert_eq!(references[0].block, Some(2));
        assert_eq!(files.list()[0]["name"], "周报 1.html");
        let response = files.response(&references[0].id, "download");
        let disposition = response.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap();
        assert!(disposition.contains("filename*=UTF-8''%E5%91%A8%E6%8A%A5%201.html"));
        let revised = files.capture_answer("~~~html filename='周报 1.html'\n<h1>更新</h1>\n~~~");
        assert_eq!(references[0].id, revised[0].id);
        assert_eq!(files.list()[0]["version"], 2);
        assert!(
            files
                .capture_answer("~~~html filename='../other.html'\nsecret\n~~~")
                .is_empty()
        );
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn automatic_discovery_requires_a_new_single_link_regular_file() {
        let root = fixture();
        let mut files = Files::new(root.clone(), &[]).unwrap();
        write_at(
            &root.join("old.txt"),
            "private old content",
            files.started - Duration::from_secs(5),
        );
        files.changed(&[PathBuf::from("old.txt")]);
        assert!(files.list().as_array().unwrap().is_empty());
        write_at(
            &root.join("new.txt"),
            "generated",
            files.started + Duration::from_secs(5),
        );
        assert!(files.changed(&[PathBuf::from("new.txt")]));
        assert_eq!(files.list()[0]["name"], "new.txt");
        #[cfg(unix)]
        {
            fs::hard_link(root.join("new.txt"), root.join("linked.txt")).unwrap();
            files.changed(&[PathBuf::from("linked.txt")]);
            assert!(files.list().as_array().unwrap().is_empty());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn linked_export_resolves_exact_paths_and_reuses_the_same_download() {
        let root = fixture();
        let mut files = Files::new(root.clone(), &[]).unwrap();
        let start = files.started - Duration::from_secs(600);
        let window = start..start + Duration::from_secs(30);
        fs::create_dir(root.join("tmp")).unwrap();
        let path = root.join("tmp/导出 + 1.json");
        write_at(&path, "{\"run\": 123}\n", start + Duration::from_secs(3));
        let href = "./tmp/%E5%AF%BC%E5%87%BA%20+%201.json?raw=1#section";
        assert!(files.resolve_link(href, None).is_none());
        let id = files.resolve_link(href, Some(&window)).unwrap();
        for destination in [
            "tmp/导出%20%2B%201.json".to_owned(),
            path.display().to_string(),
            format!("sandbox:{}", path.display()),
            format!("file://{}", path.display()),
            format!("file://localhost{}", path.display()),
        ] {
            assert_eq!(files.resolve_link(&destination, None).as_ref(), Some(&id));
        }
        assert_eq!(files.list().as_array().unwrap().len(), 1);
        assert_eq!(files.list()[0]["name"], "导出 + 1.json");
        assert!(!files.refresh());
        // An unrelated later overwrite must not escape the saved turn.
        write_at(
            &path,
            "newer private content",
            window.end + Duration::from_secs(1),
        );
        assert!(files.refresh());
        assert_eq!(
            files.response(&id, "source").status(),
            StatusCode::NOT_FOUND
        );
        assert!(files.resolve_link(href, Some(&window)).is_none());
        // A newly generated version can be shared again using the same ID.
        let live = files.started..files.started + Duration::from_secs(10);
        write_at(&path, "{}", live.start + Duration::from_secs(1));
        assert_eq!(files.resolve_link(href, Some(&live)).as_ref(), Some(&id));
        assert_eq!(files.list()[0]["version"], 3);
        assert!(!files.refresh());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejected_links_never_expose_disk_files_or_consume_attachment_slots() {
        let root = fixture();
        let mut files = Files::new(root.clone(), &[]).unwrap();
        let window = files.started..files.started + Duration::from_secs(60);
        let modified = files.started + Duration::from_secs(5);
        for name in [
            ".hidden.json",
            "credentials.json",
            "token.json",
            "run.bin",
            "ok.json",
        ] {
            write_at(&root.join(name), "{}", modified);
        }
        for link in [
            "../ok.json",
            "tmp/%2e%2e/ok.json",
            "tmp%2F..%2Fok.json",
            ".hidden.json",
            "./%2ehidden.json",
            "credentials.json",
            "token.json",
            "%2F%2Fserver/ok.json",
            "file://other/ok.json",
            "sandbox://host/ok.json",
            "https://example.org/ok.json",
            "data:text/plain,ok.json",
            "run.bin",
            "ok.json%00",
            "ok.json/",
            "bad%5Cok.json",
            "%FF.json",
        ] {
            assert!(files.resolve_link(link, Some(&window)).is_none(), "{link}");
        }
        let large = fs::File::create(root.join("huge.json")).unwrap();
        large.set_len((MAX_FILE_BYTES + 1) as u64).unwrap();
        large.set_modified(modified).unwrap();
        assert!(files.resolve_link("huge.json", Some(&window)).is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("ok.json", root.join("other.json")).unwrap();
            assert!(files.resolve_link("other.json", Some(&window)).is_none());
            fs::hard_link(root.join("ok.json"), root.join("copy.json")).unwrap();
            assert!(files.resolve_link("copy.json", Some(&window)).is_none());
            fs::remove_file(root.join("copy.json")).unwrap();
        }
        for n in 0..MAX_FILES + 2 {
            assert!(
                files
                    .resolve_link(&format!("absent-{n}.json"), Some(&window))
                    .is_none()
            );
        }
        assert!(!files.has_disk_files());
        let id = files.resolve_link("ok.json", Some(&window)).unwrap();
        files.changed(&[root.join("ok.json")]);
        assert_eq!(files.list().as_array().unwrap().len(), 1);
        assert_eq!(files.list()[0]["id"], id);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn traversal_hidden_and_escaping_symlinks_are_not_served() {
        let root = fixture();
        let outside = fixture();
        fs::write(outside.join("secret.txt"), "secret").unwrap();
        assert!(Files::new(root.clone(), &[PathBuf::from("../secret.txt")]).is_err());
        assert!(Files::new(root.clone(), &[PathBuf::from(".env")]).is_err());
        assert!(Files::new(root.clone(), &[PathBuf::from("credentials.json")]).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("link.txt")).unwrap();
            let files = Files::new(root.clone(), &[PathBuf::from("link.txt")]).unwrap();
            assert!(files.list().as_array().unwrap().is_empty());
            fs::remove_file(root.join("link.txt")).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn oversized_files_are_never_listed_or_served() {
        let root = fixture();
        fs::write(root.join("large.txt"), vec![b'x'; MAX_FILE_BYTES + 1]).unwrap();
        let files = Files::new(root.clone(), &[PathBuf::from("large.txt")]).unwrap();
        assert!(files.list().as_array().unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }
}
