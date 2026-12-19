"""Generate the frecov logo files from one geometry (docs/design, concept A "returning corner").

    python assets/make_logo.py

Writes assets/logo/*.svg, assets/logo/icon-<size>.png, assets/icon.png (256) and
assets/frecov.ico. Sizes of 32 px and below use the solid body (no inner detail), as the
design specifies. Needs Pillow.
"""
from pathlib import Path
from PIL import Image, ImageDraw

HERE = Path(__file__).parent
OUT = HERE / "logo"
WHITE, ICE, INK, ICE_LIGHT = "#F2F5F7", "#9CCFE0", "#05070A", "#2F7F96"

# Geometry in a 272 x 270 box: body 246 square (top-right corner cut), 29 thick,
# 45 square data block, and the 108 corner piece on its way back.
BODY = [(0, 0), (125, 0), (246, 121), (246, 246), (0, 246)]
T = 29
HOLE = [(T, T), (125 - T * 0.41, T), (246 - T, 121 + T * 0.41), (246 - T, 246 - T), (T, 246 - T)]
BLOCK = (59, 149, 104, 194)
PIECE = [(164, -24), (272, -24), (272, 84)]
VIEW = (0, -24, 272, 270)  # x, y, w, h


def pts(poly):
    return " ".join(f"{x:g},{y:g}" for x, y in poly)


def svg(body, piece, solid=False, bg=None):
    x, y, w, h = VIEW
    d = f"M{pts(BODY)}Z"
    if not solid:
        d += f" M{pts(HOLE)}Z"
    parts = [f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x} {y} {w} {h}">']
    if bg:
        parts.append(f'<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="{bg}"/>')
    parts.append(f'<path fill="{body}" fill-rule="evenodd" d="{d.replace(" M", "Z M").replace("ZZ", "Z")}"/>')
    if not solid:
        x0, y0, x1, y1 = BLOCK
        parts.append(f'<rect x="{x0}" y="{y0}" width="{x1 - x0}" height="{y1 - y0}" fill="{body}"/>')
    parts.append(f'<polygon fill="{piece}" points="{pts(PIECE)}"/>')
    parts.append("</svg>")
    return "\n".join(parts) + "\n"


def render(size, body=WHITE, piece=ICE, solid=None, pad=0.06):
    solid = size <= 32 if solid is None else solid
    ss = 8
    n = size * ss
    im = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    dr = ImageDraw.Draw(im)
    x, y, w, h = VIEW
    k = n * (1 - 2 * pad) / max(w, h)
    ox = (n - w * k) / 2 - x * k
    oy = (n - h * k) / 2 - y * k
    q = lambda poly: [(ox + px * k, oy + py * k) for px, py in poly]
    dr.polygon(q(BODY), fill=body)
    if not solid:
        dr.polygon(q(HOLE), fill=(0, 0, 0, 0))
        x0, y0, x1, y1 = BLOCK
        dr.rectangle([ox + x0 * k, oy + y0 * k, ox + x1 * k, oy + y1 * k], fill=body)
    dr.polygon(q(PIECE), fill=piece)
    return im.resize((size, size), Image.LANCZOS)


def main():
    OUT.mkdir(exist_ok=True)
    (OUT / "frecov-mark.svg").write_text(svg(WHITE, ICE))
    (OUT / "frecov-mark-solid.svg").write_text(svg(WHITE, ICE, solid=True))
    (OUT / "frecov-mark-light.svg").write_text(svg(INK, ICE_LIGHT))
    (OUT / "frecov-mark-mono.svg").write_text(svg(WHITE, WHITE))
    (OUT / "frecov-mark-mono-light.svg").write_text(svg(INK, INK))
    sizes = [16, 24, 32, 48, 64, 128, 256]
    imgs = {s: render(s) for s in sizes}
    for s, im in imgs.items():
        im.save(OUT / f"icon-{s}.png")
    imgs[256].save(HERE / "icon.png")
    render(256, WHITE, WHITE).save(OUT / "icon-mono-256.png")
    render(256, INK, ICE_LIGHT).save(OUT / "icon-light-256.png")
    imgs[256].save(HERE / "frecov.ico", sizes=[(s, s) for s in sizes],
                   append_images=[imgs[s] for s in sizes[:-1]])
    print("wrote", OUT, HERE / "icon.png", HERE / "frecov.ico")


if __name__ == "__main__":
    main()
