# Bundled fonts

Compiled into `hk-app` with `include_bytes!` (`src/theme.rs`, `FONTS`) and registered at
startup (`src/main.rs`). Nothing is installed on the system. The user's font settings still
override the UI and code families; "Inter Tab" (aligned numbers) and the icon font are always used.

All files are subsets made by `scripts/build_fonts.sh` (pyftsubset, fontTools 4.63, no hinting).
Rebuild them from the upstream archives below with:

    crates/hk-app/scripts/build_fonts.sh DIR   # DIR holds the unpacked downloads

| File | Family | From | Version | Licence |
|---|---|---|---|---|
| Inter-Regular.ttf, Inter-Medium.ttf, Inter-SemiBold.ttf | Inter (400, 500, 600) | `extras/ttf/Inter-{Regular,Medium,SemiBold}.ttf` in https://github.com/rsms/inter/releases/download/v4.1/Inter-4.1.zip (sha256 `9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e`) | 4.1 | SIL OFL 1.1, `Inter-OFL.txt` |
| InterTab-Regular.ttf, InterTab-Medium.ttf | Inter Tab (400, 500) | the same Inter 4.1 files, with the `tnum` digits baked into the cmap and the family renamed by `scripts/make_inter_tab.py` | 4.1 | SIL OFL 1.1, `Inter-OFL.txt` (Inter declares no Reserved Font Name; the modified copy is renamed anyway) |
| JetBrainsMono-Regular.ttf | JetBrains Mono (400) | `fonts/ttf/JetBrainsMono-Regular.ttf` in https://github.com/JetBrains/JetBrainsMono/releases/download/v2.304/JetBrainsMono-2.304.zip (sha256 `6f6376c6ed2960ea8a963cd7387ec9d76e3f629125bc33d1fdcd7eb7012f7bbf`) | 2.304 | SIL OFL 1.1, `JetBrainsMono-OFL.txt` |
| lucide.ttf | lucide (icons) | `font/lucide.ttf` in https://registry.npmjs.org/lucide-static/-/lucide-static-1.83.0.tgz (sha256 `20633f31cfc397d1751fffad4c6a4122c7f9f6d52de049082224ba1fa4721f52`); codepoints from `font/codepoints.json` | 1.83.0 | ISC (parts MIT, from Feather), `Lucide-LICENSE.txt` |

Subset ranges:

- Inter and Inter Tab: Basic Latin, Latin-1, Latin Extended-A, general punctuation, € and ™,
  arrows, mathematical operators (including the minus sign U+2212), Miscellaneous Technical and
  Geometric Shapes. Inter keeps its default layout features plus `tnum` and `case` (the
  transcript asks cosmic-text for `tnum`); Inter Tab keeps `kern` only.
- JetBrains Mono: the same text ranges plus box drawing; `kern` only (no ligatures).
- Lucide: only the glyphs named between the `ICONS-BEGIN` / `ICONS-END` markers in
  `src/icons.rs` (73 icons); its GSUB ligature table is dropped (icons are looked up by
  codepoint).

Sizes: Inter 3 × ~70 KB, Inter Tab 2 × ~49 KB, JetBrains Mono 47 KB, Lucide 25 KB; about 380 KB
in all.
