#!/usr/bin/env python3
"""Regenerate the Rust section of THIRD_PARTY_NOTICES.md.

Reads `cargo metadata --offline --locked` (no build, no network) and the
licence files in the local cargo registry, then replaces everything below MARKER
in THIRD_PARTY_NOTICES.md. The text above MARKER is written by hand.

Fails when a crate has a licence expression that `select` does not know, so a
new licence always gets a human review.

Usage: tools/release/gen-third-party-notices.py [--check]
"""

import json
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = ROOT / "THIRD_PARTY_NOTICES.md"
MARKER = "<!-- Generated below by tools/release/gen-third-party-notices.py. Do not edit. -->\n"

# Licence files to copy when the default `LICENSE*` choice is not the full set.
# FreeType, libpng and SQLite are C sources that the crates compile and link.
TEXT_FILES = {
    "cfg_aliases": ["LICENSE", "NOTICES.md"],
    "freetype-sys": [
        "LICENSE",
        "freetype2/docs/FTL.TXT",
        "freetype2/src/bdf/README",
        "freetype2/src/pcf/README",
        "libpng/LICENSE",
    ],
}
# Crates that publish no licence file. The declared licence still applies.
NO_LICENCE_FILE = {"difflib"}


def select(expression):
    """Return the licence Raydo uses from a crate's SPDX expression."""
    if expression == "(MIT OR Apache-2.0) AND Unicode-3.0":
        return "Apache-2.0 AND Unicode-3.0"
    options = re.split(r" OR |\s*/\s*", expression)
    for licence in ("Apache-2.0", "MIT", "BSD-3-Clause", "BSD-2-Clause", "Zlib", "BSL-1.0"):
        if licence in options:
            return licence
    sys.exit(f"unreviewed licence expression: {expression!r}")


def licence_texts(package, selected):
    """Return [(file name, text)] for a crate that needs more than the root LICENSE."""
    name, root = package["name"], pathlib.Path(package["manifest_path"]).parent
    if selected == "Apache-2.0" or name in NO_LICENCE_FILE:
        return []
    if name in TEXT_FILES:
        files = TEXT_FILES[name]
    elif "Unicode-3.0" in selected:
        files = ["LICENSE-UNICODE"]
    else:
        files = [f for f in ("LICENSE-MIT", "LICENSE", "LICENSE.md", "LICENSE.txt") if (root / f).is_file()][:1]
    if not files:
        sys.exit(f"{name}: no licence file found in {root.name}")
    texts = []
    for f in files:
        lines = (root / f).read_text(encoding="utf-8").expandtabs().splitlines()
        texts.append((f, "\n".join(line.rstrip() for line in lines).strip("\n\f")))
    return texts


def render():
    metadata = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--offline", "--locked", "--format-version", "1"], cwd=ROOT
        )
    )
    members = set(metadata["workspace_members"])
    crates = sorted(
        (p for p in metadata["packages"] if p["id"] not in members),
        key=lambda p: (p["name"], p["version"]),
    )
    out = [
        "## Rust crates",
        "",
        f"`Cargo.lock` resolves **{len(crates)} third-party crates**, all from crates.io. The list covers",
        "every target and dependency kind, so it includes build, test and non-Linux crates that are",
        "not in the Linux binaries. *Used under* is the licence that Raydo selects when a crate offers",
        "a choice.",
        "",
        "| Crate | Version | Declared licence | Used under | Repository |",
        "|---|---|---|---|---|",
    ]
    texts = {}
    for p in crates:
        selected = select(p["license"])
        out.append(f"| {p['name']} | {p['version']} | {p['license']} | {selected} | {p['repository']} |")
        for file, text in licence_texts(p, selected):
            texts.setdefault(text, []).append(f"{p['name']} {p['version']} (`{file}`)")
    out += [
        "",
        "## Licence texts",
        "",
        "The Apache-2.0 text is in [`LICENSE`](LICENSE). The other texts are copied from the published",
        "crates. `difflib` 0.4.0 declares MIT but publishes no licence file.",
    ]
    for text, users in texts.items():
        out += ["", f"### {', '.join(users)}", "", "~~~~text", text, "~~~~"]
    return "\n".join(out) + "\n"


current = OUT.read_text(encoding="utf-8")
head, marker, _ = current.partition(MARKER)
if not marker:
    sys.exit(f"{OUT.name}: marker line not found")
updated = head + MARKER + "\n" + render()
if "--check" in sys.argv[1:]:
    if updated != current:
        sys.exit(f"{OUT.name} is out of date: run tools/release/gen-third-party-notices.py")
else:
    OUT.write_text(updated, encoding="utf-8")
