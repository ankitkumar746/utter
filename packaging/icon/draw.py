"""Draws utter's icon (design B, chosen by the user on 2026-12-08: a lowercase "u"
whose bowl holds a rising sound wave) and writes the app icon set.

usage: python3 draw.py <out.iconset>     then: iconutil -c icns <out.iconset>
       python3 draw.py --menu <dir>      the four menu bar icons (menu-<state>.png)
Needs Pillow. Only used to (re)make packaging/AppIcon.icns, never at build time.
"""
import math
import sys

from PIL import Image, ImageDraw

SS = 8  # supersampling


def glyph(name, size, color):
    """Draw glyph `name` in a size x size image, transparent background."""
    S = size * SS
    im = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    u = S / 100.0
    def rr(x0, y0, x1, y1, r):
        d.rounded_rectangle([x0*u, y0*u, x1*u, y1*u], radius=r*u, fill=color)
    def line(pts, w):
        d.line([(x*u, y*u) for x, y in pts], fill=color, width=int(w*u), joint="curve")
        for x, y in (pts[0], pts[-1]):
            d.ellipse([(x-w/2)*u, (y-w/2)*u, (x+w/2)*u, (y+w/2)*u], fill=color)
    def arc(cx, cy, r, a0, a1, w):
        d.arc([(cx-r)*u, (cy-r)*u, (cx+r)*u, (cy+r)*u], a0, a1, fill=color, width=int(w*u))
        for a in (a0, a1):
            x = cx + r*math.cos(math.radians(a)) - 0; y = cy + r*math.sin(math.radians(a))
            rr_ = (r - w/2)
            px = cx + (r - w/2)*math.cos(math.radians(a)); py = cy + (r - w/2)*math.sin(math.radians(a))
            d.ellipse([(px-w/2)*u, (py-w/2)*u, (px+w/2)*u, (py+w/2)*u], fill=color)
    def bars(xs, hs, cy, w):
        for x, h in zip(xs, hs):
            rr(x - w/2, cy - h/2, x + w/2, cy + h/2, w/2)
    def dot(cx, cy, r):
        d.ellipse([(cx-r)*u, (cy-r)*u, (cx+r)*u, (cy+r)*u], fill=color)
    def u_shape():
        line([(22, 14), (22, 58)], 12)
        line([(78, 14), (78, 86)], 12)
        arc(50, 58, 34, 0, 180, 12)
    if name == "B":  # lowercase u whose bowl holds rising bars
        u_shape()
        bars([36, 50, 64], [16, 30, 20], 46, 8)
    elif name == "idle":  # the app icon's glyph
        u_shape()
        bars([36, 50, 64], [16, 30, 20], 46, 8)
    elif name == "listening":  # the bars rise high: voice coming in
        u_shape()
        bars([36, 50, 64], [34, 58, 40], 40, 9)
    elif name == "transcribing":  # three dots: working on it
        u_shape()
        for x in (36, 50, 64):
            dot(x, 54, 6)
    elif name == "attention":  # an exclamation mark in the bowl
        u_shape()
        rr(45, 18, 55, 56, 5)
        dot(50, 70, 6)
    return im.resize((size, size), Image.LANCZOS)


def app_icon(name, size):
    S = size * SS
    bg = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    grad = Image.new("RGBA", (S, S))
    top, bot = (64, 56, 160), (24, 150, 160)
    gd = ImageDraw.Draw(grad)
    for y in range(S):
        t = y / S
        gd.line([(0, y), (S, y)], fill=tuple(int(a + (b - a) * t) for a, b in zip(top, bot)) + (255,))
    mask = Image.new("L", (S, S), 0)
    ImageDraw.Draw(mask).rounded_rectangle([S*0.06, S*0.06, S*0.94, S*0.94], radius=S*0.2, fill=255)
    bg.paste(grad, (0, 0), mask)
    bg = bg.resize((size, size), Image.LANCZOS)
    g = glyph(name, int(size * 0.5), (255, 255, 255, 255))
    off = (size - g.width) // 2
    bg.alpha_composite(g, (off, off))
    return bg


MENU_STATES = ("idle", "listening", "transcribing", "attention")


def menu_icons(out):
    """Menu bar icons: 18 pt drawn at 2x (36 px), black on transparent; macOS tints
    template images to match the menu bar."""
    import os
    os.makedirs(out, exist_ok=True)
    for state in MENU_STATES:
        glyph(state, 36, (0, 0, 0, 255)).save(os.path.join(out, f"menu-{state}.png"))


def main(out):
    import os
    os.makedirs(out, exist_ok=True)
    for pt in (16, 32, 128, 256, 512):
        for scale in (1, 2):
            px = pt * scale
            name = f"icon_{pt}x{pt}" + ("@2x" if scale == 2 else "") + ".png"
            app_icon("B", px).save(os.path.join(out, name))


if __name__ == "__main__":
    if sys.argv[1] == "--menu":
        menu_icons(sys.argv[2])
    else:
        main(sys.argv[1])
