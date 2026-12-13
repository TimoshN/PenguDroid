#!/usr/bin/env python3
import io
from contextlib import redirect_stdout
from pathlib import Path
import runpy
import unittest

TOOL = runpy.run_path(str(Path(__file__).with_name("qthost-gesture-profile.py")))


class GestureProfileTest(unittest.TestCase):
    def test_missing_receipt_does_not_get_paired_to_the_next_gesture(self):
        begins = [(True, 1000.8), (False, 1100), (True, 1150), (False, 1250)]
        receives = [(True, 1000), (True, 1153), (False, 1251)]
        self.assertEqual(TOOL["latency"](begins, receives, 250), [0, 3, 1])

    def test_only_fully_sampled_contact_windows_count_towards_qt_fps(self):
        ui = "\n".join([
            "guest-frame-profile received=5 replaced=1 samples_us=queue/import/swap/mono "
            "4000/50/5000/990000 4000/50/5000/1015000 4000/50/5000/1030000 4000/50/5000/1060000",
            "touch down slot=1 local=(0,0) mono_us=1000000",
            "touch up slot=1 local=(0,0) mono_us=1050000",
            "touch down slot=2 local=(0,0) mono_us=1055000",
            "touch up slot=2 local=(0,0) mono_us=1090000",
        ])
        output = io.StringIO()
        with redirect_stdout(output):
            TOOL["summarize"](ui, "", 0)
        self.assertIn("Qt root swaps: 40.0 FPS", output.getvalue())
        self.assertIn("Qt frames replaced before sync: 1/5", output.getvalue())


if __name__ == "__main__":
    unittest.main()
