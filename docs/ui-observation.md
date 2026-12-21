# Local screenshot checks

Use a separate stdio process to check PNG or JPEG files exported by your
own test runner. The standard CGRX server and Codex configuration do not
change. No desktop capture, model, voice, mouse, HTTP service or credentials
are required. The server sees all screenshots in its input directory. Use a
dedicated private directory with sanitized images and publish files by atomic
rename. Give each task a separate process.

## Prepare the optional environment

Tested on macOS ARM64 with CPython 3.13 and uv. Use a trusted Python
executable. The stage script verifies hashes of the MIT license, dependency
lock, frame helpers and MCP module from Freefall 0.3.0. It extracts the
original observation handler with an injected file source and retains the
license. This subset excludes the planner, desktop control and cloud providers.

Run from the CGRX checkout. Inspect the staged files, license and dependencies
under your local installation rules before installing. Use fresh destinations.

~~~sh
git clone --no-checkout https://github.com/walidboulanouar/freefall.git "$HOME/freefall-src"
git -C "$HOME/freefall-src" checkout --detach 67d375713405aab12cea4bc5eadab121d822af71
python3 scripts/stage_freefall.py "$HOME/freefall-src" "$HOME/freefall-stage"
~~~

~~~sh
uv venv --python 3.13 "$HOME/cgrx-ui-env"
py="$HOME/cgrx-ui-env/bin/python"
uv pip install --python "$py" --require-hashes --only-binary :all: -r "$HOME/freefall-stage/requirements.txt"
dest="$HOME/cgrx-ui-env/lib/python3.13/site-packages/freefall_observation"
test ! -e "$dest" && cp -R "$HOME/freefall-stage" "$dest"
uv pip check --python "$py"
diff -qr "$HOME/freefall-stage" "$dest"
cargo build --locked --release -p cgrx-cli
CGRX_UI_TEST=1 CGRX_TEST_BINARY="$PWD/target/release/cgrx" "$py" -B scripts/test_cgrx_ui.py
~~~

## Use from a local MCP client

Use the built binary with arguments `ui /absolute/venv/bin/python /absolute/frames`.
The child runs in Python isolated mode with a cleared environment. Each frame
must have a simple filename such as `current.png`. Symlinks, subdirectories,
animated images, images over 12 million pixels and files over 16 MiB are rejected.

| Tool | Arguments | Result |
| --- | --- | --- |
| `ui_observe` | `frame` | Width, height and SHA-256 of decoded RGB pixels |
| `ui_delta` | `frame`, optional `reset` | One in-memory baseline per process. A filename change or reset establishes a new baseline. |
| `ui_compare` | `before`, `after` | Changed pixel count and half-open bounding box, or a size mismatch |
| `ui_verify` | `before`, `after` | Same comparison plus `passed` for exact equality |

For example, call `ui_verify` with `{"before":"approved.png","after":"current.png"}`.
Check `isError` first and require `passed=true`. Inspect changed regions manually.
Use matching viewport, fonts, scale and deterministic content. Alpha is flattened
on white. A thumbnail score is diagnostic only. Tiny changes can have a score
of zero. Pixel equality alone cannot verify behavior or accessibility.

For a separate compatibility test, append `--freefall-frame current.png`.
This mode exposes only `freefall_observe` and sends a JPEG of the specified
file to the client. Keep it local and use synthetic data. Default mode sends
no pixels. The full Freefall application is outside this setup.

## Find the source of a selected element

To reuse [a shared graph](daemon.md), append `--socket /absolute/private/graph.sock`
after `--repo /absolute/git/root`. This replaces the private graph process.
Use a daemon with search enabled. Both compact and full replies are supported.

Otherwise start the same local server with `--repo /absolute/git/root` after the frames
directory. This enables `ui_find_source` for one trusted checkout and starts
a graph process for the lifetime of the UI session. It retains one worktree
with a soft post-request memory budget of 928 MiB. Initial indexing can be
slow. The graph may update its managed index. Raw JPEG mode is separate.

Use the collector from a trusted local Playwright test. In this example
`client` is the MCP client connected to that UI process.

~~~js
const collect = require("./scripts/ui_element.js");
const evidence = await page.getByRole("button", { name: "Save" }).evaluate(collect);
const reply = await client.callTool({ name: "ui_find_source", arguments: evidence });
if (reply.isError) throw new Error("Graph lookup failed");
console.log(reply.structuredContent);
~~~

The collector checks up to 12 DOM ancestors. It prefers a local
`data-cgrx-component` name or a named React owner and can fall back to a
static `data-testid` or `data-slot` marker. Use only non-sensitive identifiers.
It omits text, inputs, props and HTML. React fiber keys are private and names
can disappear in production builds. Wrapper components can be closer to the
element than the code that rendered them. A screenshot alone carries no DOM.

Check the source before editing. A `candidate` is a match in the refreshed
graph, not proof of runtime identity. Marker searches are lexical body hints.
The response includes up to five candidates, byte offsets and one-based lines
when the symbol at the offset matches the current file. Missing lines are
unknown. For `ambiguous` results, inspect the imports and rerun with an
independently verified repo-relative `path`. It filters only the first 50
graph hits. Treat `partial` as incomplete and `unresolved` as insufficient
evidence. Do not select a file by position. Test the collector with
`node --test scripts/test_ui_element.cjs`.
