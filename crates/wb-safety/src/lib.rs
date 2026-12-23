//! Independent, model-external policy checks for project paths and actions.
#![forbid(unsafe_code)]
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
const MAX_BOUNDED_READ_BYTES: u64 = 2 * 1024 * 1024;

fn ensure_parent_unchanged(parent: &Path, canonical_parent: &Path, path: &Path) -> Result<()> {
    let current_parent = parent
        .canonicalize()
        .with_context(|| format!("cannot re-resolve parent {}", parent.display()))?;
    ensure!(
        current_parent == canonical_parent,
        "parent directory changed while accessing {}",
        path.display()
    );
    Ok(())
}

fn ensure_same_file_identity(
    path: &Path,
    path_metadata: &fs::Metadata,
    opened_metadata: &fs::Metadata,
) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            path_metadata.dev() == opened_metadata.dev()
                && path_metadata.ino() == opened_metadata.ino(),
            "{} changed while it was being accessed",
            path.display()
        );
    }
    #[cfg(not(unix))]
    ensure!(
        path_metadata.len() == opened_metadata.len()
            && path_metadata.modified().ok() == opened_metadata.modified().ok(),
        "{} changed while it was being accessed",
        path.display()
    );
    Ok(())
}

/// Compute a SHA-256 fingerprint for snapshot consistency checks.
pub fn sha256_digest(bytes: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(bytes);
    let mut output = [0u8; 32];
    output.copy_from_slice(&digest);
    output
}

/// Read a bounded regular file without following a leaf symlink.
/// On Unix, device/inode are compared before and after open to detect path swaps.
pub fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    ensure!(
        max_bytes > 0 && max_bytes <= MAX_BOUNDED_READ_BYTES,
        "bounded file reads must be between 1 byte and 2 MiB"
    );
    let parent = path.parent().context("file path has no parent")?;
    let canonical_parent = parent
        .canonicalize()
        .with_context(|| format!("cannot resolve file parent {}", parent.display()))?;
    ensure!(
        canonical_parent == parent,
        "file parent changed while accessing {}",
        path.display()
    );

    let path_metadata =
        fs::symlink_metadata(path).with_context(|| format!("cannot inspect {}", path.display()))?;
    ensure!(
        !path_metadata.file_type().is_symlink() && path_metadata.is_file(),
        "{} is not a regular non-symlink file",
        path.display()
    );
    ensure!(
        path_metadata.len() <= max_bytes,
        "{} exceeds the configured file limit",
        path.display()
    );

    let mut file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let opened_metadata = file.metadata()?;
    ensure!(
        opened_metadata.is_file(),
        "{} is not a regular file",
        path.display()
    );
    ensure_same_file_identity(path, &path_metadata, &opened_metadata)?;
    ensure_parent_unchanged(parent, &canonical_parent, path)?;

    let capacity = usize::try_from(opened_metadata.len())
        .context("file size does not fit in memory address space")?;
    let mut bytes = Vec::with_capacity(capacity);
    (&mut file)
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("cannot read {}", path.display()))?;
    ensure!(
        bytes.len() as u64 <= max_bytes,
        "{} grew beyond the configured file limit",
        path.display()
    );
    let final_handle_metadata = file.metadata()?;
    ensure!(
        opened_metadata.len() == final_handle_metadata.len()
            && opened_metadata.modified().ok() == final_handle_metadata.modified().ok(),
        "{} changed while it was being read",
        path.display()
    );
    let final_path_metadata = fs::symlink_metadata(path)
        .with_context(|| format!("cannot re-check {}", path.display()))?;
    ensure!(
        !final_path_metadata.file_type().is_symlink() && final_path_metadata.is_file(),
        "{} became a symlink or non-file while being read",
        path.display()
    );
    ensure_same_file_identity(path, &final_path_metadata, &final_handle_metadata)?;
    ensure_parent_unchanged(parent, &canonical_parent, path)?;
    Ok(bytes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionKind {
    ReadFile,
    ListDirectory,
    SearchFiles,
    WriteFile,
    DeleteFile,
    RunCommand,
    GitRead,
    GitWrite,
    Network,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    RequiresApproval,
    Deny(String),
}
impl PolicyDecision {
    pub fn requires_approval(&self) -> bool {
        matches!(self, Self::RequiresApproval)
    }
}

/// An uncloneable, one-use capability returned only after host-side confirmation.
#[derive(Debug)]
pub struct ApprovalGrant {
    action: ActionKind,
    target: String,
}

#[derive(Debug, Clone)]
pub struct PolicyEngine {
    root: PathBuf,
}

impl PolicyEngine {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        let root = root
            .as_ref()
            .canonicalize()
            .with_context(|| format!("cannot resolve project root {}", root.as_ref().display()))?;
        ensure!(root.is_dir(), "project root is not a directory");
        Ok(Self { root })
    }
    pub fn project_root(&self) -> &Path {
        &self.root
    }

    /// Resolve project-relative paths, refusing traversal and symbolic links.
    /// When enabled, only the final path component may be missing.
    pub fn resolve_project_path(
        &self,
        relative: impl AsRef<Path>,
        allow_missing_leaf: bool,
    ) -> Result<PathBuf> {
        let relative = relative.as_ref();
        ensure!(!relative.is_absolute(), "absolute paths are not allowed");
        let components = relative.components().collect::<Vec<_>>();
        ensure!(
            components
                .iter()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
            "path traversal and platform prefixes are not allowed"
        );
        let mut candidate = self.root.clone();
        for (index, component) in components.iter().enumerate() {
            let Component::Normal(name) = component else {
                continue;
            };
            ensure!(
                !is_sensitive_component(name),
                "access to protected metadata or likely secret files is denied"
            );
            candidate.push(name);
            let is_last = index == components.len() - 1;
            match fs::symlink_metadata(&candidate) {
                Ok(metadata) => {
                    ensure!(
                        !metadata.file_type().is_symlink(),
                        "symbolic links are not followed"
                    );
                    if !is_last {
                        ensure!(
                            metadata.is_dir(),
                            "a parent path component is not a directory"
                        );
                    }
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound
                        && is_last
                        && allow_missing_leaf =>
                {
                    let parent = candidate.parent().context("target path has no parent")?;
                    let canonical_parent = parent
                        .canonicalize()
                        .with_context(|| format!("cannot resolve parent {}", parent.display()))?;
                    ensure!(
                        canonical_parent.starts_with(&self.root),
                        "target parent escapes project root"
                    );
                    return Ok(candidate);
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("cannot inspect {}", candidate.display()));
                }
            }
        }
        let canonical = candidate
            .canonicalize()
            .with_context(|| format!("cannot resolve project path {}", candidate.display()))?;
        ensure!(
            canonical.starts_with(&self.root),
            "resolved path escapes project root"
        );
        Ok(canonical)
    }

    pub fn evaluate(&self, action: ActionKind, _target: &str) -> PolicyDecision {
        match action {
            ActionKind::ReadFile
            | ActionKind::ListDirectory
            | ActionKind::SearchFiles
            | ActionKind::GitRead => PolicyDecision::Allow,
            ActionKind::WriteFile
            | ActionKind::DeleteFile
            | ActionKind::RunCommand
            | ActionKind::GitWrite => PolicyDecision::RequiresApproval,
            ActionKind::Network => {
                PolicyDecision::Deny("network access is disabled by local tool policy".into())
            }
        }
    }

    /// Classify direct executable invocations. Shell strings are never accepted.
    pub fn evaluate_command(&self, program: &str, args: &[String]) -> PolicyDecision {
        let path = Path::new(program);
        if program.trim().is_empty()
            || path.components().count() != 1
            || path.file_name().and_then(|n| n.to_str()) != Some(program)
        {
            return PolicyDecision::Deny("use a simple executable name, not a path".into());
        }
        let lowered = program.to_ascii_lowercase();
        let name = lowered.strip_suffix(".exe").unwrap_or(&lowered);
        const SHELLS: &[&str] = &[
            "sh",
            "bash",
            "zsh",
            "fish",
            "cmd",
            "powershell",
            "pwsh",
            "wsl",
        ];
        const NETWORK: &[&str] = &[
            "curl", "wget", "ssh", "scp", "sftp", "nc", "ncat", "netcat", "telnet",
        ];
        const DESTRUCTIVE: &[&str] = &[
            "rm", "rmdir", "del", "format", "diskpart", "mkfs", "dd", "shutdown", "reboot",
        ];
        if SHELLS.contains(&name) {
            return PolicyDecision::Deny(
                "shell interpreters are not accepted; pass a direct executable".into(),
            );
        }
        if NETWORK.contains(&name) {
            return PolicyDecision::Deny("network-capable command execution is disabled".into());
        }
        if DESTRUCTIVE.contains(&name) {
            return PolicyDecision::Deny(
                "destructive filesystem or system commands are blocked".into(),
            );
        }
        if name == "git" {
            let Some(sub) = args.first().map(|arg| arg.to_ascii_lowercase()) else {
                return PolicyDecision::RequiresApproval;
            };
            if matches!(
                sub.as_str(),
                "push" | "pull" | "fetch" | "clone" | "submodule"
            ) {
                return PolicyDecision::Deny("Git network operations are disabled".into());
            }
            if sub == "clean" || (sub == "reset" && args.iter().any(|arg| arg == "--hard")) {
                return PolicyDecision::Deny(
                    "destructive Git clean/reset commands are blocked".into(),
                );
            }
            // Only a narrow status query is allowed without approval. Diff/log/show
            // can execute repository-configured helpers such as external diff or textconv.
            if sub == "status"
                && args.iter().skip(1).all(|arg| {
                    matches!(
                        arg.as_str(),
                        "--short" | "--porcelain" | "--branch" | "--untracked-files=no"
                    )
                })
            {
                return PolicyDecision::Allow;
            }
            if sub == "branch"
                && args
                    .iter()
                    .skip(1)
                    .all(|arg| arg == "--show-current" || arg == "--list")
            {
                return PolicyDecision::Allow;
            }
            return PolicyDecision::RequiresApproval;
        }
        // Build tools, package managers and unknown commands may run repository scripts.
        PolicyDecision::RequiresApproval
    }

    /// The host must call this only after collecting explicit human confirmation.
    pub fn grant_after_user_confirmation(
        &self,
        action: ActionKind,
        target: impl Into<String>,
    ) -> ApprovalGrant {
        ApprovalGrant {
            action,
            target: target.into(),
        }
    }

    /// Consume the grant; it cannot be cloned or reused for a second operation.
    pub fn authorize(
        &self,
        action: ActionKind,
        target: &str,
        grant: Option<ApprovalGrant>,
    ) -> Result<()> {
        match self.evaluate(action, target) {
            PolicyDecision::Allow => Ok(()),
            PolicyDecision::Deny(reason) => bail!("{reason}"),
            PolicyDecision::RequiresApproval => {
                let approved = grant.context("this action requires explicit user approval")?;
                ensure!(
                    approved.action == action && approved.target == target,
                    "approval does not match requested action"
                );
                Ok(())
            }
        }
    }

    pub fn command_target(program: &str, args: &[String]) -> String {
        let mut target = program.to_owned();
        for arg in args {
            target.push('\0');
            target.push_str(arg);
        }
        target
    }
}

fn is_sensitive_component(component: &std::ffi::OsStr) -> bool {
    let name = component.to_string_lossy().to_ascii_lowercase();
    name == ".git"
        || name == ".wb"
        || name == ".env"
        || (name.starts_with(".env.") && name != ".env.example")
        || name == ".ssh"
        || name == ".aws"
        || name == ".docker"
        || name == ".kube"
        || name == ".npmrc"
        || name == ".netrc"
        || name == ".pypirc"
        || name == ".git-credentials"
        || name == "credentials"
        || name.starts_with("credentials.")
        || name == "secrets"
        || name.starts_with("secrets.")
        || name == "id_rsa"
        || name == "id_dsa"
        || name == "id_ecdsa"
        || name.starts_with("id_ed25519")
        || name.ends_with(".pem")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name.ends_with(".key")
        || name.ends_with(".jks")
        || name.ends_with(".keystore")
}
pub fn is_sensitive_name(name: &std::ffi::OsStr) -> bool {
    is_sensitive_component(name)
}

/// Redact common credentials before tool output reaches logs or agents.
pub fn redact_secrets(input: &str) -> String {
    let mut output = input.to_owned();
    for key in [
        "aws_secret_access_key",
        "aws_session_token",
        "database_url",
        "db_password",
        "github_token",
        "jwt_secret",
        "secret_key",
        "signing_key",
        "api_key",
        "apikey",
        "access_token",
        "refresh_token",
        "client_secret",
        "password",
        "private_key",
        "authorization",
    ] {
        output = redact_named_assignment(&output, key);
    }
    for marker in [
        "github_pat_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "xoxb-",
        "xoxp-",
        "sk-",
        "Bearer ",
    ] {
        output = redact_prefixed_tokens(&output, marker);
    }
    output
}
fn redact_named_assignment(input: &str, key: &str) -> String {
    let mut output = input.to_owned();
    let mut offset = 0usize;
    loop {
        let lower = output.to_ascii_lowercase();
        let Some(relative) = lower.get(offset..).and_then(|s| s.find(key)) else {
            break;
        };
        let start = offset + relative;
        let mut delimiter = start + key.len();
        while delimiter < output.len()
            && (output.as_bytes()[delimiter].is_ascii_whitespace()
                || output.as_bytes()[delimiter] == b'"'
                || output.as_bytes()[delimiter] == b'\'')
        {
            delimiter += 1;
        }
        if delimiter >= output.len() || !matches!(output.as_bytes()[delimiter], b'=' | b':') {
            offset = start + key.len();
            continue;
        }
        let mut value_start = delimiter + 1;
        while value_start < output.len()
            && (output.as_bytes()[value_start].is_ascii_whitespace()
                || output.as_bytes()[value_start] == b'"'
                || output.as_bytes()[value_start] == b'\'')
        {
            value_start += 1;
        }
        let mut end = output.len();
        for (index, character) in output[value_start..].char_indices() {
            if character.is_ascii_whitespace() || matches!(character, ',' | ';' | '"' | '\'') {
                end = value_start + index;
                break;
            }
        }
        if end > value_start {
            output.replace_range(value_start..end, "[REDACTED]");
            offset = value_start + "[REDACTED]".len();
        } else {
            offset = value_start;
        }
        if offset >= output.len() {
            break;
        }
    }
    output
}
fn redact_prefixed_tokens(input: &str, marker: &str) -> String {
    let mut output = input.to_owned();
    let mut offset = 0usize;
    loop {
        let lower = output.to_ascii_lowercase();
        let Some(relative) = lower
            .get(offset..)
            .and_then(|s| s.find(&marker.to_ascii_lowercase()))
        else {
            break;
        };
        let start = offset + relative;
        let token_start = start + marker.len();
        let mut end = output.len();
        for (index, character) in output[token_start..].char_indices() {
            if !(character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.')) {
                end = token_start + index;
                break;
            }
        }
        let minimum = if marker == "Bearer " { 12 } else { 16 };
        if end.saturating_sub(start) >= minimum {
            output.replace_range(start..end, "[REDACTED]");
            offset = start + "[REDACTED]".len();
        } else {
            offset = token_start;
        }
        if offset >= output.len() {
            break;
        }
    }
    output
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
        let path = std::env::temp_dir().join(format!("wb-safety-{}-{id}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }
    #[test]
    fn sha256_digest_matches_the_standard_abc_vector() {
        assert_eq!(
            sha256_digest(b"abc"),
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad,
            ]
        );
    }

    #[test]
    fn bounded_reader_rejects_unbounded_limits() {
        let root = root();
        let path = root.join("file.txt");
        fs::write(&path, "small").unwrap();
        assert!(read_regular_file_bounded(&path, 0).is_err());
        assert!(read_regular_file_bounded(&path, 2 * 1024 * 1024 + 1).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bounded_reader_enforces_size_limits() {
        let root = root();
        let path = root.join("source.rs");
        fs::write(&path, "safe source").unwrap();
        assert_eq!(
            read_regular_file_bounded(&path, 32).unwrap(),
            b"safe source"
        );
        assert!(read_regular_file_bounded(&path, 4).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn bounded_reader_rejects_leaf_symlinks() {
        use std::os::unix::fs::symlink;

        let root = root();
        let outside = root.parent().unwrap().join(format!(
            "wb-safety-outside-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let link = root.join("link.txt");
        fs::write(&outside, "outside").unwrap();
        symlink(&outside, &link).unwrap();
        assert!(read_regular_file_bounded(&link, 1024).is_err());
        fs::remove_file(&link).unwrap();
        fs::remove_file(outside).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn paths_reject_traversal_and_secrets() {
        let root = root();
        let policy = PolicyEngine::new(&root).unwrap();
        assert!(policy.resolve_project_path("../outside", false).is_err());
        assert!(policy.resolve_project_path(".env", false).is_err());
        fs::write(
            root.join(".env.example"),
            "API_BASE_URL=https://example.invalid",
        )
        .unwrap();
        assert!(policy.resolve_project_path(".env.example", false).is_ok());
        assert!(policy.resolve_project_path(".git/config", false).is_err());
        for sensitive in [
            "credentials.json",
            "secrets.yaml",
            ".npmrc",
            ".netrc",
            "id_ecdsa",
            "signing.key",
            "identity.jks",
        ] {
            assert!(
                policy.resolve_project_path(sensitive, false).is_err(),
                "{sensitive} should be protected"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn only_missing_leaf_is_allowed_for_write() {
        let root = root();
        fs::create_dir(root.join("src")).unwrap();
        let policy = PolicyEngine::new(&root).unwrap();
        let expected = root.canonicalize().unwrap().join("src/new.rs");
        assert_eq!(
            policy.resolve_project_path("src/new.rs", true).unwrap(),
            expected
        );
        assert!(policy.resolve_project_path("missing/new.rs", true).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn approvals_are_exact_and_consumed() {
        let root = root();
        let policy = PolicyEngine::new(&root).unwrap();
        let grant = policy.grant_after_user_confirmation(ActionKind::WriteFile, "src/main.rs");
        assert!(
            policy
                .authorize(ActionKind::WriteFile, "src/main.rs", Some(grant))
                .is_ok()
        );
        let mismatch = policy.grant_after_user_confirmation(ActionKind::WriteFile, "src/main.rs");
        assert!(
            policy
                .authorize(ActionKind::DeleteFile, "src/main.rs", Some(mismatch))
                .is_err()
        );
        assert!(
            policy
                .authorize(ActionKind::WriteFile, "src/main.rs", None)
                .is_err()
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn dangerous_commands_are_denied_and_builds_need_approval() {
        let root = root();
        let policy = PolicyEngine::new(&root).unwrap();
        assert!(matches!(
            policy.evaluate_command("bash", &["-c".into(), "echo unsafe".into()]),
            PolicyDecision::Deny(_)
        ));
        assert!(matches!(
            policy.evaluate_command("git", &["push".into(), "--force".into()]),
            PolicyDecision::Deny(_)
        ));
        assert!(matches!(
            policy.evaluate_command("git", &["reset".into(), "--hard".into()]),
            PolicyDecision::Deny(_)
        ));
        assert!(matches!(
            policy.evaluate_command("cargo", &["test".into()]),
            PolicyDecision::RequiresApproval
        ));
        assert!(matches!(
            policy.evaluate_command("git", &["status".into(), "--short".into()]),
            PolicyDecision::Allow
        ));
        for subcommand in ["diff", "log", "show"] {
            assert!(matches!(
                policy.evaluate_command("git", &[subcommand.into()]),
                PolicyDecision::RequiresApproval
            ));
        }
        assert!(matches!(
            policy.evaluate_command("git", &["status".into(), "--ext-diff".into()]),
            PolicyDecision::RequiresApproval
        ));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn redacts_common_cloud_and_database_credentials() {
        let input = "AWS_SECRET_ACCESS_KEY=aws-secret DATABASE_URL=postgres://user:pass@db/app github_token=github-secret";
        let output = redact_secrets(input);
        for secret in ["aws-secret", "postgres://user:pass@db/app", "github-secret"] {
            assert!(!output.contains(secret));
        }
        assert_eq!(output.matches("[REDACTED]").count(), 3);
    }

    #[test]
    fn redacts_plain_and_json_secrets_without_corrupting_utf8() {
        let input = "Xin chào api_key=very-secret-value, {\"api_key\": \"json-secret\"} ghp_12345678901234567890 Bearer abcdefghijklmnopqrstuvwxyz";
        let output = redact_secrets(input);
        assert!(output.contains("Xin chào"));
        for secret in [
            "very-secret-value",
            "json-secret",
            "ghp_12345678901234567890",
            "abcdefghijklmnopqrstuvwxyz",
        ] {
            assert!(!output.contains(secret));
        }
        assert!(output.contains("[REDACTED]"));
    }
}
