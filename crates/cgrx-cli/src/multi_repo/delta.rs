//! Client-carried receipts only affect presentation after normal dispatch.
use serde_json::{Map, Value, json};

pub(super) struct Projection {
    scope: String,
    previous: Value,
    field_mode: bool,
}

fn digest(value: &Value) -> String {
    blake3::hash(value.to_string().as_bytes())
        .to_hex()
        .to_string()
}

pub(super) fn take(params: &mut Value) -> Option<Projection> {
    let meta = params.get_mut("_meta")?.as_object_mut()?;
    let option = meta.remove("cgrx/delta")?;
    if meta.is_empty() {
        params.as_object_mut()?.remove("_meta");
    }
    let scope = option["scope"].as_str()?;
    let args = &params["arguments"];
    let name = params["name"].as_str()?;
    if scope.is_empty()
        || scope.len() > 128
        || args["repo"].as_str()?.is_empty()
        || name.starts_with("memory_")
        || matches!(
            name,
            "run_task"
                | "verify_change"
                | "validate_change"
                | "self_healing"
                | "context_delta"
                | "workspace_delta"
        )
        || args["run"] == true
        || args["remember"] == true
    {
        return None;
    }
    Some(Projection {
        scope: digest(&json!([scope, name, args])),
        previous: option["previous"].clone(),
        field_mode: option["fields"] == true,
    })
}

impl Projection {
    pub(super) fn apply(self, reply: &mut Value) {
        let Some(result) = reply.get_mut("result") else {
            return;
        };
        if result["isError"] == true {
            return;
        }
        let Some(data) = result["structuredContent"].as_object() else {
            return;
        };
        if data.contains_key("error")
            || data
                .get("errors")
                .is_some_and(|errors| !errors.as_array().is_some_and(Vec::is_empty))
            || result["content"]
                .as_array()
                .is_none_or(|items| items.len() != 1)
            || result["content"][0]["type"] != "text"
        {
            return;
        }
        let fields: Map<_, _> = data
            .iter()
            .map(|(key, value)| (key.clone(), Value::String(digest(value))))
            .collect();
        let receipt = if self.field_mode {
            json!({"scope":self.scope,"fields":fields})
        } else {
            Value::String(digest(&json!([self.scope, fields])))
        };
        let mut output = json!({"full":data,"receipt":receipt});
        let old = if self.field_mode && self.previous["scope"] == self.scope {
            self.previous["fields"].as_object()
        } else if !self.field_mode && self.previous == receipt {
            Some(&fields)
        } else {
            None
        };
        if let Some(old) = old {
            let changed: Map<_, _> = data
                .iter()
                .filter(|(key, _)| {
                    old.get(*key) != fields.get(*key)
                        || matches!(
                            key.as_str(),
                            "partial"
                                | "truncated"
                                | "more"
                                | "page"
                                | "errors"
                                | "gaps"
                                | "coverage"
                                | "coverage_gap_count"
                                | "status"
                                | "freshness"
                                | "check_exit"
                                | "diagnostics"
                        )
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            let removed: Vec<_> = old
                .keys()
                .filter(|key| !fields.contains_key(*key))
                .collect();
            let delta = json!({"changed":changed,"removed":removed,"receipt":receipt});
            if delta.to_string().len() < output.to_string().len() {
                output = delta;
            }
        }
        result["content"][0]["text"] = Value::String(output.to_string());
        result["structuredContent"] = output;
    }
}
