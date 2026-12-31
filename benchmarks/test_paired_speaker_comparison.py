"""Synthetic fixtures only: no audio, model or real identity."""

import copy
import hashlib
import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
TOOL = Path(__file__).with_name("paired_speaker_comparison.py")
spec = importlib.util.spec_from_file_location("paired", TOOL)
paired = importlib.util.module_from_spec(spec)
spec.loader.exec_module(paired)

MANIFEST_SHA = "a" * 64


def sha(text):
    return hashlib.sha256(text.encode()).hexdigest()


def window(name, label, split="evaluation", domain="microphone", speaker=None, start=0, meeting=None):
    row = {"id": name, "split": split, "meeting_id": meeting or f"meeting-{split}",
           "recording_id": f"{meeting or split}-{domain}", "domain": domain,
           "start_ms": start, "end_ms": start + 1000, "audio_sha256": sha(name), "label": label}
    if label != "unreviewed":
        row["label_source"] = "human"
    if speaker or label == "target_only":
        row["speaker_id"] = speaker or "p1"
    return row


def manifest():
    labels = [("hit", "target_only"), ("lost", "target_only"), ("gained", "target_only"),
              ("wrong", "target_only"), ("broken", "target_only"), ("other-new", "other_only"),
              ("other-fixed", "other_only"), ("other-quiet", "other_only"), ("silent", "silence"),
              ("mix", "mixed"), ("unsure", "unknown"), ("later", "unreviewed")]
    return {"version": 1, "targets": ["p1", "p2"], "windows": [
        window("enroll-1", "target_only", "enrollment", speaker="p1"),
        window("enroll-2", "target_only", "enrollment", speaker="p2", start=1000),
        window("tune-1", "other_only", "tuning"),
        *(window(name, label, start=n * 1000) for n, (name, label) in enumerate(labels)),
    ]}


def run(family, outcomes, data=None, mode="controlled_matching"):
    data = data or manifest()
    predictions = []
    for row in data["windows"]:
        if row["split"] != "evaluation":
            continue
        outcome = outcomes.get(row["id"], "abstain")
        prediction = {"window_id": row["id"], "audio_sha256": row["audio_sha256"], "outcome": outcome}
        if outcome not in ("abstain", "error"):
            prediction.update(outcome="named", target_id=outcome)
        predictions.append(prediction)
    return {"run": {
        "run_id": f"{family}-run", "mode": mode, "manifest_sha256": MANIFEST_SHA,
        "model": {"family": family, "model_id": family, "revision": "r1", "runtime": "synthetic",
                  "preprocessing": "v1", "weights_sha256": sha(family)},
        "policy": {"minimum_score": 0.5, "minimum_margin": 0.05, "minimum_examples": 1,
                   "reference_scoring": "mean"},
        "enrollment_window_ids": ["enroll-1", "enroll-2"], "tuning_window_ids": ["tune-1"],
    }, "predictions": predictions}


BASELINE = {"hit": "p1", "lost": "p1", "wrong": "p2", "broken": "p1", "other-fixed": "p1"}
CANDIDATE = {"hit": "p1", "gained": "p1", "wrong": "p2", "broken": "error", "other-new": "p2",
             "silent": "p1", "mix": "p1", "unsure": "p2"}


def compare(data=None, baseline=None, candidate=None):
    data = data or manifest()
    return paired.compare(data, MANIFEST_SHA, baseline or run("wespeaker", BASELINE, data),
                          candidate or run("redimnet2", CANDIDATE, data))


class Counts(unittest.TestCase):
    def test_denominators_keep_abstentions_and_errors(self):
        mic = compare()["domains"]["microphone"]
        base, after = mic["baseline"]["target_only"], mic["candidate"]["target_only"]
        self.assertEqual((base["correct"], base["windows"], base["abstentions"], base["wrong_names"]),
                         (3, 5, 1, 1))
        self.assertEqual((after["correct"], after["windows"], after["errors"], after["recall"]),
                         (2, 5, 1, 0.4))
        others = mic["candidate"]["other_only"]
        self.assertEqual((others["false_target_names"], others["windows"], others["abstentions"]),
                         (1, 3, 2))
        self.assertEqual(mic["candidate"]["silence"]["silent_triggers"], 1)
        self.assertEqual(mic["candidate"]["mixed"], {**mic["candidate"]["mixed"], "named": 1,
                                                     "status": "not_scored"})

    def test_paired_gains_never_hide_new_false_names(self):
        pairs = compare()["domains"]["microphone"]["paired"]
        self.assertEqual(pairs["target_only"]["gains"], ["gained"])
        self.assertEqual(pairs["target_only"]["losses"], ["broken", "lost"])
        self.assertEqual(pairs["target_only"]["transitions"]["wrong_name>wrong_name"], 1)
        self.assertEqual(pairs["other_only"]["gains"], ["other-fixed"])
        self.assertEqual(pairs["other_only"]["new_false_names"], ["other-new"])
        self.assertEqual(pairs["silence"]["new_false_names"], ["silent"])
        self.assertNotIn("gains", pairs["unknown"])

    def test_unmeasured_negatives_are_not_reported_as_safe(self):
        report = compare()
        warnings = report["domains"]["microphone"]["warnings"]
        self.assertIn("names_on_unscored_windows", warnings)
        self.assertEqual(report["domains"]["system"], {"status": "not_measured", "windows": 0})
        self.assertEqual(report["verdict"], "none")

        data = manifest()
        data["windows"].append(window("sys-target", "target_only", domain="system", start=50_000))
        data["windows"].append(window("sys-other", "other_only", domain="system", start=60_000))
        errors = run("redimnet2", {**CANDIDATE, "sys-other": "error"}, data)
        system = compare(data, candidate=errors)["domains"]["system"]
        self.assertIn("silence_not_measured", system["warnings"])
        self.assertIn("target_without_same_domain_enrollment", system["warnings"])
        for label, key in (("silence", "silent_triggers"), ("other_only", "false_target_names")):
            entry = system["candidate"][label]
            self.assertEqual((entry["status"], entry[key], entry[f"{key}_rate"]),
                             ("not_measured", None, None))


class Contract(unittest.TestCase):
    def rejects(self, message, data=None, baseline=None, candidate=None):
        with self.assertRaisesRegex(paired.ContractError, message):
            compare(data, baseline, candidate)

    def edited(self, edit):
        data = manifest()
        edit({row["id"]: row for row in data["windows"]}, data)
        return data

    def test_split_and_audio_independence(self):
        cases = [
            ("more than one split", lambda w, _: w["tune-1"].update(meeting_id="meeting-evaluation")),
            ("cross-split duplicate", lambda w, _: w["hit"].update(audio_sha256=w["enroll-1"]["audio_sha256"])),
            ("cross-channel duplicate",
             lambda w, _: w["hit"].update(audio_sha256=w["lost"]["audio_sha256"])),
            ("overlaps another", lambda w, _: w["lost"].update(start_ms=500)),
            ("repeated hit", lambda w, _: w["lost"].update(id="hit")),
        ]
        for message, edit in cases:
            with self.subTest(message):
                data = self.edited(edit)
                self.rejects(message, data, run("wespeaker", BASELINE), run("redimnet2", CANDIDATE))

    def test_labels_must_be_explicit_and_human(self):
        cases = [
            ("label_source human", lambda w, _: w["hit"].update(label_source="model")),
            ("listed target", lambda w, _: w["hit"].update(speaker_id="p9")),
            ("cannot name a target", lambda w, _: w["other-new"].update(speaker_id="p1")),
            ("missing label", lambda w, _: w["hit"].pop("label")),
            ("unexpected field", lambda w, _: w["hit"].update(transcript="words")),
            ("enrollment needs", lambda w, _: (w["enroll-1"].update(label="silence"),
                                                w["enroll-1"].pop("speaker_id"))),
            ("not an opaque ID", lambda w, _: w["hit"].update(meeting_id="a name")),
        ]
        for message, edit in cases:
            with self.subTest(message):
                self.rejects(message, self.edited(edit), run("wespeaker", {}), run("redimnet2", {}))

    def test_predictions_must_match_the_windows_exactly(self):
        def changed(edit):
            value = run("redimnet2", CANDIDATE)
            edit(value["predictions"], value["run"])
            return value

        cases = [
            ("missing predictions for hit", lambda p, _: p.pop(0)),
            ("repeated hit", lambda p, _: p.append(copy.deepcopy(p[0]))),
            ("extra predictions for tune-1", lambda p, _: p.append({**p[1], "window_id": "tune-1"})),
            ("different audio", lambda p, _: p[0].update(audio_sha256="b" * 64)),
            ("unlisted target", lambda p, _: p[0].update(target_id="p9")),
            ("different manifest", lambda _, r: r.update(manifest_sha256="b" * 64)),
            ("cannot be paired", lambda _, r: r.update(mode="operational_suggestion")),
            ("is not a tuning window", lambda _, r: r.update(tuning_window_ids=["hit"])),
            ("is not a enrollment window", lambda _, r: r["enrollment_window_ids"].append("hit")),
            ("every target needs", lambda _, r: r.update(enrollment_window_ids=["enroll-1"])),
            ("finite number", lambda _, r: r["policy"].update(minimum_score=float("nan"))),
            ("unpinned revision", lambda _, r: r["model"].update(revision="")),
            ("must be one of", lambda _, r: r["model"].update(family="other")),
        ]
        for message, edit in cases:
            with self.subTest(message):
                self.rejects(message, candidate=changed(edit))
        data = manifest()
        data["windows"].insert(2, window("enroll-3", "target_only", "enrollment", start=2000))
        extra = run("redimnet2", CANDIDATE, data)
        extra["run"]["enrollment_window_ids"].append("enroll-3")
        self.rejects("different enrollment evidence", data, run("wespeaker", BASELINE, data), extra)

    def test_both_models_and_modes_stay_separate_comparisons(self):
        for family in paired.FAMILIES:
            report = compare(baseline=run(family, BASELINE, mode="operational_suggestion"),
                             candidate=run(family, CANDIDATE, mode="operational_suggestion"))
            self.assertEqual(report["mode"], "operational_suggestion")
            self.assertEqual(report["candidate"]["model"]["family"], family)

    def test_command_runs_isolated_and_never_overwrites(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "manifest.json").write_text(json.dumps(manifest()))
            digest = paired.file_sha256(root / "manifest.json")
            for name, family, outcomes in (("baseline", "wespeaker", BASELINE),
                                           ("candidate", "redimnet2", CANDIDATE)):
                value = run(family, outcomes)
                value["run"]["manifest_sha256"] = digest
                (root / f"{name}.json").write_text(json.dumps(value))
            command = [sys.executable, "-I", "-B", str(TOOL)]
            for name in ("manifest", "baseline", "candidate"):
                command += [f"--{name}", str(root / f"{name}.json")]
            first = subprocess.run(command, capture_output=True, text=True, check=True).stdout
            self.assertEqual(first, subprocess.run(command, capture_output=True, text=True).stdout)
            output = ["--output", str(root / "report.json")]
            self.assertEqual(subprocess.run(command + output).returncode, 0)
            again = subprocess.run(command + output, capture_output=True, text=True)
            self.assertEqual((again.returncode, again.stderr.strip()),
                             (1, "output: cannot create (FileExistsError)"))
            (root / "baseline.json").write_text('{"run":1,"run":2}')
            repeated = subprocess.run(command, capture_output=True, text=True)
            self.assertEqual(repeated.stderr.strip(), "baseline: repeated JSON key")


if __name__ == "__main__":
    unittest.main()
