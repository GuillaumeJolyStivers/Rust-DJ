"""Dessine l'icône, un disque et trois barres de niveau : `python packaging/icone.py`. Aucune dépendance."""
import struct
import zlib
from pathlib import Path

BG, PLATE, GROOVE, LABEL = (22, 24, 29), (43, 47, 56), (61, 67, 79), (255, 122, 26)


def box(x, y, cx, cy, w, h, r):
    """Dans un rectangle arrondi de demi-côtés `w` et `h` ?"""
    dx, dy = max(abs(x - cx) - w + r, 0), max(abs(y - cy) - h + r, 0)
    return dx * dx + dy * dy <= r * r and abs(x - cx) <= w and abs(y - cy) <= h


def color(x, y):
    """Couleur en (x, y), entre 0 et 1, ou `None` hors de l'icône."""
    if not box(x, y, 0.5, 0.5, 0.47, 0.47, 0.2):
        return None
    r = ((x - 0.5) ** 2 + (y - 0.5) ** 2) ** 0.5
    if r < 0.2:
        bars = ((0.42, 0.07), (0.5, 0.13), (0.58, 0.09))
        return BG if any(box(x, y, cx, 0.5, 0.025, h, 0.025) for cx, h in bars) else LABEL
    if r < 0.39:
        return GROOVE if any(abs(r - g) < 0.006 for g in (0.25, 0.3, 0.345)) else PLATE
    return BG


def render(n, k=6):
    """Lignes RVBA de `n` pixels, chacun moyenné sur `k` x `k` points."""
    rows = []
    for j in range(n):
        row = bytearray()
        for i in range(n):
            hits = [c for a in range(k) for b in range(k)
                    if (c := color((i + (b + 0.5) / k) / n, (j + (a + 0.5) / k) / n))]
            m = max(len(hits), 1)
            row += bytes(round(sum(c[q] for c in hits) / m) for q in range(3))
            row.append(round(255 * len(hits) / (k * k)))
        rows.append(bytes(row))
    return rows


def png(rows):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    n = len(rows)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", n, n, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(b"".join(b"\0" + r for r in rows), 9)) + chunk(b"IEND", b""))


def bmp(rows):
    """Format des petites tailles d'un .ico : BGRA de bas en haut, puis un masque vide."""
    n = len(rows)
    pixels = b"".join(bytes(r[4 * i + q] for i in range(n) for q in (2, 1, 0, 3)) for r in reversed(rows))
    mask = bytes((n + 31) // 32 * 4 * n)
    return struct.pack("<IiiHHIIiiII", 40, n, 2 * n, 1, 32, 0, len(pixels), 0, 0, 0, 0) + pixels + mask


here = Path(__file__).parent
images = {n: render(n) for n in (16, 24, 32, 48, 64, 256)}
(here / "rust-dj.png").write_bytes(png(images[256]))
files = [(n, png(r) if n == 256 else bmp(r)) for n, r in images.items()]
at, head, body = 6 + 16 * len(files), struct.pack("<HHH", 0, 1, len(files)), b""
for n, data in files:
    head += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(data), at + len(body))
    body += data
(here / "rust-dj.ico").write_bytes(head + body)
