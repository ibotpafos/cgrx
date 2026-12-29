# Local code assistance

Use Python 3.9+ on macOS or Linux. Query only trusted workspaces. Language servers
can run build tools and project configuration with your permissions.

```sh
cgrx lsp Sources/Engine.swift --query symbols --limit 8
cgrx lsp src/lib.rs --query definition --line 42 --column 7
cgrx lsp main.go --query references
cgrx lsp app.py --query hover
```

The root defaults to the current directory. Use `--root DIR` to change it.
Inputs must resolve inside it and be at most 2 MiB. Line and UTF-16 column are
one-based. Other queries include `implementation`. The client starts a fresh
stdio server with a 20 second deadline. It selects sourcekit-lsp, rust-analyzer,
gopls, pyright-langserver or clangd (.cpp, .c). Set `CGRX_LSP_SERVER` to a
trusted executable path to override it. The limit applies to top-level items.
An empty answer is inconclusive while a server is indexing. No tool is installed.

For repeated symbol queries on linked worktrees use
`cgrx lsp main.swift --root . --cache-symbols --dependency Package.swift`.
Use the Git root and repeat `--dependency` for relevant configuration files.
The CLI uses the private research cache with the current commit, relative
source path, source contents, dependency digests, server path, file metadata
and result limit. A complete nonempty document-symbol response up to 16 KiB
without worktree URIs can be shared. Responses report `stored`, `hit` or
`bypass`. Omit this flag when environment settings or other files affect the
answer and cannot be captured. Live server sessions stay isolated.

```sh
cgrx local diagnose --model /absolute/path/to/local-model < build.log
```

Use a trusted MLX language model directory with config.json and safetensors,
and mlx_lm installed in the selected Python environment. Isolated Python ignores
user site packages and PYTHONPATH. Missing prerequisites return `unavailable`.
The other actions are `review`, `classify`, `test` and `summarize`. Supply 1–12000
characters on stdin. The command enables offline mode, generates up to 256 tokens
and marks observations unverified. It never applies a suggestion or installs weights.

Use `cgrx local route --purpose review < diff.txt` for a routing suggestion without
inference. `cgrx local auto --purpose review --model /trusted/model < diff.txt`
also runs offline generation when selected. The heuristic recommends Astra
for inputs over 8000 characters or selected critical terms in English and
Russian. Otherwise it prefers a configured MLX model and falls back to a
Sol recommendation. Runtime detection checks package and file presence.
It cannot guarantee that weights fit in memory. No remote request is sent.
Treat generated tests as drafts and review them before execution.
