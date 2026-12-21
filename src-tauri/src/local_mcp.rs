use serde_json::{json, Value};
use std::io::{self, BufRead, Read, Write};

const MAX_MESSAGE: u64 = 64 * 1024;
const PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Default)]
struct Scopes {
    sessions: bool,
    notes: bool,
}

pub fn run(args: impl IntoIterator<Item = String>) -> Result<(), String> {
    let mut scopes = Scopes::default();
    for arg in args {
        match arg.as_str() {
            "--indexed-sessions" => scopes.sessions = true,
            "--shared-notes" => scopes.notes = true,
            _ => return Err("Unknown MCP argument.".into()),
        }
    }
    if !scopes.sessions && !scopes.notes {
        return Err("Select --indexed-sessions or --shared-notes.".into());
    }

    serve(io::stdin().lock(), io::stdout().lock(), &scopes)
        .map_err(|_| "The stdio connection closed unexpectedly.".into())
}

fn serve(mut input: impl BufRead, mut output: impl Write, scopes: &Scopes) -> io::Result<()> {
    let mut message = Vec::new();
    let mut initialized = false;
    loop {
        message.clear();
        let bytes = Read::by_ref(&mut input)
            .take(MAX_MESSAGE + 1)
            .read_until(b'\n', &mut message)?;
        if bytes == 0 {
            return Ok(());
        }
        if bytes as u64 > MAX_MESSAGE {
            let response = error(&Value::Null, -32600, "Request exceeds 64 KiB.");
            serde_json::to_writer(&mut output, &response).map_err(io::Error::other)?;
            output.write_all(b"\n")?;
            return output.flush();
        }
        let response = match serde_json::from_slice::<Value>(&message) {
            Ok(request) => dispatch(&request, scopes, &mut initialized),
            Err(_) => Some(error(&Value::Null, -32700, "Invalid JSON.")),
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut output, &response).map_err(io::Error::other)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn dispatch(request: &Value, scopes: &Scopes, initialized: &mut bool) -> Option<Value> {
    let method = request.get("method").and_then(Value::as_str);
    let id = request.get("id");
    if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || method.is_none() {
        return Some(error(&Value::Null, -32600, "Invalid request."));
    }
    let id = id?;
    if !id.is_string() && !id.is_i64() && !id.is_u64() {
        return Some(error(&Value::Null, -32600, "Invalid request ID."));
    }
    let result = match method? {
        "initialize" if !*initialized => {
            let Some(requested_version) = request
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
            else {
                return Some(error(id, -32602, "A protocol version is required."));
            };
            let version = match requested_version {
                "2024-11-05" | "2025-03-26" => requested_version,
                _ => PROTOCOL_VERSION,
            };
            *initialized = true;
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "context-bar", "version": env!("CARGO_PKG_VERSION")}
            })
        }
        "ping" => json!({}),
        _ if !*initialized => return Some(error(id, -32000, "Initialize the server first.")),
        "tools/list" => json!({"tools": list_tools(scopes)}),
        "tools/call" => match call_tool(&request["params"], scopes) {
            Ok(data) => tool_content(data.to_string(), false),
            Err(message) => tool_content(message.into(), true),
        },
        _ => return Some(error(id, -32601, "Method not found.")),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn tool_content(text: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

fn list_tools(scopes: &Scopes) -> Vec<Value> {
    let mut tools = Vec::new();
    let tool = |name: &str, description: &str| {
        json!({
            "name": name,
            "description": description,
            "annotations": {"readOnlyHint": true, "openWorldHint": false},
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "minLength": 1, "maxLength": 256},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 20, "default": 8}
                },
                "required": ["query"],
                "additionalProperties": false
            }
        })
    };
    if scopes.sessions {
        tools.push(tool(
            "search_sessions",
            "Find matching excerpts in locally indexed session transcripts.",
        ));
    }
    if scopes.notes {
        tools.push(tool("search_notes", "Find notes shared globally with agents. Private notes and notes scoped to repos or agents are excluded."));
    }
    tools
}

fn call_tool(params: &Value, scopes: &Scopes) -> Result<Value, &'static str> {
    let name = params["name"].as_str().ok_or("A tool name is required.")?;
    let args = params["arguments"]
        .as_object()
        .ok_or("Provide search arguments.")?;
    if args.keys().any(|key| key != "query" && key != "limit") {
        return Err("Supported arguments are query and limit.");
    }
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|query| !query.is_empty() && query.chars().count() <= 256)
        .ok_or("Enter a search query of up to 256 characters.")?;
    let limit = match args.get("limit") {
        None => 8,
        Some(value) => value
            .as_u64()
            .filter(|limit| (1..=20).contains(limit))
            .ok_or("Use a limit between 1 and 20.")? as usize,
    };
    let results = match name {
        "search_sessions" if scopes.sessions => {
            let db = crate::db::open_transcript_index_read_only()
                .map_err(|_| "Open Context Bar to make its local transcript index available.")?;
            if !crate::db::transcript_indexing_enabled(&db) {
                return Err("Transcript indexing is disabled in Context Bar Settings.");
            }
            crate::db::search_transcripts(&db, query, limit)
                .into_iter()
                .map(|hit| {
                    json!({
                        "sessionId": clip(&hit.session_id, 128),
                        "agent": clip(&hit.agent, 64),
                        "project": clip(&hit.project_name, 256),
                        "timestamp": hit.timestamp,
                        "excerpt": clip(&hit.snippet.replace(['\u{1}', '\u{2}'], ""), 600)
                    })
                })
                .collect::<Vec<_>>()
        }
        "search_notes" if scopes.notes => crate::kb::search_shared_global_notes(query, limit)
            .into_iter()
            .map(|note| {
                json!({
                    "id": clip(&note.id, 128),
                    "title": clip(&note.title, 200),
                    "excerpt": clip(&note.body, 600)
                })
            })
            .collect::<Vec<_>>(),
        _ => return Err("Unknown tool or this source is disabled for this MCP connection."),
    };
    Ok(json!({"matches": results}))
}

fn clip(text: &str, length: usize) -> String {
    text.chars().take(length).collect()
}
