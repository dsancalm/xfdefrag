#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""The app's version and its release notes, worked out from the titles of the
pull requests merged since the last version's tag (release.yml).

    version.py title TITLE  the title of a pull request has the right form
    version.py next NOTES   prints the next version and writes its release notes
                            in the file NOTES; prints nothing if there is
                            nothing to publish
    version.py set VERSION  writes the version where the packages take it from

Titles are "type: summary" (CONTRIBUTING.md): "type!" raises the major version,
feat the minor one and fix the patch one. The version is only in the tag: the
repository always has 0.0.0, and nothing that set writes is committed. Run from
the root of the repository, with its whole history; next asks GitHub for the
titles, with gh."""
import json
import re
import subprocess
import sys

TITLE = re.compile(r"(feat|fix|docs|refactor|test|ci|chore)(!?): (\S.*)")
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


def set_version(version):
    for path, pattern in PLACES:
        text, found = re.subn(pattern, rf"\g<1>{version}", read(path), count=1)
        if not found:
            sys.exit(f"{path} has no version to change")
        write(path, text)


def pull_request(commit):
    """[number, title] of the pull request that brought the commit to main, or
    None. Asked to GitHub because a squash or a rebase may not keep the title."""
    found = subprocess.run(["gh", "api", f"repos/{REPO}/commits/{commit}/pulls"],
                           check=True, stdout=subprocess.PIPE, text=True).stdout
    return next(([pr["number"], pr["title"]] for pr in json.loads(found) if pr["merged_at"]), None)


def merged(last):
    """(type, whether it breaks something, line for the notes) of what changed
    the app since the tag last, oldest first: one for each pull request, or
    commit without one."""
    log = git("log", "--reverse", "--first-parent", "--format=%H %s", f"{last}..HEAD", "--", *APP)
    seen = set()
    for line in log.splitlines():
        commit, subject = line.split(" ", 1)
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
        kind, breaks, text = found.groups() if found else ("chore", "", title)
        yield kind, bool(breaks), text[:1].upper() + text[1:] + link


def next_version():
    """(version, release notes), or None if there is nothing to publish."""
    major, minor, patch = max(tuple(map(int, tag[1:].split("."))) for tag in git("tag").split()
                              if re.fullmatch(r"v\d+\.\d+\.\d+", tag))
    last = f"v{major}.{minor}.{patch}"
    # an old run, run again after a later one published
    if subprocess.run(["git", "merge-base", "--is-ancestor", last, "HEAD"], check=False).returncode:
        sys.exit(f"::error::{last} is already published and does not come from this commit: use the last run")
    changes = list(merged(last))
    kinds = {kind for kind, _, _ in changes}
    if any(breaks for _, breaks, _ in changes):
        version = f"{major + 1}.0.0"
    elif "feat" in kinds:
        version = f"{major}.{minor + 1}.0"
    elif "fix" in kinds:
        version = f"{major}.{minor}.{patch + 1}"
    else:
        return None
    sections = [("Cambios importantes", [line for _, breaks, line in changes if breaks]),
                ("Novedades", [line for kind, breaks, line in changes if kind == "feat" and not breaks]),
                ("Arreglos", [line for kind, breaks, line in changes if kind == "fix" and not breaks])]
    return version, "\n".join(f"### {name}\n\n" + "".join(f"- {line}\n" for line in lines)
                              for name, lines in sections if lines)


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["title", title]:
            if not TITLE.fullmatch(title):
                sys.exit(f"The title of the pull request is not «type: summary» (CONTRIBUTING.md): {title}")
        case ["next", path]:
            if found := next_version():
                write(path, found[1])
                print(found[0])
        case ["set", version] if re.fullmatch(r"\d+\.\d+\.\d+", version):
            set_version(version)
        case _:
            sys.exit(__doc__)
