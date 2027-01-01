"""Self-contained desktop for a private, disposable trial login."""

import json
from math import isqrt, sin
from pathlib import Path
from random import Random
import shlex
from struct import pack
import zlib


STYLE = """window#waybar {
    background: #101c35;
    color: #fff1db;
    font-family: sans-serif;
    font-size: 14px;
}
#custom-yambaru, #clock {
    padding: 0 16px;
}
#custom-yambaru {
    color: #91dfda;
    font-weight: bold;
}
"""


# A disposable login has no PAM locker setup. Keep a small, explicit keymap
# instead of exposing a lock shortcut that may not be able to authenticate.
KEYBOARD = """[keyboard]
bindings = [
    { code = 28, modifiers = ["super"], action = "spawn", command = ["foot"] },
    { code = 16, modifiers = ["super"], action = "close" },
    { code = 16, modifiers = ["super", "shift"], action = "quit" },
    { code = 57, modifiers = ["super"], action = "toggle-layout" },
    { code = 57, modifiers = ["super", "shift"], action = "toggle-floating" },
    { code = 33, modifiers = ["super"], action = "toggle-fullscreen" },
    { code = 104, modifiers = ["super"], action = "previous-workspace" },
    { code = 109, modifiers = ["super"], action = "next-workspace" },
    { code = 105, modifiers = ["super"], action = "focus-left" },
    { code = 106, modifiers = ["super"], action = "focus-right" },
]
"""


def waybar(connector):
    # An empty workspace need not have a keyboard output. Follow this monitor.
    command = shlex.join(["yam", "waybar", "--output", connector])
    return {
        "layer": "top",
        "position": "top",
        "exclusive": True,
        "height": 32,
        "modules-left": ["custom/yambaru"],
        "custom/yambaru": {"exec": command, "return-type": "json", "escape": True},
        "modules-right": ["clock"],
        "clock": {"format": "{:%a  %d %b   %H:%M}"},
    }


def chunk(kind, data):
    return pack(">I", len(data)) + kind + data + pack(">I", zlib.crc32(data, zlib.crc32(kind)))


def wallpaper():
    """Draw a moonlit mountain skyline as an indexed PNG."""
    width, height = 1280, 800
    sky = (16, 28, 53)
    horizon = (239, 151, 148)
    # One palette index per pixel; column zero is the PNG row filter byte.
    palette = bytearray()
    for shade in range(250):
        t = (shade / 249) ** 2
        palette.extend(round(a + (b - a) * t) for a, b in zip(sky, horizon))
    palette.extend(bytes.fromhex("ced9ef fff1db 101c35 193454 345170 696789"))
    stride = width + 1
    pixels = bytearray(stride * height)
    for y in range(height):
        start = y * stride + 1
        pixels[start:start + width] = bytes([min(249, y * 249 // 550)]) * width

    stars = Random(17)
    for _ in range(220):
        pixels[stars.randrange(350) * stride + stars.randrange(width) + 1] = 250
    for dy in range(-64, 65):
        radius = isqrt(64**2 - dy**2)
        center = (250 + dy) * stride + 929
        pixels[center - radius:center + radius + 1] = b"\xfb" * (2 * radius + 1)

    # Paint from the foreground up to the last visible edge of each farther ridge.
    for x in range(1, stride):
        bottom = height
        for shade, level in enumerate((654, 570, 502, 433), 252):
            u = x + level * 5
            edge = round(level + 65 * sin(u / 154) + 26 * sin(u / 57) + 8 * sin(u / 13))
            if edge < bottom:
                pixels[edge * stride + x:bottom * stride + x:stride] = bytes([shade]) * (bottom - edge)
                bottom = edge

    header = pack(">IIBBBBB", width, height, 8, 3, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"PLTE", bytes(palette))
            + chunk(b"IDAT", zlib.compress(pixels)) + chunk(b"IEND", b""))


def configure(root: Path, connector: str, scale: float, show_fps: bool) -> Path:
    """Write the trial to a fresh private directory without changing login defaults."""
    root = root.absolute()
    image = root / "mountains.png"
    background = root / "wpaperd.toml"
    bar = root / "waybar.json"
    style = root / "waybar.css"
    profile = root / "profile.toml"

    image.write_bytes(wallpaper())
    # JSON strings and arrays here are valid TOML; keep non-BMP characters literal.
    background.write_text(f'''[default]
path = {json.dumps(str(image), ensure_ascii=False)}
mode = "stretch"
initial-transition = false
''', encoding="utf-8")
    bar.write_text(json.dumps(waybar(connector), indent=2), encoding="utf-8")
    style.write_text(STYLE, encoding="utf-8")
    shell = [["wpaperd", "-c", str(background)], ["waybar", "-c", str(bar), "-s", str(style)]]
    profile.write_text(f'''version = 1
[desktop]
show_fps = {json.dumps(show_fps)}
shell = {json.dumps(shell, ensure_ascii=False)}
[outputs.{json.dumps(connector, ensure_ascii=False)}]
mode = "sdr"
scale = {scale}
[scene.window]
{KEYBOARD}''', encoding="utf-8")
    return profile
