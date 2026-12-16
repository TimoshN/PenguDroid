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

    def test_first_batch_distinguishes_late_arrival_from_slow_qt_sync(self):
        ui = "guest-frame-profile received=4 replaced=1 samples_us=queue/import/swap/mono " \
             "5000/100/4900/1000000 6000/100/4900/1501000 200000/100/4900/1711000"
        output = io.StringIO()
        with redirect_stdout(output):
            TOOL["summarize"](ui, "", 0)
        self.assertIn("3 swaps, replaced 1/4, max queue 200.00 ms", output.getvalue())
        self.assertIn("swap gap 501.00 ms, arrival gap 500.00 ms", output.getvalue())
        self.assertIn("swap gap 210.00 ms, arrival gap 16.00 ms", output.getvalue())

    def test_async_wait_is_not_render_thread_time(self):
        guest = "\n".join([
            "input: MOVE batch n=3 latest_age_ms=4",
            "input: MOVE batch n=1 latest_age_ms=0",
            "[gleshim:heap-async] surface=3 alloc_us=110 setup_us=720 wait_us=7070 ipc_us=240",
        ])
        output = io.StringIO()
        with redirect_stdout(output):
            TOOL["summarize"]("", guest, 0)
        self.assertIn("4 samples in 2 batches; latest sample age 2.00/4.00", output.getvalue())
        self.assertIn("Guest async DMA heap 3 worker wait: 7.07/7.07", output.getvalue())
        self.assertNotIn("heap 3 finish", output.getvalue())

    def test_after_up_excludes_short_pauses_and_incomplete_batches(self):
        ui = "\n".join([
            "touch down slot=1 local=(0,0) mono_us=1000000",
            "touch up slot=1 local=(0,0) mono_us=1100000",
            "touch down slot=1 local=(0,0) mono_us=1300000",
            "touch up slot=1 local=(0,0) mono_us=1400000",
            "touch down slot=1 local=(0,0) mono_us=2100000",
            "touch up slot=1 local=(0,0) mono_us=2200000",
            "guest-layer-profile surface=2 received=5 replaced=0 samples_us=queue/import/swap/mono "
            "1/2/3/990000 1/2/3/1200000 1/2/3/1450000 1/2/3/1850000 1/2/3/1900000",
        ])
        output = io.StringIO()
        with redirect_stdout(output):
            TOOL["summarize"](ui, "", 0)
        self.assertIn("Qt layer 2 first 500 ms after UP: 4.0 FPS", output.getvalue())

    def test_surfaceview_is_not_counted_as_root_or_merged_with_other_layers(self):
        ui = "\n".join([
            "touch down slot=1 local=(0,0) mono_us=1000000",
            "touch up slot=1 local=(0,0) mono_us=1100000",
            "guest-layer-profile surface=2 received=5 replaced=1 samples_us=queue/import/swap/mono "
            "1/2/3/990000 1/2/3/1010000 1/2/3/1050000 1/2/3/1100000",
            "guest-layer-profile surface=3 received=3 replaced=0 samples_us=queue/import/swap/mono "
            "1/2/3/980000 1/2/3/1070000 1/2/3/1120000",
        ])
        guest = "[gleshim:heap] surface=2 alloc_us=500 setup_us=120 finish_us=6070 ipc_us=760 pace_us=0 swap_us=8000"
        output = io.StringIO()
        with redirect_stdout(output):
            TOOL["summarize"](ui, guest, 0)
        self.assertIn("Qt layer 2 swaps: 20.0 FPS", output.getvalue())
        self.assertIn("Qt layer 3 swaps: 10.0 FPS", output.getvalue())
        self.assertNotIn("Qt root swaps", output.getvalue())
        self.assertIn(">25 ms: 1/1", output.getvalue())
        self.assertIn("Host arrival gaps for these swaps: 40.00/40.00 ms", output.getvalue())
        self.assertIn("Guest DMA heap 2 finish: 6.07/6.07 ms", output.getvalue())


if __name__ == "__main__":
    unittest.main()
