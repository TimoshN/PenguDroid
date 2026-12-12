#!/usr/bin/env python3
import runpy
import unittest
from pathlib import Path

TOOL = runpy.run_path(str(Path(__file__).with_name("check-video-handoff.py")))
events, join = TOOL["events"], TOOL["join"]
TAG = "[video-handoff] "


class HandoffTest(unittest.TestCase):
    def test_out_of_order_logging_and_slot_reuse(self):
        rows = events([
            TAG + "output t_ns=10 tid=4 codec=0x40 index=7 pts_us=100",
            TAG + "queue t_ns=30 end_ns=40 tid=4 codec=0x40 index=7 stamp_ns=1024 rc=0",
            TAG + "acquire t_ns=29 end_ns=42 tid=9 texture=0x80 stamp_ns=1024 changed=1 rc=0",
            TAG + "release t_ns=25 end_ns=50 tid=4 codec=0x40 index=7 render=1 target_ns=1024 rc=0",
            TAG + "output t_ns=60 tid=4 codec=0x40 index=7 pts_us=200",
            TAG + "release t_ns=70 end_ns=80 tid=4 codec=0x40 index=7 render=0 target_ns=-9223372036854775808 rc=0",
        ])
        self.assertEqual(join(rows), 0)
        made = next(row for row in rows if row["kind"] == "acquire")
        self.assertEqual(made["queue"]["release"]["output"]["pts_us"], 100)
        self.assertEqual(rows[-1]["output"]["pts_us"], 200)
        self.assertEqual(rows[-1]["render"], 0)

    def test_duplicate_queue_stamp_is_not_attributed(self):
        rows = events([
            TAG + "queue t_ns=20 end_ns=30 tid=4 codec=0x40 index=7 stamp_ns=1234 rc=0",
            TAG + "queue t_ns=40 end_ns=50 tid=5 codec=0x50 index=7 stamp_ns=1234 rc=0",
            TAG + "acquire t_ns=60 end_ns=70 tid=9 texture=0x80 stamp_ns=1234 changed=1 rc=0",
        ])
        self.assertEqual(join(rows), 1)
        self.assertNotIn("queue", rows[-1])

    def test_truncated_event_is_not_paired_to_the_next(self):
        rows = events([TAG + "release t_ns=25 end_ns=50 tid=4 " + TAG
                       + "output t_ns=60 tid=4 codec=0x40 index=7 pts_us=200"])
        self.assertEqual([row["kind"] for row in rows], ["output"])


if __name__ == "__main__":
    unittest.main()
