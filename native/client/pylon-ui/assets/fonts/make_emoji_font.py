"""Makes PylonEmoji.ttf from InterVariable.ttf (needs fontTools):

    python3 make_emoji_font.py InterVariable.ttf PylonEmoji.ttf

The result is Inter with every glyph removed but "m", under a name of its own. src/fonts.rs says
what it is for.
"""
import sys
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer
from fontTools import subset
f = TTFont(sys.argv[1])
f = instancer.instantiateVariableFont(f, {"wght": 400, "opsz": 14})
o = subset.Options(); o.layout_features = []; o.hinting = False; o.name_IDs = [0, 1, 2, 4, 6, 13, 14]; o.notdef_outline = True
s = subset.Subsetter(o); s.populate(text="m"); s.subset(f)
n = f["name"]
for i, v in ((1, "Pylon Emoji"), (2, "Regular"), (4, "Pylon Emoji Regular"), (6, "PylonEmoji-Regular")):
    n.removeNames(nameID=i); n.setName(v, i, 3, 1, 0x409)
for t in ("STAT", "MVAR", "HVAR"):
    if t in f: del f[t]
f.save(sys.argv[2])
