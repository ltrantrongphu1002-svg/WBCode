//! Deterministic, read-only source snapshot collection for coding tasks.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use wb_safety::{is_sensitive_name, read_regular_file_bounded, redact_secrets, sha256_digest};

const MAX_FILES: usize = 80;
const MAX_DISCOVERED_FILES: usize = 2_000;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_FILE_CHARS: usize = 64_000;
const MAX_DEPTH: usize = 10;
const MAX_DIRECTORY_ENTRIES: usize = 20_000;

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    "vendor",
    "third_party",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    ".nuxt",
    ".cache",
    "coverage",
    "Pods",
    ".idea",
];

const INCLUDED_NAMES: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "tsconfig.json",
    "pyproject.toml",
    "requirements.txt",
    "Makefile",
    "Dockerfile",
    ".gitignore",
    ".editorconfig",
];

const INCLUDED_EXTENSIONS: &[&str] = &[
    "rs", "toml", "json", "yaml", "yml", "md", "ts", "tsx", "js", "jsx", "mjs", "c", "h", "cc",
    "cpp", "hpp", "py", "go", "java", "kt", "swift", "cs", "php", "rb", "sh", "sql", "html", "css",
    "scss", "vue", "svelte",
];

#[derive(Debug, Clone)]
pub(crate) struct ProjectSnapshot {
    pub root: PathBuf,
    pub files_included: usize,
    pub included_paths: Vec<PathBuf>,
    pub included_fingerprints: Vec<(PathBuf, [u8; 32])>,
    pub bytes_included: usize,
    pub truncated: bool,
    pub content: String,
}

struct Collector {
    root: PathBuf,
    files: Vec<PathBuf>,
    truncated: bool,
}

fn read_bounded_directory_entries(
    directory: &Path,
    max_entries: usize,
) -> Result<Vec<fs::DirEntry>> {
    ensure!(max_entries > 0, "directory entry limit must be positive");
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)
        .with_context(|| format!("cannot list project directory {}", directory.display()))?
    {
        ensure!(
            entries.len() < max_entries,
            "project directory {} exceeds the {max_entries}-entry limit",
            directory.display()
        );
        entries.push(entry?);
    }
    entries.sort_by_key(|entry| entry.file_name());
    Ok(entries)
}

impl Collector {
    fn walk(&mut self, directory: &Path, depth: usize) -> Result<()> {
        let canonical_directory = directory
            .canonicalize()
            .with_context(|| format!("cannot resolve directory {}", directory.display()))?;
        ensure!(
            canonical_directory == directory && canonical_directory.starts_with(&self.root),
            "snapshot directory changed or escaped the canonical project root"
        );
        if depth > MAX_DEPTH {
            self.truncated = true;
            return Ok(());
        }

        let entries = read_bounded_directory_entries(directory, MAX_DIRECTORY_ENTRIES)
            .with_context(|| format!("cannot safely scan {}", directory.display()))?;

        for entry in entries {
            if self.files.len() >= MAX_DISCOVERED_FILES {
                self.truncated = true;
                break;
            }

            let path = entry.path();
            let file_type = entry
                .file_type()
                .with_context(|| format!("cannot inspect {}", path.display()))?;
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            if is_sensitive_name(&name) {
                continue;
            }
            if file_type.is_dir() {
                let name = name.to_string_lossy();
                if IGNORED_DIRS.contains(&name.as_ref()) {
                    continue;
                }
                self.walk(&path, depth + 1)?;
            } else if file_type.is_file() && should_include(&path) {
                self.files.push(path);
            }
        }
        Ok(())
    }
}

pub(crate) fn collect_project_snapshot(
    root: &Path,
    max_total_bytes: usize,
) -> Result<ProjectSnapshot> {
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("project path does not exist: {}", root.display()))?;
    ensure!(canonical_root.is_dir(), "project path is not a directory");

    let mut collector = Collector {
        root: canonical_root.clone(),
        files: Vec::new(),
        truncated: false,
    };
    collector.walk(&canonical_root, 0)?;
    collector.files.sort_by(|left, right| {
        file_priority(left, &canonical_root)
            .cmp(&file_priority(right, &canonical_root))
            .then_with(|| left.cmp(right))
    });
    if collector.files.len() > MAX_FILES {
        collector.files.truncate(MAX_FILES);
        collector.truncated = true;
    }

    let mut content = String::new();
    let mut included_paths = Vec::new();
    let mut included_fingerprints = Vec::new();
    let mut bytes_included = 0usize;
    let mut files_included = 0usize;

    for path in collector.files {
        let raw = match read_regular_file_bounded(&path, MAX_FILE_BYTES) {
            Ok(raw) => raw,
            Err(_) => {
                collector.truncated = true;
                continue;
            }
        };
        if raw.contains(&0) {
            continue;
        }
        let raw_fingerprint = sha256_digest(&raw);
        let source = match String::from_utf8(raw) {
            Ok(source) => source,
            Err(_) => continue,
        };
        // Treat repository contents as untrusted input and redact credentials
        // before any source text is passed to the local model.
        let source = redact_secrets(&source);
        let relative = path
            .strip_prefix(&canonical_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let remaining = max_total_bytes.saturating_sub(bytes_included);
        if remaining < 128 {
            collector.truncated = true;
            break;
        }

        let mut excerpt = take_utf8_bytes(&source, remaining.min(MAX_FILE_CHARS * 4));
        if source.chars().count() > MAX_FILE_CHARS {
            excerpt = source.chars().take(MAX_FILE_CHARS).collect();
            if excerpt.len() > remaining {
                excerpt = take_utf8_bytes(&excerpt, remaining);
            }
            collector.truncated = true;
            excerpt.push_str("\n[FILE TRUNCATED: per-file source limit]\n");
        } else if source.len() > remaining {
            collector.truncated = true;
            excerpt.push_str("\n[FILE TRUNCATED: project context budget]\n");
        }

        if excerpt.is_empty() {
            continue;
        }
        let separator = format!("\n\n===== FILE: {relative} =====\n");
        let separator_len = separator.len();
        if bytes_included
            .saturating_add(separator_len)
            .saturating_add(excerpt.len())
            > max_total_bytes
        {
            let allowed = max_total_bytes.saturating_sub(bytes_included + separator_len);
            excerpt = take_utf8_bytes(&excerpt, allowed);
            collector.truncated = true;
        }
        if excerpt.is_empty() {
            break;
        }

        content.push_str(&separator);
        content.push_str(&excerpt);
        let relative_path = PathBuf::from(relative);
        included_paths.push(relative_path.clone());
        included_fingerprints.push((relative_path, raw_fingerprint));
        bytes_included = bytes_included.saturating_add(separator_len + excerpt.len());
        files_included += 1;

        if bytes_included >= max_total_bytes {
            collector.truncated = true;
            break;
        }
    }

    Ok(ProjectSnapshot {
        root: canonical_root,
        files_included,
        included_paths,
        included_fingerprints,
        bytes_included,
        truncated: collector.truncated,
        content,
    })
}

fn take_utf8_bytes(value: &str, max_bytes: usize) -> String {
    let mut output = String::new();
    for character in value.chars() {
        if output.len().saturating_add(character.len_utf8()) > max_bytes {
            break;
        }
        output.push(character);
    }
    output
}

fn file_priority(path: &Path, root: &Path) -> u8 {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let relative = path.strip_prefix(root).unwrap_or(path);
    let is_root_manifest = relative.components().count() == 1
        && matches!(
            name,
            "Cargo.toml" | "package.json" | "tsconfig.json" | "pyproject.toml"
        );
    if is_root_manifest {
        return 0;
    }

    match path.extension().and_then(|extension| extension.to_str()) {
        Some(
            "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "c" | "h" | "cc" | "cpp" | "hpp" | "py"
            | "go" | "java" | "kt" | "swift" | "cs" | "php" | "rb" | "sh" | "sql" | "vue"
            | "svelte",
        ) => 1,
        Some("toml" | "json" | "yaml" | "yml" | "html" | "css" | "scss") => 2,
        Some("md") => 3,
        _ => 4,
    }
}

fn should_include(path: &Path) -> bool {
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| INCLUDED_NAMES.contains(&name))
    {
        return true;
    }
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            INCLUDED_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be valid")
            .as_nanos();
        std::env::temp_dir().join(format!("wb-code-snapshot-{}-{nonce}", std::process::id()))
    }

    #[test]
    fn directory_reader_rejects_more_entries_than_its_bound() {
        let root = temp_root();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.rs"), "a").unwrap();
        fs::write(root.join("b.rs"), "b").unwrap();
        assert!(read_bounded_directory_entries(&root, 1).is_err());
        assert_eq!(read_bounded_directory_entries(&root, 2).unwrap().len(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshot_includes_source_and_skips_build_artifacts() {
        let root = temp_root();
        fs::create_dir_all(root.join("src")).expect("src should be created");
        fs::create_dir_all(root.join("target")).expect("target should be created");
        fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n")
            .expect("manifest should be written");
        fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("source should be written");
        fs::write(root.join("target/ignored.rs"), "this must be ignored")
            .expect("target file should be written");
        fs::write(root.join("Cargo.lock"), "large dependency lock data")
            .expect("lockfile should be written");

        let snapshot =
            collect_project_snapshot(&root, 8 * 1024).expect("snapshot should be collected");
        assert!(snapshot.content.contains("Cargo.toml"));
        assert!(snapshot.content.contains("src/main.rs"));
        assert!(
            snapshot
                .included_paths
                .contains(&PathBuf::from("Cargo.toml"))
        );
        assert!(
            snapshot
                .included_paths
                .contains(&PathBuf::from("src/main.rs"))
        );
        assert!(
            snapshot
                .included_fingerprints
                .iter()
                .any(|(path, _)| path == "src/main.rs")
        );
        assert!(
            !snapshot
                .included_paths
                .contains(&PathBuf::from("target/ignored.rs"))
        );
        assert!(!snapshot.content.contains("ignored.rs"));
        assert!(!snapshot.content.contains("Cargo.lock"));
        assert_eq!(snapshot.files_included, 2);
        fs::remove_dir_all(root).expect("temporary project should be removed");
    }

    #[test]
    fn snapshot_skips_secret_files_and_redacts_credentials() {
        let root = temp_root();
        fs::create_dir_all(root.join("src")).expect("src should be created");
        fs::write(
            root.join("credentials.json"),
            r#"{"client_secret":"file-secret-value"}"#,
        )
        .expect("credential file should be written");
        fs::write(root.join("secrets.yaml"), "api_key: yaml-secret-value")
            .expect("secret yaml should be written");
        fs::write(
            root.join(".npmrc"),
            "//registry.example/:_authToken=npm-secret-value",
        )
        .expect("npm config should be written");
        fs::write(
            root.join("src/main.rs"),
            "// api_key=source-secret-value\nfn main() {}\n",
        )
        .expect("source should be written");

        let snapshot =
            collect_project_snapshot(&root, 8 * 1024).expect("snapshot should be collected");
        assert!(snapshot.content.contains("src/main.rs"));
        assert!(snapshot.content.contains("fn main()"));
        assert!(
            !snapshot
                .included_paths
                .contains(&PathBuf::from("credentials.json"))
        );
        assert!(
            !snapshot
                .included_paths
                .contains(&PathBuf::from("secrets.yaml"))
        );
        for secret in [
            "credentials.json",
            "secrets.yaml",
            ".npmrc",
            "file-secret-value",
            "yaml-secret-value",
            "npm-secret-value",
            "source-secret-value",
        ] {
            assert!(!snapshot.content.contains(secret), "leaked {secret}");
        }
        fs::remove_dir_all(root).expect("temporary project should be removed");
    }

    #[test]
    fn source_code_is_prioritized_before_readme_and_docs() {
        let root = Path::new(".");
        assert!(
            file_priority(Path::new("README.md"), root)
                > file_priority(Path::new("src/main.rs"), root)
        );
        assert_eq!(file_priority(Path::new("Cargo.toml"), root), 0);
        assert!(file_priority(Path::new("src/Cargo.toml"), root) > 0);
    }

    #[test]
    fn snapshot_rejects_non_directory_roots() {
        let root = temp_root();
        fs::create_dir_all(&root).expect("temp directory should be created");
        let file = root.join("file.rs");
        fs::write(&file, "fn main() {}").expect("file should be written");
        assert!(collect_project_snapshot(&file, 8 * 1024).is_err());
        fs::remove_dir_all(root).expect("temporary project should be removed");
    }

    #[test]
    fn snapshot_has_deterministic_file_order() {
        let root = temp_root();
        fs::create_dir_all(&root).expect("temp directory should be created");
        fs::write(root.join("z.rs"), "z").expect("file should be written");
        fs::write(root.join("a.rs"), "a").expect("file should be written");
        let snapshot =
            collect_project_snapshot(&root, 8 * 1024).expect("snapshot should be collected");
        assert!(snapshot.content.find("a.rs").unwrap() < snapshot.content.find("z.rs").unwrap());
        fs::remove_dir_all(root).expect("temporary project should be removed");
    }

    #[test]
    fn snapshot_never_exceeds_requested_utf8_byte_budget() {
        let root = temp_root();
        fs::create_dir_all(&root).expect("temp directory should be created");
        fs::write(root.join("source.rs"), "é".repeat(2_000)).expect("file should be written");
        let snapshot = collect_project_snapshot(&root, 512).expect("snapshot should be collected");
        assert!(snapshot.bytes_included <= 512);
        fs::remove_dir_all(root).expect("temporary project should be removed");
    }
}
