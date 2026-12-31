//! Repeatable reader workload over a synthetic transcript, with real text
//! shaping and the whole desktop view. It draws frames without presenting them,
//! so GPU and display time are not measured. Ignored by default:
//! `JESINIA_READER_SEGMENTS=845 cargo test --release -p jesinia-desktop
//! reader_benchmark -- --ignored --nocapture`
use super::transcript_review_checks::context;
use super::*;
use crate::{ImportBundle, Recording, TranscriptSegment};
use gpui::{ScrollDelta, ScrollWheelEvent, point, px};
use jesinia_application::LibraryWrites;

const ID: &str = "reader-benchmark";

pub(crate) fn segments(recording: &str, count: usize) -> Vec<TranscriptSegment> {
    const WORDS: [&str; 8] = [
        "audio", "source", "timeline", "segment", "local", "review", "meeting", "words",
    ];
    (0..count)
        .map(|index| {
            let body: Vec<_> = (0..5 + (index * 13) % 60)
                .map(|word| WORDS[(index + word * 3) % WORDS.len()])
                .collect();
            let mut text = format!("Synthetic row {index}. {}.", body.join(" "));
            if index % 4 == 0 {
                text.push_str("\nA second paragraph varies the row height.");
            }
            if index % 100 == 7 {
                text.push_str(" needle");
            }
            TranscriptSegment {
                id: format!("row-{index}"),
                recording_id: recording.into(),
                run_id: format!("import:{recording}"),
                track_id: None,
                ordinal: index,
                start_ms: Some(index as i64 * 2000),
                end_ms: Some(index as i64 * 2000 + 1800),
                text,
                speaker_claim: Some(format!("Voice {}", index % 3)),
                evidence: serde_json::json!({}),
            }
        })
        .collect()
}

pub(crate) fn transcript(id: &str, count: usize) -> ImportBundle {
    ImportBundle {
        recording: Recording {
            id: id.into(),
            source_key: format!("fixture:{id}"),
            source_kind: "meeting".into(),
            source_title: "Synthetic long transcript".into(),
            title_override: None,
            generated_title: None,
            created_at: "2026-01-01".into(),
            duration_ms: Some(count as i64 * 2000),
            metadata: serde_json::json!({}),
        },
        tracks: vec![],
        segments: segments(id, count),
        original: serde_json::json!({}),
        warnings: vec![],
    }
}

fn percentile(values: &mut [f64], fraction: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    values[((values.len() - 1) as f64 * fraction).round() as usize]
}

#[test]
#[ignore = "measurement, run explicitly in release"]
fn reader_benchmark() {
    let count: usize = std::env::var("JESINIA_READER_SEGMENTS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(845);
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        store.import(&transcript(ID, count)).await.unwrap();
    });
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, root)
            .unwrap();
    let (_events, launch) = prepare_desktop(
        root.to_path_buf(),
        runtime.clone(),
        reservation,
        #[cfg(feature = "performance")]
        None,
        #[cfg(not(feature = "performance"))]
        (),
        bridge.into(),
        None,
        false,
    )
    .unwrap();
    let cx = context();
    let _release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(px(1100.), px(760.)));

    let built =
        |visual: &mut VisualTestContext| visual.update(|_, cx| view.read(cx).rows_built.get());
    let draw =
        |visual: &mut VisualTestContext| visual.update(|window, cx| window.draw(cx).clear(cx));
    // Time for an action and the frame that shows it, and the rows it built.
    let measure = |visual: &mut VisualTestContext,
                   action: &mut dyn FnMut(&mut VisualTestContext)|
     -> (f64, usize) {
        let before = built(visual);
        let started = Instant::now();
        action(visual);
        draw(visual);
        (
            started.elapsed().as_secs_f64() * 1000.,
            built(visual) - before,
        )
    };
    let report = |name: &str, samples: Vec<(f64, usize)>| {
        let mut times: Vec<_> = samples.iter().map(|sample| sample.0).collect();
        let rows: usize = samples.iter().map(|sample| sample.1).sum();
        let most = samples.iter().map(|sample| sample.1).max().unwrap_or(0);
        println!(
            "BENCH {count} {name}: n={} median={:.2}ms p95={:.2}ms max={:.2}ms rows/op={:.1} max_rows={most}",
            samples.len(),
            percentile(&mut times, 0.5),
            percentile(&mut times, 0.95),
            percentile(&mut times, 1.),
            rows as f64 / samples.len() as f64,
        );
    };

    let opened = measure(&mut visual, &mut |visual| {
        visual.update(|_, cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
        loop {
            visual.run_until_parked();
            if visual.update(|_, cx| view.read(cx).detail.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    println!();
    report("open", vec![opened]);
    visual.update(|_, cx| {
        let view = view.read(cx);
        assert_eq!(view.detail.as_ref().unwrap().segments.len(), count);
    });
    until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    draw(&mut visual);
    assert!(
        built(&mut visual) > 0,
        "the reader rendered no rows: {:?}",
        visual.update(|window, cx| {
            let v = view.read(cx);
            (
                window.viewport_size(),
                v.area == Area::Library,
                v.library_list_only,
                v.reader_list.item_count(),
                v.reader_list.viewport_bounds(),
            )
        })
    );

    report(
        "idle-redraw",
        (0..60).map(|_| measure(&mut visual, &mut |_| {})).collect(),
    );

    let body = visual.update(|_, cx| view.read(cx).reader_list.viewport_bounds());
    let wheel = |visual: &mut VisualTestContext, delta: f32| {
        visual.simulate_event(ScrollWheelEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        })
    };
    report(
        "wheel-down",
        (0..120)
            .map(|_| measure(&mut visual, &mut |visual| wheel(visual, -120.)))
            .collect(),
    );
    report(
        "wheel-up",
        (0..120)
            .map(|_| measure(&mut visual, &mut |visual| wheel(visual, 120.)))
            .collect(),
    );

    let show = |visual: &mut VisualTestContext, row: usize| {
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.show_reader_row(row);
                cx.notify();
            })
        })
    };
    let targets = [40, 41, count / 2, count - 1, 0, count * 3 / 4, 39];
    report(
        "jump",
        targets
            .into_iter()
            .map(|row| measure(&mut visual, &mut |visual| show(visual, row)))
            .collect(),
    );
    report(
        "follow-next-row",
        (20..140)
            .map(|row| measure(&mut visual, &mut |visual| show(visual, row)))
            .collect(),
    );

    let query = |visual: &mut VisualTestContext, text: &str| {
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.transcript_query = text.into();
                view.refresh_reader_matches();
                cx.notify();
            })
        })
    };
    let mut filters = Vec::new();
    let mut resets = Vec::new();
    for _ in 0..10 {
        filters.push(measure(&mut visual, &mut |visual| query(visual, "needle")));
        resets.push(measure(&mut visual, &mut |visual| query(visual, "")));
    }
    report("filter", filters);
    report("filter-reset", resets);

    let row = count / 2;
    show(&mut visual, row);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.editing_segment = Some(format!("row-{row}"));
            view.edit_text
                .update(cx, |input, cx| input.set_value("Draft", window, cx));
            view.edit_text.focus_handle(cx).focus(window, cx);
            view.reset_reader_rows(false);
            cx.notify();
        })
    });
    draw(&mut visual);
    report(
        "type-in-editor",
        (0..40)
            .map(|_| measure(&mut visual, &mut |visual| visual.simulate_input("x")))
            .collect(),
    );
    let mut wide = false;
    report(
        "resize",
        (0..30)
            .map(|_| {
                wide = !wide;
                let width = if wide { 1180. } else { 1100. };
                measure(&mut visual, &mut |visual| {
                    visual.simulate_resize(gpui::size(px(width), px(760.)))
                })
            })
            .collect(),
    );
    let pid = std::process::id().to_string();
    let rss = std::process::Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .unwrap();
    println!(
        "BENCH {count} rss_after_workload_kib={}",
        String::from_utf8_lossy(&rss.stdout).trim()
    );
}
