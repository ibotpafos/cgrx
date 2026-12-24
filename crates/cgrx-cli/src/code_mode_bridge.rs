//! Shared adapter connecting `cgrx-code-mode` to single-repo `Server`,
//! multi-repo `Router`, and shared `daemon` client connections.

use cgrx_code_mode::{CodeModeSession, ToolDispatcher, ToolError, ToolOutcome};
use cgrx_mcp::{JsonRpcRequest, JsonRpcResponse};
use serde_json::{Value, json};

/// Parse a classic JSON-RPC `tools/call` response frame into a Code Mode outcome.
pub(crate) fn parse_classic_tool_response(raw_frame: &str) -> Result<ToolOutcome, ToolError> {
    let response: Value = serde_json::from_str(raw_frame).map_err(|e| ToolError {
        code: "cgrx.invalid_response".to_owned(),
        message: format!("failed to parse backend JSON-RPC response: {e}"),
        data: None,
    })?;

    if let Some(err) = response.get("error") {
        let code = err
            .pointer("/data/code")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                err.get("code")
                    .and_then(Value::as_i64)
                    .map_or_else(|| "cgrx.rpc_error".to_owned(), |c| format!("rpc.{c}"))
            });
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("tool call failed")
            .to_owned();
        let data = err.get("data").cloned();
        return Err(ToolError {
            code,
            message,
            data,
        });
    }

    let Some(result) = response.get("result") else {
        return Err(ToolError {
            code: "cgrx.empty_response".to_owned(),
            message: "backend returned neither result nor error".to_owned(),
            data: None,
        });
    };

    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let message = result
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or("tool returned error")
            .to_owned();
        return Err(ToolError {
            code: "cgrx.tool_failed".to_owned(),
            message,
            data: result.get("structuredContent").cloned(),
        });
    }

    if let Some(structured) = result.get("structuredContent") {
        return Ok(ToolOutcome {
            data: structured.clone(),
            partial: false,
        });
    }

    if let Some(text) = result.pointer("/content/0/text").and_then(Value::as_str) {
        let parsed =
            serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.to_owned()));
        return Ok(ToolOutcome {
            data: parsed,
            partial: false,
        });
    }

    Ok(ToolOutcome {
        data: result.clone(),
        partial: false,
    })
}

/// Dispatch one incoming MCP JSON-RPC line in Code Mode.
///
/// Intercepts `tools/list` and `tools/call` for the Code Mode session; forwards
/// handshake, notifications, `ping`, and custom daemon methods to `fallback`.
pub(crate) fn dispatch_code_mode_line<D: ToolDispatcher>(
    line: &str,
    session: &mut CodeModeSession,
    dispatcher: &mut D,
    fallback: impl FnOnce(&mut D, &str) -> String,
) -> String {
    let Ok(request) = serde_json::from_str::<JsonRpcRequest>(line) else {
        return fallback(dispatcher, line);
    };
    if request.id.is_none() || request.jsonrpc != "2.0" {
        return fallback(dispatcher, line);
    }
    let id = request.id.unwrap();
    match request.method.as_str() {
        "tools/list" => serde_json::to_string(&JsonRpcResponse::success(
            id,
            json!({ "tools": session.advertised_tools() }),
        ))
        .expect("tools/list response"),
        "tools/call" => {
            let name = request.params["name"].as_str().unwrap_or("");
            let arguments = request
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let response = session.handle_call(id, name, arguments, dispatcher);
            serde_json::to_string(&response).expect("tools/call response")
        }
        _ => fallback(dispatcher, line),
    }
}
