#![cfg(any(target_os = "linux", target_os = "macos"))]

use cgrx_code_mode::{CodeModeSession, DispatcherConfig, ToolDispatcher, ToolError, ToolOutcome};
use cgrx_mcp::Toolset;
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let requested = std::env::temp_dir().join(format!(
            "cgrx-native-edit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&requested).unwrap();
        let dir = Self(requested.canonicalize().unwrap());
        fs::create_dir(dir.0.join(".git")).unwrap();
        dir
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Dispatcher(DispatcherConfig);
impl ToolDispatcher for Dispatcher {
    fn config(&self) -> &DispatcherConfig {
        &self.0
    }
    fn call_underlying_tool(
        &mut self,
        name: &str,
        _: Value,
        _: bool,
    ) -> Result<ToolOutcome, ToolError> {
        assert_eq!(name, "status");
        Ok(ToolOutcome {
            data: json!({}),
            partial: false,
        })
    }
}

fn session(dir: &Fixture, read_only: bool) -> (CodeModeSession, Dispatcher) {
    let config = DispatcherConfig {
        toolset: Toolset::Full,
        read_only,
        multi_repo: true,
        default_repo: Some(dir.0.clone()),
        workflow_store: None,
    };
    (
        CodeModeSession::new(config.clone(), &[json!({"name":"status"})]).unwrap(),
        Dispatcher(config),
    )
}

fn run(
    session: &mut CodeModeSession,
    dispatcher: &mut Dispatcher,
    code: &str,
    input: Value,
) -> Value {
    let response = session.handle_call(
        json!(1),
        "execute",
        json!({"code":code,"input":input,"budget":8000}),
        dispatcher,
    );
    let payload = &response.result.expect("JSON-RPC result")["structuredContent"];
    assert!(payload.get("result").is_some(), "{payload}");
    payload["result"].clone()
}

fn replace(path: &str, source: &str, old: &str, kind: &str) -> Value {
    let start = source.find(old).unwrap();
    json!({"path":path,"operation":"replace_node","start_byte":start,"end_byte":start+old.len(),"node_kind":kind,"replacement":"42"})
}

#[test]
fn native_edit_requires_host_authorization_and_rejects_stale_contents() {
    let dir = Fixture::new();
    let source = "fn answer() -> i32 { 23 }\n";
    let path = dir.0.join("answer.rs");
    fs::write(&path, source).unwrap();
    let (mut session, mut dispatcher) = session(&dir, false);
    let command = "await cgrx.edit_preview(input)";
    let spec = replace("answer.rs", source, "23", "integer_literal");
    let preview = run(&mut session, &mut dispatcher, command, spec.clone());
    let id = preview["id"].as_str().unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    let apply = "await cgrx.edit_apply({id:input.id, confirm:input.confirm}).nothrow()";
    let mut args = json!({"id":id,"confirm":true});
    assert_eq!(
        run(&mut session, &mut dispatcher, apply, args.clone())["error"]["code"],
        "cgrx.edit_denied"
    );
    args["edit_authorization"] = json!({"action":"apply","id":id});
    args["confirm"] = json!(false);
    assert_eq!(
        run(&mut session, &mut dispatcher, apply, args.clone())["error"]["code"],
        "cgrx.edit_denied"
    );
    args["confirm"] = json!(true);
    fs::write(&path, source.replace("23", "24")).unwrap();
    assert_eq!(
        run(&mut session, &mut dispatcher, apply, args)["error"]["code"],
        "cgrx.edit_stale"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        source.replace("23", "24")
    );

    fs::write(&path, source).unwrap();
    let preview = run(&mut session, &mut dispatcher, command, spec);
    let id = preview["id"].as_str().unwrap();
    assert_eq!(
        run(
            &mut session,
            &mut dispatcher,
            apply,
            json!({"id":id,"confirm":true,"edit_authorization":{"action":"apply","id":id}})
        )["value"]["state"],
        "applied"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        source.replace("23", "42")
    );
    let rollback = "await cgrx.edit_rollback({id:input.id, confirm:true}).nothrow()";
    let args = json!({"id":id,"edit_authorization":{"action":"rollback","id":id}});
    fs::write(&path, source.replace("23", "77")).unwrap();
    assert_eq!(
        run(&mut session, &mut dispatcher, rollback, args.clone())["error"]["code"],
        "cgrx.edit_stale"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        source.replace("23", "77")
    );
    fs::write(&path, source.replace("23", "42")).unwrap();
    assert_eq!(
        run(&mut session, &mut dispatcher, rollback, args)["value"]["state"],
        "rolled_back"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
}

#[test]
fn structural_preview_supports_all_five_languages_and_keeps_paths_confined() {
    use std::os::unix::fs::symlink;
    let dir = Fixture::new();
    let external = Fixture::new();
    let (mut session, mut dispatcher) = session(&dir, true);
    let cases = [
        (
            "a.rs",
            "fn answer() -> i32 { 23 }\n",
            "23",
            "integer_literal",
            "i32",
        ),
        (
            "a.swift",
            "func answer() -> Int { 23 }\n",
            "23",
            "integer_literal",
            "Int",
        ),
        (
            "a.py",
            "def answer():\n    return 23\n",
            "23",
            "integer",
            "",
        ),
        (
            "a.go",
            "package answer\nfunc Value() int { return 23 }\n",
            "23",
            "int_literal",
            "int",
        ),
        (
            "a.tsx",
            "export function Page() { return <div className=\"title\">Hello</div>; }\n",
            "<div className=\"title\">Hello</div>",
            "jsx_element",
            "",
        ),
    ];
    for (path, source, node, kind, return_type) in cases {
        fs::write(dir.0.join(path), source).unwrap();
        let mut args = replace(path, source, node, kind);
        args["operation"] = json!("extract");
        args["name"] = json!("Extracted");
        args.as_object_mut().unwrap().remove("replacement");
        if !return_type.is_empty() {
            args["return_type"] = json!(return_type);
        }
        let out = run(
            &mut session,
            &mut dispatcher,
            "await cgrx.edit_preview(input).nothrow()",
            args,
        );
        assert_eq!(
            out["value"]["edits"].as_array().map(Vec::len),
            Some(2),
            "{path}: {out}"
        );
        assert_eq!(fs::read_to_string(dir.0.join(path)).unwrap(), source);
    }
    assert_eq!(
        run(
            &mut session,
            &mut dispatcher,
            "typeof cgrx.edit_apply",
            Value::Null
        ),
        "undefined"
    );

    let source = "def answer():\n    return 23\n";
    fs::write(external.0.join("escape.py"), source).unwrap();
    fs::hard_link(external.0.join("escape.py"), dir.0.join("hard.py")).unwrap();
    symlink(&external.0, dir.0.join("link")).unwrap();
    symlink(external.0.join("escape.py"), dir.0.join("symbol.py")).unwrap();
    fs::create_dir(dir.0.join("nested")).unwrap();
    fs::create_dir(dir.0.join("nested/.git")).unwrap();
    fs::write(dir.0.join("nested/escape.py"), source).unwrap();
    for path in [
        "../escape.py",
        "link/escape.py",
        "symbol.py",
        "hard.py",
        ".git/escape.py",
        "nested/escape.py",
    ] {
        let out = run(
            &mut session,
            &mut dispatcher,
            "await cgrx.edit_preview(input).nothrow()",
            replace(path, source, "23", "integer"),
        );
        assert_eq!(out["ok"], false, "{path}: {out}");
    }
}

#[test]
fn combined_grant_is_scoped_to_one_plan_and_can_restore_in_the_same_turn() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Fixture::new();
    let path = dir.0.join("demo.py");
    let source = "# révision\r\ndef result():\r\n    return 23\r\n";
    fs::write(&path, source).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    let (mut session, mut dispatcher) = session(&dir, false);
    let preview_code = "await cgrx.edit_preview(input).nothrow()";
    let spec = replace("demo.py", source, "23", "integer");
    let first = run(&mut session, &mut dispatcher, preview_code, spec.clone());
    let second = run(&mut session, &mut dispatcher, preview_code, spec.clone());
    let first = first["value"]["id"].as_str().unwrap();
    let second = second["value"]["id"].as_str().unwrap();
    let codes = r#"
        const applied = await cgrx.edit_apply({id:input.id,confirm:true,require_rollback:true}).nothrow();
        const rolled = await cgrx.edit_rollback({id:input.id,confirm:true}).nothrow();
        ({applied,rolled})
    "#;
    for (action, grant) in [("apply", first), ("apply-and-rollback", second)] {
        let out = run(
            &mut session,
            &mut dispatcher,
            codes,
            json!({"id":first,"edit_authorization":{"action":action,"id":grant}}),
        );
        assert_eq!(out["applied"]["error"]["code"], "cgrx.edit_denied", "{out}");
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
    }
    let out = run(
        &mut session,
        &mut dispatcher,
        codes,
        json!({"id":first,"edit_authorization":{"action":"apply-and-rollback","id":first}}),
    );
    assert_eq!(out["applied"]["value"]["state"], "applied", "{out}");
    assert_eq!(out["rolled"]["value"]["state"], "rolled_back", "{out}");
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o640
    );

    let mut invalid = spec.clone();
    invalid["replacement"] = json!("42\ndef new_function():\n    return 9");
    assert_eq!(
        run(&mut session, &mut dispatcher, preview_code, invalid)["error"]["code"],
        "cgrx.edit_invalid"
    );
    let mut extract = spec;
    extract["operation"] = json!("extract");
    extract["name"] = json!("extracted");
    extract.as_object_mut().unwrap().remove("replacement");
    let result = run(&mut session, &mut dispatcher, preview_code, extract);
    assert_eq!(
        result["value"]["edits"][0]["start_byte"],
        source.find("def result").unwrap(),
        "{result}"
    );
    assert_eq!(
        result["value"]["edits"][0]["replacement"],
        "def extracted():\r\n    return 23\r\n\r\n"
    );
}

#[test]
fn native_edits_stay_in_the_host_bound_worktree() {
    let dir = Fixture::new();
    let other = Fixture::new();
    let source = "def value():\n    return 23\n";
    fs::write(dir.0.join("demo.py"), source).unwrap();
    fs::write(other.0.join("demo.py"), source).unwrap();
    let spec = replace("demo.py", source, "23", "integer");
    let (mut multi, mut dispatcher) = session(&dir, false);
    let mut args = spec.clone();
    args["repo"] = json!(other.0);
    let out = run(
        &mut multi,
        &mut dispatcher,
        "await cgrx.edit_preview(input).nothrow()",
        args,
    );
    assert_eq!(out["error"]["code"], "cgrx.edit_denied", "{out}");

    dispatcher.0.multi_repo = false;
    let mut single =
        CodeModeSession::new(dispatcher.0.clone(), &[json!({"name":"status"})]).unwrap();
    let ret = single.handle_call(
        json!(1),
        "execute",
        json!({"repo":other.0,"code":"await cgrx.edit_preview(input).nothrow()", "input":spec}),
        &mut dispatcher,
    );
    assert_eq!(
        ret.result.unwrap()["structuredContent"]["result"]["error"]["code"],
        "cgrx.edit_denied"
    );
    let ret = single.handle_call(
        json!(1),
        "execute",
        json!({"repo":dir.0,"code":"await cgrx.edit_preview(input)", "input":spec}),
        &mut dispatcher,
    );
    assert_eq!(
        ret.result.unwrap()["structuredContent"]["result"]["state"],
        "previewed"
    );
}

#[test]
fn static_jsx_extraction_applies_a_component_and_rejects_captures() {
    let dir = Fixture::new();
    let path = dir.0.join("page.tsx");
    let (mut session, mut dispatcher) = session(&dir, false);
    let original = "export function Page() { return <div><span>Hello</span></div>; }\n";
    let captured = "export function Page({ value }) { return <div>{value}</div>; }\n";
    for (source, selection) in [
        (captured, "<div>{value}</div>"),
        (original, "<div><span>Hello</span></div>"),
    ] {
        fs::write(&path, source).unwrap();
        let at = source.find(selection).unwrap();
        let out = run(
            &mut session,
            &mut dispatcher,
            "await cgrx.edit_preview(input).nothrow()",
            json!({"path":"page.tsx","operation":"extract","name":"Message","node_kind":"jsx_element","start_byte":at,"end_byte":at+selection.len()}),
        );
        if source == captured {
            assert_eq!(out["error"]["code"], "cgrx.edit_invalid", "{out}");
            continue;
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        let id = out["value"]["id"].as_str().unwrap();
        let ret = run(
            &mut session,
            &mut dispatcher,
            "await cgrx.edit_apply({id:input.edit_authorization.id,confirm:true})",
            json!({"edit_authorization":{"action":"apply","id":id}}),
        );
        assert_eq!(ret["state"], "applied");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!(
                "{}\n\nfunction Message() {{ return ({selection}); }}\n",
                original.replace(selection, "<Message />")
            )
        );
    }
}
