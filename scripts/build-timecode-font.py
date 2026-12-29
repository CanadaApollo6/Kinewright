# /// script
# dependencies = ["fonttools==4.61.1"]
# ///
"""Regenerate the bundled clock face with `uv run scripts/build-timecode-font.py`.

Inter Medium 4.001, SIL OFL 1.1 (assets/licenses/Inter-OFL.txt).
egui 0.35 cannot select OpenType features. Map Inter's tabular figures
(tnum) and raised tabular colon (case, then tnum) directly into the cmap.
"""

from hashlib import sha256
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont


fonts = Path(__file__).resolve().parents[1] / "crates/kinewright-app/assets/fonts"
source = fonts / "Inter-Medium.ttf"
digest = "97ad806f526e41546d46365bb3a393145f75b7b1568913db74549ad8b8dba872"
if sha256(source.read_bytes()).hexdigest() != digest:
    raise ValueError("Inter Medium changed. Check the case and tnum glyph names.")

font = TTFont(source, recalcTimestamp=False)
cmap = font.getBestCmap()
figures = {ord(c): cmap[ord(c)] + ".tf" for c in "0123456789."}
figures[ord(":")] = "colon.case.tf"
for table in font["cmap"].tables:
    if table.isUnicode():
        table.cmap.update(figures)

options = subset.Options()
options.drop_tables.extend(["GDEF", "GPOS", "GSUB"])
options.name_IDs.extend([13, 14])
subsetter = subset.Subsetter(options)
subsetter.populate(unicodes=figures)
subsetter.subset(font)

for record in font["name"].names:
    if record.nameID in (1, 4):
        record.string = "Kinewright Time Medium"
    elif record.nameID in (3, 6):
        record.string = "KinewrightTime-Medium"

font.save(fonts / "KinewrightTime-Medium.ttf")
