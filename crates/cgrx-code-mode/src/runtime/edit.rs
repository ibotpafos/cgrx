//! Bounded structural plans and native, session-scoped file transactions.

mod files;
mod structural;

use crate::{ToolDispatcher, ToolError, ToolOutcome};
use files::{Stamp, Worktree};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

const MAX_PLANS: usize = 16;
type Result<T> = std::result::Result<T, EditError>;

struct EditError(&'static str, String);

impl EditError {
    fn invalid(message: impl Into<String>) -> Self {
        Self("cgrx.edit_invalid", message.into())
    }
    fn denied(message: impl Into<String>) -> Self {
        Self("cgrx.edit_denied", message.into())
    }
    fn stale(message: impl Into<String>) -> Self {
        Self("cgrx.edit_stale", message.into())
    }
    fn recovery(message: impl Into<String>) -> Self {
        Self("cgrx.edit_recovery", message.into())
    }
    fn io(error: impl std::fmt::Display) -> Self {
        Self("cgrx.edit_io", error.to_string())
    }
    fn into_stale(self) -> Self {
        Self::stale(self.1)
    }
}

impl From<EditError> for ToolError {
    fn from(error: EditError) -> Self {
        Self {
            code: error.0.to_owned(),
            message: error.1,
            data: None,
        }
    }
}

fn random_id() -> Result<String> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(EditError::io)?;
    Ok(format!("{:032x}", u128::from_be_bytes(random)))
}

fn hash(source: &str) -> String {
    format!("{:x}", Sha256::digest(source.as_bytes()))
}

#[derive(Default)]
pub(super) struct EditSession {
    plans: VecDeque<Plan>,
}

struct Plan {
    id: String,
    root: PathBuf,
    root_stamp: Stamp,
    path: String,
    parent_stamp: Stamp,
    file_stamp: Stamp,
    before: String,
    after: String,
    state: State,
}

#[derive(PartialEq, Eq)]
enum State {
    Previewed,
    Applied,
    RolledBack,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    id: String,
    confirm: bool,
    #[serde(default)]
    require_rollback: bool,
}

pub(super) fn is_edit(method: &str) -> bool {
    matches!(method, "edit_preview" | "edit_apply" | "edit_rollback")
}

impl EditSession {
    pub fn call(
        &mut self,
        method: &str,
        mut args: Value,
        host_input: &Value,
        active_repo: Option<&str>,
        dispatcher: &mut dyn ToolDispatcher,
    ) -> std::result::Result<ToolOutcome, ToolError> {
        let config = dispatcher.config();
        let is_preview = method == "edit_preview";
        if !is_preview && config.read_only {
            return Err(EditError::denied("writes are disabled in read-only mode").into());
        }
        let root = if config.multi_repo {
            active_repo.map(Path::new)
        } else {
            config.default_repo.as_deref()
        }
        .ok_or_else(|| EditError::denied("an explicit live worktree binding is required"))?;
        let guest_repo = args
            .as_object_mut()
            .and_then(|object| object.remove("repo"));
        if active_repo.is_some_and(|active| Path::new(active) != root)
            || guest_repo
                .as_ref()
                .is_some_and(|repo| repo.as_str().map(Path::new) != Some(root))
        {
            return Err(
                EditError::denied("edit repository must match the host worktree binding").into(),
            );
        }
        let canonical = root.canonicalize().map_err(EditError::io)?;
        if !root.is_absolute() || canonical != root {
            return Err(EditError::denied(
                "edit repository must be a canonical absolute worktree root",
            )
            .into());
        }

        let data = if is_preview {
            let request = serde_json::from_value(args)
                .map_err(|error| EditError::invalid(error.to_string()))?;
            if config.multi_repo {
                // The normal router verifies that the chosen path is a usable Git worktree root.
                dispatcher.call_underlying_tool(
                    "status",
                    json!({"repo":canonical,"brief":true}),
                    false,
                )?;
            }
            self.preview(canonical, request)?
        } else {
            let commit = serde_json::from_value(args)
                .map_err(|error| EditError::invalid(error.to_string()))?;
            self.commit(
                &canonical,
                method == "edit_rollback",
                commit,
                &host_input["edit_authorization"],
            )?
        };
        Ok(ToolOutcome {
            data,
            partial: false,
        })
    }

    fn preview(&mut self, root: PathBuf, request: structural::Request) -> Result<Value> {
        let worktree = Worktree::open(&root)?;
        let (before, file_stamp, parent_stamp) = worktree.read(&request.path)?;
        let (changes, after) = structural::plan(&request, &before)?;
        if after.len() > files::MAX_SOURCE_BYTES {
            return Err(EditError::invalid("proposed source exceeds 256 KiB"));
        }
        let id = random_id()?;
        let response = json!({"id":id,"path":request.path,"state":"previewed","validation":"syntax_only","source_hash":hash(&before),"result_hash":hash(&after),"edits":changes});
        if self.plans.len() == MAX_PLANS {
            let oldest = self
                .plans
                .iter()
                .position(|plan| plan.state != State::Applied)
                .ok_or_else(|| {
                    EditError::denied("all native edit slots hold active rollback receipts")
                })?;
            self.plans.remove(oldest);
        }
        self.plans.push_back(Plan {
            id,
            root,
            root_stamp: worktree.stamp,
            path: request.path,
            parent_stamp,
            file_stamp,
            before,
            after,
            state: State::Previewed,
        });
        Ok(response)
    }

    fn commit(
        &mut self,
        root: &Path,
        rollback: bool,
        commit: Commit,
        auth: &Value,
    ) -> Result<Value> {
        let action = if rollback { "rollback" } else { "apply" };
        let grant = auth["action"].as_str();
        let authorized = grant == Some("apply-and-rollback")
            || (grant == Some(action) && !commit.require_rollback);
        if !commit.confirm || !authorized || auth["id"].as_str() != Some(&commit.id) {
            return Err(EditError::denied(
                "confirm:true and matching execute.input.edit_authorization are required",
            ));
        }
        let plan = self
            .plans
            .iter_mut()
            .find(|plan| plan.id == commit.id && plan.root == root)
            .ok_or_else(|| EditError::denied("unknown edit ID for this worktree and session"))?;
        let (from, to, previous, next, label) = if rollback {
            (
                &plan.after,
                &plan.before,
                State::Applied,
                State::RolledBack,
                "rolled_back",
            )
        } else {
            (
                &plan.before,
                &plan.after,
                State::Previewed,
                State::Applied,
                "applied",
            )
        };
        if plan.state != previous {
            return Err(EditError::denied("edit state does not allow this action"));
        }
        let worktree = Worktree::open(root).map_err(EditError::into_stale)?;
        if worktree.stamp != plan.root_stamp {
            return Err(EditError::stale("worktree identity changed since preview"));
        }
        let (stamp, warning) =
            worktree.exchange(&plan.path, plan.parent_stamp, plan.file_stamp, from, to)?;
        plan.file_stamp = stamp;
        plan.state = next;
        let mut response =
            json!({"id":plan.id,"path":plan.path,"state":label,"source_hash":hash(to)});
        if let Some(warning) = warning {
            response["warning"] = json!(warning);
        }
        Ok(response)
    }
}
