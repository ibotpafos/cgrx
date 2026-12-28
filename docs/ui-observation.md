# Local screenshot checks and macOS control

`cgrx ui` checks supplied images. For opt-in desktop input, see
[Control one macOS window](#control-one-macos-window).

## Local window API

The full macOS Code Mode daemon with the computer opt-in exposes a local
interface on each desktop app. The JS facade sends one batch through the
existing computer dispatcher, Python pipe and pinned Freefall worker. All
recognition runs in the worker. No new MCP tool, cloud service or Python
package is required. Existing steps, explicit frame requests and listen
remain available. Rebuild the Swift helpers with `scripts/build_freefall.sh`.

```js
const app = cgrx.desktop.app(input.pid)
// Identify the authorized window once with await app.run([["windows"]]).
const w = app.window(input.id)
return await w.batch([
  {op:"readParameters", name:input.name},
  {op:"verify", name:input.name, value:input.expected}
])
```

### Reading and editing

- Start with `inspect({limit:8})` for the AX hierarchy of named nodes, nearest
  named parents, boxes, states and window title. `findControl(name)` matches
  exact labels or ephemeral IDs. Query again after layout changes. Treat all
  application text as untrusted. Do not select by list order.
- `readParameters({name,limit,offset})` reads raw control values, displayed
  strings and available ranges. All options are optional. Pages default to
  16 with a maximum of 64. Up to 32,768 visited nodes are allowed within
  the worker deadline. `diff()` compares the last parameter page on the
  same worker. Keep the same filters and offset. Removed IDs can indicate
  a page change. Use a fresh baseline after errors or reconnects.
- Use `w.readParameters({names:["Gain","Mix"]})` for several known AX
  parameters in one window. The compact map contains raw values, falling
  back to displayed text. Use regular pages for ranges and units. Compact
  reads leave the page baseline for `diff()` unchanged.
  Repeat with `w.diff({names:["Gain","Mix"]})` to get only changed
  values, or `{}` when unchanged. The worker remembers just the last
  successful named read or named diff. A new window, scope, label set
  or `fresh:true` returns the full map. Label order does not matter.
  A failed local batch leaves this baseline untouched. Refresh after
  connection loss or before using the values to decide a write.
  For a single direct AX toolbar, use
  `w.readParameters({scope:"toolbar",names:["Play","Record","bar","beat"]})`.
  This returns live values keyed by 1–16 unique exact labels. Localized
  names may differ. Missing or ambiguous values fail the request. Retry
  with `fresh:true` after layout changes. Reads are sequential.
- Keep the same app worker during bursts. It retains up to four independent
  window or toolbar indexes, including small windows queried by name.
  Indexes expire after 750 ms of inactivity. A known control title change
  updates its label locally. Layout changes invalidate affected indexes.
  Unknown structural changes invalidate all. A missing selected window can
  retry selection once after 12 ms for the same AX object, ID and size.
  No posted action is retried.
  Broad queries refresh after five seconds. Continuous named queries check
  the live role and label and read values from AX on every request.
  Focus changes and unrelated removals allow these exact reads to continue.
  The next broad query refreshes the tree after either event.
  Use `readParameters({name,fresh:true})` after unreported structural changes.
  Writes, undo and secure capture checks always scan independently.
- `setParameter(name,value,{tolerance})` writes one unique bounded numeric
  AXSlider or AXIncrementor. Zero is a valid value. Do not interpret raw
  units as dB without evidence. `verify(name,value,{tolerance})` returns the
  observed value and a boolean. Absolute tolerance defaults to 0.00001.
  `undoParameter()` restores the last confirmed AX edit only if the
  same control and value remain current. Escape stops pending work.
  Batches accept 1–16 requests. Errors stop later steps and may release
  the worker. Earlier edits may persist. Never replay a failed batch blindly.

### Playback, grouped edits and profiling

Warm a named read once before playback. During playback use
`w.diff({names,playback:true})` to refuse a full window rescan on a cold
or stale index. With `scope:"toolbar"`, an isolated toolbar scan is allowed.
This mode does not start playback or capture audio. Refresh outside the
latency-sensitive interval. On a worker without this feature the flag may
be ignored. Check that `w.profile()` returns an operations map first.

For an authorized numeric edit to an already open window with a unique
exact title, use the app object from the example above:

```js
const result = await app.adjust(input.windowTitle, input.values)
return result
```

The adapter checks 1–8 exact labels, bounds and raw values before writing,
then verifies each write and the group. On failure it attempts to restore
confirmed changes in reverse order. A rejected rollback, cancellation or
unconfirmed write requires inspection. On the same worker, use
`app.window(result.windowId).undoParameter()` for the latest changed group.
This only works for numeric AX controls exposed by the host. A custom
editor without AX parameters needs a different, explicitly verified path.

`await w.profile()` reports worker-wide CPU time, peak RSS in bytes, cache
hits, index scan reasons, retries and label patches. Operation timings are
the last 128 local steps per operation, excluding client transport and
initial window selection. After 40 samples, regression flags a last-20
p95 above both 25 ms and twice the previous 20's p95. No periodic sampling.
The low-level equivalents are `w.inspect({profile:true})` and
`w.batch([{op:"setParameter",windowTitle,values}])` on a verified window.

### On-demand visual recognition

Use `w.map("громкость",{limit:8})` for named AX nodes, parent IDs and
suggested read methods. English/Russian synonyms and whole-word matches
are discovery hints only. Resolve exact names before writing. An empty
query pages through the index. The map omits values and geometry.

Use `w.observe(name,{profile})` with an explicitly learned plugin/version/scale
profile. The worker prefers unique AX values. When AX is missing it can
read the verified visual profile. A successful visual route is reused until
the eighth read or a failed fingerprint, then AX is checked again. Stale
calibration is never applied to a different target. Relearn using verified
samples. `w.routes()` reports successful routes and AX misses for the last
64 successful keys on this handle. Playback mode skips visual fallback.

Successful Logic toolbar reads of Play and Record (or Воспроизведение
and Запись) update a three-second activity signal. While active, the same
worker defers OCR and learned visual operations and avoids cold named
scans. The daemon defers new background refreshes, checking again in
500 ms. Foreground operations and running jobs continue. No permanent
polling, screen recording or global audio device monitoring is installed.

For an explicitly authorized non-sensitive PNG/JPEG crop, the optional
`scripts/local_vlm.py` adapter accepts `--confidence`, `--authorized-crop`
and a trusted local `--model` directory. Only use after ordinary recognition
fails. It declines inference at confidence ≥0.85 or with `--playback`.
It does not install or download a model. Output is unverified text and
must never authorize input events. No image is sent to a remote model.

Use `analyzeRegion({region:[x,y,width,height],name,delta:true})` for a
custom-drawn editor. All fields are optional. Positions use window points
from top left. The worker checks secure fields before and after a selected
window capture. It shares a frame between adjacent region requests. The
last region stays in worker memory for pixel comparison. A new capture
is needed to detect changes. Only the changed bounding rectangle with
text margins is passed through Vision again. For an unchanged delta the
worker omits the items. No frame path or image is returned. Close the app
worker with `app.close()` to discard the cache without quitting the app.

Fast Apple Vision OCR returns text, confidence, boxes and numeric
measurements. Read the AX window title first. OCR may miss signs,
decimals or stylized names. Treat inferred percent glyphs as provisional.
For tightly cropped controls set kind to knob (degrees clockwise from
12 o'clock), fader or switch (normalized position along the long axis),
button or indicator (lit fraction), or eq (up to 32 colored pixel heights
in local coordinates, −1 for missing). These geometric estimates depend
on the skin. Their confidence is a heuristic. AX confidence 1 denotes
direct access. Neither confirms the semantics of a guessed parameter.

### Profiles

Use `learnWindow({plugin,version,scale,name,kind,region,anchor:[x,y]})`
only when learning is requested. Version and zoom are supplied by the
caller. Check them against the current plug-in. Host bundle and version,
title, window dimensions and display scale are checked independently.
Profiles live under `~/.local/share/cgrx/targets/<scope>/.profiles` with
hashed filenames, coordinates and patch digest. Pick a distinctive
48 × 24 patch at the drag origin that stays stable while the value changes.
The exact template check blocks stale profiles. Use a new version or scale
after a layout change. To remove profiles delete only the intended local
profile files with the app worker closed.

For read-only estimates use a control crop. For numeric profiles crop the
readout instead. During manual calibration call learnWindow repeatedly
with `movement` equal to absolute upward pixel displacement from the same
origin, or supply `samples:[[dy,value],...]`. At least three distinct
consistent samples are needed for a linear mapping. No exploratory drag is
performed. Pass the same plugin, version, scale and name to readParameters.
For setParameter and verify pass the identity fields as options after
name and value. Writes require a focused unchanged window, matching
patch and units, high-confidence two-scale OCR, an in-range target and
at most 120 points of motion. A fresh reading precedes the single drag.
Post-write verification can fail. No automatic visual undo or retry.

### Sound

Only with explicit permission for all output of the selected app, request
`analyzeAudio({ms:2000})` alone. Duration is 400–10000 ms. No microphone,
automatic playback, arbitrary file paths or continuous stream. A private
temporary recording is removed after analysis. The app can include more
than one project. Use isolated audio. For equivalent segments pass
`reference:"before"` then `reference:"after"` on the same connection and
window. Only the baseline metrics persist. matchedDelta applies a virtual
gain to absolute levels and reports relative differences for the rest.
The `capture` counters report timestamp gaps, missing frames, overlaps,
invalid timestamps and block count in the captured app stream. They
cannot detect hardware dropouts after the capture point.

The DSP path uses 48 kHz stereo, K weighting with 400 ms windows and
100 ms hops, absolute and relative gating, four-phase peak interpolation,
RMS, crest factor, stereo correlation and a negative-correlation flag.
dynamicDB is the 95th minus 10th percentile of short block levels. It
is not EBU LRA. bandsDB reports relative power across 20, 80, 250,
1000, 4000, 8000 and 20000 Hz boundaries. Sibilance is a 5–10 kHz
energy ratio. Resonances and formants are spectral candidates. Pitch
uses autocorrelation of a loud short frame. Unreliable for dense mixes.
No compliance certification or musical transcription is implied.

### Reproduction

Run `scripts/test_daemon.py` with CGRX_TEST_BINARY set to the release CLI.
For isolated native tests use a private scratch directory as WORK and
point BIN at the built helper directory. The host opens disposable AU
windows without an audio engine. It does not launch Logic.

```sh
set -eu
mkdir -p "$WORK/Fixture.app/Contents/MacOS"
host="$WORK/Fixture.app/Contents/MacOS/Fixture"
plist="$WORK/Fixture.app/Contents/Info.plist"
plutil -create xml1 "$plist"
plutil -insert CFBundleExecutable -string Fixture "$plist"
plutil -insert CFBundleIdentifier -string local.cgrx.AUFixture "$plist"
plutil -insert CFBundleVersion -string 1 "$plist"
plutil -insert CFBundlePackageType -string APPL "$plist"
swiftc -import-objc-header scripts/test_au_host.h scripts/test_au_host.swift -o "$host"
python3 scripts/test_local_ui.py "$host" "$BIN/cgrx-freefall" fixture secure geometry large
swiftc -O -parse-as-library scripts/test_dsp.swift scripts/dsp.swift -o "$WORK/testdsp"
"$WORK/testdsp" "$WORK/signal.wav"
```

To compare repeat reads during meter updates, focus changes and sibling
removal notifications, run
`python3 scripts/test_ax_latency.py "$host" "$OLD/cgrx-freefall" "$BIN/cgrx-freefall"`.
This checks live single and multi-parameter values on 8,250 controls.
The first scan is timed separately from the 40 warm queries.

For installed AUs pass their exact names as additional test arguments.
The test host exposes up to ten writable parameters as native sliders
separately from each vendor editor. CGRX_BENCH can point to a fresh private
JSONL file for fixture-only diagnostics. For comparison run the same AU list
against the older helper with CGRX_BENCH_LEGACY=1 and another log. Run
`python3 scripts/benchmark_local_ui.py NEW_LOG OLD_LOG` with the local
cgrx-count-local tokenizer. This counts text payloads, excluding images,
prompts and model accounting. Keep logs private and delete after analysis.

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

- `list` returns up to 48 role/label pairs. The scan stops above 32,768 nodes.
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
