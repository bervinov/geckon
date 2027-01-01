"""Licenses of the crates the program is built from: python3 licenses/crates.py >file

Fails if a crate has no license text or its license is not in the list below: look at such a crate before adding it."""
import json
import re
import subprocess
import sys
from pathlib import Path

ALLOWED = {'0BSD', 'Apache-2.0', 'BSD-2-Clause', 'BSD-3-Clause', 'ISC', 'MIT', 'Unicode-3.0', 'Unlicense', 'Zlib'}
TEXTS = re.compile(r'LICEN[SC]E|COPYING|COPYRIGHT|NOTICE', re.I)

project = Path(__file__).resolve().parent.parent
meta = json.loads(subprocess.check_output(
    ['cargo', 'metadata', '--format-version=1', '--locked', '--filter-platform=aarch64-apple-darwin'], cwd=project))
packages = {package['id']: package for package in meta['packages']}
links = {node['id']: node['deps'] for node in meta['resolve']['nodes']}

used = set()
queue = [meta['resolve']['root']]
while queue:
    crate = queue.pop()
    if crate not in used:
        used.add(crate)
        # What only the build and the tests need does not get into the program.
        queue += [link['pkg'] for link in links[crate] if any(kind['kind'] is None for kind in link['dep_kinds'])]
used.remove(meta['resolve']['root'])

problems, table, texts = [], [], {}
for package in sorted((packages[crate] for crate in used), key=lambda package: (package['name'], package['version'])):
    name = f"{package['name']} {package['version']}"
    license = package['license'] or ''
    unknown = set(re.findall(r'[\w.+-]+', license)) - ALLOWED - {'AND', 'OR'}
    if unknown or not license:
        problems.append(f'{name}: license {license or "is not given"}')
    table.append(f"{name:34} {license:42} {package['repository'] or ''}")
    files = [file for file in sorted(Path(package['manifest_path']).parent.iterdir()) if TEXTS.search(file.name)]
    if not files:
        # The libkrun crates come without the text, it is the same as for geckon itself.
        if license != 'Apache-2.0':
            problems.append(f'{name}: no text of the license')
        files = [project / 'LICENSE']
    for file in files:
        text = file.read_text(errors='replace').strip()
        same = re.sub(r'\W+', ' ', text).lower()  # the texts often differ only in line breaks
        texts.setdefault(same, (text, []))[1].append(name)

if problems:
    sys.exit('\n'.join(problems))
line = '=' * 100
print('The geckon program contains these Rust crates. Their license texts follow the list.\n')
print('\n'.join(table))
for text, names in sorted(texts.values(), key=lambda item: item[1]):
    print(f"\n{line}\n{', '.join(names)}\n{line}\n\n{text}")
