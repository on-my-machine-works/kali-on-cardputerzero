#!/usr/bin/env python3
"""Find code that can trigger Arm Cortex-A53 erratum 843419 in AArch64 ELF files.

On the CardputerZero's CPU, a load or store after an ADRP can use an address 4 KiB too high.
GNU ld 2.46 and later can leave such code unpatched (binutils PR 34200), so this checks the linked
files. The rules are those of Arm's errata notice for Cortex-A53 MPCore r0, v17:

Sequence 1 (the ADRP is at page offset 0xff8 or 0xffc):
  1. ADRP Rn
  2. a load that crosses a 64-bit boundary, or a store that crosses a 128-bit boundary,
     and that does not write Rn
  3. optional: no branch, does not write Rn
  4. a load or store with an unsigned immediate offset from Rn
Sequence 2 (at any address):
  1. ADRP Rn
  2. writes Rn without reading it, no branch, no ADRP
  3. no branch, does not write Rn
  4. as in sequence 1

The notice limits instruction 2 to single register loads and stores, STP, STNP and ST1. This
check takes every load and store except LDP and LDNP, which are common and not affected. An
address it cannot know counts as crossing the boundary.
"""

from __future__ import annotations

import argparse
import os
import re
import struct
import sys
from pathlib import Path
from typing import NamedTuple

EM_AARCH64 = 183
ADRP_TOP_BYTE = re.compile(rb"[\x90\xb0\xd0\xf0]")
SP, FP = 31, 29
HINT = """\
  GNU ld 2.46 and later can misplace its own fix for this erratum (binutils PR 34200, since d3af4016a645).
  Link again with -fuse-ld=lld -Wl,--fix-cortex-a53-843419, or with a patched GNU ld, and scan the new file."""


class BadElf(Exception):
    pass


class Access(NamedTuple):
    """A load or store. `offset` is None when only the running program knows it."""
    loads: bool
    stores: bool
    size: int
    base: int | None
    offset: int | None
    writes: frozenset[int]
    reads: frozenset[int]


class Hit(NamedTuple):
    address: int
    sequence: int
    words: tuple[int, ...]


def signed(value: int, bits: int) -> int:
    return value - (1 << bits) if value >> (bits - 1) else value


def is_adrp(w: int) -> bool:
    return w & 0x9F000000 == 0x90000000


def is_branch(w: int) -> bool:
    """Branches, exceptions and UDF, but not the system instructions of the same group."""
    return w & 0x1C000000 == 0x14000000 and w >> 24 != 0xD5 or w >> 16 == 0


def uses_unsigned_offset(w: int, base: int) -> bool:
    return w & 0x3B000000 == 0x39000000 and w >> 5 & 31 == base


def access(w: int, pc: int = 0) -> Access | None:
    if w & 0x0A000000 != 0x08000000:
        return None
    rt, rn, rt2, rm = w & 31, w >> 5 & 31, w >> 10 & 31, w >> 16 & 31
    simd, top = bool(w >> 26 & 1), w >> 30
    load_bit = bool(w >> 22 & 1)

    def made(loads, stores, size, offset, writes=(), reads=(), base=rn):
        return Access(loads, stores, size, base, offset, frozenset(writes),
                      frozenset(reads) | (frozenset() if base is None else {base}))

    group = w >> 28 & 3
    if group == 0 and simd:
        if w >> 24 & 1:
            opcode, size = w >> 13 & 7, w >> 10 & 3
            registers = ((opcode & 1) << 1 | w >> 21 & 1) + 1
            scale = (0, 1, 3 if size else 2, size)[opcode >> 1]
            total = registers << scale
        else:
            registers = {0: 4, 2: 4, 4: 3, 6: 3, 7: 1, 8: 2, 10: 2}.get(w >> 12 & 15, 4)
            total = registers * (16 if w >> 30 & 1 else 8)
        post = bool(w >> 23 & 1)
        return made(load_bit, not load_bit, total, 0, {rn} if post else (), {rm} if post else ())
    if group == 0:
        pair, compare = bool(w >> 21 & 1) and not w >> 23 & 1, w >> 21 & 1 and w >> 23 & 1
        size = (2 if pair else 1) << top
        if pair and top < 2:
            size = 8 << top
        if compare or pair and top < 2:
            return made(True, True, size, 0, {rm, rm + 1} if pair else {rm}, {rt})
        if load_bit:
            return made(True, False, size, 0, {rt, rt2} if pair else {rt})
        return made(False, True, size, 0, () if w >> 23 & 1 else {rm}, {rt, rt2} if pair else {rt})
    if group == 1 and not w >> 24 & 1:
        size = 4 << top if simd else (4, 8, 4, 8)[top]
        address = pc + signed(w >> 5 & 0x7FFFF, 19) * 4
        return made(True, False, size, address, () if simd or top == 3 else {rt}, base=None)
    if group == 1:
        return made(True, True, 16, None)
    if group == 2:
        unit = 4 << top if simd else 8 if top == 2 else 4
        mode = w >> 23 & 3
        offset = 0 if mode == 1 else signed(w >> 15 & 0x7F, 7) * unit
        data = () if simd else {rt, rt2}
        return made(load_bit, not load_bit, 2 * unit, offset,
                    (set(data) if load_bit else set()) | ({rn} if mode in (1, 3) else set()),
                    () if load_bit else data)

    opc = w >> 22 & 3
    size = 16 if simd and opc & 2 else 1 << top
    prefetch = not simd and top == 3 and opc == 2
    loads = bool(opc & 1) if simd else opc != 0
    written = {rt} if loads and not simd and not prefetch else set()
    read = set() if loads or simd else {rt}
    if w >> 24 & 1:
        return made(loads, not loads, size, (w >> 10 & 0xFFF) * size, written, read)
    kind = w >> 10 & 3
    if not w >> 21 & 1:
        offset = 0 if kind == 1 else signed(w >> 12 & 0x1FF, 9)
        return made(loads, not loads, size, offset, written | ({rn} if kind & 1 else set()), read)
    if kind == 2:
        return made(loads, not loads, size, None, written, read | {rm})
    if kind == 0 and not simd:
        return made(True, True, size, 0, {rt}, {rm})
    return made(True, True, 16, None, {rt} if not simd else ())


def crosses(a: Access) -> bool:
    """SP is always 16-byte aligned (the CPU checks it), and so is a standard frame pointer."""
    if a.size == 1:
        return False
    if a.offset is None or a.base not in (None, SP, FP):
        return True
    return (a.loads and a.offset % 8 + a.size > 8) or (a.stores and a.offset % 16 + a.size > 16)


def is_pair_load(w: int) -> bool:
    return w & 0x3A400000 == 0x28400000


def registers(w: int, pc: int = 0) -> tuple[frozenset[int], frozenset[int]]:
    """The general registers that an instruction writes and reads, without SP, XZR and PAC hints."""
    memory = access(w, pc)
    if memory:
        return memory.writes - {SP}, memory.reads - {SP}
    rd, rn, ra, rm = w & 31, w >> 5 & 31, w >> 10 & 31, w >> 16 & 31
    writes: set[int] = set()
    reads: set[int] = set()
    if w & 0x1C000000 == 0x10000000:
        writes = {rd}
        kind = w >> 23 & 7
        if kind == 5:
            reads = {rd} if w >> 29 & 3 == 3 else set()
        elif kind > 1:
            reads = {rn} | ({rd} if kind == 6 and w >> 29 & 3 == 1 else set()) | ({rm} if kind == 7 else set())
    elif w & 0x0E000000 == 0x0A000000:
        compare = w & 0x1FE00000 == 0x1A400000 or w & 0x1FE00000 == 0x1A000000 and ra
        writes = set() if compare else {rd}
        if w & 0x1F000000 == 0x1B000000:
            reads = {rn, rm, ra}
        else:
            reads = {rn} if w & 0x5FE00000 == 0x5AC00000 else {rn, rm}
    elif w & 0x5F20FC00 == 0x1E200000:
        if w >> 16 & 7 in (0, 1, 4, 5, 6):
            writes = {rd}
        else:
            reads = {rn}
    elif w & 0x5F200000 == 0x1E000000:
        if w >> 16 & 7 in (0, 1):
            writes = {rd}
        else:
            reads = {rn}
    elif w & 0xBFE0EC00 == 0x0E002C00:
        writes = {rd}
    elif w & 0xFFF00000 == 0xD5300000 or w & 0xFFF80000 == 0xD5280000:
        writes = {rd}
    return frozenset(writes) - {SP}, frozenset(reads) - {SP}


def match(pc: int, words: tuple[int, ...], any_alignment: bool = False) -> Hit | None:
    """Checks the 3 or 4 instructions that start with the ADRP at `pc`."""
    rd = words[0] & 31
    if not is_adrp(words[0]) or rd == SP or len(words) < 3:
        return None
    second, third = words[1], words[2]

    def harmless(index: int) -> bool:
        return not is_branch(words[index]) and rd not in registers(words[index], pc + 4 * index)[0]

    if pc & 0xFFF in (0xFF8, 0xFFC):
        memory = access(second, pc + 4)
        if memory and rd not in memory.writes and (any_alignment or crosses(memory) and not is_pair_load(second)):
            if uses_unsigned_offset(third, rd):
                return Hit(pc, 1, words[:3])
            if len(words) > 3 and harmless(2) and uses_unsigned_offset(words[3], rd):
                return Hit(pc, 1, words)
    if len(words) > 3 and uses_unsigned_offset(words[3], rd) and harmless(2):
        writes, reads = registers(second, pc + 4)
        if rd in writes and rd not in reads and not is_adrp(second) and not is_branch(second):
            return Hit(pc, 2, words)
    return None


def code_regions(data: bytes) -> list[tuple[int, bytes]] | None:
    """Address and bytes of the code, or None when this is no linked AArch64 program or library."""
    if data[:4] != b"\x7fELF" or data[4:6] != b"\x02\x01" or len(data) < 20:
        return None
    kind, machine = struct.unpack_from("<HH", data, 16)
    if machine != EM_AARCH64 or kind not in (2, 3):
        return None
    try:
        program_at, section_at = struct.unpack_from("<QQ", data, 32)
        program_size, programs, section_size, sections = struct.unpack_from("<HHHH", data, 54)
        if section_at and not sections:
            sections, = struct.unpack_from("<Q", data, section_at + 32)
        found = []
        for i in range(sections):
            _, what, flags, address, offset, size = struct.unpack_from("<IIQQQQ", data, section_at + i * section_size)
            if what != 8 and flags & 4 and size:
                found.append((address, offset, size))
        # Sections leave out the constants that share a segment with the code.
        if not found:
            for i in range(programs):
                what, flags, offset, address, _, size = struct.unpack_from("<IIQQQQ", data, program_at + i * program_size)
                if what == 1 and flags & 1 and size:
                    found.append((address, offset, size))
    except struct.error as error:
        raise BadElf(f"broken ELF headers: {error}") from None
    if not found:
        raise BadElf("no code sections or segments")

    regions: list[tuple[int, bytes]] = []
    for address, offset, size in sorted(found):
        if offset + size > len(data):
            raise BadElf("code is cut off")
        code = data[offset:offset + size]
        if regions and regions[-1][0] + len(regions[-1][1]) == address:
            regions[-1] = (regions[-1][0], regions[-1][1] + code)
        else:
            skip = -address % 4
            regions.append((address + skip, code[skip:]))
    return regions


def scan(data: bytes, any_alignment: bool = False) -> list[Hit] | None:
    regions = code_regions(data)
    if regions is None:
        return None
    hits = []
    for start, code in regions:
        count = len(code) // 4
        for found in ADRP_TOP_BYTE.finditer(code[3::4]):
            index = found.start()
            words = struct.unpack_from(f"<{min(4, count - index)}I", code, index * 4)
            hit = match(start + index * 4, words, any_alignment)
            if hit:
                hits.append(hit)
    return hits


def name(register: int, wide: bool = True) -> str:
    return ("xzr" if wide else "wzr") if register == SP else f"{'x' if wide else 'w'}{register}"


def has_writeback(w: int) -> bool:
    group = w >> 28 & 3
    if group == 2:
        return bool(w >> 23 & 1)
    return group == 3 and w & 0x01200400 == 0x00000400 or group == 0 and w & 0x04800000 == 0x04800000


def summary(w: int, pc: int) -> str:
    if w == 0xD503201F:
        return "nop"
    if is_branch(w):
        return "branch or exception"
    kind = "other"
    if w & 0x1C000000 == 0x10000000:
        kind = ("adr", "adr", "add/sub", "add/sub", "and/orr/eor", "movz/movn/movk", "bitfield", "extr")[w >> 23 & 7]
    elif w & 0x0E000000 == 0x0A000000:
        kind = "register arithmetic"
    elif w & 0x0E000000 == 0x0E000000:
        kind = "fp/simd"
    writes = registers(w, pc)[0]
    return kind + (f", writes {name(min(writes))}" if writes else "")


def describe(w: int, pc: int) -> str:
    if is_adrp(w):
        pages = signed((w >> 5 & 0x7FFFF) << 2 | w >> 29 & 3, 21)
        return f"adrp {name(w & 31)}, {(pc & ~0xFFF) + (pages << 12):#x}"
    memory = access(w, pc)
    if not memory:
        return summary(w, pc)
    if memory.base is None:
        return f"load literal from {memory.offset:#x}"
    group, simd = w >> 28 & 3, w >> 26 & 1
    pair = group == 2
    verb = "load/store" if memory.loads and memory.stores else "ld" if memory.loads else "st"
    base = "sp" if memory.base == SP else name(memory.base)
    where = f"[{base}, ...]" if memory.offset is None else f"[{base}, #{memory.offset}]" if memory.offset else f"[{base}]"
    if has_writeback(w):
        where += ", with writeback"
    if verb == "load/store" or group < 2:
        return f"{verb} {memory.size} bytes at {where}"
    each = memory.size // 2 if pair else memory.size
    text = [f"{'bhsdq'[each.bit_length() - 1]}{r}" if simd else name(r, each == 8)
            for r in ((w & 31, w >> 10 & 31) if pair else (w & 31,))]
    return f"{verb}{'p' if pair else 'r'}{'' if simd or each > 2 else ' (1 byte)' if each == 1 else ' (2 bytes)'} " \
           f"{', '.join(text)}, {where}"


def elf_candidates(paths: list[Path]):
    for path in paths:
        if path.is_dir():
            for folder, _, files in os.walk(path, onerror=fail_walk):
                yield from (f for f in map(Path(folder).joinpath, sorted(files)) if f.is_file() and not f.is_symlink())
        else:
            yield path


def fail_walk(error: OSError):
    raise error


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Find code that can trigger Cortex-A53 erratum 843419.")
    parser.add_argument("paths", nargs="+", type=Path, help="AArch64 programs, libraries or folders; other files are skipped")
    parser.add_argument("--strict-unpatched", action="store_true",
                        help="also report sequence 1 when instruction 2 is an aligned stack access, LDP or LDNP")
    options = parser.parse_args(argv)
    scanned = size = total = 0
    try:
        for path in elf_candidates(options.paths):
            data = path.read_bytes()
            try:
                hits = scan(data, options.strict_unpatched)
            except BadElf as error:
                print(f"ERROR: {path}: {error}", file=sys.stderr)
                return 2
            if hits is None:
                continue
            scanned += 1
            size += len(data)
            total += len(hits)
            for hit in hits:
                print(f"ERROR: {path}: erratum 843419 sequence {hit.sequence} at {hit.address:#x}", file=sys.stderr)
                for i, word in enumerate(hit.words):
                    pc = hit.address + 4 * i
                    print(f"  {pc:#x}: {word:08x}  {describe(word, pc)}", file=sys.stderr)
    except OSError as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2
    if total:
        print(HINT, file=sys.stderr)
    print(f"Erratum 843419: {total} sequences in {scanned} AArch64 files ({size / 2**20:.1f} MiB)")
    return 1 if total else 0


if __name__ == "__main__":
    sys.exit(main())
