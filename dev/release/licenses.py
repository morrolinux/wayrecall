#!/usr/bin/env python3
"""Writes the licences of everything the two programs contain: FILE.

Rust crates come from cargo's own list, with the texts in their packages.
Texts for what is not a crate, or has none in its package, are in licenses/,
for the versions below: when one of those changes, this stops, so that the
text is looked at again.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

here = Path(__file__).resolve().parent
root = here.parent.parent
texts = here / "licenses"

# Where the version is written, and what is built from it: name, licence, texts.
NATIVE = [
    ("Cargo.lock", 'name = "ort-sys"\nversion = "2.0.0-rc.15"',
     "ONNX Runtime 1.31.0", "MIT", ["onnxruntime.txt", "onnxruntime-third-party.txt"]),
    ("Cargo.lock", 'name = "libsqlite3-sys"\nversion = "0.40.0"',
     "SQLCipher, with SQLite (public domain)", "BSD-3-Clause", ["sqlcipher.txt"]),
    ("crates/video/build.rs", "SVT-AV1-v4.3.0.tar.gz",
     "SVT-AV1 4.3.0", "BSD-3-Clause-Clear and others", ["svt-av1.txt"]),
    ("crates/video/build.rs", "dav1d-1.5.5.tar.xz",
     "dav1d 1.5.5", "BSD-2-Clause", ["dav1d.txt"]),
    ("crates/ocr/models/README.md", "193bab7a04fca699",
     "PP-OCRv6 tiny models, by the PaddlePaddle authors, unmodified", "Apache-2.0", ["Apache-2.0.txt"]),
    ("crates/speech/models/README.md", "Silero VAD v6.2",
     "Silero VAD v6.2 model", "MIT", ["silero-vad.txt"]),
]
WORDS = """EFF large wordlist, for passphrases
By the Electronic Frontier Foundation, https://www.eff.org/dice
Creative Commons Attribution 3.0 United States,
https://creativecommons.org/licenses/by/3.0/us/
Changed only in form: the dice numbers are left out."""
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""


def read(path):
    return path.read_text(errors="replace").replace("\r\n", "\n").strip("\n")


def crates():
    """The packages linked into the programs: not those only for building."""
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked",
         "--filter-platform", "x86_64-unknown-linux-gnu"],
        cwd=root, check=True, stdout=subprocess.PIPE).stdout
    meta = json.loads(out)
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    seen, todo = set(), list(meta["workspace_members"])
    while todo:
        package = todo.pop()
        if package not in seen:
            seen.add(package)
            todo += [d["pkg"] for d in nodes[package]["deps"]
                     if any(k["kind"] is None for k in d["dep_kinds"])]
    # Its build brings OpenSSL in.
    seen |= {i for i, p in packages.items() if p["name"] == "openssl-src"}
    return sorted((packages[i] for i in seen if packages[i]["source"]),
                  key=lambda p: (p["name"], p["version"]))


def notices(package):
    where = Path(package["manifest_path"]).parent
    named = re.compile(r"(licen[cs]e|copying|notice|unlicense)", re.I)
    found = [f for f in sorted(where.iterdir()) if f.is_file() and named.search(f.name)]
    # What the package carries inside, with a licence of its own.
    found += [where / f for f in ("openssl/LICENSE.txt", "opus/COPYING") if (where / f).is_file()]
    if (where / "fonts").is_dir():
        found += sorted((where / "fonts").glob("*.txt"))
    out = [read(f) for f in found]
    if not any(f.parent == where for f in found):
        licence = package["license"] or ""
        by = ", ".join(package["authors"]) or f"the {package['name']} authors"
        if "MIT" in licence:
            out.append(f"MIT License\n\nCopyright (c) {by}\n\n{MIT}")
        elif "Apache-2.0" in licence:
            out.append(read(texts / "Apache-2.0.txt"))
        else:
            sys.exit(f"{package['name']}: no text for its licence, {licence}")
    return out


def main():
    rule = "=" * 78
    parts = ["Wayrecall is under the GNU General Public License, version 3 or later: see\n"
             "LICENSE. It contains the works below, each under its own licence."]
    for file, version, name, licence, files in NATIVE:
        if version not in (root / file).read_text():
            sys.exit(f"{name}: {file} has another version now; check licenses/ and licenses.py")
        parts.append("\n\n".join([f"{rule}\n{name}\n{licence}\n{rule}"] + [read(texts / f) for f in files]))
    parts.append(f"{rule}\n{WORDS}\n{rule}")

    same = {}
    listed = crates()
    for package in listed:
        for text in notices(package):
            same.setdefault(" ".join(text.split()), (text, []))[1].append(package)
    parts.append(f"{rule}\nRust crates\n{rule}\n\n" + "\n".join(
        f"{p['name']} {p['version']}: {p['license'] or 'see its text'}"
        + (f"  {p['repository']}" if p["repository"] else "") for p in listed))
    for text, users in same.values():
        names = ", ".join(dict.fromkeys(f"{p['name']} {p['version']}" for p in users))
        parts.append(f"{rule}\n{names}\n{rule}\n\n{text}")
    Path(sys.argv[1]).write_text("\n\n\n".join(parts) + "\n")
    print(f"{sys.argv[1]}: {len(listed)} crates, {len(same)} texts")


main()
