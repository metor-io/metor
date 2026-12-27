"""Formats numbers for `oracle.rs`."""

import json
import struct
import sys


def value(kind: str, bits: int) -> int | float:
    if kind[0] == "f":
        size = int(kind[1:]) // 8
        code = "<f" if size == 4 else "<d"
        return struct.unpack(code, bits.to_bytes(size, "little"))[0]
    size = int(kind[1:])
    bits &= (1 << size) - 1
    return bits - (1 << size) if kind[0] == "i" and bits >> (size - 1) else bits


asked = json.load(sys.stdin)
json.dump([format(value(kind, bits), spec) for kind, bits, spec in asked], sys.stdout)
