#!/usr/bin/env python3
"""Disassemble an RSX fragment program (.fpo), such as raf.qrc's sce01.fpo.

Reads only your own firmware files and prints to the terminal; nothing is written.

The RSX's fragment programs are NV40's. Each instruction is four 32-bit words, every word
stored with its two 16-bit halves swapped: the destination, then three sources. A source
whose register type is 2 reads a constant held in the 16 bytes right after the
instruction; uniforms are such constants, patched by the driver at run time, and the
parameter table of the Cg container (cgbin.py) says which slot is whose. Fields, low bit
first, after the halves are swapped back:

  destination  end 1, register 6, half 1, set condition 1, mask xyzw 4, input 4,
               texture unit 4, expanded texture 1, precision 2, opcode 6, no destination 1,
               saturate 1
  source 0     type 2, register 6, half 1, swizzle 8, negate 1, run if <, =, > 3,
               condition swizzle 8, absolute 1, condition modifier register 1,
               condition register 1
  source 1     type 2, register 6, half 1, swizzle 8, negate 1, absolute 1,
               input modifier 3, 6 unused, scale 3, opcode's seventh bit 1
  source 2     type 2, register 6, half 1, swizzle 8, negate 1, absolute 1,
               address 11, indexed 1, perspective correction 1

The result is read off R0 (H0 for a program writing halves) when the program ends.

  python tools/re/rsxfp.py PROGRAM.fpo
"""

import argparse
import struct
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from cgbin import CgProgram, fp_float  # noqa: E402

OPCODES = {
    0x00: 'NOP', 0x01: 'MOV', 0x02: 'MUL', 0x03: 'ADD', 0x04: 'MAD', 0x05: 'DP3', 0x06: 'DP4',
    0x07: 'DST', 0x08: 'MIN', 0x09: 'MAX', 0x0a: 'SLT', 0x0b: 'SGE', 0x0c: 'SLE', 0x0d: 'SGT',
    0x0e: 'SNE', 0x0f: 'SEQ', 0x10: 'FRC', 0x11: 'FLR', 0x12: 'KIL', 0x13: 'PK4', 0x14: 'UP4',
    0x15: 'DDX', 0x16: 'DDY', 0x17: 'TEX', 0x18: 'TXP', 0x19: 'TXD', 0x1a: 'RCP', 0x1b: 'RSQ',
    0x1c: 'EX2', 0x1d: 'LG2', 0x1e: 'LIT', 0x1f: 'LRP', 0x20: 'STR', 0x21: 'SFL', 0x22: 'COS',
    0x23: 'SIN', 0x24: 'PK2', 0x25: 'UP2', 0x26: 'POW', 0x27: 'PKB', 0x28: 'UPB', 0x29: 'PK16',
    0x2a: 'UP16', 0x2b: 'BEM', 0x2c: 'PKG', 0x2d: 'UPG', 0x2e: 'DP2A', 0x2f: 'TXL', 0x31: 'TXB',
    0x33: 'TEXBEM', 0x34: 'TXPBEM', 0x35: 'BEMLUM', 0x36: 'REFL', 0x37: 'TIMESWTEX', 0x38: 'DP2',
    0x39: 'NRM', 0x3a: 'DIV', 0x3b: 'DIVSQ', 0x3c: 'LIF', 0x3d: 'FENCT', 0x3e: 'FENCB',
    0x40: 'BRK', 0x41: 'CAL', 0x42: 'IFE', 0x43: 'LOOP', 0x44: 'REP', 0x45: 'RET',
}
# How many sources each opcode reads; texture fetches read their coordinates from source 0.
SOURCES = {'NOP': 0, 'MOV': 1, 'FRC': 1, 'FLR': 1, 'KIL': 0, 'DDX': 1, 'DDY': 1, 'RCP': 1,
           'RSQ': 1, 'EX2': 1, 'LG2': 1, 'LIT': 1, 'COS': 1, 'SIN': 1, 'NRM': 1, 'TEX': 1,
           'TXP': 1, 'TXL': 1, 'TXB': 1, 'PK4': 1, 'UP4': 1, 'PK2': 1, 'UP2': 1, 'PKB': 1,
           'UPB': 1, 'PK16': 1, 'UP16': 1, 'PKG': 1, 'UPG': 1, 'STR': 0, 'SFL': 0,
           'MAD': 3, 'LRP': 3, 'DP2A': 3, 'TXD': 3}
INPUTS = ['WPOS', 'COL0', 'COL1', 'FOGC'] + ['TEX%d' % i for i in range(10)] + ['SSA', '?15']
SCALES = {0: '', 1: '_x2', 2: '_x4', 3: '_x8', 5: '_d2', 6: '_d4', 7: '_d8'}
PRECISIONS = {0: '', 1: 'H', 2: 'X', 3: 'B'}


def bits(word, lo, n):
    return (word >> lo) & ((1 << n) - 1)


def swizzle(word, lo):
    s = ''.join('xyzw'[bits(word, lo + 2 * i, 2)] for i in range(4))
    return '' if s == 'xyzw' else '.' + (s[0] if len(set(s)) == 1 else s)


def disassemble(prog):
    owner = {slot: p['name'] for p in prog.params for slot in p['slots']}
    ucode, pos, out = prog.ucode, 0, []
    while pos + 16 <= len(ucode):
        w = [((x & 0xffff) << 16) | (x >> 16) for x in struct.unpack('>4I', ucode[pos:pos + 16])]
        d, s0, s1, s2 = w
        op = bits(d, 24, 6) | (bits(s1, 31, 1) << 6)
        name = OPCODES.get(op, 'op%02x' % op)
        const = None
        if any(bits(x, 0, 2) == 2 for x in (s0, s1, s2)):
            words = struct.unpack('>4I', ucode[pos + 16:pos + 32])
            const = (owner.get(pos + 16), tuple(fp_float(x) for x in words))

        def src(x, i):
            kind, reg, half = bits(x, 0, 2), bits(x, 2, 6), bits(x, 8, 1)
            if kind == 0:
                text = ('H%d' if half else 'R%d') % reg
            elif kind == 1:
                text = INPUTS[bits(d, 13, 4)]
                if i == 2 and bits(s2, 30, 1) == 0 and name not in ('TEX', 'TXP'):
                    pass
            elif kind == 2:
                text = const[0] if const and const[0] else 'c' + ('(%s)' % ', '.join('%.6g' % v for v in const[1]))
            else:
                text = '?3'
            text += swizzle(x, 9)
            absolute = bits(x, 18, 1) if i else bits(x, 29, 1)
            if absolute:
                text = '|%s|' % text
            if bits(x, 17, 1):
                text = '-' + text
            return text

        mods = PRECISIONS[bits(d, 22, 2)] + ('C' if bits(d, 8, 1) else '') + ('_sat' if bits(d, 31, 1) else '')
        mods += SCALES.get(bits(s1, 28, 3), '_s?')
        mask = ''.join(c for c, b in zip('xyzw', range(9, 13)) if bits(d, b, 1))
        dest = ('RC' if bits(d, 30, 1) else ('H%d' if bits(d, 7, 1) else 'R%d') % bits(d, 1, 6))
        dest += '' if mask == 'xyzw' else '.' + mask
        lt, eq, gr = bits(s0, 18, 1), bits(s0, 19, 1), bits(s0, 20, 1)
        cond = ''
        if (lt, eq, gr) != (1, 1, 1):
            rel = {(0, 0, 0): 'FL', (1, 0, 0): 'LT', (0, 1, 0): 'EQ', (1, 1, 0): 'LE', (0, 0, 1): 'GT',
                   (1, 0, 1): 'NE', (0, 1, 1): 'GE'}[(lt, eq, gr)]
            cond = ' (%s%s%s)' % (rel, 'RC%d' % bits(s0, 31, 1), swizzle(s0, 21))
        n = SOURCES.get(name, 2)
        args = [src(x, i) for i, x in enumerate((s0, s1, s2)[:n])]
        if name in ('TEX', 'TXP', 'TXL', 'TXB', 'TXD'):
            args.append('TEX%d' % bits(d, 17, 4))
        line = '%3d  %-5s%-8s %-10s %s%s' % (len(out), name, mods, dest + ',', ', '.join(args), cond)
        if const and not const[0]:
            pass
        elif const:
            line += '      ; %s' % const[0]
        out.append(line)
        pos += 32 if const else 16
        if bits(d, 0, 1):
            break
    return out


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    ap.add_argument('program', type=Path)
    args = ap.parse_args(argv)
    prog = CgProgram(args.program.read_bytes())
    if not prog.is_fragment:
        raise SystemExit('%s is a vertex program' % args.program)
    for p in prog.params:
        if p['referenced'] and p['dir'] == 'in':
            print('; %-8s %-10s %-24s %s' % (p['var'], p['type'], p['name'], p['resource']))
    print('\n'.join(disassemble(prog)))
    return 0


if __name__ == '__main__':
    sys.exit(main())
