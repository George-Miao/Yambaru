"""Emit a v4 RGB monitor profile with sRGB primaries and linear device curves."""

from struct import pack, pack_into
import sys


def monitor():
    white = pack(">3I", 0xF6D6, 0x10000, 0xD32D)
    header = bytearray(128)
    header[8:24] = b"\x04\x30\0\0mntrRGB XYZ "
    pack_into(">6H4s", header, 24, 2024, 1, 1, 0, 0, 0, b"acsp")
    header[68:80] = white
    xyz = b"XYZ \0\0\0\0"
    tags = {b"wtpt": xyz + white}
    for channel, primary in ((b"r", (0.436041, 0.222485, 0.013920)),
                             (b"g", (0.385113, 0.716905, 0.097067)),
                             (b"b", (0.143046, 0.060610, 0.713913))):
        tags[channel + b"XYZ"] = xyz + pack(">3i", *(round(c * 65536) for c in primary))
        tags[channel + b"TRC"] = pack(">4sIIH", b"curv", 0, 1, 256)
    data = header + pack(">I", len(tags)) + bytes(12 * len(tags))
    for index, (tag, value) in enumerate(tags.items()):
        pack_into(">4sII", data, 132 + 12 * index, tag, len(data), len(value))
        data.extend(value)
        data.extend(bytes(-len(value) % 4))
    pack_into(">I", data, 0, len(data))
    return data


if __name__ == "__main__":
    sys.stdout.buffer.write(monitor())
