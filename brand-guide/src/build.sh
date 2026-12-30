#!/usr/bin/env bash
# Rebuild the Cassy document guide and its three examples with Cassy's own
# generator: `cas deliverable finalize --audience internal --pdf letter`.
#
#   brand-guide/src/build.sh [OUT_DIR]
#
# Writes brand-guide/brand-guide.pdf, brand-guide/examples/*.pdf and the page
# images under brand-guide/assets/evidence/. Finalized HTML, finalize receipts
# and per-page check PNGs go to OUT_DIR (default: a new temporary directory),
# never into the repository. Needs cas, python3, pdftoppm (poppler) and the
# repository's hub-web Playwright install, or PLAYWRIGHT_MODULE.
set -euo pipefail

SRC="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GUIDE="$(dirname "$SRC")"
ROOT="$(dirname "$GUIDE")"
OUT="${1:-$(mktemp -d "${TMPDIR:-/tmp}/cassy-brand-guide.XXXXXX")}"
EVIDENCE="$GUIDE/assets/evidence"
mkdir -p "$OUT/html" "$OUT/check" "$OUT/receipts" "$GUIDE/examples" "$EVIDENCE"

for tool in cas python3 pdftoppm; do
  command -v "$tool" >/dev/null || { echo "build.sh: $tool is required" >&2; exit 2; }
done

# One house stylesheet: copy shared.css between the shared markers of each draft.
python3 - "$SRC" <<'PY'
import re, sys
from pathlib import Path
src = Path(sys.argv[1])
shared = (src / 'shared.css').read_text(encoding='utf-8').strip()
marker = re.compile(r'/\*shared:begin\*/.*?/\*shared:end\*/', re.S)
for name in ('brand-guide', 'delivery-report', 'client-update', 'sow'):
    path = src / f'{name}.html'
    text = path.read_text(encoding='utf-8')
    if not marker.search(text):
        sys.exit(f'build.sh: {path.name} has no shared:begin/shared:end markers')
    path.write_text(marker.sub(lambda _: '/*shared:begin*/\n' + shared + '\n/*shared:end*/', text), encoding='utf-8')
PY

# One PDF page as a JPEG the drafts embed (finalize inlines it as a data URI).
# Optional crop is x y width height in pixels of the scaled page.
page_image() { # pdf page out.jpg width [x y w h]
  local crop=()
  if [[ $# -eq 8 ]]; then crop=(-x "$5" -y "$6" -W "$7" -H "$8"); fi
  # pdftoppm warns "Bad bounding box in Type 3 glyph" for Chromium's variable-font
  # subsets; the warning is harmless and the page still renders.
  pdftoppm -jpeg -jpegopt quality=82 -f "$2" -l "$2" -scale-to-x "$4" -scale-to-y -1 \
    ${crop[@]+"${crop[@]}"} -singlefile "$1" "${3%.jpg}"
}

cas deliverable brand --root "$ROOT" --json > "$OUT/receipts/brand.json"
python3 - "$OUT/receipts/brand.json" <<'PY'
import json, sys
receipt = json.load(open(sys.argv[1]))
receipt = receipt.get('receipt', receipt)
if receipt.get('source') != 'design-md-css' or receipt.get('findings'):
    sys.exit(f"build.sh: Cassy's Strata brand did not resolve: source={receipt.get('source')} findings={receipt.get('findings')}")
PY

build() { # name destination.pdf
  local name="$1" dest="$2"
  rm -rf "${OUT:?}/check/$name"
  cas deliverable finalize --audience internal --root "$ROOT" --pdf letter --author "Cassy" \
    --out "$OUT/html/$name.html" --check-dir "$OUT/check/$name" --json \
    "$SRC/$name.html" > "$OUT/receipts/$name.json"
  python3 - "$OUT/receipts/$name.json" <<'PY'
import json, sys
r = json.load(open(sys.argv[1]))
pdf = r.get('pdf') or [{}]
check = pdf[0].get('check') or {}
problems = (r.get('findings') or []) + (r.get('dropped') or [])
if r.get('brand_source') != 'design-md-css' or problems or check.get('bounds_findings') or check.get('footer_only_last_page'):
    sys.exit(f'build.sh: {sys.argv[1]} reports a problem: {json.dumps(r)[:600]}')
print(f"{r['draft'].rsplit('/', 1)[-1]}: {pdf[0].get('pages')} pages, {r.get('bytes')} bytes, brand {r.get('brand_source')} {r.get('design')}")
PY
  cp "$OUT/html/$name-Letter.pdf" "$dest"
}

page_image "$ROOT/docs/release-reports/v5.3.0.pdf" 1 "$EVIDENCE/release-report-v5.3.0-hero.jpg" 760 40 40 680 330
build client-update "$GUIDE/examples/client-update.pdf"
page_image "$GUIDE/examples/client-update.pdf" 1 "$EVIDENCE/client-update-p1.jpg" 600
page_image "$GUIDE/examples/client-update.pdf" 1 "$EVIDENCE/client-update-hero.jpg" 760 40 40 680 330
build sow "$GUIDE/examples/sow.pdf"
page_image "$GUIDE/examples/sow.pdf" 1 "$EVIDENCE/sow-p1.jpg" 600
build delivery-report "$GUIDE/examples/delivery-report.pdf"
page_image "$GUIDE/examples/delivery-report.pdf" 1 "$EVIDENCE/delivery-report-p1.jpg" 600
build brand-guide "$GUIDE/brand-guide.pdf"

echo "Receipts, finalized HTML and page checks: $OUT"
