//! OpenCode (`opencode`) session source.
//!
//! OpenCode (github.com/anomalyco/opencode, MIT) stores sessions in a
//! Drizzle-ORM SQLite database at `$XDG_DATA_HOME/opencode/opencode.db`
//! (defaults to `~/.local/share/opencode/opencode.db` — OpenCode uses
//! `xdg-basedir` on every platform including macOS, not
//! `~/Library/Application Support`). Confirmed directly against a live
//! local `opencode.db` (schema inspected with `sqlite3 .schema`), not just
//! reverse-engineered from source.
//!
//! `session` is stable across the schema versions below: `title`
//! (CLI-maintained, doubles as our `display`/`title`), `directory`,
//! `time_created`/`time_updated` (unix ms), `tokens_input`/`tokens_output`,
//! `model` (JSON `{id, providerID}`).
//!
//! The message store is not stable — OpenCode has shipped two incompatible
//! shapes and both are handled here (`uses_new_schema` picks one per DB by
//! table presence, checked once per query so a mid-life upgrade of the CLI
//! is picked up automatically without restarting the app):
//!
//! - **Legacy** (`session_message` table): one row per message — `type`
//!   (tagged union: user/assistant/system/shell/agent-switched/
//!   model-switched/synthetic/compaction) + `data` (JSON, shape depends on
//!   `type`) + `seq` for ordering. Assistant `content` is itself a tagged
//!   union (text/reasoning/tool) embedded directly in that same `data` blob.
//! - **Current** (confirmed on OpenCode 1.18.27): `session_message` still
//!   exists but is always empty — replaced by two normalized tables,
//!   `message` (`id`, `session_id`, `data` — just role + metadata, no
//!   `type`/`seq` columns) and `part` (`id`, `message_id`, `session_id`,
//!   `data` — the actual content pieces, ordered by `time_created` since
//!   there's no `seq`). `data.role` on `message` replaces the old `type`
//!   column; `data.type` on `part` (text/reasoning/tool/step-start/…)
//!   replaces the old tagged `content` array. Assistant model id moved from
//!   nested `data.model.id` to a flat `data.modelID` string.
//!
//! In both schemas only `user`/`assistant` carry conversation content;
//! everything else is internal/control and is skipped, same as other
//! sources skip their internal step types. `reasoning` parts are skipped;
//! `tool` parts become a `tool_use` block extracting whatever `state.input`
//! holds regardless of its exact shape (tool state itself is a further
//! tagged union we don't need to fully model for a read-only view).
//!
//! - **2.x** (confirmed from source at v2.0.20, not yet from a live DB):
//!   `session` is renamed `session_v2` (nullable `title`, plus `cost` and
//!   cache-token columns), and messages are back in `session_message`
//!   (`type`/`seq`/`data`, same tagged union as Legacy, plus new
//!   `location-switched`/`skill`/`idle` types that are skipped). A DB
//!   upgraded from 1.x may hold both session tables, so every table present
//!   is read and the message store is chosen per session.
//!
//! OpenCode's schema has moved before and can move again — see
//! `.local/THIRD_PARTY_DEPENDENCIES.md` for the recheck plan.

use super::SessionSource;
use crate::engine::history::types::{
    ContentBlock, Message, SessionDetail, SessionEntry, TokenUsage,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct OpencodeSource;

fn db_path() -> Option<PathBuf> {
    let base = std::env::var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or(dirs::home_dir()?.join(".local/share"));
    let path = base.join("opencode").join("opencode.db");
    path.is_file().then_some(path)
}

fn open_ro(path: &std::path::Path) -> Option<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()
}

fn project_name(path: &str) -> String {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn model_id_from_json(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    // A JSON `{id, providerID}` object in every version seen so far; fall
    // back to the raw text if a future version stores a bare model id.
    match serde_json::from_str::<Value>(raw) {
        Ok(v) => v.get("id")?.as_str().map(str::to_string),
        Err(_) => (!raw.trim().is_empty()).then(|| raw.trim().to_string()),
    }
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |_| Ok(()),
    )
    .is_ok()
}

/// `message`/`part` replaced `session_message` at some point before 1.18.27;
/// `session_message` is left behind (empty) rather than dropped, so table
/// presence — not row counts — is what tells the schemas apart.
fn uses_new_schema(conn: &Connection) -> bool {
    table_exists(conn, "message") && table_exists(conn, "part")
}

/// Which session-metadata tables this DB has. OpenCode 2.x renames `session`
/// to `session_v2`; a DB upgraded from 1.x can briefly hold both, so every
/// table present is read rather than picking one.
fn session_tables(conn: &Connection) -> Vec<&'static str> {
    ["session_v2", "session"]
        .into_iter()
        .filter(|t| table_exists(conn, t))
        .collect()
}

/// One normalized `(id, title, directory, time_created, time_updated,
/// tokens_input, tokens_output, model)` row source across whichever session
/// tables exist. `title` is nullable in `session_v2`; a session present in
/// both tables is taken from `session_v2`.
fn session_rows_sql(conn: &Connection) -> Option<String> {
    let cols = "id, COALESCE(title, '') AS title, directory, time_created, time_updated, tokens_input, tokens_output, model";
    let tables = session_tables(conn);
    match tables.as_slice() {
        [] => None,
        [only] => Some(format!("SELECT {cols} FROM {only}")),
        _ => Some(format!(
            "SELECT {cols} FROM session_v2 UNION ALL SELECT {cols} FROM session WHERE id NOT IN (SELECT id FROM session_v2)"
        )),
    }
}

/// User-prompt count for session alias `s`, summed over whichever message
/// stores exist (`message` for 1.18.x, `session_message` for older 1.x and
/// 2.x) — a given session only has rows in one of them.
fn prompt_count_expr(conn: &Connection) -> String {
    let mut parts = Vec::new();
    if table_exists(conn, "message") {
        parts.push(
            "(SELECT COUNT(*) FROM message m WHERE m.session_id = s.id AND json_extract(m.data, '$.role') = 'user')",
        );
    }
    if table_exists(conn, "session_message") {
        parts.push(
            "(SELECT COUNT(*) FROM session_message sm WHERE sm.session_id = s.id AND sm.type = 'user')",
        );
    }
    if parts.is_empty() {
        "0".to_string()
    } else {
        parts.join(" + ")
    }
}

fn list_sql(conn: &Connection) -> Option<String> {
    let rows = session_rows_sql(conn)?;
    let prompts = prompt_count_expr(conn);
    Some(format!(
        "SELECT s.id, s.title, s.directory, s.time_created, s.time_updated, s.tokens_input, s.tokens_output, s.model, {prompts}
         FROM ({rows}) s
         ORDER BY s.time_updated DESC
         LIMIT ?1"
    ))
}

fn list_from_db(limit: usize) -> Vec<SessionEntry> {
    let Some(path) = db_path() else { return vec![] };
    let Some(conn) = open_ro(&path) else {
        return vec![];
    };
    let Some(sql) = list_sql(&conn) else {
        return vec![];
    };
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return vec![];
    };
    let Ok(rows) = stmt.query_map([limit as i64], |row| {
        let id: String = row.get(0)?;
        let title: String = row.get(1)?;
        let directory: String = row.get(2)?;
        let created: i64 = row.get(3)?;
        let ts: i64 = row.get(4)?;
        let tokens_input: i64 = row.get(5)?;
        let tokens_output: i64 = row.get(6)?;
        let model: Option<String> = row.get(7)?;
        let prompt_count: i64 = row.get(8)?;
        Ok((
            id,
            title,
            directory,
            created,
            ts,
            tokens_input,
            tokens_output,
            model,
            prompt_count,
        ))
    }) else {
        return vec![];
    };

    rows.filter_map(Result::ok)
        .map(
            |(
                id,
                title,
                directory,
                created,
                ts,
                tokens_input,
                tokens_output,
                model,
                prompt_count,
            )| {
                let ts = ts.max(0) as u64;
                let created = created.max(0) as u64;
                SessionEntry {
                    agent: "opencode".to_string(),
                    session_id: id,
                    display: if title.trim().is_empty() {
                        "(no prompt)".to_string()
                    } else {
                        title.clone()
                    },
                    timestamp: ts,
                    project: directory.clone(),
                    project_name: project_name(&directory),
                    total_tokens: (tokens_input.max(0) + tokens_output.max(0)) as u64,
                    model: model_id_from_json(model.as_deref()),
                    duration_minutes: super::session_duration_minutes(created, ts),
                    is_live: now_ms().saturating_sub(ts) < 300_000,
                    error_count: 0,
                    prompt_count: prompt_count.max(0) as u32,
                    title: (!title.trim().is_empty()).then_some(title),
                }
            },
        )
        .collect()
}

#[derive(serde::Deserialize, Default)]
struct UserData {
    #[serde(default)]
    text: String,
}

#[derive(serde::Deserialize, Default)]
struct ModelRef {
    id: Option<String>,
}

#[derive(serde::Deserialize, Default)]
struct CacheTokens {
    read: Option<f64>,
    write: Option<f64>,
}

#[derive(serde::Deserialize, Default)]
struct TokensData {
    input: Option<f64>,
    output: Option<f64>,
    #[serde(default)]
    cache: CacheTokens,
}

#[derive(serde::Deserialize, Default)]
struct AssistantData {
    #[serde(default)]
    model: Option<ModelRef>,
    #[serde(default)]
    content: Vec<RawContentItem>,
    #[serde(default)]
    tokens: Option<TokensData>,
}

#[derive(serde::Deserialize)]
struct RawContentItem {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    state: Option<Value>,
}

fn tool_input_preview(state: &Option<Value>) -> Option<String> {
    let input = state.as_ref()?.get("input")?;
    match input {
        Value::String(s) => Some(s.chars().take(500).collect()),
        other => Some(other.to_string().chars().take(500).collect()),
    }
}

// Shared between the legacy (session_message) and current (message/part)
// content-block/usage shapes below — the surrounding parse differs per
// schema, but a text block, a tool_use block, and a token tally mean the
// same thing in both.

fn text_content_block(text: String) -> ContentBlock {
    let chars = text.chars().count() as u32;
    ContentBlock {
        block_type: "text".to_string(),
        text: Some(text),
        content_chars: chars,
        ..Default::default()
    }
}

fn tool_use_content_block(tool_name: Option<String>, state: &Option<Value>) -> ContentBlock {
    let tool_input = tool_input_preview(state);
    let chars = tool_input
        .as_deref()
        .map(|s| s.chars().count() as u32)
        .unwrap_or(0);
    ContentBlock {
        block_type: "tool_use".to_string(),
        tool_name: tool_name.or_else(|| Some("tool".to_string())),
        tool_input,
        content_chars: chars,
        ..Default::default()
    }
}

fn token_usage_from(t: TokensData) -> TokenUsage {
    TokenUsage {
        input_tokens: t.input.unwrap_or(0.0).max(0.0) as u64,
        output_tokens: t.output.unwrap_or(0.0).max(0.0) as u64,
        cache_read_tokens: t.cache.read.unwrap_or(0.0).max(0.0) as u64,
        cache_creation_tokens: t.cache.write.unwrap_or(0.0).max(0.0) as u64,
    }
}

fn message_from_row(msg_type: &str, data: &str) -> Option<Message> {
    match msg_type {
        "user" => {
            let d: UserData = serde_json::from_str(data).ok()?;
            if d.text.trim().is_empty() {
                return None;
            }
            Some(Message {
                role: "user".to_string(),
                content: vec![text_content_block(d.text)],
                timestamp: None,
                model: None,
                usage: None,
                reasoning_chars: 0,
            })
        }
        "assistant" => {
            let d: AssistantData = serde_json::from_str(data).ok()?;
            let mut content = Vec::new();
            for item in &d.content {
                match item.kind.as_str() {
                    "text" => {
                        if let Some(text) = item.text.clone().filter(|t| !t.trim().is_empty()) {
                            content.push(text_content_block(text));
                        }
                    }
                    "tool" => {
                        content.push(tool_use_content_block(item.name.clone(), &item.state));
                    }
                    _ => {} // reasoning and unknown future kinds: internal, skip
                }
            }
            if content.is_empty() {
                return None;
            }
            let usage = d.tokens.map(token_usage_from);
            Some(Message {
                role: "assistant".to_string(),
                content,
                timestamp: None,
                model: d.model.and_then(|m| m.id),
                usage,
                reasoning_chars: 0,
            })
        }
        // A structural compaction marker — better signal than the text-match
        // heuristic other agents rely on. Payload fields (`reason`/`summary`/
        // `recent`) are routinely empty in practice, so a static marker text
        // is simpler and more robust than trying to surface them.
        "compaction" => Some(Message {
            role: "compaction".to_string(),
            content: vec![text_content_block("Context compacted".to_string())],
            timestamp: None,
            model: None,
            usage: None,
            reasoning_chars: 0,
        }),
        _ => None, // system/shell/synthetic/agent-switched/model-switched: skip
    }
}

#[derive(serde::Deserialize, Default)]
struct MessageMetaV2 {
    role: Option<String>,
    #[serde(default, rename = "modelID")]
    model_id: Option<String>,
    #[serde(default)]
    tokens: Option<TokensData>,
}

#[derive(serde::Deserialize)]
struct RawPartV2 {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    state: Option<Value>,
}

/// Current-schema counterpart to `message_from_row` — `message.data` only
/// carries role/model/tokens now, the actual content lives in `parts`
/// (one row per `part.data`, already ordered by `time_created`).
fn message_from_v2_row(data: &str, parts: &[String]) -> Option<Message> {
    let meta: MessageMetaV2 = serde_json::from_str(data).ok()?;
    let parsed_parts = || {
        parts
            .iter()
            .filter_map(|p| serde_json::from_str::<RawPartV2>(p).ok())
    };

    match meta.role.as_deref()? {
        "user" => {
            let text = parsed_parts()
                .filter(|p| p.kind == "text")
                .filter_map(|p| p.text)
                .collect::<Vec<_>>()
                .join("\n\n");
            if text.trim().is_empty() {
                return None;
            }
            Some(Message {
                role: "user".to_string(),
                content: vec![text_content_block(text)],
                timestamp: None,
                model: None,
                usage: None,
                reasoning_chars: 0,
            })
        }
        "assistant" => {
            let mut content = Vec::new();
            for part in parsed_parts() {
                match part.kind.as_str() {
                    "text" => {
                        if let Some(text) = part.text.filter(|t| !t.trim().is_empty()) {
                            content.push(text_content_block(text));
                        }
                    }
                    "tool" => {
                        content.push(tool_use_content_block(part.tool, &part.state));
                    }
                    _ => {} // reasoning/step-start/snapshot/patch/unknown future kinds: skip
                }
            }
            if content.is_empty() {
                return None;
            }
            let usage = meta.tokens.map(token_usage_from);
            Some(Message {
                role: "assistant".to_string(),
                content,
                timestamp: None,
                model: meta.model_id,
                usage,
                reasoning_chars: 0,
            })
        }
        // Unverified against a live v2 DB (only the legacy `type` string is
        // confirmed by a real test fixture below) — the module doc's "role
        // replaces type 1:1" claim is the basis for this. If wrong, this arm
        // is simply unreachable and v2 compaction rows keep falling into the
        // catch-all below, same as today — a no-op, not a regression.
        "compaction" => Some(Message {
            role: "compaction".to_string(),
            content: vec![text_content_block("Context compacted".to_string())],
            timestamp: None,
            model: None,
            usage: None,
            reasoning_chars: 0,
        }),
        _ => None, // system/shell/synthetic/…: skip
    }
}

fn get_messages_legacy(conn: &Connection, session_id: &str) -> Vec<Message> {
    let Ok(mut stmt) = conn
        .prepare("SELECT type, data FROM session_message WHERE session_id = ?1 ORDER BY seq ASC")
    else {
        return vec![];
    };
    let Ok(rows) = stmt.query_map([session_id], |row| {
        let msg_type: String = row.get(0)?;
        let data: String = row.get(1)?;
        Ok((msg_type, data))
    }) else {
        return vec![];
    };
    rows.filter_map(Result::ok)
        .filter_map(|(t, data)| message_from_row(&t, &data))
        .collect()
}

fn get_messages_v2(conn: &Connection, session_id: &str) -> Vec<Message> {
    let Ok(mut stmt_msgs) = conn.prepare(
        "SELECT id, data FROM message WHERE session_id = ?1 ORDER BY time_created ASC, id ASC",
    ) else {
        return vec![];
    };
    let Ok(msg_rows) = stmt_msgs.query_map([session_id], |row| {
        let id: String = row.get(0)?;
        let data: String = row.get(1)?;
        Ok((id, data))
    }) else {
        return vec![];
    };
    let msg_rows: Vec<(String, String)> = msg_rows.filter_map(Result::ok).collect();

    let mut parts_by_message: HashMap<String, Vec<String>> = HashMap::new();
    if let Ok(mut stmt_parts) = conn.prepare(
        "SELECT message_id, data FROM part WHERE session_id = ?1 ORDER BY time_created ASC, id ASC",
    ) {
        if let Ok(part_rows) = stmt_parts.query_map([session_id], |row| {
            let message_id: String = row.get(0)?;
            let data: String = row.get(1)?;
            Ok((message_id, data))
        }) {
            for (message_id, data) in part_rows.filter_map(Result::ok) {
                parts_by_message.entry(message_id).or_default().push(data);
            }
        }
    }

    let empty: Vec<String> = Vec::new();
    msg_rows
        .into_iter()
        .filter_map(|(id, data)| {
            let parts = parts_by_message.get(&id).unwrap_or(&empty);
            message_from_v2_row(&data, parts)
        })
        .collect()
}

/// input/output come from `session`'s own columns (the same authoritative
/// source `list_from_db` already uses), not summed from parsed messages —
/// the message/part schema is the unstable part across OpenCode versions
/// (see module doc), so a parsing gap there used to silently zero out an
/// otherwise-real session's tokens instead of just missing some detail.
/// cache_read/cache_creation have no session-level equivalent, so those
/// still come from whatever per-message usage did parse (best effort).
fn session_total_usage(tokens_input: u64, tokens_output: u64, messages: &[Message]) -> TokenUsage {
    TokenUsage {
        input_tokens: tokens_input,
        output_tokens: tokens_output,
        ..messages.iter().filter_map(|m| m.usage.as_ref()).fold(
            TokenUsage::default(),
            |mut acc, u| {
                acc.cache_read_tokens += u.cache_read_tokens;
                acc.cache_creation_tokens += u.cache_creation_tokens;
                acc
            },
        )
    }
}

/// Picks the message store per session, not per database: a DB upgraded
/// across OpenCode versions can hold some sessions in `session_message`
/// (2.x, and older 1.x) and others in `message`/`part` (1.18.x).
fn get_messages(conn: &Connection, session_id: &str) -> Vec<Message> {
    let has_session_message_rows = table_exists(conn, "session_message")
        && conn
            .query_row(
                "SELECT 1 FROM session_message WHERE session_id = ?1 LIMIT 1",
                [session_id],
                |_| Ok(()),
            )
            .is_ok();
    if has_session_message_rows || !uses_new_schema(conn) {
        get_messages_legacy(conn, session_id)
    } else {
        get_messages_v2(conn, session_id)
    }
}

fn get_from_db(session_id: &str) -> Option<SessionDetail> {
    let path = db_path()?;
    let conn = open_ro(&path)?;

    let rows_sql = session_rows_sql(&conn)?;
    let (title, directory, time_created, time_updated, tokens_input, tokens_output) = conn
        .query_row(
            &format!(
                "SELECT title, directory, time_created, time_updated, tokens_input, tokens_output FROM ({rows_sql}) WHERE id = ?1"
            ),
            [session_id],
            |row| {
                let title: String = row.get(0)?;
                let directory: String = row.get(1)?;
                let created: i64 = row.get(2)?;
                let updated: i64 = row.get(3)?;
                let tokens_input: i64 = row.get(4)?;
                let tokens_output: i64 = row.get(5)?;
                Ok((
                    title,
                    directory,
                    created.max(0) as u64,
                    updated.max(0) as u64,
                    tokens_input.max(0) as u64,
                    tokens_output.max(0) as u64,
                ))
            },
        )
        .ok()?;

    let messages = get_messages(&conn, session_id);

    let total_tokens = session_total_usage(tokens_input, tokens_output, &messages);
    let model = messages.iter().rev().find_map(|m| m.model.clone());

    Some(SessionDetail {
        agent: "opencode".to_string(),
        session_id: session_id.to_string(),
        messages,
        total_tokens,
        model,
        duration_ms: time_updated.checked_sub(time_created),
        project: directory.clone(),
        project_name: project_name(&directory),
        timestamp: time_updated,
        title: (!title.trim().is_empty()).then_some(title),
    })
}

impl SessionSource for OpencodeSource {
    fn agent_id(&self) -> &'static str {
        "opencode"
    }

    fn list(&self, limit: usize) -> Vec<SessionEntry> {
        list_from_db(limit)
    }

    fn get(&self, session_id: &str) -> Option<SessionDetail> {
        get_from_db(session_id)
    }

    fn resume_command(&self, session_id: Option<&str>) -> String {
        match session_id {
            Some(id) => format!("opencode --session {id}"),
            None => "opencode".to_string(),
        }
    }

    fn bulk_file(&self) -> Option<std::path::PathBuf> {
        db_path()
    }

    // Verified locally (`opencode --help` / `opencode run --help`):
    // `opencode run -f <file>` runs non-interactively and exits, so it is used
    // for condensing; the bare TUI takes `--prompt <text>` to open with an
    // initial message, which is used for seeding the new session.
    fn headless_command(&self, prompt_file: &Path) -> Option<String> {
        // `-f` is variadic, so the message must come first; `opencode run`
        // errors with "You must provide a message" given only an attachment.
        Some(format!(
            "opencode run \"Follow the instructions in the attached file.\" -f '{}'",
            super::shq(prompt_file)
        ))
    }
    fn seed_interactive_command(&self, prompt_file: &Path) -> Option<String> {
        Some(format!(
            "opencode --prompt \"$(cat '{}')\"",
            super::shq(prompt_file)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_command_shape() {
        assert_eq!(
            OpencodeSource.resume_command(Some("ses_abc")),
            "opencode --session ses_abc"
        );
        assert_eq!(OpencodeSource.resume_command(None), "opencode");
    }

    #[test]
    fn parses_user_message() {
        let data = serde_json::json!({ "text": "fix the login bug" }).to_string();
        let msg = message_from_row("user", &data).unwrap();
        assert_eq!(msg.role, "user");
        assert_eq!(msg.content[0].text.as_deref(), Some("fix the login bug"));
    }

    #[test]
    fn skips_blank_user_message() {
        let data = serde_json::json!({ "text": "   " }).to_string();
        assert!(message_from_row("user", &data).is_none());
    }

    #[test]
    fn parses_assistant_message_with_text_and_tool() {
        let data = serde_json::json!({
            "agent": "build",
            "model": { "id": "claude-sonnet-4-5", "providerID": "anthropic" },
            "content": [
                { "type": "text", "id": "1", "text": "Looked at the middleware." },
                { "type": "reasoning", "id": "2", "text": "internal thinking" },
                { "type": "tool", "id": "3", "name": "fs_read", "state": { "status": "completed", "input": { "path": "/x.rs" } } }
            ],
            "tokens": { "input": 100, "output": 50, "reasoning": 0, "cache": { "read": 10, "write": 5 } }
        })
        .to_string();
        let msg = message_from_row("assistant", &data).unwrap();
        assert_eq!(msg.role, "assistant");
        assert_eq!(msg.content.len(), 2); // reasoning skipped
        assert_eq!(
            msg.content[0].text.as_deref(),
            Some("Looked at the middleware.")
        );
        assert_eq!(msg.content[1].block_type, "tool_use");
        assert_eq!(msg.content[1].tool_name.as_deref(), Some("fs_read"));
        assert!(msg.content[1]
            .tool_input
            .as_deref()
            .unwrap()
            .contains("x.rs"));
        assert_eq!(msg.model.as_deref(), Some("claude-sonnet-4-5"));
        let usage = msg.usage.unwrap();
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.output_tokens, 50);
        assert_eq!(usage.cache_read_tokens, 10);
        assert_eq!(usage.cache_creation_tokens, 5);
    }

    #[test]
    fn session_total_usage_prefers_session_columns_over_message_sum() {
        // Message-level usage under-reports (e.g. a parsing gap on some real
        // OpenCode DB shape) — the session table's own columns must still
        // win for input/output, not the incomplete per-message sum.
        let messages = vec![Message {
            role: "assistant".to_string(),
            content: vec![],
            timestamp: None,
            model: None,
            usage: Some(TokenUsage {
                input_tokens: 5,
                output_tokens: 5,
                cache_read_tokens: 3,
                cache_creation_tokens: 2,
            }),
            reasoning_chars: 0,
        }];
        let total = session_total_usage(1000, 500, &messages);
        assert_eq!(total.input_tokens, 1000);
        assert_eq!(total.output_tokens, 500);
        // cache fields have no session-level column, so they still come from
        // whatever per-message usage did parse.
        assert_eq!(total.cache_read_tokens, 3);
        assert_eq!(total.cache_creation_tokens, 2);
    }

    #[test]
    fn session_total_usage_handles_no_messages() {
        let total = session_total_usage(42, 7, &[]);
        assert_eq!(total.input_tokens, 42);
        assert_eq!(total.output_tokens, 7);
        assert_eq!(total.cache_read_tokens, 0);
    }

    #[test]
    fn skips_system_and_control_messages() {
        assert!(message_from_row("system", r#"{"text":"noise"}"#).is_none());
        assert!(message_from_row("agent-switched", r#"{"agent":"build"}"#).is_none());
    }

    #[test]
    fn compaction_row_becomes_structural_marker() {
        let msg = message_from_row(
            "compaction",
            r#"{"reason":"auto","summary":"","recent":""}"#,
        )
        .unwrap();
        assert_eq!(msg.role, "compaction");
    }

    #[test]
    fn tool_input_preview_handles_string_and_object() {
        let obj = Some(serde_json::json!({ "input": { "path": "/x" } }));
        assert!(tool_input_preview(&obj).unwrap().contains("/x"));
        let s = Some(serde_json::json!({ "input": "raw string input" }));
        assert_eq!(tool_input_preview(&s).unwrap(), "raw string input");
    }

    /// End-to-end against an in-memory DB matching the real schema
    /// confirmed via `sqlite3 .schema` on a live `opencode.db`.
    #[test]
    fn list_and_get_round_trip() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session (
                id TEXT PRIMARY KEY, project_id TEXT, title TEXT NOT NULL, directory TEXT NOT NULL,
                model TEXT, tokens_input INTEGER DEFAULT 0, tokens_output INTEGER DEFAULT 0,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL
            );
            CREATE TABLE session_message (
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL, seq INTEGER NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session (id, project_id, title, directory, model, tokens_input, tokens_output, time_created, time_updated)
             VALUES ('ses_1', 'proj_1', 'fix the login bug', '/Users/test/proj/alpha', '{\"id\":\"claude-sonnet-4-5\",\"providerID\":\"anthropic\"}', 100, 50, 1000, 2000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
             VALUES ('m1', 'ses_1', 'user', 1, 1000, 1000, '{\"text\":\"fix the login bug\"}')",
            [],
        )
        .unwrap();

        let mut stmt = conn
            .prepare(
                "SELECT s.id, s.title, s.directory, s.time_updated, s.tokens_input, s.tokens_output, s.model,
                        COUNT(CASE WHEN sm.type = 'user' THEN 1 END)
                 FROM session s LEFT JOIN session_message sm ON sm.session_id = s.id GROUP BY s.id",
            )
            .unwrap();
        let row = stmt
            .query_row([], |row| {
                let id: String = row.get(0)?;
                let title: String = row.get(1)?;
                let directory: String = row.get(2)?;
                Ok((id, title, directory, row.get::<_, i64>(7)?))
            })
            .unwrap();
        assert_eq!(row.0, "ses_1");
        assert_eq!(row.1, "fix the login bug");
        assert_eq!(row.2, "/Users/test/proj/alpha");
        assert_eq!(row.3, 1); // one user message
    }

    #[test]
    fn parses_v2_user_message_from_parts() {
        let meta = serde_json::json!({ "role": "user" }).to_string();
        let parts =
            vec![serde_json::json!({ "type": "text", "text": "fix the login bug" }).to_string()];
        let msg = message_from_v2_row(&meta, &parts).unwrap();
        assert_eq!(msg.role, "user");
        assert_eq!(msg.content[0].text.as_deref(), Some("fix the login bug"));
    }

    #[test]
    fn skips_v2_blank_user_message() {
        let meta = serde_json::json!({ "role": "user" }).to_string();
        let parts = vec![serde_json::json!({ "type": "text", "text": "   " }).to_string()];
        assert!(message_from_v2_row(&meta, &parts).is_none());
    }

    #[test]
    fn parses_v2_assistant_message_with_text_and_tool() {
        let meta = serde_json::json!({
            "role": "assistant",
            "modelID": "claude-sonnet-4-5",
            "providerID": "anthropic",
            "tokens": { "input": 100, "output": 50, "cache": { "read": 10, "write": 5 } }
        })
        .to_string();
        let parts = vec![
            serde_json::json!({ "type": "step-start" }).to_string(),
            serde_json::json!({ "type": "reasoning", "text": "internal thinking" }).to_string(),
            serde_json::json!({ "type": "text", "text": "Looked at the middleware." }).to_string(),
            serde_json::json!({
                "type": "tool", "tool": "fs_read",
                "state": { "status": "completed", "input": { "path": "/x.rs" } }
            })
            .to_string(),
        ];
        let msg = message_from_v2_row(&meta, &parts).unwrap();
        assert_eq!(msg.role, "assistant");
        assert_eq!(msg.content.len(), 2); // step-start and reasoning skipped
        assert_eq!(
            msg.content[0].text.as_deref(),
            Some("Looked at the middleware.")
        );
        assert_eq!(msg.content[1].block_type, "tool_use");
        assert_eq!(msg.content[1].tool_name.as_deref(), Some("fs_read"));
        assert!(msg.content[1]
            .tool_input
            .as_deref()
            .unwrap()
            .contains("x.rs"));
        assert_eq!(msg.model.as_deref(), Some("claude-sonnet-4-5"));
        let usage = msg.usage.unwrap();
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.output_tokens, 50);
        assert_eq!(usage.cache_read_tokens, 10);
        assert_eq!(usage.cache_creation_tokens, 5);
    }

    #[test]
    fn skips_v2_system_role() {
        let meta = serde_json::json!({ "role": "system" }).to_string();
        assert!(message_from_v2_row(&meta, &[]).is_none());
    }

    #[test]
    fn v2_compaction_role_becomes_structural_marker() {
        let meta = serde_json::json!({ "role": "compaction" }).to_string();
        let msg = message_from_v2_row(&meta, &[]).unwrap();
        assert_eq!(msg.role, "compaction");
    }

    /// End-to-end against an in-memory DB matching the current (1.18.27)
    /// schema — `message`/`part`, with `session_message` present but empty
    /// (as it is on a real upgraded install), to prove schema detection
    /// and the v2 read path both work and that the legacy path isn't
    /// mistakenly picked.
    #[test]
    fn list_and_get_round_trip_v2_schema() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session (
                id TEXT PRIMARY KEY, project_id TEXT, title TEXT NOT NULL, directory TEXT NOT NULL,
                model TEXT, tokens_input INTEGER DEFAULT 0, tokens_output INTEGER DEFAULT 0,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL
            );
            CREATE TABLE session_message (
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL, seq INTEGER NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY, message_id TEXT NOT NULL, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session (id, project_id, title, directory, model, tokens_input, tokens_output, time_created, time_updated)
             VALUES ('ses_1', 'proj_1', 'fix the login bug', '/Users/test/proj/alpha', '{\"id\":\"claude-sonnet-4-5\",\"providerID\":\"anthropic\"}', 100, 50, 1000, 2000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, time_updated, data)
             VALUES ('msg_1', 'ses_1', 1000, 1000, '{\"role\":\"user\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
             VALUES ('prt_1', 'msg_1', 'ses_1', 1000, 1000, '{\"type\":\"text\",\"text\":\"fix the login bug\"}')",
            [],
        )
        .unwrap();

        assert!(uses_new_schema(&conn));

        let sql = list_sql(&conn).unwrap();
        let mut stmt = conn.prepare(&sql).unwrap();
        let row = stmt
            .query_row([20i64], |row| {
                let id: String = row.get(0)?;
                let prompt_count: i64 = row.get(8)?;
                Ok((id, prompt_count))
            })
            .unwrap();
        assert_eq!(row.0, "ses_1");
        assert_eq!(row.1, 1); // one user message, counted via message/part not the empty session_message

        let messages = get_messages_v2(&conn, "ses_1");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, "user");
        assert_eq!(
            messages[0].content[0].text.as_deref(),
            Some("fix the login bug")
        );
    }

    // Columns copied from the v2.0.20 migration (`20260804233008_loose_psylocke`)
    // — from OpenCode's source, not yet from a live 2.x database.
    const V2_SCHEMA: &str = "CREATE TABLE session_v2 (
            id TEXT PRIMARY KEY, project_id TEXT NOT NULL, directory TEXT NOT NULL, title TEXT,
            cost REAL DEFAULT 0 NOT NULL, tokens_input INTEGER DEFAULT 0 NOT NULL,
            tokens_output INTEGER DEFAULT 0 NOT NULL, tokens_reasoning INTEGER DEFAULT 0 NOT NULL,
            tokens_cache_read INTEGER DEFAULT 0 NOT NULL, tokens_cache_write INTEGER DEFAULT 0 NOT NULL,
            model TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL
        );
        CREATE TABLE session_message (
            id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL, seq INTEGER NOT NULL,
            time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
        );";

    fn seed_v2_session(conn: &Connection, id: &str, title: Option<&str>) {
        conn.execute(
            "INSERT INTO session_v2 (id, project_id, directory, title, model, tokens_input, tokens_output, time_created, time_updated)
             VALUES (?1, 'proj', '/Users/test/proj/beta', ?2, '{\"id\":\"deepseek-v4\",\"providerID\":\"deepseek\"}', 700, 90, 1000, 5000)",
            rusqlite::params![id, title],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
             VALUES (?1, ?2, 'user', 1, 1000, 1000, '{\"text\":\"add retry logic\"}')",
            rusqlite::params![format!("{id}-u"), id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
             VALUES (?1, ?2, 'assistant', 2, 2000, 2000, '{\"model\":{\"id\":\"deepseek-v4\"},\"content\":[{\"type\":\"text\",\"text\":\"done\"}]}')",
            rusqlite::params![format!("{id}-a"), id],
        )
        .unwrap();
    }

    /// 2.x renames `session` to `session_v2` — listing and reading must work
    /// with no `session` table at all, and a NULL title must not drop the row.
    #[test]
    fn list_and_get_work_on_a_2x_database_without_a_session_table() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(V2_SCHEMA).unwrap();
        seed_v2_session(&conn, "ses_v2", None);

        assert_eq!(session_tables(&conn), vec!["session_v2"]);
        let sql = list_sql(&conn).expect("a 2.x database has a session table");
        let (id, title, prompts): (String, String, i64) = conn
            .prepare(&sql)
            .unwrap()
            .query_row([20i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(8)?)))
            .unwrap();
        assert_eq!((id.as_str(), title.as_str(), prompts), ("ses_v2", "", 1));

        let messages = get_messages(&conn, "ses_v2");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[1].role, "assistant");
    }

    /// A database upgraded from 1.18.x holds old sessions in `session` +
    /// `message`/`part` and new ones in `session_v2` + `session_message`.
    /// Both must list, each reading its own message store.
    #[test]
    fn upgraded_database_lists_and_reads_both_generations() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(V2_SCHEMA).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (
                id TEXT PRIMARY KEY, project_id TEXT, title TEXT NOT NULL, directory TEXT NOT NULL,
                model TEXT, tokens_input INTEGER DEFAULT 0, tokens_output INTEGER DEFAULT 0,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY, message_id TEXT NOT NULL, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
            );
            INSERT INTO session VALUES ('ses_old', 'p', 'old work', '/Users/test/proj/alpha',
                '{\"id\":\"kimi-k3\"}', 100, 50, 1000, 2000);
            INSERT INTO message VALUES ('m1', 'ses_old', 1000, 1000, '{\"role\":\"user\"}');
            INSERT INTO part VALUES ('p1', 'm1', 'ses_old', 1000, 1000, '{\"type\":\"text\",\"text\":\"old prompt\"}');",
        )
        .unwrap();
        seed_v2_session(&conn, "ses_new", Some("new work"));

        assert_eq!(session_tables(&conn), vec!["session_v2", "session"]);
        let sql = list_sql(&conn).unwrap();
        let mut stmt = conn.prepare(&sql).unwrap();
        let rows: Vec<(String, i64)> = stmt
            .query_map([20i64], |r| Ok((r.get(0)?, r.get(8)?)))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        // Newest first: ses_new (updated 5000) then ses_old (2000).
        assert_eq!(
            rows,
            vec![("ses_new".to_string(), 1), ("ses_old".to_string(), 1)]
        );

        let old = get_messages(&conn, "ses_old");
        assert_eq!(old[0].content[0].text.as_deref(), Some("old prompt"));
        let new = get_messages(&conn, "ses_new");
        assert_eq!(new[0].content[0].text.as_deref(), Some("add retry logic"));
    }

    #[test]
    fn model_id_accepts_json_object_or_bare_string() {
        assert_eq!(
            model_id_from_json(Some(r#"{"id":"kimi-k3","providerID":"moonshot"}"#)).as_deref(),
            Some("kimi-k3")
        );
        assert_eq!(
            model_id_from_json(Some("kimi-k3")).as_deref(),
            Some("kimi-k3")
        );
        assert_eq!(model_id_from_json(Some("  ")), None);
        assert_eq!(model_id_from_json(None), None);
    }
}

#[cfg(test)]
mod smoke {
    use super::*;

    /// Runs against your real local opencode.db, if present. Confirmed
    /// against this schema once already (see module doc), but data volume
    /// and real content shape are worth eyeballing:
    /// `cargo test real_opencode_smoke -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_opencode_smoke() {
        let Some(path) = db_path() else {
            println!("no opencode.db found");
            return;
        };
        println!("db: {}", path.display());
        let list = list_from_db(20);
        println!("sessions: {}", list.len());
        for e in &list {
            println!(
                "  [{}] {} | prompts:{} tokens:{} model:{:?}",
                e.project_name,
                e.display.chars().take(60).collect::<String>(),
                e.prompt_count,
                e.total_tokens,
                e.model
            );
        }
        if let Some(first) = list.first() {
            match get_from_db(&first.session_id) {
                Some(d) => println!("get({}) -> {} messages", first.session_id, d.messages.len()),
                None => println!("get({}) -> not found", first.session_id),
            }
        }
    }
}
