mod app_state;
pub(crate) mod backup;
pub(crate) mod capabilities;
pub(crate) mod db;
pub(crate) mod detectors;
pub(crate) mod doctor;
pub(crate) mod engine;
pub(crate) mod error;
pub(crate) mod installer;
pub(crate) mod kb;
mod mcp_client;
pub(crate) mod models;
pub(crate) mod permissions;
pub(crate) mod repo_config;
mod watcher;

use crate::models::Agent;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, WebviewUrl, WebviewWindowBuilder,
};
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_positioner::{Position, WindowExt};

// ---------------------------------------------------------------------------
// Path validation — shared allowlist for all IPC commands that touch the FS
// ---------------------------------------------------------------------------

/// Canonicalize `path` and verify it sits inside one of the known tool-config
/// roots. Returns the canonical `PathBuf` on success, an "access denied" error
/// on failure. All IPC commands that read, write, or delete user files must
/// call this before touching the filesystem.
fn validate_tool_path(path: &str) -> Result<std::path::PathBuf, String> {
    let p = std::path::Path::new(path);
    let home = dirs::home_dir().ok_or("cannot resolve home dir")?;
    let canonical = p
        .canonicalize()
        .map_err(|e| format!("cannot access path: {e}"))?;
    if !canonical.starts_with(&home) {
        return Err("access denied: path outside home directory".to_string());
    }
    Ok(canonical)
}

// ---------------------------------------------------------------------------
// Settings helpers
// ---------------------------------------------------------------------------

fn settings_path() -> std::path::PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("contextbar")
        .join("settings.json")
}

fn read_settings() -> serde_json::Value {
    std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}))
}

fn write_settings(val: serde_json::Value) -> Result<(), String> {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&val).unwrap()).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// IPC commands – agents / window
// ---------------------------------------------------------------------------

#[tauri::command]
async fn get_agents(app: tauri::AppHandle) -> Vec<Agent> {
    let agents = tokio::task::spawn_blocking(detectors::detect_all)
        .await
        .unwrap_or_default();
    // If the claude mcp list cache is cold, warm it in the background and
    // notify the frontend when done so it can re-fetch.
    if engine::mcp::is_claude_mcp_cache_cold() {
        let _ = app.emit("cloud-mcps-loading", ());
        let home = dirs::home_dir();
        let app_bg = app.clone();
        std::thread::spawn(move || {
            if let Some(h) = home {
                engine::mcp::warm_claude_mcp_list(&h);
            }
            let _ = app_bg.emit("agents-changed", ());
        });
    }
    agents
}

#[tauri::command]
fn hide_window(window: tauri::WebviewWindow) {
    let _ = window.hide();
}

#[tauri::command]
fn open_expanded_window(app: tauri::AppHandle, section: Option<String>) {
    show_expanded_window(&app, section.as_deref());
}

#[tauri::command]
fn get_skill_full_description(path: String) -> Option<String> {
    let canonical = validate_tool_path(&path).ok()?;
    detectors::read_skill_file_content(&canonical)
}

#[tauri::command]
fn get_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[tauri::command]
fn get_autostart(app: tauri::AppHandle) -> bool {
    use tauri_plugin_autostart::ManagerExt;
    app.autolaunch().is_enabled().unwrap_or(false)
}

#[tauri::command]
fn set_autostart(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt;
    let launcher = app.autolaunch();
    if enabled {
        launcher.enable().map_err(|e| e.to_string())
    } else {
        launcher.disable().map_err(|e| e.to_string())
    }
}

// ---------------------------------------------------------------------------
// IPC commands – global shortcut
// ---------------------------------------------------------------------------

const DEFAULT_SHORTCUT: &str = "CommandOrControl+Shift+Space";

// ---------------------------------------------------------------------------
// IPC commands – Accessibility permission
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn ax_is_process_trusted() -> bool {
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }
    unsafe { AXIsProcessTrusted() }
}

#[cfg(not(target_os = "macos"))]
fn ax_is_process_trusted() -> bool {
    true
}

#[tauri::command]
fn check_accessibility() -> bool {
    ax_is_process_trusted()
}

#[tauri::command]
fn open_accessibility_settings() {
    let _ = std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        .spawn();
}

#[tauri::command]
fn open_files_and_folders_settings() {
    let _ = std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders")
        .spawn();
}

#[tauri::command]
fn get_shortcut() -> String {
    read_settings()
        .get("globalShortcut")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_else(|| DEFAULT_SHORTCUT.to_string())
}

#[tauri::command]
fn set_shortcut(app: tauri::AppHandle, shortcut: String) -> Result<(), String> {
    use tauri_plugin_global_shortcut::GlobalShortcutExt;

    // Unregister all currently registered shortcuts managed by this plugin
    app.global_shortcut()
        .unregister_all()
        .map_err(|e| e.to_string())?;

    // Parse and register the new shortcut
    let parsed: tauri_plugin_global_shortcut::Shortcut =
        shortcut.parse().map_err(|e| format!("{e}"))?;

    app.global_shortcut()
        .on_shortcut(parsed, move |app_handle, _shortcut, event| {
            use tauri_plugin_global_shortcut::ShortcutState;
            if event.state() == ShortcutState::Pressed {
                toggle_main_window(app_handle);
            }
        })
        .map_err(|e| e.to_string())?;

    // Persist
    let mut settings = read_settings();
    settings["globalShortcut"] = serde_json::json!(shortcut);
    write_settings(settings)
}

// ---------------------------------------------------------------------------
// IPC commands – vibrancy
// ---------------------------------------------------------------------------

#[tauri::command]
fn get_vibrancy() -> bool {
    read_settings()
        .get("vibrancy")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

#[tauri::command]
fn set_vibrancy(enabled: bool) -> Result<(), String> {
    let mut settings = read_settings();
    settings["vibrancy"] = serde_json::json!(enabled);
    write_settings(settings)
    // Vibrancy change takes effect on next window open (window is recreated)
}

// ---------------------------------------------------------------------------
// IPC commands – file system / opener
// ---------------------------------------------------------------------------

/// macOS privacy service guarding `path`, if it's inside Documents, Desktop
/// or Downloads.
fn protected_folder_service(path: &std::path::Path) -> Option<&'static str> {
    let home = dirs::home_dir()?;
    [
        ("Documents", "SystemPolicyDocumentsFolder"),
        ("Desktop", "SystemPolicyDesktopFolder"),
        ("Downloads", "SystemPolicyDownloadsFolder"),
    ]
    .into_iter()
    .find(|(dir, _)| path.starts_with(home.join(dir)))
    .map(|(_, service)| service)
}

/// Ask macOS again for access to the protected folder holding `path` (e.g.
/// a skill symlinked into ~/Documents). Once the user has answered "Don't
/// Allow", macOS never re-prompts on its own, so this resets Context Bar's
/// own decision for that one folder, then touches the path so the
/// Allow / Don't Allow prompt appears. Returns whether access now works.
#[tauri::command]
async fn request_folder_access(app: tauri::AppHandle, path: String) -> Result<bool, String> {
    let home = dirs::home_dir().ok_or("cannot resolve home dir")?;
    // canonicalize can itself be refused inside a blocked folder, so fall
    // back to following symlinks by hand (the links live outside it).
    let resolved = std::path::Path::new(&path)
        .canonicalize()
        .unwrap_or_else(|_| resolve_symlinks_lexically(std::path::Path::new(&path)));
    if !resolved.starts_with(&home) {
        return Err("access denied: path outside home directory".to_string());
    }
    let service =
        protected_folder_service(&resolved).ok_or("not inside Documents, Desktop or Downloads")?;
    let bundle_id = app.config().identifier.clone();
    tokio::task::spawn_blocking(move || {
        match probe_access(&resolved) {
            Ok(()) => return true,
            // Only a privacy denial is worth resetting; anything else
            // (missing file, etc.) won't be fixed by a prompt.
            Err(e) if e.kind() != std::io::ErrorKind::PermissionDenied => return false,
            Err(_) => {}
        }
        let _ = std::process::Command::new("/usr/bin/tccutil")
            .args(["reset", service, &bundle_id])
            .output();
        // Blocks until the user answers the prompt.
        probe_access(&resolved).is_ok()
    })
    .await
    .map_err(|e| e.to_string())
}

/// Read a directory's listing, or open a file — whichever `path` is.
fn probe_access(path: &std::path::Path) -> std::io::Result<()> {
    const ENOTDIR: i32 = 20;
    match std::fs::read_dir(path) {
        Ok(_) => Ok(()),
        Err(e) if e.raw_os_error() == Some(ENOTDIR) => std::fs::File::open(path).map(|_| ()),
        Err(e) => Err(e),
    }
}

/// Follow symlinks in `path` without stat-ing anything past them.
fn resolve_symlinks_lexically(path: &std::path::Path) -> std::path::PathBuf {
    let mut current = path.to_path_buf();
    for _ in 0..8 {
        let link = current
            .ancestors()
            .find(|a| std::fs::symlink_metadata(a).is_ok_and(|m| m.file_type().is_symlink()))
            .map(|a| a.to_path_buf());
        let Some(link) = link else { break };
        let Ok(target) = std::fs::read_link(&link) else {
            break;
        };
        let target = match link.parent() {
            Some(parent) if target.is_relative() => parent.join(target),
            _ => target,
        };
        let rest = current
            .strip_prefix(&link)
            .unwrap_or(std::path::Path::new(""));
        current = if rest.as_os_str().is_empty() {
            target
        } else {
            target.join(rest)
        };
    }
    current
}

#[tauri::command]
fn read_skill_dir(path: String) -> Result<crate::models::FileEntry, String> {
    let canonical = validate_tool_path(&path)?;
    read_entry(&canonical, 0)
}

/// Read a markdown file for inline rendering in the skill file browser.
/// Same trust model as `read_skill_dir` (any path under $HOME), but
/// restricted to markdown and size-capped.
#[tauri::command]
fn read_markdown_file(path: String) -> Result<String, String> {
    let canonical = validate_tool_path(&path)?;
    let ext = canonical
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if ext != "md" && ext != "markdown" {
        return Err("not a markdown file".to_string());
    }
    const MAX_BYTES: u64 = 1024 * 1024; // 1 MB
    let meta = std::fs::metadata(&canonical).map_err(|e| e.to_string())?;
    if meta.len() > MAX_BYTES {
        return Err(format!("file too large ({} bytes)", meta.len()));
    }
    std::fs::read_to_string(&canonical).map_err(|e| e.to_string())
}

fn read_entry(path: &std::path::Path, depth: usize) -> Result<crate::models::FileEntry, String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string_lossy().to_string());

    let path_str = path.to_string_lossy().to_string();
    let is_dir = path.is_dir();

    let extension = if is_dir {
        None
    } else {
        path.extension().map(|e| e.to_string_lossy().to_string())
    };

    let children = if is_dir && depth < 3 {
        let mut entries: Vec<crate::models::FileEntry> = std::fs::read_dir(path)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok())
            .filter(|e| {
                // Skip hidden files and common noise
                let n = e.file_name().to_string_lossy().to_string();
                !n.starts_with('.') && n != "node_modules" && n != "__pycache__"
            })
            .filter_map(|e| read_entry(&e.path(), depth + 1).ok())
            .collect();

        // Sort: dirs first, then files, alphabetically within each group
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.cmp(&b.name)));
        entries
    } else {
        vec![]
    };

    Ok(crate::models::FileEntry {
        name,
        path: path_str,
        is_dir,
        children,
        extension,
    })
}

#[tauri::command]
fn open_path(path: String) -> Result<(), String> {
    let canonical = validate_tool_path(&path)?;
    tauri_plugin_opener::open_path(canonical, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
fn reveal_in_finder(path: String) -> Result<(), String> {
    let canonical = validate_tool_path(&path)?;
    std::process::Command::new("open")
        .arg("-R")
        .arg(&canonical)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// History commands
// ---------------------------------------------------------------------------

#[tauri::command]
async fn list_sessions(
    db: tauri::State<'_, db::DbState>,
    limit: Option<usize>,
    offset: Option<usize>,
    project_filter: Option<String>,
    search: Option<String>,
) -> Result<Vec<engine::history::SessionEntry>, ()> {
    // Titles (ai-title / custom-title records) are indexed by the stats warm
    // pass; overlay them so the list matches each agent's own resume picker.
    let titles = db::get_session_titles(&db);
    // The list index doesn't parse transcripts, so Claude entries arrive with
    // total_tokens == 0; overlay the warm pass's per-session totals.
    let token_totals = db::get_session_token_totals(&db);
    Ok(tokio::task::spawn_blocking(move || {
        let mut entries = engine::sessions::list_all(
            limit.unwrap_or(200),
            offset.unwrap_or(0),
            project_filter.as_deref(),
            search.as_deref(),
        );
        for e in &mut entries {
            if e.title.is_none() {
                e.title = titles.get(&e.session_id).cloned();
            }
            if e.total_tokens == 0 {
                if let Some(&t) = token_totals.get(&e.session_id) {
                    e.total_tokens = t;
                }
            }
        }
        entries
    })
    .await
    .unwrap_or_default())
}

#[tauri::command]
async fn get_session(
    session_id: String,
    agent: Option<String>,
) -> Result<engine::history::SessionDetail, String> {
    tokio::task::spawn_blocking(move || engine::sessions::get_any(agent.as_deref(), &session_id))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_session_drivers(
    session_id: String,
    agent: Option<String>,
) -> Result<engine::history::stats::SessionDrivers, String> {
    tokio::task::spawn_blocking(move || {
        let detail = engine::sessions::get_any(agent.as_deref(), &session_id)?;
        Ok(engine::history::stats::compute_drivers(&detail))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn list_session_projects() -> Vec<String> {
    engine::history::list_session_projects()
}

#[tauri::command]
fn get_history_stats() -> engine::history::HistoryStats {
    engine::history::get_history_stats()
}

// ── Resume terminal preference ───────────────────────────────────────────────

const KNOWN_TERMINALS: &[(&str, &str)] = &[
    // (settings value, .app path)
    ("Terminal", "/System/Applications/Utilities/Terminal.app"),
    ("iTerm2", "/Applications/iTerm.app"),
    ("Warp", "/Applications/Warp.app"),
];

/// Installed terminals the user can pick for Resume.
#[tauri::command]
fn list_terminals() -> Vec<String> {
    KNOWN_TERMINALS
        .iter()
        .filter(|(name, path)| {
            *name == "Terminal"
                || std::path::Path::new(path).exists()
                || dirs::home_dir()
                    .map(|h| h.join(path.trim_start_matches('/')).exists())
                    .unwrap_or(false)
        })
        .map(|(name, _)| name.to_string())
        .collect()
}

#[tauri::command]
fn get_terminal() -> String {
    read_settings()
        .get("terminal")
        .and_then(|v| v.as_str())
        .filter(|t| KNOWN_TERMINALS.iter().any(|(n, _)| n == t))
        .unwrap_or("Terminal")
        .to_string()
}

#[tauri::command]
fn set_terminal(terminal: String) -> Result<(), String> {
    if !KNOWN_TERMINALS.iter().any(|(n, _)| *n == terminal) {
        return Err("unknown terminal".to_string());
    }
    let mut settings = read_settings();
    settings["terminal"] = serde_json::json!(terminal);
    write_settings(settings)
}

/// Last-modified times (ms) for a set of files under $HOME — used as a
/// "last active" proxy for agents that don't write session logs.
#[tauri::command]
fn get_file_mtimes(paths: Vec<String>) -> std::collections::HashMap<String, u64> {
    let mut out = std::collections::HashMap::new();
    for p in paths {
        let Ok(canonical) = validate_tool_path(&p) else {
            continue;
        };
        if let Ok(meta) = std::fs::metadata(&canonical) {
            if let Ok(modified) = meta.modified() {
                if let Ok(d) = modified.duration_since(std::time::UNIX_EPOCH) {
                    out.insert(p, d.as_millis() as u64);
                }
            }
        }
    }
    out
}

#[tauri::command]
fn is_vscode_installed() -> bool {
    if std::path::Path::new("/Applications/Visual Studio Code.app").exists() {
        return true;
    }
    dirs::home_dir()
        .map(|h| h.join("Applications/Visual Studio Code.app").exists())
        .unwrap_or(false)
}

/// Open a directory in Visual Studio Code. Path must live under $HOME.
#[tauri::command]
fn open_in_vscode(path: String) -> Result<(), String> {
    let canonical = validate_tool_path(&path)?;
    std::process::Command::new("open")
        .arg("-a")
        .arg("Visual Studio Code")
        .arg(&canonical)
        .spawn()
        .map_err(|e| format!("failed to open VS Code: {e}"))?;
    Ok(())
}

/// Minimal percent-encoding for a path used in a `warp://` URI query param —
/// only the characters that would otherwise break the URI (no crate needed
/// for this narrow case).
fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Builds `cd '<project>' && <agent's resume command>` — the one place that
/// knows how to resume any agent's session in a shell. `resume_in_terminal`
/// runs this via osascript; `get_resume_command` hands the same string to the
/// frontend for the copy-to-clipboard fallback, so the two never drift.
fn resume_shell_command(
    project: &str,
    session_id: Option<&str>,
    agent: Option<&str>,
) -> Result<(String, std::path::PathBuf), String> {
    let canonical = validate_tool_path(project)?;
    if let Some(id) = session_id {
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err("invalid session id".into());
        }
    }
    let source = engine::sessions::source_for(agent.unwrap_or("claude")).ok_or("unknown agent")?;
    let resume = source.resume_command(session_id);
    // Single-quote the path; escape embedded single quotes.
    let path_str = canonical.to_string_lossy().replace('\'', r"'\''");
    Ok((format!("cd '{path_str}' && {resume}"), canonical))
}

/// The shell command `resume_in_terminal` would run, for the frontend's
/// copy-to-clipboard button (and its fallback when Resume can't run it
/// automatically). Keeps the copy button honest per-agent instead of
/// duplicating the command shape in TypeScript.
#[tauri::command]
fn get_resume_command(
    project: String,
    session_id: Option<String>,
    agent: Option<String>,
) -> Result<String, String> {
    resume_shell_command(&project, session_id.as_deref(), agent.as_deref()).map(|(cmd, _)| cmd)
}

/// TOML basic-string escaping for the few characters a path or shell command
/// can contain that would break a `"..."` value.
fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Writes `~/.warp/tab_configs/contextbar_launch.toml` (overwritten each time)
/// and opens it via `warp://tab_config/contextbar_launch`, which runs
/// `shell_cmd` in a new tab at `dir`.
fn open_warp_tab_config(dir: &std::path::Path, shell_cmd: &str) -> Result<(), String> {
    let home = dirs::home_dir().ok_or("no home dir")?;
    let cfg_dir = home.join(".warp").join("tab_configs");
    if !cfg_dir.is_dir() {
        return Err("Warp tab configs unavailable".into());
    }
    let toml = format!(
        "name = \"Context Bar launch\"\n\n[[panes]]\nid = \"main\"\ntype = \"terminal\"\ndirectory = \"{}\"\ncommands = [\"{}\"]\n",
        toml_escape(&dir.to_string_lossy()),
        toml_escape(shell_cmd)
    );
    std::fs::write(cfg_dir.join("contextbar_launch.toml"), toml)
        .map_err(|e| format!("failed to write Warp tab config: {e}"))?;
    std::process::Command::new("open")
        .arg("warp://tab_config/contextbar_launch")
        .spawn()
        .map_err(|e| format!("failed to open Warp: {e}"))?;
    Ok(())
}

/// Open Terminal.app / iTerm2 / Warp and run `shell_cmd` there, cd'd into
/// `canonical` first. Warp ignores commands passed via `warp://action/new_tab`
/// and launch configs, but runs the `commands` of a Tab Config opened with
/// `warp://tab_config/<name>`, so for Warp we write a throwaway tab config and
/// open that. If that can't be set up we only open a tab at the right
/// directory and return an error; callers fall back to copying the command to
/// the clipboard.
fn open_terminal_running(canonical: &std::path::Path, shell_cmd: &str) -> Result<(), String> {
    if get_terminal() == "Warp" {
        if open_warp_tab_config(canonical, shell_cmd).is_ok() {
            return Ok(());
        }
        let uri = format!(
            "warp://action/new_tab?path={}",
            percent_encode_path(&canonical.to_string_lossy())
        );
        let _ = std::process::Command::new("open").arg(&uri).spawn();
        return Err("Warp can't run commands automatically — copy and paste".into());
    }

    // AppleScript layer: escape backslashes and double quotes.
    let osa = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");
    let script = match get_terminal().as_str() {
        "iTerm2" => format!(
            "tell application \"iTerm\"\nactivate\ncreate window with default profile\ntell current session of current window\nwrite text \"{osa}\"\nend tell\nend tell"
        ),
        _ => format!("tell application \"Terminal\"\nactivate\ndo script \"{osa}\"\nend tell"),
    };
    std::process::Command::new("osascript")
        .arg("-e")
        .arg(script)
        .spawn()
        .map_err(|e| format!("failed to launch terminal: {e}"))?;
    Ok(())
}

/// Resume the session's agent in `project`. Path must live under $HOME.
#[tauri::command]
fn resume_in_terminal(
    project: String,
    session_id: Option<String>,
    agent: Option<String>,
) -> Result<(), String> {
    let (shell_cmd, canonical) =
        resume_shell_command(&project, session_id.as_deref(), agent.as_deref())?;
    open_terminal_running(&canonical, &shell_cmd)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct HandoffCandidateDto {
    agent_id: String,
    supports_condensing: bool,
    supports_seeding: bool,
    caveat: Option<String>,
}

/// Agents `session_agent` can hand off to, for the picker — every
/// registered session source except itself.
#[tauri::command]
fn get_handoff_candidates(session_agent: String) -> Vec<HandoffCandidateDto> {
    engine::handoff::candidates(&session_agent)
        .into_iter()
        .map(|c| HandoffCandidateDto {
            agent_id: c.agent_id.to_string(),
            supports_condensing: c.supports_condensing,
            supports_seeding: c.supports_seeding,
            caveat: c.caveat.map(str::to_string),
        })
        .collect()
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct HandoffOutcome {
    file_name: String,
    /// True when `target_agent` successfully condensed the transcript;
    /// false when the file holds the raw transcript instead.
    condensed: bool,
    /// True when a new interactive session was opened in `target_agent`.
    launched: bool,
    /// Present when the frontend should copy this to the clipboard itself —
    /// `target_agent` can't be pre-seeded, or the terminal launch failed.
    clipboard_text: Option<String>,
    /// True when `clipboard_text` is a shell command to paste into a
    /// terminal rather than the briefing itself.
    clipboard_is_command: bool,
    caveat: Option<String>,
}

/// Condense `session_id` (from `source_agent`) into a handoff briefing via
/// `target_agent`'s own CLI, write it into `project`, and open a new
/// `target_agent` session there — seeded with the briefing when the CLI
/// supports it, otherwise a bare session plus a clipboard copy for the
/// frontend to paste manually.
#[tauri::command]
async fn generate_handoff(
    project: String,
    source_agent: String,
    session_id: String,
    target_agent: String,
) -> Result<HandoffOutcome, String> {
    // Condensing shells out to the target agent's CLI and can take many
    // seconds; run it off the async runtime so the UI stays responsive.
    tokio::task::spawn_blocking(move || {
        generate_handoff_blocking(&project, &source_agent, &session_id, &target_agent)
    })
    .await
    .map_err(|e| format!("handoff task failed: {e}"))?
}

/// Best-effort copy to the macOS clipboard via `pbcopy`.
fn copy_to_clipboard(text: &str) {
    use std::io::Write;
    if let Ok(mut child) = std::process::Command::new("pbcopy")
        .stdin(std::process::Stdio::piped())
        .spawn()
    {
        if let Some(stdin) = child.stdin.as_mut() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}

fn generate_handoff_blocking(
    project: &str,
    source_agent: &str,
    session_id: &str,
    target_agent: &str,
) -> Result<HandoffOutcome, String> {
    if session_id.is_empty()
        || !session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("invalid session id".into());
    }
    let canonical = validate_tool_path(project)?;
    let generated = engine::handoff::generate(&canonical, source_agent, session_id, target_agent)?;
    let target = engine::sessions::source_for(target_agent).ok_or("unknown target agent")?;

    let seed_cmd = target.seed_interactive_command(&generated.file_path);
    let launch_cmd = seed_cmd
        .clone()
        .unwrap_or_else(|| target.resume_command(None));
    let path_str = canonical.to_string_lossy().replace('\'', r"'\''");
    let shell_cmd = format!("cd '{path_str}' && {launch_cmd}");

    let launched = open_terminal_running(&canonical, &shell_cmd).is_ok();
    let seeded = seed_cmd.is_some() && launched;

    let file_name = generated
        .file_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    // Terminal couldn't run the command itself (e.g. Warp) — hand the user
    // the command to paste instead of the briefing text. For an agent that
    // can't be seeded, the command first copies the briefing file to the
    // clipboard so a second paste drops it into the freshly started agent.
    let (clipboard_text, clipboard_is_command) = if launched {
        ((!seeded).then_some(generated.content), false)
    } else if seed_cmd.is_some() {
        (Some(shell_cmd), true)
    } else {
        let file = engine::sessions::shq(&generated.file_path);
        (
            Some(format!(
                "cd '{path_str}' && pbcopy < '{file}' && {launch_cmd}"
            )),
            true,
        )
    };

    // Copy from here rather than the webview: by now the window has lost
    // focus/user activation, so navigator.clipboard.writeText would reject.
    if let Some(text) = &clipboard_text {
        copy_to_clipboard(text);
    }

    Ok(HandoffOutcome {
        file_name,
        condensed: generated.condensed,
        launched,
        clipboard_text,
        clipboard_is_command,
        caveat: generated.caveat,
    })
}

// ---------------------------------------------------------------------------
// Insights commands
// ---------------------------------------------------------------------------

/// Kick off a background parse of any new/changed session files into the
/// session_stats cache. Emits `session-insights-updated` when new data
/// landed. Guarded against overlapping runs: this fires on every My Work
/// tab/window switch, and rapid switching used to spawn a new warm() thread
/// each time — every one of them doing real (if now much cheaper, see
/// bulk_file()) work concurrently for no benefit, since they'd all converge
/// on the same result. A run already in flight covers whatever a new
/// request would have found anyway.
static WARM_IN_PROGRESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[tauri::command]
fn warm_session_stats(app: tauri::AppHandle) {
    if WARM_IN_PROGRESS
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        )
        .is_err()
    {
        return;
    }
    std::thread::spawn(move || {
        let db = app.state::<db::DbState>();
        let parsed = engine::history::stats::warm(&db);
        WARM_IN_PROGRESS.store(false, std::sync::atomic::Ordering::SeqCst);
        if parsed > 0 {
            let _ = app.emit("session-insights-updated", ());
        }
    });
}

/// Rolling 5h/7d token+cost meters per agent, from the session_stats cache.
#[tauri::command]
fn get_usage_windows(db: tauri::State<'_, db::DbState>) -> Vec<engine::history::stats::AgentUsage> {
    engine::history::stats::usage_windows(&db)
}

/// All pinned/tagged sessions.
#[tauri::command]
fn get_session_meta(db: tauri::State<'_, db::DbState>) -> Vec<db::SessionMeta> {
    db::get_all_session_meta(&db)
}

#[tauri::command]
fn set_session_pinned(
    db: tauri::State<'_, db::DbState>,
    session_id: String,
    pinned: bool,
) -> Result<(), String> {
    db::set_session_pinned(&db, &session_id, pinned).map_err(|e| e.to_string())
}

#[tauri::command]
fn set_session_tags(
    db: tauri::State<'_, db::DbState>,
    session_id: String,
    tags: Vec<String>,
) -> Result<(), String> {
    db::set_session_tags(&db, &session_id, &tags).map_err(|e| e.to_string())
}

#[tauri::command]
fn set_session_name(
    db: tauri::State<'_, db::DbState>,
    session_id: String,
    name: Option<String>,
) -> Result<(), String> {
    db::set_session_name(&db, &session_id, name.as_deref()).map_err(|e| e.to_string())
}

#[tauri::command]
fn get_repo_meta(db: tauri::State<'_, db::DbState>) -> Vec<db::RepoMeta> {
    db::get_all_repo_meta(&db)
}

#[tauri::command]
fn set_repo_name(
    db: tauri::State<'_, db::DbState>,
    repo_path: String,
    name: Option<String>,
) -> Result<(), String> {
    db::set_repo_name(&db, &repo_path, name.as_deref()).map_err(|e| e.to_string())
}

#[tauri::command]
fn set_repo_notes(
    db: tauri::State<'_, db::DbState>,
    path: String,
    notes: Option<String>,
) -> Result<(), String> {
    db::set_repo_notes(&db, &path, notes.as_deref()).map_err(|e| e.to_string())
}

/// Full-text search across indexed session transcripts (all agents).
#[tauri::command]
fn search_transcripts(
    db: tauri::State<'_, db::DbState>,
    query: String,
    limit: Option<usize>,
) -> Vec<db::TranscriptMatch> {
    db::search_transcripts(&db, &query, limit.unwrap_or(50))
}

#[tauri::command]
fn get_session_insights(
    db: tauri::State<'_, db::DbState>,
    since_ms: u64,
    until_ms: Option<u64>,
    projects: Option<Vec<String>>,
) -> engine::history::stats::SessionInsights {
    engine::history::stats::aggregate(
        &db,
        since_ms,
        until_ms.unwrap_or(u64::MAX),
        projects.as_deref(),
    )
}

#[tauri::command]
fn get_context_efficiency(
    db: tauri::State<'_, db::DbState>,
    since_ms: u64,
    until_ms: Option<u64>,
    projects: Option<Vec<String>>,
) -> engine::history::stats::ContextEfficiency {
    engine::history::stats::context_efficiency(
        &db,
        since_ms,
        until_ms.unwrap_or(u64::MAX),
        projects.as_deref(),
    )
}

#[tauri::command]
fn get_first_session_ts(db: tauri::State<'_, db::DbState>) -> Option<u64> {
    engine::history::stats::first_session_ts(&db)
}

#[tauri::command]
fn get_token_activity(
    db: tauri::State<'_, db::DbState>,
    since_ms: u64,
    projects: Option<Vec<String>>,
) -> Vec<engine::history::stats::TokenPoint> {
    engine::history::stats::token_activity(&db, since_ms, projects.as_deref())
}

#[tauri::command]
async fn get_commit_activity(
    since_ms: u64,
    until_ms: Option<u64>,
) -> Vec<engine::worktrees::CommitEntry> {
    tokio::task::spawn_blocking(move || engine::worktrees::commit_activity(since_ms, until_ms))
        .await
        .unwrap_or_default()
}

#[tauri::command]
async fn get_agent_activity(since_ms: u64) -> Vec<engine::sessions::AgentActivityPoint> {
    tokio::task::spawn_blocking(move || engine::sessions::agent_activity(since_ms))
        .await
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Worktree commands
// ---------------------------------------------------------------------------

#[tauri::command]
async fn list_worktrees() -> Vec<engine::worktrees::RepoWorktrees> {
    tokio::task::spawn_blocking(engine::worktrees::list_worktrees)
        .await
        .unwrap_or_default()
}

#[tauri::command]
async fn remove_worktree(repo_path: String, worktree_path: String) -> Result<(), String> {
    validate_tool_path(&repo_path)?;
    validate_tool_path(&worktree_path)?;
    tokio::task::spawn_blocking(move || {
        engine::worktrees::remove_worktree(&repo_path, &worktree_path)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_branch(repo_path: String, branch_name: String) -> Result<(), String> {
    validate_tool_path(&repo_path)?;
    tokio::task::spawn_blocking(move || engine::worktrees::delete_branch(&repo_path, &branch_name))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_open_prs(
    repo_path: String,
    custom_hosts: Vec<engine::worktrees::CustomGitHost>,
) -> Result<Vec<engine::worktrees::PullRequestInfo>, String> {
    tokio::task::spawn_blocking(move || engine::worktrees::open_prs(&repo_path, &custom_hosts))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_git_cli_status() -> engine::worktrees::GitCliStatus {
    tokio::task::spawn_blocking(engine::worktrees::detect_git_cli)
        .await
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Skill cache commands
// ---------------------------------------------------------------------------

/// Background-populate the cache for skills that were installed before the cache
/// existed. Reads SKILL.md from every detected skill and upserts into skill_cache
/// with method="detected" if the skill has no existing cache entry with a richer method.
#[tauri::command]
fn warm_skill_cache(db: tauri::State<'_, db::DbState>) {
    let agents = detectors::detect_all();
    for agent in agents {
        for skill in agent.skills {
            if db::is_skill_cached(&db, &skill.name) {
                continue;
            }
            if let Some(content) =
                detectors::read_skill_file_content(std::path::Path::new(&skill.path))
            {
                db::cache_skill(
                    &db,
                    &skill.name,
                    &content,
                    "detected",
                    skill.source_url.as_deref(),
                );
            }
        }
    }
}

/// Spawn a fire-and-forget task to resolve and store the npm source URL for an MCP.
/// Uses Option B (registry fetch + HEAD validation) with Option A (npmjs.com) fallback.
fn enrich_mcp_source_url(app: tauri::AppHandle, mcp_name: String, package_name: String) {
    // Use tauri's runtime — safe to call from both sync and async Tauri commands.
    // tokio::spawn panics from sync command contexts (no active Tokio context on caller thread).
    tauri::async_runtime::spawn(async move {
        if let Some(source_url) = installer::fetch_npm_source_url(&package_name).await {
            let db = app.state::<db::DbState>();
            db::update_mcp_source_url(&db, &mcp_name, &source_url);
        }
    });
}

/// Populate mcp_cache with install info for all currently detected MCPs.
/// Runs on startup — skips MCPs already in cache so existing entries aren't overwritten.
/// Also enriches source_url for cached MCPs that don't have one yet.
#[tauri::command]
async fn warm_mcp_cache(
    app: tauri::AppHandle,
    db: tauri::State<'_, db::DbState>,
) -> Result<(), ()> {
    let agents = tokio::task::spawn_blocking(detectors::detect_all)
        .await
        .unwrap_or_default();
    for agent in agents {
        for mcp in agent.mcps {
            let already_cached = db::is_mcp_cached(&db, &mcp.name);
            if !already_cached {
                db::cache_mcp(
                    &db,
                    &mcp.name,
                    if mcp.command.is_empty() {
                        None
                    } else {
                        Some(mcp.command.as_str())
                    },
                    &mcp.args,
                    mcp.url.as_deref(),
                );
            }
            // Enrich source_url if missing (covers both new and existing cache entries)
            let needs_url = db::get_cached_mcp(&db, &mcp.name)
                .map(|c| c.source_url.is_none())
                .unwrap_or(false);
            if needs_url {
                if let Some(pkg) = installer::npm_package_from_mcp(&mcp.command, &mcp.args) {
                    enrich_mcp_source_url(app.clone(), mcp.name, pkg);
                }
            }
        }
    }
    Ok(())
}

#[tauri::command]
fn get_all_cached_mcps(db: tauri::State<'_, db::DbState>) -> Vec<db::CachedMcp> {
    db::get_all_cached_mcps(&db)
}

/// Cache metadata for a single MCP — used to show its source URL (resolved
/// from the npm registry for npx-based servers) on the MCP detail page.
#[tauri::command]
fn get_mcp_cache_status(
    db: tauri::State<'_, db::DbState>,
    mcp_name: String,
) -> Option<db::CachedMcp> {
    db::get_cached_mcp(&db, &mcp_name)
}

/// Return cache metadata for a skill so the frontend knows whether a re-install
/// can be attempted without user input.
#[tauri::command]
fn get_skill_cache_status(
    db: tauri::State<'_, db::DbState>,
    skill_name: String,
) -> Option<db::CachedSkill> {
    db::get_cached_skill(&db, &skill_name)
}

/// Add a skill to a target tool using the best available content source:
///  1. skill_cache (always preferred — path-independent)
///  2. Re-fetch from install_source URL if method == "url"
///  3. Live copy from any tool that currently has the skill (enabled or disabled)
///
/// This replaces the old `install_skill_from_path` path for cross-tool adds.
#[tauri::command]
async fn add_skill_to_agent(
    db: tauri::State<'_, db::DbState>,
    app: tauri::AppHandle,
    skill_name: String,
    agent_id: String,
) -> Result<String, String> {
    // 1. Try cache
    if let Some(cached) = db::get_cached_skill(&db, &skill_name) {
        let content = if cached.install_method == "url" {
            // Try re-fetching to get the freshest content; fall back to cached if fetch fails
            if let Some(ref source) = cached.install_source {
                if let Ok(resp) = reqwest::get(source.as_str()).await {
                    if resp.status().is_success() {
                        if let Ok(fresh) = resp.text().await {
                            if validate_skill_content(&fresh).is_ok() {
                                db::cache_skill(&db, &skill_name, &fresh, "url", Some(source));
                                fresh
                            } else {
                                cached.content
                            }
                        } else {
                            cached.content
                        }
                    } else {
                        cached.content
                    }
                } else {
                    cached.content
                }
            } else {
                cached.content
            }
        } else {
            cached.content
        };

        let dir = skill_dir_for(&agent_id)?;
        let path = write_skill_file(&dir, &skill_name, &content)?;
        db::log_event(
            &db,
            "skill_added_to_tool",
            &agent_id,
            &skill_name,
            Some("from_cache"),
        );
        let _ = app.emit("agents-changed", ());
        return Ok(path);
    }

    // 2. Live copy: find skill in any detected tool (enabled or disabled)
    let agents = tokio::task::spawn_blocking(detectors::detect_all)
        .await
        .unwrap_or_default();

    for agent in &agents {
        if agent.id == agent_id {
            continue;
        }
        if let Some(skill) = agent.skills.iter().find(|s| s.name == skill_name) {
            if let Some(content) =
                detectors::read_skill_file_content(std::path::Path::new(&skill.path))
            {
                db::cache_skill(
                    &db,
                    &skill_name,
                    &content,
                    "copy",
                    skill.source_url.as_deref(),
                );
                let dir = skill_dir_for(&agent_id)?;
                let path = write_skill_file(&dir, &skill_name, &content)?;
                db::log_event(
                    &db,
                    "skill_added_to_tool",
                    &agent_id,
                    &skill_name,
                    Some("from_live_copy"),
                );
                let _ = app.emit("agents-changed", ());
                return Ok(path);
            }
        }
    }

    Err(format!(
        "skill '{skill_name}' not found in cache or any provider — re-add from URL or local path"
    ))
}

#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| e.to_string())
}

/// Returns the first writable skills directory for `agent_id`, or an error.
struct SkillWriteTarget {
    dir: std::path::PathBuf,
    flat_files: bool,
}

fn skill_dir_for(agent_id: &str) -> Result<SkillWriteTarget, String> {
    use crate::engine::manifest::SkillSourceSpec;
    use crate::engine::resolve::expand_home;
    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    let manifest = crate::engine::load_manifest(agent_id)
        .ok_or_else(|| format!("no manifest for '{agent_id}'"))?;
    for source in &manifest.skill_sources {
        match &source.spec {
            SkillSourceSpec::Directory {
                path, flat_files, ..
            } => {
                return Ok(SkillWriteTarget {
                    dir: expand_home(path, &home),
                    flat_files: *flat_files,
                });
            }
            SkillSourceSpec::TomlConfigDirectory { path, .. } => {
                return Ok(SkillWriteTarget {
                    dir: expand_home(path, &home),
                    flat_files: false,
                });
            }
            SkillSourceSpec::ExtensionDirSkills { .. } => {
                // plugin dirs are read-only — try next source
            }
        }
    }
    Err(format!("'{agent_id}' has no writable skill source"))
}

/// Slugify a name for use as a filename.
fn slugify(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// Write skill content for `slug` using the target's format. Returns the created path.
/// - flat_files=true  → `{dir}/{slug}.md` (e.g. Windsurf workflows)
/// - flat_files=false → `{dir}/{slug}/SKILL.md` subdirectory (e.g. Codex, Claude)
fn write_skill_file(
    target: &SkillWriteTarget,
    slug: &str,
    content: &str,
) -> Result<String, String> {
    if target.flat_files {
        std::fs::create_dir_all(&target.dir).map_err(|e| e.to_string())?;
        let file_path = target.dir.join(format!("{slug}.md"));
        if file_path.exists() {
            return Err(format!(
                "skill '{slug}.md' already exists in {}",
                target.dir.display()
            ));
        }
        std::fs::write(&file_path, content).map_err(|e| e.to_string())?;
        Ok(file_path.to_string_lossy().into_owned())
    } else {
        let skill_dir = target.dir.join(slug);
        std::fs::create_dir_all(&skill_dir).map_err(|e| e.to_string())?;
        let file_path = skill_dir.join("SKILL.md");
        if file_path.exists() {
            return Err(format!(
                "skill '{slug}' already exists in {}",
                target.dir.display()
            ));
        }
        std::fs::write(&file_path, content).map_err(|e| e.to_string())?;
        Ok(skill_dir.to_string_lossy().into_owned())
    }
}

#[tauri::command]
fn create_skill(
    db: tauri::State<'_, db::DbState>,
    agent_ids: Vec<String>,
    name: String,
    description: Option<String>,
) -> Result<Vec<String>, String> {
    if name.trim().is_empty() {
        return Err("skill name cannot be empty".into());
    }
    let slug = slugify(name.trim());
    if slug.is_empty() {
        return Err("invalid skill name".into());
    }
    let desc_line = description
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map(|d| format!("description: {d}\n"))
        .unwrap_or_default();
    let content = format!(
        "---\nname: {name}\n{desc_line}---\n\n# {name}\n\n<!-- Describe what this skill does -->\n"
    );

    db::cache_skill(&db, &slug, &content, "template", None);
    let mut paths = Vec::new();
    for agent_id in &agent_ids {
        let dir = skill_dir_for(agent_id)?;
        let path = write_skill_file(&dir, &slug, &content)?;
        db::log_event(&db, "skill_created", agent_id, &slug, None);
        paths.push(path);
    }
    Ok(paths)
}

/// Reject content that is clearly not a SKILL.md file.
fn validate_skill_content(content: &str) -> Result<(), String> {
    let trimmed = content.trim_start();
    if trimmed.is_empty() {
        return Err("file is empty".into());
    }
    if trimmed.starts_with("<!DOCTYPE")
        || trimmed.starts_with("<html")
        || trimmed.starts_with("<HTML")
    {
        return Err("fetched content is an HTML page, not a SKILL.md file.\n\
             Paste the GitHub repo URL (e.g. https://github.com/owner/repo) \
             or a direct link to a raw .md file."
            .into());
    }
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return Err("fetched content looks like JSON, not a SKILL.md file.".into());
    }
    Ok(())
}

/// For a github.com blob URL, return the equivalent raw.githubusercontent.com URL.
/// Returns None for repo/tree URLs (handled by the API search path).
fn github_blob_to_raw(url: &str) -> Option<String> {
    if url.contains("raw.githubusercontent.com") {
        return Some(url.to_string());
    }
    if !url.contains("github.com/") {
        return None; // not GitHub at all
    }
    let path = url.split("github.com/").nth(1)?.trim_end_matches('/');
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() >= 5 && parts[2] == "blob" {
        let (owner, repo, branch) = (parts[0], parts[1], parts[3]);
        let file_path = parts[4..].join("/");
        return Some(format!(
            "https://raw.githubusercontent.com/{owner}/{repo}/{branch}/{file_path}"
        ));
    }
    None // repo or tree URL — caller should use the API
}

/// For a github.com repo or tree URL, return (owner, repo, branch).
/// Parses a github.com repo/tree URL into (owner, repo, branch, scope_path).
/// `scope_path` is empty for a bare repo URL or a branch-only tree URL — it's
/// only populated when the URL points at a specific subdirectory (e.g.
/// `tree/main/skills/graphify` → scope_path `"skills/graphify"`), so callers
/// can narrow their search to that subtree instead of scanning the whole repo.
fn parse_github_repo_url(url: &str) -> Option<(String, String, String, String)> {
    if url.contains("raw.githubusercontent.com") {
        return None;
    }
    if !url.contains("github.com/") {
        return None;
    }
    let path = url.split("github.com/").nth(1)?.trim_end_matches('/');
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() < 2 {
        return None;
    }
    let (owner, repo) = (parts[0], parts[1]);
    if parts.len() >= 3 && parts[2] == "blob" {
        return None; // blob → direct file, not a repo search
    }
    let (branch, scope_path) = if parts.len() >= 4 && parts[2] == "tree" {
        (parts[3], parts[4..].join("/"))
    } else {
        ("HEAD", String::new())
    };
    Some((
        owner.to_string(),
        repo.to_string(),
        branch.to_string(),
        scope_path,
    ))
}

/// First-level Markdown heading (`# ...`) in `content`, if any — the same
/// fallback a plain README gets read by when it has no other declared
/// title. Skips a leading YAML frontmatter block first so a `# `-prefixed
/// comment inside frontmatter (rare, but valid YAML) can't be mistaken for
/// the document's real heading.
fn first_h1_heading(content: &str) -> Option<String> {
    let lines: Vec<&str> = content.lines().collect();
    let body_start = if lines.first().map(|l| l.trim()) == Some("---") {
        lines[1..]
            .iter()
            .position(|l| l.trim() == "---")
            .map(|end_idx| end_idx + 2)
            .unwrap_or(0)
    } else {
        0
    };
    lines[body_start..].iter().find_map(|line| {
        let trimmed = line.trim();
        trimmed
            .strip_prefix("# ")
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(str::to_string)
    })
}

/// Skill name for a fetched SKILL.md, in order of trust:
/// 1. Its own declared `name:` frontmatter — the identity every SKILL.md is
///    supposed to carry.
/// 2. The first `# Heading` in the body — many hand-written skills skip
///    frontmatter entirely but still open with a title.
/// 3. The parent directory (then the repo name at root) — last resort only.
///
/// A repo can nest SKILL.md under an arbitrary wrapper folder — e.g.
/// `human-review/src/SKILL.md` — where the immediate parent directory
/// ("src") is an implementation detail, not the skill's name, so directory
/// position is never trusted first.
fn skill_name_for(path: &str, repo: &str, content: &str) -> String {
    if let Some(declared) = crate::detectors::extract_frontmatter_field(content, "name") {
        return declared;
    }
    if let Some(heading) = first_h1_heading(content) {
        return heading;
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() >= 2 {
        parts[parts.len() - 2].to_string()
    } else {
        repo.to_string()
    }
}

/// True if `path` (a full repo-relative path to a blob) is a SKILL.md inside
/// `scope_path`, no deeper than `max_depth` path segments *below the scope
/// root* — not the repo root. Pointing a URL at a specific subdirectory
/// (e.g. `tree/main/skills/graphify`) should search relative to that
/// subdirectory, not force raising `max_depth` to compensate for how deep
/// the subdirectory already sits in the repo. `scope_path` empty means
/// search the whole repo, matching the pre-scoping behavior.
///
/// Uses a `/`-boundary check (not a bare prefix match) so a scope of
/// `skills/human-review` doesn't also match `skills/human-review-extra` —
/// a real bug in the naive `startsWith` version of this check.
fn skill_md_in_scope(path: &str, scope_path: &str, max_depth: usize) -> bool {
    if !path.to_uppercase().ends_with("SKILL.MD") {
        return false;
    }
    let relative = if scope_path.is_empty() {
        path
    } else {
        match path
            .strip_prefix(scope_path)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            Some(rest) => rest,
            None => return false, // outside the requested scope entirely
        }
    };
    relative.split('/').count() <= max_depth
}

/// Search a GitHub repo (optionally scoped to one subdirectory) for
/// SKILL.md files, fetch each one, and return (skill_name, content) pairs.
async fn github_find_skill_mds(
    owner: &str,
    repo: &str,
    branch_hint: &str, // "HEAD" means resolve from API
    scope_path: &str,  // "" = whole repo; otherwise a subdirectory to search within
    max_depth: usize,  // max path segments below scope_path, e.g. 2 = "dir/SKILL.md"
) -> Result<Vec<(String, String)>, String> {
    let client = reqwest::Client::builder()
        .user_agent("contextbar")
        .build()
        .map_err(|e| e.to_string())?;

    // Resolve "HEAD" → actual default branch name (the trees API rejects "HEAD")
    let branch = if branch_hint == "HEAD" {
        let repo_resp = client
            .get(format!("https://api.github.com/repos/{owner}/{repo}"))
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !repo_resp.status().is_success() {
            return Err(format!(
                "GitHub API error {} for {owner}/{repo} — repo may be private or not exist",
                repo_resp.status()
            ));
        }
        let meta: serde_json::Value = repo_resp.json().await.map_err(|e| e.to_string())?;
        meta["default_branch"]
            .as_str()
            .unwrap_or("main")
            .to_string()
    } else {
        branch_hint.to_string()
    };

    let raw_base = format!("https://raw.githubusercontent.com/{owner}/{repo}/{branch}");
    let api_url =
        format!("https://api.github.com/repos/{owner}/{repo}/git/trees/{branch}?recursive=1");

    let tree_resp = client
        .get(&api_url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !tree_resp.status().is_success() {
        return Err(format!(
            "GitHub API error {} fetching tree for {owner}/{repo}@{branch}",
            tree_resp.status()
        ));
    }

    let tree: serde_json::Value = tree_resp.json().await.map_err(|e| e.to_string())?;
    let items = tree["tree"]
        .as_array()
        .ok_or_else(|| "unexpected GitHub API response".to_string())?;

    let skill_paths: Vec<String> = items
        .iter()
        .filter_map(|item| {
            let path = item["path"].as_str()?;
            let type_ = item["type"].as_str()?;
            if type_ != "blob" {
                return None;
            }
            skill_md_in_scope(path, scope_path, max_depth).then(|| path.to_string())
        })
        .collect();

    if skill_paths.is_empty() {
        return Err(if scope_path.is_empty() {
            format!(
                "no SKILL.md found in {owner}/{repo} (searched up to {max_depth} directory levels)"
            )
        } else {
            format!(
                "no SKILL.md found in {owner}/{repo}/{scope_path} (searched up to {max_depth} directory levels below that path)"
            )
        });
    }

    // Fetch each SKILL.md and validate
    let mut results = Vec::new();
    for path in &skill_paths {
        let raw_url = format!("{raw_base}/{path}");
        let resp = client
            .get(&raw_url)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            continue;
        }
        let content = resp.text().await.map_err(|e| e.to_string())?;
        if validate_skill_content(&content).is_err() {
            continue;
        }
        let name = skill_name_for(path, repo, &content);
        results.push((name, content));
    }

    if results.is_empty() {
        return Err(format!(
            "SKILL.md files found in {owner}/{repo} but none had valid content"
        ));
    }

    Ok(results)
}

#[tauri::command]
async fn install_skill_from_url(
    db: tauri::State<'_, db::DbState>,
    agent_ids: Vec<String>,
    url: String,
    name: Option<String>,
    max_depth: Option<u32>,
) -> Result<Vec<String>, String> {
    let depth = max_depth.unwrap_or(2).clamp(1, 10) as usize;

    // GitHub repo/tree URL → search the repo with the API
    if let Some((owner, repo, branch, scope_path)) = parse_github_repo_url(&url) {
        let skills = github_find_skill_mds(&owner, &repo, &branch, &scope_path, depth).await?;
        let multi = skills.len() > 1;
        let mut all_paths = Vec::new();
        for (skill_name, content) in skills {
            // Single skill: name param replaces the dir name entirely.
            // Multiple skills: name param becomes a prefix → "{prefix}-{dir_name}".
            let final_name = match &name {
                Some(prefix) if multi => format!("{}-{}", prefix.trim(), skill_name),
                Some(n) => n.trim().to_string(),
                None => skill_name,
            };
            let slug = slugify(&final_name);
            if slug.is_empty() {
                continue;
            }
            db::cache_skill(&db, &slug, &content, "url", Some(&url));
            for agent_id in &agent_ids {
                let dir = skill_dir_for(agent_id)?;
                let path = write_skill_file(&dir, &slug, &content)?;
                db::log_event(&db, "skill_installed_url", agent_id, &slug, Some(&url));
                all_paths.push(path);
            }
        }
        return Ok(all_paths);
    }

    // Blob URL or raw URL or non-GitHub URL → fetch directly
    let fetch_url = github_blob_to_raw(&url).unwrap_or_else(|| url.clone());
    let response = reqwest::get(&fetch_url).await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}: {}", response.status(), fetch_url));
    }
    let content = response.text().await.map_err(|e| e.to_string())?;
    validate_skill_content(&content)?;

    let derived_name = name.unwrap_or_else(|| {
        url.split('/')
            .next_back()
            .unwrap_or("skill")
            .trim_end_matches(".md")
            .to_string()
    });
    let slug = slugify(derived_name.trim());
    if slug.is_empty() {
        return Err("could not derive a valid skill name from URL".into());
    }

    db::cache_skill(&db, &slug, &content, "url", Some(&url));
    let mut paths = Vec::new();
    for agent_id in &agent_ids {
        let dir = skill_dir_for(agent_id)?;
        let path = write_skill_file(&dir, &slug, &content)?;
        db::log_event(&db, "skill_installed_url", agent_id, &slug, Some(&url));
        paths.push(path);
    }
    Ok(paths)
}

#[tauri::command]
fn install_skill_from_path(
    db: tauri::State<'_, db::DbState>,
    agent_ids: Vec<String>,
    src_path: String,
    name: Option<String>,
) -> Result<Vec<String>, String> {
    let src = std::path::Path::new(&src_path);
    if !src.exists() {
        return Err(format!("path not found: {src_path}"));
    }

    let content = if src.is_file() {
        let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext != "md" {
            return Err(format!(
                "expected a .md file, got .{ext} — point to a SKILL.md file or a directory containing one"
            ));
        }
        std::fs::read_to_string(src).map_err(|e| e.to_string())?
    } else if src.is_dir() {
        // Look for SKILL.md inside directory
        let skill_md = src.join("SKILL.md");
        if skill_md.exists() {
            std::fs::read_to_string(&skill_md).map_err(|e| e.to_string())?
        } else {
            return Err(format!("no SKILL.md found in {src_path}"));
        }
    } else {
        return Err(format!("unsupported path type: {src_path}"));
    };
    validate_skill_content(&content)?;

    let derived_name = name.unwrap_or_else(|| {
        src.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("skill")
            .to_string()
    });
    let slug = slugify(derived_name.trim());
    if slug.is_empty() {
        return Err("could not derive a valid skill name from path".into());
    }

    db::cache_skill(&db, &slug, &content, "local", Some(&src_path));
    let mut paths = Vec::new();
    for agent_id in &agent_ids {
        let dir = skill_dir_for(agent_id)?;
        let path = write_skill_file(&dir, &slug, &content)?;
        db::log_event(
            &db,
            "skill_installed_path",
            agent_id,
            &slug,
            Some(&src_path),
        );
        paths.push(path);
    }
    Ok(paths)
}

/// Strip ANSI escape sequences and noisy CLI UI characters from `skills` CLI output.
/// Keeps lines that contain meaningful text; drops ASCII art banners, spinner frames, and
/// lines that are purely box-drawing / block chars.
fn clean_skills_output(raw: &str) -> String {
    // Remove ANSI CSI sequences: ESC [ ... m  (colours, bold, etc.)
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            // skip until we hit a letter that ends the sequence
            i += 2;
            while i < bytes.len() && !bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            i += 1; // skip the final letter
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }

    // Keep only lines that have at least one ASCII letter or digit,
    // and don't look like a spinner frame (lines whose non-space content
    // is entirely box/block/spinner Unicode).
    out.lines()
        .filter(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return false;
            }
            // Must contain at least one ASCII alphanumeric character
            trimmed.chars().any(|c| c.is_ascii_alphanumeric())
        })
        .map(|line| line.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Map our tool ID to the agent name expected by the `skills` CLI (vercel-labs/skills).
fn skills_agent_name(agent_id: &str) -> Option<String> {
    crate::engine::load_manifest(agent_id).and_then(|m| m.skills_agent_name)
}

#[tauri::command]
async fn install_skill_from_github(
    app: tauri::AppHandle,
    db: tauri::State<'_, db::DbState>,
    agent_ids: Vec<String>,
    source: String,
    skill_filter: Option<String>,
) -> Result<String, String> {
    let npx = installer::find_npx().ok_or("npx not found — install Node.js to use this feature")?;

    let mut combined_output = String::new();

    for agent_id in &agent_ids {
        let agent = skills_agent_name(agent_id)
            .ok_or_else(|| format!("'{agent_id}' is not supported by the skills CLI"))?;

        let mut cmd = tokio::process::Command::new(&npx);
        cmd.args([
            "skills",
            "add",
            source.trim(),
            "--agent",
            &agent,
            "--global",
            "--copy",
            "-y",
        ]);

        if let Some(ref filter) = skill_filter {
            let f = filter.trim();
            if !f.is_empty() {
                cmd.args(["--skill", f]);
            }
        }

        let output = cmd
            .output()
            .await
            .map_err(|e| format!("failed to run npx: {e}"))?;

        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();

        if !output.status.success() {
            let cleaned = clean_skills_output(&format!("{stderr}{stdout}"));
            return Err(format!("skills add failed:\n{cleaned}"));
        }

        db::log_event(&db, "skill_github_installed", agent_id, source.trim(), None);
        if !combined_output.is_empty() {
            combined_output.push('\n');
        }
        combined_output.push_str(&clean_skills_output(stdout.trim()));
    }

    let _ = app.emit("agents-changed", ());
    Ok(combined_output)
}

#[tauri::command]
fn read_text_file(path: String) -> Result<String, String> {
    let p = std::path::Path::new(&path);

    // Only allow reads from known safe roots
    let home = dirs::home_dir().ok_or("cannot resolve home dir")?;
    let allowed_roots = [
        home.join(".claude"),
        home.join(".cursor"),
        home.join(".config"),
        home.join(".windsurf"),
        home.join(".codeium"),
        home.join("Library").join("Application Support"),
    ];
    let canonical = p.canonicalize().map_err(|e| e.to_string())?;
    if !allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        return Err(format!("access denied: {path}"));
    }

    const MAX_BYTES: u64 = 1024 * 1024; // 1 MB
    let meta = std::fs::metadata(&canonical).map_err(|e| e.to_string())?;
    if meta.len() > MAX_BYTES {
        return Err(format!("file too large ({} bytes)", meta.len()));
    }

    std::fs::read_to_string(&canonical).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// IPC commands – MCP client
// ---------------------------------------------------------------------------

#[tauri::command]
async fn query_mcp_tools(
    command: String,
    args: Vec<String>,
    url: Option<String>,
) -> Result<Vec<mcp_client::McpTool>, String> {
    mcp_client::query_tools(&command, &args, url.as_deref()).await
}

// ---------------------------------------------------------------------------
// IPC commands – skill / MCP toggles
// ---------------------------------------------------------------------------

/// Permanently delete a skill from a tool (both active and .disabled locations).
#[tauri::command]
fn remove_skill(
    db: tauri::State<'_, db::DbState>,
    agent_id: String,
    skill_name: String,
    skill_path: String,
) -> Result<(), String> {
    let path = validate_tool_path(&skill_path)?;
    // Also check the .disabled location
    let disabled_path = path
        .parent()
        .map(|p| p.join(".disabled").join(&skill_name))
        .filter(|p| p.exists());

    let mut deleted = false;
    if path.exists() {
        if path.is_dir() {
            std::fs::remove_dir_all(path).map_err(|e| e.to_string())?;
        } else {
            std::fs::remove_file(path).map_err(|e| e.to_string())?;
        }
        deleted = true;
    }
    if let Some(dp) = disabled_path {
        if dp.is_dir() {
            let _ = std::fs::remove_dir_all(&dp);
        } else {
            let _ = std::fs::remove_file(&dp);
        }
        deleted = true;
    }
    if !deleted {
        return Err(format!("skill not found at {skill_path}"));
    }
    db::log_event(&db, "skill_removed", &agent_id, &skill_name, None);
    Ok(())
}

#[tauri::command]
fn set_skill_active(
    db: tauri::State<'_, db::DbState>,
    agent_id: String,
    skill_name: String,
    skill_path: String,
    source_id: Option<String>,
    active: bool,
) -> Result<(), String> {
    validate_tool_path(&skill_path)?;
    use crate::engine::manifest::SkillSourceSpec;
    use crate::engine::resolve::expand_home;

    let result = if let Some(sid) = &source_id {
        if let Some(manifest) = crate::engine::load_manifest(&agent_id) {
            let home = dirs::home_dir().ok_or("cannot find home dir")?;
            let matched = manifest
                .skill_sources
                .iter()
                .enumerate()
                .find(|(idx, s)| s.id.as_deref().unwrap_or(&format!("source_{idx}")) == sid);
            if let Some((_, source)) = matched {
                if let SkillSourceSpec::ExtensionDirSkills { .. } = &source.spec {
                    return Err(
                        "Plugin skills cannot be toggled individually — disable the plugin instead"
                            .to_string(),
                    );
                } else if let SkillSourceSpec::TomlConfigDirectory {
                    config_file,
                    config_key_path,
                    path_field,
                    enabled_field,
                    ..
                } = &source.spec
                {
                    let config_path = expand_home(config_file, &home);
                    app_state::toggle_toml_config_skill(
                        &config_path.to_string_lossy(),
                        config_key_path,
                        path_field,
                        enabled_field,
                        &skill_path,
                        active,
                    )
                } else {
                    app_state::move_skill_folder(&skill_path, &skill_name, active)
                }
            } else {
                app_state::move_skill_folder(&skill_path, &skill_name, active)
            }
        } else {
            app_state::move_skill_folder(&skill_path, &skill_name, active)
        }
    } else {
        app_state::move_skill_folder(&skill_path, &skill_name, active)
    };

    if result.is_ok() {
        let detail = format!(r#"{{"active":{active}}}"#);
        db::log_event(&db, "skill_toggled", &agent_id, &skill_name, Some(&detail));
    }
    result
}

#[tauri::command]
fn set_mcp_active(
    db: tauri::State<'_, db::DbState>,
    agent_id: String,
    mcp_name: String,
    source_id: String,
    active: bool,
    extension_name: Option<String>,
) -> Result<(), String> {
    use crate::engine::manifest::McpSourceSpec;
    use crate::engine::resolve::expand_home;

    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    let manifest = crate::engine::load_manifest(&agent_id)
        .ok_or_else(|| format!("no manifest for '{agent_id}'"))?;

    for (idx, source) in manifest.mcp_sources.iter().enumerate() {
        let eff_id = source
            .id
            .clone()
            .unwrap_or_else(|| format!("source_{}", idx));
        if eff_id != source_id {
            continue;
        }

        let result = match &source.spec {
            McpSourceSpec::JsonKeyPair {
                file,
                active_key,
                disabled_key,
                inline_toggle_field,
                ..
            } => {
                let path = expand_home(file, &home);
                if let Some(field) = inline_toggle_field.as_deref() {
                    app_state::toggle_json_mcp_enabled(
                        &path.to_string_lossy(),
                        active_key,
                        &mcp_name,
                        active,
                        field,
                    )
                } else {
                    let dk = disabled_key.as_deref().ok_or(
                        "source has no disabled_key; toggling not supported for this source",
                    )?;
                    app_state::move_mcp_in_config(
                        &path.to_string_lossy(),
                        &mcp_name,
                        active,
                        active_key,
                        dk,
                    )
                }
            }
            McpSourceSpec::TomlKeyPair {
                file,
                active_key,
                disabled_key,
                inline_toggle_field,
            } => {
                let path = expand_home(file, &home);
                if let Some(field) = inline_toggle_field.as_deref() {
                    app_state::toggle_toml_mcp_enabled(
                        &path.to_string_lossy(),
                        active_key,
                        &mcp_name,
                        active,
                        field,
                    )
                } else {
                    let dk = disabled_key.as_deref().ok_or(
                        "source has no disabled_key; toggling not supported for this source",
                    )?;
                    app_state::move_mcp_in_toml_config(
                        &path.to_string_lossy(),
                        &mcp_name,
                        active,
                        active_key,
                        dk,
                    )
                }
            }
            McpSourceSpec::ExtensionDir {
                enablement_file: Some(ef),
                ..
            } => {
                let ext_name = extension_name
                    .as_deref()
                    .ok_or("extension_name required for extension-dir MCP toggle")?;
                let ef_path = expand_home(ef, &home);
                app_state::toggle_extension_active(&ef_path.to_string_lossy(), ext_name, active)
            }
            McpSourceSpec::ExtensionDir { dir, .. } => {
                let ext_name = extension_name
                    .as_deref()
                    .ok_or("extension_name required for extension-dir MCP toggle")?;
                let plugin_dir = expand_home(dir, &home).join(ext_name);
                let mcp_config = plugin_dir.join("mcp_config.json");
                app_state::set_plugin_mcp_disabled(
                    &mcp_config.to_string_lossy(),
                    &mcp_name,
                    !active,
                )
            }
            _ => Err(format!("source '{source_id}' does not support toggling")),
        };
        if result.is_ok() {
            let detail = format!(r#"{{"active":{active}}}"#);
            db::log_event(&db, "mcp_toggled", &agent_id, &mcp_name, Some(&detail));
        }
        return result;
    }

    Err(format!(
        "source '{source_id}' not found in '{agent_id}' manifest"
    ))
}

// ---------------------------------------------------------------------------
// IPC commands – MCP validation + add / remove (v1.1)
// ---------------------------------------------------------------------------

#[derive(serde::Serialize)]
pub struct McpValidation {
    pub ok: bool,
    pub name_error: Option<String>,
    pub command_error: Option<String>,
    pub url_error: Option<String>,
}

impl McpValidation {
    fn pass() -> Self {
        Self {
            ok: true,
            name_error: None,
            command_error: None,
            url_error: None,
        }
    }
    fn fail(self) -> Self {
        Self { ok: false, ..self }
    }
}

/// Resolve a binary against PATH.
fn which_in_path(bin: &str) -> bool {
    let path_val = std::env::var("PATH").unwrap_or_default();
    std::env::split_paths(&path_val).any(|dir| {
        let p = dir.join(bin);
        p.exists() && p.metadata().map(|m| !m.is_dir()).unwrap_or(false)
    })
}

#[tauri::command]
fn validate_mcp(
    agent_id: String,
    name: String,
    command: Option<String>,
    url: Option<String>,
) -> McpValidation {
    use crate::engine::manifest::McpSourceSpec;
    use crate::engine::resolve::expand_home;

    let mut v = McpValidation::pass();

    // --- name ---
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() {
        v.name_error = Some("Name is required".into());
    } else if !trimmed_name
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        v.name_error =
            Some("Name may only contain letters, numbers, hyphens, underscores, dots".into());
    } else if let Ok(home) = dirs::home_dir().ok_or("") {
        // Check for existing name in tool's config
        if let Some(manifest) = crate::engine::load_manifest(&agent_id) {
            for source in &manifest.mcp_sources {
                if let McpSourceSpec::JsonKeyPair {
                    file,
                    active_key,
                    disabled_key,
                    ..
                } = &source.spec
                {
                    let path = expand_home(file, &home);
                    if let Ok(raw) = std::fs::read_to_string(&path) {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                            let check_key = |key: &str| {
                                val.get(key)
                                    .and_then(|v| v.as_object())
                                    .map(|obj| obj.contains_key(trimmed_name))
                                    .unwrap_or(false)
                            };
                            if check_key(active_key)
                                || disabled_key.as_deref().map(check_key).unwrap_or(false)
                            {
                                v.name_error = Some(format!(
                                    "MCP '{trimmed_name}' already exists in this tool"
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    // --- command (stdio) ---
    if url.is_none() {
        if let Some(cmd) = command.as_deref() {
            let cmd = cmd.trim();
            if cmd.is_empty() {
                v.command_error = Some("Command is required for stdio MCPs".into());
            } else if !which_in_path(cmd) {
                v.command_error = Some(format!(
                    "'{cmd}' not found on PATH — make sure it is installed and in your shell PATH"
                ));
            }
        }
    }

    // --- url (HTTP) ---
    if let Some(u) = url.as_deref() {
        let u = u.trim();
        if u.is_empty() {
            v.url_error = Some("URL is required".into());
        } else if !u.starts_with("http://") && !u.starts_with("https://") {
            v.url_error = Some("URL must start with http:// or https://".into());
        } else if !u.contains('.') && !u.contains("localhost") {
            v.url_error = Some("URL does not look valid — missing hostname".into());
        }
    }

    if v.name_error.is_some() || v.command_error.is_some() || v.url_error.is_some() {
        v.fail()
    } else {
        v
    }
}

/// Builds the JSON entry for a new MCP server, honoring the manifest's
/// `entry_*` shape overrides (e.g. OpenCode's "type" discriminator, array
/// "command", and "environment" instead of "env"). Pure and independently
/// testable — see `tests::build_json_mcp_entry_*` below.
#[allow(clippy::too_many_arguments)]
fn build_json_mcp_entry(
    command: Option<&str>,
    args: Option<&[String]>,
    url: Option<&str>,
    env: Option<&std::collections::HashMap<String, String>>,
    entry_type_field: Option<&str>,
    entry_type_local_value: Option<&str>,
    entry_type_remote_value: Option<&str>,
    entry_command_as_array: bool,
    entry_env_key: Option<&str>,
) -> serde_json::Value {
    let mut entry = if let Some(u) = url {
        serde_json::json!({ "url": u })
    } else if entry_command_as_array {
        let mut cmd_arr = Vec::with_capacity(1 + args.map_or(0, <[String]>::len));
        cmd_arr.push(command.unwrap_or_default().to_string());
        cmd_arr.extend(args.iter().flat_map(|a| a.iter()).cloned());
        serde_json::json!({ "command": cmd_arr })
    } else {
        serde_json::json!({
            "command": command.unwrap_or(""),
            "args": args.unwrap_or(&[]),
        })
    };
    if let serde_json::Value::Object(ref mut obj) = entry {
        if let Some(field) = entry_type_field {
            let type_value = if url.is_some() {
                entry_type_remote_value
            } else {
                entry_type_local_value
            };
            if let Some(type_value) = type_value {
                obj.insert(field.to_string(), serde_json::json!(type_value));
            }
        }
        if let Some(env_map) = env {
            if !env_map.is_empty() {
                let env_key = entry_env_key.unwrap_or("env");
                obj.insert(env_key.to_string(), serde_json::json!(env_map));
            }
        }
    }
    entry
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn add_mcp(
    app: tauri::AppHandle,
    db: tauri::State<'_, db::DbState>,
    agent_id: String,
    name: String,
    command: Option<String>,
    args: Option<Vec<String>>,
    url: Option<String>,
    env: Option<std::collections::HashMap<String, String>>,
) -> Result<(), String> {
    use crate::engine::manifest::McpSourceSpec;
    use crate::engine::resolve::expand_home;

    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    let manifest = crate::engine::load_manifest(&agent_id)
        .ok_or_else(|| format!("no manifest for '{agent_id}'"))?;

    for source in &manifest.mcp_sources {
        let result = match &source.spec {
            McpSourceSpec::JsonKeyPair {
                file,
                active_key,
                entry_type_field,
                entry_type_local_value,
                entry_type_remote_value,
                entry_command_as_array,
                entry_env_key,
                ..
            } => {
                let path = expand_home(file, &home);
                let entry = build_json_mcp_entry(
                    command.as_deref(),
                    args.as_deref(),
                    url.as_deref(),
                    env.as_ref(),
                    entry_type_field.as_deref(),
                    entry_type_local_value.as_deref(),
                    entry_type_remote_value.as_deref(),
                    *entry_command_as_array,
                    entry_env_key.as_deref(),
                );
                Some(app_state::add_mcp_to_config(
                    &path.to_string_lossy(),
                    active_key,
                    &name,
                    entry,
                ))
            }
            McpSourceSpec::TomlKeyPair {
                file, active_key, ..
            } => {
                let path = expand_home(file, &home);
                Some(app_state::add_mcp_to_toml_config(
                    &path.to_string_lossy(),
                    active_key,
                    &name,
                    command.as_deref(),
                    args.as_deref().unwrap_or(&[]),
                    url.as_deref(),
                    env.as_ref(),
                ))
            }
            _ => None,
        };
        if let Some(result) = result {
            if result.is_ok() {
                db::log_event(&db, "mcp_added", &agent_id, &name, None);
                let args_slice = args.as_deref().unwrap_or(&[]);
                db::cache_mcp(&db, &name, command.as_deref(), args_slice, url.as_deref());
                // Enrich with validated source URL in background
                if let Some(pkg) =
                    installer::npm_package_from_mcp(command.as_deref().unwrap_or(""), args_slice)
                {
                    enrich_mcp_source_url(app.clone(), name.clone(), pkg);
                }
            }
            return result;
        }
    }
    Err(format!("'{agent_id}' has no writable MCP source"))
}

#[tauri::command]
fn install_agy_plugin(
    db: tauri::State<'_, db::DbState>,
    agent_id: String,
    plugin_dir: String,
) -> Result<(), String> {
    use crate::engine::resolve::expand_home;

    if agent_id != "agy" {
        return Err(format!(
            "install_agy_plugin is only supported for agy, not '{agent_id}'"
        ));
    }

    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    let plugin_path = expand_home(&plugin_dir, &home);

    if !plugin_path.join("gemini-extension.json").exists() {
        return Err(format!(
            "gemini-extension.json not found in {}",
            plugin_path.display()
        ));
    }

    let output = crate::doctor::shell_command("agy")
        .args(["plugin", "install", &plugin_path.to_string_lossy()])
        .output()
        .map_err(|e| format!("failed to run agy: {e}"))?;

    if output.status.success() {
        db::log_event(&db, "agy_plugin_installed", &agent_id, &plugin_dir, None);
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!("agy plugin install failed: {stderr}"))
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn remove_mcp(
    app: tauri::AppHandle,
    db: tauri::State<'_, db::DbState>,
    agent_id: String,
    mcp_name: String,
    source_id: String,
    // Install data passed from frontend so we can cache without re-detecting
    command: Option<String>,
    args: Option<Vec<String>>,
    url: Option<String>,
) -> Result<(), String> {
    use crate::engine::manifest::McpSourceSpec;
    use crate::engine::resolve::expand_home;

    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    let manifest = crate::engine::load_manifest(&agent_id)
        .ok_or_else(|| format!("no manifest for '{agent_id}'"))?;

    for (idx, source) in manifest.mcp_sources.iter().enumerate() {
        let eff_id = source
            .id
            .clone()
            .unwrap_or_else(|| format!("source_{}", idx));
        if eff_id != source_id {
            continue;
        }
        let result = match &source.spec {
            McpSourceSpec::JsonKeyPair {
                file,
                active_key,
                disabled_key,
                ..
            } => {
                let path = expand_home(file, &home);
                app_state::remove_mcp_from_config(
                    &path.to_string_lossy(),
                    active_key,
                    disabled_key.as_deref(),
                    &mcp_name,
                )
            }
            McpSourceSpec::TomlKeyPair {
                file, active_key, ..
            } => {
                let path = expand_home(file, &home);
                app_state::remove_mcp_from_toml_config(
                    &path.to_string_lossy(),
                    active_key,
                    &mcp_name,
                )
            }
            _ => Err(format!("source '{source_id}' does not support MCP removal")),
        };
        if result.is_ok() {
            db::log_event(&db, "mcp_removed", &agent_id, &mcp_name, None);
            let args_slice = args.as_deref().unwrap_or(&[]);
            db::cache_mcp(
                &db,
                &mcp_name,
                command.as_deref(),
                args_slice,
                url.as_deref(),
            );
            // Enrich with validated source URL if not already cached
            let needs_url = db::get_cached_mcp(&db, &mcp_name)
                .map(|c| c.source_url.is_none())
                .unwrap_or(false);
            if needs_url {
                if let Some(pkg) =
                    installer::npm_package_from_mcp(command.as_deref().unwrap_or(""), args_slice)
                {
                    enrich_mcp_source_url(app.clone(), mcp_name.clone(), pkg);
                }
            }
        }
        return result;
    }
    Err(format!(
        "source '{source_id}' not found in '{agent_id}' manifest"
    ))
}

// ---------------------------------------------------------------------------
// IPC commands – permissions (v0.11)
// ---------------------------------------------------------------------------

#[tauri::command]
fn get_capabilities(agent_id: String) -> Result<Vec<capabilities::CapabilityState>, String> {
    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    let manifest = crate::engine::load_manifest(&agent_id)
        .ok_or_else(|| format!("no manifest for '{agent_id}'"))?;
    Ok(capabilities::list(&manifest.capabilities, &home))
}

#[tauri::command]
fn set_capability(
    db: tauri::State<'_, db::DbState>,
    agent_id: String,
    capability_id: String,
    enabled: bool,
) -> Result<(), String> {
    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    let manifest = crate::engine::load_manifest(&agent_id)
        .ok_or_else(|| format!("no manifest for '{agent_id}'"))?;
    let spec = manifest
        .capabilities
        .iter()
        .find(|c| c.id == capability_id)
        .ok_or_else(|| format!("capability '{capability_id}' not in '{agent_id}' manifest"))?;
    capabilities::set(spec, &home, enabled)?;
    db::log_event(
        &db,
        "capability_toggled",
        &agent_id,
        &capability_id,
        Some(if enabled { "on" } else { "off" }),
    );
    Ok(())
}

#[tauri::command]
fn set_capability_value(
    db: tauri::State<'_, db::DbState>,
    agent_id: String,
    capability_id: String,
    value: String,
) -> Result<(), String> {
    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    let manifest = crate::engine::load_manifest(&agent_id)
        .ok_or_else(|| format!("no manifest for '{agent_id}'"))?;
    let spec = manifest
        .capabilities
        .iter()
        .find(|c| c.id == capability_id)
        .ok_or_else(|| format!("capability '{capability_id}' not in '{agent_id}' manifest"))?;
    capabilities::set_value(spec, &home, &value)?;
    db::log_event(
        &db,
        "capability_toggled",
        &agent_id,
        &capability_id,
        Some(&value),
    );
    Ok(())
}

#[tauri::command]
fn get_repo_agent_config(repo_path: String) -> Result<repo_config::RepoAgentConfig, String> {
    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    repo_config::read(&repo_path, &home)
}

#[tauri::command]
fn set_repo_permission_rule(
    db: tauri::State<'_, db::DbState>,
    repo_path: String,
    scope: repo_config::RepoScope,
    rule: String,
    section: permissions::PermissionSection,
    add: bool,
) -> Result<(), String> {
    repo_config::set_rule(&repo_path, scope, &rule, section, add)?;
    db::log_event(
        &db,
        "permission_set",
        "claude",
        &rule,
        Some(&format!("repo scope · {}", repo_path)),
    );
    Ok(())
}

#[tauri::command]
fn set_codex_repo_trust(
    db: tauri::State<'_, db::DbState>,
    repo_path: String,
    trusted: bool,
) -> Result<(), String> {
    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    repo_config::set_codex_trust(&repo_path, &home, trusted)?;
    db::log_event(
        &db,
        "permission_set",
        "codex",
        if trusted { "trusted" } else { "untrusted" },
        Some(&repo_path),
    );
    Ok(())
}

#[tauri::command]
fn get_repo_capabilities(
    agent_id: String,
    repo_path: String,
) -> Result<Vec<capabilities::RepoCapabilityState>, String> {
    repo_config::validate_repo_path(&repo_path)?;
    let manifest = crate::engine::load_manifest(&agent_id)
        .ok_or_else(|| format!("no manifest for '{agent_id}'"))?;
    Ok(capabilities::repo_list(
        &manifest.capabilities,
        std::path::Path::new(&repo_path),
    ))
}

#[tauri::command]
fn set_repo_capability(
    db: tauri::State<'_, db::DbState>,
    agent_id: String,
    repo_path: String,
    capability_id: String,
    state: String,
) -> Result<(), String> {
    repo_config::validate_repo_path(&repo_path)?;
    let manifest = crate::engine::load_manifest(&agent_id)
        .ok_or_else(|| format!("no manifest for '{agent_id}'"))?;
    let spec = manifest
        .capabilities
        .iter()
        .find(|c| c.id == capability_id)
        .ok_or_else(|| format!("capability '{capability_id}' not in '{agent_id}' manifest"))?;
    capabilities::repo_set(spec, std::path::Path::new(&repo_path), &state)?;
    db::log_event(
        &db,
        "capability_toggled",
        &agent_id,
        &capability_id,
        Some(&format!("{state} · repo {repo_path}")),
    );
    Ok(())
}

#[tauri::command]
fn get_codex_profiles() -> Result<capabilities::CodexProfiles, String> {
    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    Ok(capabilities::codex_profiles(&home))
}

#[tauri::command]
fn get_permissions(agent_id: String) -> Result<permissions::AgentPermissions, String> {
    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    let manifest = crate::engine::load_manifest(&agent_id)
        .ok_or_else(|| format!("no manifest for '{agent_id}'"))?;
    let spec = manifest
        .permissions
        .ok_or_else(|| format!("'{agent_id}' manifest has no permissions section"))?;
    permissions::read(&spec, &home)
}

#[tauri::command]
fn add_permission_rule(
    agent_id: String,
    rule: String,
    section: permissions::PermissionSection,
) -> Result<(), String> {
    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    let manifest = crate::engine::load_manifest(&agent_id)
        .ok_or_else(|| format!("no manifest for '{agent_id}'"))?;
    let spec = manifest
        .permissions
        .ok_or_else(|| format!("'{agent_id}' manifest has no permissions section"))?;
    permissions::add_rule(&spec, &home, &rule, section)
}

#[tauri::command]
fn remove_permission_rule(
    agent_id: String,
    rule: String,
    section: permissions::PermissionSection,
) -> Result<(), String> {
    let home = dirs::home_dir().ok_or("cannot find home dir")?;
    let manifest = crate::engine::load_manifest(&agent_id)
        .ok_or_else(|| format!("no manifest for '{agent_id}'"))?;
    let spec = manifest
        .permissions
        .ok_or_else(|| format!("'{agent_id}' manifest has no permissions section"))?;
    permissions::remove_rule(&spec, &home, &rule, section)
}

// ---------------------------------------------------------------------------
// IPC commands – backup / restore
// ---------------------------------------------------------------------------

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BackupEntry {
    timestamp_ms: u128,
    path: String,
}

#[tauri::command]
fn list_config_backups(config_path: String) -> Vec<BackupEntry> {
    if validate_tool_path(&config_path).is_err() {
        return vec![];
    }
    backup::list_snapshots(&config_path)
        .into_iter()
        .map(|(ts, p)| BackupEntry {
            timestamp_ms: ts,
            path: p.to_string_lossy().to_string(),
        })
        .collect()
}

#[tauri::command]
fn restore_config_backup(config_path: String, timestamp_ms: u128) -> Result<(), String> {
    validate_tool_path(&config_path)?;
    // Snapshot the current file before overwriting so the restore itself is undoable.
    if let Err(e) = backup::snapshot(&config_path) {
        eprintln!("[backup] pre-restore snapshot failed: {e}");
    }
    backup::restore_snapshot(&config_path, timestamp_ms)
}

#[tauri::command]
fn read_backup_content(backup_path: String) -> Result<String, String> {
    let p = std::path::Path::new(&backup_path);
    // Only allow reads from the contextbar backup directory.
    let data_dir = dirs::data_dir()
        .ok_or("cannot resolve data dir")?
        .join("contextbar")
        .join("backups");
    let canonical = p.canonicalize().map_err(|e| e.to_string())?;
    if !canonical.starts_with(&data_dir) {
        return Err("access denied: path outside backup directory".to_string());
    }
    std::fs::read_to_string(&canonical).map_err(|e| e.to_string())
}

#[tauri::command]
fn read_config_content(config_path: String) -> Result<String, String> {
    validate_tool_path(&config_path)?;
    std::fs::read_to_string(&config_path).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// IPC commands – npm installer (v0.13)
// ---------------------------------------------------------------------------

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct NpmInstallState {
    package: Option<String>,
    installed_version: Option<String>,
    is_npx: bool,
}

#[tauri::command]
fn get_mcp_install_state(command: String, args: Vec<String>) -> NpmInstallState {
    let package = installer::npm_package_from_mcp(&command, &args);
    let is_npx = package.is_some();
    let installed_version = package
        .as_deref()
        .and_then(installer::get_npm_installed_version);
    NpmInstallState {
        package,
        installed_version,
        is_npx,
    }
}

#[tauri::command]
async fn install_mcp_npm(
    app: tauri::AppHandle,
    agent_id: String,
    mcp_name: String,
    package_name: String,
) -> Result<String, String> {
    let version = installer::install_npm_global(&package_name).await?;
    let detail = format!(
        r#"{{"version":"{}","package":"{}"}}"#,
        version, package_name
    );
    let db = app.state::<db::DbState>();
    db::log_event(
        &db,
        "mcp_npm_installed",
        &agent_id,
        &mcp_name,
        Some(&detail),
    );

    // Clear the doctor "pkg-missing" notification now that the package is installed.
    let dedup_key = format!("doctor:mcp:{}:{}:pkg-missing", agent_id, mcp_name);
    db::dismiss_by_dedup_key(&db, &dedup_key);

    let _ = app.emit("agents-changed", ());
    let _ = app.emit("notifications-changed", ());
    Ok(version)
}

#[tauri::command]
async fn get_mcp_npm_latest(package_name: String) -> Option<String> {
    installer::get_npm_latest_version(&package_name).await
}

// ---------------------------------------------------------------------------
// IPC commands – notifications (v0.9)
// ---------------------------------------------------------------------------

#[tauri::command]
fn get_notifications(db: tauri::State<'_, db::DbState>) -> Result<Vec<db::Notification>, String> {
    db::get_active_notifications(&db).map_err(|e| e.to_string())
}

#[tauri::command]
fn dismiss_notification(db: tauri::State<'_, db::DbState>, id: i64) -> Result<(), String> {
    db::dismiss_notification(&db, id).map_err(|e| e.to_string())
}

#[tauri::command]
fn dismiss_all_notifications(db: tauri::State<'_, db::DbState>) -> Result<(), String> {
    db::dismiss_all_notifications(&db).map_err(|e| e.to_string())
}

#[derive(serde::Serialize)]
struct AuditEvent {
    id: i64,
    ts_ms: i64,
    event_type: String,
    agent_id: String,
    item_name: String,
    detail: Option<String>,
}

#[tauri::command]
fn get_audit_log(
    db: tauri::State<'_, db::DbState>,
    limit: Option<i64>,
) -> Result<Vec<AuditEvent>, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    let limit = limit.unwrap_or(200);
    let mut stmt = conn
        .prepare(
            "SELECT id, ts_ms, event_type, agent_id, item_name, detail
             FROM audit_events ORDER BY id DESC LIMIT ?1",
        )
        .map_err(|e| e.to_string())?;
    let events = stmt
        .query_map([limit], |row| {
            Ok(AuditEvent {
                id: row.get(0)?,
                ts_ms: row.get(1)?,
                event_type: row.get(2)?,
                agent_id: row.get(3)?,
                item_name: row.get(4)?,
                detail: row.get(5)?,
            })
        })
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();
    Ok(events)
}

// ---------------------------------------------------------------------------
// IPC commands – debug helpers
// ---------------------------------------------------------------------------

#[cfg(debug_assertions)]
#[tauri::command]
fn debug_add_notification(
    db: tauri::State<'_, db::DbState>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    // Use a timestamp-based key so each click creates a new notification
    let key = format!(
        "debug:test:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    );
    db::add_notification(
        &db,
        "warn",
        "Test notification",
        "This is a test notification. Doctor fires real ones when an MCP binary is missing from PATH.",
        Some(&key),
    ).map_err(|e| e.to_string())?;
    let _ = app.emit("notifications-changed", ());
    Ok(())
}

#[cfg(not(debug_assertions))]
#[tauri::command]
fn debug_add_notification(
    _db: tauri::State<'_, db::DbState>,
    _app: tauri::AppHandle,
) -> Result<(), String> {
    Err("not available in release builds".to_string())
}

// ---------------------------------------------------------------------------
// IPC commands – app lifecycle
// ---------------------------------------------------------------------------

#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

// ---------------------------------------------------------------------------
// IPC commands – updater
// ---------------------------------------------------------------------------

#[tauri::command]
async fn check_for_update(app: tauri::AppHandle) -> Result<Option<serde_json::Value>, String> {
    use tauri_plugin_updater::UpdaterExt;
    match app.updater().map_err(|e| e.to_string())?.check().await {
        Ok(Some(update)) => Ok(Some(serde_json::json!({
            "version": update.version,
            "currentVersion": update.current_version,
        }))),
        Ok(None) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_updater::UpdaterExt;
    let update = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "No update available".to_string())?;
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(|e| e.to_string())?;
    app.restart();
}

#[tauri::command]
async fn run_doctor() -> Result<Vec<doctor::DoctorSection>, String> {
    let tools = tokio::task::spawn_blocking(detectors::detect_all)
        .await
        .map_err(|e| e.to_string())?;
    Ok(doctor::report(&tools))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// App entry point
// ---------------------------------------------------------------------------

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            // Second instance tried to launch — toggle existing window instead
            toggle_main_window(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_positioner::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        // Persist size/position of the expanded window only — the popover is
        // always re-anchored to the tray and must stay out of state restore.
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_denylist(&["main"])
                .build(),
        )
        .setup(|app| {
            app.manage(db::open());

            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let quit = MenuItem::with_id(app, "quit", "Quit Context Bar", true, None::<&str>)?;
            let settings = MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&settings, &quit])?;

            let tray = TrayIconBuilder::with_id(kb::commands::TRAY_ID)
                .icon(tauri::include_image!("icons/tray_icon@2x.png"))
                .icon_as_template(true)
                .menu(&menu)
                .tooltip("Context Bar\nAgentic context management.")
                .show_menu_on_left_click(false)
                .on_tray_icon_event(|tray, event| {
                    tauri_plugin_positioner::on_tray_event(tray.app_handle(), &event);
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        toggle_main_window(app);
                    }
                })
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "quit" => app.exit(0),
                    "settings" => open_main_window(app, Some("settings")),
                    _ => {}
                })
                .build(app)?;

            let _tray = tray;

            // Register global shortcut
            {
                use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
                let shortcut_str = get_shortcut();
                if let Ok(shortcut) = shortcut_str.parse::<Shortcut>() {
                    let _ = app.global_shortcut().on_shortcut(
                        shortcut,
                        move |app_handle, _shortcut, event| {
                            if event.state() == ShortcutState::Pressed {
                                toggle_main_window(app_handle);
                            }
                        },
                    );
                }
            }

            // Start FSEvents file watcher — emits "agents-changed" to frontend
            watcher::start(app.handle().clone());
            kb::commands::watch(app.handle().clone());

            // Initial Doctor run — detect missing MCP binaries
            {
                let app_bg = app.handle().clone();
                std::thread::spawn(move || {
                    let agents = detectors::detect_all();
                    let db = app_bg.state::<db::DbState>();
                    doctor::run(&agents, &db, &app_bg);
                });
            }

            // In test mode, auto-open the window so WebDriver can connect
            #[cfg(debug_assertions)]
            if std::env::var("AICONTEXTBAR_TEST").is_ok() {
                open_main_window(app.handle(), None);
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_agents,
            kb::commands::kb_list,
            kb::commands::kb_history,
            kb::commands::kb_create,
            kb::commands::kb_set_shared,
            kb::commands::kb_update,
            kb::commands::kb_set_done,
            kb::commands::kb_delete,
            kb::commands::kb_undelete,
            kb::commands::kb_install_skill,
            list_sessions,
            get_session,
            get_session_drivers,
            list_session_projects,
            get_history_stats,
            list_worktrees,
            remove_worktree,
            delete_branch,
            get_open_prs,
            get_git_cli_status,
            resume_in_terminal,
            get_resume_command,
            get_handoff_candidates,
            generate_handoff,
            get_file_mtimes,
            list_terminals,
            get_terminal,
            set_terminal,
            is_vscode_installed,
            open_in_vscode,
            warm_session_stats,
            search_transcripts,
            get_usage_windows,
            get_session_meta,
            set_session_pinned,
            set_session_tags,
            set_session_name,
            get_repo_meta,
            set_repo_name,
            set_repo_notes,
            get_capabilities,
            set_capability,
            set_capability_value,
            get_codex_profiles,
            get_repo_agent_config,
            set_repo_permission_rule,
            set_codex_repo_trust,
            get_repo_capabilities,
            set_repo_capability,
            get_session_insights,
            get_context_efficiency,
            get_first_session_ts,
            get_token_activity,
            get_commit_activity,
            get_agent_activity,
            get_skill_full_description,
            hide_window,
            open_expanded_window,
            get_version,
            get_autostart,
            set_autostart,
            get_shortcut,
            set_shortcut,
            get_vibrancy,
            set_vibrancy,
            read_skill_dir,
            request_folder_access,
            read_markdown_file,
            open_path,
            reveal_in_finder,
            open_url,
            warm_skill_cache,
            get_skill_cache_status,
            add_skill_to_agent,
            warm_mcp_cache,
            get_all_cached_mcps,
            get_mcp_cache_status,
            create_skill,
            install_skill_from_url,
            install_skill_from_path,
            install_skill_from_github,
            read_text_file,
            check_for_update,
            install_update,
            run_doctor,
            query_mcp_tools,
            remove_skill,
            set_skill_active,
            set_mcp_active,
            validate_mcp,
            add_mcp,
            install_agy_plugin,
            remove_mcp,
            list_config_backups,
            restore_config_backup,
            read_backup_content,
            read_config_content,
            get_permissions,
            add_permission_rule,
            remove_permission_rule,
            get_mcp_install_state,
            install_mcp_npm,
            get_mcp_npm_latest,
            debug_add_notification,
            get_notifications,
            dismiss_notification,
            dismiss_all_notifications,
            get_audit_log,
            quit_app,
            check_accessibility,
            open_accessibility_settings,
            open_files_and_folders_settings,
        ])
        .run(tauri::generate_context!())
        .expect("error running Context Bar");
}

// ---------------------------------------------------------------------------
// Window helpers
// ---------------------------------------------------------------------------

fn toggle_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        if window.is_visible().unwrap_or(false) {
            let _ = window.hide();
        } else {
            let _ = window.show();
            let _ = window.move_window(Position::TrayCenter);
            let _ = window.set_focus();
        }
    } else {
        open_main_window(app, None);
    }
}

fn open_main_window(app: &tauri::AppHandle, hash: Option<&str>) {
    let url = match hash {
        Some(h) => WebviewUrl::App(format!("/#{}", h).into()),
        None => WebviewUrl::default(),
    };
    if let Some(window) = app.get_webview_window("main") {
        // Navigate existing window to settings hash
        // Use JSON-encode to prevent JS injection via hash value
        let hash_json = serde_json::to_string(hash.unwrap_or("")).unwrap_or_default();
        let _ = window.eval(format!("window.location.hash = {hash_json}"));
        let _ = window.show();
        let _ = window.move_window(Position::TrayCenter);
        let _ = window.set_focus();
        return;
    }
    let window = WebviewWindowBuilder::new(app, "main", url)
        .title("Context Bar")
        .inner_size(380.0, 520.0)
        .resizable(false)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .build()
        .unwrap();

    #[cfg(target_os = "macos")]
    if get_vibrancy() {
        use window_vibrancy::{apply_vibrancy, NSVisualEffectMaterial};
        let _ = apply_vibrancy(&window, NSVisualEffectMaterial::HudWindow, None, None);
    }

    let win_blur = window.clone();
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::Focused(false) = event {
            let _ = win_blur.hide();
        }
    });
    let _ = window.show();
    let _ = window.move_window(Position::TrayCenter);
    let _ = window.set_focus();
}

/// Show (or create) the large "expanded" app window. Unlike the tray popover
/// it is a normal decorated, resizable window that survives losing focus.
/// `section` deep-links via URL hash (e.g. "sessions"), mirroring the
/// `#settings` convention used by `open_main_window`.
fn show_expanded_window(app: &tauri::AppHandle, section: Option<&str>) {
    // While the expanded window is open the app behaves like a regular app
    // (dock icon, Cmd-Tab); it reverts to a tray-only accessory on close.
    #[cfg(target_os = "macos")]
    let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);

    if let Some(window) = app.get_webview_window("expanded") {
        if let Some(s) = section {
            // JSON-encode to prevent JS injection via hash value
            let hash_json = serde_json::to_string(s).unwrap_or_default();
            let _ = window.eval(format!("window.location.hash = {hash_json}"));
        }
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }
    let url = match section {
        Some(s) => WebviewUrl::App(format!("/#{}", s).into()),
        None => WebviewUrl::default(),
    };
    if let Ok(window) = WebviewWindowBuilder::new(app, "expanded", url)
        .title("Context Bar")
        .inner_size(1000.0, 700.0)
        .min_inner_size(800.0, 560.0)
        .resizable(true)
        .build()
    {
        #[cfg(target_os = "macos")]
        {
            let app_handle = app.clone();
            window.on_window_event(move |event| {
                if let tauri::WindowEvent::Destroyed = event {
                    let _ = app_handle.set_activation_policy(tauri::ActivationPolicy::Accessory);
                }
            });
        }
        let _ = window.set_focus();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_json_mcp_entry, github_blob_to_raw, parse_github_repo_url, percent_encode_path,
        resume_shell_command, skill_md_in_scope, skill_name_for, validate_skill_content,
        validate_tool_path,
    };
    use super::{probe_access, resolve_symlinks_lexically};

    #[test]
    fn probe_access_handles_files_and_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("SKILL.md");
        std::fs::write(&file, "x").unwrap();
        assert!(probe_access(dir.path()).is_ok());
        assert!(
            probe_access(&file).is_ok(),
            "a file must not fail as ENOTDIR"
        );
        assert!(probe_access(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn resolve_symlinks_lexically_follows_relative_and_nested_links() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("docs").join("skills").join("canvas");
        std::fs::create_dir_all(&real).unwrap();
        let skills = root.path().join("claude-skills");
        std::fs::create_dir(&skills).unwrap();
        std::os::unix::fs::symlink("../docs/skills/canvas", skills.join("canvas")).unwrap();

        let resolved = resolve_symlinks_lexically(&skills.join("canvas").join("SKILL.md"));
        assert_eq!(
            resolved
                .canonicalize()
                .unwrap_or(resolved.clone())
                .parent()
                .unwrap()
                .canonicalize()
                .unwrap(),
            real.canonicalize().unwrap()
        );
    }

    #[test]
    fn resume_shell_command_accepts_opencode_underscore_ids() {
        let home = dirs::home_dir().unwrap();
        let (cmd, _) = resume_shell_command(
            home.to_str().unwrap(),
            Some("ses_f95be6104ffeLwDDmkIqIr9x3C"),
            Some("opencode"),
        )
        .expect("underscore session id should be accepted");
        assert!(cmd.contains("opencode --session ses_f95be6104ffeLwDDmkIqIr9x3C"));
    }

    #[test]
    fn resume_shell_command_rejects_shell_metacharacters_in_session_id() {
        let home = dirs::home_dir().unwrap();
        let err = resume_shell_command(
            home.to_str().unwrap(),
            Some("abc; rm -rf /"),
            Some("claude"),
        )
        .unwrap_err();
        assert_eq!(err, "invalid session id");
    }

    #[test]
    fn build_json_mcp_entry_default_shape_unchanged() {
        let entry = build_json_mcp_entry(
            Some("npx"),
            Some(&["-y".to_string(), "my-mcp".to_string()]),
            None,
            None,
            None,
            None,
            None,
            false,
            None,
        );
        assert_eq!(entry["command"], "npx");
        assert_eq!(entry["args"], serde_json::json!(["-y", "my-mcp"]));
        assert!(entry.get("type").is_none());
    }

    #[test]
    fn build_json_mcp_entry_opencode_local_shape() {
        let mut env = std::collections::HashMap::new();
        env.insert("API_KEY".to_string(), "secret".to_string());
        let entry = build_json_mcp_entry(
            Some("npx"),
            Some(&["-y".to_string(), "@playwright/mcp".to_string()]),
            None,
            Some(&env),
            Some("type"),
            Some("local"),
            Some("remote"),
            true,
            Some("environment"),
        );
        assert_eq!(entry["type"], "local");
        assert_eq!(
            entry["command"],
            serde_json::json!(["npx", "-y", "@playwright/mcp"])
        );
        assert!(entry.get("args").is_none());
        assert_eq!(entry["environment"]["API_KEY"], "secret");
        assert!(entry.get("env").is_none());
    }

    #[test]
    fn build_json_mcp_entry_opencode_remote_shape() {
        let entry = build_json_mcp_entry(
            None,
            None,
            Some("https://mcp.example.com"),
            None,
            Some("type"),
            Some("local"),
            Some("remote"),
            true,
            Some("environment"),
        );
        assert_eq!(entry["type"], "remote");
        assert_eq!(entry["url"], "https://mcp.example.com");
        assert!(entry.get("command").is_none());
    }

    #[test]
    fn toml_escape_handles_quotes_backslashes_and_newlines() {
        assert_eq!(super::toml_escape(r#"a"b\c"#), r#"a\"b\\c"#);
        assert_eq!(super::toml_escape("a\nb"), "a\\nb");
    }

    #[test]
    fn percent_encode_path_escapes_spaces_and_keeps_slashes() {
        assert_eq!(
            percent_encode_path("/Users/test/my project/repo"),
            "/Users/test/my%20project/repo"
        );
        assert_eq!(percent_encode_path("/tmp/plain"), "/tmp/plain");
        assert_eq!(percent_encode_path("/a&b?c"), "/a%26b%3Fc");
    }

    #[test]
    fn test_validate_tool_path() {
        let cargo_toml = std::env::current_dir().unwrap().join("Cargo.toml");
        assert!(validate_tool_path(cargo_toml.to_str().unwrap()).is_ok());
        assert!(validate_tool_path("/etc/hosts").is_err());
    }

    #[test]
    fn valid_markdown_passes() {
        assert!(validate_skill_content("# My Skill\n\nDoes things.").is_ok());
        assert!(validate_skill_content("---\nname: my-skill\n---\n# Heading").is_ok());
    }

    #[test]
    fn html_page_rejected() {
        assert!(validate_skill_content("<!DOCTYPE html><html>...</html>").is_err());
        assert!(validate_skill_content("<html lang=\"en\">...</html>").is_err());
    }

    #[test]
    fn json_rejected() {
        assert!(validate_skill_content("{ \"key\": 1 }").is_err());
        assert!(validate_skill_content("[1, 2, 3]").is_err());
    }

    #[test]
    fn empty_content_rejected() {
        assert!(validate_skill_content("").is_err());
        assert!(validate_skill_content("   \n  ").is_err());
    }

    // parse_github_repo_url tests
    #[test]
    fn repo_url_parsed() {
        let r = parse_github_repo_url("https://github.com/obra/superpowers").unwrap();
        assert_eq!(
            r,
            (
                "obra".into(),
                "superpowers".into(),
                "HEAD".into(),
                "".into()
            )
        );
    }

    #[test]
    fn tree_url_uses_branch() {
        let r = parse_github_repo_url("https://github.com/obra/superpowers/tree/main").unwrap();
        assert_eq!(
            r,
            (
                "obra".into(),
                "superpowers".into(),
                "main".into(),
                "".into()
            )
        );
    }

    #[test]
    fn tree_url_with_subdirectory_captures_scope_path() {
        let r =
            parse_github_repo_url("https://github.com/obra/superpowers/tree/main/skills/graphify")
                .unwrap();
        assert_eq!(
            r,
            (
                "obra".into(),
                "superpowers".into(),
                "main".into(),
                "skills/graphify".into()
            )
        );
    }

    #[test]
    fn blob_url_returns_none_from_repo_parser() {
        assert!(
            parse_github_repo_url("https://github.com/obra/superpowers/blob/main/SKILL.md")
                .is_none()
        );
    }

    #[test]
    fn raw_url_returns_none_from_repo_parser() {
        assert!(parse_github_repo_url(
            "https://raw.githubusercontent.com/obra/superpowers/main/SKILL.md"
        )
        .is_none());
    }

    // skill_md_in_scope tests — regression coverage for the "subfolder scoping"
    // gap: pointing a URL at a specific subdirectory should search relative
    // to that subdirectory, not the whole repo, and must not false-match a
    // sibling directory whose name happens to share a prefix.
    #[test]
    fn empty_scope_matches_anywhere_in_repo() {
        assert!(skill_md_in_scope("SKILL.md", "", 2));
        assert!(skill_md_in_scope("dir/SKILL.md", "", 2));
        assert!(!skill_md_in_scope("too/deep/for/this/SKILL.md", "", 2));
    }

    #[test]
    fn scoped_search_matches_inside_the_subdirectory() {
        assert!(skill_md_in_scope(
            "skills/graphify/SKILL.md",
            "skills/graphify",
            2
        ));
        assert!(skill_md_in_scope(
            "skills/graphify/src/SKILL.md",
            "skills/graphify",
            2
        ));
    }

    #[test]
    fn scoped_search_rejects_paths_outside_the_subdirectory() {
        assert!(!skill_md_in_scope(
            "skills/other-skill/SKILL.md",
            "skills/graphify",
            2
        ));
    }

    #[test]
    fn scoped_search_does_not_prefix_match_a_sibling_directory() {
        // "skills/graphify-extra" starts with "skills/graphify" as a bare string,
        // but isn't inside it — this is exactly the boundary bug a naive
        // startsWith() check would introduce.
        assert!(!skill_md_in_scope(
            "skills/graphify-extra/SKILL.md",
            "skills/graphify",
            2
        ));
    }

    #[test]
    fn scoped_search_depth_is_relative_to_scope_root_not_repo_root() {
        // 3 segments from the repo root, but only 1 below the scope root —
        // should pass at max_depth=1 even though it'd fail an un-scoped
        // depth check measured from the repo root.
        assert!(skill_md_in_scope(
            "skills/graphify/SKILL.md",
            "skills/graphify",
            1
        ));
        assert!(!skill_md_in_scope(
            "skills/graphify/nested/SKILL.md",
            "skills/graphify",
            1
        ));
    }

    // skill_name_for tests — regression coverage for a real bug: a skill
    // nested as `human-review/src/SKILL.md` was named "src" (its immediate
    // parent directory) instead of "human-review", because the old code
    // never looked at the SKILL.md's own declared name.
    #[test]
    fn skill_name_prefers_declared_frontmatter_name_over_parent_dir() {
        let content = "---\nname: human-review\ndescription: Reviews things\n---\nbody";
        let name = skill_name_for("some/human-review/src/SKILL.md", "repo", content);
        assert_eq!(name, "human-review");
    }

    #[test]
    fn skill_name_falls_back_to_parent_dir_when_no_frontmatter_name() {
        let content = "---\ndescription: no name field here\n---\nbody";
        let name = skill_name_for("some/human-review/SKILL.md", "repo", content);
        assert_eq!(name, "human-review");
    }

    #[test]
    fn skill_name_falls_back_to_repo_name_at_root_with_no_frontmatter_name() {
        let content = "no frontmatter at all";
        let name = skill_name_for("SKILL.md", "my-repo", content);
        assert_eq!(name, "my-repo");
    }

    #[test]
    fn skill_name_ignores_quoting_in_frontmatter_name() {
        let content = "---\nname: \"human-review\"\n---\nbody";
        let name = skill_name_for("a/b/src/SKILL.md", "repo", content);
        assert_eq!(name, "human-review");
    }

    #[test]
    fn skill_name_falls_back_to_first_h1_heading_when_no_frontmatter_name() {
        // No frontmatter `name:` at all, but the body opens with a heading —
        // should win over the directory-position guess ("src").
        let content = "# PostgreSQL Optimization Guide\n\nSome body text.";
        let name = skill_name_for("some/pg-guide/src/SKILL.md", "repo", content);
        assert_eq!(name, "PostgreSQL Optimization Guide");
    }

    #[test]
    fn skill_name_h1_fallback_skips_past_frontmatter_block() {
        // Frontmatter present (with no name: field) followed by a real heading —
        // must not mistake a `# `-prefixed line *inside* frontmatter for the title.
        let content = "---\n# not a real title, just a YAML comment\ndescription: foo\n---\n# Real Title\nbody";
        let name = skill_name_for("some/dir/src/SKILL.md", "repo", content);
        assert_eq!(name, "Real Title");
    }

    // github_blob_to_raw tests
    #[test]
    fn blob_url_converts_to_raw() {
        assert_eq!(
            github_blob_to_raw("https://github.com/obra/superpowers/blob/main/MY-SKILL.md"),
            Some("https://raw.githubusercontent.com/obra/superpowers/main/MY-SKILL.md".into())
        );
    }

    #[test]
    fn raw_url_passthrough() {
        let raw = "https://raw.githubusercontent.com/obra/superpowers/main/SKILL.md";
        assert_eq!(github_blob_to_raw(raw), Some(raw.into()));
    }

    #[test]
    fn non_github_url_returns_none() {
        assert!(github_blob_to_raw("https://example.com/my-skill.md").is_none());
    }

    #[test]
    fn repo_url_returns_none_from_blob_parser() {
        assert!(github_blob_to_raw("https://github.com/obra/superpowers").is_none());
    }
}
