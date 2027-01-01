"""Draws the HomePod icons and writes every size of them: python tools/make-icons.py (needs numpy and Pillow).

The speakers are small 3D models made here, not pictures from Apple. Besides the icons PodBridge uses, every HomePod in
every color goes to dist/icons.
"""
import io
import struct
from collections import namedtuple
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

ROOT = Path(__file__).resolve().parent.parent
SIZE = 768
# The outline is r^side + |z / height|^end = 1, cut off at the bottom and at the touch surface. `tilt`: seen slightly from
# above, so the touch surface shows. `view`: half the width of the picture.
Shape = namedtuple("Shape", "side end height top top_radius bottom tilt view")
MINI = Shape(2, 2.15, 0.93, 0.79, 0.50, -0.85, 24, 1.02)
STANDARD = Shape(3.2, 3.6, 1.20, 1.13, 0.60, -1.15, 20, 1.26)

WHITE, MIDNIGHT = (0.985, 0.985, 1.0), (0.235, 0.245, 0.265)
ICONS = {
    "HomePod": (STANDARD, {"white": WHITE, "midnight": MIDNIGHT}),
    "HomePod-mini": (MINI, {
        "white": WHITE, "midnight": MIDNIGHT, "blue": (0.16, 0.41, 0.55), "orange": (1.0, 0.42, 0.24),
        "yellow": (1.0, 0.78, 0.13),
    }),
    "HomePod-mini-2": (MINI, {
        "white": WHITE, "midnight": MIDNIGHT, "blue": (0.29, 0.44, 0.67), "green": (0.28, 0.55, 0.40),
        "pink": (0.97, 0.80, 0.80), "red": (0.96, 0.07, 0.15),
    }),
}


def render(strands, shape, fabrics):
    """The speaker as RGBA in each color; `strands` is the number of threads around it, 0 for plain fabric."""
    side, end, height, top_z, top_radius, bottom, tilt, view = shape

    def inside(r, z):
        body = r**side + np.abs(z / height) ** end < 1
        return body & (z > bottom) & ((r > top_radius) | (z < top_z))

    axis = (np.arange(SIZE) + 0.5) / SIZE * 2 - 1
    sx, sy = np.meshgrid(axis * view, -axis * view)
    cos, sin = np.cos(np.radians(tilt)), np.sin(np.radians(tilt))
    # A ray per pixel: x to the right, y away from the viewer, z up.
    at = lambda t: (sx, sy * sin + t * cos, sy * cos - t * sin)
    hit = np.full(sx.shape, np.inf)
    step = 0.04
    for t in np.arange(-1.4 * view / MINI.view, 1.4 * view / MINI.view, step):
        x, y, z = at(t)
        hit = np.where(np.isinf(hit) & inside(np.hypot(x, y), z), t, hit)
    solid = np.isfinite(hit)
    far = np.where(solid, hit, 0.0)
    near = far - step
    for _ in range(12):
        middle = (near + far) / 2
        x, y, z = at(middle)
        now = inside(np.hypot(x, y), z)
        near, far = np.where(now, near, middle), np.where(now, middle, far)
    x, y, z = at(far)
    r = np.maximum(np.hypot(x, y), 1e-6)

    top = (r < top_radius) & (z > top_z - 0.01)
    nr, nz = side * r ** (side - 1), end / height * np.sign(z) * np.abs(z / height) ** (end - 1)
    length = np.hypot(nr, nz)
    nx, ny, nz = nr * x / r / length, nr * y / r / length, nz / length
    facing = np.clip(-ny * cos + nz * sin, 0, 1)
    light = np.clip(nx * -0.42 + ny * -0.55 + nz * 0.72, -1, 1)
    shade = 0.70 + 0.30 * light
    shade *= 0.80 + 0.20 * np.clip((z - bottom) / 0.6, 0, 1)  # darker towards the table
    shade *= 0.80 + 0.20 * np.clip(facing / 0.45, 0, 1)

    if strands:
        # Two sets of threads that cross in diamonds.
        around = np.arctan2(x, -y) / (2 * np.pi) * strands
        along = (np.arcsin(np.clip(z / height, -1, 1)) if shape is MINI else z + np.sign(z) * (1 - r)) / (2 * np.pi) * strands * 0.8
        distance = lambda v: np.abs(v - np.round(v)) * 2
        thread = np.minimum(distance(around + along), distance(around - along))
        hole = np.clip((thread - 0.34) / 0.2, 0, 1)
        shade *= 1 - 0.46 * hole * np.clip(facing * 1.3 - 0.1, 0, 1)

    # The touch surface, lit in colors from its center.
    radius = r / top_radius
    turn = np.arctan2(y, x)
    lights = [(0.3, (0.20, 0.75, 1.00)), (1.9, (0.45, 0.35, 1.00)), (3.5, (1.00, 0.25, 0.65)), (5.0, (1.00, 0.55, 0.30))]
    weights = [np.exp(2.2 * np.cos(turn - angle)) for angle, _ in lights]
    hue = sum(w[..., None] * np.array(c) for w, (_, c) in zip(weights, lights)) / sum(weights)[..., None]
    white = np.exp(-((radius / 0.26) ** 2))[..., None]
    hue = hue * (1 - white) + white
    glow = (1 / (1 + np.exp((radius - 0.70) / 0.075)))[..., None]
    glass = np.array([0.93, 0.93, 0.95]) * (1 - 0.22 * np.clip((radius - 0.90) / 0.1, 0, 1))[..., None]
    surface = glass * (1 - glow) + hue * glow

    def picture(fabric):
        color = np.where(top[..., None], surface, shade[..., None] * np.array(fabric))
        rgba = np.dstack([np.clip(color, 0, 1), solid])
        return Image.fromarray((rgba * 255).round().astype(np.uint8), "RGBA")

    return {name: picture(fabric) for name, fabric in fabrics.items()}


def icon(models, size):
    model = models[64 if size >= 128 else 36 if size >= 48 else 0]
    # Premultiplied while scaling, so the transparent surroundings do not darken the edge.
    return model.convert("RGBa").resize((size, size), Image.Resampling.BOX if size >= 128 else Image.Resampling.LANCZOS).convert("RGBA")


def app_icon(models, size):
    """The speaker on a gray tile, which stands out from light and dark backgrounds alike."""
    down, across = np.mgrid[0:SIZE, 0:SIZE] / (SIZE - 1)
    blend = ((down + across) / 2)[..., None]
    color = np.array([118, 127, 146]) * (1 - blend) + np.array([66, 72, 87]) * blend
    tile = Image.fromarray(color.round().astype(np.uint8), "RGB").convert("RGBA")
    large = size >= 48
    if large:
        shadow = Image.new("RGBA", tile.size)
        ImageDraw.Draw(shadow).ellipse([SIZE * v for v in (0.25, 0.79, 0.75, 0.90)], fill=(0, 0, 0, 130))
        tile.alpha_composite(shadow.filter(ImageFilter.GaussianBlur(SIZE * 0.03)))
    shape = Image.new("L", tile.size)
    ImageDraw.Draw(shape).rounded_rectangle([0, 0, SIZE - 1, SIZE - 1], SIZE * 0.22, fill=255)
    tile.putalpha(shape)
    tile = tile.convert("RGBa").resize((size, size), Image.Resampling.BOX).convert("RGBA")
    # Larger in small icons, and an even margin keeps it centered.
    speaker = round(size * (0.76 if large else 0.88))
    speaker -= (size - speaker) % 2
    tile.alpha_composite(icon(models, speaker), ((size - speaker) // 2,) * 2)
    return tile


def png(models, size, draw=icon):
    data = io.BytesIO()
    draw(models, size).save(data, "PNG", optimize=True)
    return data.getvalue()


def ico(models, draw=icon):
    sizes = [16, 20, 24, 32, 40, 48, 64, 256]
    images = [png(models, size, draw) for size in sizes]
    header, offset = struct.pack("<HHH", 0, 1, len(sizes)), 6 + 16 * len(sizes)
    for size, data in zip(sizes, images):
        header += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    return header + b"".join(images)


def main():
    every_color = ROOT / "dist/icons"
    every_color.mkdir(parents=True, exist_ok=True)
    speakers = {}
    for name, (shape, fabrics) in ICONS.items():
        # Threads finer than a few pixels only turn into noise, so small icons have fewer or none.
        by_strands = {strands: render(strands, shape, fabrics) for strands in (0, 36, 64)}
        for color in fabrics:
            models = {strands: pictures[color] for strands, pictures in by_strands.items()}
            speakers[name, color] = models
            (every_color / f"{name}-{color}.ico").write_bytes(ico(models))
            (every_color / f"{name}-{color}.png").write_bytes(png(models, 512))

    white = speakers["HomePod", "white"]
    (ROOT / "app.ico").write_bytes(ico(white, app_icon))
    (ROOT / "rust/setup/logo.png").write_bytes(png(white, 256, app_icon))
    for size in (16, 32, 48, 128):
        (ROOT / f"BrowserExtension/icons/{size}.png").write_bytes(png(white, size, app_icon))
    # Raw pixels for the panel, the volume pop-up and the tray icon, which scale them themselves (rust/src/ui/glyphs.rs).
    raw = ROOT / "rust/src/ui/homepods"
    raw.mkdir(exist_ok=True)
    for (name, color), models in speakers.items():
        if name == "HomePod-mini-2" and color in ("white", "midnight"):
            continue  # the same as the first mini
        small = models[0].convert("RGBa").resize((96, 96), Image.Resampling.BOX)
        (raw / f"{name}-{color}.rgba".lower()).write_bytes(small.tobytes())


main()
