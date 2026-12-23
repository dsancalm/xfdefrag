#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""The page and the app have the same colours: every colour of the app's theme
(gui/ui/theme/tokens.slint) and of its map (gui/src/map.rs) is the one with
that name in web/css/tokens.css. Run from the root of the repository."""
import re
import sys


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


light, dark = (dict(re.findall(r"--([\w-]+):.*?/\* (#\w{6}) \*/", block))
               for block in read("web/css/tokens.css").split(".dark {"))
app = {name: (d, l) for name, d, l in re.findall(
    r"<color> ([\w-]+): is-dark \? (#\w{6}) : (#\w{6});", read("gui/ui/theme/tokens.slint"))}
rust = read("gui/src/map.rs")
maps = {const: ["#" + "".join(rgb) for rgb in re.findall(
    r"\[0x(\w\w), 0x(\w\w), 0x(\w\w)\]", rust.split(f"const {const}: ")[1].split(";\n")[0])]
        for const in ("DARK", "LIGHT")}
ORDER = "map-well map-free map-used map-frag map-sys map-read map-write map-target input".split()
assert len(app) > 10 and len(maps["DARK"]) == len(maps["LIGHT"]) == len(ORDER), "the app's files have another format"

wrong = [f"{where}: {name} is {got[0]} (dark) {got[1]} (light), and {dark.get(name)} {light.get(name)} in web/css/tokens.css"
         for where, colours in (("tokens.slint", app.items()), ("map.rs", zip(ORDER, zip(maps["DARK"], maps["LIGHT"]))))
         for name, got in colours if tuple(c.upper() for c in got) != (dark.get(name), light.get(name))]
sys.exit("\n".join(wrong) or 0)
