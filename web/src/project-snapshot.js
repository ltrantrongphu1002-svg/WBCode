const DEFAULT_LIMITS = Object.freeze({
  maxFiles: 80,
  maxFileBytes: 128 * 1024,
  maxTotalBytes: 2 * 1024 * 1024
});

const SOURCE_EXTENSIONS = new Set([
  ".rs", ".toml", ".json", ".yaml", ".yml", ".md", ".ts", ".tsx",
  ".js", ".jsx", ".mjs", ".cjs", ".py", ".go", ".java", ".kt",
  ".swift", ".c", ".h", ".cc", ".cpp", ".hpp", ".cs", ".php",
  ".rb", ".sh", ".sql", ".html", ".css", ".scss", ".vue",
  ".svelte", ".xml", ".gradle", ".properties"
]);

const SPECIAL_FILES = new Set([
  "Dockerfile", "Makefile", " justfile", ".gitignore",
  ".gitattributes", ".editorconfig", "CMakeLists.txt"
]);

const IGNORED_DIRECTORIES = new Set([
  ".git", ".svn", ".hg", "node_modules", "target", "dist", "build",
  "coverage", ".next", ".nuxt", ".output", ".cache", ".turbo",
  ".venv", "venv", "__pycache__", ".idea", ".gradle", "vendor",
  "Pods", "DerivedData", "bin", "obj"
]);

const SENSITIVE_BASENAMES = /^(?:\.env(?:\..*)?|\.npmrc|\.pypirc|\.netrc|id_rsa.*|id_ed25519.*|.*secret.*|.*credential.*|.*service.?account.*)$/i;
const SENSITIVE_EXTENSIONS = new Set([
  ".pem", ".key", ".p12", ".pfx", ".keystore", ".jks",
  ".sqlite", ".db", ".tfstate"
]);

function normalizeRelativePath(file) {
  const raw = String(file?.webkitRelativePath || file?.name || "");
  return raw.replaceAll("\\", "/").replace(/^\/+/, "");
}

function isAllowedSourceFile(path) {
  const parts = path.split("/").filter(Boolean);
  if (!parts.length || parts.some((part) =>
    part === "." ||
    part === ".." ||
    IGNORED_DIRECTORIES.has(part.toLowerCase())
  )) {
    return false;
  }
  const basename = parts.at(-1);
  if (SENSITIVE_BASENAMES.test(basename) || basename.toLowerCase() === "credentials.json") {
    return false;
  }
  const dot = basename.lastIndexOf(".");
  const extension = dot > 0 ? basename.slice(dot).toLowerCase() : "";
  if (SENSITIVE_EXTENSIONS.has(extension)) return false;
  return SPECIAL_FILES.has(basename) || SOURCE_EXTENSIONS.has(extension);
}

function filePriority(path) {
  const parts = path.split("/");
  const basename = parts.at(-1).toLowerCase();
  if (parts.length === 1 && /^(cargo\.toml|package\.json|pyproject\.toml|go\.mod|pom\.xml|build\.gradle|readme(?:\.md)?)$/.test(basename)) {
    return 0;
  }
  if (/^(src|crates|app|apps|packages|lib|cmd|internal)\//i.test(path)) return 1;
  if (/(^|\/)(tests?|specs?)\//i.test(path) || /\.(test|spec)\.[^.]+$/i.test(path)) return 2;
  if (/^docs?\//i.test(path)) return 4;
  return 3;
}

function normalizeLimit(value, fallback, maximum) {
  const parsed = Number(value);
  if (!Number.isFinite(parsed) || parsed <= 0) return fallback;
  return Math.min(maximum, Math.floor(parsed));
}

/**
 * Build a deterministic, read-only, size-bounded source snapshot from a
 * directory input FileList. Never reads excluded build trees or credentials.
 */
export async function buildProjectSnapshot(fileList, options = {}) {
  const maxFiles = normalizeLimit(options.maxFiles, DEFAULT_LIMITS.maxFiles, 200);
  const maxFileBytes = normalizeLimit(options.maxFileBytes, DEFAULT_LIMITS.maxFileBytes, 512 * 1024);
  const maxTotalBytes = normalizeLimit(options.maxTotalBytes, DEFAULT_LIMITS.maxTotalBytes, 8 * 1024 * 1024);

  const allFiles = Array.from(fileList ?? []);
  const normalizedFiles = allFiles.map((file) => ({
    file,
    path: normalizeRelativePath(file)
  }));
  // webkitdirectory includes the selected directory name in every relative path.
  // Strip that one common root component so root manifests and source paths sort
  // consistently and the prompt receives project-relative paths.
  const firstSegments = normalizedFiles
    .map(({ path }) => path.split("/").filter(Boolean))
    .filter((parts) => parts.length > 1)
    .map((parts) => parts[0]);
  const commonRoot = firstSegments.length === normalizedFiles.length &&
    firstSegments.length > 0 &&
    firstSegments.every((segment) => segment === firstSegments[0])
      ? firstSegments[0]
      : null;

  const candidates = normalizedFiles
    .map(({ file, path }) => ({
      file,
      path: commonRoot && path.startsWith(`${commonRoot}/`)
        ? path.slice(commonRoot.length + 1)
        : path
    }))
    .filter(({ file, path }) => path && Number.isFinite(file?.size) && file.size > 0)
    .filter(({ path }) => isAllowedSourceFile(path))
    .sort((a, b) => filePriority(a.path) - filePriority(b.path) || a.path.localeCompare(b.path));

  const omittedByFilter = allFiles.length - candidates.length;
  let includedBytes = 0;
  let skippedByBudget = 0;
  const sections = [];

  for (const { file, path } of candidates) {
    if (sections.length >= maxFiles || file.size > maxFileBytes) {
      skippedByBudget += 1;
      continue;
    }

    let text;
    try {
      text = await file.text();
    } catch {
      skippedByBudget += 1;
      continue;
    }
    if (typeof text !== "string" || text.includes("\u0000")) {
      skippedByBudget += 1;
      continue;
    }

    const header = `\n\n===== FILE: ${path} =====\n`;
    const bytes = new TextEncoder().encode(header + text).byteLength;
    if (bytes > maxFileBytes || includedBytes + bytes > maxTotalBytes) {
      skippedByBudget += 1;
      continue;
    }
    includedBytes += bytes;
    sections.push(header + text);
  }

  return {
    content: sections.join(""),
    includedFiles: sections.length,
    candidateFiles: candidates.length,
    totalFiles: allFiles.length,
    omittedByFilter,
    skippedByBudget,
    includedBytes,
    limits: { maxFiles, maxFileBytes, maxTotalBytes }
  };
}
