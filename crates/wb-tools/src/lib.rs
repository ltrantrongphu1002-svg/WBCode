//! Bounded project file and process tools guarded by wb-safety.
//! This is not an OS sandbox: mutations and commands require approval, execute
//! directly (never through a shell), and enforce time/output limits.
#![forbid(unsafe_code)]
use anyhow::{Context, Result, bail, ensure};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wb_safety::{ActionKind, ApprovalGrant, PolicyDecision, PolicyEngine, redact_secrets};

const READ_LIMIT: u64 = 2 * 1024 * 1024;
const WRITE_LIMIT: usize = 2 * 1024 * 1024;
const OUTPUT_LIMIT: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub name: String,
    pub kind: &'static str,
    pub size_bytes: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteReceipt {
    pub path: PathBuf,
    pub backup: Option<PathBuf>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    pub path: PathBuf,
    pub line_number: usize,
    pub preview: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchPreview {
    pub path: PathBuf,
    pub additions: usize,
    pub removals: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchReceipt {
    pub path: PathBuf,
    pub backup: PathBuf,
    pub additions: usize,
    pub removals: usize,
}

#[derive(Debug, Clone)]
struct PreparedPatch {
    path: PathBuf,
    contents: String,
    additions: usize,
    removals: usize,
}

#[derive(Debug, Clone)]
struct ParsedPatch {
    path: PathBuf,
    hunks: Vec<PatchHunk>,
}

#[derive(Debug, Clone)]
struct PatchHunk {
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
    lines: Vec<PatchLine>,
}

#[derive(Debug, Clone)]
enum PatchLine {
    Context(String),
    Addition(String),
    Removal(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}
#[derive(Debug, Clone)]
pub struct ToolContext {
    policy: PolicyEngine,
}

impl ToolContext {
    pub fn new(project_root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            policy: PolicyEngine::new(project_root)?,
        })
    }
    pub fn project_root(&self) -> &Path {
        self.policy.project_root()
    }
    pub fn policy(&self) -> &PolicyEngine {
        &self.policy
    }

    /// List one directory level in stable order, omitting protected filenames.
    pub fn list_directory(
        &self,
        relative: impl AsRef<Path>,
        max_entries: usize,
    ) -> Result<Vec<DirectoryEntry>> {
        ensure!(
            max_entries > 0 && max_entries <= 512,
            "max_entries must be between 1 and 512"
        );
        let directory = self.policy.resolve_project_path(relative, false)?;
        ensure!(
            directory.is_dir(),
            "requested project path is not a directory"
        );
        let mut entries = Vec::new();
        for item in fs::read_dir(&directory)
            .with_context(|| format!("cannot list {}", directory.display()))?
        {
            let item = item?;
            let file_type = item.file_type()?;
            if file_type.is_symlink() {
                continue;
            }
            let name = item.file_name();
            if wb_safety::is_sensitive_name(&name) {
                continue;
            }
            let metadata = item.metadata().ok();
            let (kind, size_bytes) = if file_type.is_dir() {
                ("dir", None)
            } else if file_type.is_file() {
                ("file", metadata.map(|meta| meta.len()))
            } else {
                continue;
            };
            entries.push(DirectoryEntry {
                name: name.to_string_lossy().into_owned(),
                kind,
                size_bytes,
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries.truncate(max_entries);
        Ok(entries)
    }

    /// Read UTF-8 project source with a strict size limit and secret redaction.
    pub fn read_file(&self, relative: impl AsRef<Path>, max_bytes: u64) -> Result<String> {
        ensure!(
            max_bytes > 0 && max_bytes <= READ_LIMIT,
            "read limit must be between 1 byte and 2 MiB"
        );
        let path = self.policy.resolve_project_path(relative, false)?;
        let metadata = fs::metadata(&path)?;
        ensure!(metadata.is_file(), "requested path is not a regular file");
        ensure!(
            metadata.len() <= max_bytes,
            "file exceeds configured read limit"
        );
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        File::open(&path)?
            .take(max_bytes + 1)
            .read_to_end(&mut bytes)
            .with_context(|| format!("cannot read {}", path.display()))?;
        ensure!(
            bytes.len() as u64 <= max_bytes,
            "file grew beyond configured read limit"
        );
        let text = String::from_utf8(bytes)
            .with_context(|| format!("{} is not UTF-8 text", path.display()))?;
        Ok(redact_secrets(&text))
    }

    /// Search UTF-8 text files recursively with depth, file-count, and size bounds.
    /// Results are project-relative and credential-redacted before returning.
    pub fn search_files(
        &self,
        query: &str,
        relative: impl AsRef<Path>,
        max_results: usize,
    ) -> Result<Vec<SearchMatch>> {
        ensure!(!query.trim().is_empty(), "search query cannot be empty");
        ensure!(query.len() <= 1024, "search query exceeds 1024 bytes");
        ensure!(
            max_results > 0 && max_results <= 500,
            "max_results must be between 1 and 500"
        );
        let directory = self.policy.resolve_project_path(relative, false)?;
        ensure!(directory.is_dir(), "search root is not a directory");

        const MAX_SEARCH_FILES: usize = 10_000;
        const MAX_SEARCH_DEPTH: usize = 24;
        const MAX_SEARCH_FILE_BYTES: u64 = 2 * 1024 * 1024;
        const MAX_DIRECTORY_ENTRIES: usize = 20_000;
        const IGNORED_DIRS: &[&str] = &[
            "target",
            "node_modules",
            "dist",
            "build",
            ".next",
            ".nuxt",
            "coverage",
            "vendor",
            ".venv",
            "venv",
        ];

        let root = self.project_root().to_path_buf();
        let needle = query.to_lowercase();
        let mut pending = vec![(directory, 0usize)];
        let mut scanned_files = 0usize;
        let mut results = Vec::new();

        while let Some((current, depth)) = pending.pop() {
            if depth > MAX_SEARCH_DEPTH || results.len() >= max_results {
                continue;
            }
            let mut entries = fs::read_dir(&current)
                .with_context(|| format!("cannot search {}", current.display()))?
                .collect::<std::io::Result<Vec<_>>>()?;
            ensure!(
                entries.len() <= MAX_DIRECTORY_ENTRIES,
                "directory exceeds recursive search entry limit"
            );
            entries.sort_by_key(|entry| entry.file_name());

            for entry in entries {
                let file_type = entry.file_type()?;
                if file_type.is_symlink() {
                    continue;
                }
                let name = entry.file_name();
                if wb_safety::is_sensitive_name(&name) {
                    continue;
                }
                let path = entry.path();
                if file_type.is_dir() {
                    let directory_name = name.to_string_lossy().to_ascii_lowercase();
                    if !IGNORED_DIRS.contains(&directory_name.as_str()) && depth < MAX_SEARCH_DEPTH
                    {
                        pending.push((path, depth + 1));
                    }
                    continue;
                }
                if !file_type.is_file() {
                    continue;
                }
                scanned_files += 1;
                if scanned_files > MAX_SEARCH_FILES {
                    break;
                }
                let relative_path = path
                    .strip_prefix(&root)
                    .context("search result escaped project root")?;
                let safe_path = match self.policy.resolve_project_path(relative_path, false) {
                    Ok(path) => path,
                    Err(_) => continue,
                };
                let metadata = fs::metadata(&safe_path)?;
                if metadata.len() > MAX_SEARCH_FILE_BYTES {
                    continue;
                }
                let mut bytes = Vec::with_capacity(metadata.len() as usize);
                File::open(&safe_path)?
                    .take(MAX_SEARCH_FILE_BYTES + 1)
                    .read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_SEARCH_FILE_BYTES {
                    continue;
                }
                let Ok(contents) = String::from_utf8(bytes) else {
                    continue;
                };
                for (index, line) in contents.lines().enumerate() {
                    if line.to_lowercase().contains(&needle) {
                        let preview: String = redact_secrets(line).chars().take(240).collect();
                        results.push(SearchMatch {
                            path: relative_path.to_path_buf(),
                            line_number: index + 1,
                            preview,
                        });
                        if results.len() >= max_results {
                            break;
                        }
                    }
                }
                if results.len() >= max_results {
                    break;
                }
            }
            if scanned_files > MAX_SEARCH_FILES || results.len() >= max_results {
                break;
            }
        }
        results.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then_with(|| a.line_number.cmp(&b.line_number))
        });
        Ok(results)
    }

    /// Read a user-supplied patch file without printing or redacting its contents.
    /// Secret paths are still rejected and the patch is bounded to 2 MiB.
    pub fn read_patch_file(&self, relative: impl AsRef<Path>) -> Result<String> {
        let path = self.policy.resolve_project_path(relative, false)?;
        let metadata = fs::metadata(&path)?;
        ensure!(metadata.is_file(), "patch path is not a regular file");
        ensure!(
            metadata.len() <= WRITE_LIMIT as u64,
            "patch file exceeds 2 MiB"
        );
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        File::open(&path)?
            .take(WRITE_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= WRITE_LIMIT, "patch file grew beyond 2 MiB");
        String::from_utf8(bytes).context("patch file is not UTF-8 text")
    }

    /// Validate every hunk against the current files and return a content-free preview.
    pub fn preview_unified_patch(&self, patch: &str) -> Result<Vec<PatchPreview>> {
        let prepared = self.prepare_unified_patch(patch)?;
        Ok(prepared
            .into_iter()
            .map(|item| PatchPreview {
                path: item.path,
                additions: item.additions,
                removals: item.removals,
            })
            .collect())
    }

    /// Create an exact-path write grant after the CLI has confirmed the whole patch.
    pub fn approve_file_write_after_confirmation(
        &self,
        relative: impl AsRef<Path>,
    ) -> ApprovalGrant {
        self.policy.grant_after_user_confirmation(
            ActionKind::WriteFile,
            relative.as_ref().to_string_lossy().into_owned(),
        )
    }

    /// Apply a fully validated multi-file patch. All approvals are checked before the first
    /// write; ordinary write failures trigger best-effort rollback of earlier files.
    pub fn apply_unified_patch(
        &self,
        patch: &str,
        approvals: Vec<(PathBuf, ApprovalGrant)>,
    ) -> Result<Vec<PatchReceipt>> {
        let prepared = self.prepare_unified_patch(patch)?;
        ensure!(
            approvals.len() == prepared.len(),
            "one exact-path approval is required for every patched file"
        );

        let mut grants = HashMap::new();
        for (path, grant) in approvals {
            ensure!(
                grants.insert(path, grant).is_none(),
                "duplicate patch approval path"
            );
        }
        for item in &prepared {
            ensure!(
                grants.contains_key(&item.path),
                "patch approval does not match every changed file"
            );
        }
        ensure!(
            grants.len() == prepared.len(),
            "patch approval contains an unexpected path"
        );

        let mut receipts = Vec::with_capacity(prepared.len());
        for item in prepared {
            let grant = grants
                .remove(&item.path)
                .context("missing approval for patch target")?;
            match self.write_file(&item.path, &item.contents, Some(grant)) {
                Ok(receipt) => {
                    let Some(backup) = receipt.backup else {
                        let mut rollback_errors = rollback_patch_receipts(&receipts);
                        if let Err(remove_error) = fs::remove_file(&receipt.path) {
                            rollback_errors.push(format!(
                                "cannot remove newly-created {}: {remove_error}",
                                receipt.path.display()
                            ));
                        }
                        if rollback_errors.is_empty() {
                            bail!(
                                "patch target {} disappeared before checkpointing; earlier changes were rolled back",
                                receipt.path.display()
                            );
                        }
                        bail!(
                            "patch target {} disappeared before checkpointing; rollback errors: {}",
                            receipt.path.display(),
                            rollback_errors.join("; ")
                        );
                    };
                    receipts.push(PatchReceipt {
                        path: receipt.path,
                        backup,
                        additions: item.additions,
                        removals: item.removals,
                    });
                }
                Err(error) => {
                    let rollback_errors = rollback_patch_receipts(&receipts);
                    if rollback_errors.is_empty() {
                        return Err(error).context(
                            "patch application failed; earlier file changes were rolled back",
                        );
                    }
                    bail!(
                        "patch application failed: {error:#}; rollback errors: {}",
                        rollback_errors.join("; ")
                    );
                }
            }
        }
        Ok(receipts)
    }

    fn prepare_unified_patch(&self, patch: &str) -> Result<Vec<PreparedPatch>> {
        let parsed = parse_unified_patch(patch)?;
        let mut prepared = Vec::with_capacity(parsed.len());
        for file_patch in parsed {
            let target = self.policy.resolve_project_path(&file_patch.path, false)?;
            let metadata = fs::metadata(&target)?;
            ensure!(metadata.is_file(), "patch target is not a regular file");
            ensure!(
                metadata.len() <= WRITE_LIMIT as u64,
                "patch target exceeds 2 MiB"
            );
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            File::open(&target)?
                .take(WRITE_LIMIT as u64 + 1)
                .read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= WRITE_LIMIT, "patch target grew beyond 2 MiB");
            ensure!(!bytes.contains(&0), "binary files cannot be patched");
            let original = String::from_utf8(bytes)
                .with_context(|| format!("patch target {} is not UTF-8", target.display()))?;
            let contents = apply_patch_hunks(&original, &file_patch.hunks)?;
            ensure!(contents.len() <= WRITE_LIMIT, "patched file exceeds 2 MiB");
            ensure!(contents != original, "patch contains no effective changes");
            let additions = file_patch
                .hunks
                .iter()
                .flat_map(|hunk| &hunk.lines)
                .filter(|line| matches!(line, PatchLine::Addition(_)))
                .count();
            let removals = file_patch
                .hunks
                .iter()
                .flat_map(|hunk| &hunk.lines)
                .filter(|line| matches!(line, PatchLine::Removal(_)))
                .count();
            prepared.push(PreparedPatch {
                path: file_patch.path,
                contents,
                additions,
                removals,
            });
        }
        Ok(prepared)
    }

    /// Replace a project file only with a matching one-use approval grant.
    /// Previous contents are moved into .wb/checkpoints for undo.
    pub fn write_file(
        &self,
        relative: impl AsRef<Path>,
        contents: &str,
        approval: Option<ApprovalGrant>,
    ) -> Result<WriteReceipt> {
        ensure!(contents.len() <= WRITE_LIMIT, "write content exceeds 2 MiB");
        let relative = relative.as_ref();
        let label = relative.to_string_lossy().into_owned();
        self.policy
            .authorize(ActionKind::WriteFile, &label, approval)?;
        let target = self.policy.resolve_project_path(relative, true)?;
        let parent = target.parent().context("target has no parent")?;
        ensure!(parent.is_dir(), "target parent is not a directory");
        let existing = match fs::symlink_metadata(&target) {
            Ok(meta) => {
                ensure!(
                    !meta.file_type().is_symlink(),
                    "refusing to replace symbolic link"
                );
                ensure!(meta.is_file(), "target exists and is not a regular file");
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let file_name = target
            .file_name()
            .and_then(|name| name.to_str())
            .context("target filename must be UTF-8")?;
        let temporary = parent.join(format!(
            ".{file_name}.wb-tmp-{}-{nonce}",
            std::process::id()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .with_context(|| format!("cannot create temporary file {}", temporary.display()))?;
        if let Err(error) = file
            .write_all(contents.as_bytes())
            .and_then(|_| file.sync_all())
        {
            let _ = fs::remove_file(&temporary);
            return Err(error)
                .with_context(|| format!("cannot write temporary file {}", temporary.display()));
        }
        drop(file);

        let backup = if existing {
            match self.create_backup(&target, file_name, nonce) {
                Ok(path) => Some(path),
                Err(error) => {
                    let _ = fs::remove_file(&temporary);
                    return Err(error);
                }
            }
        } else {
            None
        };

        if let Err(error) = fs::rename(&temporary, &target) {
            let recovery = match &backup {
                Some(path) => match fs::rename(path, &target) {
                    Ok(()) => "the original file was restored".to_owned(),
                    Err(restore_error) => format!(
                        "RESTORE FAILED ({restore_error}); original file remains at checkpoint {}",
                        path.display()
                    ),
                },
                None => "the target did not previously exist".to_owned(),
            };
            let _ = fs::remove_file(&temporary);
            return Err(error)
                .with_context(|| format!("cannot replace {}; {recovery}", target.display()));
        }
        Ok(WriteReceipt {
            path: target,
            backup,
        })
    }

    fn create_backup(&self, target: &Path, file_name: &str, nonce: u128) -> Result<PathBuf> {
        let metadata_dir = self.project_root().join(".wb");
        match fs::symlink_metadata(&metadata_dir) {
            Ok(meta) => {
                ensure!(
                    !meta.file_type().is_symlink(),
                    ".wb metadata directory cannot be a symlink"
                );
                ensure!(meta.is_dir(), ".wb metadata path is not a directory");
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&metadata_dir)?
            }
            Err(error) => return Err(error.into()),
        }
        let checkpoint_dir = metadata_dir.join("checkpoints");
        match fs::symlink_metadata(&checkpoint_dir) {
            Ok(meta) => {
                ensure!(
                    !meta.file_type().is_symlink(),
                    "checkpoint directory cannot be a symlink"
                );
                ensure!(meta.is_dir(), "checkpoint path is not a directory");
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&checkpoint_dir)?
            }
            Err(error) => return Err(error.into()),
        }
        let backup =
            checkpoint_dir.join(format!("{file_name}.{}.{}.bak", std::process::id(), nonce));
        fs::rename(target, &backup)
            .with_context(|| format!("cannot checkpoint {}", target.display()))?;
        Ok(backup)
    }

    pub fn command_decision(&self, program: &str, args: &[String]) -> PolicyDecision {
        self.policy.evaluate_command(program, args)
    }
    pub fn approve_command_after_confirmation(
        &self,
        program: &str,
        args: &[String],
    ) -> ApprovalGrant {
        let target = PolicyEngine::command_target(program, args);
        self.policy
            .grant_after_user_confirmation(ActionKind::RunCommand, target)
    }

    /// Execute a direct process without a shell. The approval grant is moved
    /// into this call and cannot be reused.
    pub fn run_command(
        &self,
        program: &str,
        args: &[String],
        timeout: Duration,
        output_limit: usize,
        approval: Option<ApprovalGrant>,
    ) -> Result<CommandResult> {
        ensure!(
            timeout >= Duration::from_secs(1) && timeout <= Duration::from_secs(3600),
            "timeout must be between 1 and 3600 seconds"
        );
        ensure!(
            output_limit > 0 && output_limit <= OUTPUT_LIMIT,
            "output limit must be between 1 byte and 1 MiB"
        );
        let target = PolicyEngine::command_target(program, args);
        match self.policy.evaluate_command(program, args) {
            PolicyDecision::Deny(reason) => bail!("{reason}"),
            PolicyDecision::Allow => {}
            PolicyDecision::RequiresApproval => {
                self.policy
                    .authorize(ActionKind::RunCommand, &target, approval)?
            }
        }

        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(self.project_root())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
            .env("GIT_CONFIG_VALUE_0", "false")
            .env("GIT_PAGER", "cat")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0");
        for key in [
            "PATH",
            "HOME",
            "USERPROFILE",
            "TEMP",
            "TMP",
            "TMPDIR",
            "SYSTEMROOT",
            "WINDIR",
            "CARGO_HOME",
            "RUSTUP_HOME",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }

        let mut child = command
            .spawn()
            .with_context(|| format!("cannot start command {program}"))?;
        let stdout = child.stdout.take().context("stdout pipe is unavailable")?;
        let stderr = child.stderr.take().context("stderr pipe is unavailable")?;
        let out_thread = thread::spawn(move || read_bounded(stdout, output_limit));
        let err_thread = thread::spawn(move || read_bounded(stderr, output_limit));
        let start = Instant::now();
        let mut timed_out = false;
        loop {
            if child.try_wait()?.is_some() {
                break;
            }
            if start.elapsed() >= timeout {
                timed_out = true;
                let _ = child.kill();
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let status = child.wait().context("cannot collect process status")?;
        let (out, out_truncated) = out_thread
            .join()
            .map_err(|_| anyhow::anyhow!("stdout reader panicked"))??;
        let (err, err_truncated) = err_thread
            .join()
            .map_err(|_| anyhow::anyhow!("stderr reader panicked"))??;
        Ok(CommandResult {
            success: status.success() && !timed_out,
            exit_code: status.code(),
            timed_out,
            stdout: redact_secrets(&String::from_utf8_lossy(&out)),
            stderr: redact_secrets(&String::from_utf8_lossy(&err)),
            stdout_truncated: out_truncated,
            stderr_truncated: err_truncated,
        })
    }

    pub fn git_status(&self) -> Result<CommandResult> {
        self.run_command(
            "git",
            &["status".into(), "--short".into()],
            Duration::from_secs(15),
            256 * 1024,
            None,
        )
    }
}

fn parse_unified_patch(patch: &str) -> Result<Vec<ParsedPatch>> {
    ensure!(!patch.trim().is_empty(), "patch cannot be empty");
    ensure!(patch.len() <= WRITE_LIMIT, "patch exceeds 2 MiB");
    ensure!(!patch.as_bytes().contains(&0), "patch contains a NUL byte");

    let lines = patch.lines().collect::<Vec<_>>();
    let mut index = 0usize;
    let mut files = Vec::new();
    let mut seen_paths = HashSet::new();

    while index < lines.len() {
        while index < lines.len() && !lines[index].starts_with("--- ") {
            let line = lines[index];
            ensure!(
                line.is_empty() || line.starts_with("diff --git ") || line.starts_with("index "),
                "unsupported text outside a unified diff hunk"
            );
            index += 1;
        }
        if index >= lines.len() {
            break;
        }
        ensure!(
            index + 1 < lines.len(),
            "patch is missing its +++ file header"
        );

        let old_path = parse_patch_path(lines[index], "--- ", "a/")?;
        let new_path = parse_patch_path(lines[index + 1], "+++ ", "b/")?;
        ensure!(
            old_path == new_path,
            "renames and cross-path patches are not supported"
        );
        ensure!(
            seen_paths.insert(old_path.clone()),
            "patch contains duplicate file headers"
        );
        index += 2;

        let mut hunks = Vec::new();
        while index < lines.len() && lines[index].starts_with("@@ ") {
            let (old_start, old_count, new_start, new_count) = parse_hunk_header(lines[index])?;
            ensure!(
                old_count
                    .checked_add(new_count)
                    .is_some_and(|total| total > 0),
                "empty or overflowing unified diff hunk counts are not supported"
            );
            index += 1;

            let mut hunk_lines = Vec::new();
            let mut old_seen = 0usize;
            let mut new_seen = 0usize;
            while old_seen < old_count || new_seen < new_count {
                ensure!(
                    index < lines.len(),
                    "patch ended before hunk counts were met"
                );
                let line = lines[index];
                let prefix = line
                    .chars()
                    .next()
                    .context("hunk line is missing its context/add/remove prefix")?;
                ensure!(prefix.is_ascii(), "hunk line prefix must be ASCII");
                let content = line
                    .get(1..)
                    .context("hunk line prefix is not on a UTF-8 boundary")?
                    .to_owned();
                match prefix as u8 {
                    b' ' => {
                        old_seen += 1;
                        new_seen += 1;
                        ensure!(
                            old_seen <= old_count && new_seen <= new_count,
                            "hunk contains more context lines than declared"
                        );
                        hunk_lines.push(PatchLine::Context(content));
                    }
                    b'+' => {
                        new_seen += 1;
                        ensure!(new_seen <= new_count, "hunk adds more lines than declared");
                        hunk_lines.push(PatchLine::Addition(content));
                    }
                    b'-' => {
                        old_seen += 1;
                        ensure!(
                            old_seen <= old_count,
                            "hunk removes more lines than declared"
                        );
                        hunk_lines.push(PatchLine::Removal(content));
                    }
                    _ => bail!(
                        "unsupported unified diff line prefix {:?}",
                        char::from(prefix)
                    ),
                }
                index += 1;
            }
            hunks.push(PatchHunk {
                old_start,
                old_count,
                new_start,
                new_count,
                lines: hunk_lines,
            });
        }
        ensure!(!hunks.is_empty(), "file patch does not contain any hunks");
        ensure!(
            index >= lines.len() || !lines[index].starts_with("\\ No newline at end of file"),
            "patches with no-newline markers are not supported"
        );
        files.push(ParsedPatch {
            path: old_path,
            hunks,
        });
    }

    ensure!(!files.is_empty(), "no unified diff file patches were found");
    Ok(files)
}

fn parse_patch_path(line: &str, header: &str, prefix: &str) -> Result<PathBuf> {
    let value = line
        .strip_prefix(header)
        .context("invalid unified diff file header")?;
    let value = value.split('\t').next().unwrap_or(value).trim();
    ensure!(
        !value.starts_with('"') && !value.contains('\\'),
        "quoted or backslash-escaped patch paths are not supported"
    );
    let relative = value
        .strip_prefix(prefix)
        .context("patch paths must use a/ and b/ project-relative prefixes")?;
    ensure!(!relative.is_empty(), "patch path cannot be empty");
    ensure!(
        relative.chars().all(|character| !character.is_control()),
        "patch paths cannot contain terminal control characters"
    );
    let path = PathBuf::from(relative);
    ensure!(
        path.components()
            .all(|component| matches!(component, Component::Normal(_))),
        "patch path must not be absolute or contain traversal components"
    );
    ensure!(path.is_relative(), "absolute patch paths are not allowed");
    Ok(path)
}

fn parse_hunk_header(line: &str) -> Result<(usize, usize, usize, usize)> {
    let value = line
        .strip_prefix("@@ ")
        .context("invalid unified diff hunk header")?;
    let (ranges, _) = value
        .split_once(" @@")
        .context("unified diff hunk header is missing its closing @@")?;
    let mut ranges = ranges.split_whitespace();
    let old = ranges.next().context("hunk is missing its old range")?;
    let new = ranges.next().context("hunk is missing its new range")?;
    ensure!(ranges.next().is_none(), "unexpected text in hunk ranges");

    let parse_range = |value: &str, marker: char| -> Result<(usize, usize)> {
        let value = value
            .strip_prefix(marker)
            .context("hunk range has an invalid marker")?;
        let (start, count) = match value.split_once(',') {
            Some((start, count)) => (start, count.parse::<usize>()?),
            None => (value, 1usize),
        };
        let start = start.parse::<usize>()?;
        ensure!(
            start > 0 || count == 0,
            "zero hunk starts require zero lines"
        );
        Ok((start, count))
    };

    let (old_start, old_count) = parse_range(old, '-')?;
    let (new_start, new_count) = parse_range(new, '+')?;
    Ok((old_start, old_count, new_start, new_count))
}

fn apply_patch_hunks(source: &str, hunks: &[PatchHunk]) -> Result<String> {
    let without_crlf = source.replace("\r\n", "");
    ensure!(
        !without_crlf.contains('\r'),
        "files with standalone carriage returns cannot be patched"
    );
    ensure!(
        !source.contains("\r\n") || !without_crlf.contains('\n'),
        "files with mixed line endings cannot be patched"
    );
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let had_trailing_newline = source.ends_with('\n');
    let original_lines = source
        .split_terminator('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
        .collect::<Vec<_>>();

    let mut cursor = 0usize;
    let mut output = Vec::<String>::new();
    for hunk in hunks {
        let old_index = if hunk.old_count == 0 {
            hunk.old_start
        } else {
            hunk.old_start
                .checked_sub(1)
                .context("old hunk line numbers are one-based")?
        };
        ensure!(
            old_index >= cursor && old_index <= original_lines.len(),
            "hunk is out of order or starts outside the original file"
        );
        output.extend(original_lines[cursor..old_index].iter().cloned());
        cursor = old_index;

        let expected_new_index = if hunk.new_count == 0 {
            hunk.new_start
        } else {
            hunk.new_start
                .checked_sub(1)
                .context("new hunk line numbers are one-based")?
        };
        ensure!(
            expected_new_index == output.len(),
            "hunk new-line range does not match preceding changes"
        );

        let mut old_seen = 0usize;
        let mut new_seen = 0usize;
        for line in &hunk.lines {
            match line {
                PatchLine::Context(expected) => {
                    let actual = original_lines
                        .get(cursor)
                        .context("hunk context extends beyond end of file")?;
                    ensure!(actual == expected, "patch context does not match the file");
                    output.push(actual.clone());
                    cursor += 1;
                    old_seen += 1;
                    new_seen += 1;
                }
                PatchLine::Removal(expected) => {
                    let actual = original_lines
                        .get(cursor)
                        .context("removed line extends beyond end of file")?;
                    ensure!(actual == expected, "removed line does not match the file");
                    cursor += 1;
                    old_seen += 1;
                }
                PatchLine::Addition(value) => {
                    output.push(value.clone());
                    new_seen += 1;
                }
            }
        }
        ensure!(
            old_seen == hunk.old_count && new_seen == hunk.new_count,
            "hunk line counts do not match its header"
        );
    }
    output.extend(original_lines[cursor..].iter().cloned());

    let mut result = output.join(newline);
    if had_trailing_newline && !output.is_empty() {
        result.push_str(newline);
    }
    Ok(result)
}

fn rollback_patch_receipts(receipts: &[PatchReceipt]) -> Vec<String> {
    let mut errors = Vec::new();
    for receipt in receipts.iter().rev() {
        if receipt.path.exists() {
            if let Err(error) = fs::remove_file(&receipt.path) {
                errors.push(format!("cannot remove {}: {error}", receipt.path.display()));
                continue;
            }
        }
        if let Err(error) = fs::rename(&receipt.backup, &receipt.path) {
            errors.push(format!(
                "cannot restore {} from {}: {error}",
                receipt.path.display(),
                receipt.backup.display()
            ));
        }
    }
    errors
}

fn read_bounded<R: Read>(mut reader: R, limit: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut retained = Vec::with_capacity(limit.min(16 * 1024));
    let mut buffer = [0u8; 8192];
    let mut truncated = false;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        let keep = read.min(limit.saturating_sub(retained.len()));
        retained.extend_from_slice(&buffer[..keep]);
        if keep < read {
            truncated = true;
        }
        // Continue draining after the retention cap so a child cannot block on a full pipe.
    }
    Ok((retained, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    fn root() -> PathBuf {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("wb-tools-{}-{id}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }
    #[test]
    fn directory_listing_hides_secrets_and_is_sorted() {
        let root = root();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("README.md"), "hello").unwrap();
        fs::write(root.join(".env"), "TOKEN=hidden").unwrap();
        let tools = ToolContext::new(&root).unwrap();
        let entries = tools.list_directory(".", 100).unwrap();
        assert!(entries.iter().any(|item| item.name == "src"));
        assert!(entries.iter().any(|item| item.name == "README.md"));
        assert!(!entries.iter().any(|item| item.name == ".env"));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn read_is_bounded_and_redacts_credentials() {
        let root = root();
        fs::write(
            root.join("source.rs"),
            "api_key=very-secret-value\nfn main() {}\n",
        )
        .unwrap();
        let tools = ToolContext::new(&root).unwrap();
        let data = tools.read_file("source.rs", 1024).unwrap();
        assert!(!data.contains("very-secret-value"));
        assert!(data.contains("fn main"));
        assert!(tools.read_file("source.rs", 4).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn search_is_recursive_case_insensitive_bounded_and_redacted() {
        let root = root();
        fs::create_dir_all(root.join("src/nested")).unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(
            root.join("src/nested/lib.rs"),
            "fn main() {}\\nAPI_KEY=search-secret-value\\n",
        )
        .unwrap();
        fs::write(root.join("target/generated.rs"), "fn main() {}\\n").unwrap();
        fs::write(root.join(".env"), "fn main() {}\\n").unwrap();
        let tools = ToolContext::new(&root).unwrap();

        let results = tools.search_files("MAIN", ".", 20).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].path, PathBuf::from("src/nested/lib.rs"));
        assert_eq!(results[0].line_number, 1);

        let secret = tools.search_files("API_KEY", ".", 20).unwrap();
        assert_eq!(secret.len(), 1);
        assert!(!secret[0].preview.contains("search-secret-value"));
        assert!(tools.search_files("", ".", 20).is_err());
        assert!(tools.search_files("main", ".", 0).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preview_and_apply_unified_patch_requires_exact_approval_and_keeps_backup() {
        let root = root();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/main.rs"),
            "fn main() {\n    println!(\"before\");\n}\n",
        )
        .unwrap();
        let diff = r#"diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,3 +1,3 @@
 fn main() {
-    println!("before");
+    println!("after");
 }
"#;
        let tools = ToolContext::new(&root).unwrap();
        let preview = tools.preview_unified_patch(diff).unwrap();
        assert_eq!(preview.len(), 1);
        assert_eq!(preview[0].path, PathBuf::from("src/main.rs"));
        assert_eq!(preview[0].additions, 1);
        assert_eq!(preview[0].removals, 1);
        assert!(tools.apply_unified_patch(diff, Vec::new()).is_err());
        assert_eq!(
            fs::read_to_string(root.join("src/main.rs")).unwrap(),
            "fn main() {\n    println!(\"before\");\n}\n"
        );

        let grant = tools.approve_file_write_after_confirmation(&preview[0].path);
        let receipts = tools
            .apply_unified_patch(diff, vec![(preview[0].path.clone(), grant)])
            .unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(
            fs::read_to_string(root.join("src/main.rs")).unwrap(),
            "fn main() {\n    println!(\"after\");\n}\n"
        );
        assert!(receipts[0].backup.exists());
        assert!(
            fs::read_to_string(&receipts[0].backup)
                .unwrap()
                .contains("before")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unified_patch_rejects_mismatched_context_and_path_traversal() {
        let root = root();
        fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();
        let tools = ToolContext::new(&root).unwrap();
        let mismatch = r#"--- a/main.rs
+++ b/main.rs
@@ -1,1 +1,1 @@
-fn missing() {}
+fn changed() {}
"#;
        assert!(tools.preview_unified_patch(mismatch).is_err());

        let traversal = r#"--- a/../outside.rs
+++ b/../outside.rs
@@ -1,1 +1,1 @@
-old
+new
"#;
        assert!(tools.preview_unified_patch(traversal).is_err());

        let unicode_prefix = r#"--- a/main.rs
+++ b/main.rs
@@ -1,1 +1,1 @@
éfn main() {}
+fn changed() {}
"#;
        assert!(tools.preview_unified_patch(unicode_prefix).is_err());

        let overflow = r#"--- a/main.rs
+++ b/main.rs
@@ -1,18446744073709551615 +1,1 @@
-fn main() {}
+fn changed() {}
"#;
        assert!(tools.preview_unified_patch(overflow).is_err());
        assert_eq!(
            fs::read_to_string(root.join("main.rs")).unwrap(),
            "fn main() {}\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn multi_file_patch_requires_all_approvals_before_writing() {
        let root = root();
        fs::write(root.join("a.txt"), "alpha\n").unwrap();
        fs::write(root.join("b.txt"), "bravo\n").unwrap();
        let diff = r#"--- a/a.txt
+++ b/a.txt
@@ -1 +1 @@
-alpha
+ALPHA
--- a/b.txt
+++ b/b.txt
@@ -1 +1 @@
-bravo
+BRAVO
"#;
        let tools = ToolContext::new(&root).unwrap();
        let preview = tools.preview_unified_patch(diff).unwrap();
        assert_eq!(preview.len(), 2);

        let partial = vec![(
            preview[0].path.clone(),
            tools.approve_file_write_after_confirmation(&preview[0].path),
        )];
        assert!(tools.apply_unified_patch(diff, partial).is_err());
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "alpha\n");
        assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "bravo\n");

        let approvals = preview
            .iter()
            .map(|file| {
                (
                    file.path.clone(),
                    tools.approve_file_write_after_confirmation(&file.path),
                )
            })
            .collect();
        let receipts = tools.apply_unified_patch(diff, approvals).unwrap();
        assert_eq!(receipts.len(), 2);
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "ALPHA\n");
        assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "BRAVO\n");
        assert!(receipts.iter().all(|receipt| receipt.backup.exists()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writes_need_approval_and_keep_a_backup() {
        let root = root();
        fs::write(root.join("main.rs"), "old").unwrap();
        let tools = ToolContext::new(&root).unwrap();
        assert!(tools.write_file("main.rs", "new", None).is_err());
        let grant = tools
            .policy()
            .grant_after_user_confirmation(ActionKind::WriteFile, "main.rs");
        let receipt = tools.write_file("main.rs", "new", Some(grant)).unwrap();
        assert_eq!(fs::read_to_string(root.join("main.rs")).unwrap(), "new");
        assert_eq!(fs::read_to_string(receipt.backup.unwrap()).unwrap(), "old");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn paths_cannot_escape_or_follow_symlinks() {
        let root = root();
        let outside = root
            .parent()
            .unwrap()
            .join(format!("wb-outside-{}", std::process::id()));
        fs::write(&outside, "outside").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("escape.txt")).unwrap();
        let tools = ToolContext::new(&root).unwrap();
        assert!(tools.read_file("../outside", 1024).is_err());
        #[cfg(unix)]
        assert!(tools.read_file("escape.txt", 1024).is_err());
        fs::remove_file(outside).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
