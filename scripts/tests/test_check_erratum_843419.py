"""The Cortex-A53 erratum 843419 check finds unsafe code and accepts code that is safe."""
import contextlib
import importlib.util
import io
import platform
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SOURCE = Path(__file__).resolve().parents[1] / "ci/check_erratum_843419.py"
spec = importlib.util.spec_from_file_location("check_erratum_843419", SOURCE)
check = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = check
spec.loader.exec_module(check)

NOP = 0xD503201F
RET = 0xD65F03C0
ADRP_X1 = 0xB00000E1
LDR_W1_X1 = 0xB9427021         # ldr w1, [x1, #624]
STP_SP_72 = 0xA904FFFF         # stp xzr, xzr, [sp, #72]
LDR_W3_X2 = 0xB9400043         # ldr w3, [x2]
MOV_X3_X0 = 0xAA0003E3


def elf(*parts, machine=183, kind=3, sections=False):
    """An ELF file with one executable segment, or one code section, per (address, words) pair."""
    count = len(parts)
    table, entry = 64, 64 if sections else 56
    offset = table + count * entry
    headers = body = b""
    for address, words in parts:
        code = struct.pack(f"<{len(words)}I", *words)
        if sections:
            headers += struct.pack("<IIQQQQIIQQ", 0, 1, 6, address, offset + len(body), len(code), 0, 0, 4, 0)
        else:
            headers += struct.pack("<IIQQQQQQ", 1, 5, offset + len(body), address, address, len(code), len(code), 4096)
        body += code
    head = b"\x7fELF\x02\x01\x01".ljust(16, b"\0") + struct.pack(
        "<HHIQQQIHHHHHH", kind, machine, 1, 0, 0 if sections else table, table if sections else 0, 0, 64, 56,
        0 if sections else count, 64, count if sections else 0, 0)
    return head + headers + body


def found(*words, at=0x2FF8, **options):
    return [(hit.address, hit.sequence) for hit in check.scan(elf((at, words)), **options)]


class Unsafe(unittest.TestCase):
    def test_the_sequence_that_crashed_in_libseat(self):
        self.assertEqual(found(ADRP_X1, STP_SP_72, LDR_W1_X1), [(0x2FF8, 1)])

    def test_both_page_offsets_and_an_instruction_in_between(self):
        for at in (0x2FF8, 0x2FFC):
            self.assertEqual(found(ADRP_X1, STP_SP_72, LDR_W1_X1, RET, at=at), [(at, 1)])
            self.assertEqual(found(ADRP_X1, STP_SP_72, MOV_X3_X0, LDR_W1_X1, at=at), [(at, 1)])
        for at in (0x2FF0, 0x2FF4, 0x3000):
            self.assertEqual(found(ADRP_X1, STP_SP_72, LDR_W1_X1, at=at), [])

    def test_an_unknown_address_counts_as_crossing(self):
        for second in (LDR_W3_X2,
                       0xF9000043,   # str x3, [x2]
                       0xF8636843,   # ldr x3, [x2, x3]
                       0xF86368E3,   # ldr x3, [x7, x3]
                       0xF8636BE3,   # ldr x3, [sp, x3]
                       0x4C007840,   # st1 {v0.4s}, [x2]
                       0xC85F7C43):  # ldxr x3, [x2]
            self.assertEqual(found(ADRP_X1, second, LDR_W1_X1), [(0x2FF8, 1)], hex(second))

    def test_stack_accesses_that_cross_a_boundary(self):
        for second in (0xF84043E3,   # ldur x3, [sp, #4]
                       0x3DC003E0,   # ldr q0, [sp]
                       0xF800C3E3,   # stur x3, [sp, #12]
                       0xF85FC3A3):  # ldur x3, [x29, #-4]
            self.assertEqual(found(ADRP_X1, second, LDR_W1_X1), [(0x2FF8, 1)], hex(second))

    def test_a_store_of_the_page_address_does_not_end_the_sequence(self):
        self.assertEqual(found(ADRP_X1, 0xF9000041, LDR_W1_X1), [(0x2FF8, 1)])  # str x1, [x2]

    def test_sequence_2_at_any_address(self):
        mov_x1_x0, load = 0xAA0003E1, 0xF9400041  # ldr x1, [x2]
        for at in (0x2000, 0x2FF8):
            self.assertEqual(found(ADRP_X1, mov_x1_x0, NOP, LDR_W1_X1, at=at), [(at, 2)])
            self.assertEqual(found(ADRP_X1, load, MOV_X3_X0, LDR_W1_X1, at=at), [(at, 2)])

    def test_code_that_continues_in_the_next_segment_or_section(self):
        for sections in (False, True):
            data = elf((0x3000, (LDR_W1_X1, RET)), (0x2FF8, (ADRP_X1, STP_SP_72)), sections=sections)
            self.assertEqual([hit.address for hit in check.scan(data)], [0x2FF8])


class Safe(unittest.TestCase):
    def test_aligned_stack_accesses_from_hev_and_zmx(self):
        for name, words in {
            "hev-socks5-tunnel": (0xD00001A2, 0xA9BE4FFE, 0x2A0003E3, 0xF9417842),
            "zmx str x8, [sp, #64]": (0x90FFFB69, 0xF90023E8, 0x3DC3B520),
            "zmx ldur x9, [x29, #-8]": (0xF0000668, 0xF85F83A9, 0xF9479D08),
            "zmx ldr x10, [sp, #8]": (0x900004A9, 0xF94007EA, 0xF9479D29),
        }.items():
            with self.subTest(name):
                self.assertEqual(found(*words), [])
                self.assertEqual(found(*words, any_alignment=True), [(0x2FF8, 1)])

    def test_pair_loads_are_not_in_the_notice(self):
        words = 0xB0FFEF68, 0xA9412740, 0xFD421100  # zmx: ldp x0, x9, [x26, #16]
        self.assertEqual(found(*words), [])
        self.assertEqual(found(*words, any_alignment=True), [(0x2FF8, 1)])

    def test_the_linker_fix(self):
        self.assertEqual(found(0x10000001, STP_SP_72, LDR_W1_X1), [])  # adr x1

    def test_the_second_instruction_replaces_the_page_address(self):
        for second in (0xF9400041,   # ldr x1, [x2]
                       0xA9400C41,   # ldp x1, x3, [x2]
                       0xA9400443,   # ldp x3, x1, [x2]
                       0xF8008423,   # str x3, [x1], #8
                       0xF8008C23,   # str x3, [x1, #8]!
                       0xA8810C22,   # stp x2, x3, [x1], #16
                       0xC8017C43):  # stxr w1, x3, [x2]
            self.assertEqual(found(ADRP_X1, second, LDR_W1_X1), [], hex(second))

    def test_the_third_instruction_ends_the_sequence(self):
        for third in (0x91000421,    # add x1, x1, #1
                      0xF9400041,    # ldr x1, [x2]
                      0x9E660001,    # fmov x1, d0
                      0xD53BD041,    # mrs x1, tpidr_el0
                      0x14000002, 0x54000040, 0xB4000043, 0x36000043, 0x94000002, 0xD63F0040, RET,
                      0xD4200000):   # brk #0
            self.assertEqual(found(ADRP_X1, LDR_W3_X2, third, LDR_W1_X1), [], hex(third))

    def test_the_last_instruction_has_another_form_or_base(self):
        for last in (0xB8400021,     # ldur w1, [x1]
                     0xB8626821,     # ldr w1, [x1, x2]
                     0xA9400C22,     # ldp x2, x3, [x1]
                     0xB9400041):    # ldr w1, [x2]
            self.assertEqual(found(ADRP_X1, LDR_W3_X2, last), [], hex(last))

    def test_sequence_2_needs_a_new_value_and_no_second_adrp(self):
        for second in (0x91004021, ADRP_X1, NOP):  # add x1, x1, #16
            self.assertEqual(found(ADRP_X1, second, NOP, LDR_W1_X1, at=0x2000), [], hex(second))

    def test_code_ends_before_the_sequence_does(self):
        self.assertEqual(found(ADRP_X1, STP_SP_72), [])
        gap = elf((0x2FF8, (ADRP_X1, STP_SP_72)), (0x4000, (LDR_W1_X1,)))
        self.assertEqual(check.scan(gap), [])


class Files(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def run_check(self, *args):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = check.main([str(arg) for arg in args])
        return code, out.getvalue(), err.getvalue()

    def test_folders_and_files_with_a_report(self):
        bad = elf((0x2FF8, (ADRP_X1, STP_SP_72, LDR_W1_X1)))
        (self.root / "lib").mkdir()
        (self.root / "script").write_text("#!/bin/sh\n")
        (self.root / "empty").write_bytes(b"")
        (self.root / "x86").write_bytes(elf((0x2FF8, (ADRP_X1, STP_SP_72, LDR_W1_X1)), machine=62))
        (self.root / "good").write_bytes(elf((0x2FF8, (NOP, RET))))
        code, out, err = self.run_check(self.root)
        self.assertEqual((code, err), (0, ""))
        self.assertIn("0 sequences in 1 AArch64 files", out)

        (self.root / "lib/bad.so").write_bytes(bad)
        code, out, err = self.run_check(self.root / "good", self.root / "lib")
        self.assertEqual(code, 1)
        self.assertIn("1 sequences in 2 AArch64 files", out)
        for text in ("lib/bad.so: erratum 843419 sequence 1 at 0x2ff8", "0x2ffc: a904ffff  stp xzr, xzr, [sp, #72]",
                     "ldr w1, [x1, #624]", "PR 34200", "d3af4016a645", "-fuse-ld=lld"):
            self.assertIn(text, err)

    def test_missing_and_broken_files_fail(self):
        cut = self.root / "cut"
        cut.write_bytes(elf((0x2FF8, (ADRP_X1, STP_SP_72, LDR_W1_X1)))[:-4])
        for path in (self.root / "missing", cut):
            self.assertEqual(self.run_check(path)[0], 2)


@unittest.skipUnless(platform.machine() == "aarch64" and shutil.which("as") and shutil.which("ld"),
                     "needs the AArch64 as and ld")
class RealLinker(unittest.TestCase):
    HEADER = """
        .section .note.gnu.property, "a"
        .p2align 3
        .word 4, 16, 5
        .asciz "GNU"
        .word 0xc0000000, 4, 1, 0
        .text
        .globl _start
_start: hint #34
        sub sp, sp, #32
        .rept N
        nop
        .endr
        adrp x1, v
        stp xzr, xzr, [sp, #8]
        ldr w0, [x1, #:lo12:v]
        add sp, sp, #32
        ret
        .bss
        .p2align 3
v:      .skip 8
"""

    def link(self, nops, *flags):
        with tempfile.TemporaryDirectory() as tmp:
            subprocess.run(["as", "--defsym", f"N={nops}", "-o", f"{tmp}/a.o"], input=self.HEADER, text=True, check=True)
            subprocess.run(["ld", *flags, f"{tmp}/a.o", "-o", f"{tmp}/a"], check=True)
            return Path(tmp, "a").read_bytes()

    def test_a_link_without_the_fix(self):
        data = self.link(1020, "-Ttext=0x410000")
        self.assertEqual([(hit.address, hit.sequence) for hit in check.scan(data)], [(0x410FF8, 1)])

    def test_headers_that_grow_after_the_linker_looked_for_the_sequence(self):
        """PR 34200. The result must match the linked code, whether or not this ld has the fault."""
        for nops in (897, 898):
            data = self.link(nops, "-shared", "-z", "force-bti", "--hash-style=gnu", "--fix-cortex-a53-843419")
            at = data.index(struct.pack("<I", 0xA900FFFF)) - 4
            adrp = struct.unpack_from("<I", data, at)[0] & 0x9F000000 == 0x90000000
            self.assertEqual(bool(check.scan(data)), adrp and at & 0xFFF in (0xFF8, 0xFFC))


if __name__ == "__main__":
    unittest.main()
