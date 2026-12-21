//! Git worktree discovery across the repos the user works in.
//!
//! Repos are discovered from every agent's session history (`SessionSource`
//! project paths across `engine::sessions::sources()` — the same aggregate
//! the Sessions view uses), deduplicated by the repo's common git dir so
//! multiple worktrees of one repo collapse into a single group. Git mutations
//! are explicit operations with checks for the selected repo and worktree.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInfo {
    pub path: String,
    pub branch: Option<String>,
    pub is_primary: bool,
    pub is_detached: bool,
    pub is_dirty: bool,
    /// Commits on this branch not in the base branch. 0 + clean == merged.
    pub ahead: u32,
    /// Commits on the base branch not in this branch.
    pub behind: u32,
    pub is_merged: bool,
    pub last_commit_ts: Option<u64>,
    pub last_commit_subject: Option<String>,
    /// Some ref under `refs/remotes/*` shares this branch's name — i.e. it's
    /// been pushed. Read from the local remote-tracking refs already on
    /// disk, not a live network check, so this can lag behind reality until
    /// the next fetch.
    pub has_remote: bool,
    #[serde(default)]
    pub diff_stat: Option<WorktreeDiffStat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeDiffStat {
    pub base_ref: String,
    pub files_changed: u64,
    pub insertions: u64,
    pub deletions: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeReview {
    pub base_ref: Option<String>,
    pub committed_diff: String,
    pub working_diff: String,
    pub untracked_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoWorktrees {
    pub repo_name: String,
    pub repo_path: String,
    pub base_branch: String,
    pub worktrees: Vec<WorktreeInfo>,
    /// Local branches with no worktree checked out — not shown in `worktrees`.
    pub bare_branches: Vec<BranchInfo>,
    /// Remote branches with no local branch at all — never checked out here.
    pub remote_branches: Vec<RemoteBranchInfo>,
    /// Agent instruction/config files present at the primary checkout root.
    pub agent_files: Vec<String>,
    /// Skill names under <root>/.claude/skills/.
    pub repo_skills: Vec<String>,
}

/// A local branch (`refs/heads/*`) with no worktree checked out for it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchInfo {
    pub name: String,
    /// Fully merged into the base branch — safe to delete.
    pub is_merged: bool,
    /// Commits on this branch not in the base branch.
    pub ahead: u32,
    pub last_commit_ts: Option<u64>,
    pub last_commit_subject: Option<String>,
    pub has_remote: bool,
}

/// A branch that exists on a remote (`refs/remotes/<remote>/*`) with no
/// matching local branch — never pulled down here.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteBranchInfo {
    pub name: String,
    pub remote: String,
    pub last_commit_ts: Option<u64>,
    pub last_commit_subject: Option<String>,
}

/// Known agent instruction/config files to surface per repo.
const AGENT_FILES: &[&str] = &[
    "CLAUDE.md",
    "AGENTS.md",
    "GEMINI.md",
    ".cursorrules",
    ".cursor/rules",
    ".mcp.json",
];

fn scan_agent_files(root: &Path) -> Vec<String> {
    AGENT_FILES
        .iter()
        .filter(|f| root.join(f).exists())
        .map(|f| f.to_string())
        .collect()
}

fn scan_repo_skills(root: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(root.join(".claude").join("skills"))
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn create_worktree(
    root: &Path,
    branch: &str,
    base_branch: Option<&str>,
) -> Result<PathBuf, String> {
    static CREATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = CREATE_LOCK
        .lock()
        .map_err(|_| "Worktree creation is unavailable.")?;
    let top = git(root, &["rev-parse", "--show-toplevel"])
        .and_then(|p| PathBuf::from(p).canonicalize().ok());
    if top.as_deref() != Some(root) {
        return Err("Choose the root of a Git checkout.".into());
    }
    if branch.is_empty()
        || branch.len() > 100
        || branch.starts_with('-')
        || !branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        || git(root, &["check-ref-format", "--branch", branch]).as_deref() != Some(branch)
    {
        return Err("Enter a valid branch name using up to 100 letters, numbers, periods, hyphens, underscores, or slashes.".into());
    }
    let new_ref = format!("refs/heads/{branch}");
    if git(root, &["show-ref", "--verify", "--", &new_ref]).is_some() {
        return Err(format!("Branch {branch} already exists."));
    }
    let base_ref = base_branch
        .map(|name| format!("refs/heads/{name}"))
        .unwrap_or_else(|| "HEAD".into());
    if base_branch.is_some() && git(root, &["check-ref-format", &base_ref]).is_none() {
        return Err("Choose a valid local base branch.".into());
    }
    let revision = format!("{base_ref}^{{commit}}");
    let base = git(
        root,
        &["rev-parse", "--verify", "--end-of-options", &revision],
    )
    .ok_or("The selected base has no available commit.")?;

    let parent = root
        .parent()
        .ok_or("Cannot find the repo's parent directory.")?;
    crate::validate_tool_path(parent.to_str().ok_or("Invalid repo parent path.")?)?;
    let repo_name = root
        .file_name()
        .ok_or("Cannot find the repo folder name.")?;
    let store = parent.join(".context-bar-worktrees");
    if store == root {
        return Err("The repo folder name is reserved for Context Bar worktrees.".into());
    }
    ensure_worktree_container(&store)?;
    let repo_store = store.join(repo_name);
    ensure_worktree_container(&repo_store)?;
    // A slash in a Git branch stays part of one folder name. Literal '%'
    // is excluded above so distinct branch names map to distinct folders.
    let dest = repo_store.join(branch.replace('/', "%2F"));
    match std::fs::symlink_metadata(&dest) {
        Ok(_) => {
            return Err(format!(
                "The worktree destination already exists: {}",
                dest.display()
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Cannot check the worktree destination: {e}")),
    }

    let result = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "worktree",
            "add",
            "-b",
            branch,
            "--",
        ])
        .arg(&dest)
        .arg(base)
        .output()
        .map_err(|e| format!("Could not start Git: {e}"))?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        return Err(format!(
            "Git could not create the worktree: {}",
            stderr.trim()
        ));
    }
    Ok(dest)
}

fn ensure_worktree_container(path: &Path) -> Result<(), String> {
    match std::fs::create_dir(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("Cannot create {}: {e}", path.display())),
    }
    if path.canonicalize().ok().as_deref() != Some(path) || !path.is_dir() {
        return Err(format!(
            "Cannot use {} as a worktree folder.",
            path.display()
        ));
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum WorktreeMerge {
    Merged,
    AlreadyMerged,
    Conflicts { paths: Vec<String> },
}

fn check_merge_checkout(path: &Path, branch_ref: &str, label: &str) -> Result<(), String> {
    if git(path, &["symbolic-ref", "--quiet", "HEAD"]).as_deref() != Some(branch_ref) {
        return Err(format!(
            "The {label} checkout switched branches. Refresh Repos and try again."
        ));
    }
    let git_dir = git(path, &["rev-parse", "--absolute-git-dir"])
        .map(PathBuf::from)
        .ok_or_else(|| format!("Could not read Git state for the {label} checkout."))?;
    for marker in [
        "MERGE_HEAD",
        "REBASE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
        "BISECT_START",
    ] {
        match std::fs::symlink_metadata(git_dir.join(marker)) {
            Ok(_) => {
                return Err(format!(
                    "Finish the Git operation in the {label} checkout first."
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "Could not check Git state for the {label} checkout: {e}"
                ))
            }
        }
    }
    let status = git(
        path,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )
    .ok_or_else(|| format!("Could not read file status for the {label} checkout."))?;
    if !status.is_empty() {
        return Err(format!(
            "Commit or stash the changes in the {label} checkout first."
        ));
    }
    Ok(())
}

pub fn merge_worktree(
    root: &Path,
    source: &Path,
    source_branch: &str,
    target_branch: &str,
) -> Result<WorktreeMerge, String> {
    static MERGE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = MERGE_LOCK
        .lock()
        .map_err(|_| "Worktree merge is unavailable.")?;
    if source == root || source_branch == target_branch || base_branch(root) != target_branch {
        return Err("The checkout or base branch changed. Refresh Repos and try again.".into());
    }
    let listing = git(root, &["worktree", "list", "--porcelain"])
        .ok_or("Could not verify the repo worktrees.")?;
    let entries = parse_worktree_list(&listing);
    let matches_checkout =
        |listed: &Path, expected: &Path| listed.canonicalize().ok().as_deref() == Some(expected);
    if !entries.first().is_some_and(|(path, branch, detached)| {
        !detached && branch.as_deref() == Some(target_branch) && matches_checkout(path, root)
    }) || !entries.iter().skip(1).any(|(path, branch, detached)| {
        !detached && branch.as_deref() == Some(source_branch) && matches_checkout(path, source)
    }) {
        return Err(
            "Check out the selected base in the primary checkout and refresh Repos.".into(),
        );
    }
    let source_ref = format!("refs/heads/{source_branch}");
    let target_ref = format!("refs/heads/{target_branch}");
    check_merge_checkout(source, &source_ref, "source")?;
    check_merge_checkout(root, &target_ref, "primary")?;
    let source_commit = git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{source_ref}^{{commit}}"),
        ],
    )
    .ok_or("Could not resolve the source commit.")?;
    let target_commit = git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{target_ref}^{{commit}}"),
        ],
    )
    .ok_or("Could not resolve the target commit.")?;
    let ancestor = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "merge-base",
            "--is-ancestor",
            &source_commit,
            &target_commit,
        ])
        .status()
        .map_err(|e| format!("Could not check merge history: {e}"))?;
    match ancestor.code() {
        Some(0) => return Ok(WorktreeMerge::AlreadyMerged),
        Some(1) => {}
        _ => return Err("Could not check merge history.".into()),
    }

    // Override branch defaults that could add a conflict resolution option
    // such as -X ours or turn the requested merge into a squash.
    let merge_options = format!("branch.{target_branch}.mergeOptions=");
    let message = format!("Merge branch '{source_branch}' into {target_branch}");
    if git(root, &["symbolic-ref", "--quiet", "HEAD"]).as_deref() != Some(target_ref.as_str())
        || git(root, &["rev-parse", "--verify", "HEAD^{commit}"]).as_deref()
            != Some(target_commit.as_str())
    {
        return Err(
            "The primary checkout changed. Refresh Repos and confirm the merge again.".into(),
        );
    }
    let result = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "rerere.enabled=false",
            "-c",
            &merge_options,
            "merge",
            "--no-ff",
            "--no-edit",
            "--no-autostash",
            "-m",
            &message,
            "--",
            &source_commit,
        ])
        .output()
        .map_err(|e| format!("Could not start Git: {e}"))?;
    if result.status.success() {
        return Ok(WorktreeMerge::Merged);
    }
    if let Ok(conflicts) = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "diff",
            "--no-ext-diff",
            "--name-only",
            "--diff-filter=U",
            "-z",
            "--",
        ])
        .output()
    {
        if conflicts.status.success() && !conflicts.stdout.is_empty() {
            return Ok(WorktreeMerge::Conflicts {
                paths: String::from_utf8_lossy(&conflicts.stdout)
                    .split_terminator('\0')
                    .map(str::to_owned)
                    .collect(),
            });
        }
    }
    let detail = String::from_utf8_lossy(&result.stderr);
    Err(format!(
        "Git could not finish the merge. Check the primary checkout's status. {}",
        detail.trim()
    ))
}

/// Resolve the repo's base branch: origin/HEAD target if set, else main/master.
fn base_branch(root: &Path) -> String {
    if let Some(head) = git(
        root,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    ) {
        if let Some(name) = head.strip_prefix("origin/") {
            return name.to_string();
        }
    }
    for candidate in ["main", "master"] {
        if git(
            root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{candidate}"),
            ],
        )
        .is_some()
        {
            return candidate.to_string();
        }
    }
    "HEAD".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestInfo {
    pub number: u32,
    pub title: String,
    pub url: String,
    pub author: String,
    pub is_draft: bool,
    /// "passing" | "failing" | "pending"; None when the PR has no checks
    /// or the host doesn't report them.
    pub checks: Option<String>,
    /// "approved" | "changes_requested" | "review_required"; None when no
    /// review is required or the host doesn't report it.
    pub review: Option<String>,
    pub has_conflicts: bool,
}

/// One entry of `gh`'s statusCheckRollup: a CheckRun (status/conclusion)
/// or a legacy commit StatusContext (state).
#[derive(Deserialize, Default)]
#[serde(default)]
struct RawCheck {
    status: Option<String>,
    conclusion: Option<String>,
    state: Option<String>,
}

fn rollup_checks(checks: &[RawCheck]) -> Option<String> {
    if checks.is_empty() {
        return None;
    }
    let mut pending = false;
    for c in checks {
        let verdict = c.conclusion.as_deref().or(c.state.as_deref()).unwrap_or("");
        match verdict {
            "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED"
            | "STARTUP_FAILURE" => return Some("failing".into()),
            "PENDING" | "EXPECTED" => pending = true,
            _ => {}
        }
        if c.state.is_none() && c.status.as_deref().is_some_and(|s| s != "COMPLETED") {
            pending = true;
        }
    }
    Some(if pending { "pending" } else { "passing" }.into())
}

fn review_state(decision: &str) -> Option<String> {
    match decision {
        "APPROVED" => Some("approved".into()),
        "CHANGES_REQUESTED" => Some("changes_requested".into()),
        "REVIEW_REQUIRED" => Some("review_required".into()),
        _ => None,
    }
}

/// A self-hosted GitHub Enterprise or GitLab self-managed instance the user
/// has configured in Settings, so its custom domain resolves for PR/MR
/// tracking the same way github.com / gitlab.com do automatically.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomGitHost {
    pub domain: String,
    pub kind: String, // "github" | "gitlab"
}

fn parse_slug_for_host(url: &str, host: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches(".git");
    trimmed
        .strip_prefix(&format!("git@{host}:"))
        .or_else(|| trimmed.strip_prefix(&format!("https://{host}/")))
        .or_else(|| trimmed.strip_prefix(&format!("http://{host}/")))
        .map(|s| s.to_string())
}

/// Extract `owner/repo` from a GitHub remote URL, both SSH and HTTPS forms.
fn parse_github_slug(url: &str) -> Option<String> {
    parse_slug_for_host(url, "github.com")
}

/// Extract the project path (`group/project`, or `group/subgroup/project`
/// for nested groups) from a gitlab.com remote URL.
fn parse_gitlab_slug(url: &str) -> Option<String> {
    parse_slug_for_host(url, "gitlab.com")
}

/// Open PRs for a repo's GitHub remote, via the `gh` CLI (already
/// authenticated locally if the user has ever run `gh auth login`). `host`
/// targets a GitHub Enterprise instance via `GH_HOST`; `None` means github.com.
fn github_prs(slug: &str, host: Option<&str>) -> Vec<PullRequestInfo> {
    let mut cmd = crate::doctor::shell_command("gh");
    cmd.args([
        "pr",
        "list",
        "--repo",
        slug,
        "--state",
        "open",
        "--json",
        "number,title,url,author,isDraft,reviewDecision,mergeable,statusCheckRollup",
        "--limit",
        "30",
    ]);
    if let Some(h) = host {
        cmd.env("GH_HOST", h);
    }
    let out = cmd.output();
    let Ok(out) = out else { return Vec::new() }; // gh not installed
    if !out.status.success() {
        // Private repo without access, no such remote, etc. — not fatal.
        return Vec::new();
    }

    #[derive(Deserialize)]
    struct RawAuthor {
        login: String,
    }
    #[derive(Deserialize)]
    struct RawPr {
        number: u32,
        title: String,
        url: String,
        author: RawAuthor,
        #[serde(rename = "isDraft")]
        is_draft: bool,
        #[serde(default, rename = "reviewDecision")]
        review_decision: String,
        #[serde(default)]
        mergeable: String,
        #[serde(default, rename = "statusCheckRollup")]
        status_check_rollup: Vec<RawCheck>,
    }
    let Ok(raw) = serde_json::from_slice::<Vec<RawPr>>(&out.stdout) else {
        return Vec::new();
    };
    raw.into_iter()
        .map(|p| PullRequestInfo {
            number: p.number,
            title: p.title,
            url: p.url,
            author: p.author.login,
            is_draft: p.is_draft,
            checks: rollup_checks(&p.status_check_rollup),
            review: review_state(&p.review_decision),
            has_conflicts: p.mergeable == "CONFLICTING",
        })
        .collect()
}

/// Open MRs for a repo's gitlab.com remote, via the `glab` CLI (already
/// authenticated locally if the user has ever run `glab auth login`). `host`
/// targets a self-managed GitLab instance via `GITLAB_HOST`; `None` means
/// gitlab.com. Unverified against a real `glab` install (not available in
/// this dev environment) — field names are aliased across the variants
/// GitLab's API has used (`web_url`/`url`, `work_in_progress`/`draft`) and
/// any shape mismatch degrades to an empty list rather than an error, same
/// as the GitHub path when `gh`'s output doesn't parse.
fn gitlab_mrs(slug: &str, host: Option<&str>) -> Vec<PullRequestInfo> {
    let mut cmd = crate::doctor::shell_command("glab");
    cmd.args([
        "mr", "list", "--repo", slug, "--state", "opened", "--output", "json",
    ]);
    if let Some(h) = host {
        cmd.env("GITLAB_HOST", h);
    }
    let out = cmd.output();
    let Ok(out) = out else { return Vec::new() }; // glab not installed
    if !out.status.success() {
        return Vec::new();
    }

    #[derive(Deserialize)]
    struct RawAuthor {
        username: String,
    }
    #[derive(Deserialize)]
    struct RawMr {
        iid: u32,
        title: String,
        #[serde(alias = "web_url")]
        url: String,
        author: RawAuthor,
        #[serde(default, alias = "work_in_progress")]
        draft: bool,
        #[serde(default)]
        has_conflicts: bool,
    }
    let Ok(raw) = serde_json::from_slice::<Vec<RawMr>>(&out.stdout) else {
        return Vec::new();
    };
    raw.into_iter()
        .map(|m| PullRequestInfo {
            number: m.iid,
            title: m.title,
            url: m.url,
            author: m.author.username,
            is_draft: m.draft,
            checks: None,
            review: None,
            has_conflicts: m.has_conflicts,
        })
        .collect()
}

/// Open PRs/MRs for a repo's remote — github.com, gitlab.com, or any
/// self-hosted instance the user configured in Settings. Returns an empty
/// list for anything else — no recognized remote, no matching CLI
/// installed, or a private repo without access — the caller treats that as
/// "nothing to show", not an error.
pub fn open_prs(
    repo_path: &str,
    custom_hosts: &[CustomGitHost],
) -> Result<Vec<PullRequestInfo>, String> {
    let root = Path::new(repo_path);
    let Some(remote) = git(root, &["remote", "get-url", "origin"]) else {
        return Ok(Vec::new());
    };
    if let Some(slug) = parse_github_slug(&remote) {
        return Ok(github_prs(&slug, None));
    }
    if let Some(slug) = parse_gitlab_slug(&remote) {
        return Ok(gitlab_mrs(&slug, None));
    }
    for host in custom_hosts {
        if let Some(slug) = parse_slug_for_host(&remote, &host.domain) {
            return Ok(match host.kind.as_str() {
                "github" => github_prs(&slug, Some(&host.domain)),
                "gitlab" => gitlab_mrs(&slug, Some(&host.domain)),
                _ => Vec::new(),
            });
        }
    }
    Ok(Vec::new())
}

/// Detected state of a PR/MR-tracking CLI tool (`gh` or `glab`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCliInfo {
    pub installed: bool,
    pub version: Option<String>,
    pub authenticated: bool,
    pub account: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCliStatus {
    pub gh: GitCliInfo,
    pub glab: GitCliInfo,
}

fn detect_gh() -> GitCliInfo {
    let Ok(ver_out) = crate::doctor::shell_command("gh").arg("--version").output() else {
        return GitCliInfo::default();
    };
    if !ver_out.status.success() {
        return GitCliInfo::default();
    }
    let version = String::from_utf8_lossy(&ver_out.stdout)
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(2))
        .map(|s| s.to_string());

    let (authenticated, account) = match crate::doctor::shell_command("gh")
        .args(["auth", "status"])
        .output()
    {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            let account = text
                .split("account ")
                .nth(1)
                .and_then(|s| s.split_whitespace().next())
                .map(|s| s.to_string());
            (true, account)
        }
        _ => (false, None),
    };

    GitCliInfo {
        installed: true,
        version,
        authenticated,
        account,
    }
}

fn detect_glab() -> GitCliInfo {
    let Ok(ver_out) = crate::doctor::shell_command("glab")
        .arg("--version")
        .output()
    else {
        return GitCliInfo::default();
    };
    if !ver_out.status.success() {
        return GitCliInfo::default();
    }
    let version = String::from_utf8_lossy(&ver_out.stdout)
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().last())
        .map(|s| s.to_string());

    let (authenticated, account) = match crate::doctor::shell_command("glab")
        .args(["auth", "status"])
        .output()
    {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            let account = text
                .split(" as ")
                .nth(1)
                .and_then(|s| s.split(|c: char| c.is_whitespace() || c == '(').next())
                .map(|s| s.to_string());
            (true, account)
        }
        _ => (false, None),
    };

    GitCliInfo {
        installed: true,
        version,
        authenticated,
        account,
    }
}

/// Detect whether `gh` and `glab` are installed and authenticated, for the
/// Settings page's PR/MR source configuration section.
pub fn detect_git_cli() -> GitCliStatus {
    GitCliStatus {
        gh: detect_gh(),
        glab: detect_glab(),
    }
}

/// Claude Code's own `isolation: "worktree"` agent feature creates scratch
/// git worktrees under `<repo>/.claude/worktrees/agent-<id>` for subagent
/// runs — real git worktrees, but internal tooling scratch space, not user
/// branches. Surfacing them (e.g. in "needs attention") is just noise.
fn is_internal_agent_worktree(path: &Path) -> bool {
    let comps: Vec<_> = path.components().collect();
    comps
        .windows(2)
        .any(|w| w[0].as_os_str() == ".claude" && w[1].as_os_str() == "worktrees")
}

/// Parse `git worktree list --porcelain` output into (path, branch, detached) tuples.
fn parse_worktree_list(output: &str) -> Vec<(PathBuf, Option<String>, bool)> {
    let mut result = Vec::new();
    let mut path: Option<PathBuf> = None;
    let mut branch: Option<String> = None;
    let mut detached = false;
    for line in output.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if let Some(p) = path.take() {
                result.push((p, branch.take(), detached));
            }
            detached = false;
            continue;
        }
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        } else if let Some(b) = line.strip_prefix("branch ") {
            branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
        } else if line == "detached" {
            detached = true;
        }
    }
    result
}

/// Commits `branch` is ahead/behind `base`, and whether it's fully merged
/// (0 commits ahead and not the base branch itself). `root` is where the
/// comparison runs — the repo's primary checkout, so this works whether
/// `branch` has its own worktree or not.
fn ahead_behind(root: &Path, base: &str, branch: &str) -> (u32, u32) {
    if branch == base {
        return (0, 0);
    }
    let Some(counts) = git(
        root,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{base}...{branch}"),
        ],
    ) else {
        return (0, 0);
    };
    let mut parts = counts.split_whitespace();
    let behind = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let ahead = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (ahead, behind)
}

fn inspect_worktree(
    root: &Path,
    base: &str,
    path: &Path,
    branch: Option<String>,
    detached: bool,
    is_primary: bool,
) -> WorktreeInfo {
    let is_dirty = git(path, &["status", "--porcelain"])
        .map(|s| !s.is_empty())
        .unwrap_or(false);

    let (ahead, behind) = branch
        .as_deref()
        .map(|b| ahead_behind(root, base, b))
        .unwrap_or((0, 0));
    let is_merged = branch.as_deref().map(|b| b != base).unwrap_or(false) && ahead == 0;

    let last_commit_ts = git(path, &["log", "-1", "--format=%ct"]).and_then(|s| s.parse().ok());
    let last_commit_subject = git(path, &["log", "-1", "--format=%s"]);

    WorktreeInfo {
        path: path.to_string_lossy().to_string(),
        branch,
        is_primary,
        is_detached: detached,
        is_dirty,
        ahead,
        behind,
        is_merged,
        last_commit_ts,
        last_commit_subject,
        has_remote: false,
        diff_stat: None,
    }
}

/// Resolve an exact ref so tags and similarly named refs can't affect the
/// comparison. The fallback HEAD in base_branch isn't a known base branch.
fn diff_base(root: &Path, base: &str) -> Option<(String, String)> {
    if base == "HEAD" {
        return None;
    }
    [
        format!("refs/heads/{base}"),
        format!("refs/remotes/origin/{base}"),
    ]
    .into_iter()
    .find_map(|reference| {
        let commit = git(
            root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{reference}^{{commit}}"),
            ],
        )?;
        Some((reference, commit))
    })
}

fn worktree_diff_stat(path: &Path, base_ref: &str, base_commit: &str) -> Option<WorktreeDiffStat> {
    let head = git(path, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?;
    let bases = git(path, &["merge-base", "--all", base_commit, &head])?;
    let mut bases = bases.split_whitespace();
    let merge_base = bases.next()?;
    if bases.next().is_some() {
        return None;
    }
    let output = git(
        path,
        &[
            "diff",
            "--numstat",
            "-z",
            "--find-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            merge_base,
            &head,
            "--",
        ],
    )?;
    let mut stat = WorktreeDiffStat {
        base_ref: base_ref
            .strip_prefix("refs/heads/")
            .or_else(|| base_ref.strip_prefix("refs/remotes/"))
            .unwrap_or(base_ref)
            .to_string(),
        files_changed: 0,
        insertions: 0,
        deletions: 0,
    };
    let mut records = output.split_terminator('\0');
    while let Some(record) = records.next() {
        let mut fields = record.splitn(3, '\t');
        match (fields.next()?, fields.next()?) {
            ("-", "-") => {} // Binary files count as changed, with no line counts.
            (insertions, deletions) => {
                stat.insertions += insertions.parse::<u64>().ok()?;
                stat.deletions += deletions.parse::<u64>().ok()?;
            }
        }
        if fields.next()?.is_empty() {
            // A rename has an empty path field followed by two NUL-terminated paths.
            records.next()?;
            records.next()?;
        }
        stat.files_changed += 1;
    }
    Some(stat)
}

/// Read-only, bounded Git review. Each diff is capped to 256 KiB and each
/// untracked file list to 200 entries; untracked contents are never read.
pub fn review_worktree(path: &Path) -> Result<WorktreeReview, String> {
    const MAX_DIFF: usize = 256 * 1024;
    let root = git(path, &["rev-parse", "--show-toplevel"]).ok_or("not a readable git worktree")?;
    let root = PathBuf::from(root);
    let head = git(path, &["rev-parse", "--verify", "HEAD^{commit}"])
        .ok_or("worktree has no committed HEAD")?;
    let base = base_branch(&root);
    let resolved = diff_base(&root, &base);
    let (base_ref, committed_diff) = if let Some((reference, commit)) = resolved {
        let bases = git(path, &["merge-base", "--all", &commit, &head]);
        let unique_base = bases.filter(|s| !s.is_empty() && s.lines().count() == 1);
        if let Some(ancestor) = unique_base {
            (
                Some(reference),
                git_bounded(
                    path,
                    &[
                        "diff",
                        "--no-ext-diff",
                        "--no-textconv",
                        &ancestor,
                        &head,
                        "--",
                    ],
                    MAX_DIFF,
                ),
            )
        } else {
            (None, String::new())
        }
    } else {
        (None, String::new())
    };
    let working_diff = git_bounded(
        path,
        &["diff", "--no-ext-diff", "--no-textconv", "HEAD", "--"],
        MAX_DIFF,
    );
    let untracked_files = git(path, &["ls-files", "--others", "--exclude-standard"])
        .unwrap_or_default()
        .lines()
        .take(200)
        .map(str::to_owned)
        .collect();
    Ok(WorktreeReview {
        base_ref,
        committed_diff,
        working_diff,
        untracked_files,
    })
}

fn git_bounded(dir: &Path, args: &[&str], limit: usize) -> String {
    use std::io::Read;
    let Ok(mut child) = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return String::new();
    };
    let Some(mut stdout) = child.stdout.take() else {
        return String::new();
    };
    let mut bytes = Vec::with_capacity(limit + 1);
    if stdout
        .by_ref()
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return String::new();
    }
    let _ = child.wait();
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if truncated {
        text.push_str("\n… diff truncated at 256 KiB …\n");
    }
    text
}

/// Local branches with no worktree checked out — the counterpart list to
/// `list_worktrees`'s per-repo `worktrees`, so plain (not checked out)
/// branches are still visible instead of silently missing from the UI.
fn list_bare_branches(root: &Path, base: &str, checked_out: &HashSet<String>) -> Vec<BranchInfo> {
    // One for-each-ref call for name + timestamp + subject of every local
    // branch, instead of two `git log` spawns per branch — matters once a
    // repo has dozens of stale branches.
    let Some(listing) = git(
        root,
        &[
            "for-each-ref",
            "refs/heads",
            "--format=%(refname:short)%09%(committerdate:unix)%09%(subject)",
        ],
    ) else {
        return Vec::new();
    };
    let mut out: Vec<BranchInfo> = listing
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let name = parts.next()?;
            if name.is_empty() || checked_out.contains(name) {
                return None;
            }
            let last_commit_ts = parts.next().and_then(|s| s.parse().ok());
            let last_commit_subject = parts.next().filter(|s| !s.is_empty()).map(str::to_string);
            let (ahead, _behind) = ahead_behind(root, base, name);
            let is_merged = name != base && ahead == 0;
            Some(BranchInfo {
                name: name.to_string(),
                is_merged,
                ahead,
                last_commit_ts,
                last_commit_subject,
                has_remote: false,
            })
        })
        .collect();
    out.sort_by_key(|b| std::cmp::Reverse(b.last_commit_ts.unwrap_or(0)));
    out
}

/// One `refs/remotes/*` ref: which remote it's under, its branch name, and
/// its last commit — fetched together in one `for-each-ref` call so neither
/// caller needs a per-branch `git log` spawn.
struct RemoteRef {
    remote: String,
    name: String,
    last_commit_ts: Option<u64>,
    last_commit_subject: Option<String>,
}

/// Every ref under `refs/remotes/*`, symbolic `HEAD` refs excluded. Reads
/// local remote-tracking state only — no network call, so this reflects the
/// last fetch, not live upstream state.
fn list_remote_refs(root: &Path) -> Vec<RemoteRef> {
    let Some(listing) = git(
        root,
        &[
            "for-each-ref",
            "refs/remotes",
            "--format=%(refname:short)%09%(committerdate:unix)%09%(subject)",
        ],
    ) else {
        return Vec::new();
    };
    listing
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let (remote, name) = parts.next()?.split_once('/')?;
            if name == "HEAD" {
                return None;
            }
            let last_commit_ts = parts.next().and_then(|s| s.parse().ok());
            let last_commit_subject = parts.next().filter(|s| !s.is_empty()).map(str::to_string);
            Some(RemoteRef {
                remote: remote.to_string(),
                name: name.to_string(),
                last_commit_ts,
                last_commit_subject,
            })
        })
        .collect()
}

/// Remote branches with no matching local branch at all — everything in
/// `remote_refs` whose name doesn't appear in `local_names`. When a branch
/// exists under more than one remote, `origin` wins.
fn list_remote_only_branches(
    remote_refs: Vec<RemoteRef>,
    local_names: &HashSet<String>,
) -> Vec<RemoteBranchInfo> {
    let mut ordered = remote_refs;
    ordered.sort_by_key(|r| if r.remote == "origin" { 0 } else { 1 });

    let mut seen = HashSet::new();
    let mut out: Vec<RemoteBranchInfo> = ordered
        .into_iter()
        .filter(|r| !local_names.contains(&r.name) && seen.insert(r.name.clone()))
        .map(|r| RemoteBranchInfo {
            name: r.name,
            remote: r.remote,
            last_commit_ts: r.last_commit_ts,
            last_commit_subject: r.last_commit_subject,
        })
        .collect();
    out.sort_by_key(|b| std::cmp::Reverse(b.last_commit_ts.unwrap_or(0)));
    out
}

/// Primary checkout root for every distinct repo referenced by session
/// history. Worktrees of one repo share a common git dir, which dedupes them;
/// the primary checkout is that dir's parent.
fn discover_primary_roots() -> Vec<PathBuf> {
    // Every agent's own project paths, not just Claude's — a repo touched
    // only via OpenCode/Kiro/Codex/Gemini/Agy must still show up here, or it
    // silently disappears from the worktrees view and the commits chart
    // (and its repo filter) even though it correctly appears elsewhere
    // (Active projects, Top repos) via this same session aggregate.
    let mut seen_projects: HashSet<String> = HashSet::new();
    let mut projects: Vec<String> = Vec::new();
    for source in crate::engine::sessions::sources() {
        for entry in source.list(4000) {
            if seen_projects.insert(entry.project.clone()) {
                projects.push(entry.project);
            }
        }
    }

    let mut seen_repos: HashSet<PathBuf> = HashSet::new();
    let mut roots = Vec::new();

    for project in projects {
        let dir = PathBuf::from(&project);
        if !dir.is_dir() {
            continue;
        }
        let Some(root) = git(&dir, &["rev-parse", "--show-toplevel"]).map(PathBuf::from) else {
            continue;
        };
        let common = git(
            &root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".git"));
        if !seen_repos.insert(common.clone()) {
            continue;
        }
        roots.push(common.parent().map(Path::to_path_buf).unwrap_or(root));
    }
    roots
}

#[derive(serde::Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommitEntry {
    pub repo_name: String,
    /// Unix seconds.
    pub ts: u64,
}

/// Commits across all branches of every known repo with `since_ms <= ts <
/// until_ms` (pass `None` for an open-ended upper bound), tagged with the
/// repo they belong to. Day bucketing happens frontend-side in the user's
/// local timezone.
///
/// Takes absolute timestamps, not a day count back from "now" — a window
/// like "previous month" doesn't end at the current moment, so a relative
/// `--since=N days ago` would silently fetch the wrong days (recent ones,
/// not the requested past ones). `@<unix-seconds>` is git's own approxidate
/// syntax for an absolute instant, so `--since`/`--until` take exactly the
/// window boundaries instead of relative-to-now durations.
pub fn commit_activity(since_ms: u64, until_ms: Option<u64>) -> Vec<CommitEntry> {
    let mut out = Vec::new();
    let since_secs = since_ms / 1000;
    let until_arg = until_ms.map(|u| format!("--until=@{}", u / 1000));
    for root in discover_primary_roots() {
        let repo_name = root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| root.to_string_lossy().to_string());
        let mut args = vec![
            "log".to_string(),
            "--all".to_string(),
            format!("--since=@{since_secs}"),
            "--format=%ct".to_string(),
        ];
        if let Some(u) = &until_arg {
            args.push(u.clone());
        }
        let args_ref: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        if let Some(log) = git(&root, &args_ref) {
            out.extend(
                log.lines()
                    .filter_map(|l| l.trim().parse::<u64>().ok())
                    .map(|ts| CommitEntry {
                        repo_name: repo_name.clone(),
                        ts,
                    }),
            );
        }
    }
    out
}

/// Scan all repos referenced by session history and list their worktrees.
pub fn list_worktrees() -> Vec<RepoWorktrees> {
    let mut result = Vec::new();

    for primary_root in discover_primary_roots() {
        let Some(listing) = git(&primary_root, &["worktree", "list", "--porcelain"]) else {
            continue;
        };
        let base = base_branch(&primary_root);
        let diff_base = diff_base(&primary_root, &base);
        let entries = parse_worktree_list(&listing);
        let mut worktrees: Vec<WorktreeInfo> = entries
            .iter()
            .enumerate()
            .filter(|(_, (p, _, _))| p.is_dir() && !is_internal_agent_worktree(p))
            .map(|(i, (p, b, d))| {
                let mut worktree = inspect_worktree(&primary_root, &base, p, b.clone(), *d, i == 0);
                worktree.diff_stat = diff_base
                    .as_ref()
                    .and_then(|(reference, commit)| worktree_diff_stat(p, reference, commit));
                worktree
            })
            .collect();
        if worktrees.is_empty() {
            continue;
        }
        // Most recently committed first.
        worktrees.sort_by_key(|w| std::cmp::Reverse(w.last_commit_ts.unwrap_or(0)));

        let remote_refs = list_remote_refs(&primary_root);
        let remote_names: HashSet<String> = remote_refs.iter().map(|r| r.name.clone()).collect();
        for w in &mut worktrees {
            if let Some(b) = &w.branch {
                w.has_remote = remote_names.contains(b);
            }
        }

        // Every branch git's own worktree bookkeeping still has attached,
        // regardless of whether its directory exists on disk — a branch
        // whose worktree dir was deleted outside git (e.g. `rm -rf` instead
        // of `git worktree remove`) is still "checked out" as far as `git
        // branch -d`/`worktree remove` are concerned, so it must not be
        // misclassified as a free-standing bare branch here.
        let all_worktree_branches: HashSet<String> =
            entries.iter().filter_map(|(_, b, _)| b.clone()).collect();
        let mut bare_branches = list_bare_branches(&primary_root, &base, &all_worktree_branches);
        for b in &mut bare_branches {
            b.has_remote = remote_names.contains(&b.name);
        }

        let local_names: HashSet<String> = all_worktree_branches
            .iter()
            .cloned()
            .chain(bare_branches.iter().map(|b| b.name.clone()))
            .collect();
        let remote_branches = list_remote_only_branches(remote_refs, &local_names);

        let repo_name = primary_root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| primary_root.to_string_lossy().to_string());
        result.push(RepoWorktrees {
            repo_name,
            repo_path: primary_root.to_string_lossy().to_string(),
            base_branch: base,
            worktrees,
            bare_branches,
            remote_branches,
            agent_files: scan_agent_files(&primary_root),
            repo_skills: scan_repo_skills(&primary_root),
        });
    }

    // Most recently active repo first (max worktree commit time); name as tiebreak.
    result.sort_by(|a, b| {
        let ts = |r: &RepoWorktrees| {
            r.worktrees
                .iter()
                .filter_map(|w| w.last_commit_ts)
                .max()
                .unwrap_or(0)
        };
        ts(b)
            .cmp(&ts(a))
            .then_with(|| a.repo_name.to_lowercase().cmp(&b.repo_name.to_lowercase()))
    });
    result
}

/// Remove a linked worktree. Refuses primary checkouts, dirty trees, and
/// branches not fully merged into the base branch — re-verified here rather
/// than trusting the frontend's snapshot.
pub fn remove_worktree(repo_path: &str, worktree_path: &str) -> Result<(), String> {
    let root = PathBuf::from(repo_path);
    let wt = PathBuf::from(worktree_path);
    if !root.is_dir() || !wt.is_dir() {
        return Err("repo or worktree path does not exist".into());
    }

    let listing = git(&root, &["worktree", "list", "--porcelain"])
        .ok_or("not a git repository or git unavailable")?;
    let entries = parse_worktree_list(&listing);
    let canonical_wt = wt
        .canonicalize()
        .map_err(|e| format!("cannot access worktree: {e}"))?;
    let (idx, entry) = entries
        .iter()
        .enumerate()
        .find(|(_, (p, _, _))| p.canonicalize().ok().as_deref() == Some(canonical_wt.as_path()))
        .ok_or("path is not a worktree of this repository")?;
    if idx == 0 {
        return Err("refusing to remove the primary checkout".into());
    }

    let base = base_branch(&root);
    let info = inspect_worktree(&root, &base, &entry.0, entry.1.clone(), entry.2, false);
    if info.is_dirty {
        return Err("worktree has uncommitted changes".into());
    }
    if !info.is_merged {
        return Err("branch is not fully merged into the base branch".into());
    }

    let out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["worktree", "remove", worktree_path])
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

/// Delete a local branch that has no worktree checked out. Refuses the base
/// branch and any branch still checked out in a worktree; `git branch -d`
/// itself refuses anything not fully merged, so no separate merge check is
/// needed here — same "safe delete only" guarantee as `remove_worktree`.
pub fn delete_branch(repo_path: &str, branch_name: &str) -> Result<(), String> {
    let root = PathBuf::from(repo_path);
    if !root.is_dir() {
        return Err("repo path does not exist".into());
    }
    if branch_name == base_branch(&root) {
        return Err("refusing to delete the base branch".into());
    }

    let listing = git(&root, &["worktree", "list", "--porcelain"])
        .ok_or("not a git repository or git unavailable")?;
    let entries = parse_worktree_list(&listing);
    if entries
        .iter()
        .any(|(_, b, _)| b.as_deref() == Some(branch_name))
    {
        return Err("branch is checked out in a worktree".into());
    }

    let out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["branch", "-d", branch_name])
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        is_internal_agent_worktree, parse_github_slug, parse_gitlab_slug, parse_slug_for_host,
        parse_worktree_list, review_state, rollup_checks, scan_agent_files, scan_repo_skills,
        GitCliInfo, GitCliStatus, RawCheck,
    };
    use std::path::Path;

    fn run(status: &str, conclusion: &str) -> RawCheck {
        RawCheck {
            status: Some(status.into()),
            conclusion: (!conclusion.is_empty()).then(|| conclusion.into()),
            state: None,
        }
    }

    fn ctx(state: &str) -> RawCheck {
        RawCheck {
            state: Some(state.into()),
            ..Default::default()
        }
    }

    #[test]
    fn rollup_checks_prefers_failing_then_pending() {
        assert_eq!(rollup_checks(&[]), None);
        assert_eq!(
            rollup_checks(&[run("COMPLETED", "SUCCESS"), run("COMPLETED", "SKIPPED")]).as_deref(),
            Some("passing")
        );
        assert_eq!(
            rollup_checks(&[run("COMPLETED", "SUCCESS"), run("IN_PROGRESS", "")]).as_deref(),
            Some("pending")
        );
        assert_eq!(
            rollup_checks(&[run("IN_PROGRESS", ""), run("COMPLETED", "FAILURE")]).as_deref(),
            Some("failing")
        );
        assert_eq!(
            rollup_checks(&[ctx("SUCCESS"), ctx("PENDING")]).as_deref(),
            Some("pending")
        );
        assert_eq!(rollup_checks(&[ctx("ERROR")]).as_deref(), Some("failing"));
    }

    #[test]
    fn review_state_maps_known_decisions_only() {
        assert_eq!(review_state("APPROVED").as_deref(), Some("approved"));
        assert_eq!(
            review_state("CHANGES_REQUESTED").as_deref(),
            Some("changes_requested")
        );
        assert_eq!(
            review_state("REVIEW_REQUIRED").as_deref(),
            Some("review_required")
        );
        assert_eq!(review_state(""), None);
    }

    #[test]
    fn scans_agent_files_and_repo_skills() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("CLAUDE.md"), "x").unwrap();
        std::fs::write(root.join(".cursorrules"), "x").unwrap();
        std::fs::create_dir_all(root.join(".claude/skills/graphify")).unwrap();
        std::fs::create_dir_all(root.join(".claude/skills/deploy")).unwrap();
        std::fs::write(root.join(".claude/skills/notes.txt"), "x").unwrap();

        assert_eq!(scan_agent_files(root), vec!["CLAUDE.md", ".cursorrules"]);
        assert_eq!(scan_repo_skills(root), vec!["deploy", "graphify"]);

        let empty = tempfile::tempdir().unwrap();
        assert!(scan_agent_files(empty.path()).is_empty());
        assert!(scan_repo_skills(empty.path()).is_empty());
    }

    #[test]
    fn parses_porcelain_worktree_list() {
        let out = "worktree /Users/x/repo\nHEAD abc123\nbranch refs/heads/main\n\nworktree /Users/x/repo-wt\nHEAD def456\nbranch refs/heads/feature/foo\n\nworktree /Users/x/repo-spike\nHEAD 987fed\ndetached\n";
        let entries = parse_worktree_list(out);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].0.to_string_lossy(), "/Users/x/repo");
        assert_eq!(entries[0].1.as_deref(), Some("main"));
        assert!(!entries[0].2);
        assert_eq!(entries[1].1.as_deref(), Some("feature/foo"));
        assert_eq!(entries[2].1, None);
        assert!(entries[2].2);
    }

    #[test]
    fn excludes_internal_agent_isolation_worktrees() {
        assert!(is_internal_agent_worktree(Path::new(
            "/Users/x/repo/.claude/worktrees/agent-a66bbde234d1bf75d"
        )));
        assert!(!is_internal_agent_worktree(Path::new(
            "/Users/x/repo-feature-worktree"
        )));
        assert!(!is_internal_agent_worktree(Path::new(
            "/Users/x/.claude/skills/graphify"
        )));
        assert!(!is_internal_agent_worktree(Path::new("/Users/x/repo")));
    }

    #[test]
    fn parses_github_slug_ssh_and_https() {
        assert_eq!(
            parse_github_slug("git@github.com:varkart/contextbar.git"),
            Some("varkart/contextbar".to_string())
        );
        assert_eq!(
            parse_github_slug("https://github.com/varkart/contextbar.git"),
            Some("varkart/contextbar".to_string())
        );
        assert_eq!(
            parse_github_slug("https://github.com/varkart/contextbar"),
            Some("varkart/contextbar".to_string())
        );
        assert_eq!(parse_github_slug("https://gitlab.com/group/project"), None);
    }

    #[test]
    fn parses_gitlab_slug_ssh_https_and_nested_groups() {
        assert_eq!(
            parse_gitlab_slug("git@gitlab.com:group/project.git"),
            Some("group/project".to_string())
        );
        assert_eq!(
            parse_gitlab_slug("https://gitlab.com/group/subgroup/project.git"),
            Some("group/subgroup/project".to_string())
        );
        assert_eq!(
            parse_gitlab_slug("https://github.com/varkart/contextbar"),
            None
        );
        // Self-hosted GitLab (custom domain) isn't matched — no fixed hostname to key off.
        assert_eq!(
            parse_gitlab_slug("https://gitlab.mycompany.com/group/project"),
            None
        );
    }

    #[test]
    fn parses_slug_for_a_custom_self_hosted_host() {
        assert_eq!(
            parse_slug_for_host("git@git.corp.internal:team/svc.git", "git.corp.internal"),
            Some("team/svc".to_string())
        );
        assert_eq!(
            parse_slug_for_host(
                "https://git.corp.internal/team/svc.git",
                "git.corp.internal"
            ),
            Some("team/svc".to_string())
        );
        // Doesn't match a different host.
        assert_eq!(
            parse_slug_for_host("https://github.com/team/svc", "git.corp.internal"),
            None
        );
    }

    #[test]
    fn cli_info_defaults_to_not_installed() {
        let info = GitCliInfo::default();
        assert!(!info.installed);
        assert!(!info.authenticated);
        assert_eq!(info.version, None);
        assert_eq!(info.account, None);

        let status = GitCliStatus::default();
        assert!(!status.gh.installed);
        assert!(!status.glab.installed);
    }
}

#[cfg(test)]
mod smoke {
    // Runs against the real home dir: `cargo test -- --ignored --nocapture worktrees::smoke`.
    #[test]
    #[ignore]
    fn real_list_worktrees_excludes_agent_isolation_dirs() {
        for r in super::list_worktrees() {
            println!("{} ({} worktrees):", r.repo_name, r.worktrees.len());
            for w in &r.worktrees {
                println!("  {}", w.path);
                assert!(
                    !w.path.contains("/.claude/worktrees/"),
                    "internal agent-isolation worktree leaked into the list: {}",
                    w.path
                );
            }
        }
    }

    #[test]
    #[ignore]
    fn real_detect_git_cli() {
        let status = super::detect_git_cli();
        println!("gh:   {:?}", status.gh);
        println!("glab: {:?}", status.glab);
    }
}
