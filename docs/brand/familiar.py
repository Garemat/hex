"""hex's familiar: the app icon, drawn as pixel art.

Two hand-placed grids, 32x32 (the icon) and 16x16 (taskbars and tabs),
are scaled up with nearest-neighbour so every pixel stays square. Linux
and Windows get the familiar on its own; macOS gets it on a rounded
square, as Apple's icons expect.

    python3 docs/brand/familiar.py      # from the repo root; needs Pillow

writes app/src-tauri/icons/* and docs/brand/familiar.png (the README's).
"""

from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[2]
ICONS = ROOT / "app/src-tauri/icons"
BRAND = ROOT / "docs/brand"

PALETTE = {
    "line": (74, 58, 120),  # outline
    "body": (196, 167, 245),  # lilac
    "shade": (150, 122, 214),  # lower-right edge
    "hi": (236, 226, 255),  # glint
    "eye": (27, 24, 38),
    "amber": (232, 153, 92),  # sparkle
    "glow": (255, 214, 150),  # sparkle's centre
}
PLATE = (21, 22, 25)  # hex's window colour, behind the macOS icon


def hexagon(n):
    """A flat-topped hexagon with clean 1:2 pixel steps on its slants."""
    top, half, edge = (6, 10, 8) if n == 32 else (3, 5, 4)
    cells = set()
    for i in range(2 * half):
        d = min(i, 2 * half - 1 - i)  # rows from the nearer flat edge
        w = edge + (d + 1) // 2
        cells.update((x, top + i) for x in range(n // 2 - w, n // 2 + w))
    return cells


def block(x, y, w, h, k):
    return [(x + i, y + j, k) for i in range(w) for j in range(h)]


def features(n):
    if n == 16:
        eyes = block(5, 7, 1, 2, "eye") + block(9, 8, 2, 1, "eye")  # open, winking
        glint = [(4, 5, "hi")]
        spark = [(13, 2, "amber"), (12, 3, "amber"), (13, 3, "glow"), (14, 3, "amber"), (13, 4, "amber")]
        return eyes + glint + spark
    eyes = block(10, 13, 2, 5, "eye") + block(18, 16, 4, 2, "eye")
    glint = block(8, 9, 2, 1, "hi") + block(7, 10, 1, 2, "hi")
    spark = [(27, 5, "glow")] + [
        (27 + dx * d, 5 + dy * d, "amber") for d in (1, 2) for dx, dy in ((1, 0), (-1, 0), (0, 1), (0, -1))
    ]
    return eyes + glint + spark


def sprite(n):
    """The familiar alone on an n x n grid, cropped to fill it."""
    img = Image.new("RGBA", (n, n))
    px = img.load()
    body = hexagon(n)
    for x, y in body:
        edge = any((x + dx, y + dy) not in body for dx, dy in ((1, 0), (-1, 0), (0, 1), (0, -1)))
        px[x, y] = PALETTE["line" if edge else "body"] + (255,)
    for x, y in body:
        if px[x, y][:3] == PALETTE["body"] and any(
            q in body and px[q][:3] == PALETTE["line"] for q in ((x + 1, y), (x, y + 1), (x + 1, y + 1))
        ):
            px[x, y] = PALETTE["shade"] + (255,)
    for x, y, k in features(n):
        px[x, y] = PALETTE[k] + (255,)
    # Fill the frame, as other apps' icons do: crop, then centre.
    art = img.crop(img.getbbox())
    out = Image.new("RGBA", (n, n))
    out.paste(art, ((n - art.width) // 2, (n - art.height) // 2))
    return out


def at(size, plate=False):
    """The icon at `size` px: exact pixels where the grid divides it."""
    grid = 16 if size < 32 else 32
    if plate:
        big = Image.new("RGBA", (1024, 1024))
        ImageDraw.Draw(big).rounded_rectangle((100, 100, 923, 923), radius=185, fill=PLATE + (255,))
        art = sprite(32).resize((640, 640), Image.NEAREST)
        big.alpha_composite(art, (192, 192))
        return big.resize((size, size), Image.LANCZOS)
    s = sprite(grid)
    if size % grid == 0:
        return s.resize((size, size), Image.NEAREST)
    k = -(-size // grid)  # scale up past it, then down: soft, not lumpy
    return s.resize((grid * k, grid * k), Image.NEAREST).resize((size, size), Image.LANCZOS)


def main():
    for name, size in [
        ("32x32.png", 32),
        ("64x64.png", 64),
        ("128x128.png", 128),
        ("128x128@2x.png", 256),
        ("icon.png", 512),
        ("Square30x30Logo.png", 30),
        ("Square44x44Logo.png", 44),
        ("Square71x71Logo.png", 71),
        ("Square89x89Logo.png", 89),
        ("Square107x107Logo.png", 107),
        ("Square142x142Logo.png", 142),
        ("Square150x150Logo.png", 150),
        ("Square284x284Logo.png", 284),
        ("Square310x310Logo.png", 310),
        ("StoreLogo.png", 50),
    ]:
        at(size).save(ICONS / name)
    sizes = [16, 24, 32, 48, 64, 128, 256]
    frames = [at(s) for s in sizes]
    frames[-1].save(ICONS / "icon.ico", sizes=[(s, s) for s in sizes], append_images=frames[:-1])
    mac = [at(s, plate=True) for s in (16, 32, 64, 128, 256, 512, 1024)]
    mac[-1].save(ICONS / "icon.icns", append_images=mac[:-1])
    at(256).save(BRAND / "familiar.png")
    print("icons written")


if __name__ == "__main__":
    main()
