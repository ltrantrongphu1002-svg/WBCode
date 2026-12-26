//! Offline-first local project search and explicit, cacheable web search.
#![forbid(unsafe_code)]

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    net::IpAddr,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use wb_tools::is_protected_path;

const MAX_QUERY_CHARS: usize = 256;
const MAX_WEB_BYTES: usize = 2 * 1024 * 1024;
const MAX_WEB_RESULTS: usize = 20;
const MAX_CACHE_BYTES: usize = 512 * 1024;
const MAX_LOCAL_FILES: usize = 1_200;
const MAX_LOCAL_FILE_BYTES: u64 = 256 * 1024;
const MAX_LOCAL_INDEX_BYTES: usize = 32 * 1024 * 1024;
const MAX_LOCAL_INDEX_JSON_BYTES: usize = 40 * 1024 * 1024;
const INDEX_VERSION: u32 = 1;
const WEB_CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchResponse {
    pub query: String,
    pub results: Vec<WebSearchResult>,
    pub from_cache: bool,
    pub stale: bool,
    pub searched_at_unix: u64,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalSearchResult {
    pub path: String,
    pub score: u32,
    pub excerpt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectIndexInfo {
    pub project_root: String,
    pub documents: usize,
    pub bytes_indexed: usize,
    pub truncated: bool,
    pub indexed_at_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LocalIndex {
    version: u32,
    project_root: String,
    indexed_at_unix: u64,
    documents: Vec<IndexDocument>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IndexDocument {
    path: String,
    content: String,
}

#[derive(Debug, Default)]
struct IndexCollector {
    documents: Vec<IndexDocument>,
    bytes: usize,
    truncated: bool,
}

impl IndexCollector {
    fn walk(&mut self, root: &Path, directory: &Path, depth: usize) -> Result<()> {
        if depth > 12 || self.documents.len() >= MAX_LOCAL_FILES {
            self.truncated = true;
            return Ok(());
        }

        let mut entries = fs::read_dir(directory)
            .with_context(|| format!("cannot list {}", directory.display()))?
            .collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            if self.documents.len() >= MAX_LOCAL_FILES || self.bytes >= MAX_LOCAL_INDEX_BYTES {
                self.truncated = true;
                break;
            }
            let path = entry.path();
            if is_protected_path(&path) {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if should_skip_directory(&name) {
                    continue;
                }
                self.walk(root, &path, depth + 1)?;
            } else if kind.is_file() && is_indexable_file(&path) {
                let metadata = fs::metadata(&path)?;
                if metadata.len() > MAX_LOCAL_FILE_BYTES {
                    self.truncated = true;
                    continue;
                }
                let remaining = MAX_LOCAL_INDEX_BYTES.saturating_sub(self.bytes);
                if remaining < 256 {
                    self.truncated = true;
                    break;
                }
                let mut raw = Vec::with_capacity(metadata.len() as usize);
                File::open(&path)?
                    .take(MAX_LOCAL_FILE_BYTES.min(remaining as u64) + 1)
                    .read_to_end(&mut raw)?;
                if raw.len() > remaining || raw.contains(&0) {
                    self.truncated = true;
                    continue;
                }
                let Ok(content) = String::from_utf8(raw) else {
                    continue;
                };
                if content.trim().is_empty() {
                    continue;
                }
                let relative = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                self.bytes = self.bytes.saturating_add(content.len());
                self.documents.push(IndexDocument {
                    path: relative,
                    content,
                });
            }
        }
        Ok(())
    }
}

/// Build or rebuild a bounded local index. It works without network access.
pub fn index_project(project_root: impl AsRef<Path>) -> Result<ProjectIndexInfo> {
    let root = canonical_project_root(project_root.as_ref())?;
    let mut collector = IndexCollector::default();
    collector.walk(&root, &root, 0)?;
    collector
        .documents
        .sort_by(|left, right| left.path.cmp(&right.path));

    let indexed_at_unix = now_unix();
    let index = LocalIndex {
        version: INDEX_VERSION,
        project_root: root.display().to_string(),
        indexed_at_unix,
        documents: collector.documents,
    };
    let folder = ensure_search_directory(&root)?;
    let target = folder.join("local-index.json");
    let temp = folder.join(format!(".local-index-{}.tmp", std::process::id()));
    let bytes = serde_json::to_vec(&index)?;
    ensure!(
        bytes.len() <= MAX_LOCAL_INDEX_JSON_BYTES,
        "local index JSON exceeded its size limit"
    );
    write_atomic(&temp, &target, &bytes)?;
    Ok(ProjectIndexInfo {
        project_root: root.display().to_string(),
        documents: index.documents.len(),
        bytes_indexed: collector.bytes,
        truncated: collector.truncated,
        indexed_at_unix,
    })
}

/// Search the local index. If no index exists, a bounded index is built once.
pub fn search_local(
    project_root: impl AsRef<Path>,
    query: &str,
    limit: usize,
) -> Result<Vec<LocalSearchResult>> {
    let query = validate_query(query)?;
    let root = canonical_project_root(project_root.as_ref())?;
    let folder = ensure_search_directory(&root)?;
    let index_path = folder.join("local-index.json");
    if !index_path.exists() {
        index_project(&root)?;
    }
    let metadata = fs::metadata(&index_path)?;
    ensure!(
        metadata.len() <= MAX_LOCAL_INDEX_JSON_BYTES as u64,
        "local index exceeded its size limit"
    );
    let mut raw = Vec::new();
    File::open(&index_path)?
        .take(MAX_LOCAL_INDEX_JSON_BYTES as u64 + 1)
        .read_to_end(&mut raw)?;
    ensure!(
        raw.len() <= MAX_LOCAL_INDEX_JSON_BYTES,
        "local index exceeded its size limit"
    );
    let index: LocalIndex =
        serde_json::from_slice(&raw).context("local index is corrupt; rebuild it")?;
    ensure!(
        index.version == INDEX_VERSION,
        "local index version is outdated; rebuild it"
    );
    ensure!(
        index.project_root == root.display().to_string(),
        "local index belongs to a different project"
    );

    let terms = query_terms(&query);
    if terms.is_empty() {
        bail!("query must contain at least one searchable term");
    }
    let phrase = query.to_ascii_lowercase();
    let mut hits = Vec::new();
    for document in index.documents {
        let lower = document.content.to_ascii_lowercase();
        let path_lower = document.path.to_ascii_lowercase();
        let mut score = 0u32;
        for term in &terms {
            score = score
                .saturating_add((lower.matches(term).count().min(100) as u32).saturating_mul(3));
            if path_lower.contains(term) {
                score = score.saturating_add(8);
            }
        }
        if lower.contains(&phrase) {
            score = score.saturating_add(12);
        }
        if score == 0 {
            continue;
        }
        hits.push(LocalSearchResult {
            path: document.path,
            score,
            excerpt: excerpt_for(&document.content, &terms),
        });
    }
    hits.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| left.path.cmp(&right.path))
    });
    hits.truncate(limit.clamp(1, 100));
    Ok(hits)
}

/// Search DuckDuckGo's public HTML endpoint over HTTPS. Result pages are not fetched.
/// If offline is true, this function reads only the project's existing web cache.
pub fn search_web(
    project_root: impl AsRef<Path>,
    query: &str,
    offline: bool,
) -> Result<WebSearchResponse> {
    let query = validate_query(query)?;
    let root = canonical_project_root(project_root.as_ref())?;
    let folder = ensure_search_directory(&root)?.join("web-cache");
    ensure_safe_directory(&folder)?;
    let cache_path = folder.join(format!("{}.json", stable_hash(query.as_bytes())));

    let cached = read_cached_response(&cache_path, &query).ok();
    if offline {
        return cached
            .map(|mut response| {
                response.from_cache = true;
                response.stale = is_stale(response.searched_at_unix);
                response.status = "offline_cache".to_owned();
                response
            })
            .ok_or_else(|| anyhow::anyhow!("offline mode: no cached web results for this query"));
    }

    match fetch_duckduckgo(&query) {
        Ok(results) => {
            let response = WebSearchResponse {
                query: query.clone(),
                results,
                from_cache: false,
                stale: false,
                searched_at_unix: now_unix(),
                status: "online".to_owned(),
            };
            let encoded = serde_json::to_vec(&response)?;
            if encoded.len() <= MAX_CACHE_BYTES {
                let temp = folder.join(format!(".{}.tmp", std::process::id()));
                let _ = write_atomic(&temp, &cache_path, &encoded);
            }
            Ok(response)
        }
        Err(error) => {
            if let Some(mut response) = cached {
                response.from_cache = true;
                response.stale = is_stale(response.searched_at_unix);
                response.status = format!("network_unavailable_cache_fallback: {error:#}");
                Ok(response)
            } else {
                Err(error.context("web search unavailable and no cached results exist"))
            }
        }
    }
}

fn fetch_duckduckgo(query: &str) -> Result<Vec<WebSearchResult>> {
    let url = format!(
        "https://html.duckduckgo.com/html/?q={}",
        percent_encode_query(query)
    );
    let config = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(15)))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent
        .get(&url)
        .header("User-Agent", "WBCode-LocalSearch/0.1")
        .header("Accept", "text/html")
        .call()
        .context("DuckDuckGo request failed")?;
    let mut html = String::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_WEB_BYTES as u64 + 1)
        .read_to_string(&mut html)?;
    ensure!(
        html.len() <= MAX_WEB_BYTES,
        "web search response exceeded 2 MiB"
    );
    let results = parse_duckduckgo_html(&html);
    ensure!(
        !results.is_empty(),
        "search provider returned no parseable public results"
    );
    Ok(results)
}

fn parse_duckduckgo_html(html: &str) -> Vec<WebSearchResult> {
    let mut results = Vec::new();
    let mut cursor = 0usize;
    while results.len() < MAX_WEB_RESULTS {
        let Some(relative) = html[cursor..].find("result__a") else {
            break;
        };
        let marker = cursor + relative;
        let Some(anchor_start) = html[..marker].rfind("<a ") else {
            cursor = marker + "result__a".len();
            continue;
        };
        let Some(tag_end_relative) = html[anchor_start..].find('>') else {
            break;
        };
        let tag_end = anchor_start + tag_end_relative;
        let anchor_tag = &html[anchor_start..=tag_end];
        let Some(href) = read_html_attribute(anchor_tag, "href") else {
            cursor = tag_end + 1;
            continue;
        };
        let Some(anchor_end_relative) = html[tag_end + 1..].find("</a>") else {
            break;
        };
        let anchor_end = tag_end + 1 + anchor_end_relative;
        let title = strip_html(&html[tag_end + 1..anchor_end]);
        cursor = anchor_end + 4;
        let Some(url) =
            unwrap_duckduckgo_redirect(&href).and_then(|item| sanitize_public_url(&item))
        else {
            continue;
        };
        if title.is_empty() {
            continue;
        }

        let snippet = extract_result_snippet(&html[cursor..]);
        results.push(WebSearchResult {
            title,
            url,
            snippet,
            source: "DuckDuckGo".to_owned(),
        });
    }
    results
}

fn read_html_attribute(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let start = tag.find(&needle)? + needle.len();
    let remaining = tag[start..].trim_start();
    let quote = remaining.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let value_start = 1;
    let value_end = remaining[value_start..].find(quote)? + value_start;
    Some(decode_html_entities(&remaining[value_start..value_end]))
}

fn extract_result_snippet(html: &str) -> String {
    let Some(marker) = html.find("result__snippet") else {
        return String::new();
    };
    let Some(open_relative) = html[..marker].rfind('<') else {
        return String::new();
    };
    let Some(open_end_relative) = html[marker..].find('>') else {
        return String::new();
    };
    let start = marker + open_end_relative + 1;
    let Some(close_relative) = html[start..].find("</") else {
        return String::new();
    };
    let _ = open_relative;
    strip_html(&html[start..start + close_relative])
}

fn strip_html(value: &str) -> String {
    let mut plain = String::new();
    let mut inside_tag = false;
    for character in value.chars() {
        match character {
            '<' => inside_tag = true,
            '>' => inside_tag = false,
            _ if !inside_tag => plain.push(character),
            _ => {}
        }
    }
    decode_html_entities(&plain)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(500)
        .collect()
}

fn decode_html_entities(value: &str) -> String {
    value
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn unwrap_duckduckgo_redirect(value: &str) -> Option<String> {
    let value = value.replace("&amp;", "&");
    let absolute = if value.starts_with("//") {
        format!("https:{value}")
    } else {
        value
    };
    let remainder = absolute.strip_prefix("https://")?;
    let (authority, path_and_query) = remainder.split_once('/')?;
    if authority.eq_ignore_ascii_case("duckduckgo.com") && path_and_query.starts_with("l/") {
        let query = path_and_query.split_once('?')?.1;
        for pair in query.split('&') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            if key == "uddg" {
                return percent_decode(value);
            }
        }
        return None;
    }
    Some(absolute)
}

/// Only public HTTPS destinations are exposed to the UI; WB Code never fetches result URLs.
pub fn sanitize_public_url(value: &str) -> Option<String> {
    let value = decode_html_entities(value.trim());
    let value = if value.starts_with("//") {
        format!("https:{value}")
    } else {
        value
    };
    let remainder = value.strip_prefix("https://")?;
    let authority = remainder.split(['/', '?', '#']).next()?;
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority.starts_with('[')
        || authority.ends_with('.')
    {
        return None;
    }
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => {
            if port.is_empty() || port != "443" || port.contains(':') {
                return None;
            }
            (host, Some(port))
        }
        None => (authority, None),
    };
    let host = host.to_ascii_lowercase();
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".lan")
        || host.ends_with(".home")
        || host.parse::<IpAddr>().is_ok()
        || host.chars().any(|character| {
            !(character.is_ascii_alphanumeric() || character == '.' || character == '-')
        })
    {
        return None;
    }
    let labels = host.split('.').collect::<Vec<_>>();
    if labels.len() < 2
        || labels.iter().any(|label| {
            label.is_empty() || label.starts_with('-') || label.ends_with('-') || label.len() > 63
        })
        || port.is_some_and(|port| port != "443")
    {
        return None;
    }
    Some(value)
}

fn validate_query(query: &str) -> Result<String> {
    let query = query.trim();
    ensure!(!query.is_empty(), "search query must not be empty");
    ensure!(
        query.chars().count() <= MAX_QUERY_CHARS,
        "search query is longer than 256 characters"
    );
    ensure!(
        !query.chars().any(char::is_control),
        "search query contains control characters"
    );
    Ok(query.to_owned())
}

fn query_terms(query: &str) -> Vec<String> {
    query
        .split(|character: char| !character.is_alphanumeric())
        .filter(|term| term.chars().count() >= 2)
        .map(str::to_ascii_lowercase)
        .collect()
}

fn excerpt_for(content: &str, terms: &[String]) -> String {
    let lower = content.to_ascii_lowercase();
    let position = terms
        .iter()
        .filter_map(|term| lower.find(term))
        .min()
        .unwrap_or(0);
    let start = content
        .char_indices()
        .map(|(index, _)| index)
        .filter(|index| *index <= position)
        .next_back()
        .unwrap_or(0);
    let mut excerpt: String = content[start..]
        .chars()
        .take(320)
        .collect::<String>()
        .replace('\n', " ");
    if start > 0 {
        excerpt.insert(0, '…');
    }
    excerpt
}

fn should_skip_directory(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".wb"
            | "target"
            | "node_modules"
            | "vendor"
            | "dist"
            | "build"
            | "coverage"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".next"
            | ".nuxt"
            | ".cache"
            | ".ssh"
            | ".aws"
            | ".azure"
            | ".kube"
            | ".gnupg"
            | "secrets"
            | "credentials"
            | "pods"
            | "third_party"
            | "out"
    ) || (name.starts_with('.') && name != ".github")
}

fn is_indexable_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if name.to_ascii_lowercase().starts_with(".env") || is_protected_path(path) {
        return false;
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "rs" | "md"
            | "txt"
            | "toml"
            | "json"
            | "yaml"
            | "yml"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "swift"
            | "cs"
            | "php"
            | "rb"
            | "sh"
            | "sql"
            | "html"
            | "css"
            | "scss"
            | "vue"
            | "svelte"
    ) || matches!(
        name,
        "Cargo.toml"
            | "package.json"
            | "pyproject.toml"
            | "requirements.txt"
            | "Makefile"
            | "Dockerfile"
    )
}

fn canonical_project_root(path: &Path) -> Result<PathBuf> {
    let root = path
        .canonicalize()
        .with_context(|| format!("project path does not exist: {}", path.display()))?;
    ensure!(root.is_dir(), "project path must be a directory");
    ensure!(
        !is_protected_path(&root),
        "project root is in a protected directory"
    );
    Ok(root)
}

fn ensure_safe_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "{} must be a real directory, not a symlink",
            path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(path)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn ensure_search_directory(root: &Path) -> Result<PathBuf> {
    let wb = root.join(".wb");
    ensure_safe_directory(&wb)?;
    let search = wb.join("search");
    ensure_safe_directory(&search)?;
    let canonical = search.canonicalize()?;
    ensure!(
        canonical.starts_with(root),
        "search cache escapes project root"
    );
    Ok(canonical)
}

fn read_cached_response(path: &Path, query: &str) -> Result<WebSearchResponse> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "web cache entry must be a regular file"
    );
    ensure!(
        metadata.len() <= MAX_CACHE_BYTES as u64,
        "web cache entry is too large"
    );
    let bytes = fs::read(path)?;
    let response: WebSearchResponse = serde_json::from_slice(&bytes)?;
    ensure!(response.query == query, "web cache query mismatch");
    Ok(response)
}

fn write_atomic(temp: &Path, target: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(temp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    match fs::rename(temp, target) {
        Ok(()) => Ok(()),
        Err(error) if target.exists() => {
            let _ = fs::remove_file(temp);
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

fn is_stale(searched_at: u64) -> bool {
    now_unix().saturating_sub(searched_at) > WEB_CACHE_TTL.as_secs()
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

fn stable_hash(bytes: &[u8]) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn percent_encode_query(query: &str) -> String {
    let mut output = String::new();
    for byte in query.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                output.push(char::from(byte));
            }
            b' ' => output.push('+'),
            _ => output.push_str(&format!("%{byte:02X}")),
        }
    }
    output
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let high = (bytes[index + 1] as char).to_digit(16)?;
            let low = (bytes[index + 2] as char).to_digit(16)?;
            output.push((high * 16 + low) as u8);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("wb-search-test-{}-{nonce}", std::process::id()))
    }

    #[test]
    fn url_filter_rejects_ipv6_private_and_nonstandard_hosts() {
        assert!(sanitize_public_url("https://[::1]/admin").is_none());
        assert!(sanitize_public_url("https://[fd00::1]/private").is_none());
        assert!(sanitize_public_url("https://10.0.0.5/metadata").is_none());
        assert!(sanitize_public_url("https://example.com:8443/").is_none());
        assert!(sanitize_public_url("https://-bad.example/").is_none());
        assert!(sanitize_public_url("https://example..com/").is_none());
    }

    #[test]
    fn duckduckgo_redirect_urls_are_unwrapped_before_validation() {
        let raw = "//duckduckgo.com/l/?uddg=https%3A%2F%2Fdocs.rs%2Fureq%2Flatest&rut=abc";
        let decoded = unwrap_duckduckgo_redirect(raw).unwrap();
        assert_eq!(decoded, "https://docs.rs/ureq/latest");
        assert_eq!(
            sanitize_public_url(&decoded).as_deref(),
            Some("https://docs.rs/ureq/latest")
        );
    }

    #[test]
    fn url_filter_accepts_public_https_only() {
        assert!(sanitize_public_url("https://docs.rs/ureq/latest").is_some());
        assert!(sanitize_public_url("https://example.com:443/page").is_some());
        assert!(sanitize_public_url("http://example.com").is_none());
        assert!(sanitize_public_url("https://127.0.0.1/admin").is_none());
        assert!(sanitize_public_url("https://192.168.1.10/internal").is_none());
        assert!(sanitize_public_url("https://router.local").is_none());
        assert!(sanitize_public_url("https://user:pass@example.com").is_none());
        assert!(sanitize_public_url("https://example.com:8443/admin").is_none());
    }

    #[test]
    fn html_parser_extracts_and_filters_public_result_links() {
        let html = r#"
          <div class="result">
            <a rel="nofollow" class="result__a" href="https://docs.rs/ureq/latest">ureq docs</a>
            <a class="result__snippet">A safe HTTP client.</a>
          </div>
          <div class="result">
            <a class="result__a" href="https://127.0.0.1/private">local service</a>
          </div>
        "#;
        let results = parse_duckduckgo_html(html);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://docs.rs/ureq/latest");
        assert_eq!(results[0].title, "ureq docs");
    }

    #[test]
    fn local_index_finds_documents_and_skips_secret_paths() {
        let root = temp_root();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("secrets")).unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "pub fn offline_search() { /* local index */ }\n",
        )
        .unwrap();
        fs::write(
            root.join("secrets/notes.txt"),
            "private credential hunting\n",
        )
        .unwrap();

        let info = index_project(&root).unwrap();
        assert_eq!(info.documents, 1);
        let hits = search_local(&root, "offline search", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "src/lib.rs");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn offline_web_mode_reads_cached_results_without_network() {
        let root = temp_root();
        let cache = ensure_search_directory(&root).unwrap().join("web-cache");
        ensure_safe_directory(&cache).unwrap();
        let response = WebSearchResponse {
            query: "rust ureq".to_owned(),
            results: vec![WebSearchResult {
                title: "ureq docs".to_owned(),
                url: "https://docs.rs/ureq/latest".to_owned(),
                snippet: "HTTP client documentation".to_owned(),
                source: "fixture".to_owned(),
            }],
            from_cache: false,
            stale: false,
            searched_at_unix: now_unix(),
            status: "online".to_owned(),
        };
        let bytes = serde_json::to_vec(&response).unwrap();
        let path = cache.join(format!("{}.json", stable_hash(b"rust ureq")));
        fs::write(path, bytes).unwrap();

        let output = search_web(&root, "rust ureq", true).unwrap();
        assert!(output.from_cache);
        assert_eq!(output.results.len(), 1);
        assert_eq!(output.status, "offline_cache");
        fs::remove_dir_all(root).unwrap();
    }
}
