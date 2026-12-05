//! `read_file` on a `.pdf`: text extracted by poppler's `pdftotext`, never by a shell and never
//! from anything inside the PDF.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;

use crate::ToolError;

const TIMEOUT: Duration = Duration::from_secs(30);
/// Bytes of extracted text kept; the rest of the stream is dropped and the child killed.
const MAX_TEXT_BYTES: u64 = 512 * 1024;

pub(super) fn is_pdf(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

pub(super) const MISSING_TOOL: &str =
    "read_file: reading a PDF needs `pdftotext` (package poppler / poppler-utils) on PATH; it is not installed";

/// Extracted text of `path`, or a one-line note when `bin` is not installed.
pub(super) async fn extract(bin: &str, path: &str) -> Result<String, ToolError> {
    // A leading `-` would be taken as an option by pdftotext.
    let arg = if path.starts_with('-') {
        format!("./{path}")
    } else {
        path.to_string()
    };
    let mut child = match tokio::process::Command::new(bin)
        .args(["-layout", &arg, "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(MISSING_TOOL.to_string());
        }
        Err(e) => {
            return Err(ToolError::Failed(format!(
                "read_file: cannot run {bin}: {e}"
            )))
        }
    };
    let mut stdout = child
        .stdout
        .take()
        .expect("stdout is piped")
        .take(MAX_TEXT_BYTES + 1);
    let mut buf = Vec::new();
    let read = tokio::time::timeout(TIMEOUT, async {
        stdout.read_to_end(&mut buf).await?;
        if buf.len() as u64 > MAX_TEXT_BYTES {
            let _ = child.start_kill();
        }
        child.wait().await
    })
    .await;
    let status = match read {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => return Err(ToolError::Failed(format!("read_file: {bin} failed: {e}"))),
        Err(_) => {
            return Err(ToolError::Failed(format!(
                "read_file: {bin} timed out after {}s reading {path}",
                TIMEOUT.as_secs()
            )))
        }
    };
    let truncated = buf.len() as u64 > MAX_TEXT_BYTES;
    if !status.success() && !truncated {
        return Err(ToolError::Failed(format!(
            "read_file: {path} is not a readable PDF (pdftotext exited {})",
            status
                .code()
                .map_or("by signal".to_string(), |c| c.to_string())
        )));
    }
    buf.truncate(MAX_TEXT_BYTES as usize);
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        text.push_str(
            "\n[… PDF text cut at 512 KiB; use start_line/end_line to read later parts …]",
        );
    } else if text.trim().is_empty() {
        return Ok(format!(
            "{path} has no extractable text (a scanned PDF needs OCR, which read_file does not do)"
        ));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PDF: &str = "%PDF-1.4\n\
1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>endobj\n\
4 0 obj<</Length 44>>stream\nBT /F1 12 Tf 10 50 Td (Hello Forge PDF) Tj ET\nendstream endobj\n\
5 0 obj<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>endobj\n\
trailer<</Root 1 0 R/Size 6>>\n%%EOF\n";

    fn have_pdftotext() -> bool {
        std::process::Command::new("pdftotext")
            .arg("-v")
            .output()
            .is_ok()
    }

    #[test]
    fn recognises_pdf_paths() {
        assert!(is_pdf("a/b.PDF"));
        assert!(is_pdf("x.pdf"));
        assert!(!is_pdf("x.pdf.txt"));
        assert!(!is_pdf("pdf"));
    }

    #[tokio::test]
    async fn missing_tool_is_a_one_line_note_naming_pdftotext() {
        let out = extract("forge-no-such-pdftotext", "whatever.pdf")
            .await
            .unwrap();
        assert!(
            out.contains("pdftotext") && out.contains("poppler"),
            "{out}"
        );
        assert_eq!(out.lines().count(), 1);
    }

    #[tokio::test]
    async fn read_file_returns_pdf_text() {
        if !have_pdftotext() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("doc.pdf"), PDF).unwrap();
        let registry = crate::ToolRegistry::with_core_tools_in(dir.path());
        let tool = registry.get("read_file").unwrap();
        let out = tool.run(&json!({ "path": "doc.pdf" })).await.unwrap();
        assert!(out.contains("Hello Forge PDF"), "{out}");
        let batch = tool.run(&json!({ "paths": ["doc.pdf"] })).await.unwrap();
        assert!(batch.contains("Hello Forge PDF"), "{batch}");
    }

    #[tokio::test]
    async fn a_non_pdf_named_pdf_is_an_error_not_a_hang() {
        if !have_pdftotext() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.pdf");
        std::fs::write(&path, "not a pdf").unwrap();
        let err = extract("pdftotext", path.to_str().unwrap())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not a readable PDF"), "{err}");
    }
}
