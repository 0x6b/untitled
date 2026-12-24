# /// script
# dependencies = ["cairosvg==2.9.1", "pillow==13.0.0"]
# ///
"""Regenerate the checked-in macOS icon after changing untitled.svg."""

from io import BytesIO
from pathlib import Path

import cairosvg
from PIL import Image

icon = Path(__file__).resolve().parents[1] / "assets/icon/untitled.svg"
png = cairosvg.svg2png(url=str(icon), output_width=1024, output_height=1024)
Image.open(BytesIO(png)).save(icon.with_suffix(".icns"))
