"""Synthetic harness-shaped rows only: no audio, model or real identity."""

import hashlib
import importlib.util
import json
import math
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
TOOL = HERE / "controlled_speaker_scoring.py"
spec = importlib.util.spec_from_file_location("scoring", TOOL)
scoring = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scoring)
paired = scoring.paired

SECRET = "/private/synthetic/secret-name.wav"
REVISIONS = {
    "wespeaker": "rev:speakrs-0.7.0:masked-window-v1:coreml",
    "redimnet2": "rev:onnx-cpu:waveform16k-v1",
}
# Cosine to the references, per evaluation window and family. None is a harness error.
COSINES = {
    "target-hit": (0.9, 0.9),
    "target-gained": (0.4, 0.8),
    "target-failed": (0.9, None),
    "other-new": (0.3, 0.7),
    "other-fixed": (0.7, 0.2),
    "quiet": (0.0, 0.0),
}
LABELS = {
    "target-hit": "target_only", "target-gained": "target_only", "target-failed": "target_only",
    "other-new": "other_only", "other-fixed": "other_only", "quiet": "silence",
}
ORDER = ("ref-1", "ref-2", *COSINES)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def windows():
    rows = []
    for number, name in enumerate(ORDER):
        split = "enrollment" if name.startswith("ref") else "evaluation"
        row = {"id": name, "split": split, "meeting_id": f"m-{split}", "recording_id": f"r-{split}",
               "domain": "microphone", "start_ms": number * 5000, "end_ms": number * 5000 + 4000,
               "audio_sha256": sha(name.encode())}
        if split == "enrollment":
            row.update(speaker_id="p1", verified_by="human")
        rows.append(row)
    return {"version": 1, "targets": ["p1"], "windows": rows}


def labels(changes=()):
    rows = []
    for name, label in {**LABELS, **dict(changes)}.items():
        row = {"id": name, "label": label, "label_source": "human"}
        if label == "target_only":
            row["speaker_id"] = "p1"
        rows.append(row)
    return {"version": 1, "labels": rows}


def embedding_rows(family):
    model, size = scoring.FAMILIES[family]
    column = list(scoring.FAMILIES).index(family)
    rows = []
    for name in ORDER:
        cosine = 1.0 if name.startswith("ref") else COSINES[name][column]
        if cosine is None:
            rows.append({"id": name, "error": f"cannot decode {SECRET}"})
            continue
        vector = [0.0] * size
        vector[0], vector[1] = cosine, math.sqrt(1 - cosine * cosine)
        rows.append({"id": name, "embedding": {"model": model, "revision": REVISIONS[family],
                                               "vector": vector, "metrics": {"wall_seconds": 0.1}}})
    # The harness also writes rows for fixtures outside the preselection.
    rows.append({"id": "not-selected", "error": "unused"})
    return rows


class Fixture:
    def __init__(self, root):
        self.root = root
        self.write("windows.json", windows())
        self.write("labels.json", labels())
        # The harness inputs shape used by the native adapter.
        self.lines("clips.jsonl", [
            {"id": w["id"], "recording": f"harness-{w['split']}", "path": SECRET, "duration_ms": 4000,
             "domain": w["domain"], "sha256": w["audio_sha256"]} for w in windows()["windows"]])
        for family in scoring.FAMILIES:
            self.family(family, embedding_rows(family))

    def write(self, name, value):
        (self.root / name).write_text(json.dumps(value))
        return self.root / name

    def lines(self, name, rows):
        (self.root / name).write_text("".join(json.dumps(row) + "\n" for row in rows))
        return self.root / name

    def family(self, family, rows, clips="clips.jsonl", **changes):
        embeddings = self.lines(f"{family}.jsonl", rows)
        model, _ = scoring.FAMILIES[family]
        return self.write(f"{family}-spec.json", {
            "run_id": f"{family}-run", "domain": "microphone",
            "model": {"family": family, "model_id": model, "revision": REVISIONS[family],
                      "runtime": "synthetic", "preprocessing": "v1", "weights_sha256": sha(family.encode())},
            "embeddings_sha256": sha(embeddings.read_bytes()),
            "clips_sha256": sha((self.root / clips).read_bytes()),
            "diagnostic_threshold": 0.6, "minimum_references": 2, **changes,
        })

    def score(self, family="wespeaker", clips="clips.jsonl"):
        return scoring.score(self.root / "windows.json", self.root / f"{family}-spec.json",
                             self.root / clips, self.root / f"{family}.jsonl")


class Scoring(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.fixture = Fixture(Path(directory.name))

    def test_scores_abstentions_and_errors_without_labels_or_private_text(self):
        scored = self.fixture.score("redimnet2")
        outcomes = {p["window_id"]: p["outcome"] for p in scored["predictions"]}
        self.assertEqual(outcomes, {"target-hit": "named", "target-gained": "named",
                                    "target-failed": "error", "other-new": "named",
                                    "other-fixed": "abstain", "quiet": "abstain"})
        self.assertEqual(scored["unselected_embedding_rows_ignored"], 1)
        output = json.dumps(scored)
        for private in (SECRET, "vector\":", "cannot decode", "target_only", "silence"):
            self.assertNotIn(private, output)
        # Labels are not an input, so changing them cannot change a score.
        self.fixture.write("labels.json", labels({"other-new": "target_only"}))
        self.assertEqual(scored, self.fixture.score("redimnet2"))

    def pipeline(self, truth):
        root = self.fixture.root
        self.fixture.write("labels.json", labels(truth))
        run = lambda *args: subprocess.run([sys.executable, "-I", "-B", *args],
                                           capture_output=True, text=True, check=True).stdout
        for name, family in (("baseline", "wespeaker"), ("candidate", "redimnet2")):
            run(str(TOOL), "score", "--windows", str(root / "windows.json"),
                "--spec", str(root / f"{family}-spec.json"), "--clips", str(root / "clips.jsonl"),
                "--embeddings", str(root / f"{family}.jsonl"), "--output", str(root / f"{name}.scored"))
        out = Path(tempfile.mkdtemp(dir=root)) / "joined"
        run(str(TOOL), "join", "--windows", str(root / "windows.json"), "--labels", str(root / "labels.json"),
            "--baseline", str(root / "baseline.scored"), "--candidate", str(root / "candidate.scored"),
            "--output-dir", str(out))
        report = run(str(HERE / "paired_speaker_comparison.py"), "--manifest", str(out / "manifest.json"),
                     "--baseline", str(out / "baseline.json"), "--candidate", str(out / "candidate.json"))
        for private in (SECRET, "vector", "cannot decode"):
            self.assertNotIn(private, report + (out / "receipt.json").read_text())
        for name in ("baseline", "candidate"):
            (root / f"{name}.scored").unlink()
        return json.loads(report)["domains"]["microphone"]

    def test_end_to_end_with_same_domain_negatives(self):
        mic = self.pipeline({})
        target = mic["candidate"]["target_only"]
        self.assertEqual((target["correct"], target["windows"], target["errors"]), (2, 3, 1))
        self.assertEqual(mic["paired"]["target_only"]["gains"], ["target-gained"])
        self.assertEqual(mic["paired"]["target_only"]["losses"], ["target-failed"])
        self.assertEqual(mic["paired"]["other_only"]["gains"], ["other-fixed"])
        self.assertEqual(mic["paired"]["other_only"]["new_false_names"], ["other-new"])
        self.assertEqual(mic["candidate"]["silence"]["silent_triggers"], 0)
        self.assertIn("errors_present", mic["warnings"])

    def test_end_to_end_without_negatives_reports_nothing_as_safe(self):
        mic = self.pipeline({name: "unknown" for name in ("other-new", "other-fixed", "quiet")})
        for label, key in (("other_only", "false_target_names"), ("silence", "silent_triggers")):
            entry = mic["candidate"][label]
            self.assertEqual((entry["windows"], entry["status"], entry[key], entry[f"{key}_rate"]),
                             (0, "not_measured", None, None))
            self.assertIn(f"{label}_not_measured", mic["warnings"])
        self.assertIn("names_on_unscored_windows", mic["warnings"])

    def rejects(self, message, family="wespeaker", clips="clips.jsonl"):
        with self.assertRaisesRegex(paired.ContractError, message) as caught:
            self.fixture.score(family, clips)
        self.assertNotIn(SECRET, str(caught.exception))

    def test_omissions_duplicates_and_mismatches_are_rejected(self):
        good = embedding_rows("wespeaker")

        def rows(edit):
            value = json.loads(json.dumps(good))
            edit(value)
            self.fixture.family("wespeaker", value)

        for message, edit in (
            ("no embedding row for target-hit", lambda r: r.pop(2)),
            ("repeated target-hit", lambda r: r.append(r[2])),
            ("different model or revision", lambda r: r[2]["embedding"].update(revision="other")),
            ("different model or revision", lambda r: r[2]["embedding"].update(model="redimnet2-b2")),
            ("vector size", lambda r: r[2]["embedding"]["vector"].pop()),
            ("reference has no usable", lambda r: r.__setitem__(0, {"id": "ref-1", "error": SECRET})),
        ):
            with self.subTest(message):
                rows(edit)
                self.rejects(message)
        rows(lambda r: r[2]["embedding"].update(vector=[0.0] * 256))
        first = next(p for p in self.fixture.score()["predictions"] if p["window_id"] == "target-hit")
        self.assertEqual((first["outcome"], first["reason"]), ("error", "invalid_vector"))
        rows(lambda r: None)
        (self.fixture.root / "wespeaker.jsonl").write_text("changed\n")
        self.rejects("file differs from the spec")

    def test_audio_split_domain_and_policy_guards(self):
        base = windows()
        clips = [json.loads(line) for line in (self.fixture.root / "clips.jsonl").read_text().splitlines()]
        for message, edit in (
            ("clip digest differs", lambda c: c[2].update(sha256="b" * 64)),
            ("clip domain differs", lambda c: c[2].update(domain="system")),
            ("clip length differs", lambda c: c[2].update(duration_ms=9000)),
            ("more than one split", lambda c: c[2].update(recording="harness-enrollment")),
            ("does not allow this role", lambda c: c[2].update(split="enrollment")),
            ("does not allow this role", lambda c: c[2].update(split="development")),
        ):
            with self.subTest(message):
                value = json.loads(json.dumps(clips))
                edit(value)
                self.fixture.lines("bad.jsonl", value)
                self.fixture.family("wespeaker", embedding_rows("wespeaker"), "bad.jsonl")
                self.rejects(message, clips="bad.jsonl")
        self.fixture.family("wespeaker", embedding_rows("wespeaker"))
        for message, edit in (
            ("more than one split", lambda w: w[2].update(meeting_id="m-enrollment")),
            ("cross-split duplicate", lambda w: w[2].update(audio_sha256=w[0]["audio_sha256"])),
            ("verified_by human", lambda w: w[0].update(verified_by="model")),
            ("unexpected field", lambda w: w[2].update(speaker_id="p1")),
            ("unexpected field", lambda w: w[2].update(label="other_only")),
            ("outside the pinned domain", lambda w: w[2].update(domain="system")),
        ):
            with self.subTest(message):
                value = json.loads(json.dumps(base))
                edit(value["windows"])
                self.fixture.write("windows.json", value)
                self.rejects(message)
        self.fixture.write("windows.json", base)
        for message, change in (
            ("diagnostic_threshold", {"diagnostic_threshold": None}),
            ("too few verified", {"minimum_references": 3}),
            ("is not a tuning window", {"tuning_window_ids": ["target-hit"]}),
        ):
            with self.subTest(message):
                self.fixture.family("wespeaker", embedding_rows("wespeaker"), **change)
                self.rejects(message)

    def test_manifest_clips_and_label_coverage(self):
        roles = {"enrollment": "enrollment", "evaluation": "holdout"}
        fixtures = [{"id": w["id"], "sha256": w["audio_sha256"], "domain": "microphone_other",
                     "split": roles[w["split"]], "recording": roles[w["split"]],
                     "start_sample": w["start_ms"] * 16, "end_sample": w["end_ms"] * 16}
                    for w in windows()["windows"]]
        self.fixture.write("manifest.json", {"fixtures": fixtures})
        self.fixture.family("wespeaker", embedding_rows("wespeaker"), "manifest.json")
        self.fixture.write("scored.json", self.fixture.score(clips="manifest.json"))
        root = self.fixture.root
        join = lambda: scoring.join(root / "windows.json", root / "labels.json", [root / "scored.json"])
        join()
        for message, edit in (("missing for quiet", lambda r: r.pop()),
                              ("extra for ref-1", lambda r: r.append({"id": "ref-1", "label": "unreviewed"}))):
            with self.subTest(message):
                value = labels()
                edit(value["labels"])
                self.fixture.write("labels.json", value)
                with self.assertRaisesRegex(paired.ContractError, message):
                    join()
        self.fixture.write("labels.json", labels())
        changed = windows()
        changed["windows"][2]["end_ms"] -= 1
        self.fixture.write("windows.json", changed)
        with self.assertRaisesRegex(paired.ContractError, "different window preselection"):
            join()


if __name__ == "__main__":
    unittest.main()
