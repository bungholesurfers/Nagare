#!/usr/bin/env python3
"""Read a running RPCS3's memory through its IPC server, which speaks PINE.

Reads only: the PS3's memory as RPCS3 holds it while your own firmware runs, by the PS3's own
addresses, without stopping the emulator or writing a savestate. `dump` writes what it reads
into a file of your choosing (keep it under re-work/, which is not committed).

PINE (Protocol for Instrumentation of Network Emulators) is a small request and reply
protocol over a socket - on Windows TCP on 127.0.0.1, on a port RPCS3 calls the IPC Server
Port (28012 unless set otherwise; RPCS3 keeps the setting in config/ipc.yml). Every number
is little-endian on the wire:

  request   u32 size of the whole packet, then one or more commands, each an opcode byte and
            its arguments
  reply     u32 size of the whole packet, a result byte (0 done, 0xff failed), then each
            command's answer in order

  0x00-0x03  read 8, 16, 32, 64 bits    u32 address        the value
  0x08       version                    -                  u32 length, the text
  0x0b       title                      -                  u32 length, the text
  0x0c       id                         -                  u32 length, the text
  0x0f       status                     -                  u32: 0 running, 1 paused, 2 shut down

The protocol also has writes (0x04-0x07) and savestates (0x09, 0x0a), which this tool does not
send. Several commands in one packet are answered together or fail together, so a read that
crosses memory nothing is mapped at fails as a whole: `dump` and `read` then halve the
request until they have found which bytes are there.

Not yet tried against RPCS3 itself: the above is the protocol as PCSX2 documents it, and
`selftest` holds this client to a server of its own that follows it. Two things only a
running RPCS3 can tell, which `order` and the first packet of every read find out: whether it
answers several commands in a packet (if not, they are sent one at a time), and how a 32-bit
read is ordered against the bytes it covers.

  python tools/re/pine.py selftest
  python tools/re/pine.py info
  python tools/re/pine.py order 0x10000
  python tools/re/pine.py read 0x10000 64
  python tools/re/pine.py dump 0x10000 0x200000 re-work/vsh/live-0x10000.bin
"""
import argparse
import socket
import struct
import sys
import threading

READ8, READ16, READ32, READ64 = 0, 1, 2, 3
VERSION, TITLE, ID, STATUS = 0x08, 0x0b, 0x0c, 0x0f
READ_SIZE = {READ8: 1, READ16: 2, READ32: 4, READ64: 8}
TEXT = (VERSION, TITLE, ID)
STATES = {0: 'running', 1: 'paused', 2: 'shut down'}
DEFAULT_PORT = 28012


class Failed(Exception):
    """The emulator answered that it could not do what the packet asked."""


class Pine:
    def __init__(self, host='127.0.0.1', port=DEFAULT_PORT, timeout=5.0):
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.batch = None       # how many reads a packet may carry; found on the first read

    def close(self):
        self.sock.close()

    def _receive(self, count):
        data = b''
        while len(data) < count:
            part = self.sock.recv(count - len(data))
            if not part:
                raise ConnectionError('the emulator closed the connection')
            data += part
        return data

    def ask(self, commands):
        """Sends `commands`, each (opcode, address or None), in one packet; their answers."""
        body = b''.join(struct.pack('<B', op) + (b'' if address is None else struct.pack('<I', address))
                        for op, address in commands)
        self.sock.sendall(struct.pack('<I', 4 + len(body)) + body)
        size, = struct.unpack('<I', self._receive(4))
        reply = self._receive(size - 4)
        if not reply or reply[0] != 0:
            raise Failed()
        answers, at = [], 1
        for op, _ in commands:
            if op in READ_SIZE:
                width = READ_SIZE[op]
                if at + width > len(reply):
                    raise ShortReply(len(answers))
                answers.append(int.from_bytes(reply[at:at + width], 'little'))
                at += width
            elif op in TEXT:
                length, = struct.unpack_from('<I', reply, at)
                answers.append(reply[at + 4:at + 4 + length].split(b'\0')[0].decode('utf-8', 'replace'))
                at += 4 + length
            elif op == STATUS:
                answers.append(struct.unpack_from('<I', reply, at)[0])
                at += 4
            else:
                raise ValueError('no answer known for opcode 0x%02x' % op)
        return answers

    def text(self, op):
        return self.ask([(op, None)])[0]

    def status(self):
        return self.ask([(STATUS, None)])[0]

    def read(self, address, width=4):
        """One value of `width` bytes at `address`, as the emulator answers it."""
        op = {1: READ8, 2: READ16, 4: READ32, 8: READ64}[width]
        return self.ask([(op, address)])[0]

    def _many(self, start, count):
        """`count` bytes from `start` in one packet, or one at a time where packets carry one."""
        if self.batch is None:
            # Two reads in a packet: answered together, or the packet's first alone.
            try:
                self.ask([(READ8, start), (READ8, start)])
                self.batch = 2048
            except ShortReply:
                self.batch = 1
        if self.batch == 1:
            return bytes(self.ask([(READ8, start + i)])[0] for i in range(count))
        return bytes(self.ask([(READ8, start + i) for i in range(count)]))

    def read_bytes(self, start, count, progress=None):
        """(bytes, holes): `count` bytes from `start`, zero where nothing is mapped, and the
        (address, length) stretches that could not be read."""
        out, holes = bytearray(count), []

        def fetch(at, n):
            try:
                out[at - start:at - start + n] = self._many(at, n)
            except Failed:
                if n == 1:
                    if holes and holes[-1][0] + holes[-1][1] == at:
                        holes[-1] = (holes[-1][0], holes[-1][1] + 1)
                    else:
                        holes.append((at, 1))
                    return
                half = n // 2
                fetch(at, half)
                fetch(at + half, n - half)

        try:
            self._many(start, 1)
        except Failed:
            pass
        step = self.batch or 2048
        for at in range(start, start + count, step):
            fetch(at, min(step, start + count - at))
            if progress:
                progress(at - start + step, count)
        return bytes(out), holes


class ShortReply(Exception):
    """A reply held fewer answers than the packet had commands: `args[0]` of them."""


# --- a server of this tool's own, to hold the client to the protocol ------------------------

class Mock(threading.Thread):
    """PINE over a pretended memory: `memory` from `base`, a hole of `hole` bytes inside it."""

    def __init__(self, memory, base, hole, batches=True):
        super().__init__(daemon=True)
        self.memory, self.base, self.hole, self.batches = memory, base, hole, batches
        self.listener = socket.socket()
        self.listener.bind(('127.0.0.1', 0))
        self.listener.listen(1)
        self.port = self.listener.getsockname()[1]

    def mapped(self, address, width):
        inside = self.base <= address and address + width <= self.base + len(self.memory)
        return inside and not (address < self.hole[0] + self.hole[1] and self.hole[0] < address + width)

    def run(self):
        conn, _ = self.listener.accept()
        with conn:
            while True:
                head = conn.recv(4)
                if len(head) < 4:
                    return
                size, = struct.unpack('<I', head)
                body = b''
                while len(body) < size - 4:
                    body += conn.recv(size - 4 - len(body))
                answer, at, ok = b'', 0, True
                while at < len(body) and ok:
                    op = body[at]
                    at += 1
                    if op in READ_SIZE:
                        address, = struct.unpack_from('<I', body, at)
                        at += 4
                        width = READ_SIZE[op]
                        if not self.mapped(address, width):
                            ok = False
                            break
                        # As a big-endian machine's emulator would: the value the bytes spell.
                        value = int.from_bytes(self.memory[address - self.base:address - self.base + width], 'big')
                        answer += value.to_bytes(width, 'little')
                    elif op in TEXT:
                        text = {VERSION: b'Mock 1.0', TITLE: b'A title', ID: b'ABCD12345'}[op] + b'\0'
                        answer += struct.pack('<I', len(text)) + text
                    elif op == STATUS:
                        answer += struct.pack('<I', 0)
                    else:
                        ok = False
                    if not self.batches:
                        break
                reply = (b'\0' + answer) if ok else b'\xff'
                conn.sendall(struct.pack('<I', 4 + len(reply)) + reply)


def cmd_selftest(args):
    memory = bytes((i * 7 + 3) & 255 for i in range(10000))
    base, hole = 0x10000, (0x10000 + 4100, 300)
    failures = 0

    def expect(what, got, want):
        nonlocal failures
        if got != want:
            failures += 1
            print('FAILED %s: %r, not %r' % (what, got, want))

    for batches in (True, False):
        server = Mock(memory, base, hole, batches)
        server.start()
        pine = Pine(port=server.port)
        name = 'several commands a packet' if batches else 'one command a packet'
        expect(name + ': version', pine.text(VERSION), 'Mock 1.0')
        expect(name + ': id', pine.text(ID), 'ABCD12345')
        expect(name + ': status', pine.status(), 0)
        expect(name + ': a 32-bit read', pine.read(base + 8, 4), int.from_bytes(memory[8:12], 'big'))
        count = 6000 if batches else 4500
        data, holes = pine.read_bytes(base, count)
        want = bytearray(memory[:count])
        want[4100:4400] = bytes(300)
        expect(name + ': the bytes', data, bytes(want))
        expect(name + ': the hole', holes, [hole])
        expect(name + ': the packets', pine.batch, 2048 if batches else 1)
        try:
            pine.read(base + len(memory), 4)
            expect(name + ': a read past the end', 'answered', 'failed')
        except Failed:
            pass
        pine.close()
    print('selftest: %s' % ('%d failed' % failures if failures else 'the client agrees with the protocol, with and without several commands a packet'))
    return 1 if failures else 0


# --- commands -------------------------------------------------------------------------------

def connect(args):
    try:
        return Pine(args.host, args.port)
    except OSError as error:
        sys.exit('no IPC server at %s:%d (%s). In RPCS3 the IPC server has to be switched on '
                 '(its setting, kept in config/ipc.yml) and something has to be running.' % (args.host, args.port, error))


def cmd_info(args):
    pine = connect(args)
    for label, op in (('version', VERSION), ('title', TITLE), ('id', ID)):
        try:
            print('%-8s %s' % (label, pine.text(op)))
        except Failed:
            print('%-8s (not answered)' % label)
    try:
        state = pine.status()
        print('%-8s %s' % ('status', STATES.get(state, state)))
    except Failed:
        print('status   (not answered)')
    return 0


def cmd_order(args):
    """How a 32-bit read is ordered against the four bytes it covers."""
    pine = connect(args)
    data, holes = pine.read_bytes(args.address, 4)
    if holes:
        print('nothing is mapped at 0x%08x' % args.address)
        return 1
    value = pine.read(args.address, 4)
    print('bytes at 0x%08x: %s' % (args.address, data.hex(' ')))
    print('32-bit read:        0x%08x' % value)
    if value == int.from_bytes(data, 'big'):
        print('the value the bytes spell, first byte highest: the PS3\'s own order')
    elif value == int.from_bytes(data, 'little'):
        print('the bytes taken as they lie, first byte lowest: turn a wide read over before using it')
    else:
        print('neither order of those bytes: the memory changed between the reads, or the read is of something else')
    print('packets carry %s' % ('several commands' if pine.batch != 1 else 'one command each'))
    return 0


def cmd_read(args):
    pine = connect(args)
    data, holes = pine.read_bytes(args.address, args.count)
    gone = set()
    for at, n in holes:
        gone.update(range(at, at + n))
    for row in range(0, len(data), 16):
        cells = ['--' if args.address + row + i in gone else '%02x' % data[row + i] for i in range(min(16, len(data) - row))]
        text = ''.join(chr(b) if 32 <= b < 127 else '.' for b in data[row:row + 16])
        print('%08x  %-47s  %s' % (args.address + row, ' '.join(cells), text))
    return 0


def cmd_dump(args):
    pine = connect(args)
    shown = [0]

    def progress(done, of):
        tenth = 10 * min(done, of) // of
        if tenth > shown[0]:
            shown[0] = tenth
            print('  %d%%' % (10 * tenth), file=sys.stderr)

    data, holes = pine.read_bytes(args.address, args.length, progress)
    with open(args.out, 'wb') as f:
        f.write(data)
    print('%d bytes from 0x%08x into %s' % (len(data), args.address, args.out))
    for at, n in holes:
        print('  nothing mapped: 0x%08x, %d bytes (zero in the file)' % (at, n))
    return 0


def number(text):
    return int(text, 0)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    parser.add_argument('--host', default='127.0.0.1')
    parser.add_argument('--port', type=int, default=DEFAULT_PORT, help='the IPC Server Port (default %d)' % DEFAULT_PORT)
    sub = parser.add_subparsers(dest='command', required=True)
    p = sub.add_parser('selftest', help='the client against a server of its own; no emulator needed')
    p.set_defaults(run=cmd_selftest)
    p = sub.add_parser('info', help='the emulator\'s version, what runs in it, and its state')
    p.set_defaults(run=cmd_info)
    p = sub.add_parser('order', help='how a 32-bit read is ordered against its bytes')
    p.add_argument('address', type=number)
    p.set_defaults(run=cmd_order)
    p = sub.add_parser('read', help='a hex dump of some bytes')
    p.add_argument('address', type=number)
    p.add_argument('count', type=number, nargs='?', default=64)
    p.set_defaults(run=cmd_read)
    p = sub.add_parser('dump', help='a stretch of memory into a file')
    p.add_argument('address', type=number)
    p.add_argument('length', type=number)
    p.add_argument('out')
    p.set_defaults(run=cmd_dump)
    args = parser.parse_args(argv)
    return args.run(args)


if __name__ == '__main__':
    sys.exit(main())
