"""Writes the header with the release version. Usage: release_version.py <template> <header> <major>.<minor>.<patch>"""

import sys
from pathlib import Path

template, header = map(Path, sys.argv[1:3])
major, minor, patch = sys.argv[3].split(".")
VALUES = {
    "@RELEASE_VERSION_MAJOR@": major,
    "@RELEASE_VERSION_MINOR@": minor,
    "@RELEASE_VERSION_PATCH@": patch,
    "@RELEASE_PRERELEASE@": "",
    "@RELEASE_IS_RELEASE@": "false",
}

text = template.read_text(encoding="utf-8")
for name, value in VALUES.items():
    text = text.replace(name, value)
header.parent.mkdir(parents=True, exist_ok=True)
header.write_text(text, encoding="utf-8", newline="\n")
