//! Bounded project file and process tools guarded by wb-safety.
//! This is not an OS sandbox: mutations and commands require approval, execute
//! directly (never through a shell), and enforce time/output limits.
#![forbid(unsafe_code)]
use anyhow::{Context, Result, bail, ensure};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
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
                    if !IGNORED_DIRS.contains(&directory_name.as_str())
                        && depth < MAX_SEARCH_DEPTH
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
            if let Some(path) = &backup {
                let _ = fs::rename(path, &target);
            }
            let _ = fs::remove_file(&temporary);
            return Err(error).with_context(|| format!("cannot replace {}", target.display()));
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
