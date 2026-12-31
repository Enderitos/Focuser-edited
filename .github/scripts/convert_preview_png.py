"""Encode the Slint renderer's P6 RGB frames as lossless PNGs in CI."""
import argparse
from pathlib import Path
import struct
import sys
import zlib


def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def convert(source):
    # save_frame() writes this exact three-line header and packed RGB8 pixels.
    signature, dimensions, depth, pixels = source.read_bytes().split(b"\n", 3)
    width, height = map(int, dimensions.split())
    if (signature != b"P6" or depth != b"255" or width < 1 or height < 1
            or len(pixels) != width * height * 3):
        raise ValueError("invalid Slint P6 RGB frame")

    stride = width * 3
    scanlines = b"".join(b"\0" + pixels[i:i + stride] for i in range(0, len(pixels), stride))
    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    source.with_suffix(".png").write_bytes(
        b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(scanlines)) + chunk(b"IEND", b"")
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    sources = sorted(args.directory.rglob("*.ppm"))
    if not sources:
        sys.exit(f"No Slint PPM frames under {args.directory}")

    failed = False
    for source in sources:
        try:
            convert(source)
        except (OSError, ValueError, struct.error) as error:
            print(f"Could not convert {source}: {error}", file=sys.stderr)
            failed = True
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
