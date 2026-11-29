#!/usr/bin/env bash
# Rebuild crates/hk-app/assets/fonts from the upstream release files (see SOURCES.md).
# usage: build_fonts.sh DIR  -- DIR holds the unpacked downloads:
#   DIR/inter/extras/ttf/Inter-{Regular,Medium,SemiBold}.ttf   (Inter-4.1.zip)
#   DIR/jb/fonts/ttf/JetBrainsMono-Regular.ttf                  (JetBrainsMono-2.304.zip)
#   DIR/lucide/package/font/{lucide.ttf,codepoints.json}        (lucide-static-1.83.0.tgz)
# Needs pyftsubset (fontTools) on PATH and fontTools importable by `python3 -P`.
set -euo pipefail
DL=$(cd "$1" && pwd)
HERE=$(cd "$(dirname "$0")" && pwd)
OUT="$HERE/../assets/fonts"
mkdir -p "$OUT"
cd "$OUT"
# Basic Latin, Latin-1, Latin Extended-A, general punctuation, currency (€), arrows, math
# operators (incl. U+2212 minus), plus a few symbols that show in text (✓ is not in Inter).
TEXT_U="U+0020-007E,U+00A0-017F,U+0192,U+02C6-02DC,U+2000-206F,U+20AC,U+2122,U+2190-21FF,U+2200-22FF,U+2300-23FF,U+25A0-25FF"
sub() { pyftsubset "$1" --unicodes="$TEXT_U" --layout-features+=tnum,case --no-hinting --name-IDs="*" --desubroutinize --output-file="$2"; }
for w in Regular Medium SemiBold; do
  sub "$DL/inter/extras/ttf/Inter-$w.ttf" "Inter-$w.ttf"
done
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
for w in Regular Medium; do
  python3 -P "$HERE/make_inter_tab.py" "$DL/inter/extras/ttf/Inter-$w.ttf" "$TMP/InterTab-$w.ttf"
  pyftsubset "$TMP/InterTab-$w.ttf" --unicodes="$TEXT_U" --layout-features='kern' --no-hinting --name-IDs="*" --output-file="InterTab-$w.ttf"
done
pyftsubset "$DL/jb/fonts/ttf/JetBrainsMono-Regular.ttf" --unicodes="U+0020-007E,U+00A0-017F,U+2000-206F,U+20AC,U+2190-21FF,U+2200-22FF,U+2500-257F,U+25A0-25FF" --layout-features='kern' --no-hinting --name-IDs="*" --output-file=JetBrainsMono-Regular.ttf
# Lucide: only the glyphs src/icons.rs uses (names listed there between the ICONS markers).
NAMES=$(sed -n '/ICONS-BEGIN/,/ICONS-END/p' "$HERE/../src/icons.rs" | grep -o '"[a-z0-9-]*"' | tr -d '"' | sort -u)
CPS=$(python3 -P -c 'import json,sys; d=json.load(open(sys.argv[1])); print(",".join("U+%04X" % d[n] for n in sys.argv[2:]))' "$DL/lucide/package/font/codepoints.json" $NAMES)
pyftsubset "$DL/lucide/package/font/lucide.ttf" --unicodes="$CPS" --layout-features= --drop-tables+=GSUB,GPOS --no-hinting --name-IDs="*" --output-file=lucide.ttf
ls -la "$OUT"
