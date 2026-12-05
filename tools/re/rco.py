#!/usr/bin/env python3
"""Read the PS3's .rco UI resource containers (dev_flash/vsh/resource/*.rco).

Reads only your own firmware files and writes into re-work/ (gitignored). Extracted
firmware assets must never be committed.

The layout below was checked against the 122 containers of firmware 4.93 (`check` runs
those checks again). The starting point was the PSP format as RCOMage documents it
(ZiNgA BuRgA's rcofile.h, rcoreader.c, rcowriter.c and attribute maps, LGPL 2.1,
https://github.com/kakaroto/RCOMage); nothing of it is copied here, and docs/ui/rco.md
says which parts the bytes confirmed and where the PS3's files differ.

  Header, 0xa4 bytes, big-endian words: 'FRP\\0', version (0x130), 0, compression (0x10
        zlib, 0 none); the offsets of the main, script, text, sound, model and image
        tables, one unused, font, object and animation tables (-1 when absent); then
        (offset, size) pairs: text data, labels, events; the text, image, model, sound,
        object and animation lookup tables; image, sound and model data; three -1.

  Compression: with 0x10 the header is followed by u32 packed size, u32 unpacked size,
        u32 size of the largest language's text, and a zlib stream holding everything
        from the main table to the events. Offsets into that part count as if it lay
        unpacked at 0xa4. Text, image and sound data stay outside it, at file offsets.

  Entry, 0x28 bytes: u8 table id, u8 type, u16 0, label (offset in the labels, -1 for
        none), 0x28 for an entry that is not a table, its size when it has children
        (0x28 + its own data, so the first child follows), child count, distance to the
        next sibling (0 for the last), distance back to the previous one, distance back
        to the parent, two zeros. An entry's data follows it, then its children.

  Tables (id): 1 main, 3 text, 4 images, 5 models, 6 sounds, 7 fonts, 8 objects, 9
        animations. Type 0 is the table itself.

  Text (3/1), one per language: u16 language, u16 format (0 UTF-8, 1 UTF-16BE, 2, taken
        for UTF-32BE and not yet checked), count,
        then (label, byte length, offset) per string. Uncompressed, the offsets run
        through one block for all languages; compressed, each language has a record of
        its own - u16 language, u16 1, distance to the next record (0 for the last),
        packed size, unpacked size, zlib stream - and its offsets start at 0.

  Image (4/1): u16 format (0 PNG, 1 JPEG, 5 GIM), u8 unknown, u8 compression (1 zlib),
        size in the file, offset in the image data, 1, and when compressed its unpacked
        size.

  Sound (6/1): u16 format (1 VAG), u8 channels, u8 0, total size, offset in the sound
        data, then (size, offset) for two channels, (0, -1) for one that is absent. Each
        channel is a whole 'VAGp' file.

  Objects (8/n) and animation steps (9/n) are rows of words whose layout goes by the
        type (OBJECTS, STEPS below). A reference takes two words: u16 kind, u16 0, value
        - 0x400 an event (offset of its string in the events), 0x401 a text (index into
        the languages' strings), 0x402 image, 0x405 font, 0x407 and 0x409 object, 0x408
        animation (offset of the entry), 0xffff none.

  Lookup tables: one word per slot, the offset of an entry, 0 when empty. A label's
        slot is the sum of its bytes modulo the slot count, the next free slot when taken.
        For text there is a table per language id, 20 of them whichever languages the
        file has, each of as many slots as a language has strings and holding the offsets
        of that language's (label, length, offset) records.

The names of object types and of their fields are RCOMage's, given to the PSP's files;
`tree` marks with '?' the words nobody has named and prints them in hex.

Usage:
  rco.py info    <file.rco> [file...] [--brief]
  rco.py tree    <file.rco> [--table NAME] [--raw]
  rco.py strings <file.rco> [--lang ID|all]
  rco.py extract <file.rco> [-o OUTDIR] [--match TEXT] [--images] [--sounds]
  rco.py check   <file.rco> [file...]
"""

import argparse
import struct
import sys
import textwrap
import zlib
from collections import Counter
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]

MAGIC = b'FRP\0'
HEADER = 0xa4
ENTRY = 0x28
NONE = 0xFFFFFFFF

FIELDS = """magic version zero compression
    main script text sound model image unused font object anim
    text_data text_size labels labels_size events events_size
    text_slots text_slots_size image_slots image_slots_size model_slots model_slots_size
    sound_slots sound_slots_size object_slots object_slots_size anim_slots anim_slots_size
    image_data image_size sound_data sound_size model_data model_size
    end0 end1 end2""".split()

TABLES = {1: 'main', 2: 'script', 3: 'text', 4: 'image', 5: 'model', 6: 'sound', 7: 'font',
          8: 'object', 9: 'anim'}

# The PS3's system languages, in the order of the SDK's CELL_SYSUTIL_LANG_* constants.
LANGUAGES = ['Japanese', 'English (US)', 'French', 'Spanish', 'German', 'Italian', 'Dutch',
             'Portuguese (PT)', 'Russian', 'Korean', 'Chinese (trad.)', 'Chinese (simpl.)',
             'Finnish', 'Swedish', 'Danish', 'Norwegian', 'Polish', 'Portuguese (BR)',
             'English (GB)', 'Turkish']
TEXT_CODECS = {0: 'utf-8', 1: 'utf-16-be', 2: 'utf-32-be'}

IMAGE_FORMATS = {0: 'png', 1: 'jpg', 2: 'tif', 3: 'gif', 4: 'bmp', 5: 'gim'}
IMAGE_MAGIC = {0: b'\x89PNG', 1: b'\xff\xd8', 5: b'.GIM'}

REFS = {0x400: 'event', 0x401: 'text', 0x402: 'image', 0x403: 'model', 0x405: 'font',
        0x407: 'object', 0x408: 'anim', 0x409: 'object', 0xffff: 'none'}
REF_TABLE = {0x402: 4, 0x403: 5, 0x405: 7, 0x407: 8, 0x408: 9, 0x409: 8}

# Layouts, a token per field: f a float, i an integer, u a word nobody has named, r a
# reference (two words), g a place in the layout tables; a count after the letter, a name
# after a colon. A named float or place with a count is one vector; anything else with a
# count is that many fields.
#
# A place in the layout tables stands in for a position or a size that depends on the
# resolution: the low half of the word is a line of dev_flash/vsh/etc/layout_grid_table_
# <height>.txt and the high half a line of layout_factor_table_<height>.txt, both counted
# from 0. `tree` prints it as line/factor, and `-` for 0/0 (a position) or 0/1 (a size),
# which every object without a place holds. Checked on the two logos of the boot screens:
# their lines hold 1024 x 64 and 1200 x 128 at 1080, the textures' own sizes.
PLACED = 'f3:pos f4:colour f3:size f3:scale u:anchorMode r:onInit g3:posGrid g3:sizeGrid'

# The fields' names are psdevwiki's (its page RCOXML Objects, as edited on 9 August 2026), the
# object's own prefix dropped: `buttonOnPush` there is `onPush` here. The sizes are the bytes'
# own, which `check` holds every file to, and the page agrees with them object by object. Many
# of the page's names are its guesses - the events and images of objects whose every use in
# the firmware holds nothing, above all (spin, itemspin, edit, clock, llist, ilist) - and a
# word it has no name for is left without one here. The places it calls overrides, beyond the
# six every placed object has, are read as places in the layout tables too.
OBJECTS = {
    0x01: ('page', 'u:mode r:onInit r:onCancel r:onContext r:onActivate'),
    0x02: ('plane', PLACED + ' r:image i:resizeMode'),
    0x03: ('button', PLACED + ' r:imageBase r:imageShadow r:imageFocus r:text r:onPush'
           ' r:onFocusIn r:onFocusOut r:onFocusLeft r:onFocusRight r:onFocusUp r:onFocusDown r:onContext i'),
    0x04: ('xmenu', PLACED + ' i:itemNum r:onPush r:onContext r:onCursorMove r:onScrollIn'
           ' r:onScrollOut'),
    0x05: ('xmlist', 'u r:image r:text'),
    0x06: ('xlist', PLACED + ' i:itemNum r:onCursorMove r:onScrollIn r:onScrollOut r:onPush'
           ' r:onContext r:onFocusLeft r:onFocusRight'),
    0x07: ('progress', PLACED + ' f f r:imageBase r:imageSlider r:imageBaseShadow'),
    0x08: ('scroll', PLACED + ' f f u r:imageBase r:imageSlider r:imageArrow r:imageBaseShadow'
           ' r:imageArrowShadow'),
    0x09: ('mlist', PLACED + ' i:itemNum u i:itemDefault i f:itemSpacing g3:overrideGrid r:image'
       ' r:onPush r:onCursorMove r:onFocusIn r:onFocusOut r:onFocusLeft r:onFocusRight r:onFocusUp r:onFocusDown r:onScrollIn r:onScrollOut'),
    0x0a: ('mitem', 'r:textOrImage1 r:textOrImage2 r:textOrImage3'),
    0x0c: ('xitem', 'r:image r:text r'),
    0x0d: ('text', PLACED + ' r:message r:fontStyle u:fontMode u f:fontSizeY f3:topColour f3:bottomColour'
       ' f:lineSpacing u3 f:characterSpacing f3:shadowOffset f4:shadowColour u3 f4 i:resizeMode'
       ' g:fontSizeYGrid g2:overrideGrid'),
    0x0e: ('modelobject', PLACED + ' r:name'),
    0x0f: ('spin', PLACED + ' u u r:imageArrow r:imageArrowShadow r:onDecide r:onCancel r:onRollIn'
           ' r:onCursorMove r:onFocusIn r:onFocusOut r:onFocusLeft r:onFocusRight r:onFocusUp r:onFocusDown'),
    0x10: ('action', 'r:text'),
    0x11: ('itemspin', PLACED + ' i i i i u f r:imageArrow r:imageArrowShadow r:onDecide r:onCancel'
           ' r:onRollIn r:onCursorMove r:onFocusIn r:onFocusOut r:onFocusLeft r:onFocusRight r:onFocusUp r:onFocusDown'),
    0x12: ('group', PLACED),
    0x13: ('llist', PLACED + ' i:itemNum u f g2:overrideGrid r:onFocusIn r:onFocusOut r:onFocusLeft r:onFocusRight r:onFocusUp r:onFocusDown r:onScrollIn r:onScrollOut'),
    0x14: ('litem', 'r:text r r'),
    0x15: ('edit', PLACED + ' u u u u r:imageBase r:imageShadow r:onDecide r:onCancel'
           ' r:onFocusIn r:onFocusOut r:onFocusLeft r:onFocusRight r:onFocusUp r:onFocusDown r:onTick'),
    0x16: ('clock', PLACED + ' u f r:textAm r:textPm r:imageBase r:imageShadow r:onDecide r:onCancel'
           ' r:onFocusIn r:onFocusOut r:onFocusLeft r:onFocusRight r:onFocusUp r:onFocusDown r:onTick'),
    0x17: ('ilist', PLACED + ' f g:overrideGrid r:onFocusIn r:onFocusOut r:onFocusLeft r:onFocusRight r:onFocusUp r:onFocusDown r:onPush'),
    0x18: ('iitem', 'u r:text r:textAlt'),
    0x19: ('icon', PLACED + ' r:imageBase r:imageShadow r:imageFocus'),
    0x1a: ('ubutton', None),
    0x1c: ('checkboxgroup', PLACED + ' i:itemNum u i:itemDefault i f:itemSpacing g3:overrideGrid r:image'
       ' r:onPush r:onCursorMove r:onFocusIn r:onFocusOut r:onFocusLeft r:onFocusRight r:onFocusUp r:onFocusDown r:onScrollIn r:onScrollOut'),
    0x1d: ('checkboxitem', 'r:text r:imageBase r:imageShadow'),
    0x1e: ('meter', PLACED + ' u i u r:onChange r:imageOn r:imageOff r:imageFocus r:imageBg'),
    0x1f: ('editbox', PLACED + ' r:message r:fontStyle u:fontMode u f:fontSizeY f3:topColour f3:bottomColour'
       ' f:lineSpacing u3 f:characterSpacing f3:shadowOffset f4:shadowColour u3 f4 i:resizeMode'
       ' g:fontSizeYGrid g2:overrideGrid'
           ' r:imageField r:imageFocus r:onPush r:onFocusIn r:onFocusOut r:onFocusLeft r:onFocusRight r:onFocusUp r:onFocusDown'),
}

STEPS = {
    0x01: ('animation', ''),
    0x02: ('moveto', None),
    0x03: ('recolour', 'r:object f:duration i:accel f4:colour'),
    0x04: ('rotate', None),
    0x05: ('resize', 'r:object f:duration i:accel f3:size'),
    0x06: ('fade', 'r:object f:duration i:accel f:alpha'),
    0x07: ('delay', 'f:time'),
    0x08: ('event', 'r:event'),
    0x09: ('lock', 'u'),
    0x0a: ('unlock', 'u'),
    0x0b: ('slideout', None),
}


def layout(spec):
    """A layout string as a list of (kind, name, words, first word)."""
    fields = []
    word = 0
    for token in spec.split():
        head, _, name = token.partition(':')
        kind, count = head[0], int(head[1:] or 1)
        if kind in 'fg' and name:
            fields.append((kind, name, count, word))
            word += count
            continue
        for _ in range(count):
            size = 2 if kind == 'r' else 1
            fields.append((kind, name or None, size, word))
            word += size
    return fields


def layout_of(entry):
    table = OBJECTS if entry.id == 8 else STEPS if entry.id == 9 else {}
    spec = table.get(entry.type, (None, None))[1]
    return None if spec is None else layout(spec)


def type_name(entry):
    if entry.type == 0:
        return TABLES.get(entry.id, 'table%d' % entry.id) + ' table'
    if entry.id == 3:
        return 'language'
    if entry.id == 8:
        return OBJECTS.get(entry.type, ('object0x%02x' % entry.type,))[0]
    if entry.id == 9:
        return STEPS.get(entry.type, ('step0x%02x' % entry.type,))[0]
    return TABLES.get(entry.id, 'entry%d' % entry.id)


class Entry:
    def __init__(self, off, words):
        self.off = off
        (self.id, self.type, self.zero, self.label_off, self.head, self.size, self.count,
         self.next, self.prev, self.parent, self.zero1, self.zero2) = words
        self.data = b''
        self.slack = 0          # bytes between a known layout's end and the next entry
        self.children = []
        self.label = None

    def words(self):
        n = len(self.data) // 4
        return struct.unpack('>%dI' % n, self.data[:n * 4])

    def walk(self, depth=0):
        yield depth, self
        for child in self.children:
            yield from child.walk(depth + 1)


class Rco:
    def __init__(self, raw):
        if raw[:4] != MAGIC:
            raise ValueError('not a PS3 .rco (magic %r)' % raw[:4])
        self.raw = raw
        self.h = dict(zip(FIELDS, struct.unpack('>41I', raw[:HEADER])))
        self.version = self.h['version']
        self.compression = self.h['compression'] >> 4
        self.packed = None
        if self.compression == 0:
            self.tab = raw
        elif self.compression == 1:
            packed, unpacked, self.longest_text = struct.unpack('>3I', raw[HEADER:HEADER + 12])
            body = zlib.decompress(raw[HEADER + 12:HEADER + 12 + packed])
            if len(body) != unpacked:
                raise ValueError('tables inflate to %d bytes, header says %d' % (len(body), unpacked))
            self.packed = (packed, unpacked)
            self.tab = raw[:HEADER] + body
        else:
            raise ValueError('compression %d is not handled' % self.compression)
        self.by_off = {}
        self.root = self._entry(self.h['main'], self._tree_end())
        self.tables = {t.id: t for t in self.root.children}
        self._text = None

    # --- the tables -----------------------------------------------------------------

    def _tree_end(self):
        """Where the entries stop: the first of the sections that follow them."""
        after = [self.h[k] for k in ('labels', 'events', 'text_slots', 'image_slots',
                                     'model_slots', 'sound_slots', 'object_slots', 'anim_slots')
                 if self.h[k] != NONE and self.h[k] > self.h['main']]
        if not self.compression and self.h['text_data'] != NONE:
            after.append(self.h['text_data'])
        return min(after + [len(self.tab)])

    def _entry(self, off, limit):
        if off + ENTRY > len(self.tab):
            raise ValueError('entry at 0x%x runs past the tables' % off)
        e = Entry(off, struct.unpack('>BBH9I', self.tab[off:off + ENTRY]))
        self.by_off[off] = e
        if e.label_off != NONE:
            e.label = self.cstr(self.h['labels'] + e.label_off)
        end = off + e.next if e.next else limit
        body_end = end
        if e.count:
            if e.size < ENTRY:
                raise ValueError('entry at 0x%x has children but no size' % off)
            body_end = off + e.size
        e.data = self.tab[off + ENTRY:body_end]
        known = self._data_size(e)
        if known is not None and not e.count and known <= len(e.data):
            e.slack = len(e.data) - known
            e.data = e.data[:known]
        child = body_end
        for i in range(e.count):
            c = self._entry(child, end)
            e.children.append(c)
            if not c.next and i + 1 < e.count:
                raise ValueError('entry at 0x%x: child %d of %d has no next' % (off, i + 1, e.count))
            child += c.next
        return e

    def _data_size(self, e):
        """The size an entry's data should have, where its type tells."""
        if e.type == 0 or e.id == 1:
            return 0
        d = self.tab[e.off + ENTRY:e.off + ENTRY + 12]
        if e.id == 3:
            return 8 + 12 * struct.unpack('>I', d[4:8])[0]
        if e.id in (4, 5):
            return 20 if d[3] else 16
        if e.id == 6:
            return 12 + 8 * max(d[2], 2)
        if e.id == 7:
            return 12
        fields = layout_of(e)
        if fields is None:
            return None
        return 4 * sum(f[2] for f in fields)

    def cstr(self, off):
        end = self.tab.index(b'\0', off)
        return self.tab[off:end].decode('latin1')

    def event(self, off):
        return self.cstr(self.h['events'] + off)

    def table(self, name):
        ids = {v: k for k, v in TABLES.items()}
        return self.tables.get(ids[name])

    def entries(self, name):
        t = self.table(name)
        return t.children if t else []

    # --- text -------------------------------------------------------------------------

    def text_blocks(self):
        """{language: bytes} - where each language's string offsets point."""
        if self._text is not None:
            return self._text
        blocks = {}
        off, size = self.h['text_data'], self.h['text_size']
        if off != NONE and size:
            if not self.compression:
                shared = self.raw[off:off + size]
                blocks = {struct.unpack('>H', e.data[:2])[0]: shared for e in self.entries('text')}
            else:
                while True:
                    lang, one, nxt, packed, unpacked = struct.unpack('>HHIII', self.raw[off:off + 16])
                    data = zlib.decompress(self.raw[off + 16:off + 16 + packed])
                    if len(data) != unpacked or one != 1:
                        raise ValueError('text record at 0x%x is not as expected' % off)
                    blocks[lang] = data
                    if not nxt:
                        break
                    off += nxt
        self._text = blocks
        return blocks

    def languages(self):
        """[(language, format, [(label, text bytes)])] in the file's order."""
        out = []
        blocks = self.text_blocks()
        for e in self.entries('text'):
            lang, fmt, count = struct.unpack('>HHI', e.data[:8])
            block = blocks.get(lang, b'')
            rows = []
            for i in range(count):
                label, size, off = struct.unpack('>3I', e.data[8 + i * 12:20 + i * 12])
                name = self.cstr(self.h['labels'] + label) if label != NONE else None
                rows.append((name, block[off:off + size]))
            out.append((lang, fmt, rows))
        return out

    def text_label(self, index):
        for _, _, rows in self.languages():
            if index < len(rows):
                return rows[index][0]
        return None

    # --- resources ----------------------------------------------------------------------

    def image(self, e, inflate=True):
        """(format, compression, unknown byte, bytes) of an image or model entry."""
        fmt, unknown, comp, packed, off, one = struct.unpack('>HBBIII', e.data[:16])
        base = self.h['image_data' if e.id == 4 else 'model_data']
        data = self.raw[base + off:base + off + packed]
        if comp == 1 and inflate:
            data = zlib.decompress(data)
        elif comp > 1:
            raise ValueError('image compression %d is not handled' % comp)
        return fmt, comp, unknown, data

    def sound(self, e):
        """(format, [bytes per channel]) of a sound entry."""
        fmt, channels, _, total, off = struct.unpack('>HBBII', e.data[:12])
        base = self.h['sound_data']
        out = []
        for i in range(channels):
            size, start = struct.unpack('>II', e.data[12 + i * 8:20 + i * 8])
            out.append(self.raw[base + start:base + start + size])
        return fmt, out

    # --- objects and animations ---------------------------------------------------------

    def ref(self, kind_word, value):
        """A reference as text, and whether it resolved."""
        kind, low = kind_word >> 16, kind_word & 0xffff
        name = REFS.get(kind)
        if name is None or low:
            return '?ref(0x%08x, 0x%x)' % (kind_word, value), False
        if kind == 0xffff:
            return ('none', True) if value == NONE else ('none(0x%x)' % value, False)
        if kind == 0x400:
            if value >= self.h['events_size']:
                return 'event:?0x%x' % value, False
            return 'event:%r' % self.event(value), True
        if kind == 0x401:
            label = self.text_label(value)
            return 'text:%s' % (label if label is not None else '?%d' % value), label is not None
        target = self.by_off.get(value)
        tag = name if kind != 0x407 else 'object(0x407)'
        if target is None or target.id != REF_TABLE[kind] or target.type == 0:
            return '%s:?0x%x' % (tag, value), False
        return '%s:%s' % (tag, target.label if target.label is not None else '@0x%x' % value), True

    def fields(self, e):
        """[(name, text)] for an object or animation step; None when its layout is unknown."""
        fields = layout_of(e)
        if fields is None or 4 * sum(f[2] for f in fields) != len(e.data):
            return None
        w = e.words()
        f32 = lambda i: struct.unpack('>f', struct.pack('>I', w[i]))[0]
        out = []
        for kind, name, size, at in fields:
            if kind == 'f':
                vals = ['%g' % f32(at + i) for i in range(size)]
                text = vals[0] if size == 1 else '(' + ', '.join(vals) + ')'
                out.append((name or '?f%d' % at, text))
            elif kind == 'r':
                out.append((name or 'ref%d' % at, self.ref(w[at], w[at + 1])[0]))
            elif kind == 'i':
                out.append((name or '?i%d' % at, '%d' % w[at]))
            elif kind == 'g':
                vals = ['-' if w[at + i] in (0, 0x10000) else '%d/%d' % (w[at + i] & 0xffff, w[at + i] >> 16)
                        for i in range(size)]
                out.append((name, vals[0] if size == 1 else '(' + ', '.join(vals) + ')'))
            else:
                out.append((name or '?%d' % at, '0x%x' % w[at] if w[at] > 9 else '%d' % w[at]))
        return out


# --- checks -------------------------------------------------------------------------------

def hash_slot(label, slots):
    return sum(label.encode('latin1')) % slots


def check_slots(rco, name, wanted, problems):
    """A lookup table against the labelled entries it should hold."""
    off, size = rco.h[name + '_slots'], rco.h[name + '_slots_size']
    if off == NONE:
        if wanted:
            problems.append('%s: %d labelled entries but no lookup table' % (name, len(wanted)))
        return
    slots = struct.unpack('>%dI' % (size // 4), rco.tab[off:off + size])
    filled = {s for s in slots if s}
    if filled != set(wanted):
        problems.append('%s lookup table: %d slots filled, %d labelled entries, %d in common'
                        % (name, len(filled), len(wanted), len(filled & set(wanted))))
        return
    for target, label in wanted.items():
        i = hash_slot(label, len(slots))
        for _ in range(len(slots)):
            if slots[i] == target:
                break
            if not slots[i]:
                problems.append('%s lookup table: %r is not where its hash probes' % (name, label))
                break
            i = (i + 1) % len(slots)


def check(rco):
    """Everything this reader assumes, tested on one file. Returns (problems, tallies)."""
    problems, tally = [], Counter()
    h = rco.h
    if h['zero'] or h['compression'] & 0xf or h['unused'] != NONE or \
            (h['end0'], h['end1'], h['end2']) != (NONE, NONE, NONE):
        problems.append('header: a constant field is not as expected')
    for tid, name in TABLES.items():
        if tid == 1:
            continue
        t = rco.tables.get(tid)
        if (t.off if t else NONE) != h[name]:
            problems.append('header: %s table pointer 0x%x does not match the tree' % (name, h[name]))

    for depth, e in rco.root.walk():
        tally['%s' % type_name(e)] += 1
        if e.zero or e.zero1 or e.zero2:
            problems.append('entry 0x%x: a zero field is set' % e.off)
        if e.slack:
            tally['slack bytes'] += e.slack
            problems.append('entry 0x%x (%s): %d bytes beyond its layout' % (e.off, type_name(e), e.slack))
        want = rco._data_size(e)
        if want is None:
            problems.append('entry 0x%x: no layout for %s, %d bytes' % (e.off, type_name(e), len(e.data)))
        elif want != len(e.data):
            problems.append('entry 0x%x (%s): %d bytes, layout says %d' % (e.off, type_name(e), len(e.data), want))
        is_table = e.type == 0 or e.id == 1 or (e.id == 9 and e.type == 1)
        if e.head != (0 if is_table else ENTRY):
            problems.append('entry 0x%x: head size 0x%x' % (e.off, e.head))
        if e.size != (ENTRY + len(e.data) if e.count else 0):
            problems.append('entry 0x%x: size 0x%x with %d children' % (e.off, e.size, e.count))
        last = None
        for c in e.children:
            if c.off - c.parent != e.off:
                problems.append('entry 0x%x: parent distance 0x%x' % (c.off, c.parent))
            if e.id == 1 and e.type == 1:
                tally['%s table, previous %s' % (TABLES.get(c.id), 'set' if c.prev else '0')] += 1
                if c.prev not in (0, c.off - last.off if last else 0):
                    problems.append('entry 0x%x: previous distance 0x%x' % (c.off, c.prev))
            elif c.prev != (c.off - last.off if last else 0):
                problems.append('entry 0x%x: previous distance 0x%x' % (c.off, c.prev))
            last = c
        if last and last.next:
            problems.append('entry 0x%x: the last child has a next' % last.off)

        fields = layout_of(e) if e.type else None
        if fields is not None and want == len(e.data):
            w = e.words()
            ref_words = set()
            for kind, name, size, at in fields:
                if kind == 'r':
                    ref_words.update((at, at + 1))
                    text, ok = rco.ref(w[at], w[at + 1])
                    tally['ref ' + REFS.get(w[at] >> 16, '?') + (' 0x407' if w[at] >> 16 == 0x407 else '')] += 1
                    if not ok:
                        problems.append('entry 0x%x (%s) word %d: %s' % (e.off, type_name(e), at, text))
                elif kind == 'f':
                    for i in range(size):
                        v = w[at + i] & 0x7fffffff
                        if v and not 0x30000000 <= v <= 0x50000000:
                            problems.append('entry 0x%x (%s) word %d: 0x%08x is no likely float'
                                            % (e.off, type_name(e), at + i, w[at + i]))
            for i in range(len(w) - 1):
                if i not in ref_words and i + 1 not in ref_words and (w[i] >> 16 in REFS) \
                        and not w[i] & 0xffff and (w[i] >> 16 != 0xffff or w[i + 1] == NONE):
                    problems.append('entry 0x%x (%s) word %d: 0x%08x looks like a reference'
                                    % (e.off, type_name(e), i, w[i]))

    # lookup tables
    for name in ('image', 'model', 'sound', 'anim'):
        wanted = {e.off: e.label for e in rco.entries(name) if e.label is not None}
        check_slots(rco, name, wanted, problems)
    obj = rco.table('object')
    wanted = {e.off: e.label for _, e in obj.walk() if e.label is not None and e.type} if obj else {}
    check_slots(rco, 'object', wanted, problems)

    # text
    try:
        langs = rco.languages()
    except (ValueError, zlib.error, struct.error) as err:
        problems.append('text: %s' % err)
        langs = []
    labels = None
    for lang, fmt, rows in sorted(langs, key=lambda r: r[0]):
        tally['languages'] += 1
        tally['strings'] += len(rows)
        tally['text format %d' % fmt] += 1
        names = [r[0] for r in rows]
        if labels is None:
            labels = names
        elif names != labels:
            problems.append('text: language %d has other labels than the first' % lang)
        codec = TEXT_CODECS.get(fmt)
        for name, data in rows:
            try:
                data.decode(codec)
            except (UnicodeDecodeError, TypeError):
                problems.append('text: language %d, %s does not decode as format %d' % (lang, name, fmt))
                break
    if langs:
        n = len(langs[0][2])
        tables = h['text_slots_size'] // (4 * n) if n else 0
        tally['text lookup tables of %d languages' % tables] += 1
        if any(len(rows) != n for _, _, rows in langs) or h['text_slots_size'] != 4 * n * tables                 or tables <= max(l[0] for l in langs):
            problems.append('text lookup tables: %d bytes for %d languages of %d strings'
                            % (h['text_slots_size'], len(langs), n))
        else:
            for e in rco.entries('text'):
                lang = struct.unpack('>H', e.data[:2])[0]
                at = h['text_slots'] + 4 * n * lang
                slots = struct.unpack('>%dI' % n, rco.tab[at:at + 4 * n])
                want = {e.off + ENTRY + 8 + 12 * i: name for i, (name, _) in enumerate(langs[0][2])}
                if set(slots) - {0} != set(want):
                    problems.append('text lookup table of language %d does not hold its strings' % lang)
                    continue
                for target, label in want.items():
                    i = hash_slot(label, n)
                    while slots[i] != target and slots[i]:
                        i = (i + 1) % n
                    if slots[i] != target:
                        problems.append('text lookup table of language %d: %r is not where its hash probes'
                                        % (lang, label))
                        break

    # resources
    for e in rco.entries('image') + rco.entries('model'):
        try:
            fmt, comp, unknown, data = rco.image(e)
        except (ValueError, zlib.error, struct.error) as err:
            problems.append('image %s: %s' % (e.label, err))
            continue
        tally['image %s%s' % (IMAGE_FORMATS.get(fmt, '?%d' % fmt), ', zlib' if comp else '')] += 1
        tally['image unknown byte %d' % unknown] += 1
        if struct.unpack('>I', e.data[12:16])[0] != 1:
            problems.append('image %s: fourth word is not 1' % e.label)
        if comp and struct.unpack('>I', e.data[16:20])[0] != len(data):
            problems.append('image %s: unpacked size differs' % e.label)
        magic = IMAGE_MAGIC.get(fmt)
        if magic is None or not data.startswith(magic):
            problems.append('image %s: format %d starts with %r' % (e.label, fmt, data[:4]))
    for e in rco.entries('sound'):
        fmt, chans = rco.sound(e)
        tally['sound, %d channel%s' % (len(chans), '' if len(chans) == 1 else 's')] += 1
        if fmt != 1 or not chans or any(not c.startswith(b'VAGp') for c in chans):
            problems.append('sound %s: format %d, not VAGp channels' % (e.label, fmt))
    return problems, tally


# --- commands -------------------------------------------------------------------------------

def language_name(lang):
    return LANGUAGES[lang] if lang < len(LANGUAGES) else 'language %d' % lang


def summary(rco):
    """The figures `info` prints, as a dict."""
    images = rco.entries('image')
    sounds = rco.entries('sound')
    obj, anim = rco.table('object'), rco.table('anim')
    langs = rco.languages()
    return {
        'images': len(images),
        'image_bytes': rco.h['image_size'],
        'sounds': len(sounds),
        'sound_bytes': rco.h['sound_size'],
        'models': len(rco.entries('model')),
        'fonts': len(rco.entries('font')),
        'languages': len(langs),
        'strings': len(langs[0][2]) if langs else 0,
        'text_bytes': rco.h['text_size'],
        'pages': len(obj.children) if obj else 0,
        'objects': sum(1 for _, e in obj.walk() if e.type) if obj else 0,
        'anims': len(anim.children) if anim else 0,
        'steps': sum(1 for _, e in anim.walk() if e.type > 1) if anim else 0,
    }


def cmd_info(args):
    status = 0
    if args.brief:
        print('%-36s %8s  %-4s %4s %4s %3s %4s %5s %5s %5s %4s %5s'
              % ('file', 'bytes', 'comp', 'img', 'snd', 'fnt', 'lang', 'str', 'pages', 'objs', 'anim', 'steps'))
    for path in args.rco:
        try:
            rco = Rco(path.read_bytes())
            s = summary(rco)
        except (ValueError, zlib.error, struct.error) as err:
            print('%s: %s' % (path.name, err))
            status = 1
            continue
        comp = 'zlib' if rco.compression else 'none'
        if args.brief:
            print('%-36s %8d  %-4s %4d %4d %3d %4d %5d %5d %5d %4d %5d'
                  % (path.name, len(rco.raw), comp, s['images'], s['sounds'], s['fonts'],
                     s['languages'], s['strings'], s['pages'], s['objects'], s['anims'], s['steps']))
            continue
        print('%s: %d bytes, version 0x%x, compression %s' % (path.name, len(rco.raw), rco.version, comp))
        if rco.packed:
            print('  tables     0x%x bytes packed, 0x%x unpacked' % rco.packed)
        else:
            print('  tables     0x%x bytes' % (rco._tree_end() - HEADER))
        print('  label      %r' % rco.root.label)
        print('  images     %d, 0x%x bytes of data' % (s['images'], s['image_bytes']))
        print('  sounds     %d, 0x%x bytes of data' % (s['sounds'], s['sound_bytes']))
        print('  models     %d, 0x%x bytes of data' % (s['models'], rco.h['model_size']))
        print('  fonts      %d' % s['fonts'])
        print('  text       %d languages of %d strings, 0x%x bytes of data'
              % (s['languages'], s['strings'], s['text_bytes']))
        print('  objects    %d pages, %d objects in all' % (s['pages'], s['objects']))
        print('  animations %d, %d steps in all' % (s['anims'], s['steps']))
        print('  labels     0x%x bytes, events 0x%x bytes' % (rco.h['labels_size'], rco.h['events_size']))
        if args.header:
            for name in FIELDS:
                print('  %-18s 0x%x' % (name, rco.h[name]))
    return status


def describe(rco, e):
    """One line for a resource entry."""
    if e.id == 3:
        lang, fmt, count = struct.unpack('>HHI', e.data[:8])
        return '%s (%d), %s, %d strings' % (language_name(lang), lang, TEXT_CODECS.get(fmt, 'format %d' % fmt), count)
    if e.id in (4, 5):
        fmt, unknown, comp, packed, off, one = struct.unpack('>HBBIII', e.data[:16])
        text = '%s, 0x%x bytes at 0x%x' % (IMAGE_FORMATS.get(fmt, 'format %d' % fmt), packed, off)
        if comp:
            text += ', zlib from 0x%x' % struct.unpack('>I', e.data[16:20])[0]
        return text + ', ?byte=%d ?word=%d' % (unknown, one)
    if e.id == 6:
        fmt, channels, _, total, off = struct.unpack('>HBBII', e.data[:12])
        return 'format %d, %d channel%s, 0x%x bytes at 0x%x' % (fmt, channels, '' if channels == 1 else 's', total, off)
    if e.id == 7:
        return '? ' + ' '.join('0x%08x' % w for w in e.words())
    return ''


def cmd_tree(args):
    rco = Rco(args.rco.read_bytes())
    wanted = args.table
    for table in rco.root.children:
        name = TABLES.get(table.id, 'table%d' % table.id)
        if wanted and name not in wanted:
            continue
        print('%s table @0x%x, %d entries' % (name, table.off, table.count))
        for depth, e in table.walk():
            if e is table:
                continue
            pad = '  ' * depth
            label = repr(e.label) if e.label is not None else '-'
            head = '%s%s %s  @0x%x' % (pad, type_name(e), label, e.off)
            if e.id not in (8, 9):
                print('%s  %s' % (head, describe(rco, e)))
                continue
            print(head)
            fields = rco.fields(e)
            if fields is None and e.data:
                line = '?layout ' + ' '.join('%08x' % w for w in e.words())
            elif fields:
                line = ' '.join('%s=%s' % f for f in fields)
            else:
                line = ''
            if line:
                print(textwrap.fill(line, 110, initial_indent=pad + '    ', subsequent_indent=pad + '    ',
                                    break_long_words=False, break_on_hyphens=False))
            if args.raw and e.data:
                print(textwrap.fill(' '.join('%08x' % w for w in e.words()), 110,
                                    initial_indent=pad + '    # ', subsequent_indent=pad + '    # '))
    return 0


def cmd_strings(args):
    rco = Rco(args.rco.read_bytes())
    langs = rco.languages()
    if not langs:
        print('no text')
        return 0
    if args.lang != 'all':
        want = int(args.lang)
        langs = [l for l in langs if l[0] == want]
        if not langs:
            print('no language %d; the file has %s' % (want, ', '.join(str(l[0]) for l in rco.languages())))
            return 1
    for lang, fmt, rows in sorted(langs, key=lambda l: l[0]):
        print('# %s (%d), %d strings' % (language_name(lang), lang, len(rows)))
        for label, data in rows:
            text = data.decode(TEXT_CODECS.get(fmt, 'latin1'), 'replace').rstrip('\0')
            print('%s\t%s' % (label, text.replace('\\', '\\\\').replace('\n', '\\n').replace('\r', '\\r')))
    return 0


def safe_name(label, fallback):
    name = ''.join(c if c.isalnum() or c in '-_.' else '_' for c in (label or fallback))
    return name.strip('.') or fallback


def cmd_extract(args):
    rco = Rco(args.rco.read_bytes())
    outdir = args.outdir or REPO_ROOT / 're-work' / 'rco' / args.rco.stem
    both = not (args.images or args.sounds)
    count = 0

    def write(folder, name, data):
        nonlocal count
        target = outdir / folder / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        count += 1

    if args.images or both:
        for e in rco.entries('image'):
            if args.match and args.match not in (e.label or ''):
                continue
            fmt, _, _, data = rco.image(e)
            write('images', '%s.%s' % (safe_name(e.label, 'image_%x' % e.off), IMAGE_FORMATS.get(fmt, 'bin')), data)
    if args.sounds or both:
        for e in rco.entries('sound'):
            if args.match and args.match not in (e.label or ''):
                continue
            _, chans = rco.sound(e)
            base = safe_name(e.label, 'sound_%x' % e.off)
            for i, data in enumerate(chans):
                write('sounds', '%s.vag' % base if len(chans) == 1 else '%s.ch%d.vag' % (base, i), data)
    print('extracted %d files to %s' % (count, outdir))
    return 0


def cmd_check(args):
    clean = 0
    totals = Counter()
    for path in args.rco:
        try:
            rco = Rco(path.read_bytes())
            problems, tally = check(rco)
        except (ValueError, zlib.error, struct.error) as err:
            problems, tally = ['does not parse: %s' % err], Counter()
        totals.update(tally)
        if problems:
            print('%s: %d problems' % (path.name, len(problems)))
            for p in problems[:args.show]:
                print('  ' + p)
            if len(problems) > args.show:
                print('  ... and %d more' % (len(problems) - args.show))
        else:
            clean += 1
    print('%d of %d files pass every check' % (clean, len(args.rco)))
    if args.tally:
        for name in sorted(totals):
            print('  %-28s %d' % (name, totals[name]))
    return 0 if clean == len(args.rco) else 1


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    sub = ap.add_subparsers(dest='cmd', required=True)
    p = sub.add_parser('info', help='header, compression, and the size of each table')
    p.add_argument('rco', type=Path, nargs='+')
    p.add_argument('--brief', action='store_true', help='one line per file')
    p.add_argument('--header', action='store_true', help='also every header field')
    p = sub.add_parser('tree', help='the tables, with each object and animation decoded')
    p.add_argument('rco', type=Path)
    p.add_argument('--table', action='append', choices=sorted(set(TABLES.values()) - {'main'}),
                   help='only this table (may be repeated)')
    p.add_argument('--raw', action='store_true', help="also each entry's words in hex")
    p = sub.add_parser('strings', help='the text table of one language, or of all')
    p.add_argument('rco', type=Path)
    p.add_argument('--lang', default='1', help='language id, or all (default: 1, English)')
    p = sub.add_parser('extract', help='write images and sounds under re-work/')
    p.add_argument('rco', type=Path)
    p.add_argument('-o', '--outdir', type=Path, help='default: re-work/rco/<container name>/')
    p.add_argument('--match', help='only the entries whose label contains this')
    p.add_argument('--images', action='store_true', help='images only')
    p.add_argument('--sounds', action='store_true', help='sounds only')
    p = sub.add_parser('check', help='test every assumption of this reader against files')
    p.add_argument('rco', type=Path, nargs='+')
    p.add_argument('--show', type=int, default=8, help='problems to print per file')
    p.add_argument('--tally', action='store_true', help='count entry types, references and formats')
    args = ap.parse_args(argv)
    if hasattr(sys.stdout, 'reconfigure'):
        sys.stdout.reconfigure(encoding='utf-8', errors='replace')
    return {'info': cmd_info, 'tree': cmd_tree, 'strings': cmd_strings,
            'extract': cmd_extract, 'check': cmd_check}[args.cmd](args)


if __name__ == '__main__':
    sys.exit(main())
