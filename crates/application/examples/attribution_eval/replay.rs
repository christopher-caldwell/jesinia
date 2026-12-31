//! Unlabeled replay of frozen rows. It reports what each policy would decide,
//! not whether that is right. Parse errors never quote input.
use crate::policy::{Decision, POLICIES, Policy, Row, evaluate};
use jesinia_application::RecordingDetail;
use jesinia_domain::reconciliation::SpeakerEvidence;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

#[derive(Default)]
pub struct Inputs {
    segments: PathBuf,
    runs: PathBuf,
    tracks: Option<PathBuf>,
    corrections: Option<PathBuf>,
}

#[derive(Debug, Serialize, Default)]
pub struct Totals {
    pub attribute: usize,
    pub tentative: usize,
    pub abstain: usize,
    pub human: usize,
    /// IDs whose decision differs from the current policy.
    pub changed_from_current: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub kind: &'static str,
    pub accuracy: &'static str,
    pub tracks_supplied: bool,
    pub corrections_supplied: bool,
    pub segments: usize,
    pub selected_intervals_sources: usize,
    pub reasons: BTreeMap<String, usize>,
    pub word_timing: BTreeMap<&'static str, usize>,
    pub totals: BTreeMap<Policy, Totals>,
    pub rows: Vec<Row>,
}

/// The fields attribution reads. Anything else in a row is ignored.
#[derive(Deserialize)]
struct Segment {
    id: String,
    run_id: String,
    track_id: Option<String>,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    evidence: Value,
}
#[derive(Deserialize)]
struct Run {
    id: String,
    kind: String,
    status: String,
    configuration: Value,
    result: Value,
}

impl Inputs {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let mut inputs = Self::default();
        for pair in args.chunks(2) {
            let [flag, path] = pair else {
                return Err("each option needs a file".into());
            };
            let path = PathBuf::from(path);
            match flag.as_str() {
                "--segments" => inputs.segments = path,
                "--runs" => inputs.runs = path,
                "--tracks" => inputs.tracks = Some(path),
                "--corrections" => inputs.corrections = Some(path),
                _ => return Err("unknown option".into()),
            }
        }
        if inputs.segments.as_os_str().is_empty() || inputs.runs.as_os_str().is_empty() {
            return Err("--segments and --runs are required".into());
        }
        Ok(inputs)
    }

    pub fn run(&self) -> Result<Report, String> {
        let read = |path: &PathBuf, name: &str| {
            std::fs::read_to_string(path).map_err(|e| format!("{name}: {}", e.kind()))
        };
        let segments = read(&self.segments, "segments")?;
        let optional =
            |path: &Option<PathBuf>, name| path.as_ref().map(|path| read(path, name)).transpose();
        report(
            &segments,
            &read(&self.runs, "runs")?,
            optional(&self.tracks, "tracks")?.as_deref(),
            optional(&self.corrections, "corrections")?.as_deref(),
        )
    }
}

fn typed<T: DeserializeOwned>(value: Value, what: &str) -> Result<T, String> {
    serde_json::from_value(value).map_err(|_| format!("{what}: missing or mistyped field"))
}

/// Accept a bare array, `{"<key>":[..]}` or `meetings show` output.
fn list<T: DeserializeOwned>(text: &str, key: &str) -> Result<Vec<T>, String> {
    let mut value: Value = serde_json::from_str(text)
        .map_err(|e| format!("{key}: invalid JSON at line {}", e.line()))?;
    if !value["data"].is_null() {
        value = value["data"].take();
    }
    if !value.is_array() {
        value = value.get_mut(key).map(Value::take).unwrap_or_default();
    }
    let Value::Array(items) = value else {
        return Err(format!("{key}: no array found"));
    };
    items
        .into_iter()
        .enumerate()
        .map(|(n, item)| typed(item, &format!("{key} item {}", n + 1)))
        .collect()
}

pub fn report(
    segments: &str,
    runs: &str,
    tracks: Option<&str>,
    corrections: Option<&str>,
) -> Result<Report, String> {
    let mut ids = BTreeSet::new();
    let mut rows = vec![];
    for (n, line) in segments.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let what = format!("segments line {}", n + 1);
        let value = serde_json::from_str(line).map_err(|_| format!("{what}: invalid JSON"))?;
        let s: Segment = typed(value, &what)?;
        if !ids.insert(s.id.clone()) {
            return Err(format!("{what}: repeated segment ID"));
        }
        rows.push(
            json!({"id":s.id,"recording_id":"","run_id":s.run_id,"track_id":s.track_id,
            "ordinal":rows.len(),"start_ms":s.start_ms,"end_ms":s.end_ms,"text":s.text,
            "speaker_claim":null,"evidence":s.evidence}),
        );
    }
    let runs = list::<Run>(runs, "runs")?
        .into_iter()
        .map(|r| {
            // Without a source, different sources' runs would replace each other.
            if r.kind == "diarization"
                && r.status == "completed"
                && r.configuration["track"]["id"].as_str().is_none()
            {
                return Err("a completed diarization run has no configuration.track.id".to_owned());
            }
            Ok(
                json!({"id":r.id,"recording_id":"","kind":r.kind,"model":"","model_revision":"",
                "status":r.status,"started_at":"","completed_at":null,
                "configuration":r.configuration,"result":r.result,"error":null}),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut detail: RecordingDetail = typed(
        json!({"recording":{"id":"","source_key":"","source_kind":"","source_title":"",
                "title_override":null,"created_at":"","duration_ms":null,"metadata":{}},
            "tracks":[],"segments":rows,"runs":runs,"corrections":[],"attributions":[],
            "unmapped_corrected_segments":[]}),
        "replay input",
    )?;
    if let Some(tracks) = tracks {
        detail.tracks = list(tracks, "tracks")?;
    }
    if let Some(corrections) = corrections {
        detail.corrections = list(corrections, "corrections")?;
    }
    let rows = evaluate(&mut detail);
    let sources = jesinia_application::select_speaker_intervals(&detail)
        .intervals
        .into_iter()
        .filter_map(|i| i.track_id)
        .collect::<BTreeSet<_>>()
        .len();
    let mut reasons = BTreeMap::new();
    let mut word_timing = BTreeMap::new();
    let mut totals: BTreeMap<_, _> = POLICIES.map(|p| (p, Totals::default())).into();
    for row in &rows {
        *reasons.entry(reason_name(row.reason)).or_insert(0) += 1;
        *word_timing.entry(row.word_timing).or_insert(0) += 1;
        for (policy, decision) in &row.decisions {
            let total = totals.get_mut(policy).expect("every policy has totals");
            match decision {
                Decision::Attribute { .. } => total.attribute += 1,
                Decision::Tentative { .. } => total.tentative += 1,
                Decision::Abstain { .. } => total.abstain += 1,
                Decision::HumanNamed | Decision::HumanUnknown | Decision::HumanGroup => {
                    total.human += 1
                }
            }
            // A different abstention explanation is not a different decision.
            let same = match (decision, &row.decisions[&Policy::Current]) {
                (Decision::Abstain { .. }, Decision::Abstain { .. }) => true,
                (a, b) => a == b,
            };
            if !same {
                total.changed_from_current.push(row.id.clone());
            }
        }
    }
    Ok(Report {
        kind: "unlabeled_replay",
        accuracy: "not_measured",
        tracks_supplied: tracks.is_some(),
        corrections_supplied: corrections.is_some(),
        segments: rows.len(),
        selected_intervals_sources: sources,
        reasons,
        word_timing,
        totals,
        rows,
    })
}

fn reason_name(reason: SpeakerEvidence) -> String {
    serde_json::to_value(reason)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "synthetic private sentence";

    fn row(id: &str) -> String {
        json!({"id":id,"run_id":"asr","track_id":"mic","start_ms":0,"end_ms":4000,
            "text":SECRET,"speaker_claim":SECRET,"evidence":{}})
        .to_string()
    }
    fn runs() -> String {
        json!({"data":{"runs":[{"id":"d","kind":"diarization","status":"completed",
            "configuration":{"track":{"id":"mic"}},
            "result":{"intervals":[{"start_ms":0,"end_ms":2500,"speaker":"mic:SPEAKER_00","track_id":"mic"}]}}]}})
        .to_string()
    }

    #[test]
    fn frozen_rows_report_ids_and_reasons_without_text() {
        let report = report(&row("one"), &runs(), None, None).unwrap();
        assert_eq!(report.segments, 1);
        assert_eq!(report.reasons["partial_coverage"], 1);
        assert_eq!(report.totals[&Policy::Current].abstain, 1);
        assert_eq!(
            report.totals[&Policy::ControlRatio50].changed_from_current,
            ["one"]
        );
        assert!(
            report.totals[&Policy::WordSupported]
                .changed_from_current
                .is_empty()
        );
        let output = serde_json::to_string(&report).unwrap();
        assert!(output.contains("\"one\"") && !output.contains(SECRET));
    }

    #[test]
    fn bad_input_is_rejected_without_quoting_it() {
        let repeated = format!("{}\n{}", row("one"), row("one"));
        let mistyped = json!({"id":"one","run_id":"asr","start_ms":SECRET}).to_string();
        for segments in [repeated, mistyped, SECRET.to_owned()] {
            let error = report(&segments, &runs(), None, None).unwrap_err();
            assert!(!error.contains(SECRET), "{error}");
        }
        let unsourced = json!([{"id":"d","kind":"diarization","status":"completed",
            "configuration":{},"result":{}}])
        .to_string();
        assert!(report(&row("one"), &unsourced, None, None).is_err());
    }
}
