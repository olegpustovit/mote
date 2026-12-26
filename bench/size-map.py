#!/usr/bin/env python3
"""Summarize sized text symbols from an unstripped Rust ELF and compare them by name."""
import collections
import re
import subprocess
import sys

CRATES = {'notes', 'mote', 'mote_pg', 'mote_mcp', 'mote_auth', 'mote_files', 'mote_tls',
          'std', 'core', 'alloc', 'panic_unwind', 'compiler_builtins', 'rustc_demangle', 'unwind'}


def profile(path):
    aliases = {}
    for line in subprocess.check_output(['nm', '-S', '--defined-only', '--demangle=rust', path], text=True).splitlines():
        match = re.fullmatch(r'([\da-f]+) ([\da-f]+) [tTwW] (.+)', line)
        if not match:
            continue
        start, size, name = match.groups()
        size = int(size, 16)
        crate = next((c for c in re.findall(r'\b(\w+)::', name) if c in CRATES), 'native/other')
        symbol = (size, crate != 'native/other', crate, name)
        aliases[start] = max(symbol, aliases.get(start, symbol))
    totals, functions = collections.Counter(), collections.Counter()
    for size, _, crate, symbol in aliases.values():
        totals[crate] += size
        symbol = re.sub(r'::h[\da-f]{16}\b|\.(?:llvm|constprop|isra|part)\.\w+$', '', symbol)
        functions[symbol] += size
    return totals, functions


previous = None
for path in sys.argv[1:]:
    print(f'== {path} ==', flush=True)
    totals, functions = profile(path)
    print('Sized text symbols by named crate, excluding same-address aliases')
    for crate, size in totals.most_common():
        print(f'{size:8d} {crate}')
    print('Largest functions')
    for name, size in functions.most_common(24):
        print(f'{size:8d} {name}')
    if previous is not None:
        print('Largest absolute changes from the preceding binary')
        differences = {name: functions[name] - previous[name] for name in set(previous) | set(functions)}
        for name, delta in sorted(differences.items(), key=lambda row: (-abs(row[1]), row[0]))[:26]:
            print(f'{delta:+8d} {name}')
    previous = functions
