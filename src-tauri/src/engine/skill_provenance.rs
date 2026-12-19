//! Local installation evidence for a skill, queried when its detail panel opens.
use crate::db::{self, DbState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_REMOTE_BYTES: u64 = 4096;

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SkillProvenance {
    pub distribution: Option<String>,
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    pub declared_publisher: Option<String>,
    pub declared_author: Option<String>,
    pub manifest_repository_url: Option<String>,
    pub install_source_url: Option<String>,
    pub checkout_remote_url: Option<String>,
    pub user_provided_source_url: Option<String>,
    pub resolved_path: Option<String>,
}

pub(crate) async fn inspect(path: &Path, db: &DbState) -> SkillProvenance {
    let Some(home) = dirs::home_dir().and_then(|home| home.canonicalize().ok()) else {
        return SkillProvenance::default();
    };
    inspect_in_home(path, &home, Some(db)).await
}

struct SkillDocument {
    skill_path: PathBuf,
    document: PathBuf,
    skill_file: PathBuf,
}

impl SkillDocument {
    fn resolve(path: &Path, home: &Path) -> Option<Self> {
        if !path.is_absolute() {
            return None;
        }
        let skill_path = path.canonicalize().ok()?;
        if !skill_path.starts_with(home) {
            return None;
        }
        let document = crate::detectors::skill_md_candidates(path)?
            .into_iter()
            .find(|candidate| candidate.is_file())?;
        let skill_file = document.canonicalize().ok()?;
        if !skill_file.starts_with(home) {
            return None;
        }
        Some(Self {
            skill_path,
            document,
            skill_file,
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecordedSource {
    content_hash: String,
    url: String,
}

fn source_preference_key(skill_file: &Path) -> Option<String> {
    Some(format!("skill_source:{}", skill_file.to_str()?))
}

fn read_user_source(db: &DbState, skill_file: &Path) -> Option<String> {
    let value = db::get_app_preference(db, &source_preference_key(skill_file)?)?;
    let source: RecordedSource = serde_json::from_str(&value).ok()?;
    let content_hash = crate::detectors::skill_document_content_hash(skill_file)?;
    if content_hash != source.content_hash {
        return None;
    }
    validate_user_source_url(&source.url).ok()
}

pub(crate) fn record_user_source(db: &DbState, path: &Path, url: &str) -> Result<String, String> {
    let home = dirs::home_dir()
        .and_then(|home| home.canonicalize().ok())
        .ok_or("Cannot resolve the home directory.")?;
    record_user_source_in_home(db, path, &home, url)
}

fn record_user_source_in_home(
    db: &DbState,
    path: &Path,
    home: &Path,
    url: &str,
) -> Result<String, String> {
    let url = validate_user_source_url(url)?;
    let skill = SkillDocument::resolve(path, home).ok_or("Cannot find the skill file.")?;
    let key = source_preference_key(&skill.skill_file).ok_or("Cannot store this skill path.")?;
    let content_hash = crate::detectors::skill_document_content_hash(&skill.skill_file)
        .ok_or("Cannot read the skill file.")?;
    let value = serde_json::to_string(&RecordedSource {
        content_hash,
        url: url.clone(),
    })
    .map_err(|e| e.to_string())?;
    db::set_app_preference(db, &key, &value)?;
    Ok(url)
}

fn validate_user_source_url(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let invalid = "Enter an HTTP or HTTPS URL without credentials.";
    let (_, rest) = raw.split_once("://").ok_or(invalid)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty()
        || authority.contains('@')
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
    {
        return Err(invalid.into());
    }
    let url = reqwest::Url::parse(raw).map_err(|_| invalid)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid.into());
    }
    Ok(url.into())
}

async fn inspect_in_home(path: &Path, home: &Path, db: Option<&DbState>) -> SkillProvenance {
    let mut result = SkillProvenance::default();
    let Some(SkillDocument {
        skill_path,
        document,
        skill_file,
    }) = SkillDocument::resolve(path, home)
    else {
        return result;
    };

    if document != skill_file {
        let resolved = if path != skill_path {
            &skill_path
        } else {
            &skill_file
        };
        result.resolved_path = Some(resolved.to_string_lossy().into_owned());
    }

    let installed_package =
        known_package(&document, home).or_else(|| known_package(&skill_file, home));
    if let Some((root, kind, distribution)) = installed_package {
        // A symlink inside a package can refer to a skill owned by another checkout.
        if let Ok(root) = root.canonicalize() {
            if let Some(manifest) = kind.read_manifest(&root, &skill_file) {
                result.distribution = Some(distribution.into());
                apply_manifest(&mut result, &manifest);
                if kind == PackageKind::Gemini {
                    result.install_source_url =
                        read_manifest(&root, ".gemini-extension-install.json")
                            .and_then(|install| source_url(install.get("source")?.as_str()?));
                }
            }
        }
    }

    // Linked skills may live in a plugin checkout outside the normal cache. Use the
    // closest containing package if the installation layout did not identify one.
    if result.distribution.is_none() {
        if document.starts_with(home.join(".codex/skills/.system"))
            && skill_file.starts_with(home.join(".codex/skills/.system"))
        {
            result.distribution = Some("Codex built-in skills".into());
        } else if let Some(manifest) = enclosing_manifest(&skill_file, home) {
            apply_manifest(&mut result, &manifest);
        }
    }

    result.checkout_remote_url = checkout_remote(&skill_file, home).await;
    result.user_provided_source_url = db.and_then(|db| read_user_source(db, &skill_file));
    result
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PackageKind {
    Codex,
    Claude,
    Gemini,
}

impl PackageKind {
    fn read_manifest(self, root: &Path, skill_file: &Path) -> Option<Value> {
        let name = match self {
            Self::Codex => ".codex-plugin/plugin.json",
            Self::Claude => ".claude-plugin/plugin.json",
            Self::Gemini => "gemini-extension.json",
        };
        let manifest = read_manifest(root, name)?;
        let skills = if self == Self::Codex {
            manifest["skills"].as_str().unwrap_or("skills")
        } else {
            "skills"
        };
        let skills_root = root.join(skills).canonicalize().ok()?;
        (skills_root.starts_with(root) && skill_file.starts_with(skills_root)).then_some(manifest)
    }
}

fn known_package(path: &Path, home: &Path) -> Option<(PathBuf, PackageKind, &'static str)> {
    let parts: Vec<_> = path.strip_prefix(home).ok()?.iter().collect();
    let tool = parts.first()?.to_str()?;
    let area = parts.get(1)?.to_str()?;
    let (depth, kind, distribution) = match (tool, area) {
        (".codex", "plugins") if parts.get(2)?.to_str()? == "cache" => {
            let distribution = match parts.get(3)?.to_str()? {
                "openai-primary-runtime" => "OpenAI runtime plugins",
                "openai-curated-remote" => "OpenAI curated plugins",
                "openai-bundled" => "OpenAI bundled plugins",
                _ => "Codex plugin cache",
            };
            (6, PackageKind::Codex, distribution)
        }
        (".claude", "plugins") if parts.get(2)?.to_str()? == "cache" => {
            (6, PackageKind::Claude, "Claude Code plugin cache")
        }
        (".gemini", "extensions") => (3, PackageKind::Gemini, "Gemini CLI extension"),
        (".gemini", "antigravity-cli" | "config") if parts.get(2)?.to_str()? == "plugins" => {
            (4, PackageKind::Gemini, "Antigravity CLI plugin")
        }
        _ => return None,
    };
    (parts.len() > depth).then(|| {
        let mut root = home.to_path_buf();
        root.extend(&parts[..depth]);
        (root, kind, distribution)
    })
}

fn enclosing_manifest(skill_file: &Path, home: &Path) -> Option<Value> {
    for root in skill_file
        .ancestors()
        .skip(1)
        .take_while(|root| *root != home)
    {
        let mut manifests = [PackageKind::Codex, PackageKind::Claude, PackageKind::Gemini]
            .into_iter()
            .filter_map(|kind| kind.read_manifest(root, skill_file));
        if let Some(manifest) = manifests.next() {
            // Some portable checkouts contain multiple manifests. The installation
            // path is needed to choose between them.
            return manifests.next().is_none().then_some(manifest);
        }
    }
    None
}

fn read_manifest(root: &Path, filename: &str) -> Option<Value> {
    let path = root.join(filename).canonicalize().ok()?;
    if !path.starts_with(root) || !path.is_file() {
        return None;
    }
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_MANIFEST_BYTES {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

fn apply_manifest(result: &mut SkillProvenance, manifest: &Value) {
    let field = |key| {
        manifest
            .get(key)
            .filter(|value| !value.is_null())
            .or_else(|| manifest["metadata"].get(key))
    };
    let label = |value: &Value| {
        value
            .as_str()
            .or_else(|| value["name"].as_str())
            .map(str::trim)
            .filter(|name| !name.is_empty() && name.len() <= 512)
            .map(str::to_owned)
    };
    result.package_name = field("name").and_then(label);
    result.package_version = field("version").and_then(label);
    result.declared_publisher = field("publisher").and_then(label);
    result.declared_author = field("author").and_then(label);
    result.manifest_repository_url = field("repository")
        .and_then(|value| value.as_str().or_else(|| value["url"].as_str()))
        .and_then(source_url);
}

/// Keep network URLs safe to present as links. Repository credentials and
/// transport-specific syntax are unnecessary for identifying a source.
fn source_url(raw: &str) -> Option<String> {
    let raw = raw.trim().strip_prefix("git+").unwrap_or(raw.trim());
    let url = match reqwest::Url::parse(raw) {
        Ok(url) => url,
        Err(_) => {
            let (remote, path) = raw.split_once(':')?;
            let (_, host) = remote.split_once('@')?;
            reqwest::Url::parse(&format!("ssh://{host}/{path}")).ok()?
        }
    };
    let url = match url.scheme() {
        "http" | "https" => {
            let mut url = url;
            url.set_username("").ok()?;
            url.set_password(None).ok()?;
            url
        }
        "ssh" | "git" => {
            let host = url.host_str()?;
            // A custom transport port has no reliable browser equivalent.
            if url.port().is_some() {
                return None;
            }
            reqwest::Url::parse(&format!("https://{host}{}", url.path())).ok()?
        }
        _ => return None,
    };
    let mut url = url;
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

async fn checkout_remote(skill_file: &Path, home: &Path) -> Option<String> {
    let root = skill_file
        .ancestors()
        .skip(1)
        .take_while(|dir| *dir != home)
        .find(|dir| dir.join(".git").exists())?;
    let relative_repo = root.strip_prefix(home).ok()?;
    // Repositories around a whole agent configuration directory are often a
    // configuration backup. Track actual skills in a dedicated checkout.
    if relative_repo.components().count() == 1
        && matches!(
            relative_repo.to_str()?,
            ".agents" | ".claude" | ".codex" | ".gemini" | ".kiro"
        )
    {
        return None;
    }
    let relative_file = skill_file.strip_prefix(root).ok()?;
    git_output(
        root,
        &[
            OsStr::new("ls-files"),
            OsStr::new("--error-unmatch"),
            OsStr::new("--"),
            relative_file.as_os_str(),
        ],
    )
    .await?;
    let remote = git_output(
        root,
        &[
            OsStr::new("config"),
            OsStr::new("--local"),
            OsStr::new("--no-includes"),
            OsStr::new("--get"),
            OsStr::new("remote.origin.url"),
        ],
    )
    .await?;
    source_url(std::str::from_utf8(&remote).ok()?)
}

async fn git_output(root: &Path, args: &[&OsStr]) -> Option<Vec<u8>> {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    let mut child = command
        .arg("-C")
        .arg(root)
        .args(["--literal-pathspecs", "-c", "core.fsmonitor=false"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut bytes = Vec::new();
        stdout
            .take(MAX_REMOTE_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        if bytes.len() as u64 > MAX_REMOTE_BYTES || !child.wait().await.ok()?.success() {
            return None;
        }
        Some(bytes)
    })
    .await
    .ok()?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn inspect(home: &Path, path: &Path) -> SkillProvenance {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(inspect_in_home(path, home, None))
    }

    #[test]
    fn codex_reports_declared_package_metadata_and_builtin_distribution() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let version = home.join(".codex/plugins/cache/openai-primary-runtime/writing/1.2");
        write(
            &version.join(".codex-plugin/plugin.json"),
            r#"{"name":"writing","version":"1.2","skills":"./content","author":{"name":"A. Writer"},"publisher":"Acme","repository":"https://github.com/acme/writing"}"#,
        );
        let skill = version.join("content/format");
        write(&skill.join("SKILL.md"), "# Format");
        let result = inspect(&home, &skill);
        assert_eq!(
            result.distribution.as_deref(),
            Some("OpenAI runtime plugins")
        );
        assert_eq!(result.package_name.as_deref(), Some("writing"));
        assert_eq!(result.package_version.as_deref(), Some("1.2"));
        assert_eq!(result.declared_author.as_deref(), Some("A. Writer"));
        assert_eq!(result.declared_publisher.as_deref(), Some("Acme"));
        assert_eq!(
            result.manifest_repository_url.as_deref(),
            Some("https://github.com/acme/writing")
        );

        let builtin = home.join(".codex/skills/.system/format");
        write(&builtin.join("SKILL.md"), "# Format");
        let result = inspect(&home, &builtin);
        assert_eq!(
            result.distribution.as_deref(),
            Some("Codex built-in skills")
        );
        assert!(result.declared_author.is_none());
    }

    #[test]
    fn connected_gemini_extension_reports_install_source_separately() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let root = home.join(".gemini/extensions/review");
        write(
            &root.join("gemini-extension.json"),
            r#"{"name":"review","version":"1","repository":{"url":"https://github.com/acme/review"}}"#,
        );
        write(
            &root.join(".gemini-extension-install.json"),
            r#"{"type":"git","source":"https://github.com/acme/review-package"}"#,
        );
        let skill = root.join("skills/review");
        write(&skill.join("SKILL.md"), "# Review");
        let result = inspect(&home, &skill);
        assert_eq!(result.distribution.as_deref(), Some("Gemini CLI extension"));
        assert_eq!(
            result.manifest_repository_url.as_deref(),
            Some("https://github.com/acme/review")
        );
        assert_eq!(
            result.install_source_url.as_deref(),
            Some("https://github.com/acme/review-package")
        );
    }

    #[cfg(unix)]
    #[test]
    fn claude_skill_symlink_uses_the_matching_package_manifest() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let root = home.join(".claude/plugins/cache/marketplace/review/1");
        write(
            &root.join(".claude-plugin/plugin.json"),
            r#"{"name":"review","metadata":{"author":{"name":"A. Reviewer"},"repository":"https://github.com/acme/review"}}"#,
        );
        let target = root.join("skills/review");
        write(&target.join("SKILL.md"), "# Review");
        let skill = home.join(".claude/skills/review");
        fs::create_dir_all(skill.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &skill).unwrap();

        let result = inspect(&home, &skill);
        assert_eq!(
            result.distribution.as_deref(),
            Some("Claude Code plugin cache")
        );
        assert_eq!(result.declared_author.as_deref(), Some("A. Reviewer"));
        assert_eq!(result.resolved_path.as_deref(), target.to_str());
    }

    #[cfg(unix)]
    #[test]
    fn kiro_resolves_checkout_source_only_for_tracked_skill_files() {
        fn git(path: &Path, args: &[&str]) {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(path)
                .args(args)
                .status()
                .unwrap()
                .success());
        }

        let temp = TempDir::new().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let repo = home.join("projects/skills");
        let target = repo.join("skills/review");
        write(&target.join("SKILL.md"), "# Review");
        git(&repo, &["init", "-q"]);
        git(
            &repo,
            &[
                "config",
                "remote.origin.url",
                "git@github.com:acme/skills.git",
            ],
        );
        let skill = home.join(".kiro/skills/review");
        fs::create_dir_all(skill.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &skill).unwrap();

        let result = inspect(&home, &skill);
        assert!(result.checkout_remote_url.is_none());
        assert!(result.declared_author.is_none());
        git(&repo, &["add", "skills/review/SKILL.md"]);
        let result = inspect(&home, &skill);
        assert_eq!(
            result.checkout_remote_url.as_deref(),
            Some("https://github.com/acme/skills.git")
        );
        assert_eq!(result.resolved_path.as_deref(), target.to_str());

        let local = home.join(".kiro/skills/local.md");
        write(&local, "# Local");
        git(&home, &["init", "-q"]);
        git(
            &home,
            &[
                "config",
                "remote.origin.url",
                "https://github.com/acme/dotfiles",
            ],
        );
        git(&home, &["add", "-f", ".kiro/skills/local.md"]);
        let result = inspect(&home, &local);
        assert!(result.checkout_remote_url.is_none());
        assert!(result.distribution.is_none());
    }

    #[test]
    fn source_links_remove_credentials_and_reject_local_paths() {
        assert_eq!(
            source_url("https://token:secret@example.com/team/plugin?token=secret#release")
                .as_deref(),
            Some("https://example.com/team/plugin")
        );
        assert_eq!(
            source_url("ssh://git@github.com/acme/skill").as_deref(),
            Some("https://github.com/acme/skill")
        );
        assert!(source_url("file:///Users/example/skills").is_none());
        assert!(source_url("x:foo").is_none());
    }

    #[test]
    fn user_source_url_requires_http_and_rejects_credentials() {
        assert_eq!(
            validate_user_source_url(" https://github.com/team/project#readme ").unwrap(),
            "https://github.com/team/project#readme"
        );
        for url in [
            "github.com/team/project",
            "file:///Users/example/skills",
            "ssh://git@github.com/team/project",
            "https://user:secret@example.com/skill",
            "https://@example.com/skill",
            "https:///example.com",
        ] {
            assert!(validate_user_source_url(url).is_err(), "{url}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn recorded_source_follows_canonical_document_and_requires_matching_content() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let skill = home.join(".claude/skills/review");
        let document = skill.join("SKILL.md");
        let alias = home.join("review-link");
        let copy = home.join("copy/SKILL.md");
        write(&document, "# Review");
        write(&copy, "# Review");
        std::os::unix::fs::symlink(&skill, &alias).unwrap();

        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        db::migrate_for_test(&mut conn);
        let db = DbState(std::sync::Arc::new(std::sync::Mutex::new(conn)));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let inspect = |path: &Path| runtime.block_on(inspect_in_home(path, &home, Some(&db)));
        let url = "https://github.com/team/review";
        assert_eq!(
            record_user_source_in_home(&db, &alias, &home, url).unwrap(),
            url
        );
        let result = inspect(&skill);
        assert_eq!(result.user_provided_source_url.as_deref(), Some(url));
        let result = inspect(&document);
        assert_eq!(result.user_provided_source_url.as_deref(), Some(url));
        let result = inspect(&copy);
        assert!(result.user_provided_source_url.is_none());

        assert_eq!(fs::read_to_string(&document).unwrap(), "# Review");
        write(&document, "# Updated review");
        let result = inspect(&skill);
        assert!(result.user_provided_source_url.is_none());
        let updated_url = "https://github.com/team/updated-review";
        record_user_source_in_home(&db, &skill, &home, updated_url).unwrap();
        let result = inspect(&alias);
        assert_eq!(
            result.user_provided_source_url.as_deref(),
            Some(updated_url)
        );

        let outside = TempDir::new().unwrap();
        let outside_doc = outside.path().join("SKILL.md");
        write(&outside_doc, "# Outside home");
        let outside_link = home.join("outside.md");
        std::os::unix::fs::symlink(&outside_doc, &outside_link).unwrap();
        assert!(record_user_source_in_home(&db, &outside_link, &home, url).is_err());
    }
}
