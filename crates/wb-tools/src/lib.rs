//! Safe, project-scoped text-file tools for WB Code.
//!
//! This crate never loads a model or executes shell commands. File changes are
//! explicit, previewable operations guarded by the exact previous file state.

#![forbid(unsafe_code)]

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail, ensure};

/// Default maximum size accepted for a single UTF-8 text file.
pub const DEFAULT_MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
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
}

impl FileEdit {
    /// Plan a new file that must not already exist.
    pub fn create(path: impl Into<PathBuf>, contents: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            expected: ExpectedFileState::Missing,
            replacement: contents.into(),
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
        }
    }
}

/// Text file contents read from a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSnapshot {
    pub path: PathBuf,
    pub content: String,
    pub size_bytes: usize,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditOperation {
    Create,
    Replace,
}

/// Result of applying a revalidated edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedEdit {
    pub preview: EditPreview,
    pub written: bool,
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
            Some((content, _)) => (
                EditOperation::Replace,
                content.len(),
                content != edit.replacement,
            ),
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
}
