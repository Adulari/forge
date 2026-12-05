//! The `Tool` trait and Forge's core coding tools. Each tool declares its [`SideEffect`]
//! class, which the core's permission broker (ADR-0008) uses to decide whether to allow,
//! ask, or deny. Adding a tool is implementing this trait and registering it — no core
//! changes.

use std::collections::HashMap;

use workspace::WorkspaceTool;

use async_trait::async_trait;
pub use discovery_tools::{GlobTool, ListDirTool, SearchTool};
use forge_types::{FileDiff, SideEffect};
use serde_json::Value;

tokio::task_local! {
    pub(crate) static SESSION_WORKSPACE: std::path::PathBuf;
    // Extra allowed roots (config `tools.extra_roots`) the in-tool confinement net honors
    // alongside the workspace, so read_file/write_file reach them the same as the arg validators.
    pub(crate) static SESSION_EXTRA_ROOTS: Vec<std::path::PathBuf>;
    // `[harness] edit_mode` for the running call, scoped by `WorkspaceTool` from the registry's
    // setting. Unset (an unbound registry, a direct tool call) means `replace`.
    pub(crate) static SESSION_EDIT_MODE: forge_config::EditMode;
}

/// True while a tool call runs in `edit_mode = "hashline"`.
pub(crate) fn hashline_active() -> bool {
    SESSION_EDIT_MODE
        .try_with(|mode| mode.is_hashline())
        .unwrap_or(false)
}

mod arg_shape;
mod browser;
mod core_tools;
mod device;
mod discovery_tools;
pub mod evidence;
pub mod fs_write;
pub mod harness;
mod job_object;
pub mod kernel;
mod lattice_tool;
pub mod lsp_tool;
mod open_pr;
mod proxy;
mod sandbox;
pub mod schema_check;
mod search_paging;
mod shell;
pub mod tunnel;
mod web;
mod workspace;

/// Tests that touch per-workspace state (evidence, background jobs) point it at a throwaway
/// folder once per process, so a test run never writes into the real data directory.
#[cfg(test)]
pub(crate) mod test_state {
    pub(crate) fn isolate() {
        static STATE: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
        STATE.get_or_init(|| {
            let dir = tempfile::tempdir().expect("state dir");
            std::env::set_var(forge_config::STATE_DIR_ENV, dir.path());
            dir
        });
    }
}

pub use arg_shape::{compact_schema, normalize_args, type_mismatches};
pub use browser::{set_attach_endpoint, set_browser_permissions, BrowserNetworkTool, BrowserTool};
pub use core_tools::hashline::file_tag as hashline_file_tag;
pub use core_tools::{
    AppendFileTool, ApplyPatchTool, DeleteFileTool, EditFileTool, MultiEditTool, NotebookEditTool,
    ReadFileTool, WriteFileTool,
};
pub use device::{DeviceLogsTool, DeviceTool};
pub use evidence::scope_session;
pub use harness::set_harness;
pub use kernel::PYTHON_TOOL;
#[cfg(unix)]
pub use kernel::{discover_python, PythonTool};
pub use lattice_tool::LatticeTool;
pub use open_pr::{
    create_pr_for_session, create_pr_in, set_open_pr_settings, OpenPrSettings, OpenPrTool,
    ProvenanceFn, RedactFn, RepoFlagFn, OPEN_PR_TOOL,
};
pub use proxy::{ProxyNetworkTool, ProxyTool};
pub use sandbox::{ApplyResult, SandboxPolicy};
pub use shell::{
    job_tail, job_views, reap_orphan_tunnels, scope_job_exit_sink, scope_live_tail,
    set_preview_settings, stop_job, JobExit, JobExitSink, JobMatch, JobView, LiveTail,
    PreviewSettings, ReapReason, ReapReport, ReapedTunnel, RtkRewriter, ShellJobTool, ShellTool,
    TunnelRecord, JOB_HINT, LIVE_TAIL_LINES,
};
pub use web::{
    Bing, BraveKeyless, BraveSearch, DuckDuckGo, SearchBackend, SearchResult, SearxNg,
    WebFetchTool, WebSearchTool,
};
pub use workspace::{
    path_arg_targets, read_only_roots, remap_origin_paths, sibling_worktree_write,
    worktree_git_dirs, worktree_origin,
};

/// Run a shell command without a sandbox (for use by the autofix loop and other internal
/// callers that don't need filesystem confinement). Never returns `Err`.
pub async fn run_shell_command(command: &str, cwd: &str, timeout_secs: u64) -> String {
    shell::run_command(command, cwd, timeout_secs, &SandboxPolicy::default()).await
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("missing or invalid argument: {0}")]
    BadArgs(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("tool execution failed: {0}")]
    Failed(String),
}

/// A tool's result: the text the model is given, plus the complete output when that text had to be
/// cut to fit the model's budget. `full` never reaches the model; it is what a person reads when
/// they open the call's full output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRun {
    pub model: String,
    pub full: Option<String>,
}

impl From<String> for ToolRun {
    fn from(model: String) -> Self {
        Self { model, full: None }
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn side_effect(&self) -> SideEffect;
    /// JSON Schema for the arguments object (advertised to the model).
    fn schema(&self) -> Value;
    async fn run(&self, args: &Value) -> Result<String, ToolError>;

    /// [`Tool::run`], plus the uncut output when the model's copy was truncated. Default: the
    /// model's copy is the whole output.
    async fn run_full(&self, args: &Value) -> Result<ToolRun, ToolError> {
        self.run(args).await.map(ToolRun::from)
    }

    /// Compute the proposed change *without touching disk*, for diff-review before the write
    /// is confirmed. Returns `None` for tools that don't mutate files, or when a preview
    /// can't be produced (the real error then surfaces from `run`). Default: no preview.
    async fn preview(&self, _args: &Value) -> Option<FileDiff> {
        None
    }
}

/// Holds the available tools, looked up by name during the agent loop.
#[derive(Default)]
pub struct ToolRegistry {
    tools: HashMap<String, Box<dyn Tool>>,
    workspace: Option<std::sync::Arc<std::sync::RwLock<std::path::PathBuf>>>,
    extra_roots: std::sync::Arc<std::sync::RwLock<Vec<std::path::PathBuf>>>,
    edit_mode: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the allowlist of extra roots (outside the workspace) that structured file tools
    /// may read and write (`tools.extra_roots`). Empty = file tools stay workspace-confined.
    pub fn bind_extra_roots(&self, roots: Vec<std::path::PathBuf>) -> Result<(), ToolError> {
        *self
            .extra_roots
            .write()
            .map_err(|_| ToolError::Failed("extra tool roots binding poisoned".to_string()))? =
            roots;
        Ok(())
    }

    /// Apply `[harness] edit_mode`. In hashline mode `read_file` tags lines, `edit_file` takes
    /// line anchors, and `multi_edit` is withdrawn (the anchored `edit_file` already takes a
    /// list). Needs a workspace-bound registry; an unbound one stays in replace mode.
    pub fn set_edit_mode(&mut self, mode: forge_config::EditMode) {
        use std::sync::atomic::Ordering;
        if self.workspace.is_none() {
            return;
        }
        self.edit_mode.store(mode.is_hashline(), Ordering::Relaxed);
        if mode.is_hashline() {
            self.remove("multi_edit");
        } else if self.get("multi_edit").is_none() {
            self.register(Box::new(MultiEditTool));
        }
    }

    pub fn with_core_tools_in(workspace: &std::path::Path) -> Self {
        let mut registry = Self::with_core_tools();
        registry.bind_workspace(workspace);
        registry
    }

    /// Bind every registered tool to one mutable session workspace. Rebinding updates the
    /// shared binding without replacing configured tools, policies, lattice, or MCP adapters.
    pub fn bind_workspace(&mut self, workspace: &std::path::Path) {
        let workspace = workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.to_path_buf());
        let binding = std::sync::Arc::new(std::sync::RwLock::new(workspace.clone()));
        self.workspace = Some(std::sync::Arc::clone(&binding));
        self.tools = std::mem::take(&mut self.tools)
            .into_iter()
            .map(|(name, inner)| {
                (
                    name,
                    Box::new(WorkspaceTool {
                        inner,
                        workspace: std::sync::Arc::clone(&binding),
                        extra_roots: std::sync::Arc::clone(&self.extra_roots),
                        hashline: std::sync::Arc::clone(&self.edit_mode),
                    }) as Box<dyn Tool>,
                )
            })
            .collect();
    }

    /// Atomically retarget all scoped wrappers before a session publishes its new identity.
    pub fn rebind_workspace(&self, workspace: &std::path::Path) -> Result<(), ToolError> {
        let workspace = workspace
            .canonicalize()
            .map_err(|error| ToolError::Failed(format!("resolving session workspace: {error}")))?;
        let binding = self.workspace.as_ref().ok_or_else(|| {
            ToolError::Failed("tool registry has no workspace binding".to_string())
        })?;
        *binding
            .write()
            .map_err(|_| ToolError::Failed("session workspace binding poisoned".to_string()))? =
            workspace;
        Ok(())
    }

    /// Register all core coding tools.
    pub fn with_core_tools() -> Self {
        let mut r = Self::new();
        r.register(Box::new(ReadFileTool));
        r.register(Box::new(WriteFileTool));
        r.register(Box::new(AppendFileTool));
        r.register(Box::new(EditFileTool));
        r.register(Box::new(MultiEditTool));
        r.register(Box::new(ApplyPatchTool));
        r.register(Box::new(NotebookEditTool));
        r.register(Box::new(DeleteFileTool));
        r.register(Box::new(ShellTool::with_policy(SandboxPolicy::default())));
        r.register(Box::new(ShellJobTool::default()));
        r.register(Box::new(ListDirTool));
        r.register(Box::new(SearchTool));
        r.register(Box::new(GlobTool));
        r.register(Box::new(WebFetchTool));
        r.register(Box::new(WebSearchTool::new()));
        r.register(Box::new(BrowserTool));
        r.register(Box::new(BrowserNetworkTool));
        r.register(Box::new(ProxyTool));
        r.register(Box::new(ProxyNetworkTool));
        r.register(Box::new(DeviceTool));
        r.register(Box::new(DeviceLogsTool));
        r.register(Box::new(OpenPrTool::default()));
        r
    }

    pub fn register(&mut self, tool: Box<dyn Tool>) {
        let name = tool.name().to_string();
        let tool = if let Some(workspace) = &self.workspace {
            Box::new(WorkspaceTool {
                inner: tool,
                workspace: std::sync::Arc::clone(workspace),
                extra_roots: std::sync::Arc::clone(&self.extra_roots),
                hashline: std::sync::Arc::clone(&self.edit_mode),
            }) as Box<dyn Tool>
        } else {
            tool
        };
        self.tools.insert(name, tool);
    }

    pub fn remove(&mut self, name: &str) {
        self.tools.remove(name);
    }

    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools.get(name).map(|b| b.as_ref())
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.tools.keys().map(String::as_str)
    }

    /// `args` as the named tool's own schema reads them: the placeholder values a strict-mode
    /// model fills in for absent optional properties are removed (see [`normalize_args`]). An
    /// unknown tool's args come back unchanged.
    pub fn normalize_args(&self, name: &str, args: &Value) -> Value {
        match self.get(name) {
            Some(tool) => normalize_args(&tool.schema(), args),
            None => args.clone(),
        }
    }
}

/// Extract a required string argument from a JSON args object.
pub(crate) fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::BadArgs(format!("expected string '{key}'")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::root_workspace_args;

    #[test]
    fn scoped_default_injection_is_tool_specific() {
        let workspace = std::path::Path::new("/tmp/forge-wrapper-root");
        let web = serde_json::json!({ "query": "workspace status" });
        assert_eq!(
            root_workspace_args("web_search", &web, workspace),
            web,
            "web_search query must not grow a path"
        );
        let custom = serde_json::json!({ "command": "custom" });
        assert_eq!(
            root_workspace_args("custom_tool", &custom, workspace),
            custom,
            "custom tool args must remain opaque"
        );
        assert!(
            !root_workspace_args("read_file", &serde_json::json!({}), workspace)
                .as_object()
                .unwrap()
                .contains_key("path"),
            "required read_file path must not be fabricated"
        );
        assert_eq!(
            root_workspace_args("list_dir", &serde_json::json!({}), workspace)["path"],
            workspace.display().to_string()
        );
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn scoped_registry_defaults_and_late_shell_registration_rebind() {
        let base =
            std::env::temp_dir().join(format!("forge-scoped-defaults-{}", std::process::id()));
        let first = base.join("first");
        let second = base.join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(first.join("first.txt"), "first").unwrap();
        std::fs::write(second.join("second.txt"), "second").unwrap();
        let mut registry = ToolRegistry::with_core_tools_in(&first);
        registry.register(Box::new(ShellTool::with_policy(SandboxPolicy::default())));
        let shell = registry.get("shell").unwrap();
        assert!(shell
            .run(&serde_json::json!({ "command": "pwd" }))
            .await
            .unwrap()
            .contains(first.to_string_lossy().as_ref()));
        assert!(registry
            .get("list_dir")
            .unwrap()
            .run(&serde_json::json!({}))
            .await
            .unwrap()
            .contains("first.txt"));
        registry.rebind_workspace(&second).unwrap();
        assert!(shell
            .run(&serde_json::json!({ "command": "pwd" }))
            .await
            .unwrap()
            .contains(second.to_string_lossy().as_ref()));
        assert!(registry
            .get("list_dir")
            .unwrap()
            .run(&serde_json::json!({}))
            .await
            .unwrap()
            .contains("second.txt"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn linked_worktree_session_steers_main_checkout_paths_into_the_worktree() {
        let base = tempfile::tempdir().unwrap();
        let origin = base.path().join("repo");
        let admin = origin.join(".git/worktrees/wt");
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::write(admin.join("commondir"), "../..\n").unwrap();
        std::fs::create_dir_all(origin.join("node_modules")).unwrap();
        std::fs::write(origin.join("node_modules/dep.js"), "dep").unwrap();
        std::fs::write(origin.join("a.txt"), "main").unwrap();
        let origin = origin.canonicalize().unwrap();
        let wt = base.path().join("elsewhere/wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        std::fs::write(wt.join("a.txt"), "branch").unwrap();
        let wt = wt.canonicalize().unwrap();

        let registry = ToolRegistry::with_core_tools_in(&wt);
        let read = registry.get("read_file").unwrap();
        let by_main_path = serde_json::json!({ "path": origin.join("a.txt") });
        assert_eq!(read.run(&by_main_path).await.unwrap(), "branch");
        let ignored_only_in_main =
            serde_json::json!({ "path": origin.join("node_modules/dep.js") });
        assert_eq!(read.run(&ignored_only_in_main).await.unwrap(), "dep");

        let edit = registry.get("edit_file").unwrap();
        edit.run(
            &serde_json::json!({ "path": origin.join("a.txt"), "old": "branch", "new": "edited" }),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "edited");
        assert_eq!(
            std::fs::read_to_string(origin.join("a.txt")).unwrap(),
            "main"
        );

        let write = registry.get("write_file").unwrap();
        assert!(write
            .run(&serde_json::json!({ "path": origin.join("node_modules/new.js"), "content": "x" }))
            .await
            .is_ok());
        assert!(!origin.join("node_modules/new.js").exists());
        assert!(wt.join("node_modules/new.js").exists());
    }

    #[tokio::test]
    async fn workspace_bound_registry_keeps_full_output() {
        struct FullTool;
        #[async_trait]
        impl Tool for FullTool {
            fn name(&self) -> &str {
                "full_probe"
            }
            fn description(&self) -> &str {
                "probe"
            }
            fn side_effect(&self) -> SideEffect {
                SideEffect::ReadOnly
            }
            fn schema(&self) -> Value {
                serde_json::json!({ "type": "object" })
            }
            async fn run(&self, _args: &Value) -> Result<String, ToolError> {
                Ok("short".into())
            }
            async fn run_full(&self, _args: &Value) -> Result<ToolRun, ToolError> {
                Ok(ToolRun {
                    model: "short".into(),
                    full: Some("the whole output".into()),
                })
            }
        }
        let workspace = std::env::temp_dir().join(format!("forge-run-full-{}", std::process::id()));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut registry = ToolRegistry::default();
        registry.bind_workspace(&workspace);
        registry.register(Box::new(FullTool));
        let run = registry
            .get("full_probe")
            .unwrap()
            .run_full(&serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(run.full.as_deref(), Some("the whole output"));
        let _ = std::fs::remove_dir_all(&workspace);
    }

    #[tokio::test]
    async fn scoped_registry_roots_file_tools_and_rejects_peer_workspace() {
        let base = std::env::temp_dir().join(format!("forge-scoped-tools-{}", std::process::id()));
        let workspace = base.join("workspace");
        let peer = base.join("peer");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&peer).unwrap();
        std::fs::write(workspace.join("inside.txt"), "inside").unwrap();
        std::fs::write(peer.join("peer.txt"), "peer").unwrap();

        let registry = ToolRegistry::with_core_tools_in(&workspace);
        let read = registry.get("read_file").unwrap();
        assert_eq!(
            read.run(&serde_json::json!({ "path": "inside.txt" }))
                .await
                .unwrap(),
            "inside"
        );
        for path in [peer.join("peer.txt"), workspace.join("../peer/peer.txt")] {
            assert!(read
                .run(&serde_json::json!({ "path": path }))
                .await
                .is_err());
        }
        let write = registry.get("write_file").unwrap();
        for path in [
            peer.join("written.txt"),
            workspace.join("../peer/traversal.txt"),
        ] {
            assert!(write
                .run(&serde_json::json!({ "path": path, "content": "escape" }))
                .await
                .is_err());
        }
        let delete = registry.get("delete_file").unwrap();
        assert!(delete
            .run(&serde_json::json!({ "path": workspace.join("../peer/peer.txt") }))
            .await
            .is_err());
        write
            .run(&serde_json::json!({ "path": "written.txt", "content": "owned" }))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(workspace.join("written.txt")).unwrap(),
            "owned"
        );
        assert_eq!(
            std::fs::read_to_string(peer.join("peer.txt")).unwrap(),
            "peer"
        );
        assert!(!peer.join("written.txt").exists());
        assert!(!peer.join("traversal.txt").exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scoped_registry_rejects_existing_and_nonexistent_symlink_escapes() {
        let base =
            std::env::temp_dir().join(format!("forge-scoped-symlink-{}", std::process::id()));
        let workspace = base.join("workspace");
        let peer = base.join("peer");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&peer).unwrap();
        std::fs::write(peer.join("secret.txt"), "peer").unwrap();
        std::os::unix::fs::symlink(&peer, workspace.join("link")).unwrap();
        let registry = ToolRegistry::with_core_tools_in(&workspace);
        let read = registry.get("read_file").unwrap();
        let write = registry.get("write_file").unwrap();
        assert!(read
            .run(&serde_json::json!({ "path": "link/secret.txt" }))
            .await
            .is_err());
        assert!(write
            .run(&serde_json::json!({ "path": "link/new.txt", "content": "escape" }))
            .await
            .is_err());
        assert_eq!(
            std::fs::read_to_string(peer.join("secret.txt")).unwrap(),
            "peer"
        );
        assert!(!peer.join("new.txt").exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn registry_extra_roots_let_file_tools_reach_an_allowlisted_path() {
        let base = std::env::temp_dir().join(format!("forge-xroots-{}", std::process::id()));
        let workspace = base.join("workspace");
        let allowed = base.join("allowed");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&allowed).unwrap();
        let target = allowed.join("capture.log");
        std::fs::write(&target, "hello-from-allowed-root").unwrap();
        let registry = ToolRegistry::with_core_tools_in(&workspace);
        registry
            .bind_extra_roots(vec![allowed.canonicalize().unwrap()])
            .unwrap();
        let read = registry.get("read_file").unwrap();
        let out = read
            .run(&serde_json::json!({ "path": target.to_str().unwrap() }))
            .await;
        let _ = std::fs::remove_dir_all(&base);
        let out = out.expect("read_file must succeed on an allowlisted extra root");
        assert!(out.contains("hello-from-allowed-root"), "got: {out}");
    }

    #[tokio::test]
    async fn scoped_registry_previews_are_rooted_and_confined() {
        let base =
            std::env::temp_dir().join(format!("forge-scoped-preview-{}", std::process::id()));
        let workspace = base.join("workspace");
        let peer = base.join("peer");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&peer).unwrap();
        let registry = ToolRegistry::with_core_tools_in(&workspace);
        let write = registry.get("write_file").unwrap();
        assert!(write
            .preview(&serde_json::json!({ "path": "inside.txt", "content": "inside" }))
            .await
            .is_some());
        for path in [peer.join("peer.txt"), workspace.join("../peer/peer.txt")] {
            assert!(write
                .preview(&serde_json::json!({ "path": path, "content": "escape" }))
                .await
                .is_none());
        }
        assert!(!workspace.join("inside.txt").exists());
        assert!(!peer.join("peer.txt").exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn registry_has_core_tools() {
        let r = ToolRegistry::with_core_tools();
        for name in [
            "read_file",
            "write_file",
            "append_file",
            "edit_file",
            "delete_file",
            "shell",
            "list_dir",
            "search",
            "glob",
            "web_fetch",
            "web_search",
        ] {
            assert!(r.get(name).is_some(), "missing tool: {name}");
        }
    }

    #[tokio::test]
    async fn write_file_preview_new_path_is_created_kind() {
        let path = std::env::temp_dir().join(format!("forge-prev-{}.txt", forge_types::new_id()));
        let args = serde_json::json!({ "path": path.to_str().unwrap(), "content": "hi there" });
        let diff = WriteFileTool
            .preview(&args)
            .await
            .expect("preview for a write");
        assert_eq!(diff.kind, forge_types::DiffKind::Created);
        assert!(diff.old.is_none(), "no prior content for a new file");
        assert_eq!(diff.new.as_deref(), Some("hi there"));
        // preview must NOT create the file.
        assert!(!path.exists(), "preview is side-effect-free");
    }

    #[tokio::test]
    async fn append_file_adds_verbatim_chunks_and_previews_the_combined_file() {
        let path = std::env::temp_dir().join(format!("forge-append-{}.txt", forge_types::new_id()));
        std::fs::write(&path, "first\n").unwrap();
        let args = serde_json::json!({ "path": path, "content": "second\n" });
        let diff = AppendFileTool.preview(&args).await.expect("append preview");
        assert_eq!(diff.old.as_deref(), Some("first\n"));
        assert_eq!(diff.new.as_deref(), Some("first\nsecond\n"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\n");

        AppendFileTool.run(&args).await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn write_and_append_previews_do_not_fake_create_on_read_failure() {
        let dir = std::env::temp_dir().join(format!("forge-preview-dir-{}", forge_types::new_id()));
        std::fs::create_dir(&dir).unwrap();
        let args = serde_json::json!({ "path": dir, "content": "would fail" });

        assert!(
            WriteFileTool.preview(&args).await.is_none(),
            "a directory is not a missing file and must not preview as a create"
        );
        assert!(
            AppendFileTool.preview(&args).await.is_none(),
            "an unreadable append target must not preview as a create"
        );
        std::fs::remove_dir(dir).unwrap();
    }

    #[tokio::test]
    async fn read_only_tool_has_no_preview() {
        assert!(ReadFileTool
            .preview(&serde_json::json!({"path":"x"}))
            .await
            .is_none());
    }

    #[test]
    fn side_effect_classes_are_correct() {
        let r = ToolRegistry::with_core_tools();
        assert_eq!(
            r.get("read_file").unwrap().side_effect(),
            SideEffect::ReadOnly
        );
        assert_eq!(
            r.get("write_file").unwrap().side_effect(),
            SideEffect::Write
        );
        assert_eq!(
            r.get("append_file").unwrap().side_effect(),
            SideEffect::Write
        );
        assert_eq!(r.get("shell").unwrap().side_effect(), SideEffect::Shell);
        assert_eq!(r.get("edit_file").unwrap().side_effect(), SideEffect::Write);
        assert_eq!(
            r.get("list_dir").unwrap().side_effect(),
            SideEffect::ReadOnly
        );
        assert_eq!(r.get("search").unwrap().side_effect(), SideEffect::ReadOnly);
        assert_eq!(r.get("glob").unwrap().side_effect(), SideEffect::ReadOnly);
        assert_eq!(
            r.get("delete_file").unwrap().side_effect(),
            SideEffect::Write
        );
        assert_eq!(
            r.get("web_fetch").unwrap().side_effect(),
            SideEffect::Network
        );
        assert_eq!(
            r.get("web_search").unwrap().side_effect(),
            SideEffect::Network
        );
    }
}
