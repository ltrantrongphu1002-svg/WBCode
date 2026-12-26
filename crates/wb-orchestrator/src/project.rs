//! Deterministic, read-only source snapshot collection for coding tasks.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Serialize;

use anyhow::{Context, Result, ensure};
use wb_index::RustIndex;
use wb_skills::SkillStore;
use wb_tools::{FileSnapshot, is_protected_path};

const MAX_FILES: usize = 180;
const MAX_DISCOVERED_FILES: usize = 2_000;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_FILE_CHARS: usize = 12_000;
const MAX_RUST_INDEX_BYTES: usize = 2 * 1024 * 1024;
const MAX_EDIT_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
const MAX_DEPTH: usize = 10;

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
    ".wb",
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectScale {
    Tiny,
    Small,
    Medium,
    Large,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectProfile {
    pub scale: ProjectScale,
    pub discovered_files: usize,
    pub estimated_source_bytes: u64,
    pub max_files: usize,
    pub source_budget_percent: u8,
    pub skill_budget_percent: u8,
    pub recommended_roles: usize,
    pub context_strategy: &'static str,
}

fn classify_project(file_count: usize, estimated_bytes: u64) -> ProjectProfile {
    let (
        scale,
        max_files,
        source_budget_percent,
        skill_budget_percent,
        recommended_roles,
        strategy,
    ) = if file_count <= 40 && estimated_bytes <= 1 * 1024 * 1024 {
        (
            ProjectScale::Tiny,
            180,
            78,
            12,
            2,
            "Read nearly all source and tests; keep the complete local picture.",
        )
    } else if file_count <= 250 && estimated_bytes <= 16 * 1024 * 1024 {
        (
            ProjectScale::Small,
            140,
            72,
            15,
            3,
            "Broad module scan, dependency manifests, and focused API map.",
        )
    } else if file_count <= 1_000 && estimated_bytes <= 128 * 1024 * 1024 {
        (
            ProjectScale::Medium,
            96,
            65,
            15,
            4,
            "Priority modules plus symbol index; avoid dumping generated or low-value files.",
        )
    } else {
        (
            ProjectScale::Large,
            64,
            55,
            10,
            5,
            "Manifest-first, module/symbol map, then targeted source slices for large repositories.",
        )
    };

    ProjectProfile {
        scale,
        discovered_files: file_count,
        estimated_source_bytes: estimated_bytes,
        max_files,
        source_budget_percent,
        skill_budget_percent,
        recommended_roles,
        context_strategy: strategy,
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ProjectSnapshot {
    pub root: PathBuf,
    pub files_included: usize,
    pub bytes_included: usize,
    pub truncated: bool,
    pub content: String,
    pub rust_index: RustIndex,
    pub file_snapshots: Vec<FileSnapshot>,
    pub skill_context: String,
    pub skills_loaded: usize,
    pub project_profile: ProjectProfile,
}

struct Collector {
    files: Vec<PathBuf>,
    truncated: bool,
}

impl Collector {
    fn walk(&mut self, directory: &Path, depth: usize) -> Result<()> {
        if depth > MAX_DEPTH {
            self.truncated = true;
            return Ok(());
        }

        let mut entries = fs::read_dir(directory)
            .with_context(|| format!("cannot list project directory {}", directory.display()))?
            .collect::<std::io::Result<Vec<_>>>()
            .with_context(|| format!("cannot read entries in {}", directory.display()))?;
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            if self.files.len() >= MAX_DISCOVERED_FILES {
                self.truncated = true;
                break;
            }

            let path = entry.path();
            if is_protected_path(&path) {
                continue;
            }
            let file_type = entry
                .file_type()
                .with_context(|| format!("cannot inspect {}", path.display()))?;
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                let name = entry.file_name();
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
    ensure!(
        !is_protected_path(&canonical_root),
        "project root is inside a protected secret/credential path"
    );

    let mut collector = Collector {
        files: Vec::new(),
        truncated: false,
    };
    collector.walk(&canonical_root, 0)?;
    let discovered_files = collector.files.len();
    let estimated_source_bytes = collector
        .files
        .iter()
        .filter_map(|path| fs::metadata(path).ok())
        .map(|metadata| metadata.len())
        .fold(0u64, u64::saturating_add);
    let project_profile = classify_project(discovered_files, estimated_source_bytes);

    collector.files.sort_by(|left, right| {
        file_priority(left, &canonical_root)
            .cmp(&file_priority(right, &canonical_root))
            .then_with(|| left.cmp(right))
    });
    if collector.files.len() > project_profile.max_files.min(MAX_FILES) {
        collector
            .files
            .truncate(project_profile.max_files.min(MAX_FILES));
        collector.truncated = true;
    }

    let source_budget_bytes =
        max_total_bytes.saturating_mul(project_profile.source_budget_percent as usize) / 100;
    let skill_budget_bytes =
        max_total_bytes.saturating_mul(project_profile.skill_budget_percent as usize) / 100;

    let mut content = String::new();
    let mut bytes_included = 0usize;
    let mut files_included = 0usize;
    let mut rust_index = RustIndex::default();
    let mut rust_index_bytes = 0usize;
    let mut edit_snapshot_bytes = 0usize;
    let mut file_snapshots = Vec::new();

    for path in collector.files {
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => {
                collector.truncated = true;
                continue;
            }
        };
        if metadata.len() > MAX_FILE_BYTES {
            collector.truncated = true;
            continue;
        }

        let file = match File::open(&path) {
            Ok(file) => file,
            Err(_) => {
                collector.truncated = true;
                continue;
            }
        };
        let mut raw = Vec::with_capacity(metadata.len() as usize);
        file.take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut raw)
            .with_context(|| format!("cannot read project file {}", path.display()))?;
        if raw.contains(&0) {
            continue;
        }
        let source = match String::from_utf8(raw) {
            Ok(source) => source,
            Err(_) => continue,
        };
        let relative = path
            .strip_prefix(&canonical_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let rust_index_budget = if project_profile.scale == ProjectScale::Large {
            MAX_RUST_INDEX_BYTES.saturating_mul(2)
        } else {
            MAX_RUST_INDEX_BYTES
        };
        if path.extension().and_then(|extension| extension.to_str()) == Some("rs")
            && rust_index_bytes.saturating_add(source.len()) <= rust_index_budget
        {
            rust_index.index_file(relative.clone(), &source);
            rust_index_bytes = rust_index_bytes.saturating_add(source.len());
        }
        let remaining = source_budget_bytes.saturating_sub(bytes_included);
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
            > source_budget_bytes
        {
            let allowed = source_budget_bytes.saturating_sub(bytes_included + separator_len);
            excerpt = take_utf8_bytes(&excerpt, allowed);
            collector.truncated = true;
        }
        if excerpt.is_empty() {
            break;
        }

        if edit_snapshot_bytes.saturating_add(source.len()) <= MAX_EDIT_SNAPSHOT_BYTES {
            file_snapshots.push(FileSnapshot {
                path: PathBuf::from(&relative),
                content: source.clone(),
                size_bytes: source.len(),
                visible_content: Some(excerpt.clone()),
            });
            edit_snapshot_bytes = edit_snapshot_bytes.saturating_add(source.len());
        } else {
            collector.truncated = true;
        }

        content.push_str(&separator);
        content.push_str(&excerpt);
        bytes_included = bytes_included.saturating_add(separator_len + excerpt.len());
        files_included += 1;

        if bytes_included >= source_budget_bytes {
            collector.truncated = true;
            break;
        }
    }

    let skill_budget = skill_budget_bytes.clamp(0, MAX_SKILL_CONTEXT_BYTES);
    let (skill_context, skills_loaded) = collect_skill_context(&canonical_root, skill_budget)?;

    Ok(ProjectSnapshot {
        root: canonical_root,
        files_included,
        bytes_included,
        truncated: collector.truncated,
        content,
        rust_index,
        file_snapshots,
        skill_context,
        skills_loaded,
        project_profile,
    })
}

const MAX_SKILL_CONTEXT_BYTES: usize = 16 * 1024;
const MAX_SKILLS_PER_PROJECT: usize = 6;
const MAX_SKILL_BYTES: usize = 4 * 1024;

fn collect_skill_context(root: &Path, max_bytes: usize) -> Result<(String, usize)> {
    let store = SkillStore::for_project(root)?;
    let summaries = store.list()?;
    let mut context = String::new();
    let mut loaded = 0usize;

    for skill in summaries
        .into_iter()
        .filter(|item| item.valid)
        .take(MAX_SKILLS_PER_PROJECT)
    {
        let header = format!(
            "\n\n--- SKILL: {} ---\nDescription: {}\n",
            skill.name, skill.description
        );
        let remaining = max_bytes
            .saturating_sub(context.len())
            .saturating_sub(header.len());
        if remaining < 256 {
            break;
        }
        let body = store.read(&skill.name)?;
        let excerpt = take_utf8_bytes(&body, remaining.min(MAX_SKILL_BYTES));
        if excerpt.is_empty() {
            continue;
        }
        context.push_str(&header);
        context.push_str(&excerpt);
        if excerpt.len() < body.len() {
            context.push_str("\n[SKILL INSTRUCTIONS TRUNCATED]");
        }
        loaded += 1;
    }

    Ok((context, loaded))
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
    fn project_profiles_scale_context_strategy_and_role_count() {
        let tiny = classify_project(18, 512 * 1024);
        assert_eq!(tiny.scale, ProjectScale::Tiny);
        assert_eq!(tiny.recommended_roles, 2);
        assert_eq!(tiny.source_budget_percent, 78);

        let small = classify_project(180, 8 * 1024 * 1024);
        assert_eq!(small.scale, ProjectScale::Small);
        assert_eq!(small.recommended_roles, 3);

        let medium = classify_project(700, 70 * 1024 * 1024);
        assert_eq!(medium.scale, ProjectScale::Medium);
        assert_eq!(medium.recommended_roles, 4);

        let large = classify_project(1_500, 400 * 1024 * 1024);
        assert_eq!(large.scale, ProjectScale::Large);
        assert_eq!(large.max_files, 64);
        assert_eq!(large.recommended_roles, 5);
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
        assert!(!snapshot.content.contains("ignored.rs"));
        assert!(!snapshot.content.contains("Cargo.lock"));
        assert_eq!(snapshot.files_included, 2);
        fs::remove_dir_all(root).expect("temporary project should be removed");
    }

    #[test]
    fn snapshot_loads_only_bounded_valid_project_skills() {
        let root = temp_root();
        let skills_root = root.join(".wb").join("skills");
        let skill_dir = skills_root.join("rust-review");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::create_dir_all(skills_root.join("invalid-skill")).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            [
                "---",
                "name: rust-review",
                "description: Review Rust code for correctness and idiomatic patterns.",
                "---",
                "# Review checklist",
                "Check ownership, error handling, tests, and API compatibility.",
            ]
            .join("\n"),
        )
        .unwrap();
        fs::write(
            skills_root.join("invalid-skill").join("SKILL.md"),
            "not a valid skill manifest",
        )
        .unwrap();
        fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();

        let snapshot = collect_project_snapshot(&root, 8 * 1024).unwrap();
        assert_eq!(snapshot.skills_loaded, 1);
        assert!(snapshot.skill_context.contains("Review Rust code"));
        assert!(snapshot.skill_context.contains("ownership"));
        assert!(!snapshot.content.contains("SKILL.md"));
        assert!(!snapshot.content.contains("Review checklist"));
        assert!(snapshot.skill_context.len() <= MAX_SKILL_CONTEXT_BYTES);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshot_root_inside_protected_directory_is_rejected() {
        let base = temp_root();
        let root = base.join("credentials").join("project");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();
        assert!(collect_project_snapshot(&root, 8 * 1024).is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn snapshot_patch_excerpt_exactly_matches_final_context_budget() {
        let root = temp_root();
        fs::create_dir_all(root.join("src")).unwrap();
        let source = format!("pub fn payload() {{ {:?} }}\n", "x".repeat(400));
        fs::write(root.join("src/main.rs"), &source).unwrap();

        let snapshot = collect_project_snapshot(&root, 180).unwrap();
        assert_eq!(snapshot.file_snapshots.len(), 1);
        let marker = "===== FILE: src/main.rs =====\n";
        let shown = snapshot.content.split_once(marker).unwrap().1;
        assert_eq!(
            snapshot.file_snapshots[0].visible_content.as_deref(),
            Some(shown)
        );
        assert_eq!(snapshot.bytes_included, snapshot.content.len());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshot_excludes_secret_paths_and_keeps_exact_patch_sources() {
        let root = temp_root();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("secrets")).unwrap();
        fs::write(root.join("src/main.rs"), "pub fn safe() { 1 }\n").unwrap();
        fs::write(root.join("credentials.json"), r#"{"token":"top-secret"}"#).unwrap();
        fs::write(root.join("secrets/api.json"), r#"{"key":"private-secret"}"#).unwrap();
        fs::write(root.join(".env.local"), "TOKEN=environment-secret").unwrap();

        let snapshot = collect_project_snapshot(&root, 8 * 1024).unwrap();
        assert!(!snapshot.content.contains("top-secret"));
        assert!(!snapshot.content.contains("private-secret"));
        assert!(!snapshot.content.contains("environment-secret"));
        assert_eq!(snapshot.file_snapshots.len(), 1);
        assert_eq!(
            snapshot.file_snapshots[0].path,
            PathBuf::from("src/main.rs")
        );
        assert_eq!(snapshot.file_snapshots[0].content, "pub fn safe() { 1 }\n");
        assert!(
            snapshot.file_snapshots[0]
                .visible_content
                .as_deref()
                .unwrap()
                .contains("pub fn safe()")
        );
        fs::remove_dir_all(root).unwrap();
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
