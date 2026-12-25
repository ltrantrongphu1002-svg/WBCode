use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::Serialize;
use tauri::State;
use wb_skills::{SkillStore, SkillSummary};
use wb_tools::{FileEdit, Workspace};

#[derive(Default)]
struct StudioState {
    project: Mutex<Option<PathBuf>>,
}

#[derive(Debug, Serialize)]
struct ProjectInfo {
    name: String,
    root: String,
    files: Vec<FileEntry>,
}

#[derive(Debug, Serialize)]
struct FileEntry {
    path: String,
    directory: bool,
}

#[derive(Debug, Serialize)]
struct SaveInfo {
    path: String,
    written: bool,
    message: String,
}

fn current_project(state: &StudioState) -> Result<PathBuf, String> {
    state
        .project
        .lock()
        .map_err(|_| "project state lock is poisoned".to_owned())?
        .clone()
        .ok_or_else(|| "Chưa mở project. Hãy chọn thư mục project trước.".to_owned())
}

fn workspace(state: &StudioState) -> Result<Workspace, String> {
    Workspace::open(current_project(state)?).map_err(|error| format!("{error:#}"))
}

#[tauri::command]
fn open_project(path: String, state: State<'_, StudioState>) -> Result<ProjectInfo, String> {
    let workspace = Workspace::open(&path).map_err(|error| format!("{error:#}"))?;
    let root = workspace.root().to_path_buf();
    let files = collect_files(&workspace, 1_500).map_err(|error| format!("{error:#}"))?;
    let name = root
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    *state
        .project
        .lock()
        .map_err(|_| "project state lock is poisoned".to_owned())? = Some(root.clone());
    Ok(ProjectInfo {
        name,
        root: root.display().to_string(),
        files,
    })
}

#[tauri::command]
fn list_files(state: State<'_, StudioState>) -> Result<Vec<FileEntry>, String> {
    collect_files(&workspace(&state)?, 1_500).map_err(|error| format!("{error:#}"))
}

#[tauri::command]
fn read_file(path: String, state: State<'_, StudioState>) -> Result<String, String> {
    let snapshot = workspace(&state)?
        .read_text(Path::new(&path))
        .map_err(|error| format!("{error:#}"))?;
    Ok(snapshot.content)
}

#[tauri::command]
fn save_file(
    path: String,
    expected: String,
    content: String,
    state: State<'_, StudioState>,
) -> Result<SaveInfo, String> {
    let edit = FileEdit::replace(path.clone(), expected, content);
    let result = workspace(&state)?
        .apply_edit(&edit)
        .map_err(|error| format!("{error:#}"))?;
    Ok(SaveInfo {
        path,
        written: result.written,
        message: if result.written {
            "Đã lưu; nội dung tại đĩa khớp phiên bản đã mở.".into()
        } else {
            "Không có thay đổi.".into()
        },
    })
}

#[tauri::command]
fn create_file(
    path: String,
    content: String,
    state: State<'_, StudioState>,
) -> Result<SaveInfo, String> {
    let result = workspace(&state)?
        .apply_edit(&FileEdit::create(path.clone(), content))
        .map_err(|error| format!("{error:#}"))?;
    Ok(SaveInfo {
        path,
        written: result.written,
        message: "Đã tạo file mới.".into(),
    })
}

#[tauri::command]
fn skills_list(state: State<'_, StudioState>) -> Result<Vec<SkillSummary>, String> {
    SkillStore::for_project(current_project(&state)?)
        .and_then(|store| store.list())
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
fn skills_read(name: String, state: State<'_, StudioState>) -> Result<String, String> {
    SkillStore::for_project(current_project(&state)?)
        .and_then(|store| store.read(&name))
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
fn skills_install(source: String, state: State<'_, StudioState>) -> Result<SkillSummary, String> {
    let meta = SkillStore::for_project(current_project(&state)?)
        .and_then(|store| store.install_github(&source))
        .map_err(|error| format!("{error:#}"))?;
    Ok(SkillSummary {
        name: meta.name,
        description: meta.description,
        valid: true,
        warning: None,
    })
}

#[tauri::command]
fn skills_remove(name: String, state: State<'_, StudioState>) -> Result<(), String> {
    SkillStore::for_project(current_project(&state)?)
        .and_then(|store| store.remove(&name))
        .map_err(|error| format!("{error:#}"))
}

fn collect_files(workspace: &Workspace, limit: usize) -> anyhow::Result<Vec<FileEntry>> {
    let mut output = Vec::new();
    walk(workspace, workspace.root(), 0, &mut output, limit)?;
    output.sort_by(|a, b| a.path.to_lowercase().cmp(&b.path.to_lowercase()));
    Ok(output)
}

fn walk(
    workspace: &Workspace,
    directory: &Path,
    depth: usize,
    output: &mut Vec<FileEntry>,
    limit: usize,
) -> anyhow::Result<()> {
    if depth > 12 || output.len() >= limit {
        return Ok(());
    }
    let mut children = fs::read_dir(directory)?
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    children.sort_by_key(|entry| entry.file_name());

    for entry in children {
        if output.len() >= limit {
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if should_skip(&name) {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        let relative = path.strip_prefix(workspace.root())?;
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        if kind.is_dir() {
            output.push(FileEntry {
                path: relative_text,
                directory: true,
            });
            walk(workspace, &path, depth + 1, output, limit)?;
        } else if kind.is_file() && workspace.read_text(relative).is_ok() {
            output.push(FileEntry {
                path: relative_text,
                directory: false,
            });
        }
    }
    Ok(())
}

fn should_skip(name: &str) -> bool {
    let value = name.to_ascii_lowercase();
    matches!(
        value.as_str(),
        ".git"
            | ".wb"
            | "target"
            | "node_modules"
            | "vendor"
            | "dist"
            | "build"
            | "coverage"
            | ".cache"
            | ".ssh"
            | ".aws"
            | ".azure"
            | ".kube"
            | ".gnupg"
            | "secrets"
            | "credentials"
            | ".env"
    ) || value.starts_with(".env.")
}

pub fn run() {
    tauri::Builder::default()
        .manage(StudioState::default())
        .invoke_handler(tauri::generate_handler![
            open_project,
            list_files,
            read_file,
            save_file,
            create_file,
            skills_list,
            skills_read,
            skills_install,
            skills_remove
        ])
        .run(tauri::generate_context!())
        .expect("WB Studio failed to start");
}
