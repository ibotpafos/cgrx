use cgrx_code_mode::{CodeModeSession, DispatcherConfig, ToolDispatcher, ToolError, ToolOutcome};
use cgrx_mcp::Toolset;
use serde_json::{Value, json};

struct Dispatcher(DispatcherConfig);

impl ToolDispatcher for Dispatcher {
    fn config(&self) -> &DispatcherConfig {
        &self.0
    }

    fn call_underlying_tool(
        &mut self,
        name: &str,
        args: Value,
        _: bool,
    ) -> Result<ToolOutcome, ToolError> {
        assert_eq!(args["repo"], "/fixture");
        assert_eq!(args["task"], "fix playback");
        let data = match name {
            "prepare_task_context" => {
                assert_eq!(args["include_memory"], true);
                json!({
                    "snapshot":{"id":"fixture"}, "memory_status":"ok",
                    "definitions":[{"symbol":"play","source":"function play() {}"}],
                    "callers":[{"definition":0,"symbol":"start"}]
                })
            }
            "find_implementation_examples" => {
                assert_eq!(args["include_memory"], false);
                json!({"snapshot":{"id":"fixture"},"definitions":[{"symbol":"preview"}]})
            }
            other => panic!("unexpected method: {other}"),
        };
        Ok(ToolOutcome {
            data,
            partial: false,
        })
    }
}

#[test]
fn solve_routes_read_only_calls_and_exposes_runtime_help() {
    let config = DispatcherConfig {
        toolset: Toolset::Full,
        read_only: true,
        multi_repo: true,
        default_repo: None,
        workflow_store: None,
    };
    let tools = ["prepare_task_context", "find_implementation_examples"].map(|name| {
        json!({
            "name":name,
            "inputSchema":{"type":"object","properties":{"repo":{"type":"string"}}},
        })
    });
    let mut session = CodeModeSession::new(config.clone(), &tools).unwrap();
    let response = session.handle_call(
        json!(1),
        "execute",
        json!({"code":r#"
          const scoped = cgrx.at("/fixture");
          const brief = await scoped.solve({task:"fix playback",budget:512});
          ({brief, method:scoped.describe("solve").method, help:scoped.help("solve").methods[0].method})
        "#,"budget":2000}),
        &mut Dispatcher(config),
    );
    let payload = &response.result.expect("JSON-RPC result")["structuredContent"];
    assert_eq!(payload["calls"], 2, "{payload}");
    let result = &payload["result"];
    assert_eq!(result["method"], "cgrx.solve", "{payload}");
    assert_eq!(result["help"], "cgrx.solve", "{payload}");
    assert_eq!(
        result["brief"]["consumers"][0]["symbol"], "start",
        "{payload}"
    );
    assert_eq!(
        result["brief"]["similar_implementations"][0]["symbol"], "preview",
        "{payload}"
    );
    assert_eq!(result["brief"]["partial"], false, "{payload}");
}
