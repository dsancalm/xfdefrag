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
CHANGELOG = "# Cambios\n\nQué cambia.\n\n## 1.7.0\n\nLa ventana, en Slint.\n"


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
        for path, pattern in version.PLACES:    # whatever the real version is by now
            version.write(path, version.re.sub(pattern, r"\g<1>1.7.0", version.read(path), count=1))
        version.write("CHANGELOG.md", CHANGELOG)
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

    def section(self):
        return version.read("CHANGELOG.md").split("Qué cambia.\n\n")[1].split("## 1.7.0")[0]

    def test_a_fix_is_a_patch_in_every_place(self):
        self.merge("fix: el mapa se quedaba quieto")
        self.assertEqual(version.bump(False), "1.7.1")
        self.assertEqual(version.check(), "1.7.1")    # all the places, and its section
        self.assertEqual(self.section(), "## 1.7.1\n\n### Arreglos\n\n- El mapa se quedaba quieto "
                                         "([#71](https://github.com/dsancalm/xfdefrag/pull/71))\n\n")
        self.assertTrue(version.read("CHANGELOG.md").endswith("\n## 1.7.0\n\nLa ventana, en Slint.\n"))

    def test_only_the_version_of_our_packages_changes(self):
        before = version.read("gui/Cargo.lock")
        self.merge("fix: uno")
        version.bump(False)
        changed = [new for old, new in zip(before.split("\n"), version.read("gui/Cargo.lock").split("\n")) if old != new]
        self.assertEqual(changed, ['version = "1.7.1"'] * 2)

    def test_a_feature_wins_over_a_fix(self):
        self.merge("fix: uno")
        self.merge("feat: dos")
        self.assertEqual(version.bump(False), "1.8.0")
        self.assertLess(self.section().index("Dos"), self.section().index("Uno"))

    def test_nothing_for_whoever_uses_the_app_is_no_version(self):
        self.merge("chore: bump zbus")
        self.merge("fix: la web", path="README.md")    # not in the app
        self.assertIsNone(version.bump(False))
        self.assertEqual(version.check(), "1.7.0")

    def test_by_hand_it_publishes_what_there_is(self):
        self.assertIsNone(version.bump(True))    # nothing at all
        self.merge("chore: bump zbus")
        self.assertEqual(version.bump(True), "1.7.1")
        self.assertIn("### Otros cambios\n\n- Bump zbus", self.section())
        git("commit", "-qam", "chore: v1.7.1")    # it failed and is run again
        self.assertEqual(version.bump(True), "1.7.1")
        git("diff", "--exit-code")

    def test_a_version_that_was_not_published_is_written_again(self):
        """The run of 1.7.1 failed after its commit; a feature came later."""
        self.merge("fix: uno")
        version.bump(False)
        git("commit", "-qam", "chore: v1.7.1")
        self.assertEqual(version.bump(False), "1.7.1")
        git("diff", "--exit-code")    # the same run again changes nothing
        self.merge("feat: dos")
        self.assertEqual(version.bump(False), "1.8.0")
        self.assertNotIn("1.7.1", version.read("CHANGELOG.md"))
        self.assertIn("Uno", self.section())

    def test_any_way_to_merge_counts_once_with_its_title(self):
        for how in "merge", "squash", "rebase":
            with self.subTest(how):
                self.merge(f"fix: con {how}", how=how)
                self.assertEqual(version.bump(False), "1.7.1")
                self.assertEqual(self.section().count(f"- Con {how} ([#{self.number}]"), 1)
        self.assertNotIn("ommit", self.section())

    def test_a_title_without_a_type_stops_until_it_is_changed(self):
        self.merge("Arregla el mapa")
        with self.assertRaisesRegex(SystemExit, "#71"):
            version.bump(False)
        self.assertEqual(version.check(), "1.7.0")    # nothing written
        self.titles.update(dict.fromkeys(self.titles, [71, "fix: el mapa"]))
        self.assertEqual(version.bump(False), "1.7.1")

    def test_a_commit_without_a_pull_request(self):
        version.write("gui/app.rs", "x")
        git("add", ".")
        git("commit", "-qm", "fix: tres")
        self.assertEqual(version.bump(False), "1.7.1")
        self.assertIn("- Tres\n", self.section())

    def test_places_that_do_not_agree(self):
        version.write("rust/engine/Cargo.toml", version.read("rust/engine/Cargo.toml").replace("1.7.0", "1.6.9"))
        with self.assertRaisesRegex(SystemExit, "rust/engine/Cargo.toml has version 1.6.9"):
            version.check()

    def test_titles(self):
        self.assertTrue(version.TITLE.fullmatch("fix: cadena final en FAT32"))
        for title in "Bump zbus", "fix:sin espacio", "arreglo: otro tipo", "fix: ", "v1.7.1: uno":
            self.assertIsNone(version.TITLE.fullmatch(title), title)


if __name__ == "__main__":
    unittest.main()
