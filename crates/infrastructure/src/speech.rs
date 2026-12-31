use crate::models::PARAKEET_ID;
use crate::speech_cache::{AsrContext, Cached, EmbeddingContext, SpeechCache, holds_model};
use crate::{
    audio,
    models::{ModelFiles, REDIMNET2_GRAPH, REDIMNET2_REV, SPEAKRS_ID, SPEAKRS_REV},
    priority::{ModelTurn, PriorityReservation},
};
use async_trait::async_trait;
use jesinia_application::processing_control::*;
use jesinia_application::speakers::REDIMNET2_B2;
use jesinia_application::{processing::*, *};
use jesinia_domain::*;
use parakeet_rs::{TimestampMode, Transcriber};
use serde_json::{Value, json};
use std::{sync::Arc, time::Instant};

#[derive(Clone)]
pub struct LocalSpeech {
    models: Arc<ModelFiles>,
    cache: Arc<SpeechCache>,
    model_runtime: std::path::PathBuf,
    reservation: Arc<dyn PriorityReservation>,
}
impl LocalSpeech {
    pub fn new(
        models: Arc<ModelFiles>,
        model_runtime: std::path::PathBuf,
        reservation: Arc<dyn PriorityReservation>,
    ) -> Self {
        Self {
            models,
            reservation,
            model_runtime,
            cache: Arc::new(SpeechCache::default()),
        }
    }
}
pub(crate) struct DecodedSegment {
    pub text: String,
    pub start: i64,
    pub end: i64,
    pub evidence: Value,
}

type Slot<'a, T> = std::sync::MutexGuard<'a, Option<Cached<T>>>;
/// The locked shared slot, or `None` for a temporary one, and whether it was reused.
type Held<'a, T> = (Option<Slot<'a, T>>, bool);

fn load_asr(models: &ModelFiles, model: &str) -> Result<AsrContext, CapabilityError> {
    if model == PARAKEET_ID {
        return Ok(AsrContext::Parakeet(crate::parakeet::load(
            &models.directory(model)?,
        )?));
    }
    let file = models.directory(model)?.join(match model {
        "whisper-base.en" => "ggml-base.en.bin",
        "whisper-small.en" => "ggml-small.en.bin",
        _ => return Err(CapabilityError::message("unknown Whisper model")),
    });
    let context = whisper_rs::WhisperContext::new_with_params(
        file.to_str()
            .ok_or_else(|| CapabilityError::message("invalid model path"))?,
        whisper_rs::WhisperContextParameters::default(),
    )
    .map_err(CapabilityError::new)?;
    Ok(AsrContext::Whisper(context))
}

/// Caller holds the model lease. Preloading, dictation, files and meetings using
/// the dictation weights share one slot. Decoder state is never shared.
fn asr_context<'a>(
    cache: &'a SpeechCache,
    models: &ModelFiles,
    model: &str,
    key: &str,
    meeting: bool,
    temporary: &mut Option<Cached<AsrContext>>,
) -> Result<Held<'a, AsrContext>, CapabilityError> {
    if models.cache_identity(model)? != key {
        return Err(CapabilityError::message(
            "model changed during transcription; refusing to mix results",
        ));
    }
    let share = !meeting || models.dictation_identity().as_deref() == Some(key);
    context_in(&cache.asr, temporary, share, key, || {
        load_asr(models, model)
    })
}

/// Returns the shared slot, or `None` when the context is in `temporary`, which
/// leaves the shared slot untouched.
fn context_in<'a, T>(
    shared: &'a std::sync::Mutex<Option<Cached<T>>>,
    temporary: &mut Option<Cached<T>>,
    share: bool,
    key: &str,
    load: impl FnOnce() -> Result<T, CapabilityError>,
) -> Result<Held<'a, T>, CapabilityError> {
    let mut guard = if share {
        // Do not keep a second copy of weights that are now shared.
        *temporary = None;
        Some(
            shared
                .lock()
                .map_err(|_| CapabilityError::message("ASR model cache lock failed"))?,
        )
    } else {
        None
    };
    let slot = match guard.as_mut() {
        Some(guard) => &mut **guard,
        None => temporary,
    };
    let reused = slot.as_ref().is_some_and(|c| c.key == key);
    if !reused {
        *slot = None;
        *slot = Some(Cached {
            key: key.to_owned(),
            model: load()?,
            last_used: Instant::now(),
        });
    }
    Ok((guard, reused))
}
fn peak_rss_bytes() -> Option<u64> {
    // macOS reports ru_maxrss in bytes; process lifetime peak, not a per-model allocation estimate.
    #[cfg(target_os = "macos")]
    {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        unsafe {
            if libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) == 0 {
                return Some(usage.assume_init().ru_maxrss as u64);
            }
        }
    }
    None
}
#[async_trait]
impl SpeechProcessing for LocalSpeech {
    async fn warm_dictation(&self, model: &str) -> Result<PreloadState, CapabilityError> {
        if model != PARAKEET_ID && !model.starts_with("whisper-") {
            return Ok(PreloadState::Unsupported);
        }
        SpeechCache::start_cleanup(&self.cache);
        let engine = self.clone();
        let model = model.to_owned();
        tokio::task::spawn_blocking(move || {
            // An empty library needs no model storage just to report readiness.
            if !engine
                .models
                .root
                .try_exists()
                .map_err(CapabilityError::new)?
            {
                if let Ok(mut slot) = engine.cache.asr.lock() {
                    slot.take_if(|cached| holds_model(&cached.key, &model));
                }
                return Ok(PreloadState::Unverified);
            }
            let Some(_lease) = engine.models.try_acquire()? else {
                return Ok(PreloadState::Busy);
            };
            if engine.reservation.held() {
                return Ok(PreloadState::Reserved);
            }
            whisper_rs::install_logging_hooks();
            let Ok(key) = engine.models.cache_identity(&model) else {
                // Removed or changed weights must not stay resident.
                if let Ok(mut slot) = engine.cache.asr.lock() {
                    slot.take_if(|cached| holds_model(&cached.key, &model));
                }
                return Ok(PreloadState::Unverified);
            };
            let (_, reused) = asr_context(
                &engine.cache,
                &engine.models,
                &model,
                &key,
                false,
                &mut None,
            )?;
            Ok(if reused {
                PreloadState::Reused
            } else {
                PreloadState::Loaded
            })
        })
        .await
        .map_err(CapabilityError::new)?
    }

    fn set_dictation_residency(&self, model: &str, residency: DictationResidency) {
        SpeechCache::start_cleanup(&self.cache);
        if let Some(obsolete) = self.cache.set_residency(model, residency) {
            tokio::task::spawn_blocking(move || drop(obsolete));
        }
    }

    fn cancellation_mode(&self, model: &str) -> &'static str {
        if model.starts_with("whisper-") {
            "cooperative_callback"
        } else if model.starts_with("nemotron3-") {
            "terminate_owned_child"
        } else {
            "at_engine_boundary"
        }
    }
    async fn process(
        &self,
        request: &RunProcessingInput,
        track: &AudioTrack,
        run: &ProcessingRun,
    ) -> Result<EngineOutput, CapabilityError> {
        self.process_controlled(request, track, run, ProcessingControl::unobserved())
            .await
    }
    async fn process_controlled(
        &self,
        request: &RunProcessingInput,
        track: &AudioTrack,
        run: &ProcessingRun,
        control: ProcessingControl,
    ) -> Result<EngineOutput, CapabilityError> {
        SpeechCache::start_cleanup(&self.cache);
        let cache = self.cache.clone();
        let models = self.models.clone();
        let reservation = self.reservation.clone();
        let model_runtime = self.model_runtime.clone();
        let req = request.clone();
        let track = track.clone();
        let run = run.clone();
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move ||{
   control.check()?;control.publish(ProcessingStage::LoadingModel,0,None,0,None);
   let waiting=Instant::now();
   let mut turn=ModelTurn::take(models.clone(),reservation,control.clone())?;
   let model_wait_seconds=waiting.elapsed().as_secs_f64();
   audio::validate_source(&track)?;let directory=models.directory(&req.model)?;
   let duration=req.duration_ms.or_else(||track.duration_ms.map(|d|d-req.start_ms)).ok_or_else(||CapabilityError::message("unknown source duration; specify an explicit bounded interval"))?;
   if duration<=0 || duration>7_200_000{return Err(CapabilityError::message("processing is bounded to two hours per run; specify a shorter interval"));}
   let started=Instant::now();
   if req.model.starts_with("nemotron3-"){return crate::native_models::nemotron(crate::native_models::NemotronJob{runtime:&runtime,models:&models,request:&req,track:&track,run:&run,duration,started,executable:&model_runtime,control:&control,turn:&mut turn});}
   let parakeet=req.model==PARAKEET_ID;
   if parakeet || req.model.starts_with("whisper-"){
    let chunk_ms=crate::whisper_resume::chunk_ms(&req.model);
    whisper_rs::install_logging_hooks();
    let identity=||models.cache_identity_for_revision(&req.model,Some(&run.model_revision));
    let key=identity()?;
    control.publish(ProcessingStage::VerifyingSource,0,Some(duration),0,None);
    turn.yield_to_dictation(identity)?;
    let source=crate::whisper_resume::identify_source(&track,&control)?;
    let prefix=crate::whisper_resume::restore(crate::whisper_resume::ResumeInput{root:&models.root,request:&req,track:&track,run:&run,source:&source,model_key:&key,duration_ms:duration,control:&control})?;
    control.publish(ProcessingStage::LoadingModel,prefix.consumed_ms,Some(duration),prefix.chunks,None);
    // Another run may replace the cached context while this one has yielded.
    // Holds a meeting's own weights until this source returns, fails or is cancelled.
    let mut temporary=None;let meeting=control.is_meeting();
    let load=|temporary:&mut Option<Cached<AsrContext>>|->Result<_,CapabilityError>{asr_context(&cache,&models,&req.model,&key,meeting,temporary)};
    let mut first_load=None;let mut inference_seconds=0.;
    turn.prepare(identity,||{let loading=Instant::now();let hit=load(&mut temporary)?.1;first_load.get_or_insert((hit,if hit{0.}else{loading.elapsed().as_secs_f64()}));Ok(())})?;
    let (reused,load_seconds)=first_load.ok_or_else(||CapabilityError::message("ASR cache missing after initialization"))?;let resumed_ms=prefix.consumed_ms;let resumed_audio_ms=prefix.decoded_ms;let resumed_chunks=prefix.chunks;let resume_report=prefix.report;let mut segments=prefix.segments;let mut raw=prefix.raw;let mut consumed=resumed_ms;let mut decode_seconds=0.;let mut audio_seconds=resumed_audio_ms as f64/1000.;let mut chunks=resumed_chunks;
    while consumed<duration{
     control.check()?;control.publish(ProcessingStage::Decoding,consumed,Some(duration),chunks,None);let first_segment=segments.len();let first_raw=raw.len();
     let length=(duration-consumed).min(chunk_ms);
     // The cache guard is taken only now: dictation in this process needs the cache as well as the lease.
     let (samples,mut cached)=turn.decode_then_prepare(identity,||{
      let decoded=Instant::now();let samples=runtime.block_on(async {tokio::select!{r=audio::decode(&track,req.start_ms+consumed,length)=>r,_=control.cancelled()=>Err(CapabilityError::message("decoding cancelled"))}})?;decode_seconds+=decoded.elapsed().as_secs_f64();Ok(samples)
     },||Ok(load(&mut temporary)?.0))?;
     let actual_ms=samples.len() as i64/16;audio_seconds+=samples.len() as f64/16000.;
     let rms=(samples.iter().map(|s|(*s as f64).powi(2)).sum::<f64>()/samples.len() as f64).sqrt();
     let context=&mut match cached.as_mut(){Some(slot)=>slot.as_mut(),None=>temporary.as_mut()}.ok_or_else(||CapabilityError::message("ASR cache missing after initialization"))?.model;
     let decoded_segments=match context {
      AsrContext::Parakeet(engine)=>{
       control.check()?;
       let inferring=Instant::now();
       let result=engine.transcribe_samples(samples,16_000,1,Some(TimestampMode::Tokens)).map_err(CapabilityError::new)?;
       inference_seconds+=inferring.elapsed().as_secs_f64();
       control.check()?;
       crate::parakeet::segments(&result.tokens,req.start_ms+consumed,actual_ms,track.meeting_offset_ms(),rms,req.word_timestamps)?
      }
      AsrContext::Whisper(context)=>{
     let mut decoded_segments=Vec::new();
     let mut state=context.create_state().map_err(CapabilityError::new)?;
     let mut params=whisper_rs::FullParams::new(whisper_rs::SamplingStrategy::BeamSearch{beam_size:5,patience:-1.});params.set_language(Some("en"));params.set_token_timestamps(req.word_timestamps);params.set_n_threads(4);params.set_no_context(true);params.set_print_special(false);params.set_print_progress(false);params.set_print_realtime(false);params.set_print_timestamps(false);params.set_temperature(0.);params.set_temperature_inc(0.);params.set_suppress_blank(true);
     control.check()?;
     let callbacks=Box::new(crate::whisper_control::Callbacks{control:control.clone(),consumed,duration,chunks});
     let inferring=Instant::now();let inference=callbacks.run(&mut state,params,&samples);inference_seconds+=inferring.elapsed().as_secs_f64();drop(callbacks);inference.map_err(CapabilityError::new)?;
     for s in state.as_iter(){let text=s.to_str_lossy().map_err(CapabilityError::new)?.to_string();let local_start=req.start_ms+consumed+s.start_timestamp()*10;let local_end=(req.start_ms+consumed+s.end_timestamp()*10).min(req.start_ms+consumed+actual_ms);let no_speech=s.no_speech_probability();
      let mut evidence=json!({"local_start_ms":local_start,"local_end_ms":local_end,"no_speech_probability":no_speech,"chunk_rms":rms,"uncertain_speech":rms<0.0003||no_speech>0.6,"attribution":"unknown","timing_quality":"model_segment"});
      if req.word_timestamps {
       let mut tokens=vec![];let mut raw_tokens=vec![];
       for index in 0..s.n_tokens(){let token=s.get_token(index).ok_or_else(||CapabilityError::message("missing ASR token"))?;if token.token_id()>=context.token_eot(){continue;}let data=token.token_data();let bytes=token.to_bytes().map_err(CapabilityError::new)?.to_vec();raw_tokens.push(json!({"id":data.id,"bytes":bytes,"probability":data.p,"t0_10ms":data.t0,"t1_10ms":data.t1}));tokens.push(crate::word_timing::TokenTiming{bytes,start_ms:data.t0.saturating_mul(10),end_ms:data.t1.saturating_mul(10)});}
       evidence["word_timing_version"]=json!(1);
       evidence["words"]=json!(crate::word_timing::words(&text,&tokens,req.start_ms+consumed,actual_ms,track.meeting_offset_ms()));
       evidence["raw_token_timing"]=json!(raw_tokens);
      }
      decoded_segments.push(DecodedSegment{text,start:local_start,end:local_end,evidence});
     }
     decoded_segments
      }
     };
     for DecodedSegment{text,start:local_start,end:local_end,evidence} in decoded_segments {
      let ordinal=segments.len();
      raw.push(json!({"text":text,"evidence":evidence}));
      // Low-energy recognition stays inspectable; it is never silently turned into a named speaker.
      segments.push(TranscriptSegment{id:stable_id("segment",&format!("{}:{ordinal}",run.id)),recording_id:run.recording_id.clone(),run_id:run.id.clone(),track_id:Some(track.id.clone()),ordinal,start_ms:track.meeting_offset_ms().map(|o|o+local_start),end_ms:track.meeting_offset_ms().map(|o|o+local_end.max(local_start)),text,speaker_claim:None,evidence});
     }
     if let Some(c)=cached.as_mut().and_then(|slot|slot.as_mut()){c.last_used=Instant::now();}
     let completed=(consumed+actual_ms).min(duration);
     if control.retains_work(){crate::whisper_resume::retain_chunk(&models.root,crate::whisper_resume::ChunkEvidence{request:&req,track:&track,run:&run,source:&source,model_key:&key,index:chunks,start_ms:req.start_ms+consumed,completed_ms:completed,decoded_ms:actual_ms,segments:&segments[first_segment..],raw:&raw[first_raw..]})?;}
     chunks+=1;control.publish(ProcessingStage::Transcribing,completed,Some(duration),chunks,None);
     consumed+=length;if actual_ms<length-100{break;}
    }
    // No inference follows; dictation need not wait for the source check.
    let temporary_context=temporary.take().is_some();
    drop(turn);
    if crate::whisper_resume::identify_source(&track,&control)?!=source{return Err(CapabilityError::message("source content changed during transcription; refusing publication"));}
    order_segments(&mut segments);let wall=started.elapsed().as_secs_f64();
    Ok(EngineOutput{segments,intervals:vec![],raw:json!(raw),metrics:json!({"wall_seconds":wall,"model_wait_seconds":model_wait_seconds,"inference_seconds":inference_seconds,"model_load_seconds":load_seconds,"decode_seconds":decode_seconds,"audio_seconds":audio_seconds,"real_time_factor":wall/audio_seconds,"process_lifetime_peak_rss_bytes":peak_rss_bytes(),"model_context_reused":reused,"temporary_model_context":temporary_context,"asr_idle_evictions":cache.asr_idle_evictions.load(std::sync::atomic::Ordering::Relaxed),"whisper_idle_evictions":cache.whisper_idle_evictions.load(std::sync::atomic::Ordering::Relaxed),"cache_idle_seconds":cache.idle_limit(&key).map(|limit|limit.as_secs()),"runtime_configuration":if parakeet{crate::parakeet::RUNTIME}else{"whisper-rs-0.16.0:context-cache-v1:no-context-60s"},"experimental_word_timestamps":req.word_timestamps,"word_timing_algorithm":if req.word_timestamps{Some(if parakeet{"parakeet-tdt-token-estimates-v1:no-interpolation"}else{"whisper-token-estimates-v1:whitespace-byte-grouping:no-interpolation"})}else{None},"chunk_ms":chunk_ms,"chunk_overlap_ms":0,"checkpoint_protocol":2,"source_sha256":source.sha256,"resume":resume_report,"inference_chunks":chunks-resumed_chunks,"inferred_audio_seconds":audio_seconds-resumed_audio_ms as f64/1000.,"threads":4,"timing_space":if track.meeting_offset_ms().is_some(){"meeting"}else{"untimed_with_track_local_evidence"}})})
   }else if req.model==SPEAKRS_ID || req.model=="speakrs-community-1-cpu"{
    control.publish(ProcessingStage::LoadingModel,0,Some(duration),0,None);
    let mut decode_seconds=0.;
    let (samples,(mut pipeline,load_seconds))=turn.decode_then_prepare(||models.cache_identity(&req.model),||{
     let decoding=Instant::now();let samples=runtime.block_on(async {tokio::select!{r=audio::decode(&track,req.start_ms,duration)=>r,_=control.cancelled()=>Err(CapabilityError::message("decoding cancelled"))}})?;decode_seconds=decoding.elapsed().as_secs_f64();Ok(samples)
    },||{
     let loading=Instant::now();let pipeline=speakrs::OwnedDiarizationPipeline::from_dir(&directory,if req.model==SPEAKRS_ID{speakrs::ExecutionMode::CoreMl}else{speakrs::ExecutionMode::Cpu}).map_err(CapabilityError::new)?;let load_seconds=loading.elapsed().as_secs_f64();
     control.publish(ProcessingStage::Diarizing,0,Some(duration),0,None);
     Ok((pipeline,load_seconds))
    })?;
    let audio_seconds=samples.len() as f64/16000.;control.check()?;
    let output=pipeline.run(&samples).map_err(CapabilityError::new)?;let mut intervals=vec![];
    for s in &output.segments{if let Some(offset)=track.meeting_offset_ms(){let start_ms=offset+req.start_ms+(s.start*1000.).round() as i64;let end_ms=offset+req.start_ms+(s.end*1000.).round() as i64;if end_ms>start_ms{intervals.push(SpeakerInterval{start_ms,end_ms,speaker:format!("{}:{}",track.id,s.speaker),track_id:Some(track.id.clone())});}}}
    intervals.sort_by(|a,b|a.start_ms.cmp(&b.start_ms).then(a.speaker.cmp(&b.speaker)));let wall=started.elapsed().as_secs_f64();
    Ok(EngineOutput{segments:vec![],intervals,raw:json!({"rttm_track_local":output.rttm(&track.id),"track_start_ms":req.start_ms,"embedding_shape":output.embeddings.0.shape(),"cluster_labels_scoped_to_run":true}),metrics:json!({"wall_seconds":wall,"model_load_seconds":load_seconds,"decode_seconds":decode_seconds,"audio_seconds":audio_seconds,"real_time_factor":wall/audio_seconds,"process_lifetime_peak_rss_bytes":peak_rss_bytes(),"overlap_preserved":true,"timing_space":if track.meeting_offset_ms().is_some(){"meeting"}else{"track_local_only_in_raw_rttm"},"configuration":format!("speakrs 0.7.0 {} 1s step",req.model)})})
   }else{Err(CapabilityError::message("unsupported speech engine"))}
  }).await.map_err(CapabilityError::new)?
    }
}
#[async_trait]
impl VoiceEmbeddings for LocalSpeech {
    async fn embed(&self, request: &EmbeddingRequest) -> Result<EmbeddingOutput, CapabilityError> {
        let model_id = request.model.clone();
        if !matches!(
            model_id.as_str(),
            SPEAKRS_ID | "speakrs-community-1-cpu" | REDIMNET2_B2
        ) {
            return Err(CapabilityError::message(
                "selected bundle does not provide voice embeddings",
            ));
        }
        let duration_ms = request
            .end_ms
            .checked_sub(request.start_ms)
            .filter(|length| request.start_ms >= 0 && (3000..=30_000).contains(length))
            .ok_or_else(|| CapabilityError::message("use a source clip lasting 3–30 seconds"))?;
        if !self.models.readiness(&model_id).await?.verified {
            return Err(CapabilityError::message(
                "install and verify the selected model before extracting voice embeddings",
            ));
        }
        SpeechCache::start_cleanup(&self.cache);
        let cache = self.cache.clone();
        let models = self.models.clone();
        let reservation = self.reservation.clone();
        let turn_control = ProcessingControl::with_priority(if request.yields_to_dictation {
            ModelPriority::Background
        } else {
            ModelPriority::Standalone
        });
        let track = request.track.clone();
        let start_ms = request.start_ms;
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let mut turn = ModelTurn::take(models.clone(), reservation, turn_control)?;
            let started = Instant::now();
            let identity = || models.cache_identity(&model_id);
            turn.yield_to_dictation(identity)?;
            let key = identity()?;
            let samples = runtime.block_on(audio::decode(&track, start_ms, duration_ms))?;
            if samples.len() < 48_000 {
                return Err(CapabilityError::message(
                    "decoded voice sample contains less than three seconds",
                ));
            }
            let rms = (samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>()
                / samples.len() as f64)
                .sqrt();
            if !rms.is_finite() || rms < 0.0003 {
                return Err(CapabilityError::message(
                    "sample has insufficient acoustic energy for voice embedding",
                ));
            }
            let mut reused = None;
            let mut context = || {
                if identity()? != key {
                    return Err(CapabilityError::message(
                        "model changed during speaker embedding; refusing to mix results",
                    ));
                }
                let mut cached = cache
                    .embedding
                    .lock()
                    .map_err(|_| CapabilityError::message("embedding cache lock failed"))?;
                let hit = cached.as_ref().is_some_and(|c| c.key == key);
                if !hit {
                    *cached = None;
                    let directory = models.directory(&model_id)?;
                    let model = if model_id == REDIMNET2_B2 {
                        EmbeddingContext::RedimNet(crate::redimnet::RedimNet::load(
                            &directory.join(REDIMNET2_GRAPH),
                        )?)
                    } else {
                        EmbeddingContext::Wespeaker(
                            speakrs::inference::EmbeddingModel::with_mode(
                                directory.join("wespeaker-voxceleb-resnet34.onnx"),
                                if model_id == SPEAKRS_ID {
                                    speakrs::ExecutionMode::CoreMl
                                } else {
                                    speakrs::ExecutionMode::Cpu
                                },
                            )
                            .map_err(CapabilityError::new)?,
                        )
                    };
                    *cached = Some(Cached {
                        key: key.clone(),
                        model,
                        last_used: Instant::now(),
                    });
                }
                reused.get_or_insert(hit);
                Ok(cached)
            };

            let (name, revision, vector, windows, padding_masked) = if model_id == REDIMNET2_B2 {
                let mut slot = turn.prepare(identity, &mut context)?;
                let Some(Cached {
                    model: EmbeddingContext::RedimNet(model),
                    last_used,
                    ..
                }) = slot.as_mut()
                else {
                    return Err(CapabilityError::message("ReDimNet2 context unavailable"));
                };
                let vector = normalize_vector(model.embed(&samples)?, crate::redimnet::DIMENSIONS)?;
                *last_used = Instant::now();
                let (name, revision) = output_identity(&model_id, REDIMNET2_REV)?;
                (name, revision, vector, 1, false)
            } else {
                let vectors = embed_windows(
                    &mut turn,
                    &samples,
                    identity,
                    &mut context,
                    |cached, chunk, mask| {
                        let Some(Cached {
                            model: EmbeddingContext::Wespeaker(model),
                            last_used,
                            ..
                        }) = cached.as_mut()
                        else {
                            return Err(CapabilityError::message("WeSpeaker context unavailable"));
                        };
                        let vector = model
                            .embed_masked(chunk, mask, None)
                            .map_err(CapabilityError::new)?
                            .to_vec();
                        *last_used = Instant::now();
                        Ok(vector)
                    },
                )?;
                let mut vector = vec![0f32; 256];
                for window in &vectors {
                    for (sum, value) in vector.iter_mut().zip(window) {
                        *sum += value;
                    }
                }
                let (name, revision) = output_identity(&model_id, SPEAKRS_REV)?;
                (
                    name,
                    revision,
                    normalize_vector(vector, 256)?,
                    vectors.len(),
                    true,
                )
            };
            Ok(EmbeddingOutput {
                model: name.into(),
                revision,
                vector,
                metrics: json!({
                    "wall_seconds":started.elapsed().as_secs_f64(),
                    "rms":rms,
                    "requires_clean_nonoverlapping_sample":true,
                    "embedding_windows":windows,
                    "model_context_reused":reused.unwrap_or(false),
                    "cache_idle_seconds":60,
                    "padding_masked":padding_masked
                }),
            })
        })
        .await
        .map_err(CapabilityError::new)?
    }
}

fn output_identity(
    model_id: &str,
    catalog_revision: &str,
) -> Result<(&'static str, String), CapabilityError> {
    jesinia_domain::recognition::embedding_identity(model_id, catalog_revision)
        .ok_or_else(|| CapabilityError::message("voice model has no embedding identity"))
}

/// One normalized vector per usable ten-second window. The upstream single-window
/// embed method pads to ten seconds but weights the whole padded window, so padding
/// is masked, and windows are pooled so a longer enrollment is not cut short.
/// Dictation goes before every call, not only the first.
fn embed_windows<R>(
    turn: &mut ModelTurn,
    samples: &[f32],
    identity: impl Fn() -> Result<String, CapabilityError>,
    mut ready: impl FnMut() -> Result<R, CapabilityError>,
    mut embed: impl FnMut(&mut R, &[f32], &[f32]) -> Result<Vec<f32>, CapabilityError>,
) -> Result<Vec<Vec<f32>>, CapabilityError> {
    let mut vectors = Vec::new();
    for chunk in samples.chunks(160_000) {
        if chunk.len() < 48_000 {
            continue;
        }
        let mask = valid_embedding_mask(chunk.len());
        let mut model = turn.prepare(&identity, &mut ready)?;
        vectors.push(normalize_vector(embed(&mut model, chunk, &mask)?, 256)?);
    }
    Ok(vectors)
}
fn valid_embedding_mask(samples: usize) -> Vec<f32> {
    (0..589)
        .map(|i| {
            if (i as f64 + 0.5) / 589.0 < samples.min(160_000) as f64 / 160_000.0 {
                1.0
            } else {
                0.0
            }
        })
        .collect()
}
fn normalize_vector(mut vector: Vec<f32>, dimensions: usize) -> Result<Vec<f32>, CapabilityError> {
    let norm = vector
        .iter()
        .map(|v| (*v as f64).powi(2))
        .sum::<f64>()
        .sqrt();
    if vector.len() != dimensions || !norm.is_finite() || norm <= 0.0 {
        return Err(CapabilityError::message("invalid speaker embedding"));
    }
    for v in &mut vector {
        *v = (*v as f64 / norm) as f32;
    }
    Ok(vector)
}
#[cfg(test)]
mod context_tests {
    use super::*;
    use std::{cell::Cell, sync::Mutex};

    #[test]
    fn a_different_meeting_model_never_replaces_the_dictation_context() {
        let shared = Mutex::new(Some(Cached {
            key: "dictation".to_owned(),
            model: (),
            last_used: Instant::now(),
        }));
        let loads = Cell::new(0);
        let load = || {
            loads.set(loads.get() + 1);
            Ok(())
        };
        let held = |shared: &Mutex<Option<Cached<()>>>| {
            shared.lock().unwrap().as_ref().unwrap().key.clone()
        };
        let mut temporary = None;
        for reused in [false, true] {
            let (guard, hit) = context_in(&shared, &mut temporary, false, "meeting", load).unwrap();
            assert!(guard.is_none());
            assert_eq!(hit, reused);
        }
        assert_eq!((loads.get(), held(&shared).as_str()), (1, "dictation"));
        // Failure and success alike leave the shared context in place.
        let mut failed = None;
        assert!(
            context_in(&shared, &mut failed, false, "other", || {
                Err::<(), _>(CapabilityError::message("load failed"))
            })
            .is_err()
        );
        assert_eq!(held(&shared), "dictation");
        // Dictation now selects the meeting's weights: share them, keep one copy.
        let (guard, hit) = context_in(&shared, &mut temporary, true, "meeting", load).unwrap();
        assert!(guard.is_some() && !hit && temporary.is_none());
        drop(guard);
        let (_, hit) = context_in(&shared, &mut temporary, true, "meeting", load).unwrap();
        assert!(hit);
        assert_eq!(loads.get(), 2);
    }
}
#[cfg(test)]
mod embedding_tests {
    use super::*;
    #[test]
    fn short_audio_does_not_weight_padded_silence() {
        let short = valid_embedding_mask(48_000);
        assert_eq!(short.len(), 589);
        assert!((short.iter().sum::<f32>() - 176.7).abs() < 1.0);
        assert!(short[177..].iter().all(|v| *v == 0.0));
        assert!(valid_embedding_mask(160_000).iter().all(|v| *v == 1.0));
    }

    /// Model calls are stubbed; the lease, claim file and window loop are real.
    #[test]
    fn dictation_goes_before_the_next_window_whenever_it_claims() {
        use crate::priority::select_reservation;
        use jesinia_application::reservation::ReservationGuard;
        use std::sync::Mutex;
        // Claimed while the model is prepared for window 1, or while window 0 is inferring.
        for during_preparation in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let models = Arc::new(ModelFiles::new(temp.path().join("models")));
            let reservation = select_reservation(None, None, false, temp.path()).unwrap();
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let log = Arc::new(Mutex::new(vec![]));
            let cache = Mutex::new(());
            let dictation = Mutex::new(None);
            let claim = || {
                let claim: Box<dyn ReservationGuard> =
                    runtime.block_on(reservation.reserve()).unwrap();
                let (models, log) = (models.clone(), log.clone());
                *dictation.lock().unwrap() = Some(std::thread::spawn(move || {
                    let _claim = claim;
                    let _lease = loop {
                        match models.acquire() {
                            Ok(lease) => break lease,
                            Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                        }
                    };
                    log.lock().unwrap().push("dictation");
                }));
            };
            let background = ProcessingControl::with_priority(ModelPriority::Background);
            let mut turn =
                ModelTurn::take(models.clone(), reservation.clone(), background).unwrap();
            let (mut prepared, mut calls) = (0, 0);
            embed_windows(
                &mut turn,
                &vec![0.5; 320_000],
                || Ok("same".into()),
                || {
                    // A guard still held across the yield would fail here.
                    let guard = cache.try_lock().expect("cache guard kept");
                    prepared += 1;
                    if during_preparation && prepared == 2 {
                        claim();
                    }
                    Ok(guard)
                },
                |_, _, _| {
                    log.lock().unwrap().push("window");
                    calls += 1;
                    if !during_preparation && calls == 1 {
                        claim();
                    }
                    Ok(vec![1.0; 256])
                },
            )
            .unwrap();
            // Releases the lease, so a missing yield fails the assertion instead of hanging.
            drop(turn);
            dictation.into_inner().unwrap().unwrap().join().unwrap();
            assert_eq!(*log.lock().unwrap(), ["window", "dictation", "window"]);
        }
    }
}
