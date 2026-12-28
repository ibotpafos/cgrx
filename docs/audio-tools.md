# Offline Audio Units and clip comparisons

Build and exercise on macOS from the repository root.

```sh
WORK=$(mktemp -d)
swiftc -O -parse-as-library scripts/au.swift scripts/dsp.swift -o "$WORK/cgrx-au"
swiftc -O -parse-as-library scripts/test_dsp.swift scripts/dsp.swift -o "$WORK/testdsp"
"$WORK/testdsp" "$WORK/tone.wav"
python3 scripts/test_au.py "$WORK/cgrx-au" "$WORK/tone.wav"
```

Send one JSON object on stdin and close the stream. The helper prints JSON and exits nonzero on errors. Use only trusted, authorized effects. Each request loads a separate instance inside the helper process. No Logic session, editor or audio device playback is involved. A faulty plugin can still crash or stall the helper.

```sh
echo '{}' | "$WORK/cgrx-au"
echo '{"effect":"AUHipass"}' | "$WORK/cgrx-au"
echo '{"effect":"AUHipass","edits":[{"address":0,"value":800}]}' | "$WORK/cgrx-au"
cd "$WORK"
echo '{"effect":"AUHipass","input":"tone.wav","output":"wet.wav","automation":[{"frame":48000,"address":0,"value":4000}]}' | ./cgrx-au
echo '{"input":"wet.wav","reference":"tone.wav"}' | ./cgrx-au
```

Use the exact effect name from the list. Read parameter addresses, raw values, minimums and maximums from that version. Values can be normalized or use plugin-specific units. Unreadable parameters omit the value. To restore a parameter snapshot, pass the returned `snapshot` array as `edits` for the same effect and version. This excludes opaque preset data and nonwritable parameters.

Requests are capped at 1 MiB and 4096 entries per array. The helper validates the whole batch before writing and verifies readback after each group. On failure it attempts state restoration, verifies touched values and discards the instance. Automation applies ordered step changes at zero-based frame offsets by splitting offline render blocks. Each address may appear once per frame. Non-realtime parameters are excluded. Plugin smoothing and latency may shift the audible change. Output requires a new WAV path and has the input duration, without tail extension or latency compensation.

## Interpreting measurements

Supply 48 kHz stereo clips of 4096–528000 frames. Use `input` alone for measurements. Adding `reference` returns both reports and, when loudness is available, `matchedDelta` for the first clip relative to the second after matching LUFS.

For simultaneous stems, align starts before analysis. The helper compares common complete 4096-sample Hann windows at 2048-sample hops. Overlap sums the smaller of the two independently normalized powers in each time-frequency cell. Zero means separated energy and one means identical distributions. Margins measure first minus second in dB before normalization.

- `maskingOverlap` and `levelMarginDB` cover 20 Hz–20 kHz.
- For kick against bass, read `lowOverlap` and `lowMarginDB` across 20–120 Hz.
- For vocal against backing, read `presenceOverlap` and `presenceMarginDB` across 1–4 kHz.
- `transientMS` lists 10 ms blocks rising over 9 dB above the preceding block and exceeding clip RMS minus 12 dB, with 50 ms between detections.

Silent or insufficient material can omit metrics. Overlap is a screening heuristic. It cannot establish audible masking, intelligibility or phase cancellation.
