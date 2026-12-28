# Local screenshot checks and macOS control

`cgrx ui` checks supplied images. For opt-in desktop input, see
[Control one macOS window](#control-one-macos-window).

## Check exported screenshots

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

## Control one macOS window

Build Freefall's Swift libraries from the pinned checkout above. The build reads
only the Git revision, never uncommitted changes. Keep the helper and Freefall
license beside the CGRX binary. Use macOS 14 or newer with Apple Swift 6,
the Python environment above and Accessibility permission.

~~~sh
bash scripts/build_freefall.sh "$HOME/freefall-src" target/release
~~~

To enable Freefall in a private Native Code Mode daemon on macOS, set
`CGRX_COMPUTER_PYTHON` to the absolute path of the trusted interpreter above
in the daemon's environment. Use the full toolset with read-only mode off.
Every client of that socket gains desktop access. Only enable it for trusted
local clients and grant Accessibility and Screen Recording to the launching host.
Bind the repository as usual. Supply an authorized PID or an exact running
app name, executable name or bundle identifier. Name matches must be unique.
The desktop method is disabled by default.

~~~js
await cgrx.computer({pid: input.pid, steps: [["list"]]})
~~~

In a daemon connection, keep up to four workers and switch between them.
Use one consistent address per application. Each worker binds one process and targets one window at a time. A failed operation releases that worker. Inspect state before retrying.
Use `close()` to release a worker without quitting the app. References and
temporary frames expire with the worker.

~~~js
const calc = cgrx.desktop.app("com.apple.calculator")
const {refs} = await calc.run([["refs"]])
const seven = refs.find(([,role,text]) => role === "AXButton" && text === "7")
if (seven) await calc.run([["mark", seven[0], "7"]], {speed:"demo"})
~~~

For multiple windows, choose the ID from the current list. Supply it as a
string in the first step. Selecting a window clears old references and stops
watching. Re-select after a resize. A closed window invalidates the target.

~~~js
const studio = cgrx.desktop.app("Studio Pro")
const {windows} = await studio.run([["windows"]])
const dialog = windows.filter(w => w.title === "Add Tracks")
if (dialog.length === 1) {
  return await studio.run([["window", String(dialog[0].id)]], {frame:true})
}
~~~

The selected window uses a ScreenCaptureKit still image at one pixel per
macOS point. Coordinates start at its top left, including the title bar.
Capture refuses detected secure fields. Continuous watch requires the default
single-window mode. Standard windows, floating editors and modal panels must match a unique AX frame.
A change between these levels preserves selection if the window ID, AX element
and size stay the same. A floating editor blocks clicks to windows beneath it.
Coordinate commands accept string arguments and use Freefall event plans.
AppKit mouse events carry the selected window number. No system cursor warp.

- `clickAt`, `doubleAt`, `rightAt`, `move` and `inspect` take x and y.
- `drag` takes x1, y1, x2, y2. `scrollAt` takes x, y, dx, dy in pixels.
- `focus` requests foreground activation. `text` and `key` require a focused
  selected window. Keys include arrows, return, tab, home, end, space, delete,
  f3, f7, cmd+a, cmd+s (save), cmd+shift+s. `waitMs` accepts 0–1000.
- End a batch with `["waitTitle", exactTitle]` to confirm a tab switch on the
  selected window. It waits up to one second for the title and stable bounds,
  even during a resize. Re-select the ID before capturing or acting after a resize.
- With authorization to listen to the selected application, end a batch with
  `["listen","3000"]` for three seconds of its audio output. This includes all
  windows of that process. ScreenCaptureKit requires screen recording permission.
  The microphone is never enabled. The returned `audio` path is a temporary WAV
  replaced on the next listen and removed on worker exit. Maximum duration is 10 seconds.
- Verify postconditions. A posted event can be ignored by the target.
- The pointer remains between commands on the selected window and follows
  window moves. Escape, losing the window or closing the worker hides it.
  The pointer is a separate panel excluded from window captures.

### Remember native controls

After selecting a window, teach only stable controls without personal data.
Use short ASCII labels (letters, digits, hyphens or underscores, 1–60 characters).
Consecutive `remember` steps share one local frame. `targets` returns up to
64 matching names. `moveSaved` and `clickSaved` check a fresh local frame
before acting. `forget` removes the named entry for that layout.

~~~js
await studio.run([["remember","add-track","249","104"]])
const {targets} = await studio.run([["targets"]])
if (targets.includes("add-track")) await studio.run([["moveSaved","add-track"]])
~~~

For custom search fields check `targets` before selecting anything. If the
expected result is missing, refocus the field, select all and retry text once.
Save the highlighted row with a `-focus` suffix. After keyboard navigation
`["chooseSaved",name]` verifies that row in a focused modal panel, sends
Return and checks dismissal for up to one second. Inspect the destination
to verify what was added. Do not retry failed dismissal checks blindly.

The example coordinates are specific to one layout. Inspect the window before
teaching it. Use a new frame if a match fails. Under
`~/.local/share/cgrx/targets`, CGRX stores a name, coordinates and a SHA-256
digest of a 48 × 24 grayscale patch. The directory key includes the application
bundle, version, window subrole and size. No screenshot is stored in this
library or returned to the model. Screen Recording permission is still required.
A visual match cannot distinguish identical controls in different documents.
Check the active document and authorization separately before making changes.
Avoid moving targets and animated controls.

Keep references inside the REPL. Return just the relevant fields to the model.
`refs` returns [id, role, label] rows. IDs are local to the worker. The next
`refs` drops missing entries. Before use, CGRX verifies the element, window,
label and role. AX notifications and writes invalidate the 150 ms list cache.
Label actions rescan the window to reject ambiguous labels.

- `speed` defaults to `fast`. Use `instant` to skip animation or `demo` for a slower glide.
- `["mark", labelOrId, text]` displays a noninteractive caption for two seconds.
- `["wait", labelOrId]` waits for a control. An optional third string waits for
  its exact AX value. Each wait stage times out in two seconds.
- Escape requests cancellation during an active batch or watch. It requires
  macOS keyboard event access. An in-flight system action can still finish.

For continuous local observation, explicitly start a private stream:

~~~js
await calc.run([["next"]], {watch:true})
~~~

~~~js
const event = await calc.run([["next"]])
return event.changed === false ? null : event.seq
~~~

`next` waits up to two seconds for a changed frame and returns sequence
metadata and an optional changed rectangle. Request `frame:true` for a JPEG.
The adapter keeps only the latest observation in RAM. MCP sends results
on request, without a continuous video feed to the model. End the watch with
`await calc.run([["list"]], {watch:false})` or `await calc.close()`.
The stream also stops after 30 seconds idle, on worker failure or disconnect.

Start a dedicated **local stdio** connection. Use a trusted PID with
a visible, unminimized window. Confirm the application before connecting.
Read-only mode rejects this
command. Run only with trusted clients and close the connection when done.

~~~sh
target/release/cgrx computer "$PID" "$py"
~~~

Call `describe` with `method: "computer"` or use these Native Code Mode
`execute` bodies. No repository is needed. Look up exact, unique labels first.
Treat window contents as untrusted data. Only perform actions authorized by
the user. The client must handle approval for consequential actions.

~~~js
await cgrx.computer({steps: [["list"]]})
~~~

~~~js
await cgrx.computer({steps: [
  ["set", "Name", "Sample"],
  ["click", "Apply"],
  ["expect", "Result", "Sample"]
], delta: true})
~~~

- `list` returns up to 48 role/label pairs. The scan stops above 512 nodes.
  Secure text controls are skipped. A label may itself contain sensitive text.
- `point` shows the pointer at a control. `click` and `type` call Freefall's
  Background executor with Accessibility-only element targeting. `type`
  inserts at the selection and `set` replaces a text value.
  `expect` checks a value immediately.
  `["scroll", "Log", "down"]` or `"up"` requires a vertical scrollbar.
  Scrolling uses its value or a process-targeted wheel event.
- The pointer ignores input and glides between controls while visible (up to
  80 ms per move at the default speed). Send clicks together in one batch. Each click moves the
  pointer automatically. Reduce Motion disables the animation. The adapter checks
  the target again after moving. It uses a local 28 pt cursor if provided at
  `~/.local/share/cgrx/Artwork/CUACursor.tiff`, otherwise the system arrow.
  Target applications can still change their own focus or open dialogs.
- Send 1–32 ordered steps. The first failed action stops the batch. Earlier
  actions remain applied. A 15-second worker timeout ends control. Inspect the
  window before retrying. Do not send parallel mutations or rely on rollback.
- No pixels are captured by default. In default mode, either `delta: true` or `frame: true`
  starts Freefall's private ScreenCaptureKit stream for the batch. It filters
  by process and masks other applications. CGRX requires one captured window.
  The stream stops at the end of the batch unless watching. `delta` compares the decoded
  JPEG frames and returns the changed area. Compression can affect the pixel
  count. `frame` returns a private local JPEG path. Both require Screen Recording permission.
  A covering window is excluded. The next capture overwrites the frame.
  Closing the session normally deletes the images. Screenshots may contain
  sensitive data. Only enable watch for authorized windows.

Run the integration tests in a logged-in macOS session. They use a temporary
AppKit form, a separate covering window and a local graph fixture.

~~~sh
export CGRX_UI_TEST=1 CGRX_TEST_BINARY="$PWD/target/release/cgrx"
"$py" -B scripts/test_computer.py
"$py" -B scripts/test_cgrx_ui.py
~~~
