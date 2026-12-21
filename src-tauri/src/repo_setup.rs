use serde::Serialize;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const PROJECT_MARKERS: &[(&str, &str)] = &[
    ("package.json", "node"),
    ("Cargo.toml", "cargo"),
    ("pyproject.toml", "python3"),
    ("requirements.txt", "python3"),
    ("go.mod", "go"),
];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RepoSetupReport {
    manifests: Vec<&'static str>,
    tools: Vec<ToolCheck>,
}

#[derive(Serialize)]
struct ToolCheck {
    name: &'static str,
    status: ToolStatus,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum ToolStatus {
    Available,
    Missing,
    Unknown,
}

pub(crate) fn check(path: &Path) -> Result<RepoSetupReport, String> {
    // A linked worktree has a .git file, while a primary checkout usually
    // has a directory. Read only metadata for these fixed names.
    let marker = fs::symlink_metadata(path.join(".git"))
        .map_err(|e| format!("Could not inspect Git checkout: {e}"))?;
    if !marker.is_file() && !marker.is_dir() {
        return Err("Path is not a supported Git checkout root.".into());
    }

    let mut manifests = Vec::new();
    let mut commands = Vec::new();
    for &(name, tool) in PROJECT_MARKERS {
        match fs::symlink_metadata(path.join(name)) {
            Ok(entry) if entry.is_file() => {
                manifests.push(name);
                if !commands.contains(&tool) {
                    commands.push(tool);
                }
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(format!("Could not inspect {name}: {err}")),
        }
    }

    let mut search_dirs = Vec::new();
    if !commands.is_empty() {
        search_dirs.extend(
            std::env::split_paths(crate::doctor::cached_shell_path())
                .filter(|dir| dir.is_absolute()),
        );
    }
    let tools = commands
        .into_iter()
        .map(|name| ToolCheck {
            name,
            status: tool_status(name, &search_dirs),
        })
        .collect();
    Ok(RepoSetupReport { manifests, tools })
}

fn tool_status(name: &str, search_dirs: &[PathBuf]) -> ToolStatus {
    let mut inaccessible = search_dirs.is_empty();
    for dir in search_dirs {
        match fs::metadata(dir.join(name)) {
            Ok(entry) if entry.is_file() && has_execute_permission(&entry) => {
                return ToolStatus::Available;
            }
            Err(err) if err.kind() == ErrorKind::PermissionDenied => inaccessible = true,
            _ => {}
        }
    }
    if inaccessible {
        ToolStatus::Unknown
    } else {
        ToolStatus::Missing
    }
}

#[cfg(unix)]
fn has_execute_permission(entry: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    entry.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn has_execute_permission(_: &fs::Metadata) -> bool {
    true
}
