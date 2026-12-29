use cgrx_code_mode::{CodeModeSession, DispatcherConfig, ToolDispatcher, ToolError, ToolOutcome};
use cgrx_mcp::Toolset;
use serde_json::{Value, json};

struct Dispatcher(DispatcherConfig, Vec<Value>);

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
        assert_eq!(name, "get_architecture");
        let imports = if args["repo"] == "/consumer" {
            json!([
                {"path":"main.ts","specifier":"@org/api","language":"typescript","span":{"start":0,"end":28}},
                {"path":"other.ts","specifier":"@other/api","language":"typescript","span":{"start":0,"end":30}},
                {"path":"other.py","specifier":"@org/api","language":"python","span":{"start":0,"end":20}}
            ])
        } else {
            json!([])
        };
        let partial = args["repo"] == "/incomplete";
        let root = if args["repo"] == "/alias" {
            json!("/provider")
        } else {
            args["repo"].clone()
        };
        let module_provider = if matches!(
            args["repo"].as_str(),
            Some("/provider" | "/duplicate" | "/alias")
        ) {
            json!({"status":"found","language":"typescript","specifier":"@org/api","path":"package.json"})
        } else if args["repo"] == "/invalid" {
            json!({"status":"invalid"})
        } else {
            json!({"status":"absent"})
        };
        self.1.push(args);
        Ok(ToolOutcome {
            data: json!({"repo":root,"snapshot":{"id":"fixture"},"external_imports":imports,"external_imports_more":partial,"module_provider":module_provider}),
            partial,
        })
    }
}

#[test]
fn joins_only_selected_repos_by_explicit_import_identity() {
    let config = DispatcherConfig {
        toolset: Toolset::Full,
        read_only: true,
        multi_repo: true,
        default_repo: None,
        workflow_store: None,
    };
    let mut session =
        CodeModeSession::new(config.clone(), &[json!({"name":"get_architecture"})]).unwrap();
    let mut dispatcher = Dispatcher(config, Vec::new());
    let response = session.handle_call(
        json!(1),
        "execute",
        json!({"code":r#"
          await cgrx.crossRepoGraph({
            repos: ["/provider", "/consumer", "/incomplete"],
            modules: [{repo:"/provider", language:"typescript", specifier:"@org/api"}],
            limit: 3
          })
        "#,"budget":8000}),
        &mut dispatcher,
    );
    let payload = &response.result.expect("JSON-RPC result")["structuredContent"];
    let result = &payload["result"];
    assert_eq!(
        result["edges"].as_array().map(Vec::len),
        Some(1),
        "{payload}"
    );
    let edge = &result["edges"][0];
    assert_eq!(edge["kind"], "IMPORTS");
    assert_eq!(edge["consumer_repo"], "/consumer");
    assert_eq!(edge["provider_repo"], "/provider");
    assert_eq!(edge["evidence"]["path"], "main.ts");
    assert_eq!(result["partial"], true);
    assert_eq!(result["gaps"][0]["repo"], "/incomplete");
    assert_eq!(dispatcher.1.len(), 3);
    assert!(dispatcher.1.iter().all(|args| args["limit"] == 3));

    let response = session.handle_call(
        json!(2),
        "execute",
        json!({"code":r#"
          await cgrx.crossRepoGraph({
            repos: ["/alias", "/consumer"],
            modules: [{repo:"/alias", language:"typescript", specifier:"@org/api"}]
          })
        "#,"budget":8000}),
        &mut dispatcher,
    );
    let payload = &response.result.expect("JSON-RPC result")["structuredContent"]["result"];
    assert_eq!(payload["edges"], json!([]));
    assert_eq!(payload["gaps"][0]["reason"], "repository_identity_mismatch");
}

#[test]
fn single_repo_session_does_not_expose_cross_repo_graph() {
    let config = DispatcherConfig {
        toolset: Toolset::Full,
        read_only: true,
        multi_repo: false,
        default_repo: None,
        workflow_store: None,
    };
    let mut session =
        CodeModeSession::new(config.clone(), &[json!({"name":"get_architecture"})]).unwrap();
    let mut dispatcher = Dispatcher(config, Vec::new());
    let response = session.handle_call(
        json!(1),
        "execute",
        json!({"code":"typeof cgrx.crossRepoGraph"}),
        &mut dispatcher,
    );
    assert_eq!(
        response.result.unwrap()["structuredContent"]["result"],
        "undefined"
    );
    assert!(dispatcher.1.is_empty());
}

#[test]
fn discovers_unique_package_providers_and_reports_ambiguity() {
    let config = DispatcherConfig {
        toolset: Toolset::Full,
        read_only: true,
        multi_repo: true,
        default_repo: None,
        workflow_store: None,
    };
    let mut session =
        CodeModeSession::new(config.clone(), &[json!({"name":"get_architecture"})]).unwrap();
    let mut dispatcher = Dispatcher(config, Vec::new());
    let response = session.handle_call(
        json!(1),
        "execute",
        json!({"code":r#"
          const resolve = repos => cgrx.crossRepoGraph({repos});
          [
            await resolve(["/consumer", "/provider"]),
            await resolve(["/consumer", "/provider", "/duplicate"]),
            await resolve(["/consumer", "/alias"]),
            await resolve(["/consumer", "/provider", "/invalid"]),
            await cgrx.crossRepoGraph({
              repos: ["/consumer", "/provider", "/duplicate"],
              modules: [{repo:"/duplicate", language:"typescript", specifier:"@org/api"}]
            })
          ]
        "#,"budget":8000}),
        &mut dispatcher,
    );
    let response = response.result.unwrap();
    let rows = &response["structuredContent"]["result"];
    assert_eq!(rows[0]["partial"], false, "{response}");
    assert_eq!(rows[0]["edges"].as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["edges"][0]["provider_repo"], "/provider");
    assert_eq!(rows[0]["edges"][0]["provider_binding"], "package_json");
    assert_eq!(rows[1]["edges"], json!([]));
    assert_eq!(rows[1]["partial"], true);
    assert_eq!(rows[1]["gaps"][0]["reason"], "ambiguous_provider");
    assert_eq!(rows[2]["edges"], json!([]));
    assert_eq!(rows[2]["gaps"][0]["reason"], "repository_identity_mismatch");
    assert_eq!(rows[3]["edges"].as_array().unwrap().len(), 1);
    assert_eq!(rows[3]["partial"], true);
    assert_eq!(
        rows[3]["gaps"][0]["reason"],
        "provider_metadata_unavailable"
    );
    assert_eq!(rows[4]["partial"], false);
    assert_eq!(rows[4]["edges"][0]["provider_repo"], "/duplicate");
    assert_eq!(rows[4]["edges"][0]["provider_binding"], "caller_declared");
}
