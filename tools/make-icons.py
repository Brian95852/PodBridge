"""Draws the HomePod mini icon and writes every size of it: python tools/make-icons.py (needs numpy and Pillow).

The speaker is a small 3D model made here, not a picture from Apple.
"""
import io
import struct
from pathlib import Path

import numpy as np
from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
SIZE = 768
TILT = np.radians(24)  # seen slightly from above, so the touch surface shows
TOP, TOP_RADIUS, BOTTOM = 0.79, 0.50, -0.85


def inside(r, z):
    body = r**2 + np.abs(z / 0.93) ** 2.15 < 1
    return body & (z > BOTTOM) & ((r > TOP_RADIUS) | (z < TOP))


def render(strands):
    """The speaker as RGBA; `strands` is the number of threads around it, 0 for plain fabric."""
    axis = (np.arange(SIZE) + 0.5) / SIZE * 2 - 1
    sx, sy = np.meshgrid(axis * 1.02, -axis * 1.02)
    cos, sin = np.cos(TILT), np.sin(TILT)
    # A ray per pixel: x to the right, y away from the viewer, z up.
    at = lambda t: (sx, sy * sin + t * cos, sy * cos - t * sin)
    hit = np.full(sx.shape, np.inf)
    step = 0.04
    for t in np.arange(-1.4, 1.4, step):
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

    top = (r < TOP_RADIUS) & (z > TOP - 0.01)
    nr, nz = 2 * r, 2.15 / 0.93 * np.sign(z) * np.abs(z / 0.93) ** 1.15
    length = np.hypot(nr, nz)
    nx, ny, nz = nr * x / r / length, nr * y / r / length, nz / length
    facing = np.clip(-ny * cos + nz * sin, 0, 1)
    light = np.clip(nx * -0.42 + ny * -0.55 + nz * 0.72, -1, 1)
    shade = 0.70 + 0.30 * light
    shade *= 0.80 + 0.20 * np.clip((z - BOTTOM) / 0.6, 0, 1)  # darker towards the table
    shade *= 0.80 + 0.20 * np.clip(facing / 0.45, 0, 1)

    if strands:
        # Two sets of threads that cross in diamonds.
        around = np.arctan2(x, -y) / (2 * np.pi) * strands
        along = np.arcsin(np.clip(z / 0.93, -1, 1)) / (2 * np.pi) * strands * 0.8
        distance = lambda v: np.abs(v - np.round(v)) * 2
        thread = np.minimum(distance(around + along), distance(around - along))
        hole = np.clip((thread - 0.34) / 0.2, 0, 1)
        shade *= 1 - 0.46 * hole * np.clip(facing * 1.3 - 0.1, 0, 1)
    color = shade[..., None] * np.array([0.985, 0.985, 1.0])

    # The touch surface, lit in colors from its center.
    radius = r / TOP_RADIUS
    turn = np.arctan2(y, x)
    lights = [(0.3, (0.20, 0.75, 1.00)), (1.9, (0.45, 0.35, 1.00)), (3.5, (1.00, 0.25, 0.65)), (5.0, (1.00, 0.55, 0.30))]
    weights = [np.exp(2.2 * np.cos(turn - angle)) for angle, _ in lights]
    hue = sum(w[..., None] * np.array(c) for w, (_, c) in zip(weights, lights)) / sum(weights)[..., None]
    white = np.exp(-((radius / 0.26) ** 2))[..., None]
    hue = hue * (1 - white) + white
    glow = (1 / (1 + np.exp((radius - 0.70) / 0.075)))[..., None]
    glass = np.array([0.93, 0.93, 0.95]) * (1 - 0.22 * np.clip((radius - 0.90) / 0.1, 0, 1))[..., None]
    color = np.where(top[..., None], glass * (1 - glow) + hue * glow, color)

    rgba = np.dstack([np.clip(color, 0, 1), solid])
    return Image.fromarray((rgba * 255).round().astype(np.uint8), "RGBA")


def main():
    # Threads finer than a few pixels only turn into noise, so small icons have fewer or none.
    models = {strands: render(strands) for strands in (0, 36, 64)}

    def icon(size):
        model = models[64 if size >= 128 else 36 if size >= 48 else 0]
        # Premultiplied while scaling, so the transparent surroundings do not darken the edge.
        return model.convert("RGBa").resize((size, size), Image.Resampling.BOX if size >= 128 else Image.Resampling.LANCZOS).convert("RGBA")

    def png(size):
        data = io.BytesIO()
        icon(size).save(data, "PNG", optimize=True)
        return data.getvalue()

    sizes = [16, 20, 24, 32, 40, 48, 64, 256]
    images = [png(size) for size in sizes]
    header, offset = struct.pack("<HHH", 0, 1, len(sizes)), 6 + 16 * len(sizes)
    for size, data in zip(sizes, images):
        header += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    (ROOT / "app.ico").write_bytes(header + b"".join(images))
    (ROOT / "rust/setup/logo.png").write_bytes(images[-1])
    for size in (16, 32, 48, 128):
        (ROOT / f"BrowserExtension/icons/{size}.png").write_bytes(png(size))
    # Raw pixels for the panel and the tray icon, which scale it themselves (rust/src/ui/glyphs.rs).
    small = models[0].convert("RGBa").resize((96, 96), Image.Resampling.BOX)
    (ROOT / "rust/src/ui/homepod.rgba").write_bytes(small.tobytes())


main()
