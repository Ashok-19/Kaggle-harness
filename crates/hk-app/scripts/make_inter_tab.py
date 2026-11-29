#!/usr/bin/env python3
"""Make "Inter Tab": a renamed copy of Inter with tabular figures baked into the cmap.

iced's `Font` carries no OpenType features, so `ui::num` gets aligned digits from a separate
family whose default digit glyphs already are the `tnum` ones (what `pyftfeatfreeze -f tnum`
does). Usage: make_inter_tab.py IN.ttf OUT.ttf
Run with fontTools >= 4 on the path (`python3 -P`, the user site has it). Subset afterwards.
"""
import sys
from fontTools.ttLib import TTFont

FAMILY = "Inter Tab"


def tnum_map(font):
    """glyph -> tnum glyph, from every single-substitution lookup under the `tnum` feature."""
    gsub = font["GSUB"].table
    lookups = set()
    for fr in gsub.FeatureList.FeatureRecord:
        if fr.FeatureTag == "tnum":
            lookups.update(fr.Feature.LookupListIndex)
    out = {}
    for i in sorted(lookups):
        lk = gsub.LookupList.Lookup[i]
        for st in lk.SubTable:
            if lk.LookupType == 7:  # extension
                st = st.ExtSubTable
            if hasattr(st, "mapping"):
                out.update(st.mapping)
    return out


def main(src, dst):
    font = TTFont(src)
    m = tnum_map(font)
    if not m:
        sys.exit("no tnum lookups found")
    n = 0
    for table in font["cmap"].tables:
        for cp, g in list(table.cmap.items()):
            if g in m:
                table.cmap[cp] = m[g]
                n += 1
    name = font["name"]
    sub = name.getDebugName(17) or name.getDebugName(2) or "Regular"
    for rec in name.names:
        if rec.nameID in (1, 16):
            fam = FAMILY if rec.nameID == 16 or sub in ("Regular", "Italic", "Bold", "Bold Italic") else f"{FAMILY} {sub}"
            rec.string = fam
        elif rec.nameID == 4:
            rec.string = f"{FAMILY} {sub}"
        elif rec.nameID == 6:
            rec.string = f"{FAMILY.replace(' ', '')}-{sub.replace(' ', '')}"
        elif rec.nameID == 3:
            rec.string = f"{FAMILY.replace(' ', '')}-{sub.replace(' ', '')};tnum"
    if "CFF " in font:
        sys.exit("CFF not handled")
    font.save(dst)
    print(f"{dst}: remapped {n} cmap entries to tnum glyphs, family '{FAMILY}' ({sub})")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
