//! Project-local Agent Skills installer and discovery.
//! Skill bundles are instruction/data only: WB Code never executes bundled scripts.
#![forbid(unsafe_code)]

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::Value;

const MAX_MANIFEST: usize = 128 * 1024;
const MAX_FILE: usize = 128 * 1024;
const MAX_TOTAL: usize = 2 * 1024 * 1024;
const MAX_FILES: usize = 128;
const MAX_TREE: usize = 4 * 1024 * 1024;
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillMetadata {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub valid: bool,
    pub warning: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SkillStore {
    root: PathBuf,
}

impl SkillStore {
    /// Open .wb/skills inside an existing project.
    pub fn for_project(project: impl AsRef<Path>) -> Result<Self> {
        let project = project
            .as_ref()
            .canonicalize()
            .with_context(|| format!("cannot resolve project {}", project.as_ref().display()))?;
        ensure!(project.is_dir(), "project root is not a directory");
        let wb = project.join(".wb");
        reject_symlink_if_present(&wb)?;
        fs::create_dir_all(&wb)?;
        let root = wb.join("skills");
        reject_symlink_if_present(&root)?;
        fs::create_dir_all(&root)?;
        let root = root.canonicalize()?;
        ensure!(
            root.starts_with(&project),
            "skills directory escapes project"
        );
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Metadata-only discovery; broken skill folders are returned with warnings.
    pub fn list(&self) -> Result<Vec<SkillSummary>> {
        let mut output = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if !kind.is_dir() || kind.is_symlink() {
                continue;
            }
            let folder = entry.file_name().to_string_lossy().into_owned();
            match self.read_metadata(&folder) {
                Ok(meta) => output.push(SkillSummary {
                    name: meta.name,
                    description: meta.description,
                    valid: true,
                    warning: None,
                }),
                Err(error) => output.push(SkillSummary {
                    name: folder,
                    description: "SKILL.md không hợp lệ hoặc không đọc được.".into(),
                    valid: false,
                    warning: Some(format!("{error:#}")),
                }),
            }
        }
        output.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(output)
    }

    pub fn read(&self, name: &str) -> Result<String> {
        let path = self.skill_dir(name)?.join("SKILL.md");
        let info = fs::symlink_metadata(&path)
            .with_context(|| format!("skill '{name}' thiếu SKILL.md"))?;
        ensure!(
            info.is_file() && !info.file_type().is_symlink(),
            "SKILL.md must be a regular file"
        );
        ensure!(info.len() <= MAX_MANIFEST as u64, "SKILL.md vượt 128 KiB");
        let mut content = String::new();
        File::open(path)?.read_to_string(&mut content)?;
        parse_manifest(&content, name)?;
        Ok(content)
    }

    /// Install from a public GitHub tree URL. Files are bounded text assets and remain inert.
    pub fn install_github(&self, url: &str) -> Result<SkillMetadata> {
        let source = GithubSource::parse(url)?;
        let api = format!(
            "https://api.github.com/repos/{}/{}/git/trees/{}?recursive=1",
            source.owner, source.repo, source.branch
        );
        let tree_text = http_text(&api, MAX_TREE)?;
        let tree: Value =
            serde_json::from_str(&tree_text).context("GitHub tree JSON không hợp lệ")?;
        ensure!(
            tree.get("truncated").and_then(Value::as_bool) != Some(true),
            "GitHub trả về cây repository bị cắt; hãy chọn thư mục skill cụ thể hơn"
        );
        let items = tree
            .get("tree")
            .and_then(Value::as_array)
            .context("GitHub response thiếu tree[]")?;
        let prefix = format!("{}/", source.path);
        let mut paths = Vec::new();
        for item in items {
            let Some(path) = item.get("path").and_then(Value::as_str) else {
                continue;
            };
            let Some(relative) = path.strip_prefix(&prefix) else {
                continue;
            };
            if relative.is_empty() || item.get("type").and_then(Value::as_str) != Some("blob") {
                continue;
            }
            ensure!(
                item.get("mode").and_then(Value::as_str) != Some("120000"),
                "skill bundle chứa symbolic link"
            );
            validate_relative(relative)?;
            ensure!(
                is_supported_text(relative),
                "không hỗ trợ file nhị phân/định dạng: {relative}"
            );
            paths.push(relative.to_owned());
        }
        paths.sort();
        paths.dedup();
        ensure!(
            !paths.is_empty() && paths.len() <= MAX_FILES,
            "skill cần có 1-128 file văn bản"
        );
        ensure!(
            paths.iter().any(|path| path == "SKILL.md"),
            "thư mục GitHub phải có SKILL.md ở cấp gốc"
        );

        let name = source.path.rsplit('/').next().context("skill path rỗng")?;
        validate_name(name)?;
        let destination = self.root.join(name);
        ensure!(
            !destination.exists(),
            "skill '{name}' đã tồn tại; hãy gỡ trước khi cài lại"
        );
        let temporary = self.root.join(format!(
            ".{name}.installing-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&temporary)?;

        let result = (|| -> Result<SkillMetadata> {
            let mut total = 0usize;
            for relative in &paths {
                let repository_path = format!("{}/{}", source.path, relative);
                let raw_url = format!(
                    "https://raw.githubusercontent.com/{}/{}/{}/{}",
                    source.owner, source.repo, source.branch, repository_path
                );
                let content = http_text(&raw_url, MAX_FILE)?;
                total = total.saturating_add(content.len());
                ensure!(total <= MAX_TOTAL, "skill bundle vượt 2 MiB");
                let output = safe_join(&temporary, relative)?;
                if let Some(parent) = output.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&output)?;
                file.write_all(content.as_bytes())?;
                file.sync_all()?;
            }
            let manifest = fs::read_to_string(temporary.join("SKILL.md"))?;
            let metadata = parse_manifest(&manifest, name)?;
            fs::rename(&temporary, &destination)
                .with_context(|| format!("không thể cài skill vào {}", destination.display()))?;
            Ok(metadata)
        })();

        if result.is_err() {
            let _ = remove_tree(&temporary);
        }
        result
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        let path = self.skill_dir(name)?;
        remove_tree(&path)
    }

    fn read_metadata(&self, name: &str) -> Result<SkillMetadata> {
        let path = self.skill_dir(name)?.join("SKILL.md");
        let info = fs::symlink_metadata(&path)?;
        ensure!(
            info.is_file() && !info.file_type().is_symlink(),
            "SKILL.md phải là file thường"
        );
        ensure!(info.len() <= MAX_MANIFEST as u64, "SKILL.md vượt giới hạn");
        parse_manifest(&fs::read_to_string(path)?, name)
    }

    fn skill_dir(&self, name: &str) -> Result<PathBuf> {
        validate_name(name)?;
        let path = self.root.join(name);
        let info =
            fs::symlink_metadata(&path).with_context(|| format!("skill '{name}' chưa được cài"))?;
        ensure!(
            info.is_dir() && !info.file_type().is_symlink(),
            "skill path không phải thư mục an toàn"
        );
        let canonical = path.canonicalize()?;
        ensure!(
            canonical.starts_with(&self.root),
            "skill path thoát khỏi skills root"
        );
        Ok(canonical)
    }
}

struct GithubSource {
    owner: String,
    repo: String,
    branch: String,
    path: String,
}

impl GithubSource {
    fn parse(value: &str) -> Result<Self> {
        ensure!(
            value.starts_with("https://github.com/"),
            "chỉ chấp nhận link HTTPS github.com"
        );
        ensure!(
            !value.contains('?') && !value.contains('#'),
            "không chấp nhận query hoặc fragment"
        );
        let parts: Vec<_> = value.trim_end_matches('/').split('/').collect();
        ensure!(
            parts.len() >= 8
                && parts[0] == "https:"
                && parts[2] == "github.com"
                && parts[5] == "tree",
            "dùng URL https://github.com/OWNER/REPO/tree/BRANCH/SKILL_PATH"
        );
        let owner = parts[3];
        let repo = parts[4].strip_suffix(".git").unwrap_or(parts[4]);
        let branch = parts[6];
        for (label, item) in [("owner", owner), ("repo", repo), ("branch", branch)] {
            ensure!(
                !item.is_empty()
                    && item
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || "._-".contains(ch)),
                "GitHub {label} không hợp lệ"
            );
        }
        let path = parts[7..].join("/");
        validate_relative(&format!("{path}/SKILL.md"))?;
        Ok(Self {
            owner: owner.into(),
            repo: repo.into(),
            branch: branch.into(),
            path,
        })
    }
}

fn http_text(url: &str, limit: usize) -> Result<String> {
    let config = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(30)))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent
        .get(url)
        .header("User-Agent", "WBCode-Skills/0.1")
        .header("Accept", "application/vnd.github+json")
        .call()
        .with_context(|| format!("tải thất bại: {url}"))?;
    let mut body = String::new();
    response
        .body_mut()
        .as_reader()
        .take(limit as u64 + 1)
        .read_to_string(&mut body)?;
    ensure!(body.len() <= limit, "response vượt giới hạn {limit} bytes");
    Ok(body)
}

/// Validate the standard Agent Skills YAML frontmatter and folder identity.
pub fn parse_manifest(content: &str, folder: &str) -> Result<SkillMetadata> {
    ensure!(content.len() <= MAX_MANIFEST, "SKILL.md vượt 128 KiB");
    let mut lines = content.lines();
    ensure!(
        lines.next().map(str::trim) == Some("---"),
        "SKILL.md phải bắt đầu bằng YAML frontmatter"
    );
    let mut fields = std::collections::BTreeMap::<String, String>::new();
    let mut block: Option<String> = None;
    let mut block_lines = Vec::new();
    let mut closed = false;
    for line in &mut lines {
        if line.trim() == "---" {
            closed = true;
            break;
        }
        if let Some(key) = &block {
            if line.starts_with(' ') || line.starts_with(char::from(9)) || line.trim().is_empty() {
                block_lines.push(line.trim());
                continue;
            }
            insert_frontmatter_field(
                &mut fields,
                key.clone(),
                block_lines.join(" ").trim().to_owned(),
            )?;
            block = None;
            block_lines.clear();
        }
        let (key, value) = line
            .split_once(':')
            .context("dòng YAML frontmatter không hợp lệ")?;
        let key = key.trim();
        ensure!(
            !key.is_empty()
                && key
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-'),
            "tên field YAML không hợp lệ"
        );
        let value = value.trim();
        if value == ">" || value == "|" {
            block = Some(key.to_owned());
        } else {
            insert_frontmatter_field(&mut fields, key.to_owned(), parse_yaml_scalar(value)?)?;
        }
    }
    if let Some(key) = block {
        insert_frontmatter_field(&mut fields, key, block_lines.join(" ").trim().to_owned())?;
    }
    ensure!(closed, "YAML frontmatter thiếu dấu đóng ---");
    ensure!(
        lines.any(|line| !line.trim().is_empty()),
        "phần hướng dẫn skill không được rỗng"
    );

    let name = fields.remove("name").context("thiếu field name")?;
    let description = fields
        .remove("description")
        .context("thiếu field description")?;
    validate_name(&name)?;
    ensure!(
        name == folder,
        "name '{name}' phải trùng với thư mục '{folder}'"
    );
    ensure!(
        !description.trim().is_empty() && description.chars().count() <= 1024,
        "description phải dài 1-1024 ký tự"
    );
    Ok(SkillMetadata {
        name,
        description: description.trim().to_owned(),
        license: fields.remove("license"),
        compatibility: fields.remove("compatibility"),
    })
}

fn insert_frontmatter_field(
    fields: &mut std::collections::BTreeMap<String, String>,
    key: String,
    value: String,
) -> Result<()> {
    ensure!(
        !fields.contains_key(&key),
        "duplicate YAML frontmatter field: {key}"
    );
    fields.insert(key, value);
    Ok(())
}

fn parse_yaml_scalar(value: &str) -> Result<String> {
    if value.starts_with('"') {
        return serde_json::from_str(value).context("chuỗi YAML double-quoted không hợp lệ");
    }
    let quote = char::from(39);
    if value.starts_with(quote) && value.ends_with(quote) && value.len() >= 2 {
        return Ok(value[1..value.len() - 1].replace("''", "'"));
    }
    Ok(value.to_owned())
}

fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 64
            && !name.starts_with('-')
            && !name.ends_with('-')
            && !name.contains("--")
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "skill name phải gồm 1-64 ký tự a-z, 0-9, gạch đơn"
    );
    Ok(())
}

fn validate_relative(value: &str) -> Result<()> {
    ensure!(!value.is_empty(), "đường dẫn skill rỗng");
    for part in Path::new(value).components() {
        match part {
            Component::Normal(segment) => {
                let segment = segment.to_string_lossy();
                ensure!(!segment.starts_with('.'), "không chấp nhận hidden path");
                ensure!(
                    segment
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || "._-".contains(ch)),
                    "đường dẫn có ký tự không hỗ trợ"
                );
            }
            _ => bail!("đường dẫn tuyệt đối hoặc traversal không được phép"),
        }
    }
    Ok(())
}

fn is_supported_text(path: &str) -> bool {
    path == "SKILL.md"
        || Path::new(path)
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "md" | "txt"
                        | "json"
                        | "yaml"
                        | "yml"
                        | "toml"
                        | "sh"
                        | "py"
                        | "js"
                        | "ts"
                        | "rs"
                        | "html"
                        | "css"
                        | "svg"
                )
            })
            .unwrap_or(false)
}

fn safe_join(root: &Path, relative: &str) -> Result<PathBuf> {
    validate_relative(relative)?;
    let mut output = root.to_path_buf();
    for part in Path::new(relative).components() {
        if let Component::Normal(segment) = part {
            output.push(segment);
        }
    }
    ensure!(output.starts_with(root), "skill file escaped root");
    Ok(output)
}

fn reject_symlink_if_present(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(info) => {
            ensure!(
                !info.file_type().is_symlink(),
                "{} không được là symlink",
                path.display()
            );
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn remove_tree(path: &Path) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    ensure!(!info.file_type().is_symlink(), "từ chối đi theo symlink");
    if info.is_dir() {
        for entry in fs::read_dir(path)? {
            remove_tree(&entry?.path())?;
        }
        fs::remove_dir(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(name: &str) -> String {
        [
            "---".to_owned(),
            format!("name: {name}"),
            "description: A focused coding skill.".to_owned(),
            "license: MIT".to_owned(),
            "---".to_owned(),
            "# Instructions".to_owned(),
            "Do work safely.".to_owned(),
        ]
        .join("\n")
    }

    #[test]
    fn accepts_standard_manifest() {
        let parsed = parse_manifest(&manifest("rust-review"), "rust-review").unwrap();
        assert_eq!(parsed.name, "rust-review");
        assert_eq!(parsed.license.as_deref(), Some("MIT"));
    }

    #[test]
    fn accepts_block_and_quoted_descriptions() {
        let value = [
            "---",
            "name: web-audit",
            "description: >",
            "  Review browser security",
            "  and performance.",
            "---",
            "# Body",
        ]
        .join("\n");
        assert_eq!(
            parse_manifest(&value, "web-audit").unwrap().description,
            "Review browser security and performance."
        );

        let quoted = [
            "---",
            "name: rust-review",
            r#"description: "A: good skill""#,
            "---",
            "# Body",
        ]
        .join("\n");
        assert_eq!(
            parse_manifest(&quoted, "rust-review").unwrap().description,
            "A: good skill"
        );
    }

    #[test]
    fn rejects_duplicate_frontmatter_fields() {
        let duplicate = [
            "---",
            "name: rust-review",
            "name: other",
            "description: A valid skill.",
            "---",
            "# Body",
        ]
        .join("\n");
        assert!(parse_manifest(&duplicate, "rust-review").is_err());
    }

    #[test]
    fn rejects_mismatch_empty_body_and_invalid_name() {
        assert!(parse_manifest(&manifest("rust-review"), "other").is_err());
        assert!(parse_manifest(&manifest("Rust"), "Rust").is_err());
        let empty_body = ["---", "name: x", "description: y", "---", ""].join("\n");
        assert!(parse_manifest(&empty_body, "x").is_err());
    }

    #[test]
    fn rejects_traversal_and_hidden_paths() {
        assert!(validate_relative("../SKILL.md").is_err());
        assert!(validate_relative("refs/.secret").is_err());
        assert!(validate_relative("refs/guide.md").is_ok());
    }

    #[test]
    fn validates_explicit_github_tree_urls() {
        assert!(
            GithubSource::parse("https://github.com/acme/tools/tree/main/skills/rust-review")
                .is_ok()
        );
        assert!(GithubSource::parse("http://github.com/acme/tools/tree/main/skill").is_err());
        assert!(GithubSource::parse("https://example.com/skill").is_err());
        assert!(GithubSource::parse("https://github.com/acme/tools/tree/main/skill?q=1").is_err());
    }
}
