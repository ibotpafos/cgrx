use cgrx_code_mode::{CodeModeSession, DispatcherConfig, ToolDispatcher, ToolError, ToolOutcome};
use cgrx_mcp::Toolset;
use serde_json::{Value, json};

const ROOT: &str = "function root(input: string) { const alias = input; return pass(alias); }";
const PASS: &str = "function pass(value: string) { return value; }";

struct Dispatcher {
    config: DispatcherConfig,
    compact: bool,
    site_shift: usize,
    stale: bool,
    root_source: &'static str,
    pass_source: &'static str,
}

impl ToolDispatcher for Dispatcher {
    fn config(&self) -> &DispatcherConfig {
        &self.config
    }

    fn call_underlying_tool(
        &mut self,
        name: &str,
        args: Value,
        _: bool,
    ) -> Result<ToolOutcome, ToolError> {
        let start = self.root_source.find("pass(alias)").unwrap() + self.site_shift;
        let root = json!({"symbol":"root","symbol_ref":"root-ref","path":"main.ts"});
        let pass = json!({"symbol":"pass","symbol_ref":"pass-ref","path":"main.ts"});
        let mut data = match name {
            "trace_path" => {
                assert_eq!(args["evidence"], "static");
                json!({"root":root,"nodes":[pass],"truncated":false,"coverage_gap_count":0})
            }
            "get_code_snippet" => {
                let (mut symbol, source) = match args["symbol_ref"].as_str() {
                    Some("root-ref") => (root, self.root_source),
                    Some("pass-ref") => (pass, self.pass_source),
                    _ => panic!("missing symbol reference"),
                };
                symbol["source"] = json!(source);
                let offset = if source == self.root_source {
                    0
                } else {
                    self.root_source.len() + 1
                };
                symbol["body_span"] = json!({"start":offset,"end":offset+source.len()});
                symbol["provenance"] = json!("SYNTAX");
                symbol
            }
            "find_usages" => {
                assert_eq!(args["symbol_ref"], "pass-ref");
                json!({"target":pass,"usages":[{
                    "source":root,"via":pass,"relation":"CALLS",
                    "site":{"path":"main.ts","span":{"start":start,"end":start+"pass(alias)".len()}}
                }],"truncated":false,"coverage_gap_count":0})
            }
            _ => panic!("unexpected tool {name}"),
        };
        data["snapshot"] = if name == "find_usages" && self.stale {
            json!({"id":"stale"})
        } else {
            json!({"id":"fixture"})
        };
        if self.compact {
            let at = data["snapshot"].take();
            data = match name {
                "trace_path" => json!({
                    "root":data["root"], "at":at, "paths":["main.ts"],
                    "cols":["symbol","path_id","symbol_ref"], "rows":[["pass",0,"pass-ref"]]
                }),
                "find_usages" => json!({
                    "target":data["target"], "at":at, "paths":["main.ts"],
                    "cols":["source_ref","path_id","via_ref","relation","site_start","site_end"],
                    "rows":[["root-ref",0,"pass-ref","CALLS",start,start+"pass(alias)".len()]]
                }),
                "get_code_snippet" => {
                    let object = data.as_object_mut().unwrap();
                    object.remove("snapshot");
                    object.remove("provenance");
                    data["at"] = at;
                    data
                }
                _ => unreachable!(),
            };
        }
        Ok(ToolOutcome {
            data,
            partial: false,
        })
    }
}

fn run(site_shift: usize, stale: bool) -> Value {
    run_sources(ROOT, PASS, site_shift, stale)
}

fn run_sources(
    root_source: &'static str,
    pass_source: &'static str,
    site_shift: usize,
    stale: bool,
) -> Value {
    let full = run_profile(root_source, pass_source, site_shift, stale, false);
    let compact = run_profile(root_source, pass_source, site_shift, stale, true);
    assert_eq!(full, compact);
    full
}

fn run_profile(
    root_source: &'static str,
    pass_source: &'static str,
    site_shift: usize,
    stale: bool,
    compact: bool,
) -> Value {
    let config = DispatcherConfig {
        toolset: Toolset::Full,
        read_only: true,
        multi_repo: false,
        default_repo: None,
        workflow_store: None,
    };
    let tools = ["trace_path", "find_usages", "get_code_snippet"].map(|name| json!({"name":name}));
    let mut session = CodeModeSession::new(config.clone(), &tools).unwrap();
    let mut dispatcher = Dispatcher {
        config,
        compact,
        site_shift,
        stale,
        root_source,
        pass_source,
    };
    let response = session.handle_call(
        json!(1),
        "execute",
        json!({"code":"await cgrx.dataFlow({symbol:'root', path:'main.ts'})","budget":8000}),
        &mut dispatcher,
    );
    let payload = &response.result.expect("JSON-RPC result")["structuredContent"];
    assert!(payload["result"]["proven"].is_array(), "{payload}");
    payload["result"].clone()
}

#[test]
fn follows_argument_and_return_through_const_alias() {
    let result = run(0, false);
    assert_eq!(result["unknown"], json!([]));
    let proven = result["proven"].as_array().unwrap();
    assert!(proven.iter().any(|edge| edge["kind"] == "argument"
        && edge["origin"]["parameter"] == "input"
        && edge["parameter"] == "value"));
    assert!(proven.iter().any(|edge| edge["kind"] == "return"
        && edge["function"]["symbol"] == "root"
        && edge["origin"]["parameter"] == "input"));
}

#[test]
fn mismatched_call_site_cannot_prove_flow() {
    let result = run(1, false);
    assert_eq!(result["proven"], json!([]));
    assert_eq!(result["unknown"][0]["reason"], "unresolved_call");
}

#[test]
fn different_snapshot_cannot_prove_flow() {
    let result = run(0, true);
    assert_eq!(result["proven"], json!([]));
    assert_eq!(
        result["unknown"][0]["reason"],
        "call_site_evidence_unavailable"
    );
}

#[test]
fn async_branches_and_loop_preserve_proven_argument_without_inferring_opaque_return() {
    let result = run_sources(
        "export async function root(input: string) { const alias = input; while (alias) { if (input) return await pass(alias); } return input; }",
        "async function pass(value: string) { try { return value; } finally { sideEffect(); } }",
        0,
        false,
    );
    let proven = result["proven"].as_array().unwrap();
    assert!(
        proven.iter().any(|edge| edge["kind"] == "argument"
            && edge["origin"]["parameter"] == "input"
            && edge["parameter"] == "value"),
        "{result}"
    );
    assert_eq!(
        proven
            .iter()
            .filter(|edge| edge["kind"] == "return")
            .count(),
        1,
        "{result}"
    );
    assert!(
        result["unknown"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| gap["reason"] == "unsupported_statement"),
        "{result}"
    );
}

#[test]
fn same_origin_from_both_branches_flows_back_through_await() {
    let result = run_sources(
        "async function root(input: string) { const alias = input; return await pass(alias); }",
        "async function pass(value: string) { if (value) { return value; } else { return value; } }",
        0,
        false,
    );
    assert_eq!(result["unknown"], json!([]), "{result}");
    assert!(
        result["proven"]
            .as_array()
            .unwrap()
            .iter()
            .any(|edge| edge["kind"] == "return" && edge["function"]["symbol"] == "root"),
        "{result}"
    );
}

#[test]
fn divergent_returns_do_not_flow_back_to_the_caller() {
    let result = run_sources(
        "async function root(input: string) { const alias = input; return pass(alias); }",
        "async function pass(value: string) { if (value) return value; return null; }",
        0,
        false,
    );
    assert!(
        result["proven"]
            .as_array()
            .unwrap()
            .iter()
            .all(|edge| edge["kind"] != "return" || edge["function"]["symbol"] != "root"),
        "{result}"
    );
    assert!(
        result["unknown"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| gap["reason"] == "divergent_returns"),
        "{result}"
    );
}

#[test]
fn mutation_in_a_loop_blocks_proof_in_and_after_the_loop() {
    let result = run_sources(
        "function root(input: string) { const alias = input; while (input) { pass(alias); input = ''; } return input; }",
        PASS,
        0,
        false,
    );
    assert_eq!(result["proven"], json!([]), "{result}");
    assert_eq!(
        result["unknown"][0]["reason"], "unsupported_statement",
        "{result}"
    );
}

#[test]
fn literal_false_branch_is_unreachable() {
    let result = run_sources(
        "async function root(input: string) { const alias = input; if (false) return await pass(alias); return input; }",
        PASS,
        0,
        false,
    );
    let proven = result["proven"].as_array().unwrap();
    assert_eq!(proven.len(), 1, "{result}");
    assert_eq!(proven[0]["kind"], "return", "{result}");
    assert_eq!(result["unknown"], json!([]), "{result}");
}
