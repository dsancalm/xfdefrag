#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""The app's version and CHANGELOG.md, written from the titles of the pull
requests merged since the last version's tag (release.yml).

    version.py check          every place has the same version; prints it
    version.py title TITLE    the title of a pull request has the right form
    version.py bump [--force] writes the next version and its section in
                              CHANGELOG.md and prints it; prints nothing if no
                              feat or fix changed the app. --force: a patch
                              version for whatever changed the app

Titles are "type: summary" (CONTRIBUTING.md): feat raises the minor version,
and fix the patch one. Run from the root of the repository, with its whole
history; bump asks GitHub for the titles, with gh."""
import json
import re
import subprocess
import sys

TITLE = re.compile(r"(feat|fix|docs|refactor|test|ci|chore): (\S.*)")
APP = ["gui", "rust/engine", "rust/Cargo.toml"]    # what the packages are built from
REPO = "dsancalm/xfdefrag"
TOML = r'(?m)^(version = ")([^"]+)'    # the first one: [package]
LOCK = r'(name = "%s"\nversion = ")([^"]+)'
PLACES = [("gui/Cargo.toml", TOML), ("rust/engine/Cargo.toml", TOML),
          ("rust/xfdefrag-json/Cargo.toml", TOML),
          ("gui/Cargo.lock", LOCK % "xfdefrag-gui"), ("gui/Cargo.lock", LOCK % "xfdefrag-engine"),
          ("rust/Cargo.lock", LOCK % "xfdefrag-engine"), ("rust/Cargo.lock", LOCK % "xfdefrag-json")]


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def write(path, text):
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout


def check():
    versions = {(path, pattern): re.search(pattern, read(path))[2] for path, pattern in PLACES}
    version = versions[PLACES[0]]
    # also keeps the value safe to use in shell commands
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        sys.exit(f"gui/Cargo.toml: {version} is not a version")
    for (path, _), other in versions.items():
        if other != version:
            sys.exit(f"{path} has version {other}, gui/Cargo.toml has {version}")
    if f"\n## {version}\n" not in read("CHANGELOG.md"):
        sys.exit(f"CHANGELOG.md has no section for {version}")
    return version


def pull_request(commit):
    """[number, title] of the pull request that brought the commit to main, or
    None. Asked to GitHub because a squash or a rebase may not keep the title."""
    found = subprocess.run(["gh", "api", f"repos/{REPO}/commits/{commit}/pulls"],
                           check=True, stdout=subprocess.PIPE, text=True).stdout
    return next(([pr["number"], pr["title"]] for pr in json.loads(found) if pr["merged_at"]), None)


def merged(last):
    """(type, line for the changelog) of what changed the app since the tag
    last, oldest first: one for each pull request, or commit without one."""
    log = git("log", "--reverse", "--first-parent", "--format=%H %s", f"{last}..HEAD", "--", *APP)
    seen = set()
    for line in log.splitlines():
        commit, subject = line.split(" ", 1)
        if re.fullmatch(r"chore: v[\d.]+", subject):    # release.yml's own commit
            continue
        number, title = pull_request(commit) or (None, subject)
        if number in seen:    # a rebase leaves its commits one by one
            continue
        link = ""
        if number:
            seen.add(number)
            link = f" ([#{number}](https://github.com/{REPO}/pull/{number}))"
        found = TITLE.fullmatch(title)
        if not found and number:    # it can still be changed: do not leave it out without a warning
            sys.exit(f"::error::Change the title of #{number} to «type: summary» and run this again: {title}")
        kind, text = found.groups() if found else ("chore", title)
        yield kind, text[:1].upper() + text[1:] + link


def bump(force):
    last = git("describe", "--tags", "--abbrev=0", "--first-parent",
               "--match", "v[0-9]*", "--exclude", "*-*").strip()[1:]
    changes = list(merged("v" + last))
    kinds = {kind for kind, _ in changes}
    major, minor, patch = map(int, last.split("."))
    if "feat" in kinds:
        version = f"{major}.{minor + 1}.0"
    elif "fix" in kinds or force and changes:
        version = f"{major}.{minor}.{patch + 1}"
    else:
        return None
    section = f"## {version}\n"
    # what users of the app notice; the rest, only if there is nothing else
    for name, types in (("Novedades", {"feat"}), ("Arreglos", {"fix"})) if kinds & {"feat", "fix"} \
            else (("Otros cambios", kinds),):
        if lines := [f"- {line}\n" for kind, line in changes if kind in types]:
            section += f"\n### {name}\n\n" + "".join(lines)
    # what is above the section of the last tag is of a run that did not publish
    text = read("CHANGELOG.md")
    intro, rest = text[:text.index("\n## ") + 1], text[text.index(f"\n## {last}\n") + 1:]
    write("CHANGELOG.md", f"{intro}{section}\n{rest}")
    for path, pattern in PLACES:
        write(path, re.sub(pattern, rf"\g<1>{version}", read(path), count=1))
    return version


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["check"]:
            print(check())
        case ["title", title]:
            if not TITLE.fullmatch(title):
                sys.exit(f"The title of the pull request is not «type: summary» (CONTRIBUTING.md): {title}")
        case ["bump", *force] if force in ([], ["--force"]):
            print(bump(bool(force)) or "")
        case _:
            sys.exit(__doc__)
