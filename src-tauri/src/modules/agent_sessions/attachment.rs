//! What the reader attaches to a message.
//!
//! The two transports want different things, so the classification happens once, here: claude
//! takes an image or a PDF as a base64 content block and a text file as prose, while opencode
//! takes any of them as a `file:` URL and reads the bytes itself. Nothing is copied into the
//! message that the agent could read from disk instead.
//!
//! Limits are the ones the far side enforces, checked here so the failure is a sentence in the
//! pane rather than a request rejected halfway through a turn.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What a message can carry. The kind decides how it travels, not just how it is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttachmentKind {
    Image,
    Pdf,
    Text,
}

/// One attachment, as the pane named it and as it was measured on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub path: String,
    /// The file's own name, which is what the agent is told it is.
    pub name: String,
    pub mime: String,
    pub kind: AttachmentKind,
    pub size: u64,
}

/// An image the model is shown. Anthropic's own limit is 5 MB of base64 per image, which is about
/// 3.7 MB of file; this leaves room for the rest of the message.
pub(crate) const MAX_IMAGE_BYTES: u64 = 3_500_000;
/// A PDF, which is read page by page on the far side. Larger than an image is fine; the request
/// as a whole is what has to fit.
pub(crate) const MAX_PDF_BYTES: u64 = 10_000_000;
/// A text file is inlined into the prompt, so it competes with the conversation for context. Past
/// this it is refused rather than silently truncated: a half-read file is a wrong answer.
pub(crate) const MAX_TEXT_BYTES: u64 = 256_000;

/// The media type and kind for a file, from its extension alone.
///
/// The extension is what the reader chose, and a mismatched one produces a clear error from the
/// far side rather than a silent misread - whereas sniffing bytes here would guess differently
/// from the CLI and turn a working attachment into a broken one.
pub(crate) fn classify(path: &Path) -> Option<(AttachmentKind, &'static str)> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())?
        .to_ascii_lowercase();
    let pair = match extension.as_str() {
        "png" => (AttachmentKind::Image, "image/png"),
        "jpg" | "jpeg" => (AttachmentKind::Image, "image/jpeg"),
        "gif" => (AttachmentKind::Image, "image/gif"),
        "webp" => (AttachmentKind::Image, "image/webp"),
        "pdf" => (AttachmentKind::Pdf, "application/pdf"),
        "txt" => (AttachmentKind::Text, "text/plain"),
        "md" | "markdown" => (AttachmentKind::Text, "text/markdown"),
        "csv" => (AttachmentKind::Text, "text/csv"),
        "tsv" => (AttachmentKind::Text, "text/tab-separated-values"),
        "json" => (AttachmentKind::Text, "application/json"),
        "yaml" | "yml" => (AttachmentKind::Text, "application/yaml"),
        "toml" => (AttachmentKind::Text, "application/toml"),
        "xml" => (AttachmentKind::Text, "application/xml"),
        "html" | "htm" => (AttachmentKind::Text, "text/html"),
        "css" => (AttachmentKind::Text, "text/css"),
        "js" | "mjs" | "cjs" => (AttachmentKind::Text, "text/javascript"),
        "ts" | "tsx" => (AttachmentKind::Text, "text/plain"),
        "rs" => (AttachmentKind::Text, "text/plain"),
        "py" => (AttachmentKind::Text, "text/plain"),
        "go" => (AttachmentKind::Text, "text/plain"),
        "java" | "kt" => (AttachmentKind::Text, "text/plain"),
        "c" | "h" | "cc" | "cpp" | "hpp" => (AttachmentKind::Text, "text/plain"),
        "sh" | "bash" | "zsh" | "ps1" => (AttachmentKind::Text, "text/plain"),
        "sql" => (AttachmentKind::Text, "text/plain"),
        "log" => (AttachmentKind::Text, "text/plain"),
        "ini" | "cfg" | "conf" => (AttachmentKind::Text, "text/plain"),
        _ => return None,
    };
    Some(pair)
}

/// The ceiling for one kind, or `None` when the kind is not one a message can carry.
fn limit_for(kind: AttachmentKind) -> u64 {
    match kind {
        AttachmentKind::Image => MAX_IMAGE_BYTES,
        AttachmentKind::Pdf => MAX_PDF_BYTES,
        AttachmentKind::Text => MAX_TEXT_BYTES,
    }
}

/// Read a file the pane means to attach, refusing what it cannot carry.
///
/// `stat` before `read`: a 2 GB video picked by mistake must not be loaded to find out it is too
/// big.
pub(crate) fn describe(path: &Path) -> Result<Attachment, String> {
    let (kind, mime) = classify(path).ok_or_else(|| {
        format!(
            "{} is not a kind this pane can attach (images, PDFs and text files only)",
            path.file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| path.display().to_string())
        )
    })?;
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    let limit = limit_for(kind);
    if metadata.len() > limit {
        return Err(format!(
            "{} is {} bytes; the limit for this kind is {}",
            path.file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default(),
            metadata.len(),
            limit
        ));
    }
    Ok(Attachment {
        path: path.to_string_lossy().to_string(),
        name: path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string()),
        mime: mime.to_string(),
        kind,
        size: metadata.len(),
    })
}

/// The bytes of an attachment, base64 encoded, for a transport that carries the file itself.
pub(crate) fn base64_of(path: &Path) -> Result<String, String> {
    use base64::Engine;
    let bytes =
        std::fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// A text attachment's content, as UTF-8. A file that is not UTF-8 is refused rather than mangled.
pub(crate) fn text_of(path: &Path) -> Result<String, String> {
    let bytes =
        std::fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text", path.display()))
}

/// A `file:` URL the opencode service can open on this machine.
///
/// The service runs here, so the path is used as-is instead of being copied into the request:
/// a 10 MB PDF costs nothing to attach, and the agent reads it the way it reads any other file.
pub(crate) fn file_url(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut url = String::from("file://");
    if !text.starts_with('/') {
        // Windows: `D:/x` becomes `file:///D:/x`.
        url.push('/');
    }
    for byte in text.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'/' | b':' | b'.' | b'-' | b'_' | b'~' | b'$' | b'+' | b'@' | b','
            );
        if keep {
            url.push(byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// One attachment, by the path the pane was given.
#[tauri::command]
pub async fn chat_attach(path: String) -> Result<Attachment, String> {
    describe(&PathBuf::from(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(name: &str, body: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join("verta-attach-test");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write");
        path
    }

    #[test]
    fn a_picture_a_pdf_and_a_text_file_are_the_three_kinds() {
        assert_eq!(
            classify(Path::new("shot.PNG")),
            Some((AttachmentKind::Image, "image/png"))
        );
        assert_eq!(
            classify(Path::new("spec.pdf")),
            Some((AttachmentKind::Pdf, "application/pdf"))
        );
        assert_eq!(
            classify(Path::new("notes.md")),
            Some((AttachmentKind::Text, "text/markdown"))
        );
    }

    #[test]
    fn something_this_pane_cannot_carry_is_refused_by_name() {
        let error = describe(Path::new("movie.mp4")).expect_err("refused");
        assert!(error.contains("movie.mp4"), "{error}");
        assert!(classify(Path::new("movie.mp4")).is_none());
    }

    #[test]
    fn an_attachment_carries_its_own_name_and_measured_size() {
        let path = temp_file("a.txt", b"hello");
        let described = describe(&path).expect("described");
        assert_eq!(described.name, "a.txt");
        assert_eq!(described.size, 5);
        assert_eq!(described.kind, AttachmentKind::Text);
        assert_eq!(text_of(&path).expect("text"), "hello");
    }

    #[test]
    fn a_file_past_its_limit_is_refused_before_it_is_read() {
        let path = temp_file("big.txt", &vec![b'a'; MAX_TEXT_BYTES as usize + 1]);
        let error = describe(&path).expect_err("refused");
        assert!(error.contains("big.txt"), "{error}");
        assert!(error.contains("limit"), "{error}");
    }

    #[test]
    fn a_windows_path_becomes_a_file_url_the_service_can_open() {
        assert_eq!(
            file_url(Path::new(r"D:\work\my file.pdf")),
            "file:///D:/work/my%20file.pdf"
        );
        assert_eq!(
            file_url(Path::new("/home/me/笔记.md")),
            "file:///home/me/%E7%AC%94%E8%AE%B0.md"
        );
    }

    #[test]
    fn base64_is_the_standard_alphabet_a_content_block_expects() {
        let path = temp_file("b.png", &[0x89, b'P', b'N', b'G']);
        assert_eq!(base64_of(&path).expect("base64"), "iVBORw==");
    }
}
