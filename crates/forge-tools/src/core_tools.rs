//! The core coding tools shipped in v0.1.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use forge_types::{DiffKind, FileDiff, SideEffect};
use serde_json::{json, Value};

use crate::{str_arg, Tool, ToolError};

// ---------------------------------------------------------------------------------------------
// Workspace confinement (defense-in-depth behind the permission gate).
//
// The in-process file tools call `tokio::fs` directly on a model-supplied path. Only the *shell*
// tool is Landlock-sandboxed, so in `accept-edits`/`bypass` mode an absolute or `../` path
// (`~/.ssh/id_rsa`, `/etc/passwd`) would otherwise let the model read or overwrite anything outside
// the project. Before any fs op the file tools resolve the target and require it to live under an
// allowed root:
//   - the WORKSPACE ROOT — the process current dir; Forge runs in, and resolves relative paths
//     against, the project/worktree directory (the bridge `mcp-serve` child and subagent worktrees
//     all set cwd to their workspace, so this is correct there too), or
//   - the system TEMP dir — so scratch-file workflows keep working.
// Anything else is refused with a clear error, by default, in every mode. This is a floor, not the
// only guard: the permission broker's secret denylist still runs ahead of it.
// ---------------------------------------------------------------------------------------------

/// The roots an in-process file op is allowed to touch (workspace cwd + system temp), canonicalized.
fn workspace_roots() -> Vec<PathBuf> {
    let scoped = crate::SESSION_WORKSPACE.try_with(Clone::clone).ok();
    let mut roots = Vec::new();
    if let Some(cwd) = scoped {
        roots.push(cwd.canonicalize().unwrap_or(cwd));
    } else if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd.canonicalize().unwrap_or(cwd));
    }
    // Scratch access is a standalone compatibility behavior. A scoped session may
    // only access its immutable workspace; otherwise sibling temp workspaces leak.
    if crate::SESSION_WORKSPACE.try_with(Clone::clone).is_err() {
        let tmp = std::env::temp_dir();
        roots.push(tmp.canonicalize().unwrap_or(tmp));
    }
    // A scoped session gets any explicit `tools.extra_roots` (config allowlist), so the in-tool
    // net matches the arg validators. These are opt-in per config — never the blanket temp dir —
    // so the sibling-temp-workspace leak the branch above guards against stays closed.
    if let Ok(extra) = crate::SESSION_EXTRA_ROOTS.try_with(Clone::clone) {
        for root in extra {
            roots.push(root.canonicalize().unwrap_or(root));
        }
    }
    roots
}

/// Collapse `.` and `..` components lexically (no filesystem access), so a non-existent tail like
/// `a/../../etc/passwd` can't escape before symlink resolution runs.
fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve `path` to an absolute, symlink- and `..`-collapsed form WITHOUT requiring the whole path
/// to exist (a file being created won't). Lexically collapses `.`/`..`, then canonicalizes the
/// deepest existing ancestor — resolving symlinks so a symlinked parent can't smuggle the target
/// out of the workspace — and re-appends the remaining components.
fn resolve_target(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        crate::SESSION_WORKSPACE
            .try_with(Clone::clone)
            .or_else(|_| std::env::current_dir())
            .map(|c| c.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let cleaned = lexical_clean(&abs);
    let mut prefix: &Path = &cleaned;
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        if let Ok(real) = prefix.canonicalize() {
            let mut out = real;
            for c in tail.iter().rev() {
                out.push(c);
            }
            return out;
        }
        match prefix.parent() {
            Some(parent) => {
                if let Some(name) = prefix.file_name() {
                    tail.push(name.to_os_string());
                }
                prefix = parent;
            }
            None => return cleaned,
        }
    }
}

/// `path` as the model should see it echoed back: relative to the session workspace when it lies
/// inside it. Echoing the absolute path in every confirmation repeats a long prefix the model
/// never wrote and has to wade through; relative paths are also what it passes to the next call.
pub(super) fn shown(path: &str) -> String {
    crate::SESSION_WORKSPACE
        .try_with(Clone::clone)
        .ok()
        .and_then(|root| {
            Path::new(path)
                .strip_prefix(root)
                .ok()
                .filter(|rel| !rel.as_os_str().is_empty())
                .map(|rel| rel.display().to_string())
        })
        .unwrap_or_else(|| path.to_string())
}

pub(crate) fn normalize_target(path: &Path) -> PathBuf {
    resolve_target(path)
}

/// Refuse a path that resolves outside the allowed workspace roots. Returns the resolved path on
/// success so callers don't resolve twice. See the module-level confinement note.
pub(crate) fn confine(path_str: &str) -> Result<PathBuf, ToolError> {
    let target = resolve_target(Path::new(path_str));
    if workspace_roots().iter().any(|r| target.starts_with(r)) {
        Ok(target)
    } else {
        Err(ToolError::Failed(format!(
            "path '{path_str}' resolves outside the workspace and is refused \
             (workspace-confinement safety net). Operate on paths inside the project directory{}.",
            workspace_roots()
                .first()
                .map(|root| format!(" ({})", root.display()))
                .unwrap_or_default()
        )))
    }
}

/// Read the previous text for a write preview. A missing path is a legitimate create, but any
/// other read failure must suppress the preview rather than masquerading as an empty file.
async fn read_preview_source(path: &str) -> Result<Option<String>, std::io::Error> {
    // Checked before reading: a preview is drawn before the permission prompt, and a FIFO would
    // block it forever while a huge log or generated file would be loaded whole just for a diff.
    match tokio::fs::metadata(path).await {
        Ok(meta) if !meta.is_file() || meta.len() > MAX_READABLE_FILE_BYTES => {
            return Err(std::io::Error::other(
                "not a regular file within the read limit",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    match tokio::fs::read_to_string(path).await {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// An io error that names the path, and — for a missing file — up to three existing siblings with
/// a similar name, so a typo in one call of a parallel batch is attributable and fixable.
pub(super) fn io_with_path(error: std::io::Error, path: &str) -> ToolError {
    if error.kind() != std::io::ErrorKind::NotFound {
        return ToolError::Failed(format!("{path}: {error}"));
    }
    let p = std::path::Path::new(path);
    let name = p
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    let dir = p
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let mut similar: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|c| {
            let c = c.to_lowercase();
            !name.is_empty()
                && (c.contains(&name)
                    || name.contains(&c)
                    || (c.len().abs_diff(name.len()) <= 2 && edit_distance_le2(&c, &name)))
        })
        .collect();
    similar.sort();
    similar.truncate(3);
    if similar.is_empty() {
        ToolError::Failed(format!("{path}: no such file or directory"))
    } else {
        ToolError::Failed(format!(
            "{path}: no such file or directory (similar in {}: {})",
            dir.display(),
            similar.join(", ")
        ))
    }
}

/// True when `a` and `b` differ by at most two single-character edits (insert, delete,
/// substitute) or one adjacent transposition.
fn edit_distance_le2(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut prev2: Vec<usize> = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                cur[j] = cur[j].min(prev2[j - 2] + 1);
            }
        }
        prev2 = prev;
        prev = cur;
    }
    prev[b.len()] <= 2
}

/// Hard ceiling on any local file this crate will load whole into memory via `read_to_string`,
/// checked via a metadata pre-check BEFORE the read. Unlike `cap_read`/`cap_bytes` (which only
/// truncate what's RETURNED to the model, after the full file is already buffered), this stops
/// the allocation itself: `read_to_string` on a multi-GB file would try to allocate the whole
/// thing as a UTF-8 String before any cap applies, which can OOM the process. Mirrors the fix
/// web.rs applies to HTTP response bodies (see `MAX_BODY_BYTES` there) — comfortably above any
/// real source file yet far below a process-killing allocation.
const MAX_READABLE_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Refuse to load `path` whole into memory if it's over [`MAX_READABLE_FILE_BYTES`]. Call this
/// before every `tokio::fs::read_to_string`/`std::fs::read_to_string` in this module.
pub(super) async fn check_readable_size(path: &str) -> Result<(), ToolError> {
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|e| io_with_path(e, path))?;
    if !meta.is_file() {
        return Err(ToolError::Failed(format!(
            "{path} is not a regular file (directory, device, FIFO or socket) — refusing to read it"
        )));
    }
    if meta.len() > MAX_READABLE_FILE_BYTES {
        return Err(ToolError::Failed(format!(
            "{path} is {} MiB, over the {} MiB single-read limit — too large to load into memory \
             whole",
            meta.len() / (1024 * 1024),
            MAX_READABLE_FILE_BYTES / (1024 * 1024)
        )));
    }
    Ok(())
}

/// Map a file extension to a syntax-highlighting language token (best-effort; unknown
/// extensions pass through and fall back to plain highlighting downstream).
fn lang_from_path(path: &str) -> Option<String> {
    let ext = std::path::Path::new(path).extension()?.to_str()?;
    let tok = match ext {
        "rs" => "rust",
        "py" => "python",
        "ts" | "tsx" => "typescript",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "go" => "go",
        "toml" => "toml",
        "json" => "json",
        "md" | "markdown" => "markdown",
        "sh" | "bash" => "bash",
        "yaml" | "yml" => "yaml",
        "html" | "htm" => "html",
        "css" => "css",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" => "cpp",
        other => other,
    };
    Some(tok.to_string())
}

/// Read a UTF-8 text file. Supports optional line-range slicing.
pub struct ReadFileTool;

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }
    fn description(&self) -> &str {
        "Read the contents of a UTF-8 text file, returned verbatim (no line numbers — so the text \
         can be matched exactly by edit_file). Optionally slice to a line range with \
         `start_line`/`end_line` (both 1-indexed, inclusive). Very large files are truncated; pass \
         a line range to read a specific section. To read SEVERAL files at once, pass `paths` (an \
         array) instead of `path` — they come back in one response under `===== <path> =====` \
         headers, which is far cheaper than one call per file when exploring; an entry may carry a \
         line range (`src/lib.rs:120-180`) to read just that span. Always read a file before \
         editing it."
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::ReadOnly
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": if crate::harness::read_shaping() {
                    "Single file to read. Ranges go in the path: `src/a.rs:50-100`, `src/a.rs:-60` \
                     (last 60 lines), `src/a.rs:5-16,40-80`, `src/a.rs:raw` (whole file, verbatim). \
                     A bare read of a code file of 100+ lines returns declarations only; the \
                     footer names how to read the bodies. Reads page at 300 lines."
                } else { "Single file to read." } },
                "paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Several files to read in ONE call (batch). Each is returned \
                                    whole under a `===== <path> =====` header; per-file and total \
                                    size caps apply. Prefer this over many read_file calls when \
                                    gathering context. An entry like `src/lib.rs:120-180` reads only those lines. \
                                    `start_line`/`end_line` are ignored here."
                },
                "start_line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "First line to read (1-indexed, inclusive). Default: 1. \
                                    Single-file (`path`) only."
                },
                "end_line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Last line to read (1-indexed, inclusive). Default: end of file. \
                                    Single-file (`path`) only."
                }
            }
        })
    }
    async fn run(&self, args: &Value) -> Result<String, ToolError> {
        if let Some(paths) = args
            .get("paths")
            .and_then(Value::as_array)
            .filter(|paths| !paths.is_empty())
        {
            if named_path(args).is_some() {
                return Err(ToolError::BadArgs(
                    "read_file: pass either `path` or `paths`, not both (put every file in \
                     `paths` to read several)"
                        .to_string(),
                ));
            }
            return Ok(read_many(paths).await);
        }
        let Some(path) = named_path(args) else {
            return Err(ToolError::BadArgs("expected string 'path'".to_string()));
        };
        let shaped = crate::harness::read_shaping();
        let (path, mut selector) = if shaped {
            read_shaping::split_path_spec(path)
        } else {
            (path, read_shaping::Selector::Bare)
        };
        confine_read(path)?;
        check_readable_size(path).await?;
        let (start_line, end_line) = read_range(args);
        if pdf_read::is_pdf(path) {
            let text = pdf_read::extract("pdftotext", path).await?;
            return Ok(match (start_line, end_line) {
                (None, None) => text,
                (s, e) => slice_lines(&text, s.unwrap_or(1), e.unwrap_or(usize::MAX)),
            });
        }
        if shaped {
            if selector == read_shaping::Selector::Bare
                && (start_line.is_some() || end_line.is_some())
            {
                selector = read_shaping::Selector::Ranges(vec![(
                    start_line.unwrap_or(1),
                    end_line.unwrap_or(usize::MAX),
                )]);
            }
            let content = tokio::fs::read_to_string(path)
                .await
                .map_err(|e| io_with_path(e, path))?;
            let path = path.to_string();
            return tokio::task::spawn_blocking(move || {
                read_shaping::shaped_read(&path, &content, &selector)
            })
            .await
            .map_err(|e| ToolError::Failed(format!("read_file task failed: {e}")));
        }

        let content = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| io_with_path(e, path))?;
        let tagged = crate::hashline_active();
        let out = if start_line.is_none() && end_line.is_none() {
            if content.len() <= READ_WHOLE_MAX_BYTES {
                if tagged {
                    hashline::render(&shown(path), &content, None)
                } else {
                    content
                }
            } else {
                let path = path.to_string();
                return tokio::task::spawn_blocking(move || outline_read(&path, &content))
                    .await
                    .map_err(|e| ToolError::Failed(format!("read_file task failed: {e}")));
            }
        } else {
            let lines: Vec<&str> = content.lines().collect();
            if let Some(s) = start_line.filter(|s| *s > lines.len().max(1)) {
                return Ok(format!(
                    "{path} has {} lines; start_line {s} is past the end",
                    lines.len()
                ));
            }
            if let (Some(s), Some(e)) = (start_line, end_line) {
                if e < s.max(1) {
                    return Ok(format!(
                        "end_line {e} is before start_line {s} — nothing to read ({path} has {} lines)",
                        lines.len()
                    ));
                }
            }
            let start = start_line.unwrap_or(1).saturating_sub(1); // 0-indexed
            let end = end_line.map(|e| e.min(lines.len())).unwrap_or(lines.len());
            // Clamp start to `end` so an inverted range (start_line > end_line) yields an empty
            // slice instead of panicking `lines[7..3]` and crashing the whole turn on tool input.
            let start = start.min(end);
            if tagged {
                hashline::render(&shown(path), &content, Some((start + 1, end)))
            } else {
                lines[start..end].join("\n")
            }
        };
        Ok(cap_read(out))
    }
}

/// The file `path` (or its `file_path` alias) names. An empty string is a model that had to fill in
/// every property saying it is not using that one.
fn named_path(args: &Value) -> Option<&str> {
    ["path", "file_path"]
        .into_iter()
        .filter_map(|key| args.get(key).and_then(Value::as_str))
        .find(|path| !path.trim().is_empty())
}

/// The requested line range. Models trained on Claude Code's Read tool send `offset`/`limit`
/// (start line, line count) instead of `start_line`/`end_line`; ignoring them returned the whole
/// file for every "page", which a live loop re-read a dozen times at 50K characters each.
fn read_range(args: &Value) -> (Option<usize>, Option<usize>) {
    // Lines count from 1, so 0 is a model that had to fill in every property saying "not given".
    let num = |key: &str| {
        args.get(key)
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .map(|n| n as usize)
    };
    let start = num("start_line").or_else(|| num("offset").map(|n| n.max(1)));
    let end = num("end_line").or_else(|| {
        num("limit")
            .filter(|n| *n > 0)
            .map(|n| start.unwrap_or(1) + n - 1)
    });
    (start, end)
}

/// Largest file `read_file` returns whole when no line range is given.
///
/// Anything bigger used to come back as its first 256 KB, and the core then cut that to 32K chars
/// of start and end — the model got two fragments and no idea where anything was, so it read the
/// file again in pieces, blind. It now gets a map of the file and its opening, and asks for the
/// section it needs.
const READ_WHOLE_MAX_BYTES: usize = 24 * 1024;
/// Most characters of outline listed for one file; the rest are counted.
const OUTLINE_MAX_CHARS: usize = 16_000;
/// Opening lines shown under the outline, by characters.
const OUTLINE_HEAD_CHARS: usize = 8_000;

fn floor_char_boundary_str(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// A too-large file as a map: its size, every definition with its line span (tree-sitter, for
/// languages Lattice parses; markdown headings otherwise), then the opening lines.
fn outline_read(path: &str, content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let mut entries = code_outline(path, content);
    if entries.is_empty() {
        entries = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.starts_with('#') && l.trim_start_matches('#').starts_with(' '))
            .map(|(i, l)| format!("L{}  {}", i + 1, l.trim_end()))
            .collect();
    }
    let total_entries = entries.len();
    let mut outline_chars = 0usize;
    let fits = entries
        .iter()
        .take_while(|e| {
            outline_chars += e.len() + 1;
            outline_chars <= OUTLINE_MAX_CHARS
        })
        .count();
    entries.truncate(fits);
    let mut head_end = 0usize;
    let mut used = 0usize;
    for line in &lines {
        used += line.len() + 1;
        if used > OUTLINE_HEAD_CHARS {
            break;
        }
        head_end += 1;
    }
    let mut out = format!(
        "[{path}: {} lines, {} KB — too large to return whole. Read a section with \
         `start_line`/`end_line` (e.g. a span from the outline).]\n",
        lines.len(),
        content.len() / 1024
    );
    if entries.is_empty() {
        out.push_str("\n(no outline for this file type)\n");
    } else {
        out.push_str("\nOutline:\n");
        for entry in &entries {
            out.push_str(entry);
            out.push('\n');
        }
        if total_entries > entries.len() {
            out.push_str(&format!(
                "… {} more entries\n",
                total_entries - entries.len()
            ));
        }
    }
    if head_end == 0 && !lines.is_empty() {
        let cut = floor_char_boundary_str(lines[0], OUTLINE_HEAD_CHARS);
        out.push_str(&format!(
            "\n----- line 1: first {cut} of {} bytes (a single line cannot be read by line \
             range; use shell `head -c`/`cut -c` for more) -----\n{}",
            lines[0].len(),
            &lines[0][..cut]
        ));
        return out;
    }
    out.push_str(&format!("\n----- lines 1-{head_end} -----\n"));
    out.push_str(&lines[..head_end].join("\n"));
    out.push_str(&format!(
        "\n----- lines {}-{} not shown -----",
        head_end + 1,
        lines.len()
    ));
    out
}

/// `L<start>-<end>  <kind> <signature or qualified name>`, indented by nesting depth.
fn code_outline(path: &str, content: &str) -> Vec<String> {
    let parsed = forge_index::extract(path, content);
    let newlines: Vec<usize> = content.match_indices('\n').map(|(i, _)| i).collect();
    let line_of = |byte: usize| newlines.partition_point(|&n| n < byte) + 1;
    parsed
        .defs
        .iter()
        .map(|def| {
            let mut depth = 0usize;
            let mut parent = def.parent;
            while let Some(p) = parent {
                depth += 1;
                parent = parsed.defs.get(p).and_then(|d| d.parent);
            }
            let label = def
                .signature
                .as_deref()
                .map(|s| s.lines().next().unwrap_or(s).trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| def.qualname.clone());
            let label: String = label.chars().take(160).collect();
            format!(
                "{}L{}-{}  {} {}",
                "  ".repeat(depth.min(6)),
                def.line_start,
                line_of(def.span_end),
                def.kind,
                label
            )
        })
        .collect()
}

/// Per-file byte cap for a batched `read_file` (`paths`). Smaller than the single-file cap so one
/// large file in a batch can't crowd out the others; the model can re-read it alone with a range.
const BATCH_READ_PER_FILE_BYTES: usize = 64 * 1024;
/// Total byte cap across a whole batch, so a many-file request can't flood context. Once exceeded,
/// remaining files are listed but not read (the model can request them in a follow-up batch).
const BATCH_READ_TOTAL_BYTES: usize = 256 * 1024;

/// Read several files in one call. A missing/unreadable file becomes an inline `[error: …]` block
/// rather than failing the whole batch — partial context still helps. Each file is capped, and the
/// batch stops reading once the total budget is spent (remaining paths are noted, not silently
/// dropped).
async fn read_many(paths: &[Value]) -> String {
    let mut out = String::new();
    let mut spent = 0usize;
    for (i, p) in paths.iter().enumerate() {
        let Some(requested) = p.as_str() else {
            continue;
        };
        let shaped = crate::harness::read_shaping();
        let (path, range, selector) = if shaped {
            let (path, selector) = read_shaping::split_path_spec(requested);
            (path, None, selector)
        } else {
            let (path, range) = split_line_range(requested);
            (path, range, read_shaping::Selector::Bare)
        };
        out.push_str(&format!("===== {} =====\n", shown(requested)));
        if let Err(e) = confine_read(path) {
            out.push_str(&format!("[error: {e}]\n"));
            continue;
        }
        if let Err(e) = check_readable_size(path).await {
            out.push_str(&format!("[error: {e}]\n"));
            continue;
        }
        if spent >= BATCH_READ_TOTAL_BYTES {
            let left = paths.len() - i;
            out.push_str(&format!(
                "[batch total cap reached — {left} file(s) not read; request them in a follow-up]\n"
            ));
            break;
        }
        if pdf_read::is_pdf(path) {
            let text = pdf_read::extract("pdftotext", path).await;
            let text = text.unwrap_or_else(|e| format!("[error: {e}]"));
            out.push_str(&cap_bytes(text, BATCH_READ_PER_FILE_BYTES));
            out.push('\n');
            continue;
        }
        match tokio::fs::read_to_string(path).await {
            Ok(content) => {
                let content = if crate::hashline_active() {
                    hashline::render(&shown(path), &content, range)
                } else {
                    match range {
                        Some((start, end)) => slice_lines(&content, start, end),
                        None if shaped && selector == read_shaping::Selector::Bare => {
                            read_shaping::cap_lines(&content).0
                        }
                        None if shaped => read_shaping::shape(path, &content, &selector),
                        None => content,
                    }
                };
                let body = cap_bytes(content, BATCH_READ_PER_FILE_BYTES);
                spent += body.len();
                out.push_str(&body);
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            Err(e) => out.push_str(&format!("[error: {e}]\n")),
        }
    }
    out
}

/// Split a batch entry like `src/lib.rs:120-180` (or `src/lib.rs:120` for one line) into the file
/// and its 1-indexed inclusive line range. A name that exists as written is never split.
fn split_line_range(entry: &str) -> (&str, Option<(usize, usize)>) {
    if Path::new(entry).exists() {
        return (entry, None);
    }
    let Some((path, spec)) = entry.rsplit_once(':') else {
        return (entry, None);
    };
    let (start, end) = spec.split_once('-').unwrap_or((spec, spec));
    match (start.parse::<usize>(), end.parse::<usize>()) {
        (Ok(start), Ok(end)) if start >= 1 && end >= start => (path, Some((start, end))),
        _ => (entry, None),
    }
}

fn slice_lines(content: &str, start: usize, end: usize) -> String {
    content
        .lines()
        .skip(start - 1)
        .take(end - start + 1)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Truncate at a byte budget on a char boundary, appending a range hint when cut.
fn cap_bytes(s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[… truncated at {} KiB — read this file alone with a line range for more …]",
        &s[..end],
        max / 1024
    )
}

/// Hard cap on a single `read_file` result so one read can't flood the model's context. A whole
/// file over this is truncated (head kept — imports/signatures live there) with a marker telling
/// the model to request a specific line range instead.
const READ_MAX_BYTES: usize = 256 * 1024;

fn cap_read(s: String) -> String {
    if s.len() <= READ_MAX_BYTES {
        return s;
    }
    let mut end = READ_MAX_BYTES;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[… file truncated at {} KiB — pass start_line/end_line to read a specific section …]",
        &s[..end],
        READ_MAX_BYTES / 1024
    )
}

/// Create the destination's missing parent directories before a write, as every editor-style
/// write tool does. Without it a model creating `scripts/x.sh` hits a bare `No such file or
/// directory` and burns a round trip on `mkdir -p`.
async fn create_parent_dirs(path: &str) -> Result<(), ToolError> {
    if let Some(parent) = Path::new(path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        tokio::fs::create_dir_all(parent).await?;
    }
    Ok(())
}

/// Write (create/overwrite) a text file. Mutates the workspace.
pub struct WriteFileTool;

#[async_trait]
impl Tool for WriteFileTool {
    fn name(&self) -> &str {
        "write_file"
    }
    fn description(&self) -> &str {
        "Write content to a file at the given path, creating it or OVERWRITING it whole. For an \
         existing file, read it first and prefer edit_file for targeted changes — write_file \
         replaces the entire file, so any content you omit is lost. Best for new files or full \
         rewrites. For a very large generated file, write one coherent first chunk and continue \
         with append_file rather than risking an oversized single call."
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Write
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Destination file. Emit this field before content."
                },
                "content": { "type": "string" }
            },
            "required": ["path", "content"]
        })
    }
    async fn run(&self, args: &Value) -> Result<String, ToolError> {
        let path = str_arg(args, "path")?;
        let content = str_arg(args, "content")?;
        confine(path)?;
        create_parent_dirs(path).await?;
        crate::fs_write::write(path, content).await?;
        Ok(format!("wrote {} bytes to {}", content.len(), shown(path)))
    }

    async fn preview(&self, args: &Value) -> Option<FileDiff> {
        let path = str_arg(args, "path").ok()?;
        let content = str_arg(args, "content").ok()?;
        confine(path).ok()?;
        let old = match read_preview_source(path).await {
            Ok(old) => old,
            Err(_) => return None,
        };
        let kind = if old.is_some() {
            DiffKind::Modified
        } else {
            DiffKind::Created
        };
        Some(FileDiff {
            path: path.to_string(),
            kind,
            old,
            new: Some(content.to_string()),
            lang: lang_from_path(path),
            binary: false,
        })
    }
}

/// Append text to a file, creating it when absent. This gives models a structured, permissioned
/// alternative to giant one-shot writes or shell heredocs when generating large artifacts.
pub struct AppendFileTool;

#[async_trait]
impl Tool for AppendFileTool {
    fn name(&self) -> &str {
        "append_file"
    }

    fn description(&self) -> &str {
        "Append content verbatim to the end of a file, creating it if absent. Use write_file for \
         the first chunk, then append_file for subsequent coherent chunks of a large generated \
         file. This never replaces or deduplicates existing text, so do not retry an append unless \
         you verified the previous call failed."
    }

    fn side_effect(&self) -> SideEffect {
        SideEffect::Write
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "File to append to. Emit this field before content."
                },
                "content": { "type": "string", "description": "Text to append verbatim." }
            },
            "required": ["path", "content"]
        })
    }

    async fn run(&self, args: &Value) -> Result<String, ToolError> {
        use tokio::io::AsyncWriteExt as _;

        let path = str_arg(args, "path")?;
        let content = str_arg(args, "content")?;
        confine(path)?;
        create_parent_dirs(path).await?;
        match tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .await
        {
            Ok(mut file) => {
                file.write_all(content.as_bytes()).await?;
                file.flush().await?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                // An owner-read-only file refuses an append too; rewrite it with the text added.
                let mut whole = tokio::fs::read(path).await.map_err(|_| error)?;
                whole.extend_from_slice(content.as_bytes());
                crate::fs_write::write(path, whole).await?;
            }
            Err(error) => return Err(error.into()),
        }
        Ok(format!(
            "appended {} bytes to {}",
            content.len(),
            shown(path)
        ))
    }

    async fn preview(&self, args: &Value) -> Option<FileDiff> {
        let path = str_arg(args, "path").ok()?;
        let addition = str_arg(args, "content").ok()?;
        confine(path).ok()?;
        let old = match read_preview_source(path).await {
            Ok(old) => old,
            Err(_) => return None,
        };
        let mut new = old.clone().unwrap_or_default();
        new.push_str(addition);
        Some(FileDiff {
            path: path.to_string(),
            kind: if old.is_some() {
                DiffKind::Modified
            } else {
                DiffKind::Created
            },
            old,
            new: Some(new),
            lang: lang_from_path(path),
            binary: false,
        })
    }
}

/// Replace exactly one occurrence of `old` with `new` in a file. Mutates the workspace.
pub struct EditFileTool;

#[async_trait]
impl Tool for EditFileTool {
    fn name(&self) -> &str {
        "edit_file"
    }
    fn description(&self) -> &str {
        "Replace text in a file: swaps the single, EXACT occurrence of `old` with `new`. `old` must \
         match the file byte-for-byte including indentation and whitespace, and must be UNIQUE — \
         include enough surrounding lines of context that it matches exactly once. It is an error \
         if `old` is absent or appears more than once (then add more context and retry, or pass \
         `replace_all: true` if every occurrence should change). Read the file first so your `old` \
         matches. To insert, set `old` to a unique nearby anchor and put that anchor plus the new \
         lines in `new`. For new files or whole-file rewrites use write_file instead."
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Write
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File to edit." },
                "old": {
                    "type": "string",
                    "description": "Exact text to replace — must occur exactly once; include \
                     surrounding context to disambiguate."
                },
                "new": { "type": "string", "description": "Replacement text." },
                "replace_all": {
                    "type": "boolean",
                    "description": "Replace every occurrence of `old` instead of requiring a \
                     unique match (e.g. a rename). Defaults to false."
                }
            },
            "required": ["path", "old", "new"]
        })
    }
    async fn run(&self, args: &Value) -> Result<String, ToolError> {
        let path = str_arg(args, "path")?;
        if crate::hashline_active() && args.get("edits").is_some() {
            return hashline::run(path, args).await;
        }
        let old = str_arg(args, "old")?;
        let new = str_arg(args, "new")?;
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        confine(path)?;
        check_readable_size(path).await?;
        let content = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| io_with_path(e, path))?;
        let replacements = if replace_all {
            content.matches(old).count()
        } else {
            1
        };
        let (updated, note) = apply_edit_mode(&content, old, new, replace_all)
            .map_err(|e| ToolError::Failed(format!("{e} (in {path})")))?;
        crate::fs_write::write(path, &updated).await?;
        let plural = if replacements == 1 { "" } else { "s" };
        Ok(format!(
            "edited {} ({replacements} replacement{plural}){note}{}",
            shown(path),
            edit_snippet(&updated, new)
        ))
    }

    async fn preview(&self, args: &Value) -> Option<FileDiff> {
        let path = str_arg(args, "path").ok()?;
        if crate::hashline_active() && args.get("edits").is_some() {
            return hashline::preview(path, args).await;
        }
        let old = str_arg(args, "old").ok()?;
        let new = str_arg(args, "new").ok()?;
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        confine(path).ok()?;
        check_readable_size(path).await.ok()?;
        let content = tokio::fs::read_to_string(path).await.ok()?;
        // Mirror run() (skip the diff and let run() surface the error when it can't apply).
        let (updated, _) = apply_edit_mode(&content, old, new, replace_all).ok()?;
        Some(FileDiff {
            path: path.to_string(),
            kind: DiffKind::Modified,
            old: Some(content),
            new: Some(updated),
            lang: lang_from_path(path),
            binary: false,
        })
    }
}

mod edit_diagnostics;
mod edits;
pub(crate) mod hashline;
mod pdf_read;
mod read_shaping;
use edits::{apply_edit_mode, edit_snippet};

mod multi_edit;
pub use multi_edit::MultiEditTool;

#[cfg(test)]
mod read_batch_tests;

#[cfg(test)]
mod g08_tests;

mod codex_patch;

mod notebook;
pub use notebook::NotebookEditTool;

mod state_read;
use state_read::confine_read;

/// Apply a unified diff, or a Codex-style `*** Begin Patch` envelope, to the workspace. Mutates
/// the workspace.
pub struct ApplyPatchTool;

#[async_trait]
impl Tool for ApplyPatchTool {
    fn name(&self) -> &str {
        "apply_patch"
    }
    fn description(&self) -> &str {
        "Apply a patch to the workspace — best for multi-file or large changes where a patch is \
         cleaner than edit_file. Accepts either a unified diff (git / `diff -u`: `--- a/path` / \
         `+++ b/path` headers, `@@` hunks; applied with `git apply`, line-number drift tolerated) \
         or a Codex-style envelope (`*** Begin Patch` / `*** Update File:` / `*** Add File:` / \
         `*** Delete File:` / `@@` hunks; applied natively with the same whitespace-insensitive \
         fallback edit_file uses). Either format can create or delete files. If it doesn't apply \
         cleanly the error is returned verbatim, naming the failing file/hunk, so you can \
         regenerate the patch. For small single-file edits prefer edit_file / multi_edit."
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Write
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "patch": {
                    "type": "string",
                    "description": "A unified diff, or a Codex `*** Begin Patch` envelope, to apply."
                },
                "cwd": { "type": "string", "description": "Directory to apply in (default: current)." }
            },
            "required": ["patch"]
        })
    }
    async fn run(&self, args: &Value) -> Result<String, ToolError> {
        use tokio::io::AsyncWriteExt;
        let patch = str_arg(args, "patch")?;
        let cwd = args.get("cwd").and_then(Value::as_str).unwrap_or(".");
        // Confine the application directory to the workspace. `git apply` (without `--unsafe-paths`)
        // already rejects patches whose `a/`/`b/` headers escape the tree, so this gates the one
        // model-supplied path on this tool — the dir the patch is applied in.
        let cwd_abs = confine(cwd)?;

        if codex_patch::is_codex_patch(patch) {
            return codex_patch::apply(patch, &cwd_abs).await;
        }

        let run_git_apply = |extra: &'static [&'static str]| {
            let patch = patch.to_string();
            let cwd_abs = cwd_abs.clone();
            async move {
                let mut cmd = tokio::process::Command::new("git");
                cmd
                    // Apply byte-faithfully: a global core.autocrlf=true (the default on GitHub's
                    // Windows runners) would otherwise rewrite the patched file's line endings.
                    .args([
                        "-c",
                        "core.autocrlf=false",
                        "-c",
                        "core.eol=lf",
                        "apply",
                        "--whitespace=nowarn",
                    ])
                    .args(extra)
                    .arg("-")
                    .current_dir(&cwd_abs)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .kill_on_drop(true);
                let mut child = cmd
                    .spawn()
                    .map_err(|e| ToolError::Failed(format!("spawning git apply: {e}")))?;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(patch.as_bytes()).await.map_err(|e| {
                        ToolError::Failed(format!("writing patch to git apply: {e}"))
                    })?;
                    if !patch.ends_with('\n') {
                        stdin.write_all(b"\n").await.map_err(|e| {
                            ToolError::Failed(format!("writing patch terminator to git apply: {e}"))
                        })?; // git apply wants a trailing newline
                    }
                    stdin
                        .shutdown()
                        .await
                        .map_err(|e| ToolError::Failed(format!("closing patch input: {e}")))?;
                }
                child
                    .wait_with_output()
                    .await
                    .map_err(|e| ToolError::Failed(format!("running git apply: {e}")))
            }
        };

        // Byte-exact first: `--recount` re-derives hunk sizes from the body and so miscounts a
        // multi-file diff that has no `diff --git` separators. It is only the second attempt, for
        // patches whose `@@ -a,b +c,d @@` counts a model got wrong.
        let out = run_git_apply(&[]).await?;
        let out = if out.status.success() {
            out
        } else {
            let recount = run_git_apply(&["--recount"]).await?;
            if recount.status.success() {
                recount
            } else {
                // Context-line drift (trailing/leading whitespace) is the one class of "doesn't
                // apply" that's safe to paper over automatically — unlike content drift, it can't
                // land the hunk in the wrong place. Retry once with it tolerated before giving up.
                let retry =
                    run_git_apply(&["--recount", "--ignore-whitespace", "--ignore-space-change"])
                        .await?;
                if retry.status.success() {
                    retry
                } else {
                    out
                }
            }
        };
        if out.status.success() {
            let files = patch
                .lines()
                .filter(|l| l.starts_with("+++ "))
                .count()
                .max(1);
            Ok(format!("applied patch ({files} file(s) changed)"))
        } else {
            Err(ToolError::Failed(format!(
                "git apply failed (regenerate the patch against the current file): {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }
}

/// Delete a file. Mutates the workspace.
pub struct DeleteFileTool;

#[async_trait]
impl Tool for DeleteFileTool {
    fn name(&self) -> &str {
        "delete_file"
    }
    fn description(&self) -> &str {
        "Delete a file at the given path."
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Write
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "path": { "type": "string" } },
            "required": ["path"]
        })
    }
    async fn run(&self, args: &Value) -> Result<String, ToolError> {
        let path = str_arg(args, "path")?;
        confine(path)?;
        tokio::fs::remove_file(path).await?;
        Ok(format!("deleted {}", shown(path)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn write_preview_never_reads_a_fifo() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            read_preview_source(fifo.to_str().unwrap()),
        )
        .await
        .expect("must not block on a FIFO");
        assert!(read.is_err(), "no preview for a FIFO");
        let missing = dir.path().join("new.txt");
        assert!(read_preview_source(missing.to_str().unwrap())
            .await
            .unwrap()
            .is_none());
    }
    use crate::discovery_tools::{
        GlobTool, ListDirTool, SearchTool, SEARCH_LINE_MAX_BYTES, SEARCH_OUTPUT_MAX_BYTES,
    };
    use std::path::Path;
    use std::path::PathBuf;

    #[tokio::test]
    async fn apply_patch_applies_a_unified_diff() {
        let dir = temp_dir("applypatch");
        std::fs::write(dir.join("f.txt"), "a\nb\nc\n").unwrap();
        let patch = "--- a/f.txt\n+++ b/f.txt\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n";
        let out = ApplyPatchTool
            .run(&json!({ "patch": patch, "cwd": dir.to_str().unwrap() }))
            .await;
        assert!(out.is_ok(), "apply failed: {out:?}");
        assert_eq!(
            std::fs::read_to_string(dir.join("f.txt")).unwrap(),
            "a\nB\nc\n"
        );
        // A patch that doesn't match the file is reported as an error (not silently dropped).
        let bad = "--- a/f.txt\n+++ b/f.txt\n@@ -1 +1 @@\n-zzz\n+q\n";
        assert!(ApplyPatchTool
            .run(&json!({ "patch": bad, "cwd": dir.to_str().unwrap() }))
            .await
            .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cap_read_truncates_oversized_with_a_marker() {
        let small = "fn main() {}".to_string();
        assert_eq!(cap_read(small.clone()), small, "small content is untouched");
        let big = "x".repeat(READ_MAX_BYTES + 5_000);
        let capped = cap_read(big);
        assert!(
            capped.len() <= READ_MAX_BYTES + 200,
            "capped near the limit"
        );
        assert!(
            capped.contains("truncated"),
            "explains the cut + how to read more"
        );
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("forge-tools-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[tokio::test]
    async fn edit_file_replaces_a_unique_occurrence() {
        let dir = temp_dir("edit-unique");
        let path = dir.join("f.txt");
        std::fs::write(&path, "alpha BETA gamma").unwrap();

        EditFileTool
            .run(&json!({ "path": path.to_str().unwrap(), "old": "BETA", "new": "delta" }))
            .await
            .unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "alpha delta gamma");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn edit_file_errors_when_old_is_missing() {
        let dir = temp_dir("edit-missing");
        let path = dir.join("f.txt");
        std::fs::write(&path, "nothing here").unwrap();
        let err = EditFileTool
            .run(&json!({ "path": path.to_str().unwrap(), "old": "ZZZ", "new": "x" }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Failed(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn edit_file_errors_when_old_is_ambiguous() {
        let dir = temp_dir("edit-ambiguous");
        let path = dir.join("f.txt");
        std::fs::write(&path, "dup dup").unwrap();
        let err = EditFileTool
            .run(&json!({ "path": path.to_str().unwrap(), "old": "dup", "new": "x" }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Failed(_)));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "dup dup");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn delete_file_removes_file() {
        let dir = temp_dir("delete");
        let path = dir.join("f.txt");
        std::fs::write(&path, "bye").unwrap();
        DeleteFileTool
            .run(&json!({ "path": path.to_str().unwrap() }))
            .await
            .unwrap();
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn delete_file_errors_on_missing() {
        // A missing file INSIDE an allowed root (temp) passes confinement and fails as an IO error.
        let dir = temp_dir("delete-missing");
        let missing = dir.join("xyz.txt");
        let err = DeleteFileTool
            .run(&json!({ "path": missing.to_str().unwrap() }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Io(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn list_dir_lists_sorted_with_dir_markers() {
        let dir = temp_dir("listdir");
        std::fs::write(dir.join("file.txt"), "x").unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();

        let out = ListDirTool
            .run(&json!({ "path": dir.to_str().unwrap() }))
            .await
            .unwrap();
        assert_eq!(out, "file.txt\nsub/");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn list_dir_errors_on_non_directory() {
        let err = ListDirTool
            .run(&json!({ "path": "Cargo.toml" }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Failed(_)));
    }

    #[tokio::test]
    async fn search_finds_matches_and_skips_target_and_git() {
        let dir = temp_dir("search");
        std::fs::write(dir.join("a.txt"), "hello\nfind ME here\nbye").unwrap();
        std::fs::create_dir(dir.join("target")).unwrap();
        std::fs::write(dir.join("target/t.txt"), "find ME").unwrap();
        std::fs::create_dir(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git/g.txt"), "find ME").unwrap();
        std::fs::create_dir(dir.join("node_modules")).unwrap();
        std::fs::write(dir.join("node_modules/n.txt"), "find ME").unwrap();

        let out = SearchTool
            .run(&json!({ "query": "find ME", "path": dir.to_str().unwrap() }))
            .await
            .unwrap();

        assert!(out.contains("a.txt:2: find ME here"), "got:\n{out}");
        assert!(!out.contains("target"), "must skip target/:\n{out}");
        assert!(!out.contains("g.txt"), "must skip .git/:\n{out}");
        assert!(!out.contains("n.txt"), "must skip node_modules/:\n{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_large_file_read_whole_comes_back_as_an_outline_and_its_opening() {
        let dir = temp_dir("read-outline");
        let mut src = String::from("//! big module\n");
        for i in 0..2_000 {
            src.push_str(&format!(
                "pub fn function_{i}(x: u32) -> u32 {{\n    // body line one\n    x + {i}\n}}\n\n"
            ));
        }
        let file = dir.join("big.rs");
        std::fs::write(&file, &src).unwrap();

        let out = ReadFileTool
            .run(&json!({ "path": file.to_str().unwrap() }))
            .await
            .unwrap();

        assert!(out.len() <= 26_000, "{} bytes", out.len());
        assert!(out.contains("too large to return whole"), "{}", &out[..300]);
        assert!(
            out.contains("L2-5  function pub fn function_0(x: u32) -> u32"),
            "{}",
            &out[..600]
        );
        assert!(out.contains("more entries"));
        assert!(out.starts_with("[") && out.contains("----- lines 1-"));
        // A range still reads exactly what was asked for.
        let part = ReadFileTool
            .run(&json!({ "path": file.to_str().unwrap(), "start_line": 2, "end_line": 4 }))
            .await
            .unwrap();
        assert_eq!(
            part,
            "pub fn function_0(x: u32) -> u32 {\n    // body line one\n    x + 0"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn one_noisy_file_cannot_hide_the_others() {
        let dir = temp_dir("search-per-file");
        let noisy: String = (0..500).map(|i| format!("hit {i}\n")).collect();
        std::fs::write(dir.join("a_noisy.log"), noisy).unwrap();
        std::fs::write(dir.join("z_real.rs"), "fn hit() {}\n").unwrap();

        let out = SearchTool
            .run(&json!({ "query": "hit", "path": dir.to_str().unwrap() }))
            .await
            .unwrap();

        assert!(out.contains("z_real.rs:1:"), "{out}");
        assert!(out.contains("475 more matches in this file"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A merged context hunk over a dense file is one entry, and the byte check used to run only
    /// after it was pushed — a "64 KB" search returned 272 KB.
    #[tokio::test]
    async fn one_huge_context_hunk_cannot_overshoot_the_output_budget() {
        let dir = temp_dir("search-hunk");
        let body: String = (0..20_000)
            .map(|i| format!("needle line {i} {}", "y".repeat(60)))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.join("dense.txt"), &body).unwrap();

        let out = SearchTool
            .run(&json!({ "query": "needle", "path": dir.to_str().unwrap(), "context": 2 }))
            .await
            .unwrap();

        assert!(
            out.len() <= SEARCH_OUTPUT_MAX_BYTES + 200,
            "{} bytes",
            out.len()
        );
        assert!(out.contains("capped"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The real failure this bounds: a `search` over a tree containing a log file returned
    /// 651,214 bytes — ~163k tokens — in ONE tool result, because the default (`context: 0`) path
    /// was bounded by a MATCH COUNT and nothing else. 200 matches of multi-kilobyte log lines is
    /// 200 matches, so the cap never fired while the output ran away. Reproduced here with the
    /// same shape: many hits, each on a very long line.
    #[tokio::test]
    async fn search_bounds_its_output_in_bytes_not_just_in_match_count() {
        let dir = temp_dir("search-bytes");
        let long_line = format!("2024/12/31 postgres.go:213: {}", "x".repeat(8_000));
        let body: String = std::iter::repeat_n(long_line.as_str(), 400)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.join("fatal.txt"), &body).unwrap();

        let out = SearchTool
            .run(&json!({ "query": "213", "path": dir.to_str().unwrap() }))
            .await
            .unwrap();

        // Pre-fix this was ~1.6 MB (400 lines x 8 KB, capped only at 200 matches = ~1.6 MB).
        assert!(
            out.len() <= SEARCH_OUTPUT_MAX_BYTES * 2,
            "one search must not be able to flood the context: {} bytes",
            out.len()
        );
        assert!(
            out.contains("capped") || out.contains("more matches in this file"),
            "a truncated result must say so rather than looking complete:\n{}",
            &out[..out.len().min(400)]
        );
        // Each individual line is trimmed, and says how much it dropped.
        assert!(
            out.contains("bytes on this line)"),
            "an over-long match line must be trimmed with a marker"
        );
        assert!(
            out.lines().all(|l| l.len() < SEARCH_LINE_MAX_BYTES + 200),
            "no rendered line may exceed the per-line cap plus its marker"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The per-line cap must not touch ordinary source lines — the overwhelming majority of real
    /// matches — or every search result becomes harder to read to fix a pathological case.
    #[tokio::test]
    async fn search_leaves_normal_length_lines_untouched() {
        let dir = temp_dir("search-normal");
        std::fs::write(dir.join("a.rs"), "fn main() {\n    let needle = 1;\n}").unwrap();

        let out = SearchTool
            .run(&json!({ "query": "needle", "path": dir.to_str().unwrap() }))
            .await
            .unwrap();

        assert!(out.contains("a.rs:2:     let needle = 1;"), "got:\n{out}");
        assert!(!out.contains("bytes on this line"), "got:\n{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn search_regex_matches_pattern() {
        let dir = temp_dir("search-regex");
        std::fs::write(dir.join("a.txt"), "fn hello() {}\nfn world() {}").unwrap();

        let out = SearchTool
            .run(&json!({
                "query": r"fn \w+\(\)",
                "path": dir.to_str().unwrap(),
                "regex": true
            }))
            .await
            .unwrap();

        assert!(out.contains("a.txt:1:"), "got:\n{out}");
        assert!(out.contains("a.txt:2:"), "got:\n{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn search_context_shows_surrounding_lines() {
        let dir = temp_dir("search-context");
        std::fs::write(dir.join("a.txt"), "l1\nl2\nNEEDLE\nl4\nl5").unwrap();

        let out = SearchTool
            .run(&json!({
                "query": "NEEDLE",
                "path": dir.to_str().unwrap(),
                "context": 1
            }))
            .await
            .unwrap();

        // match line uses `:`, context lines use `-`, only ±1 line shown
        assert!(out.contains("a.txt:3: NEEDLE"), "got:\n{out}");
        assert!(out.contains("a.txt:2- l2"), "got:\n{out}");
        assert!(out.contains("a.txt:4- l4"), "got:\n{out}");
        assert!(!out.contains("l1"), "context must not exceed N:\n{out}");
        assert!(!out.contains("l5"), "context must not exceed N:\n{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn search_context_merges_adjacent_hits_into_one_hunk() {
        let dir = temp_dir("search-context-merge");
        std::fs::write(dir.join("a.txt"), "HIT\nmid\nHIT\nx\ny\nz\nHIT").unwrap();

        let out = SearchTool
            .run(&json!({
                "query": "HIT",
                "path": dir.to_str().unwrap(),
                "context": 1
            }))
            .await
            .unwrap();

        // lines 1 and 3 (windows [1-2] and [2-4]) merge -> one hunk, no `--` between them;
        // line 7 is separated by gap -> its own hunk after a `--`.
        let sep_count = out.matches("\n--\n").count();
        assert_eq!(
            sep_count, 1,
            "expected exactly one hunk separator, got:\n{out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn search_file_pattern_filters_extension() {
        let dir = temp_dir("search-filepattern");
        std::fs::write(dir.join("a.rs"), "needle").unwrap();
        std::fs::write(dir.join("b.txt"), "needle").unwrap();

        let out = SearchTool
            .run(&json!({
                "query": "needle",
                "path": dir.to_str().unwrap(),
                "file_pattern": "**/*.rs"
            }))
            .await
            .unwrap();

        assert!(out.contains("a.rs"), "got:\n{out}");
        assert!(!out.contains("b.txt"), "must skip non-rs:\n{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn search_accepts_a_file_path_and_searches_that_file() {
        // Baseline defect (harness-robustness wave 2): models routinely pass a FILE path and got
        // "X is not a directory" — a wasted round-trip. A file path must search that single file,
        // same output format, path column = the file as given.
        let dir = temp_dir("search-file-path");
        std::fs::write(dir.join("a.txt"), "hello\nfind ME here\nbye").unwrap();
        std::fs::write(dir.join("b.txt"), "find ME too").unwrap();
        let file = dir.join("a.txt");
        let file = file.to_str().unwrap();

        let out = SearchTool
            .run(&json!({ "query": "find ME", "path": file }))
            .await
            .unwrap();

        assert_eq!(out, format!("{file}:2: find ME here"), "got:\n{out}");
        assert!(!out.contains("b.txt"), "only the named file is searched");

        let out = SearchTool
            .run(&json!({ "query": "find ME", "path": file, "file_pattern": "*.rs" }))
            .await
            .unwrap();
        assert_eq!(
            out, "No matches found.",
            "the explicit file must satisfy file_pattern"
        );
        let out = SearchTool
            .run(&json!({ "query": "find ME", "path": file, "file_pattern": "*.txt" }))
            .await
            .unwrap();
        assert_eq!(out, format!("{file}:2: find ME here"));

        // Same regex + context semantics as the directory walk.
        let out = SearchTool
            .run(&json!({ "query": r"find \w+", "path": file, "regex": true, "context": 1 }))
            .await
            .unwrap();
        assert!(
            out.contains(&format!("{file}:2: find ME here")),
            "got:\n{out}"
        );
        assert!(out.contains(&format!("{file}:1- hello")), "got:\n{out}");
        assert!(out.contains(&format!("{file}:3- bye")), "got:\n{out}");

        // No hits in the file reads exactly like an empty directory search.
        let out = SearchTool
            .run(&json!({ "query": "absent", "path": file }))
            .await
            .unwrap();
        assert_eq!(out, "no matches for 'absent'");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn glob_finds_files_by_pattern() {
        let dir = temp_dir("glob");
        std::fs::create_dir(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "").unwrap();
        std::fs::write(dir.join("README.md"), "").unwrap();

        let out = GlobTool
            .run(&json!({ "pattern": "**/*.rs", "path": dir.to_str().unwrap() }))
            .await
            .unwrap();

        assert!(out.contains("main.rs"), "got:\n{out}");
        assert!(out.contains("lib.rs"), "got:\n{out}");
        assert!(!out.contains("README.md"), "no md:\n{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_file_reads_workspace_manifest() {
        let out = ReadFileTool
            .run(&json!({ "path": "Cargo.toml" }))
            .await
            .unwrap();
        assert!(out.contains("forge-agent-tools"));
    }

    #[tokio::test]
    async fn read_file_line_range() {
        let dir = temp_dir("read-range");
        let path = dir.join("f.txt");
        std::fs::write(&path, "line1\nline2\nline3\nline4\nline5").unwrap();

        let out = ReadFileTool
            .run(&json!({ "path": path.to_str().unwrap(), "start_line": 2, "end_line": 4 }))
            .await
            .unwrap();

        assert_eq!(out, "line2\nline3\nline4");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_file_accepts_claude_code_offset_and_limit() {
        let dir = temp_dir("read-offset-limit");
        let path = dir.join("f.txt");
        std::fs::write(&path, "line1\nline2\nline3\nline4\nline5").unwrap();
        let p = path.to_str().unwrap();

        let out = ReadFileTool
            .run(&json!({ "file_path": p, "offset": 2, "limit": 2 }))
            .await
            .unwrap();
        assert_eq!(out, "line2\nline3");
        let out = ReadFileTool
            .run(&json!({ "path": p, "offset": 4 }))
            .await
            .unwrap();
        assert_eq!(out, "line4\nline5");
        let out = ReadFileTool
            .run(&json!({ "path": p, "limit": 1 }))
            .await
            .unwrap();
        assert_eq!(out, "line1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_file_offset_2_limit_1_returns_only_second_line() {
        let dir = temp_dir("read-offset-2-limit-1");
        let path = dir.join("f.txt");
        std::fs::write(&path, "line1\nline2\nline3").unwrap();

        let out = ReadFileTool
            .run(&json!({ "path": path.to_str().unwrap(), "offset": 2, "limit": 1 }))
            .await
            .unwrap();
        assert_eq!(out, "line2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_file_inverted_line_range_does_not_panic() {
        // start_line > end_line used to panic `lines[7..3]` and crash the turn on tool input.
        let dir = temp_dir("read-inverted");
        let path = dir.join("f.txt");
        std::fs::write(&path, "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9").unwrap();
        let out = ReadFileTool
            .run(&json!({ "path": path.to_str().unwrap(), "start_line": 8, "end_line": 3 }))
            .await
            .expect("inverted range must not panic");
        assert!(
            out.contains("before start_line"),
            "inverted range is explained, not a panic: {out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_file_requires_path() {
        let err = ReadFileTool.run(&json!({})).await.unwrap_err();
        assert!(matches!(err, ToolError::BadArgs(_)));
    }

    #[tokio::test]
    async fn read_file_ignores_an_empty_optional_batch_array() {
        // Tool-call schemas commonly materialize optional arrays as `[]`. A valid single `path`
        // must still win, otherwise a model receives an empty successful result and can falsely
        // claim that a non-empty file has no content.
        let dir = temp_dir("read-empty-batch");
        let path = dir.join("f.txt");
        std::fs::write(&path, "actual contents").unwrap();

        let out = ReadFileTool
            .run(&json!({ "path": path.to_str().unwrap(), "paths": [] }))
            .await
            .unwrap();

        assert_eq!(out, "actual contents");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_file_treats_blank_and_zero_placeholders_as_not_given() {
        let dir = temp_dir("read-placeholders");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "alpha-body\nsecond line").unwrap();
        std::fs::write(&b, "beta-body").unwrap();

        // `path: ""` next to a batch is just the batch (it used to fail as "both").
        let out = ReadFileTool
            .run(&json!({ "path": "", "paths": [a.to_str().unwrap(), b.to_str().unwrap()] }))
            .await
            .unwrap();
        assert!(
            out.contains("alpha-body") && out.contains("beta-body"),
            "{out}"
        );

        // Line numbers start at 1: 0 means "not given", not "an empty range".
        let out = ReadFileTool
            .run(&json!({ "path": a.to_str().unwrap(), "start_line": 0, "end_line": 0 }))
            .await
            .unwrap();
        assert_eq!(out, "alpha-body\nsecond line");

        // Nothing named at all still says what is missing.
        let err = ReadFileTool
            .run(&json!({ "path": "  ", "paths": [] }))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("expected string 'path'"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_file_batches_multiple_paths_in_one_call() {
        let dir = temp_dir("read-batch");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "alpha-body").unwrap();
        std::fs::write(&b, "beta-body").unwrap();

        let out = ReadFileTool
            .run(&json!({ "paths": [a.to_str().unwrap(), b.to_str().unwrap()] }))
            .await
            .unwrap();

        assert!(out.contains(&format!("===== {} =====", a.display())));
        assert!(out.contains("alpha-body"));
        assert!(out.contains(&format!("===== {} =====", b.display())));
        assert!(out.contains("beta-body"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_file_batch_reports_missing_file_inline_not_fatal() {
        let dir = temp_dir("read-batch-miss");
        let a = dir.join("present.txt");
        std::fs::write(&a, "here").unwrap();
        let missing = dir.join("nope.txt");

        let out = ReadFileTool
            .run(&json!({ "paths": [a.to_str().unwrap(), missing.to_str().unwrap()] }))
            .await
            .unwrap();

        assert!(out.contains("here"));
        assert!(out.contains("[error:"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- workspace confinement ----

    /// A `..` traversal carrying enough segments to climb past the filesystem root from wherever
    /// this checkout lives, so it lands on an absolute `/<target>` regardless of depth.
    ///
    /// A hardcoded count was location-dependent: from a checkout inside the system temp dir (CI
    /// scratch directories and `mktemp -d` clones do this), six `..` collapsed to `<tmp>/etc/passwd`
    /// — still inside a root `confine` allows deliberately. The assertion then failed while
    /// `confine` was behaving correctly, reporting what looks like a sandbox escape. Deriving the
    /// count from the actual depth removes the cliff rather than moving it.
    fn escaping_traversal(target: &str) -> String {
        let depth = std::env::current_dir()
            .map(|cwd| cwd.components().count())
            .unwrap_or(32);
        "../".repeat(depth + 1) + target
    }

    #[test]
    fn escaping_traversal_leaves_every_allowed_root() {
        let escaped = resolve_target(Path::new(&escaping_traversal("etc/passwd")));
        assert_eq!(
            escaped,
            Path::new("/etc/passwd"),
            "the traversal must reach the filesystem root, or the escape tests prove nothing"
        );
        assert!(
            !workspace_roots().iter().any(|r| escaped.starts_with(r)),
            "the escape target must sit outside every allowed root, including the temp dir"
        );
    }

    #[test]
    fn confine_allows_in_workspace_and_temp_but_rejects_escapes() {
        // A relative path inside the workspace (the crate dir during tests) is allowed.
        assert!(confine("Cargo.toml").is_ok());
        assert!(confine("src/core_tools.rs").is_ok());
        // The system temp dir is an allowed root (scratch workflows).
        let tmp = std::env::temp_dir().join("forge-confine-probe.txt");
        assert!(confine(tmp.to_str().unwrap()).is_ok());
        // Absolute escapes outside the workspace are refused.
        assert!(confine("/etc/passwd").is_err());
        if let Some(home) = std::env::var_os("HOME") {
            let ssh = Path::new(&home).join(".ssh/id_rsa");
            assert!(
                confine(ssh.to_str().unwrap()).is_err(),
                "must refuse an absolute path into $HOME/.ssh"
            );
        }
        // `..` traversal out of the workspace is refused (lexically collapsed before the check).
        assert!(confine(&escaping_traversal("etc/passwd")).is_err());
    }

    #[tokio::test]
    async fn confine_honors_extra_roots_for_a_scoped_session() {
        // Simulate a daemon-hosted (scoped) session: SESSION_WORKSPACE set, so the blanket temp
        // dir is NOT an allowed root. An explicit extra root (config `tools.extra_roots`) is.
        let workspace = std::env::temp_dir().join(format!("forge-ws-{}", std::process::id()));
        let allowed = std::env::temp_dir().join(format!("forge-allow-{}", std::process::id()));
        let other = std::env::temp_dir().join(format!("forge-other-{}", std::process::id()));
        for d in [&workspace, &allowed, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        let allowed_c = allowed.canonicalize().unwrap();
        let inside = allowed.join("capture.log");
        let sibling = other.join("secret.log");
        let outcome = crate::SESSION_WORKSPACE
            .scope(
                workspace.canonicalize().unwrap(),
                crate::SESSION_EXTRA_ROOTS.scope(vec![allowed_c], async {
                    (
                        confine(inside.to_str().unwrap()).is_ok(),
                        confine(sibling.to_str().unwrap()).is_err(),
                        // The blanket temp dir is still NOT allowed for a scoped session.
                        confine(
                            std::env::temp_dir()
                                .join("forge-unlisted.txt")
                                .to_str()
                                .unwrap(),
                        )
                        .is_err(),
                    )
                }),
            )
            .await;
        for d in [&workspace, &allowed, &other] {
            let _ = std::fs::remove_dir_all(d);
        }
        assert_eq!(
            outcome,
            (true, true, true),
            "extra root allowed; unlisted sibling and blanket temp still refused"
        );
    }

    #[tokio::test]
    async fn write_and_append_create_missing_parent_directories() {
        let root = std::env::temp_dir().join(format!("forge-parents-{}", forge_types::new_id()));
        let written = root.join("scripts/nested/tool.sh");
        WriteFileTool
            .run(&json!({ "path": written, "content": "#!/bin/sh\n" }))
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&written).unwrap(), "#!/bin/sh\n");

        let appended = root.join("logs/deep/out.txt");
        AppendFileTool
            .run(&json!({ "path": appended, "content": "a" }))
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&appended).unwrap(), "a");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn write_file_refuses_path_outside_workspace() {
        let err = WriteFileTool
            .run(&json!({ "path": "/etc/forge_should_not_write", "content": "x" }))
            .await
            .unwrap_err();
        match err {
            ToolError::Failed(m) => assert!(m.contains("workspace"), "msg: {m}"),
            other => panic!("expected a confinement Failed error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn edit_file_refuses_dotdot_escape() {
        // Even with a real file existing, a `..`-escaping target must be refused before any fs op.
        let err = EditFileTool
            .run(&json!({
                "path": escaping_traversal("etc/hosts"),
                "old": "x",
                "new": "y"
            }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Failed(m) if m.contains("workspace")));
    }

    #[tokio::test]
    async fn list_dir_refuses_path_outside_workspace() {
        let err = ListDirTool
            .run(&json!({ "path": "/etc" }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Failed(m) if m.contains("workspace")));
    }

    #[tokio::test]
    async fn search_refuses_path_outside_workspace() {
        let err = SearchTool
            .run(&json!({ "query": "root", "path": "/etc" }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Failed(m) if m.contains("workspace")));
    }

    #[tokio::test]
    async fn search_errors_on_missing_root_instead_of_no_matches() {
        let dir = temp_dir("search-missing-root");
        let missing = dir.join("does-not-exist");
        let err = SearchTool
            .run(&json!({ "query": "x", "path": missing.to_str().unwrap() }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Failed(m) if m.contains("does not exist")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn glob_refuses_path_outside_workspace() {
        let err = GlobTool
            .run(&json!({ "pattern": "**/*", "path": "/etc" }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Failed(m) if m.contains("workspace")));
    }

    #[tokio::test]
    async fn glob_errors_on_missing_root_instead_of_no_matches() {
        let dir = temp_dir("glob-missing-root");
        let missing = dir.join("does-not-exist");
        let err = GlobTool
            .run(&json!({ "pattern": "**/*", "path": missing.to_str().unwrap() }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Failed(m) if m.contains("does not exist")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_file_refuses_oversized_file() {
        let dir = temp_dir("read-oversized");
        let path = dir.join("big.bin");
        // Sparse file: allocate a size over the cap without actually writing that many bytes.
        let f = std::fs::File::create(&path).unwrap();
        f.set_len(MAX_READABLE_FILE_BYTES + 1).unwrap();
        drop(f);

        let err = ReadFileTool
            .run(&json!({ "path": path.to_str().unwrap() }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Failed(m) if m.contains("too large")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn write_then_edit_within_workspace_still_works() {
        // Confinement must not break ordinary in-repo writes/edits (here via the temp root).
        let dir = temp_dir("confine-ok");
        let path = dir.join("f.txt");
        WriteFileTool
            .run(&json!({ "path": path.to_str().unwrap(), "content": "alpha" }))
            .await
            .unwrap();
        EditFileTool
            .run(&json!({ "path": path.to_str().unwrap(), "old": "alpha", "new": "beta" }))
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "beta");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
