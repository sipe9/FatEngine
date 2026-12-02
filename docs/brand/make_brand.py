"""Generates the FatEngine brand files: the icon (SVG, PNG, ICO) and the logo lockups.

Run from the repository root:

    uv run --no-project --with pillow --with fonttools python docs/brand/make_brand.py \
        --font path/to/AtkinsonHyperlegible-Bold.ttf

`--font` is only needed for the logo lockups (the wordmark is converted to outlines, so the font
is not committed). Without it, only the icon files are written. See docs/brand/README.md.
"""

from __future__ import annotations

import argparse
from io import BytesIO
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw

ROOT = Path(__file__).resolve().parents[2]
BRAND = ROOT / "docs" / "brand"
ICO_PATH = ROOT / "engine" / "platform" / "assets" / "fatengine.ico"

YELLOW = "#FFC400"
INK = "#141414"
DARK = "#121417"
WHITE = "#FFFFFF"
CREAM = "#F2E8CF"

# The mark on a 100x100 tile: rounded square, a heavy F and a square dot.
TILE_RADIUS = 14
STEM = (22, 18, 44, 82)
TOP_BAR = (22, 18, 78, 38)
MID_BAR = (22, 46, 64, 62)
DOT = (64, 66, 80, 82)

# Background variants: name -> (background or None, F color). On a background the tile is inset.
VARIANTS = {
    "": (None, INK),
    "-white": (WHITE, INK),
    "-dark": (DARK, DARK),
}
INSET = 0.14  # tile margin on the background variants, as a fraction of the side

# Hand-placed 16 px mark (rounding the 100-unit grid merges the dot into the middle bar).
MARK_16 = [(3, 3, 6, 13), (3, 3, 13, 6), (3, 7, 10, 9), (11, 11, 13, 13)]

ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]
PNG_SIZES = [1024, 256]
SUPERSAMPLE = 4

# Logo lockup, as on the design canvas (artboard "11 Block mark + Atkinson"): 132 px tile, 26 px
# gap, 72 px Atkinson Hyperlegible Bold, -1.5 px letter spacing, text centered on the tile.
LOCKUP_TILE = 132
LOCKUP_GAP = 26
FONT_SIZE = 72
LETTER_SPACING = -1.5
WORDMARK = "FatEngine"


def mark_svg(f_color: str) -> str:
    rects = "".join(
        f'<rect x="{x0}" y="{y0}" width="{x1 - x0}" height="{y1 - y0}" fill="{f_color}"/>'
        for x0, y0, x1, y1 in (STEM, TOP_BAR, MID_BAR, DOT)
    )
    return f'<rect width="100" height="100" rx="{TILE_RADIUS}" fill="{YELLOW}"/>{rects}'


def icon_svg(background: str | None, f_color: str) -> str:
    body = mark_svg(f_color)
    if background is not None:
        scale = 1 - 2 * INSET
        offset = INSET * 100
        body = (
            f'<rect width="100" height="100" fill="{background}"/>'
            f'<g transform="translate({offset:g} {offset:g}) scale({scale:g})">{body}</g>'
        )
    return (
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" role="img" '
        f'aria-label="FatEngine">{body}</svg>\n'
    )


def snapped_mark(size: int, origin: int, tile: int) -> list[tuple[int, int, int, int]]:
    """The F and dot in pixels, edges on the pixel grid."""
    if tile == 16:
        return [(origin + a, origin + b, origin + c, origin + d) for a, b, c, d in MARK_16]
    k = tile / 100

    def px(v: float) -> int:
        return origin + round(v * k)

    rects = [(px(x0), px(y0), px(x1), px(y1)) for x0, y0, x1, y1 in (STEM, TOP_BAR, MID_BAR)]
    side = max(1, round((DOT[2] - DOT[0]) * k))
    right, bottom = px(DOT[2]), px(DOT[3])
    rects.append((right - side, bottom - side, right, bottom))
    return rects


def icon_png(size: int, background: str | None, f_color: str) -> Image.Image:
    ss = SUPERSAMPLE
    origin = round(INSET * size) if background is not None else 0
    tile = size - 2 * origin
    img = Image.new("RGBA", (size * ss, size * ss), background or (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)
    draw.rounded_rectangle(
        (origin * ss, origin * ss, (origin + tile) * ss - 1, (origin + tile) * ss - 1),
        radius=TILE_RADIUS / 100 * tile * ss,
        fill=YELLOW,
    )
    for x0, y0, x1, y1 in snapped_mark(size, origin, tile):
        draw.rectangle((x0 * ss, y0 * ss, x1 * ss - 1, y1 * ss - 1), fill=f_color)
    return img.reduce(ss)


def write_icons() -> list[Path]:
    written = []
    for suffix, (background, f_color) in VARIANTS.items():
        svg = BRAND / f"fatengine-icon{suffix}.svg"
        svg.write_text(icon_svg(background, f_color), encoding="utf-8", newline="\n")
        written.append(svg)
        for size in PNG_SIZES:
            png = BRAND / f"fatengine-icon{suffix}-{size}.png"
            icon_png(size, background, f_color).save(png, optimize=True)
            written.append(png)
    frames = [icon_png(s, None, INK) for s in ICO_SIZES]
    ICO_PATH.parent.mkdir(parents=True, exist_ok=True)
    frames[-1].save(
        ICO_PATH, format="ICO", sizes=[(s, s) for s in ICO_SIZES], append_images=frames[:-1]
    )
    written.append(ICO_PATH)
    return written


# --- Logo lockups ---------------------------------------------------------------------------


def pair_kerning(font, left: str, right: str) -> int:
    """Horizontal kerning from the font's GPOS 'kern' pair lookups, in font units."""
    gpos = font["GPOS"].table
    lookups = {
        i
        for rec in gpos.FeatureList.FeatureRecord
        if rec.FeatureTag == "kern"
        for i in rec.Feature.LookupListIndex
    }
    total = 0
    for index in sorted(lookups):
        lookup = gpos.LookupList.Lookup[index]
        if lookup.LookupType != 2:
            continue
        for sub in lookup.SubTable:
            if left not in sub.Coverage.glyphs:
                continue
            value = None
            if sub.Format == 1:
                pair_set = sub.PairSet[sub.Coverage.glyphs.index(left)]
                for rec in pair_set.PairValueRecord:
                    if rec.SecondGlyph == right:
                        value = rec.Value1
                        break
            else:
                c1 = sub.ClassDef1.classDefs.get(left, 0)
                c2 = sub.ClassDef2.classDefs.get(right, 0)
                value = sub.Class1Record[c1].Class2Record[c2].Value1
            if value is not None:
                total += getattr(value, "XAdvance", 0) or 0
                break  # the first subtable that covers the pair applies
    return total


def wordmark_layout(font_path: Path):
    """Glyph names and pen positions (px) for the wordmark, plus the baseline (px)."""
    from fontTools.ttLib import TTFont  # noqa: PLC0415

    font = TTFont(font_path)
    upm = font["head"].unitsPerEm
    scale = FONT_SIZE / upm
    cmap = font.getBestCmap()
    glyphs = [cmap[ord(c)] for c in WORDMARK]
    hmtx = font["hmtx"]
    x = LOCKUP_TILE + LOCKUP_GAP
    placed = []
    for i, name in enumerate(glyphs):
        placed.append((name, x))
        x += hmtx[name][0] * scale + LETTER_SPACING
        if i + 1 < len(glyphs):
            x += pair_kerning(font, name, glyphs[i + 1]) * scale
    # line-height 1, centered on the tile: same baseline as the browser's line box.
    os2 = font["OS/2"]
    ascent, descent = os2.sTypoAscender * scale, -os2.sTypoDescender * scale
    line_top = (LOCKUP_TILE - FONT_SIZE) / 2
    baseline = line_top + (FONT_SIZE - (ascent + descent)) / 2 + ascent
    return font, scale, placed, baseline


def wordmark_path(font, scale: float, placed, baseline: float) -> tuple[str, float]:
    from fontTools.pens.boundsPen import BoundsPen  # noqa: PLC0415
    from fontTools.pens.svgPathPen import SVGPathPen  # noqa: PLC0415
    from fontTools.pens.transformPen import TransformPen  # noqa: PLC0415

    glyph_set = font.getGlyphSet()
    svg_pen = SVGPathPen(glyph_set, ntos=lambda v: f"{v:.2f}".rstrip("0").rstrip("."))
    bounds = BoundsPen(glyph_set)
    for name, x in placed:
        transform = (scale, 0, 0, -scale, x, baseline)
        glyph_set[name].draw(TransformPen(svg_pen, transform))
        glyph_set[name].draw(TransformPen(bounds, transform))
    right = bounds.bounds[2] if bounds.bounds else LOCKUP_TILE
    return svg_pen.getCommands(), right


class _FlattenPen:
    """Collects glyph contours as polygons (curves flattened), in lockup px."""

    def __init__(self, transform: tuple[float, ...]) -> None:
        from fontTools.pens.basePen import BasePen  # noqa: PLC0415

        outer = self
        self.contours: list[list[tuple[float, float]]] = []
        a, _, _, d, e, f = transform

        def tx(p: tuple[float, float]) -> tuple[float, float]:
            return (a * p[0] + e, d * p[1] + f)

        class Pen(BasePen):
            def _moveTo(self, pt):
                outer.contours.append([tx(pt)])
                self._cur = pt

            def _lineTo(self, pt):
                outer.contours[-1].append(tx(pt))
                self._cur = pt

            def _curveToOne(self, p1, p2, p3):
                p0 = self._cur
                for i in range(1, 17):
                    t = i / 16
                    u = 1 - t
                    pt = (
                        u**3 * p0[0] + 3 * u * u * t * p1[0] + 3 * u * t * t * p2[0] + t**3 * p3[0],
                        u**3 * p0[1] + 3 * u * u * t * p1[1] + 3 * u * t * t * p2[1] + t**3 * p3[1],
                    )
                    outer.contours[-1].append(tx(pt))
                self._cur = p3

            def _qCurveToOne(self, p1, p2):
                p0 = self._cur
                for i in range(1, 13):
                    t = i / 12
                    u = 1 - t
                    pt = (
                        u * u * p0[0] + 2 * u * t * p1[0] + t * t * p2[0],
                        u * u * p0[1] + 2 * u * t * p1[1] + t * t * p2[1],
                    )
                    outer.contours[-1].append(tx(pt))
                self._cur = p2

            def _closePath(self):
                pass

        self.pen_type = Pen


def lockup_png(  # noqa: PLR0917
    font, scale, placed, baseline, width: float, text: str, f_color: str, px_scale: float
) -> Image.Image:
    ss = SUPERSAMPLE
    k = px_scale * ss
    w, h = round(width * px_scale), round(LOCKUP_TILE * px_scale)
    canvas = Image.new("RGBA", (w * ss, h * ss), (0, 0, 0, 0))
    draw = ImageDraw.Draw(canvas)
    t = LOCKUP_TILE / 100 * k
    draw.rounded_rectangle((0, 0, 100 * t - 1, 100 * t - 1), radius=TILE_RADIUS * t, fill=YELLOW)
    for x0, y0, x1, y1 in (STEM, TOP_BAR, MID_BAR, DOT):
        draw.rectangle((x0 * t, y0 * t, x1 * t - 1, y1 * t - 1), fill=f_color)
    # Even-odd fill of the glyph contours: XOR each contour into a mask.
    glyph_set = font.getGlyphSet()
    mask = Image.new("1", canvas.size, 0)
    for name, x in placed:
        collector = _FlattenPen((scale * k, 0, 0, -scale * k, x * k, baseline * k))
        glyph_set[name].draw(collector.pen_type(glyph_set))
        for contour in collector.contours:
            if len(contour) < 3:
                continue
            one = Image.new("1", canvas.size, 0)
            ImageDraw.Draw(one).polygon(contour, fill=1)
            mask = ImageChops.logical_xor(mask, one)
    canvas.paste(Image.new("RGBA", canvas.size, text), (0, 0), mask.convert("L"))
    return canvas.reduce(ss)


def write_logos(font_path: Path) -> list[Path]:
    font, scale, placed, baseline = wordmark_layout(font_path)
    path, right = wordmark_path(font, scale, placed, baseline)
    width = round(right + 0.5, 2)
    written = []
    for suffix, text, f_color in (("-light", INK, INK), ("-dark", CREAM, DARK)):
        tile = f'<g transform="scale({LOCKUP_TILE / 100:g})">{mark_svg(f_color)}</g>'
        svg = (
            f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width:g} {LOCKUP_TILE}" '
            f'role="img" aria-label="FatEngine">{tile}<path d="{path}" fill="{text}"/></svg>\n'
        )
        out = BRAND / f"fatengine-logo{suffix}.svg"
        out.write_text(svg, encoding="utf-8", newline="\n")
        written.append(out)
        png = BRAND / f"fatengine-logo{suffix}.png"
        lockup_png(font, scale, placed, baseline, width, text, f_color, 4.0).save(
            png, optimize=True
        )
        written.append(png)
    return written


def write_preview(path: Path) -> None:
    """A contact sheet of every icon size on light and dark, for checking by eye."""
    sizes = ICO_SIZES
    pad = 16
    cell = 256 + pad
    sheet = Image.new("RGBA", (cell * len(sizes) + pad, 2 * cell + pad), "#888888")
    for row, bg in enumerate(("#F2F1EC", DARK)):
        for col, s in enumerate(sizes):
            x, y = pad + col * cell, pad + row * cell
            sheet.paste(Image.new("RGBA", (256, 256), bg), (x, y))
            icon = icon_png(s, None, INK)
            zoom = icon.resize((s * (256 // s), s * (256 // s)), Image.NEAREST) if s < 256 else icon
            sheet.alpha_composite(zoom, (x, y))
    buf = BytesIO()
    sheet.save(buf, "PNG")
    path.write_bytes(buf.getvalue())


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--font", type=Path, help="AtkinsonHyperlegible-Bold.ttf, for the logos")
    parser.add_argument("--preview", type=Path, help="also write an icon contact sheet here")
    args = parser.parse_args()
    written = write_icons()
    if args.font:
        written += write_logos(args.font)
    else:
        print("no --font: skipped the logo lockups")
    if args.preview:
        write_preview(args.preview)
        written.append(args.preview)
    for p in written:
        print(p.relative_to(ROOT) if p.is_relative_to(ROOT) else p)


if __name__ == "__main__":
    main()
