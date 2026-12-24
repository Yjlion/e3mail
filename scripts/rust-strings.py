#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Writes the strings that crates/e3qt translates (`tr!`, `trn!`) into a C++
file for lupdate, which cannot read Rust.

    scripts/rust-strings.py           writes src/app/translations/engine_strings.cpp
    scripts/rust-strings.py --check   fails if that file is out of date, or if a
                                      string is missing from a translation

ctest runs the check as `rust_strings`.
"""
import glob
import os
import re
import sys
import xml.etree.ElementTree as ET

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
SOURCES = os.path.join(ROOT, "crates", "e3qt", "src")
OUTPUT = os.path.join(ROOT, "src", "app", "translations", "engine_strings.cpp")

STRING = r'"((?:[^"\\]|\\.)*)"'
CALL = re.compile(r'\b(trn?)!\(\s*' + STRING + r'\s*,\s*' + STRING, re.S)
ANY_CALL = re.compile(r'\btrn?!\(')
COMMENT = re.compile(r'^\s*//.*$', re.M)
ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "0": "\0", '"': '"', "\\": "\\", "'": "'"}


def unescape(literal):
    literal = re.sub(r"\\\n\s*", "", literal)  # a string continued on the next line
    literal = re.sub(r"\\u\{([0-9a-fA-F_]+)\}", lambda m: chr(int(m[1].replace("_", ""), 16)), literal)
    return re.sub(r"\\(.)", lambda m: ESCAPES[m[1]], literal)


def quote(text):
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n").replace("\t", "\\t") + '"'


def strings():
    """Every (context, text, counted), in order, once."""
    found = {}
    for path in sorted(glob.glob(os.path.join(SOURCES, "**", "*.rs"), recursive=True)):
        with open(path, encoding="utf-8") as f:
            code = COMMENT.sub("", f.read())
        calls = list(CALL.finditer(code))
        if len(calls) != len(ANY_CALL.findall(code)):
            sys.exit(f"{path}: tr! and trn! need two string literals, the context and the text")
        for m in calls:
            found[(unescape(m[2]), unescape(m[3]), m[1] == "trn")] = None
    return sorted(found)


def render(found):
    lines = ["// SPDX-License-Identifier: MPL-2.0",
             "// Made by scripts/rust-strings.py from crates/e3qt. Do not edit.",
             "#include <QtCore/qttranslation.h>",
             "",
             "// clang-format off",
             "[[maybe_unused]] static const char *const kPlain[][2] = {"]
    lines += [f"    {{{quote(c)}, QT_TRANSLATE_NOOP({quote(c)}, {quote(t)})}}," for c, t, n in found if not n]
    lines += ["};", "[[maybe_unused]] static const char *const kCounted[][2] = {"]
    lines += [f"    {{{quote(c)}, QT_TRANSLATE_N_NOOP({quote(c)}, {quote(t)})}}," for c, t, n in found if n]
    lines += ["};", ""]
    return "\n".join(lines)


def untranslated(found):
    errors = []
    for path in sorted(glob.glob(os.path.join(ROOT, "src", "app", "translations", "e3mail_*.ts"))):
        known = set()
        for ctx in ET.parse(path).getroot().iter("context"):
            for m in ctx.iter("message"):
                known.add((ctx.find("name").text, m.find("source").text or "", m.get("numerus") == "yes"))
        wanted = [s for s in found if s[2] or not path.endswith("_en.ts")]
        errors += [f"{os.path.basename(path)}: {c}: {t!r} is missing" for c, t, n in wanted if (c, t, n) not in known]
    return errors


def main():
    found = strings()
    text = render(found)
    if "--check" not in sys.argv[1:]:
        with open(OUTPUT, "w", encoding="utf-8", newline="\n") as f:
            f.write(text)
        print(f"{len(found)} strings")
        return 0
    try:
        with open(OUTPUT, encoding="utf-8") as f:
            current = f.read()
    except FileNotFoundError:
        current = ""
    errors = untranslated(found)
    if current != text:
        errors.insert(0, "engine_strings.cpp is out of date: run scripts/rust-strings.py")
    print("\n".join(errors) if errors else f"{len(found)} strings of crates/e3qt, all translated")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
