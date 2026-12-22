"""Writes the release version header of a build without a version. Usage: release_version.py <template> <header>"""

import sys
from pathlib import Path

VALUES = {
    "@RELEASE_VERSION_MAJOR@": "0",
    "@RELEASE_VERSION_MINOR@": "0",
    "@RELEASE_VERSION_PATCH@": "0",
    "@RELEASE_PRERELEASE@": "",
    "@RELEASE_IS_RELEASE@": "false",
}

template, header = map(Path, sys.argv[1:])
text = template.read_text(encoding="utf-8")
for name, value in VALUES.items():
    text = text.replace(name, value)
header.parent.mkdir(parents=True, exist_ok=True)
header.write_text(text, encoding="utf-8", newline="\n")
