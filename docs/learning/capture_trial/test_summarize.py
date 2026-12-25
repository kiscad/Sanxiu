import csv
import io
import unittest
from pathlib import Path

import summarize


class TrialTest(unittest.TestCase):
    def report(self, *attempts):
        feed = io.StringIO()
        writer = csv.DictWriter(feed, fieldnames=summarize.COLUMNS)
        writer.writeheader()
        for overrides in attempts:
            row = {
                "day": 1,
                "site": "web",
                "device": "linux",
                "entry": "extension",
                "item": 1,
                "want": "article",
                "got": "article",
                "gestures": 1,
                "active_s": 3,
                "total_s": 4,
                "repair_min": 0,
                "observed_days": 0,
            }
            row.update(overrides)
            writer.writerow(row)
        feed.seek(0)
        return summarize.report(summarize.load(feed))

    def test_blank_template(self):
        with Path(__file__).with_name("template.csv").open(encoding="utf8") as source:
            result = summarize.report(summarize.load(source))
        self.assertEqual(result.count("待验证"), 4)
        self.assertIn("0/5", result)
        self.assertNotIn("达到建议值", result)

    def test_actual_scope_and_pending_are_counted(self):
        summary = self.report(
            {"want": "thread", "got": "post"},
            {"want": "article+img", "got": "article"},
            {"got": "link"},
            {"got": "none"},
            {"got": "pending", "total_s": ""},
            {"want": "selection", "got": "selection+img"},
            {"gestures": 2},
            {"repair_min": "0.5", "total_s": 45},
        )
        self.assertIn(
            "| 普通网页 | 3/8 | 1/8 | 3 | 4 | 1 | 1 / 0.5 | 待验证 |", summary
        )

    def test_exact_boundaries_and_material_count(self):
        summary = self.report(
            {
                "day": 1,
                "later": "read+mark+cite",
                "observed_days": 6,
                "find": "hit",
                "find_s": 4,
            },
            {
                "day": 2,
                "later": "read+comment+offline",
                "observed_days": 5,
                "find": "miss",
                "find_s": 8,
            },
            {"day": 3, "active_s": 5, "total_s": 5},
            {"day": 4, "active_s": 7, "total_s": 9},
            {"day": 5, "active_s": 7, "total_s": 9, "got": "partial", "issue": "image"},
        )
        self.assertIn("5/5", summary)
        self.assertIn(
            "| 普通网页 | 4/5 | 4/5 | 5 | 5 | 0 | 0 / 0 | 达到建议值 |", summary
        )
        self.assertIn("| 普通网页 | 1 | 1 | 1 | 1 | 1 | 1/2 | 6 | 0–6 |", summary)
        self.assertIn("image × 1", summary)

    def test_blocker_overrides_save_numbers(self):
        self.assertIn("阻断", self.report({"blocker": "restore"}))
        self.assertIn("低于建议值", self.report(*[{"active_s": 6, "total_s": 9}] * 5))

    def test_unexpected_data_does_not_leak(self):
        for row in (
            {"later": "unexpected"},
            {"item": "unexpected"},
            {"site": "unexpected"},
            {"active_s": "NaN"},
            {"total_s": -2},
            {"find": "hit"},
            {"day": 6},
            {"got": "none", "later": "read"},
            {"later": "read", "unread_reason": "time"},
        ):
            with self.assertRaises(ValueError) as err:
                self.report(row)
            self.assertNotIn("unexpected", str(err.exception))


if __name__ == "__main__":
    unittest.main()
