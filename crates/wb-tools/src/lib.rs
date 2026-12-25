//! Safe, project-scoped text-file tools for WB Code.
//!
//! This crate never loads a model or executes shell commands. File changes are
//! explicit, previewable operations guarded by the exact previous file state.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use anyhow::{Context, Result, bail, ensure};

/// Default maximum size accepted for a single UTF-8 text file.
pub const DEFAULT_MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_PLAN_PATCHES_PER_FILE: usize = 32;
const MAX_PATCH_TEXT_BYTES: usize = 16 * 1024;

/// Returns true for paths that may contain credentials, private keys, or environment secrets.
pub fn is_protected_path(path: &Path) -> bool {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .any(|component| {
            let name = component.to_ascii_lowercase();
            name == ".git"
                || name == "secrets"
                || name == "credentials"
                || name == ".ssh"
                || name == ".aws"
                || name == ".azure"
                || name == ".kube"
                || name == ".gnupg"
                || name == ".netrc"
                || name == ".npmrc"
                || name == ".pypirc"
                || name == "id_rsa"
                || name == "id_ed25519"
                || name == "id_ecdsa"
                || name == "id_dsa"
                || name == "authorized_keys"
                || name == "credentials.json"
                || name == "secrets.json"
                || name == "service-account.json"
                || name == "service-account-key.json"
                || name == ".env"
                || name.starts_with(".env.")
                || [
                    ".pem",
                    ".key",
                    ".p12",
                    ".pfx",
                    ".jks",
                    ".keystore",
                    ".der",
                    ".crt",
                    ".cer",
                ]
                .iter()
                .any(|suffix| name.ends_with(suffix))
        })
}
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// A canonical project root that constrains file operations.
#[derive(Debug, Clone)]
pub struct Workspace {
    root: PathBuf,
    max_file_bytes: usize,
}

/// Required file state before an edit may be applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedFileState {
    /// The target must not exist.
    Missing,
    /// The target must contain exactly these UTF-8 bytes.
    Exact(String),
}

/// A complete, explicit text-file edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEdit {
    /// Workspace-relative path.
    pub path: PathBuf,
    /// File state observed when the change was planned.
    pub expected: ExpectedFileState,
    /// Complete replacement content.
    pub replacement: String,
    /// Origin of the approved operation, used for a truthful preview label.
    pub operation: EditOperation,
}

impl FileEdit {
    /// Plan a new file that must not already exist.
    pub fn create(path: impl Into<PathBuf>, contents: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            expected: ExpectedFileState::Missing,
            replacement: contents.into(),
            operation: EditOperation::Create,
        }
    }

    /// Plan replacement only while the current content still matches exactly.
    pub fn replace(
        path: impl Into<PathBuf>,
        expected: impl Into<String>,
        replacement: impl Into<String>,
    ) -> Self {
        Self {
            path: path.into(),
            expected: ExpectedFileState::Exact(expected.into()),
            replacement: replacement.into(),
            operation: EditOperation::Replace,
        }
    }

    /// Plan a minimal text patch guarded by the complete previous file contents.
    pub fn patch(
        path: impl Into<PathBuf>,
        expected: impl Into<String>,
        replacement: impl Into<String>,
    ) -> Self {
        Self {
            path: path.into(),
            expected: ExpectedFileState::Exact(expected.into()),
            replacement: replacement.into(),
            operation: EditOperation::Patch,
        }
    }
}

/// Text file contents read from a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSnapshot {
    pub path: PathBuf,
    pub content: String,
    pub size_bytes: usize,
    /// Source excerpt actually shown to the model; absent for direct workspace reads.
    pub visible_content: Option<String>,
}

/// Non-mutating summary of a proposed edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditPreview {
    pub path: PathBuf,
    pub operation: EditOperation,
    pub before_bytes: usize,
    pub after_bytes: usize,
    pub changed: bool,
}

/// Whether an edit creates or replaces a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditOperation {
    Create,
    Replace,
    Patch,
}

/// Result of applying a revalidated edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedEdit {
    pub preview: EditPreview,
    pub written: bool,
}

/// Maximum number of files accepted in one model-proposed edit plan.
pub const MAX_PLAN_EDITS: usize = 12;
/// Maximum aggregate UTF-8 content carried by one edit plan.
pub const MAX_PLAN_BYTES: usize = 512 * 1024;

/// A strict, versioned JSON plan proposed by the single configured model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditPlan {
    pub version: u32,
    pub summary: String,
    pub edits: Vec<PlannedFileEdit>,
}

/// One complete create/replace operation in an edit plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedFileEdit {
    /// Workspace-relative path using forward slashes.
    pub path: String,
    pub operation: EditOperation,
    /// Exact previous content for full replacements; omitted for patches/creates.
    #[serde(default)]
    pub expected: Option<String>,
    /// Complete replacement or new-file content; omitted for patches.
    #[serde(default)]
    pub content: Option<String>,
    /// Minimal anchored changes for an existing file.
    #[serde(default)]
    pub patches: Vec<TextPatch>,
}

/// A literal, unique source fragment and its replacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextPatch {
    pub match_text: String,
    pub replacement: String,
}

impl EditPlan {
    /// Parse a model response containing one JSON object, optionally fenced.
    pub fn parse_response(response: &str) -> Result<Self> {
        let json = extract_json_object(response)?;
        let plan: Self = serde_json::from_str(json).context("model edit plan is not valid JSON")?;
        plan.validate()?;
        Ok(plan)
    }

    /// Validate plan version, paths, uniqueness, and content budgets.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "unsupported edit plan version: {}",
            self.version
        );
        ensure!(
            !self.summary.trim().is_empty() && self.summary.chars().count() <= 500,
            "edit plan summary must contain 1 to 500 characters"
        );
        ensure!(
            self.edits.len() <= MAX_PLAN_EDITS,
            "edit plan exceeds the maximum of {} files",
            MAX_PLAN_EDITS
        );

        let mut paths = HashSet::with_capacity(self.edits.len());
        let mut total_bytes = self.summary.len();
        for edit in &self.edits {
            ensure!(!edit.path.trim().is_empty(), "edit path cannot be empty");
            ensure!(
                edit.path.len() <= 512 && !edit.path.contains('\\') && !edit.path.contains('\0'),
                "edit path must be a relative UTF-8 path using forward slashes"
            );
            let components = Path::new(&edit.path).components().collect::<Vec<_>>();
            ensure!(
                !components.is_empty()
                    && components
                        .iter()
                        .all(|part| matches!(part, Component::Normal(_))),
                "edit path must not be absolute or contain traversal components: {}",
                edit.path
            );
            let normalized = components
                .iter()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            ensure!(
                paths.insert(normalized),
                "edit plan contains a duplicate path: {}",
                edit.path
            );
            ensure!(
                !is_protected_path(Path::new(&edit.path)),
                "edit plan targets a protected secret/credential path: {}",
                edit.path
            );

            match edit.operation {
                EditOperation::Create => {
                    ensure!(
                        edit.expected.is_none(),
                        "create must omit expected content: {}",
                        edit.path
                    );
                    ensure!(
                        edit.patches.is_empty(),
                        "create must not contain patches: {}",
                        edit.path
                    );
                    let content = edit
                        .content
                        .as_ref()
                        .context("create must include content")?;
                    validate_plan_content(&edit.path, content)?;
                    total_bytes = total_bytes.saturating_add(content.len());
                }
                EditOperation::Replace => {
                    ensure!(
                        edit.patches.is_empty(),
                        "replace must not contain patches: {}",
                        edit.path
                    );
                    let expected = edit
                        .expected
                        .as_ref()
                        .context("replace requires expected content")?;
                    let content = edit
                        .content
                        .as_ref()
                        .context("replace requires new content")?;
                    validate_plan_content(&edit.path, expected)?;
                    validate_plan_content(&edit.path, content)?;
                    total_bytes = total_bytes
                        .saturating_add(expected.len())
                        .saturating_add(content.len());
                }
                EditOperation::Patch => {
                    ensure!(
                        edit.expected.is_none(),
                        "patch must omit model-copied expected content: {}",
                        edit.path
                    );
                    ensure!(
                        edit.content.is_none(),
                        "patch must omit full replacement content: {}",
                        edit.path
                    );
                    ensure!(
                        !edit.patches.is_empty() && edit.patches.len() <= MAX_PLAN_PATCHES_PER_FILE,
                        "patch operation must contain 1 to {} text patches: {}",
                        MAX_PLAN_PATCHES_PER_FILE,
                        edit.path
                    );
                    for patch in &edit.patches {
                        ensure!(
                            !patch.match_text.is_empty(),
                            "patch anchor cannot be empty: {}",
                            edit.path
                        );
                        ensure!(
                            patch.match_text.len() <= MAX_PATCH_TEXT_BYTES
                                && patch.replacement.len() <= MAX_PATCH_TEXT_BYTES,
                            "patch fragments exceed the per-fragment size limit: {}",
                            edit.path
                        );
                        validate_plan_content(&edit.path, &patch.match_text)?;
                        validate_plan_content(&edit.path, &patch.replacement)?;
                        total_bytes = total_bytes
                            .saturating_add(patch.match_text.len())
                            .saturating_add(patch.replacement.len());
                    }
                }
            }
            ensure!(
                total_bytes <= MAX_PLAN_BYTES,
                "edit plan exceeds the aggregate content limit of {} bytes",
                MAX_PLAN_BYTES
            );
        }
        Ok(())
    }

    /// Convert a validated plan into exact-state-guarded workspace operations.
    ///
    /// Patch anchors must be present in the exact excerpt shown to the model and
    /// unique in the complete captured file. The original full content becomes
    /// the write-time precondition without asking the model to echo the file.
    pub fn to_file_edits(&self, file_snapshots: &[FileSnapshot]) -> Result<Vec<FileEdit>> {
        self.validate()?;
        self.edits
            .iter()
            .map(|edit| {
                let path = PathBuf::from(&edit.path);
                match edit.operation {
                    EditOperation::Create => {
                        let content = edit
                            .content
                            .as_ref()
                            .context("create must include content")?;
                        Ok(FileEdit::create(path, content.clone()))
                    }
                    EditOperation::Replace => {
                        let expected = edit
                            .expected
                            .as_ref()
                            .context("replace requires expected content")?;
                        let content = edit
                            .content
                            .as_ref()
                            .context("replace requires new content")?;
                        Ok(FileEdit::replace(path, expected.clone(), content.clone()))
                    }
                    EditOperation::Patch => {
                        let snapshot = file_snapshots
                            .iter()
                            .find(|snapshot| snapshot.path == path)
                            .with_context(|| {
                                format!(
                                    "patch target is not in the captured workspace snapshot: {}",
                                    edit.path
                                )
                            })?;
                        let visible = snapshot
                            .visible_content
                            .as_deref()
                            .context("patch target has no model-visible source excerpt")?;
                        let mut replacement = snapshot.content.clone();
                        for patch in &edit.patches {
                            ensure!(
                                visible.contains(&patch.match_text),
                                "patch anchor is not present in the visible source excerpt: {}",
                                edit.path
                            );
                            apply_unique_patch(&mut replacement, patch, &edit.path)?;
                        }
                        ensure!(
                            replacement.len() <= DEFAULT_MAX_FILE_BYTES,
                            "patched file exceeds the per-file limit: {}",
                            edit.path
                        );
                        Ok(FileEdit::patch(path, snapshot.content.clone(), replacement))
                    }
                }
            })
            .collect()
    }
}

/// A file edit that passed workspace path and precondition checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedEdit {
    pub edit: FileEdit,
    pub preview: EditPreview,
}

fn validate_plan_content(path: &str, content: &str) -> Result<()> {
    ensure!(
        !content.as_bytes().contains(&0),
        "binary/NUL content is not accepted: {}",
        path
    );
    ensure!(
        content.len() <= DEFAULT_MAX_FILE_BYTES,
        "file content exceeds the per-file limit of {} bytes: {}",
        DEFAULT_MAX_FILE_BYTES,
        path
    );
    Ok(())
}

fn apply_unique_patch(content: &mut String, patch: &TextPatch, path: &str) -> Result<()> {
    let start = content
        .find(&patch.match_text)
        .with_context(|| format!("patch anchor was not found in {}", path))?;
    let first_char_len = content[start..]
        .chars()
        .next()
        .context("patch anchor unexpectedly points to the end of the file")?
        .len_utf8();
    let next_boundary = start + first_char_len;
    ensure!(
        !content[next_boundary..].contains(&patch.match_text),
        "patch anchor is ambiguous (must occur exactly once): {}",
        path
    );
    content.replace_range(start..start + patch.match_text.len(), &patch.replacement);
    Ok(())
}

fn extract_json_object(response: &str) -> Result<&str> {
    let candidate = response.trim();
    let bytes = candidate.as_bytes();
    let start = bytes
        .iter()
        .position(|byte| *byte == b'{')
        .context("model response does not contain a JSON object")?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    for (index, byte) in bytes.iter().enumerate().skip(start) {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }

        match *byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Ok(&candidate[start..=index]);
                }
            }
            _ => {}
        }
    }

    bail!("model response contains an incomplete JSON object")
}

impl Workspace {
    /// Open and canonicalize an existing project directory.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let requested_root = root.as_ref();
        let root = requested_root.canonicalize().with_context(|| {
            format!(
                "cannot resolve workspace root: {}",
                requested_root.display()
            )
        })?;
        ensure!(root.is_dir(), "workspace root is not a directory");
        ensure!(
            !is_protected_path(&root),
            "workspace root is inside a protected secret/credential path"
        );
        Ok(Self {
            root,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        })
    }

    /// Change the per-file byte limit. A zero limit is invalid.
    pub fn with_max_file_bytes(mut self, max_file_bytes: usize) -> Result<Self> {
        ensure!(
            max_file_bytes > 0,
            "maximum file size must be greater than zero"
        );
        self.max_file_bytes = max_file_bytes;
        Ok(self)
    }

    /// Return the canonical workspace root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Validate every path and precondition before asking the user to approve.
    pub fn preview_plan(
        &self,
        plan: &EditPlan,
        file_snapshots: &[FileSnapshot],
    ) -> Result<Vec<PreparedEdit>> {
        let edits = plan.to_file_edits(file_snapshots)?;
        let mut prepared = Vec::with_capacity(edits.len());
        for edit in edits {
            let preview = self.preview_edit(&edit)?;
            prepared.push(PreparedEdit { edit, preview });
        }
        Ok(prepared)
    }

    /// Re-check the original content and apply one previously previewed edit.
    pub fn apply_prepared_edit(&self, prepared: &PreparedEdit) -> Result<AppliedEdit> {
        self.apply_edit(&prepared.edit)
    }

    /// Read a bounded UTF-8 file without intentionally following symlinks.
    pub fn read_text(&self, relative_path: impl AsRef<Path>) -> Result<FileSnapshot> {
        let path = relative_path.as_ref();
        let target = self.resolve_target(path)?;
        let Some((content, _)) = self.read_current(&target)? else {
            bail!("workspace file does not exist: {}", path.display());
        };
        Ok(FileSnapshot {
            path: path.to_path_buf(),
            size_bytes: content.len(),
            content,
            visible_content: None,
        })
    }

    /// Check an edit and return a preview without changing the filesystem.
    pub fn preview_edit(&self, edit: &FileEdit) -> Result<EditPreview> {
        self.validate_replacement(&edit.replacement)?;
        let target = self.resolve_target(&edit.path)?;
        self.preview_at(edit, &target)
    }

    /// Apply one explicit edit after checking its exact precondition again.
    ///
    /// Output is staged and synced in the destination directory. New files are
    /// installed with a no-overwrite hard link. Existing files are replaced by
    /// rename. This is not a hardened sandbox against a hostile process racing
    /// filesystem changes; callers should avoid concurrent external writers.
    pub fn apply_edit(&self, edit: &FileEdit) -> Result<AppliedEdit> {
        self.validate_replacement(&edit.replacement)?;
        let target = self.resolve_target(&edit.path)?;
        let preview = self.preview_at(edit, &target)?;
        if !preview.changed {
            return Ok(AppliedEdit {
                preview,
                written: false,
            });
        }

        // Re-read immediately before staging; stale plans are rejected.
        let current = self.read_current(&target)?;
        self.check_expected_state(edit, current.as_ref().map(|(text, _)| text.as_str()))?;
        let permissions = current.map(|(_, permissions)| permissions);
        let temporary = self.stage_file(&target, edit.replacement.as_bytes(), permissions)?;

        let result = match &edit.expected {
            ExpectedFileState::Missing => {
                // hard_link fails atomically if another process created target.
                let result = fs::hard_link(&temporary, &target).with_context(|| {
                    format!(
                        "cannot create file without overwriting: {}",
                        edit.path.display()
                    )
                });
                let _ = fs::remove_file(&temporary);
                result
            }
            ExpectedFileState::Exact(_) => self.replace_existing(&temporary, &target, &edit.path),
        };

        if let Err(error) = result {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }

        Ok(AppliedEdit {
            preview,
            written: true,
        })
    }

    fn preview_at(&self, edit: &FileEdit, target: &Path) -> Result<EditPreview> {
        let current = self.read_current(target)?;
        self.check_expected_state(edit, current.as_ref().map(|(text, _)| text.as_str()))?;
        let (operation, before_bytes, changed) = match current {
            Some((content, _)) => (edit.operation, content.len(), content != edit.replacement),
            None => (EditOperation::Create, 0, true),
        };
        Ok(EditPreview {
            path: edit.path.clone(),
            operation,
            before_bytes,
            after_bytes: edit.replacement.len(),
            changed,
        })
    }

    fn check_expected_state(&self, edit: &FileEdit, current: Option<&str>) -> Result<()> {
        match (&edit.expected, current) {
            (ExpectedFileState::Missing, None) => Ok(()),
            (ExpectedFileState::Exact(expected), Some(actual)) if expected == actual => Ok(()),
            (ExpectedFileState::Missing, Some(_)) => {
                bail!(
                    "edit conflict: target already exists: {}",
                    edit.path.display()
                );
            }
            (ExpectedFileState::Exact(_), None) => {
                bail!(
                    "edit conflict: target no longer exists: {}",
                    edit.path.display()
                );
            }
            (ExpectedFileState::Exact(_), Some(_)) => {
                bail!(
                    "edit conflict: file changed since planning: {}",
                    edit.path.display()
                );
            }
        }
    }

    fn validate_replacement(&self, content: &str) -> Result<()> {
        ensure!(
            content.len() <= self.max_file_bytes,
            "replacement exceeds the per-file limit of {} bytes",
            self.max_file_bytes
        );
        ensure!(
            !content.as_bytes().contains(&0),
            "binary content is not accepted as text"
        );
        Ok(())
    }

    fn resolve_target(&self, relative_path: &Path) -> Result<PathBuf> {
        ensure!(
            !relative_path.as_os_str().is_empty(),
            "workspace-relative path is empty"
        );
        ensure!(
            !is_protected_path(relative_path),
            "access to environment secrets, credentials, or private keys is blocked"
        );
        let components = relative_path.components().collect::<Vec<_>>();
        ensure!(!components.is_empty(), "workspace-relative path is empty");
        ensure!(
            components
                .iter()
                .all(|part| matches!(part, Component::Normal(_))),
            "absolute paths and parent/current-directory traversal are not allowed"
        );

        for part in &components {
            ensure!(
                !part
                    .as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(".git"),
                "access to .git is blocked"
            );
        }

        let mut parent = self.root.clone();
        for part in components.iter().take(components.len() - 1) {
            parent.push(part.as_os_str());
            let metadata = fs::symlink_metadata(&parent).with_context(|| {
                format!("workspace parent does not exist: {}", parent.display())
            })?;
            ensure!(
                !metadata.file_type().is_symlink(),
                "symbolic-link directories are not allowed"
            );
            ensure!(
                metadata.is_dir(),
                "workspace path component is not a directory: {}",
                parent.display()
            );
        }

        let file_name = match components.last() {
            Some(Component::Normal(name)) => name,
            _ => bail!("workspace path must end with a file name"),
        };
        let target = parent.join(file_name);
        match fs::symlink_metadata(&target) {
            Ok(metadata) => {
                ensure!(
                    !metadata.file_type().is_symlink(),
                    "symbolic-link files are not allowed"
                );
                ensure!(
                    metadata.is_file(),
                    "workspace target is not a regular file: {}",
                    relative_path.display()
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("cannot inspect {}", target.display()));
            }
        }

        let canonical_parent = parent
            .canonicalize()
            .with_context(|| format!("cannot resolve workspace parent: {}", parent.display()))?;
        ensure!(
            canonical_parent.starts_with(&self.root),
            "workspace path escapes the selected project directory"
        );
        Ok(canonical_parent.join(file_name))
    }

    fn read_current(&self, target: &Path) -> Result<Option<(String, Permissions)>> {
        let metadata = match fs::symlink_metadata(target) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot inspect {}", target.display()));
            }
        };
        ensure!(
            !metadata.file_type().is_symlink(),
            "symbolic-link files are not allowed"
        );
        ensure!(metadata.is_file(), "workspace target is not a regular file");
        ensure!(
            metadata.len() <= self.max_file_bytes as u64,
            "file exceeds the per-file size limit: {}",
            target.display()
        );

        let file =
            File::open(target).with_context(|| format!("cannot open {}", target.display()))?;
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(self.max_file_bytes as u64 + 1)
            .read_to_end(&mut bytes)
            .with_context(|| format!("cannot read {}", target.display()))?;
        ensure!(
            bytes.len() <= self.max_file_bytes,
            "file grew beyond the configured size limit"
        );
        ensure!(
            !bytes.contains(&0),
            "binary content is not accepted as text"
        );
        let content = String::from_utf8(bytes)
            .with_context(|| format!("file is not valid UTF-8: {}", target.display()))?;
        Ok(Some((content, metadata.permissions())))
    }

    fn stage_file(
        &self,
        target: &Path,
        contents: &[u8],
        permissions: Option<Permissions>,
    ) -> Result<PathBuf> {
        let parent = target.parent().context("target has no parent directory")?;
        for _ in 0..32 {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let temporary = parent.join(format!(".wb-stage-{}-{id}", std::process::id()));
            let mut file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
            {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("cannot stage edit for {}", target.display()));
                }
            };

            let write_result = (|| -> Result<()> {
                file.write_all(contents)
                    .with_context(|| format!("cannot write {}", temporary.display()))?;
                file.sync_all()
                    .with_context(|| format!("cannot sync {}", temporary.display()))?;
                drop(file);
                if let Some(permissions) = permissions {
                    fs::set_permissions(&temporary, permissions).with_context(|| {
                        format!("cannot preserve permissions for {}", target.display())
                    })?;
                }
                Ok(())
            })();

            if let Err(error) = write_result {
                let _ = fs::remove_file(&temporary);
                return Err(error);
            }
            return Ok(temporary);
        }
        bail!("cannot allocate a temporary file for {}", target.display())
    }

    fn replace_existing(
        &self,
        temporary: &Path,
        target: &Path,
        relative_path: &Path,
    ) -> Result<()> {
        #[cfg(not(windows))]
        {
            fs::rename(temporary, target)
                .with_context(|| format!("cannot replace {}", relative_path.display()))
        }

        #[cfg(windows)]
        {
            match fs::rename(temporary, target) {
                Ok(()) => Ok(()),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied
                    ) =>
                {
                    let parent = target.parent().context("target has no parent directory")?;
                    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
                    let backup = parent.join(format!(".wb-backup-{}-{id}", std::process::id()));
                    fs::rename(target, &backup).with_context(|| {
                        format!("cannot preserve original file: {}", relative_path.display())
                    })?;
                    if let Err(install_error) = fs::rename(temporary, target) {
                        if let Err(restore_error) = fs::rename(&backup, target) {
                            bail!(
                                "edit failed ({install_error}); restore failed ({restore_error}); \
                                 original file remains at {}",
                                backup.display()
                            );
                        }
                        return Err(install_error).with_context(|| {
                            format!("cannot replace {}", relative_path.display())
                        });
                    }
                    fs::remove_file(&backup).with_context(|| {
                        format!(
                            "edit applied but backup cleanup failed: {}",
                            backup.display()
                        )
                    })?;
                    Ok(())
                }
                Err(error) => Err(error)
                    .with_context(|| format!("cannot replace {}", relative_path.display())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be valid")
            .as_nanos();
        std::env::temp_dir().join(format!("wb-tools-{}-{nonce}", std::process::id()))
    }

    fn workspace() -> (PathBuf, Workspace) {
        let root = temp_root();
        fs::create_dir_all(root.join("src")).expect("workspace should be created");
        let workspace = Workspace::open(&root).expect("workspace should open");
        (root, workspace)
    }

    #[test]
    fn reads_utf8_text_inside_workspace() {
        let (root, workspace) = workspace();
        fs::write(root.join("src/lib.rs"), "fn main() {}\n").unwrap();
        let snapshot = workspace.read_text("src/lib.rs").unwrap();
        assert_eq!(snapshot.content, "fn main() {}\n");
        assert_eq!(snapshot.size_bytes, snapshot.content.len());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preview_does_not_modify_the_target() {
        let (root, workspace) = workspace();
        fs::write(root.join("src/lib.rs"), "old\n").unwrap();
        let edit = FileEdit::replace("src/lib.rs", "old\n", "new\n");
        let preview = workspace.preview_edit(&edit).unwrap();
        assert_eq!(preview.operation, EditOperation::Replace);
        assert!(preview.changed);
        assert_eq!(
            fs::read_to_string(root.join("src/lib.rs")).unwrap(),
            "old\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn applies_only_when_previous_content_matches() {
        let (root, workspace) = workspace();
        fs::write(root.join("src/lib.rs"), "old\n").unwrap();
        let edit = FileEdit::replace("src/lib.rs", "old\n", "new\n");
        assert!(workspace.apply_edit(&edit).unwrap().written);
        assert_eq!(
            fs::read_to_string(root.join("src/lib.rs")).unwrap(),
            "new\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_edit_is_rejected_without_overwriting_user_changes() {
        let (root, workspace) = workspace();
        fs::write(root.join("src/lib.rs"), "user change\n").unwrap();
        let edit = FileEdit::replace("src/lib.rs", "old\n", "model change\n");
        assert!(workspace.apply_edit(&edit).is_err());
        assert_eq!(
            fs::read_to_string(root.join("src/lib.rs")).unwrap(),
            "user change\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn creates_only_missing_files_and_never_overwrites() {
        let (root, workspace) = workspace();
        let edit = FileEdit::create("src/new.rs", "pub fn answer() -> u8 { 42 }\n");
        assert!(workspace.apply_edit(&edit).unwrap().written);
        assert!(workspace.apply_edit(&edit).is_err());
        assert_eq!(
            fs::read_to_string(root.join("src/new.rs")).unwrap(),
            "pub fn answer() -> u8 { 42 }\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn identical_replacement_is_a_no_op() {
        let (root, workspace) = workspace();
        fs::write(root.join("src/lib.rs"), "same\n").unwrap();
        let edit = FileEdit::replace("src/lib.rs", "same\n", "same\n");
        assert!(!workspace.apply_edit(&edit).unwrap().written);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_workspace_roots_inside_protected_secret_directories() {
        let base = temp_root();
        let protected_root = base.join("secrets").join("workspace");
        fs::create_dir_all(&protected_root).unwrap();
        assert!(Workspace::open(&protected_root).is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn rejects_traversal_absolute_and_git_paths() {
        let (root, workspace) = workspace();
        assert!(workspace.read_text("../outside.txt").is_err());
        assert!(workspace.read_text(root.join("src/lib.rs")).is_err());
        assert!(workspace.read_text(".git/config").is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symbolic_link_targets_and_parents() {
        use std::os::unix::fs::symlink;

        let (root, workspace) = workspace();
        let outside = temp_root();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "secret").unwrap();
        symlink(outside.join("secret.txt"), root.join("src/secret.txt")).unwrap();
        symlink(&outside, root.join("linked")).unwrap();
        assert!(workspace.read_text("src/secret.txt").is_err());
        assert!(workspace.read_text("linked/secret.txt").is_err());
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn rejects_binary_and_oversized_content() {
        let (root, workspace) = workspace();
        assert!(
            workspace
                .preview_edit(&FileEdit::create("src/bin.txt", "hi\0there"))
                .is_err()
        );
        let small_limit = workspace.clone().with_max_file_bytes(4).unwrap();
        assert!(
            small_limit
                .preview_edit(&FileEdit::create("src/large.txt", "12345"))
                .is_err()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parses_json_edit_plan_with_or_without_code_fence() {
        let json = r#"{"version":1,"summary":"Update a file","edits":[{"path":"src/lib.rs","operation":"replace","expected":"old","content":"new"}]}"#;
        let plain = EditPlan::parse_response(json).unwrap();
        let fence = char::from(96).to_string().repeat(3);
        let fenced_response = format!("{fence}json\n{json}\n{fence}");
        let fenced = EditPlan::parse_response(&fenced_response).unwrap();
        assert_eq!(plain, fenced);
        assert_eq!(plain.to_file_edits(&[]).unwrap().len(), 1);
    }

    #[test]
    fn applies_unique_patch_without_echoing_the_full_file_in_the_plan() {
        let old = "pub fn value() -> u32 {\n    1\n}\n";
        let new = "pub fn value() -> u32 {\n    2\n}\n";
        let plan = EditPlan {
            version: 1,
            summary: "Change the return value".to_owned(),
            edits: vec![PlannedFileEdit {
                path: "src/lib.rs".to_owned(),
                operation: EditOperation::Patch,
                expected: None,
                content: None,
                patches: vec![TextPatch {
                    match_text: "    1\n".to_owned(),
                    replacement: "    2\n".to_owned(),
                }],
            }],
        };
        let snapshot = FileSnapshot {
            path: PathBuf::from("src/lib.rs"),
            content: old.to_owned(),
            size_bytes: old.len(),
            visible_content: Some(old.to_owned()),
        };
        let edits = plan.to_file_edits(&[snapshot]).unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].operation, EditOperation::Patch);
        assert_eq!(edits[0].replacement, new);
        assert_eq!(edits[0].expected, ExpectedFileState::Exact(old.to_owned()));
    }

    #[test]
    fn rejects_patch_anchors_not_visible_or_not_unique() {
        let old = "fn value() { 1 }\nfn other() { 1 }\n";
        let plan = EditPlan {
            version: 1,
            summary: "Change one literal".to_owned(),
            edits: vec![PlannedFileEdit {
                path: "src/lib.rs".to_owned(),
                operation: EditOperation::Patch,
                expected: None,
                content: None,
                patches: vec![TextPatch {
                    match_text: "1".to_owned(),
                    replacement: "2".to_owned(),
                }],
            }],
        };
        let invisible = FileSnapshot {
            path: PathBuf::from("src/lib.rs"),
            content: old.to_owned(),
            size_bytes: old.len(),
            visible_content: Some("fn value() {}".to_owned()),
        };
        assert!(plan.to_file_edits(&[invisible]).is_err());

        let ambiguous = FileSnapshot {
            path: PathBuf::from("src/lib.rs"),
            content: old.to_owned(),
            size_bytes: old.len(),
            visible_content: Some(old.to_owned()),
        };
        assert!(plan.to_file_edits(&[ambiguous]).is_err());
    }

    #[test]
    fn blocks_environment_and_credential_files_from_workspace_tools() {
        let (root, workspace) = workspace();
        fs::write(root.join(".env.local"), "TOKEN=secret").unwrap();
        fs::write(root.join("credentials.json"), r#"{"token":"secret"}"#).unwrap();
        for protected in [
            ".env.local",
            "credentials.json",
            "secrets/token.json",
            ".ssh/id_ed25519",
            "certs/client.pem",
        ] {
            assert!(workspace.read_text(protected).is_err(), "{protected}");
            assert!(
                workspace
                    .preview_edit(&FileEdit::create(protected, "not allowed"))
                    .is_err(),
                "{protected}"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn protected_path_detection_is_case_insensitive() {
        assert!(is_protected_path(Path::new(".ENV.Production")));
        assert!(is_protected_path(Path::new("Secrets/api.json")));
        assert!(is_protected_path(Path::new("certs/CLIENT.PEM")));
        assert!(!is_protected_path(Path::new("src/secret_parser.rs")));
    }

    #[test]
    fn rejects_unknown_fields_and_invalid_preconditions() {
        let unknown = r#"{"version":1,"summary":"bad","extra":true,"edits":[]}"#;
        assert!(EditPlan::parse_response(unknown).is_err());
        let missing_expected = r#"{"version":1,"summary":"bad","edits":[{"path":"src/lib.rs","operation":"replace","content":"new"}]}"#;
        assert!(EditPlan::parse_response(missing_expected).is_err());
    }

    #[test]
    fn rejects_duplicate_paths_and_oversized_plans() {
        let normalized_duplicate = EditPlan {
            version: 1,
            summary: "normalized duplicate".to_owned(),
            edits: vec![
                PlannedFileEdit {
                    path: "src//lib.rs".to_owned(),
                    operation: EditOperation::Create,
                    expected: None,
                    content: Some("a".to_owned()),
                    patches: Vec::new(),
                },
                PlannedFileEdit {
                    path: "src/lib.rs".to_owned(),
                    operation: EditOperation::Create,
                    expected: None,
                    content: Some("b".to_owned()),
                    patches: Vec::new(),
                },
            ],
        };
        assert!(normalized_duplicate.validate().is_err());
        let duplicate = EditPlan {
            version: 1,
            summary: "duplicate".to_owned(),
            edits: vec![
                PlannedFileEdit {
                    path: "src/lib.rs".to_owned(),
                    operation: EditOperation::Create,
                    expected: None,
                    content: Some("a".to_owned()),
                    patches: Vec::new(),
                },
                PlannedFileEdit {
                    path: "src/lib.rs".to_owned(),
                    operation: EditOperation::Create,
                    expected: None,
                    content: Some("b".to_owned()),
                    patches: Vec::new(),
                },
            ],
        };
        assert!(duplicate.validate().is_err());
        let too_many = EditPlan {
            version: 1,
            summary: "too many".to_owned(),
            edits: (0..=MAX_PLAN_EDITS)
                .map(|index| PlannedFileEdit {
                    path: format!("src/{index}.rs"),
                    operation: EditOperation::Create,
                    expected: None,
                    content: Some("x".to_owned()),
                    patches: Vec::new(),
                })
                .collect(),
        };
        assert!(too_many.validate().is_err());
    }

    #[test]
    fn previews_all_plan_edits_before_applying_any() {
        let (root, workspace) = workspace();
        fs::write(root.join("src/lib.rs"), "old\n").unwrap();
        let plan = EditPlan {
            version: 1,
            summary: "Update source".to_owned(),
            edits: vec![
                PlannedFileEdit {
                    path: "src/lib.rs".to_owned(),
                    operation: EditOperation::Replace,
                    expected: Some("old\n".to_owned()),
                    content: Some("new\n".to_owned()),
                    patches: Vec::new(),
                },
                PlannedFileEdit {
                    path: "src/new.rs".to_owned(),
                    operation: EditOperation::Create,
                    expected: None,
                    content: Some("pub fn answer() -> u8 { 42 }\n".to_owned()),
                    patches: Vec::new(),
                },
            ],
        };
        let prepared = workspace.preview_plan(&plan, &[]).unwrap();
        assert_eq!(prepared.len(), 2);
        assert!(!root.join("src/new.rs").exists());
        assert_eq!(
            fs::read_to_string(root.join("src/lib.rs")).unwrap(),
            "old\n"
        );
        for edit in &prepared {
            workspace.apply_prepared_edit(edit).unwrap();
        }
        assert_eq!(
            fs::read_to_string(root.join("src/lib.rs")).unwrap(),
            "new\n"
        );
        assert!(root.join("src/new.rs").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_path_in_plan_aborts_preview_of_every_edit() {
        let (root, workspace) = workspace();
        let plan = EditPlan {
            version: 1,
            summary: "Must not partially prepare".to_owned(),
            edits: vec![
                PlannedFileEdit {
                    path: "src/new.rs".to_owned(),
                    operation: EditOperation::Create,
                    expected: None,
                    content: Some("safe".to_owned()),
                    patches: Vec::new(),
                },
                PlannedFileEdit {
                    path: "../outside.rs".to_owned(),
                    operation: EditOperation::Create,
                    expected: None,
                    content: Some("unsafe".to_owned()),
                    patches: Vec::new(),
                },
            ],
        };
        assert!(workspace.preview_plan(&plan, &[]).is_err());
        assert!(!root.join("src/new.rs").exists());
        fs::remove_dir_all(root).unwrap();
    }
}
