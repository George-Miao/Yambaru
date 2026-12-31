"""Offline checks for the profile consumed by the compositor and shell clients."""

import json
from pathlib import Path
from tempfile import TemporaryDirectory
import tomllib
import unittest

from trial_profile import configure


class TrialProfile(unittest.TestCase):
    def test_shell_clients_can_follow_paths_with_quotes_and_unicode(self):
        with TemporaryDirectory() as directory:
            root = Path(directory) / '''夜 "ridge" \\ user's 𠮷'''
            root.mkdir(mode=0o700)
            path = configure(root, "DP-1.2", 1.5, False)
            profile = tomllib.loads(path.read_text(encoding="utf-8"))
            self.assertEqual(profile["outputs"]["DP-1.2"]["scale"], 1.5)
            shell = {program: args for program, *args in profile["desktop"]["shell"]}

            def asset(program, option):
                args = shell[program]
                file = Path(args[args.index(option) + 1])
                self.assertEqual(file.parent, root)
                return file.read_text(encoding="utf-8")

            background = tomllib.loads(asset("wpaperd", "-c"))
            image = Path(background["default"]["path"])
            self.assertEqual(image.parent, root)
            with image.open("rb") as png:
                self.assertEqual(png.read(8), b"\x89PNG\r\n\x1a\n")
            self.assertTrue(json.loads(asset("waybar", "-c")))
            self.assertTrue(asset("waybar", "-s").strip())
