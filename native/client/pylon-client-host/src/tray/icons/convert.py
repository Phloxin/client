#!/usr/bin/env python3
"""Makes the .rgba files of this folder (32 x 32, straight alpha, top row first) from the PNGs of
resources/tray. Run it from here after those change:  python3 convert.py
The test `the_icons_are_made_from_the_pictures_in_the_repository` holds the printed sums."""

import pathlib
import struct
import zlib

HERE = pathlib.Path(__file__).resolve().parent
PICTURES = HERE.parents[5] / "resources" / "tray"


def fnv(data):
    value = 0xCBF29CE484222325
    for byte in data:
        value = (value ^ byte) * 0x100000001B3 % 2**64
    return value


def rgba(png):
    assert png[:8] == b"\x89PNG\r\n\x1a\n"
    at, packed = 8, b""
    while at < len(png):
        size, kind = struct.unpack(">I4s", png[at : at + 8])
        body = png[at + 8 : at + 8 + size]
        if kind == b"IHDR":
            assert struct.unpack(">IIBBBBB", body) == (32, 32, 8, 6, 0, 0, 0), "not 32 x 32 RGBA"
        if kind == b"IDAT":
            packed += body
        at += size + 12
    raw, out, above = zlib.decompress(packed), bytearray(), bytes(128)
    for row in range(32):
        kind, line = raw[row * 129], bytearray(raw[row * 129 + 1 : row * 129 + 129])
        for i in range(128):
            left = line[i - 4] if i >= 4 else 0
            corner = above[i - 4] if i >= 4 else 0
            up = above[i]
            guess = left + up - corner
            paeth = min((left, up, corner), key=lambda v: abs(guess - v))
            line[i] = (line[i] + (0, left, up, (left + up) // 2, paeth)[kind]) % 256
        out += line
        above = line
    return bytes(out)


for picture in sorted(PICTURES.glob("tray-*.png")):
    png = picture.read_bytes()
    name = picture.stem.removeprefix("tray-")
    (HERE / f"{name}.rgba").write_bytes(rgba(png))
    print(f"{name}: 0x{fnv(png):016x}")
