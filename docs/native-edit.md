# Native structural edits

Native Code Mode exposes `cgrx.edit_preview`, `cgrx.edit_apply`, and `cgrx.edit_rollback` on macOS and Linux. Use `search` with `native edit` or `describe` with a method name to discover the methods. Read-only clients can preview. A multi-repository or daemon session uses the canonical Git worktree root supplied to MCP `execute`. A single-repository session uses its configured live worktree root.

## Preview a replacement

This example assumes `demo.py` contains `def value():\n    return 23\n`. Pass these arguments to the MCP `execute` tool, substituting your canonical worktree path.

```json
{
  "repo": "/absolute/worktree",
  "code": "await cgrx.edit_preview(input)",
  "input": {
    "path": "demo.py",
    "operation": "replace_node",
    "start_byte": 24,
    "end_byte": 26,
    "node_kind": "integer",
    "replacement": "42"
  }
}
```

Offsets are zero-based UTF-8 bytes with an exclusive end. The range and `node_kind` must identify a complete named syntax node. The replacement must parse as one node of the same kind at that range. The whole source and result must parse.

Preview returns a session-local `id`, `state: "previewed"`, `path`, `source_hash` and `result_hash` (SHA-256), `validation: "syntax_only"`, and `edits`. Each edit has `start_byte`, `end_byte`, and `replacement`. Offsets refer to the original source. To render a preview yourself, apply the edits in descending offset order.

## Extract a helper or component

Use `operation: "extract"`, the same path and node coordinates, and a fresh ASCII `name`. Leave out `replacement`. Supported extensions are `.rs`, `.swift`, `.py`, `.go`, `.ts`, and `.tsx`.

Numeric and boolean literal extraction introduces a zero-argument helper and replaces the selected node with a call. Rust, Swift, and Go require a simple, explicit `return_type`, such as `i32`, `Int`, or `int`. Python extraction requires a function body expression. TSX also supports extracting static intrinsic JSX into a component with an uppercase name. Literal attributes and nested intrinsic tags are supported. Captures, spreads, `key`, `ref`, and custom components require manual refactoring.

Tree-sitter checks syntax. Validate types, behavior, and framework constraints with the project's checks before retaining a change.

## Apply and roll back

Review the preview, then make a new MCP `execute` call. Supply its ID in `input.edit_authorization`, along with the action. The script must also send `confirm: true`.

```json
{
  "repo": "/absolute/worktree",
  "code": "await cgrx.edit_apply({ id: input.edit_authorization.id, confirm: true })",
  "input": {
    "edit_authorization": { "action": "apply", "id": "ID_FROM_PREVIEW" }
  }
}
```

A successful apply returns `{id, path, state: "applied", source_hash}`. To restore the original bytes, call `cgrx.edit_rollback({ id, confirm: true })` with action `rollback` in the execute input. It returns `state: "rolled_back"` and the restored source hash. The ID is bound to the same Code Mode session and worktree.

For a verification workflow, action `apply-and-rollback` grants both operations on that ID. Pass `require_rollback: true` to `edit_apply` to require this combined grant before publishing. Both operations still require `confirm: true`.

Apply and rollback compare the current file identity and contents with the expected version before publication. Review and re-preview after `cgrx.edit_stale`. Inspect the recovery filename returned in `cgrx.edit_recovery` before retrying. A success with `warning` means publication completed and temporary-file cleanup or directory sync needs attention.

## Transaction scope

Each transaction edits one existing UTF-8 file up to 256 KiB. Paths are relative to the worktree and cannot traverse symlinks, hidden paths, or nested worktrees. Files with multiple hard links, special modes, ACLs, or extended attributes that the edit cannot safely preserve are rejected. The engine stages a sibling file and uses the filesystem's atomic exchange operation. Ordinary Unix permission bits and ownership are preserved.

The session holds up to 16 plans. New previews may replace the oldest preview or completed rollback receipt. Applied receipts remain available until rollback or session reset. Keep the session open through verification. Disconnecting or resetting clears the rollback receipts. The worktree lock coordinates native edit calls. Other programs can still change files concurrently, including through descriptors they opened before publication.
