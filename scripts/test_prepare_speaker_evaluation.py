import importlib.util
import unittest
from pathlib import Path

spec=importlib.util.spec_from_file_location("prep", Path(__file__).with_name("prepare_speaker_evaluation.py"))
prep=importlib.util.module_from_spec(spec); spec.loader.exec_module(prep)

class FixtureValidation(unittest.TestCase):
    def test_enrollment_keeps_a_clean_shorter_reference_when_no_six_second_turn_exists(self):
        r = prep.RATE
        rows = prep.select_ranges([(0, 5*r, "known"), (8*r, 12*r, "known")], "enrollment", 15*r)
        self.assertEqual(rows, [(r//4, 5*r-r//4, ("known",), "enroll_short_fallback")])

    def test_mixed_and_single_headset_can_share_a_paired_interval(self):
        rows = [dict(recording="ES2002a", start_sample=0, end_sample=100,
                     split="enrollment", sha256="same", channel=channel)
                for channel in ("mix", "headset")]
        prep.validate_intervals(rows)

    def test_es2002d_headset_swap(self):
        self.assertEqual(prep.CHANNELS["ES2002d"]["MEE007"], 3)
        self.assertEqual(prep.CHANNELS["ES2002d"]["MEE008"], 2)
        self.assertEqual(prep.CHANNELS["ES2002c"]["MEE007"], 2)
        self.assertEqual(prep.CHANNELS["ES2002c"]["MEE008"], 3)

    def test_rejects_cross_split_overlap(self):
        rows=[dict(recording="ES2002",start_sample=0,end_sample=100,split="enrollment",sha256="a",channel=1),
              dict(recording="ES2002",start_sample=90,end_sample=150,split="development",sha256="b",channel=1)]
        with self.assertRaisesRegex(ValueError,"cross-split"): prep.validate_intervals(rows)

    def test_rejects_cross_channel_duplicate(self):
        rows=[dict(recording="ES2002",start_sample=0,end_sample=10,split="enrollment",sha256="a",channel=1),
              dict(recording="ES2002",start_sample=20,end_sample=30,split="enrollment",sha256="a",channel=2)]
        with self.assertRaisesRegex(ValueError,"cross-channel"): prep.validate_intervals(rows)

if __name__=="__main__": unittest.main()
