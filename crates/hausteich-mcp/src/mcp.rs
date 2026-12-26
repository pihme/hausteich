//! Minimal Model Context Protocol server over stdio (JSON-RPC 2.0,
//! newline-delimited messages).

use std::io;

use base64::Engine as _;
use hausteich_client::{ClientResponse, PinnedClient};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const LATEST_PROTOCOL_VERSION: &str = "2025-06-18";
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const SERVER_NAME: &str = "hausteich-mcp";

/// Runs the stdio MCP server until stdin reaches EOF.
pub async fn serve_stdio(client: PinnedClient) -> io::Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = handle_line(&client, &line).await {
            let mut bytes = serde_json::to_vec(&response)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
            bytes.push(b'\n');
            stdout.write_all(&bytes).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}

/// Handles one newline-delimited JSON-RPC message and returns the response, or
/// `None` for notifications and no-response cases.
pub async fn handle_line(client: &PinnedClient, line: &str) -> Option<Value> {
    let value: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(_) => return Some(error_response(Value::Null, -32700, "Parse error")),
    };
    handle_message(client, value).await
}

async fn handle_message(client: &PinnedClient, value: Value) -> Option<Value> {
    let Value::Object(request) = value else {
        return Some(error_response(Value::Null, -32600, "Invalid Request"));
    };
    let id = request.get("id").cloned();
    let id_for_error = id.clone().unwrap_or(Value::Null);

    if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(error_response(id_for_error, -32600, "Invalid Request"));
    }
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return Some(error_response(id_for_error, -32600, "Invalid Request"));
    };
    let params = request.get("params");

    // Notifications never get a response.
    let id = id?;

    match method {
        "initialize" => {
            let requested = params
                .and_then(|params| params.get("protocolVersion"))
                .and_then(Value::as_str);
            let protocol_version = requested
                .filter(|version| SUPPORTED_PROTOCOL_VERSIONS.contains(version))
                .unwrap_or(LATEST_PROTOCOL_VERSION);
            Some(success_response(
                id,
                json!({
                    "protocolVersion": protocol_version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            ))
        }
        "ping" => Some(success_response(id, json!({}))),
        "tools/list" => Some(success_response(id, json!({"tools": tool_definitions()}))),
        "tools/call" => Some(handle_tools_call(client, id, params).await),
        _ => Some(error_response(
            id,
            -32601,
            &format!("Method not found: {method}"),
        )),
    }
}

async fn handle_tools_call(client: &PinnedClient, id: Value, params: Option<&Value>) -> Value {
    let Some(params) = params.and_then(Value::as_object) else {
        return error_response(id, -32602, "Invalid params: expected an object");
    };
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return error_response(id, -32602, "Invalid params: tool name is required");
    };
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(arguments)) => arguments.clone(),
        Some(_) => {
            return error_response(id, -32602, "Invalid params: arguments must be an object")
        }
    };

    let result = match name {
        "search" => {
            if arguments.get("query").and_then(Value::as_str).is_none() {
                return error_response(id, -32602, "Invalid params: query is required");
            }
            call_search(client, &arguments).await
        }
        "get_item" => {
            let Some((source, item_id)) = required_source_id(&arguments) else {
                return error_response(id, -32602, "Invalid params: source and id are required");
            };
            call_get_item(client, &source, &item_id).await
        }
        "get_original" => {
            let Some((source, item_id)) = required_source_id(&arguments) else {
                return error_response(id, -32602, "Invalid params: source and id are required");
            };
            call_get_original(client, &source, &item_id).await
        }
        other => {
            return error_response(id, -32602, &format!("Invalid params: unknown tool {other}"))
        }
    };

    match result {
        Ok((payload, is_error)) => success_response(id, tool_result(payload, is_error)),
        Err(message) => error_response(id, -32603, &message),
    }
}

fn required_source_id(arguments: &Map<String, Value>) -> Option<(String, String)> {
    let source = arguments.get("source")?.as_str()?;
    let item_id = arguments.get("id")?.as_str()?;
    Some((source.to_string(), item_id.to_string()))
}

async fn call_search(
    client: &PinnedClient,
    arguments: &Map<String, Value>,
) -> Result<(Value, bool), String> {
    let request = Value::Object(arguments.clone());
    let response = client
        .search(&request)
        .await
        .map_err(|err| err.to_string())?;
    if response.status == 200 {
        let payload = response.json().map_err(|err| err.to_string())?;
        Ok((payload, false))
    } else {
        Ok((http_error_payload(&response), true))
    }
}

async fn call_get_item(
    client: &PinnedClient,
    source: &str,
    item_id: &str,
) -> Result<(Value, bool), String> {
    let response = client
        .get_item(source, item_id)
        .await
        .map_err(|err| err.to_string())?;
    if response.status == 200 {
        let payload = response.json().map_err(|err| err.to_string())?;
        Ok((payload, false))
    } else {
        Ok((http_error_payload(&response), true))
    }
}

async fn call_get_original(
    client: &PinnedClient,
    source: &str,
    item_id: &str,
) -> Result<(Value, bool), String> {
    let response = client
        .get_original(source, item_id)
        .await
        .map_err(|err| err.to_string())?;
    match response.status {
        200 => {
            let media_type = response
                .content_type
                .clone()
                .unwrap_or_else(|| "application/octet-stream".to_string());
            let metadata = match client.get_item(source, item_id).await {
                Ok(item_response) if item_response.status == 200 => {
                    item_response.json::<Value>().ok()
                }
                _ => None,
            };
            let title = metadata
                .as_ref()
                .and_then(|item| item.get("title"))
                .cloned()
                .unwrap_or(Value::Null);
            let item_source = metadata
                .as_ref()
                .and_then(|item| item.get("source"))
                .and_then(Value::as_str)
                .unwrap_or(source);
            let item_id = metadata
                .as_ref()
                .and_then(|item| item.get("id"))
                .and_then(Value::as_str)
                .unwrap_or(item_id);
            let extension = extension_for(&media_type, title.as_str());
            let payload = json!({
                "content_base64": base64::engine::general_purpose::STANDARD.encode(&response.body),
                "media_type": media_type,
                "title": title,
                "extension": extension,
                "size": response.body.len(),
                "source": item_source,
                "id": item_id,
            });
            Ok((payload, false))
        }
        503 => {
            let mut payload = Map::new();
            payload.insert("status".to_string(), json!(503));
            payload.insert(
                "retry_after_seconds".to_string(),
                json!(response.retry_after),
            );
            Ok((Value::Object(payload), true))
        }
        410 => Ok((json!({"status": 410}), true)),
        _ => Ok((http_error_payload(&response), true)),
    }
}

fn extension_for(media_type: &str, title: Option<&str>) -> String {
    let essence = media_type
        .split(';')
        .next()
        .unwrap_or(media_type)
        .trim()
        .to_ascii_lowercase();
    let mapped = match essence.as_str() {
        "text/plain" => Some("txt"),
        "text/html" => Some("html"),
        "text/markdown" => Some("md"),
        "text/csv" => Some("csv"),
        "message/rfc822" => Some("eml"),
        "application/pdf" => Some("pdf"),
        "application/json" => Some("json"),
        "application/xml" | "text/xml" => Some("xml"),
        "application/zip" => Some("zip"),
        "application/gzip" => Some("gz"),
        "application/msword" => Some("doc"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some("docx"),
        "application/vnd.ms-excel" => Some("xls"),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some("xlsx"),
        "application/vnd.ms-powerpoint" => Some("ppt"),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => Some("pptx"),
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/tiff" => Some("tiff"),
        _ => None,
    };
    if let Some(extension) = mapped {
        return extension.to_string();
    }
    if let Some(extension) = title
        .and_then(|title| std::path::Path::new(title).extension())
        .and_then(|extension| extension.to_str())
    {
        let extension = extension.trim_start_matches('.').to_ascii_lowercase();
        if is_plausible_extension(&extension) {
            return extension;
        }
    }
    if let Some((_, subtype)) = essence.split_once('/') {
        let subtype = subtype.split('+').next().unwrap_or(subtype);
        if subtype != "octet-stream" && is_plausible_extension(subtype) {
            return subtype.to_string();
        }
    }
    "bin".to_string()
}

fn is_plausible_extension(extension: &str) -> bool {
    !extension.is_empty()
        && extension.len() <= 8
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn http_error_payload(response: &ClientResponse) -> Value {
    let mut payload = Map::new();
    payload.insert("status".to_string(), json!(response.status));
    if let Some(retry_after) = response.retry_after {
        payload.insert("retry_after_seconds".to_string(), json!(retry_after));
    }
    let body = response.text();
    if !body.is_empty() {
        match serde_json::from_str::<Value>(&body) {
            Ok(Value::Object(object)) => {
                if let Some(error) = object.get("error") {
                    payload.insert("error".to_string(), error.clone());
                } else {
                    payload.insert("body".to_string(), Value::Object(object));
                }
            }
            Ok(value) => {
                payload.insert("body".to_string(), value);
            }
            Err(_) => {
                payload.insert("error".to_string(), json!(body));
            }
        }
    }
    Value::Object(payload)
}

fn tool_result(payload: Value, is_error: bool) -> Value {
    let text = serde_json::to_string(&payload).unwrap_or_else(|_| "null".to_string());
    json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": payload,
        "isError": is_error,
    })
}

fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "search",
            "description": "Search Hausteich and return its ranked hits.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "filters": {
                        "type": "object",
                        "properties": {
                            "sources": one_or_many_schema(),
                            "kinds": one_or_many_schema(),
                            "author": one_or_many_schema(),
                            "after": {"type": "string"},
                            "before": {"type": "string"},
                            "container": one_or_many_schema()
                        }
                    },
                    "limit": {"type": "integer", "minimum": 1}
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "get_item",
            "description": "Return the stored text and all fields of one Hausteich item.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source": {"type": "string"},
                    "id": {"type": "string"}
                },
                "required": ["source", "id"]
            }
        }),
        json!({
            "name": "get_original",
            "description": "Return the original of one Hausteich item as base64 plus metadata, or a 503/410 error.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source": {"type": "string"},
                    "id": {"type": "string"}
                },
                "required": ["source", "id"]
            }
        }),
    ]
}

fn one_or_many_schema() -> Value {
    json!({
        "oneOf": [
            {"type": "string"},
            {"type": "array", "items": {"type": "string"}}
        ]
    })
}

fn success_response(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message}
    })
}
