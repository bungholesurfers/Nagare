#!/usr/bin/env python3
"""Disassemble an RSX vertex program (.vpo), such as raf.qrc's vert0.vpo.

Reads only your own firmware files and prints to the terminal; nothing is written.

The RSX's vertex programs are NV40's. Each instruction is four big-endian 32-bit words, and
carries two operations side by side: a vector one and a scalar one, the scalar reading its
operand from source 2. Fields, low bit first:

  word 0  address swizzle 2, condition mask wzyx 2 each, condition 3, condition test 1,
          condition update 1, vector temporary 6, absolute value of sources 0, 1, 2 1 each,
          address register 1, condition register 1, saturate 1, indexed input 1, 1 unused,
          condition update 1, vector result to the output 1, 1 unused
  word 1  source 0's high 8, input 4, constant 10, vector opcode 5, scalar opcode 5
  word 2  source 2's high 6, source 1 17, source 0's low 9
  word 3  end 1, indexed constant 1, output 5, scalar temporary 6, vector write mask wzyx,
          scalar write mask wzyx, source 2's low 11

A source, 17 bits: register type 2 (1 temporary, 2 input, 3 constant), temporary 6,
swizzle wzyx 2 each, negate 1. The vector result goes to the temporary unless it is 63, and
to the output when the result bit is set; the scalar result to its temporary unless it is
63, and to the output when the bit is clear. Output 31 is none. Constants are named from the
parameter table (cgbin.py).

  python tools/re/rsxvp.py PROGRAM.vpo
"""

import argparse
import struct
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from cgbin import CgProgram  # noqa: E402

VECTOR = ['NOP', 'MOV', 'MUL', 'ADD', 'MAD', 'DP3', 'DPH', 'DP4', 'DST', 'MIN', 'MAX', 'SLT', 'SGE', 'ARL',
          'FRC', 'FLR', 'SEQ', 'SFL', 'SGT', 'SLE', 'SNE', 'STR', 'SSG', 'v23', 'v24', 'TXL', 'v26', 'v27',
          'v28', 'v29', 'v30', 'v31']
SCALAR = ['NOP', 'MOV', 'RCP', 'RCC', 'RSQ', 'EXP', 'LOG', 'LIT', 'BRA', 'BRI', 'CAL', 'CLI', 'RET', 'LG2',
          'EX2', 'SIN', 'COS', 'BRB', 'CLB', 'PSH', 'POP', 's21', 's22', 's23', 's24', 's25', 's26', 's27',
          's28', 's29', 's30', 's31']
VECTOR_SOURCES = {'NOP': 0, 'MOV': 1, 'FRC': 1, 'FLR': 1, 'SSG': 1, 'ARL': 1, 'SFL': 0, 'STR': 0, 'MAD': 3, 'TXL': 1}
OUTPUTS = ['HPOS', 'COL0', 'COL1', 'BFC0', 'BFC1', 'FOGC', 'PSZ'] + ['TEX%d' % i for i in range(10)]


def bits(word, lo, n):
    return (word >> lo) & ((1 << n) - 1)


def mask(w, z, y, x):
    m = ''.join(c for c, on in zip('xyzw', (x, y, z, w)) if on)
    return '' if m == 'xyzw' else '.' + m


def constant_names(prog):
    names = {}
    for p in prog.params:
        r = p['resource']
        if r.startswith('c[') and p['dir'] == 'in':
            names.setdefault(int(r[2:-1]), p['name'])
    # A matrix's rows: the first is named for it, the next ones as its rows.
    for p in prog.params:
        if p['type'].endswith('4x4') and p['resource'].startswith('c['):
            base = int(p['resource'][2:-1])
            for i in range(4):
                names[base + i] = '%s[%d]' % (p['name'], i)
    return names


def source(value, absolute, input_reg, const_reg, index_const, names):
    kind, temp = bits(value, 0, 2), bits(value, 2, 6)
    swz = ''.join('xyzw'[bits(value, lo, 2)] for lo in (14, 12, 10, 8))
    if kind == 1:
        name = 'R%d' % temp
    elif kind == 2:
        name = 'v[%d]' % input_reg
    elif kind == 3:
        name = 'c[%s%d]' % ('A0.x+' if index_const else '', const_reg)
        if const_reg in names:
            name += '{%s}' % names[const_reg]
    else:
        name = '?%d' % kind
    if swz != 'xyzw':
        name += '.' + (swz[0] if len(set(swz)) == 1 else swz)
    if absolute:
        name = '|%s|' % name
    if bits(value, 16, 1):
        name = '-' + name
    return name


def disassemble(prog):
    names = constant_names(prog)
    code = prog.ucode
    lines = []
    for n in range(len(code) // 16):
        d0, d1, d2, d3 = struct.unpack('>4I', code[n * 16:n * 16 + 16])
        src0 = (bits(d1, 0, 8) << 9) | bits(d2, 23, 9)
        src1 = bits(d2, 6, 17)
        src2 = (bits(d2, 0, 6) << 11) | bits(d3, 21, 11)
        inp, const = bits(d1, 8, 4), bits(d1, 12, 10)
        vop, sop = VECTOR[bits(d1, 22, 5)], SCALAR[bits(d1, 27, 5)]
        absolute = [bits(d0, 21, 1), bits(d0, 22, 1), bits(d0, 23, 1)]
        idx = bits(d3, 1, 1)
        srcs = [source(s, a, inp, const, idx, names) for s, a in zip((src0, src1, src2), absolute)]
        vtemp, stemp, out = bits(d0, 15, 6), bits(d3, 7, 6), bits(d3, 2, 5)
        vec_out = bits(d0, 30, 1)
        sat = '_sat' if bits(d0, 26, 1) else ''
        vmask = mask(bits(d3, 13, 1), bits(d3, 14, 1), bits(d3, 15, 1), bits(d3, 16, 1))
        smask = mask(bits(d3, 17, 1), bits(d3, 18, 1), bits(d3, 19, 1), bits(d3, 20, 1))
        parts = []
        if vop != 'NOP':
            dests = []
            if vtemp != 63:
                dests.append('R%d%s' % (vtemp, vmask))
            if out != 31 and vec_out:
                dests.append('o[%s]%s' % (OUTPUTS[out] if out < len(OUTPUTS) else out, vmask))
            count = VECTOR_SOURCES.get(vop, 2)
            parts.append('%s%s %s, %s' % (vop, sat, ' & '.join(dests) or '-', ', '.join(srcs[:count])))
        if sop != 'NOP':
            dests = []
            if stemp != 63:
                dests.append('R%d%s' % (stemp, smask))
            if out != 31 and not vec_out:
                dests.append('o[%s]%s' % (OUTPUTS[out] if out < len(OUTPUTS) else out, smask))
            parts.append('%s%s %s, %s' % (sop, sat, ' & '.join(dests) or '-', srcs[2]))
        end = '  ; end' if bits(d3, 0, 1) else ''
        lines.append('%3d  %s%s' % (n, '  ||  '.join(parts) or 'NOP', end))
    return lines


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument('program')
    args = ap.parse_args(argv)
    prog = CgProgram(Path(args.program).read_bytes())
    if prog.is_fragment:
        raise SystemExit('a fragment program: use rsxfp.py')
    print(prog.header_summary())
    for line in disassemble(prog):
        print(line)


if __name__ == '__main__':
    main()
