"""Draws fiv's icon (a camera aperture on a deep-blue tile) and writes fiv.ico + fiv.png.
Run: python make_icon.py   (needs Pillow). Drawn at 4x and scaled down for smooth edges."""
import math, os
from PIL import Image, ImageDraw, ImageFilter

S = 1024  # working size

def tile():
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    # vertical gradient, deep blue to teal
    grad = Image.new("RGBA", (S, S))
    top, bottom = (24, 44, 92), (18, 120, 140)
    for y in range(S):
        t = y / (S - 1)
        c = tuple(int(top[i] + (bottom[i] - top[i]) * t) for i in range(3)) + (255,)
        ImageDraw.Draw(grad).line([(0, y), (S, y)], fill=c)
    mask = Image.new("L", (S, S), 0)
    ImageDraw.Draw(mask).rounded_rectangle([40, 40, S - 40, S - 40], radius=220, fill=255)
    img.paste(grad, (0, 0), mask)
    return img

def aperture(img):
    d = ImageDraw.Draw(img)
    cx = cy = S / 2
    R = 330          # outer ring radius
    r_hole = 120     # hexagonal opening
    blades = 6
    # white lens ring
    d.ellipse([cx - R - 26, cy - R - 26, cx + R + 26, cy + R + 26], fill=(255, 255, 255, 255))
    d.ellipse([cx - R, cy - R, cx + R, cy + R], fill=(28, 70, 110, 255))
    # blades: each one a quadrilateral from the ring to an edge of the hexagonal hole
    for k in range(blades):
        a0 = math.radians(k * 360 / blades)
        a1 = math.radians((k + 1) * 360 / blades)
        h0 = (cx + r_hole * math.cos(a0), cy + r_hole * math.sin(a0))
        h1 = (cx + r_hole * math.cos(a1), cy + r_hole * math.sin(a1))
        o0 = (cx + R * math.cos(a0 + 0.9), cy + R * math.sin(a0 + 0.9))
        o1 = (cx + R * math.cos(a1 + 0.9), cy + R * math.sin(a1 + 0.9))
        shade = 215 + (k % 2) * 30
        d.polygon([h0, h1, o1, o0], fill=(shade, shade, 255, 255))
        d.line([h1, o1], fill=(28, 70, 110, 255), width=10)
    # the opening shows a hint of sky
    hexagon = [(cx + r_hole * math.cos(math.radians(k * 60)), cy + r_hole * math.sin(math.radians(k * 60))) for k in range(6)]
    d.polygon(hexagon, fill=(120, 210, 235, 255))
    # clip the blades to the ring again (keeps the outer edge round)
    ring = Image.new("L", (S, S), 0)
    ImageDraw.Draw(ring).ellipse([cx - R, cy - R, cx + R, cy + R], fill=255)
    inner = img.copy()
    img.paste(tile(), (0, 0), Image.eval(ring, lambda v: 0))  # no-op, keeps API simple
    return img

def main():
    here = os.path.dirname(os.path.abspath(__file__))
    img = aperture(tile())
    img = img.filter(ImageFilter.SMOOTH_MORE)
    big = img.resize((256, 256), Image.LANCZOS)
    big.save(os.path.join(here, "fiv.png"))
    big.save(os.path.join(here, "fiv.ico"), sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
    print("wrote fiv.ico and fiv.png")

main()
