"""Draws crates/oa-ui/ui/images/shadow.png, the soft shadow drawn behind cards, menus and dialogs.

The image is shown with nine-slice scaling, so one small picture fits every card size and
nothing is blurred while the app runs. Run again after changing the numbers below.
"""
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

MARGIN = 24   # how far the shadow reaches past the card
RADIUS = 12   # Theme.radius-card
CENTRE = 8    # stretched middle part
ALPHA = 0x66  # darkest shadow; each user lowers it with `opacity`

side = 2 * (MARGIN + RADIUS) + CENTRE
mask = Image.new("L", (side, side), 0)
ImageDraw.Draw(mask).rounded_rectangle(
    (MARGIN, MARGIN, side - MARGIN - 1, side - MARGIN - 1), radius=RADIUS, fill=ALPHA)
mask = mask.filter(ImageFilter.GaussianBlur(MARGIN / 2.5))
shadow = Image.new("RGBA", (side, side), (0, 0, 0, 0))
shadow.putalpha(mask)
out = Path(__file__).resolve().parents[2] / "crates/oa-ui/ui/images/shadow.png"
out.parent.mkdir(exist_ok=True)
shadow.save(out, optimize=True)
print(out, side, "px, nine-slice", MARGIN + RADIUS)
