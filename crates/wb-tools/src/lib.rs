//! Bounded project file and process tools guarded by wb-safety.
//! This is not an OS sandbox: mutations and commands require approval, execute
//! directly (never through a shell), and enforce time/output limits.
#![forbid(unsafe_code)]
use anyhow::{Context, Result, bail, ensure};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wb_safety::{ActionKind, ApprovalGrant, PolicyDecision, PolicyEngine, redact_secrets};

const READ_LIMIT: u64 = 2 * 1024 * 1024;
const WRITE_LIMIT: usize = 2 * 1024 * 1024;
const OUTPUT_LIMIT: usize = 1024 * 1024;
const MAX_DIRECTORY_ENTRIES: usize = 20_000;
const MAX_PATCH_FILES: usize = 64;
const MAX_PATCH_TOTAL_BYTES: usize = 32 * 1024 * 1024;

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
    original_contents: String,
    expected_contents: String,
}

#[derive(Debug, Clone)]
struct PreparedPatch {
    path: PathBuf,
    original: String,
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
        ensure_directory_is_stable(&directory, self.project_root())?;
        let directory_entries = read_bounded_directory_entries(&directory, MAX_DIRECTORY_ENTRIES)?;
        let mut entries = Vec::new();
        for item in directory_entries {
            let file_type = item.file_type()?;
            if file_type.is_symlink() {
                continue;
            }
            let name = item.file_name();
            if wb_safety::is_sensitive_name(&name) {
                continue;
            }
            let metadata = fs::symlink_metadata(item.path()).ok();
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
        let text = read_regular_utf8_file(&path, max_bytes as usize)?;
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
        ensure_directory_is_stable(&directory, self.project_root())?;

        const MAX_SEARCH_FILES: usize = 10_000;
        const MAX_SEARCH_DEPTH: usize = 24;
        const MAX_SEARCH_FILE_BYTES: u64 = 2 * 1024 * 1024;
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
            ensure_directory_is_stable(&current, &root)?;
            let entries = read_bounded_directory_entries(&current, MAX_DIRECTORY_ENTRIES)?;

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
                let Ok(contents) =
                    read_regular_utf8_file(&safe_path, MAX_SEARCH_FILE_BYTES as usize)
                else {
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
        read_regular_utf8_file(&path, WRITE_LIMIT).context("patch file is not valid UTF-8 text")
    }

    /// Validate every hunk against the current files and return a content-free preview.
    pub fn preview_unified_patch(&self, patch: &str) -> Result<Vec<PatchPreview>> {
        let prepared = self.prepare_unified_patch(patch)?;
        Ok(preview_prepared_patches(prepared))
    }

    /// Preview only when every target file still matches the exact source snapshot.
    pub fn preview_unified_patch_against_snapshot(
        &self,
        patch: &str,
        fingerprints: &[(PathBuf, [u8; 32])],
    ) -> Result<Vec<PatchPreview>> {
        let prepared = self.prepare_unified_patch(patch)?;
        ensure_prepared_matches_snapshot(&prepared, fingerprints)?;
        Ok(preview_prepared_patches(prepared))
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
        self.apply_unified_patch_checked(patch, approvals, None)
    }

    /// Apply only when every target file still matches the model's source snapshot.
    pub fn apply_unified_patch_against_snapshot(
        &self,
        patch: &str,
        approvals: Vec<(PathBuf, ApprovalGrant)>,
        fingerprints: &[(PathBuf, [u8; 32])],
    ) -> Result<Vec<PatchReceipt>> {
        self.apply_unified_patch_checked(patch, approvals, Some(fingerprints))
    }

    fn apply_unified_patch_checked(
        &self,
        patch: &str,
        approvals: Vec<(PathBuf, ApprovalGrant)>,
        fingerprints: Option<&[(PathBuf, [u8; 32])]>,
    ) -> Result<Vec<PatchReceipt>> {
        let prepared = self.prepare_unified_patch(patch)?;
        if let Some(fingerprints) = fingerprints {
            ensure_prepared_matches_snapshot(&prepared, fingerprints)?;
        }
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
            match self.write_file_if_unchanged(&item.path, &item.contents, &item.original, grant) {
                Ok(receipt) => {
                    let Some(backup) = receipt.backup else {
                        let rollback_errors =
                            rollback_patch_receipts(&receipts, self.project_root());
                        if rollback_errors.is_empty() {
                            bail!(
                                "patch target {} was written without an original checkpoint; no automatic deletion was attempted",
                                receipt.path.display()
                            );
                        }
                        bail!(
                            "patch target {} was written without an original checkpoint; rollback errors: {}",
                            receipt.path.display(),
                            rollback_errors.join("; ")
                        );
                    };
                    receipts.push(PatchReceipt {
                        path: receipt.path,
                        backup,
                        additions: item.additions,
                        removals: item.removals,
                        original_contents: item.original,
                        expected_contents: item.contents,
                    });
                }
                Err(error) => {
                    let rollback_errors = rollback_patch_receipts(&receipts, self.project_root());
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
        ensure!(
            parsed.len() <= MAX_PATCH_FILES,
            "patch changes more than {MAX_PATCH_FILES} files"
        );
        let mut prepared = Vec::with_capacity(parsed.len());
        let mut total_bytes = 0usize;
        for file_patch in parsed {
            let target = self.policy.resolve_project_path(&file_patch.path, false)?;
            let original = read_regular_utf8_file(&target, WRITE_LIMIT)
                .with_context(|| format!("cannot safely read patch target {}", target.display()))?;
            let contents = apply_patch_hunks(&original, &file_patch.hunks)?;
            ensure!(contents.len() <= WRITE_LIMIT, "patched file exceeds 2 MiB");
            total_bytes = total_bytes
                .checked_add(original.len())
                .and_then(|total| total.checked_add(contents.len()))
                .context("aggregate patch size overflow")?;
            ensure!(
                total_bytes <= MAX_PATCH_TOTAL_BYTES,
                "aggregate original and patched contents exceed 32 MiB"
            );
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
                original,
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
        self.write_file_inner(relative, contents, None, approval)
    }

    fn write_file_if_unchanged(
        &self,
        relative: impl AsRef<Path>,
        contents: &str,
        expected_original: &str,
        approval: ApprovalGrant,
    ) -> Result<WriteReceipt> {
        self.write_file_inner(relative, contents, Some(expected_original), Some(approval))
    }

    fn write_file_inner(
        &self,
        relative: impl AsRef<Path>,
        contents: &str,
        expected_original: Option<&str>,
        approval: Option<ApprovalGrant>,
    ) -> Result<WriteReceipt> {
        ensure!(contents.len() <= WRITE_LIMIT, "write content exceeds 2 MiB");
        if let Some(expected) = expected_original {
            ensure!(
                expected.len() <= WRITE_LIMIT,
                "expected original content exceeds 2 MiB"
            );
        }
        let relative = relative.as_ref();
        let label = relative.to_string_lossy().into_owned();
        self.policy
            .authorize(ActionKind::WriteFile, &label, approval)?;
        let target = self.policy.resolve_project_path(relative, true)?;
        let parent = target.parent().context("target has no parent")?;
        ensure!(parent.is_dir(), "target parent is not a directory");
        let existing_metadata = match fs::symlink_metadata(&target) {
            Ok(meta) => {
                ensure!(
                    !meta.file_type().is_symlink(),
                    "refusing to replace symbolic link"
                );
                ensure!(meta.is_file(), "target exists and is not a regular file");
                Some(meta)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let existing = existing_metadata.is_some();
        let original_permissions = existing_metadata.map(|meta| meta.permissions());

        if let Some(expected) = expected_original {
            ensure!(existing, "patch target disappeared after it was prepared");
            let current = read_regular_utf8_file(&target, WRITE_LIMIT)?;
            ensure!(
                current == expected,
                "patch target changed concurrently; refusing to overwrite newer contents"
            );
        }
        ensure_parent_is_stable(parent, self.project_root())?;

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
        let write_result = file
            .write_all(contents.as_bytes())
            .and_then(|_| preserve_safe_file_permissions(&file, original_permissions.as_ref()))
            .and_then(|_| file.sync_all());
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temporary);
            return Err(error)
                .with_context(|| format!("cannot write temporary file {}", temporary.display()));
        }
        drop(file);

        if existing && let Err(error) = ensure_parent_is_stable(parent, self.project_root()) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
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

        if let (Some(expected), Some(checkpoint)) = (expected_original, backup.as_ref()) {
            let checkpoint_contents = match read_regular_utf8_file(checkpoint, WRITE_LIMIT) {
                Ok(contents) => contents,
                Err(error) => {
                    let _ = fs::remove_file(&temporary);
                    let recovery = restore_checkpoint_if_target_missing(
                        checkpoint,
                        &target,
                        self.project_root(),
                    );
                    return Err(error).context(format!(
                        "cannot verify original file after checkpoint; {recovery}"
                    ));
                }
            };
            if checkpoint_contents != expected {
                let _ = fs::remove_file(&temporary);
                let recovery =
                    restore_checkpoint_if_target_missing(checkpoint, &target, self.project_root());
                bail!(
                    "patch target changed during checkpoint; refusing to overwrite newer contents; {recovery}"
                );
            }
        }

        if let Err(error) = ensure_parent_is_stable(parent, self.project_root()) {
            let _ = fs::remove_file(&temporary);
            return Err(error).context(format!(
                "target parent changed after checkpoint; recover the original from {}",
                backup.as_ref().map_or_else(
                    || "(no checkpoint)".to_owned(),
                    |path| path.display().to_string()
                )
            ));
        }
        match fs::symlink_metadata(&target) {
            Ok(_) => {
                let _ = fs::remove_file(&temporary);
                bail!(
                    "target reappeared during patch; refusing to overwrite it; original remains at checkpoint {}",
                    backup.as_ref().map_or_else(
                        || "(no checkpoint)".to_owned(),
                        |path| path.display().to_string()
                    )
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                let _ = fs::remove_file(&temporary);
                return Err(error).context("cannot verify target path before final replacement");
            }
        }

        if let Err(error) = fs::rename(&temporary, &target) {
            let recovery = match &backup {
                Some(path) => {
                    restore_checkpoint_if_target_missing(path, &target, self.project_root())
                }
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
        ensure_parent_is_stable(&checkpoint_dir, self.project_root())?;
        let backup =
            checkpoint_dir.join(format!("{file_name}.{}.{}.bak", std::process::id(), nonce));
        match fs::symlink_metadata(&backup) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => bail!(
                "checkpoint destination already exists: {}",
                backup.display()
            ),
            Err(error) => return Err(error.into()),
        }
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

fn preserve_safe_file_permissions(
    file: &std::fs::File,
    original: Option<&fs::Permissions>,
) -> std::io::Result<()> {
    let Some(original) = original else {
        return Ok(());
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(original.mode() & 0o777))
    }
    #[cfg(not(unix))]
    {
        file.set_permissions(original.clone())
    }
}

fn preview_prepared_patches(prepared: Vec<PreparedPatch>) -> Vec<PatchPreview> {
    prepared
        .into_iter()
        .map(|item| PatchPreview {
            path: item.path,
            additions: item.additions,
            removals: item.removals,
        })
        .collect()
}

fn ensure_prepared_matches_snapshot(
    prepared: &[PreparedPatch],
    fingerprints: &[(PathBuf, [u8; 32])],
) -> Result<()> {
    for item in prepared {
        let mut matches = fingerprints
            .iter()
            .filter(|(path, _)| path == &item.path);
        let expected = matches
            .next()
            .map(|(_, digest)| digest)
            .with_context(|| {
                format!(
                    "{} was not present in the model source snapshot",
                    item.path.display()
                )
            })?;
        ensure!(
            matches.next().is_none(),
            "snapshot contains duplicate fingerprints for {}",
            item.path.display()
        );
        let actual = wb_safety::sha256_digest(item.original.as_bytes());
        ensure!(
            actual == *expected,
            "{} changed after the model source snapshot was created",
            item.path.display()
        );
    }
    Ok(())
}

fn read_bounded_directory_entries(
    directory: &Path,
    max_entries: usize,
) -> Result<Vec<fs::DirEntry>> {
    ensure!(max_entries > 0, "directory entry limit must be positive");
    let mut entries = Vec::new();
    for entry in
        fs::read_dir(directory).with_context(|| format!("cannot list {}", directory.display()))?
    {
        ensure!(
            entries.len() < max_entries,
            "directory {} exceeds the {max_entries}-entry limit",
            directory.display()
        );
        entries.push(entry?);
    }
    entries.sort_by_key(|entry| entry.file_name());
    Ok(entries)
}

fn ensure_directory_is_stable(directory: &Path, project_root: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(directory)
        .with_context(|| format!("cannot inspect directory {}", directory.display()))?;
    ensure!(
        !metadata.file_type().is_symlink() && metadata.is_dir(),
        "{} is not a real directory",
        directory.display()
    );
    let canonical = directory
        .canonicalize()
        .with_context(|| format!("cannot resolve directory {}", directory.display()))?;
    ensure!(
        canonical == directory && canonical.starts_with(project_root),
        "directory changed or escaped the canonical project root"
    );
    Ok(())
}

fn read_regular_utf8_file(path: &Path, max_bytes: usize) -> Result<String> {
    let bytes = wb_safety::read_regular_file_bounded(path, max_bytes as u64)?;
    ensure!(
        !bytes.contains(&0),
        "{} contains binary NUL bytes",
        path.display()
    );
    String::from_utf8(bytes).with_context(|| format!("{} is not UTF-8 text", path.display()))
}

fn ensure_parent_is_stable(parent: &Path, project_root: &Path) -> Result<()> {
    let canonical_parent = parent
        .canonicalize()
        .with_context(|| format!("cannot resolve target parent {}", parent.display()))?;
    ensure!(
        canonical_parent == parent && canonical_parent.starts_with(project_root),
        "target parent changed or escaped the canonical project root"
    );
    Ok(())
}

fn restore_checkpoint_if_target_missing(
    backup: &Path,
    target: &Path,
    project_root: &Path,
) -> String {
    let Some(parent) = target.parent() else {
        return format!(
            "target has no parent; original remains at checkpoint {}",
            backup.display()
        );
    };
    if let Err(error) = ensure_parent_is_stable(parent, project_root) {
        return format!(
            "target parent is no longer trusted ({error:#}); original remains at checkpoint {}",
            backup.display()
        );
    }
    let Some(backup_parent) = backup.parent() else {
        return format!(
            "checkpoint has no parent; original remains at {}",
            backup.display()
        );
    };
    if let Err(error) = ensure_parent_is_stable(backup_parent, project_root) {
        return format!(
            "checkpoint directory is no longer trusted ({error:#}); original remains at {}",
            backup.display()
        );
    }

    match fs::symlink_metadata(target) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Err(parent_error) = ensure_parent_is_stable(backup_parent, project_root) {
                return format!(
                    "checkpoint directory changed before restore ({parent_error:#}); original remains at {}",
                    backup.display()
                );
            }
            match fs::rename(backup, target) {
                Ok(()) => "the checkpoint was restored to the original path".to_owned(),
                Err(restore_error) => format!(
                    "RESTORE FAILED ({restore_error}); original remains at checkpoint {}",
                    backup.display()
                ),
            }
        }
        Ok(_) => format!(
            "target now exists; original remains at checkpoint {}",
            backup.display()
        ),
        Err(error) => format!(
            "cannot inspect target ({error}); original remains at checkpoint {}",
            backup.display()
        ),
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
                    _ => bail!("unsupported unified diff line prefix {:?}", prefix),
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
        ensure!(
            files.len() < MAX_PATCH_FILES,
            "patch changes more than {MAX_PATCH_FILES} files"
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

fn rollback_patch_receipts(receipts: &[PatchReceipt], project_root: &Path) -> Vec<String> {
    let mut errors = Vec::new();
    for receipt in receipts.iter().rev() {
        let Some(parent) = receipt.path.parent() else {
            errors.push(format!(
                "{} has no parent; checkpoint preserved",
                receipt.path.display()
            ));
            continue;
        };
        if let Err(error) = ensure_parent_is_stable(parent, project_root) {
            errors.push(format!(
                "cannot safely roll back {} ({error:#}); checkpoint preserved at {}",
                receipt.path.display(),
                receipt.backup.display()
            ));
            continue;
        }
        match fs::symlink_metadata(&receipt.path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    errors.push(format!(
                        "refusing to replace changed/non-regular {} during rollback; checkpoint preserved at {}",
                        receipt.path.display(),
                        receipt.backup.display()
                    ));
                    continue;
                }
                match read_regular_utf8_file(&receipt.backup, WRITE_LIMIT) {
                    Ok(original) if original == receipt.original_contents => {}
                    Ok(_) => {
                        errors.push(format!(
                            "checkpoint for {} changed unexpectedly; refusing rollback and preserving both paths",
                            receipt.path.display()
                        ));
                        continue;
                    }
                    Err(error) => {
                        errors.push(format!(
                            "cannot verify checkpoint for {}: {error:#}; preserving both paths",
                            receipt.path.display()
                        ));
                        continue;
                    }
                }
                match read_regular_utf8_file(&receipt.path, WRITE_LIMIT) {
                    Ok(current) if current == receipt.expected_contents => {}
                    Ok(_) => {
                        errors.push(format!(
                            "{} changed after WB Code wrote it; checkpoint preserved at {}",
                            receipt.path.display(),
                            receipt.backup.display()
                        ));
                        continue;
                    }
                    Err(error) => {
                        errors.push(format!(
                            "cannot verify {} before rollback: {error:#}; checkpoint preserved at {}",
                            receipt.path.display(),
                            receipt.backup.display()
                        ));
                        continue;
                    }
                }
                if let Err(error) = fs::remove_file(&receipt.path) {
                    errors.push(format!("cannot remove {}: {error}", receipt.path.display()));
                    continue;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                errors.push(format!(
                    "cannot inspect {}: {error}",
                    receipt.path.display()
                ));
                continue;
            }
        }

        let Some(backup_parent) = receipt.backup.parent() else {
            errors.push(format!(
                "checkpoint {} has no parent; it was preserved",
                receipt.backup.display()
            ));
            continue;
        };
        if let Err(error) = ensure_parent_is_stable(backup_parent, project_root) {
            errors.push(format!(
                "checkpoint directory changed before rollback ({error:#}); checkpoint preserved at {}",
                receipt.backup.display()
            ));
            continue;
        }
        if let Err(error) = ensure_parent_is_stable(parent, project_root) {
            errors.push(format!(
                "target directory changed before rollback ({error:#}); checkpoint preserved at {}",
                receipt.backup.display()
            ));
            continue;
        }
        if let Err(error) = fs::rename(&receipt.backup, &receipt.path) {
            errors.push(format!(
                "cannot restore {} from {}: {error}; checkpoint remains at {}",
                receipt.path.display(),
                receipt.backup.display(),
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
    fn agent_patch_rejects_stale_whole_file_even_when_hunk_context_still_matches() {
        let root = root();
        let original = "fn main() {\n    println!(\"before\");\n}\n";
        let changed = "fn main() {\n    println!(\"before\");\n}\n// external edit\n";
        fs::write(root.join("main.rs"), changed).unwrap();
        let tools = ToolContext::new(&root).unwrap();
        let patch = r#"--- a/main.rs
+++ b/main.rs
@@ -2 +2 @@
-    println!("before");
+    println!("after");
"#;
        let fingerprints = vec![(
            PathBuf::from("main.rs"),
            wb_safety::sha256_digest(original.as_bytes()),
        )];

        // Context-only matching passes, but a full-file fingerprint rejects
        // a concurrent edit outside the patch hunk.
        assert!(tools.preview_unified_patch(patch).is_ok());
        assert!(
            tools
                .preview_unified_patch_against_snapshot(patch, &fingerprints)
                .is_err()
        );
        let grant = tools.approve_file_write_after_confirmation("main.rs");
        assert!(
            tools
                .apply_unified_patch_against_snapshot(
                    patch,
                    vec![(PathBuf::from("main.rs"), grant)],
                    &fingerprints,
                )
                .is_err()
        );
        assert_eq!(fs::read_to_string(root.join("main.rs")).unwrap(), changed);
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
    fn conditional_patch_write_refuses_concurrent_modification() {
        let root = root();
        fs::write(root.join("main.rs"), "original\\n").unwrap();
        let tools = ToolContext::new(&root).unwrap();
        let grant = tools.approve_file_write_after_confirmation("main.rs");
        fs::write(root.join("main.rs"), "newer editor contents\\n").unwrap();

        let result = tools.write_file_if_unchanged("main.rs", "patched\\n", "original\\n", grant);
        assert!(result.is_err());
        assert_eq!(
            fs::read_to_string(root.join("main.rs")).unwrap(),
            "newer editor contents\\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn write_preserves_existing_unix_permission_bits() {
        use std::os::unix::fs::PermissionsExt;

        let root = root();
        fs::write(root.join("script.sh"), "#!/bin/sh\\necho old\\n").unwrap();
        fs::set_permissions(root.join("script.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        let tools = ToolContext::new(&root).unwrap();
        let grant = tools.approve_file_write_after_confirmation("script.sh");
        tools
            .write_file("script.sh", "#!/bin/sh\\necho new\\n", Some(grant))
            .unwrap();
        let mode = fs::metadata(root.join("script.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn replacing_file_does_not_preserve_setuid_or_setgid_bits() {
        use std::os::unix::fs::PermissionsExt;

        let root = root();
        let path = root.join("privileged.sh");
        fs::write(&path, "#!/bin/sh\\necho old\\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o6755)).unwrap();

        let tools = ToolContext::new(&root).unwrap();
        let grant = tools.approve_file_write_after_confirmation("privileged.sh");
        tools
            .write_file("privileged.sh", "#!/bin/sh\\necho new\\n", Some(grant))
            .unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o755);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rollback_refuses_to_overwrite_concurrent_editor_changes() {
        let root = root();
        let target = root.join("main.rs");
        let backup = root.join("original.bak");
        fs::write(&target, "edited by another process\\n").unwrap();
        fs::write(&backup, "before WB Code\\n").unwrap();
        let receipt = PatchReceipt {
            path: target.clone(),
            backup: backup.clone(),
            additions: 1,
            removals: 1,
            original_contents: "before WB Code\\n".to_owned(),
            expected_contents: "written by WB Code\\n".to_owned(),
        };

        let errors = rollback_patch_receipts(&[receipt], &root);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("changed after WB Code wrote it"));
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "edited by another process\\n"
        );
        assert_eq!(fs::read_to_string(&backup).unwrap(), "before WB Code\\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rollback_refuses_to_restore_a_modified_checkpoint() {
        let root = root();
        let target = root.join("main.rs");
        let backup = root.join("original.bak");
        fs::write(&target, "written by WB Code\\n").unwrap();
        fs::write(&backup, "tampered checkpoint\\n").unwrap();
        let receipt = PatchReceipt {
            path: target.clone(),
            backup: backup.clone(),
            additions: 1,
            removals: 1,
            original_contents: "before WB Code\\n".to_owned(),
            expected_contents: "written by WB Code\\n".to_owned(),
        };

        let errors = rollback_patch_receipts(&[receipt], &root);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("checkpoint"));
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "written by WB Code\\n"
        );
        assert_eq!(
            fs::read_to_string(&backup).unwrap(),
            "tampered checkpoint\\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rollback_restores_checkpoint_when_patched_contents_are_unchanged() {
        let root = root();
        let target = root.join("main.rs");
        let backup = root.join("original.bak");
        fs::write(&target, "written by WB Code\\n").unwrap();
        fs::write(&backup, "before WB Code\\n").unwrap();
        let receipt = PatchReceipt {
            path: target.clone(),
            backup: backup.clone(),
            additions: 1,
            removals: 1,
            original_contents: "before WB Code\\n".to_owned(),
            expected_contents: "written by WB Code\\n".to_owned(),
        };

        assert!(rollback_patch_receipts(&[receipt], &root).is_empty());
        assert_eq!(fs::read_to_string(&target).unwrap(), "before WB Code\\n");
        assert!(!backup.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unified_patch_rejects_more_than_the_file_limit() {
        let root = root();
        let tools = ToolContext::new(&root).unwrap();
        let mut patch = String::new();
        for index in 0..=MAX_PATCH_FILES {
            let name = format!("file-{index}.txt");
            fs::write(root.join(&name), "old\n").unwrap();
            patch.push_str(&format!(
                "--- a/{name}\n+++ b/{name}\n@@ -1 +1 @@\n-old\n+new\n"
            ));
        }
        assert!(tools.preview_unified_patch(&patch).is_err());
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
    fn bounded_directory_reader_stops_at_the_entry_limit() {
        let root = root();
        fs::write(root.join("a.rs"), "a").unwrap();
        fs::write(root.join("b.rs"), "b").unwrap();
        let entries = read_bounded_directory_entries(&root, 2).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(read_bounded_directory_entries(&root, 1).is_err());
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
