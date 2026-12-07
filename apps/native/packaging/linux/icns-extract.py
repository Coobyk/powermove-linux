#!/usr/bin/env python3
"""Write the PNG images inside an .icns as a hicolor icon theme tree.

  icns-extract.py <file.icns> <hicolor-dir> <context> <icon-name>

The macOS bundle's icon.icns and document.icns are the app's icons; Linux gets
the same artwork (up to 512 px) as <hicolor-dir>/<N>x<N>/<context>/<icon-name>.png. An .icns
has no 48 px PNG, the size menus ask for first: with Pillow installed 16, 24
and 48 px are scaled from the largest image; without it they are left out
(desktops scale the nearest size). Prints the sizes written.
"""
import struct
import sys
from pathlib import Path

PNG = b"\x89PNG\r\n\x1a\n"
SCALED = (16, 24, 48)
LARGEST = 512  # the largest size the hicolor theme declares


def images(data):
    """{size: png bytes} for every square PNG entry; the first of a size wins."""
    if data[:4] != b"icns":
        raise ValueError("not an .icns file")
    found, offset = {}, 8
    while offset + 8 <= len(data):
        _, length = struct.unpack(">4sI", data[offset:offset + 8])
        if length < 8:
            raise ValueError("corrupt .icns entry")
        body = data[offset + 8:offset + length]
        if body[:8] == PNG and body[12:16] == b"IHDR":
            width, height = struct.unpack(">II", body[16:24])
            if width == height:
                found.setdefault(width, body)
        offset += length
    return found


def main(argv):
    if len(argv) != 5:
        sys.exit(__doc__)
    source, theme, context, name = Path(argv[1]), Path(argv[2]), argv[3], argv[4]
    found = images(source.read_bytes())
    if not found:
        sys.exit(f"{source}: no PNG images")

    def write(size, body):
        target = theme / f"{size}x{size}" / context
        target.mkdir(parents=True, exist_ok=True)
        (target / f"{name}.png").write_bytes(body)

    found = {size: body for size, body in found.items() if size <= LARGEST} or found
    for size, body in found.items():
        write(size, body)
    try:
        import io
        from PIL import Image
    except ImportError:
        Image = None
    if Image:
        largest = Image.open(io.BytesIO(found[max(found)])).convert("RGBA")
        for size in SCALED:
            if size not in found:
                out = io.BytesIO()
                largest.resize((size, size), Image.LANCZOS).save(out, "PNG")
                found[size] = out.getvalue()
                write(size, found[size])
    print(" ".join(str(size) for size in sorted(found)))


if __name__ == "__main__":
    main(sys.argv)
