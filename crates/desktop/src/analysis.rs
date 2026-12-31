//! Native controls over the shared durable analysis controller.
use super::*;
use jesinia_application::analysis::AnalyzeMeetingInput;
impl Workbench {
    pub(super) fn analysis_panel(&self, detail: &reader::Document, cx: &mut Context<Self>) -> Div {
        let mut panel=settings_panel()
            .child(settings_group("Speaker analysis", "Transcribe the audio and separate voices. You can listen to clips before naming each speaker.", div()));
        match &detail.analysis {
            Ok(Some(plan)) => {
                panel = panel
                    .child(caption(format!(
                        "{} · {} · {} sources · {} voice clips · {} comparisons",
                        display::label(&plan.status),
                        display::label(&plan.stage),
                        plan.sources.len(),
                        plan.candidates.len(),
                        plan.suggestions.len()
                    )))
                    .child(caption(format!(
                        "{} · {}",
                        model_name(&plan.asr.id),
                        model_name(&plan.diarization.id)
                    )))
                    .child(caption(if plan.matching_policy.is_some() {
                        "Resuming uses the same voice matching settings."
                    } else {
                        "Voices are grouped without matching them to people."
                    }));
                for failure in plan.failures.iter().take(8) {
                    panel = panel.child(
                        caption(if self.show_status_details {
                            failure.clone()
                        } else {
                            display::problem(failure)
                        })
                        .text_color(rgb(WARNING)),
                    );
                }
                let candidates = plan.candidates.clone();
                let blocker = candidates.is_empty().then_some(Blocker::NoPreparedVoices);
                panel = panel.child(
                    gated(
                        "analysis-review-speakers",
                        quiet("analysis-review-speakers", "Review prepared voices").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.candidates = candidates.clone();
                                this.speaker_mode = SpeakerMode::Profiles;
                                this.area = Area::Speakers;
                                this.refresh_profiles(cx);
                                cx.notify();
                            }),
                        ),
                        blocker,
                    )
                    .self_start(),
                );
            }
            Ok(None) => {
                panel=panel.child(caption("Uses your selected models on this Mac. No downloads are required if they’re installed."));
            }
            Err(error) => {
                panel = panel.child(
                    caption(if self.show_status_details {
                        error.to_string()
                    } else {
                        "The saved analysis couldn’t be opened. Try a new analysis.".into()
                    })
                    .text_color(rgb(WARNING)),
                );
            }
        }
        panel = panel.children(self.restart_section(cx));
        panel=panel.child(div().flex().flex_wrap().gap_2()
            .child(gated("analyze-meeting",button("analyze-meeting","Analyze or resume meeting").on_click(cx.listener(|this,_,_,cx|this.analyze_meeting(false,false,cx))),self.busy_blocker()))
            .child(gated("analysis-new-anonymous",quiet("analysis-new-anonymous","New anonymous analysis").on_click(cx.listener(|this,_,_,cx|this.analyze_meeting(true,false,cx))),self.busy_blocker())))
            .child(caption("Optional identity comparison: enter all three thresholds. Similarity is not a probability; personal thresholds have not been calibrated."))
            .children(self.voice_pilot_settings(false, cx))
            .child(div().flex().flex_wrap().gap_2().child(field(&self.match_score).w(px(200.))).child(field(&self.match_margin).w(px(160.))).child(field(&self.match_examples).w(px(190.))))
            .child(gated("analysis-new-matching",quiet("analysis-new-matching","Start with voice matching").on_click(cx.listener(|this,_,_,cx|this.analyze_meeting(true,true,cx))),self.busy_blocker()).self_start());
        panel
    }
    fn analyze_meeting(&mut self, new_run: bool, matching: bool, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else { return };
        let recording_id = detail.recording.id.clone();
        let matching_policy = if matching {
            match (
                self.match_score.read(cx).value().parse::<f64>(),
                self.match_margin.read(cx).value().parse::<f64>(),
                self.match_examples.read(cx).value().parse::<usize>(),
            ) {
                (Ok(minimum_score), Ok(minimum_margin), Ok(minimum_examples)) => {
                    Some(jesinia_domain::recognition::MatchPolicy {
                        minimum_score,
                        minimum_margin,
                        minimum_examples,
                    })
                }
                _ => {
                    self.status="Enter similarity, separation and verified reference count before requesting comparison".into();
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let service = self.analysis.clone();
        let library = self.library.clone();
        self.processing_task(
            recording_id.clone(),
            "Analyzing the meeting on this Mac",
            None,
            async move {
                let warning = service
                    .analyze(AnalyzeMeetingInput {
                        recording_id: recording_id.clone(),
                        matching_policy,
                        new_run,
                    })
                    .await
                    .err()
                    .map(|e| e.to_string());
                let detail = library
                    .show(&recording_id)
                    .await
                    .map(reader::Document::new)
                    .map_err(|e| e.to_string());
                Ok(Update::MeetingFinalized(detail, warning))
            },
            cx,
        );
    }
}
