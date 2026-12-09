#!/bin/bash
# Renders the 4 display designs on the PC with the real drawing code (src/ui.rs + src/designs)
# and writes design0..3.png + thumb0..3.jpg (400x240) for the app's design picker.
# Usage: tools/preview_render/render.sh [out_dir]   (needs a stable Rust toolchain + python3-pil)
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd); ROOT=$(cd "$HERE/../.." && pwd); OUT=${1:-$PWD}
W=$(mktemp -d); mkdir -p "$W/src"
cp "$HERE/Cargo.toml" "$W/"
cp -r "$ROOT/src/state.rs" "$ROOT/src/designs" "$ROOT/src/fonts" "$W/src/"
cat "$ROOT/src/ui.rs" "$HERE/stubs/ui_preview.rs" > "$W/src/ui.rs"
cp "$HERE/stubs/"{board,can,touch,main}.rs "$W/src/"
(cd "$W" && cargo +stable run -q)
python3 - "$W" "$OUT" <<'PY'
import sys
from PIL import Image
w, out = sys.argv[1], sys.argv[2]
for d in range(10):
    im = Image.open(f"{w}/design{d}.ppm").convert("RGB")
    im.save(f"{out}/design{d}.png")
    im.resize((400, 240), Image.LANCZOS).save(f"{out}/thumb{d}.jpg", quality=72, optimize=True)
print("ok:", out)
PY
