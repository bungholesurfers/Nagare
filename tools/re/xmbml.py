#!/usr/bin/env python3
"""Read the XMB's menu descriptions, XMBML (dev_flash/vsh/resource/explore/xmb/*.xml).

Reads only your own firmware files and prints to the terminal; nothing is written.

The shape below was checked against the 28 files of firmware 4.93 (`check` runs those
checks again):

  XMBML version="1.0"
    View id=...                 a column, a folder or a list: what one level shows
      Attributes                (at most one)
        Table key=...           the properties of one entry, or a table a query names
          Pair key=...          one property
            String              its value: text, a number, or a URL
      Items                     (at most one) the entries, in order
        Item  class key attr [src]     a fixed entry
        Query class key [attr] [src]   entries found at run time

  `attr` names a Table of the same View, where the View has one: 32 of the 469 name
  none (`check` counts them), so an entry may go without properties. `src` says where an entry leads: `#id`, a View
  of the same file; `xmb://localhost/%flash/xmb/FILE#id`, a View of another; other
  schemes (`sel`, `xcb`, `ese`, `host`, `xil`, `user`, ...) are answered by code, some
  of them choosing among Views named in the URL as `FILE#id`.

  The files are XML except in one thing: an `&` in a URL is written bare, not `&amp;`.
  The reader escapes those before parsing, and `check` counts them.

  python tools/re/xmbml.py check DIR            # every assumption above, on every file
  python tools/re/xmbml.py info DIR             # a line per file
  python tools/re/xmbml.py tree FILE [--view ID] [--values]
  python tools/re/xmbml.py links DIR            # which View leads to which, and what leads nowhere
  python tools/re/xmbml.py keys DIR [--min N]   # the vocabulary: classes, properties, schemes
"""
import argparse
import collections
import glob
import os
import re
import sys
import xml.etree.ElementTree as ET

BARE_AMP = re.compile(rb'&(?!(?:amp|lt|gt|quot|apos|#\d+|#x[0-9a-fA-F]+);)')
SCHEME = re.compile(r'^(\w+)://([^/?#]*)([^?#]*)')
VIEW_REF = re.compile(r'([\w.%/-]+\.xml)#(\w+)')
ENTRY_ATTRS = {'class', 'key', 'attr', 'src'}


class Entry:
    """An Item or a Query of a View."""

    def __init__(self, element):
        self.kind = element.tag
        self.cls = element.get('class')
        self.key = element.get('key')
        self.attr = element.get('attr')
        self.src = element.get('src')
        self.extra = sorted(set(element.attrib) - ENTRY_ATTRS)


class View:
    def __init__(self, element):
        self.id = element.get('id')
        self.tables = collections.OrderedDict()   # key -> [(pair key, value)]
        self.entries = []
        self.problems = []
        seen = collections.Counter(child.tag for child in element)
        for tag, count in seen.items():
            if tag not in ('Attributes', 'Items'):
                self.problems.append('a %s in the View' % tag)
            elif count > 1:
                self.problems.append('%d %s' % (count, tag))
        for table in element.iterfind('Attributes/*'):
            key = table.get('key')
            if table.tag != 'Table' or key is None:
                self.problems.append('a %s among the Attributes' % table.tag)
                continue
            if key in self.tables:
                self.problems.append('Table %s twice' % key)
            pairs = []
            for pair in table:
                strings = list(pair)
                if pair.tag != 'Pair' or len(strings) != 1 or strings[0].tag != 'String':
                    self.problems.append('Table %s: a %s that is not Pair/String' % (key, pair.tag))
                    continue
                pairs.append((pair.get('key'), strings[0].text or ''))
            self.tables[key] = pairs
        for entry in element.iterfind('Items/*'):
            if entry.tag not in ('Item', 'Query'):
                self.problems.append('a %s among the Items' % entry.tag)
                continue
            self.entries.append(Entry(entry))


class File:
    def __init__(self, path):
        self.path = path
        self.name = os.path.basename(path)
        data = open(path, 'rb').read()
        data, self.bare_amps = BARE_AMP.subn(b'&amp;', data)
        root = ET.fromstring(data)
        self.problems = []
        if root.tag != 'XMBML' or root.get('version') != '1.0':
            self.problems.append('root is %s version %s' % (root.tag, root.get('version')))
        self.views = collections.OrderedDict()
        for element in root:
            if element.tag != 'View' or element.get('id') is None:
                self.problems.append('a %s under the root' % element.tag)
                continue
            view = View(element)
            if view.id in self.views:
                self.problems.append('View %s twice' % view.id)
            self.views[view.id] = view


def load(paths):
    """The files named, a folder standing for every .xml in it."""
    names = []
    for path in paths:
        names += sorted(glob.glob(os.path.join(path, '*.xml'))) if os.path.isdir(path) else [path]
    files, failed = [], []
    for name in names:
        try:
            files.append(File(name))
        except (ET.ParseError, OSError) as error:
            failed.append((name, str(error)))
    return files, failed


def scheme_of(src):
    if src is None:
        return '(none)'
    if src.startswith('#'):
        return '#'
    match = SCHEME.match(src)
    return match.group(1) if match else src


def targets(file, src):
    """The Views a src names: (file name, view id) pairs. A `#id` is the file's own."""
    if not src:
        return []
    if src.startswith('#'):
        return [(file.name, src[1:])]
    return [(os.path.basename(name), view) for name, view in VIEW_REF.findall(src)]


def cmd_check(args):
    files, failed = load(args.paths)
    by_name = {f.name: f for f in files}
    bad = 0
    for name, error in failed:
        print('%s: does not parse: %s' % (name, error))
        bad += 1
    amps = attrs = bare = 0
    for f in files:
        amps += f.bare_amps
        problems = list(f.problems)
        for view in f.views.values():
            problems += ['View %s: %s' % (view.id, p) for p in view.problems]
            for e in view.entries:
                where = 'View %s, %s %s' % (view.id, e.kind, e.key)
                if e.key is None:
                    problems.append('%s: no key' % where)
                if e.extra:
                    problems.append('%s: attributes %s' % (where, ', '.join(e.extra)))
                if e.attr is not None:
                    attrs += 1
                    bare += e.attr not in view.tables
                for target, view_id in targets(f, e.src):
                    other = by_name.get(target)
                    if other is None:
                        problems.append('%s: leads to %s, which is not among the files' % (where, target))
                    elif view_id not in other.views:
                        problems.append('%s: leads to %s#%s, which is no View' % (where, target, view_id))
        for problem in problems:
            print('%s: %s' % (f.name, problem))
        bad += len(problems)
    print('%d files, %d did not parse, %d bare ampersands escaped, %d of %d attr name no Table, '
          '%d things that do not fit' % (len(files) + len(failed), len(failed), amps, bare, attrs, bad))
    return 1 if bad else 0


def cmd_info(args):
    files, failed = load(args.paths)
    print('%-30s %5s %6s %6s %7s %6s' % ('file', 'views', 'tables', 'items', 'queries', 'pairs'))
    for f in files:
        views = f.views.values()
        print('%-30s %5d %6d %6d %7d %6d' % (
            f.name, len(f.views), sum(len(v.tables) for v in views),
            sum(e.kind == 'Item' for v in views for e in v.entries),
            sum(e.kind == 'Query' for v in views for e in v.entries),
            sum(len(pairs) for v in views for pairs in v.tables.values())))
    for name, error in failed:
        print('%s: does not parse: %s' % (name, error))
    return 0


def cmd_tree(args):
    files, failed = load([args.file])
    if failed:
        print('%s: %s' % failed[0])
        return 1
    f = files[0]
    for view in f.views.values():
        if args.view and view.id != args.view:
            continue
        print('View %s' % view.id)
        used = set()
        for e in view.entries:
            print('  %-5s %-28s %s%s' % (e.kind, e.key, e.cls or '', '  -> ' + e.src if e.src else ''))
            if e.attr is not None:
                used.add(e.attr)
                for key, value in view.tables.get(e.attr, []):
                    print('          %-18s %s' % (key, value if args.values else shorten(value)))
        for key, pairs in view.tables.items():
            if key in used:
                continue
            print('  Table %s' % key)
            for name, value in pairs:
                print('          %-18s %s' % (name, value if args.values else shorten(value)))
    return 0


def shorten(value, width=90):
    value = ' '.join(value.split())
    return value if len(value) <= width else value[:width - 3] + '...'


def cmd_links(args):
    files, failed = load(args.paths)
    by_name = {f.name: f for f in files}
    reached = collections.defaultdict(set)
    missing = []
    for f in files:
        for view in f.views.values():
            for e in view.entries:
                for target, view_id in targets(f, e.src):
                    other = by_name.get(target)
                    if other is None or view_id not in other.views:
                        missing.append('%s#%s  %s %s -> %s#%s' % (f.name, view.id, e.kind, e.key, target, view_id))
                    else:
                        reached[(target, view_id)].add((f.name, view.id))
    for f in files:
        print(f.name)
        for view in f.views.values():
            sources = sorted(reached.get((f.name, view.id), ()))
            shown = ', '.join('%s#%s' % s if s[0] != f.name else '#' + s[1] for s in sources[:args.most])
            more = ' (+%d)' % (len(sources) - args.most) if len(sources) > args.most else ''
            print('  %-34s %s' % (view.id, ('<- ' + shown + more) if sources else ('' if view.id == 'root' else '(nothing in these files leads here)')))
    if missing:
        print('lead nowhere:')
        for line in missing:
            print('  ' + line)
    return 0


def cmd_keys(args):
    files, failed = load(args.paths)
    classes, properties, schemes, paths = (collections.Counter() for _ in range(4))
    for f in files:
        for view in f.views.values():
            for e in view.entries:
                classes['%s %s' % (e.kind, e.cls)] += 1
                scheme = scheme_of(e.src)
                schemes[scheme] += 1
                match = SCHEME.match(e.src or '')
                if match and match.group(1) != 'xmb':
                    paths['%s://%s%s' % match.groups()] += 1
            for pairs in view.tables.values():
                for key, value in pairs:
                    properties[key] += 1
    for title, counter in (('classes', classes), ('properties', properties), ('src schemes', schemes),
                           ('src paths answered by code', paths)):
        print('%s (%d):' % (title, len(counter)))
        for name, count in counter.most_common():
            if count >= args.min:
                print('  %5d  %s' % (count, name))
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    sub = parser.add_subparsers(dest='command', required=True)
    p = sub.add_parser('check', help='test every assumption of this reader against files')
    p.add_argument('paths', nargs='+', help='files, or a folder of them')
    p.set_defaults(run=cmd_check)
    p = sub.add_parser('info', help='a line per file: its views, tables and entries')
    p.add_argument('paths', nargs='+')
    p.set_defaults(run=cmd_info)
    p = sub.add_parser('tree', help='the views of one file, each entry with its properties')
    p.add_argument('file')
    p.add_argument('--view', help='only this View')
    p.add_argument('--values', action='store_true', help='whole values, not shortened to a line')
    p.set_defaults(run=cmd_tree)
    p = sub.add_parser('links', help='which View leads to which, and what leads nowhere')
    p.add_argument('paths', nargs='+')
    p.add_argument('--most', type=int, default=3, help='sources to list per View (default 3)')
    p.set_defaults(run=cmd_links)
    p = sub.add_parser('keys', help='the vocabulary: classes, properties and src schemes, counted')
    p.add_argument('paths', nargs='+')
    p.add_argument('--min', type=int, default=1, help='leave out what occurs fewer times')
    p.set_defaults(run=cmd_keys)
    args = parser.parse_args(argv)
    return args.run(args)


if __name__ == '__main__':
    sys.exit(main())
