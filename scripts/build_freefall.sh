#!/bin/bash
# Build the optional macOS adapter from the same upstream revision as stage_freefall.py.
set -euo pipefail
if [[ $# != 2 ]]; then
    echo "usage: bash scripts/build_freefall.sh FREEFALL_CHECKOUT CGRX_BIN_DIR" >&2
    exit 2
fi
revision=67d375713405aab12cea4bc5eadab121d822af71
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
git --no-replace-objects -C "$1" archive "$revision" app/Sources/FreefallCore app/Sources/FreefallClient LICENSE |
    tar -xf - -C "$build"
export MACOSX_DEPLOYMENT_TARGET=14.0
for module in FreefallCore FreefallClient; do
    sources=()
    while IFS= read -r -d '' file; do sources+=("$file"); done < <(find "$build/app/Sources/$module" -name '*.swift' -print0)
    swiftc -swift-version 5 -I "$build" -module-name "$module" -emit-module -emit-library -static \
        -emit-module-path "$build/$module.swiftmodule" -o "$build/lib$module.a" \
        "${sources[@]}"
done
cp "$(dirname "$0")/computer.swift" "$build/main.swift"
swiftc -O -swift-version 5 -I "$build" -L "$build" -lFreefallClient -lFreefallCore \
    "$build/main.swift" "$(dirname "$0")"/{local,vision,dsp}.swift -o "$build/cgrx-freefall"
install -d "$2"
swiftc -O -parse-as-library "$(dirname "$0")/logic.swift" "$(dirname "$0")/logic_ax.swift" -o "$build/cgrx-logic"
swiftc -O -parse-as-library "$(dirname "$0")"/{au,dsp}.swift -o "$build/cgrx-au"
install -m 755 "$build/cgrx-au" "$2/cgrx-au"
install -m 755 "$build/cgrx-logic" "$2/cgrx-logic"
install -m 755 "$build/cgrx-freefall" "$2/cgrx-freefall"
install -m 644 "$build/LICENSE" "$2/freefall-MIT.txt"
