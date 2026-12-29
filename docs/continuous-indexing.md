# Continuous indexing and worktree caching

When the daemon refreshes an edited Rust file, it parses the current file to
locate declarations, imports and references. A declaration with the same name,
declaration text and body reuses its stored text and structural fingerprint
from the previous graph. Moved declarations get current ranges and identities.
References and resolution evidence use the current graph inputs.

For a Rust body edit, refresh can also reuse the graph topology when the
file facts, ordered document identities, spans and resolution inputs agree
and no unresolved dynamic calls or parse errors prevent reuse. It refreshes
the evidence hashes for the new snapshot. A rename or an offset change takes
the full resolution path. This optimization still parses the edited file.

Linked worktrees share a cache under their Git common directory. A Git tree
identifies the whole native base graph. On another tree, unchanged paths reuse
cached extraction facts keyed by repository-relative path and committed
content. New and changed inputs contribute new facts, and deleted paths drop
out. The branch graph resolves dependencies again against its own tree, so
a cached caller cannot retain an edge to a deleted target. Live overlays are
worktree-local. Managed base graphs are published after checking Git inputs.

SCIP graphs can be reused for identical compiler input and Git trees within
one worktree. The key includes the resolver revision and canonical worktree
root. SourceKit compiler evidence continues to use its validated worktree
inventory. The shared cache contains committed native graph data. Raw compiler
artifacts and editor or language-server sessions stay with their producers.

Cache entries have independent checksums and can be rebuilt after corruption
or eviction. Git replacement refs and custom Git providers bypass the shared
cache. `CGRX_SHARED_CACHE_MIB` controls the size budget for each cache and
defaults to 1024 MiB. The [daemon guide](daemon.md) describes background
admission and the pressure signals.
