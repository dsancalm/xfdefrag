#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Tests of version.py, on a copy of the files it writes in a repository of
its own: python3 .github/release/test_version.py"""
import os
import pathlib
import shutil
import subprocess
import tempfile
import unittest
import unittest.mock

import version

ROOT = pathlib.Path(__file__).resolve().parents[2]


def git(*args):
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", *args], check=True, capture_output=True)


class Version(unittest.TestCase):
    def setUp(self):
        self.start = os.getcwd()
        self.dir = tempfile.mkdtemp()
        self.number = 70
        self.titles = {}    # what GitHub would answer
        patch = unittest.mock.patch.object(version, "pull_request", self.titles.get)
        patch.start()
        self.addCleanup(patch.stop)
        for path in {path for path, _ in version.PLACES}:
            copy = pathlib.Path(self.dir, path)
            copy.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / path, copy)
        os.chdir(self.dir)
        git("init", "-q", "-b", "main")
        git("add", ".")
        git("commit", "-qm", "base")
        git("tag", "v1.7.0")

    def tearDown(self):
        os.chdir(self.start)
        shutil.rmtree(self.dir)

    def merge(self, title, path="gui/app.rs", how="merge"):
        """As GitHub merges a pull request, in its three ways. Its commits have
        another message, which must not count."""
        self.number += 1
        git("checkout", "-qb", "pr")
        for part in "one", "two":
            with open(path, "a", encoding="utf-8") as f:
                f.write(title + part + "\n")
            git("add", ".")
            git("commit", "-qm", f"feat: commit {part} of the pull request")
        git("checkout", "-q", "main")
        before = version.git("rev-parse", "HEAD").strip()
        if how == "merge":
            git("merge", "-q", "--no-ff", "pr", "-m", f"Merge pull request #{self.number} from x/pr")
        elif how == "squash":
            git("merge", "-q", "--squash", "pr")
            git("commit", "-qm", f"Whatever the commit said (#{self.number})")
        else:
            git("merge", "-q", "--ff-only", "pr")
        for commit in version.git("rev-list", f"{before}..HEAD").split():
            self.titles[commit] = [self.number, title]
        git("branch", "-qD", "pr")

    def next(self):
        return version.next_version()[0]

    def notes(self):
        return version.next_version()[1]

    def test_a_fix_is_a_patch_with_its_notes(self):
        self.merge("fix: el mapa se quedaba quieto")
        self.assertEqual(version.next_version(), (
            "1.7.1", "### Arreglos\n\n- El mapa se quedaba quieto "
                     "([#71](https://github.com/dsancalm/xfdefrag/pull/71))\n"))

    def test_a_feature_wins_over_a_fix(self):
        self.merge("fix: uno")
        self.merge("feat: dos")
        self.assertEqual(self.next(), "1.8.0")
        self.assertLess(self.notes().index("Dos"), self.notes().index("Uno"))

    def test_a_breaking_change_wins_whatever_its_type(self):
        self.merge("feat: dos")
        self.merge("refactor!: el diario cambia de formato")
        self.assertEqual(self.next(), "2.0.0")
        # said first, and only once
        self.assertTrue(self.notes().startswith("### Cambios importantes\n\n- El diario cambia de formato"))
        self.merge("fix!: tres")
        self.assertEqual(self.notes().count("Tres"), 1)

    def test_nothing_for_whoever_uses_the_app_is_no_version(self):
        self.assertIsNone(version.next_version())
        self.merge("chore: bump zbus")
        self.merge("fix: la web", path="README.md")    # not in the app
        self.assertIsNone(version.next_version())

    def test_what_a_failed_run_did_not_publish_goes_in_the_next_one(self):
        self.merge("fix: uno")
        self.assertEqual(self.next(), "1.7.1")    # and its run fails: no tag
        self.merge("ci: arregla la publicación", path="README.md")
        self.assertEqual(self.next(), "1.7.1")
        self.merge("feat: dos")
        self.assertEqual(self.next(), "1.8.0")
        self.assertIn("Uno", self.notes())

    def test_an_old_run_does_not_publish_after_a_later_one(self):
        self.merge("fix: uno")
        old = version.git("rev-parse", "HEAD").strip()
        self.merge("feat: dos")
        git("tag", "v1.8.0")
        git("checkout", "-q", old)
        with self.assertRaisesRegex(SystemExit, "v1.8.0"):
            version.next_version()

    def test_a_release_candidate_or_an_older_line_is_not_the_last_version(self):
        git("tag", "v1.7.1-rc.1")
        git("tag", "v1.6.10")
        self.merge("fix: uno")
        self.assertEqual(self.next(), "1.7.1")

    def test_any_way_to_merge_counts_once_with_its_title(self):
        for how in "merge", "squash", "rebase":
            with self.subTest(how):
                self.merge(f"fix: con {how}", how=how)
                self.assertEqual(self.next(), "1.7.1")
                self.assertEqual(self.notes().count(f"- Con {how} ([#{self.number}]"), 1)
        self.assertNotIn("ommit", self.notes())

    def test_a_title_without_a_type_stops_until_it_is_changed(self):
        self.merge("Arregla el mapa")
        with self.assertRaisesRegex(SystemExit, "#71"):
            version.next_version()
        self.titles.update(dict.fromkeys(self.titles, [71, "fix: el mapa"]))
        self.assertEqual(self.next(), "1.7.1")

    def test_a_commit_without_a_pull_request(self):
        version.write("gui/app.rs", "x")
        git("add", ".")
        git("commit", "-qm", "fix: tres")
        self.assertEqual(version.next_version(), ("1.7.1", "### Arreglos\n\n- Tres\n"))

    def test_the_version_is_written_in_every_place_and_nowhere_else(self):
        """cargo --locked fails if Cargo.toml and Cargo.lock do not agree."""
        before = {path: version.read(path).split("\n") for path, _ in version.PLACES}
        version.set_version("1.7.1")
        changed = [new for path, old in before.items()
                   for was, new in zip(old, version.read(path).split("\n"), strict=True) if was != new]
        self.assertEqual(changed, ['version = "1.7.1"'] * len(version.PLACES))

    def test_a_place_without_a_version_is_not_skipped(self):
        version.write("rust/engine/Cargo.toml", "[package]\n")
        with self.assertRaisesRegex(SystemExit, "rust/engine/Cargo.toml"):
            version.set_version("1.7.1")

    def test_titles(self):
        for title in "fix: cadena final en FAT32", "feat!: otro diario":
            self.assertTrue(version.TITLE.fullmatch(title), title)
        for title in "Bump zbus", "fix:sin espacio", "arreglo: otro tipo", "fix: ", "v1.7.1: uno", "!fix: uno", "fix !: uno":
            self.assertIsNone(version.TITLE.fullmatch(title), title)


if __name__ == "__main__":
    unittest.main()
