use jni::EnvUnowned;
use jni::objects::{JObject, JString};
use jni::sys::{jboolean, jint, jlong, jstring};
use serde::Deserialize;
use serde_json::{Value, json};
use stream_ranking::{RankInput, RankingMode, startup, subtitle_repair};

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request {
    Rank {
        inputs: Vec<RankInput>,
        children: bool,
        movie: bool,
    },
    Order {
        qualities: Vec<Option<String>>,
        requested: Option<String>,
    },
    QualityLevels,
    ColdFallbacks { candidates: Vec<ColdCandidate> },
    StartupConfig,
    AssessAttempt { reason: String, observed_zero: bool, useful_payload: bool },
    StripSubtitlePromotions { text: String },
    SubtitleReferenceLookup { media_id: String },
    SubtitleReferenceUrls { media_id: String, body: String },
    RepairSubtitles { text: String, references: Vec<String> },
}

#[derive(Deserialize)]
struct ColdCandidate {
    provider: String,
    seeders: Option<u32>,
}

fn evaluate(request: Request) -> Value {
    match request {
        Request::AssessAttempt { reason, observed_zero, useful_payload } => {
            let evidence = if useful_payload { startup::TransferEvidence::Payload }
                else if observed_zero { startup::TransferEvidence::Empty }
                else { startup::TransferEvidence::Unknown };
            let result = startup::assess_attempt(&reason, evidence);
            json!({"category":result.category, "penalty":result.penalty, "cooldown_ms":result.cooldown_ms})
        }
        Request::Rank { inputs, children, movie } => {
            let inputs = inputs.into_iter().filter(|input| {
                !movie || stream_ranking::movie_autoplay_exclusion(
                    false, &input.name, &input.description
                ).is_none()
            });
            let mut streams = stream_ranking::rank_streams(inputs, RankingMode::Smart, false);
            if children {
                stream_ranking::prefer_children_audio(&mut streams);
            }
            let items: Vec<_> = streams.into_iter().map(|stream| {
                let seeders = stream.input.seeders
                    .or_else(|| stream_ranking::parse_seeders_from_text(&stream.input.description))
                    .or_else(|| stream_ranking::parse_seeders_from_text(&stream.input.name));
                json!({
                    "index": stream.input.original_index,
                    "score": stream.score,
                    "quality": stream_ranking::quality_tab(stream.parsed.quality_height),
                    "seeders": seeders,
                    "reasons": stream.reasons.into_iter().map(|reason| reason.label).collect::<Vec<_>>()
                })
            }).collect();
            json!(items)
        }
        Request::Order { qualities, requested } => {
            let qualities: Vec<_> = qualities.iter().map(|value| value.as_deref().unwrap_or("Auto")).collect();
            let requested = requested.as_deref().unwrap_or(stream_ranking::polish_versions::AUTO);
            let auto_quality = stream_ranking::preferred_quality_tab(&qualities);
            let mut order: Vec<_> = qualities.iter().enumerate().filter_map(|(index, quality)| {
                stream_ranking::initial_quality_priority(requested, quality, auto_quality)
                    .map(|priority| (index, priority))
            }).collect();
            order.sort_by_key(|&(_, priority)| priority);
            json!(order.into_iter().map(|(index, _)| index).collect::<Vec<_>>())
        }
        Request::QualityLevels => json!(stream_ranking::KNOWN_QUALITY_TABS),
        Request::ColdFallbacks { candidates } => {
            let mut remaining: Vec<_> = (1..candidates.len()).collect();
            let mut order = Vec::with_capacity(candidates.len());
            if !candidates.is_empty() {
                order.push(0);
            }
            while let Some(&last) = order.last().filter(|_| !remaining.is_empty()) {
                let next = stream_ranking::torrent_selection::cold_fallback_index(
                    &candidates[last].provider,
                    remaining.iter().map(|&index| {
                        let candidate = &candidates[index];
                        (candidate.provider.as_str(), candidate.seeders)
                    }),
                ).unwrap_or(0);
                order.push(remaining.remove(next));
            }
            json!(order)
        }
        Request::StartupConfig => json!({
            "version": startup::POLICY_VERSION,
            "source_limit_ms": startup::FAST_ATTEMPT_MS,
            "early_switch_ms": startup::FAST_EARLY_SWITCH_MS,
            "adaptive_preview_limit": startup::ADAPTIVE_PREVIEW_LIMIT,
            "confirmed_handoff_earliest_ms": startup::CONFIRMED_HANDOFF_EARLIEST_MS,
            "confirmed_handoff_rounds": startup::CONFIRMED_HANDOFF_ROUNDS,
            "stall_ms": startup::FAST_STALL_MS,
            "preview_max_age_ms": startup::PREVIEW_MAX_AGE_MS,
            "handoff_preview_max_age_ms": startup::HANDOFF_PREVIEW_MAX_AGE_MS,
            "progress_bytes": startup::PAYLOAD_PROGRESS_BYTES,
            "progress_buffer_ms": startup::BUFFER_PROGRESS_MS,
            "quality_profiles": (["1080p", "1440p", "4K", "2160p", "8K", "4320p"].into_iter()
                .map(|quality| {
                    let profile = startup::fast_startup(quality);
                    (quality.to_owned(), json!({"source_limit_ms":profile.no_progress_ms,
                        "early_switch_ms":profile.early_switch_ms,"stall_ms":profile.stall_ms,
                        "progress_limit_ms":profile.progress_limit_ms,
                        "confirm_at_zero_payload":profile.confirm_at_zero_payload}))
                }).collect::<serde_json::Map<String, serde_json::Value>>())
        }),
        Request::StripSubtitlePromotions { text } =>
            json!(stream_ranking::subtitle_promotions::strip_leading_promotions(&text)),
        Request::SubtitleReferenceLookup { media_id } => json!(subtitle_repair::reference_lookup(&media_id)),
        Request::SubtitleReferenceUrls { media_id, body } => {
            let urls = serde_json::from_str::<subtitle_repair::ReferenceBundle>(&body)
                .map(|bundle| bundle.urls(&media_id)).unwrap_or_default();
            json!(urls)
        }
        Request::RepairSubtitles { text, references } => json!(subtitle_repair::repair(&text, &references)),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pajdflix_phone_SharedSourcePolicy_evaluateNative(
    mut env: EnvUnowned,
    _object: JObject,
    request: JString,
) -> jstring {
    env.with_env(|env| -> jni::errors::Result<jstring> {
        let request = request.try_to_string(env)?;
        let result = match serde_json::from_str(&request) {
            Ok(request) => evaluate(request),
            Err(error) => {
                env.throw_new(
                    jni::jni_str!("java/lang/IllegalArgumentException"),
                    jni::strings::JNIString::from(error.to_string()),
                )?;
                return Ok(std::ptr::null_mut());
            }
        };
        Ok(env.new_string(result.to_string())?.into_raw())
    }).resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_pajdflix_phone_SharedSourcePolicy_fastStartDecisionNative(
    mut env: EnvUnowned,
    _object: JObject,
    elapsed_ms: jlong,
    recent_progress: jboolean,
    stalled_range: jboolean,
    verified_alternative: jboolean,
    quality: JString,
    first_payload_ms: jlong,
) -> jint {
    env.with_env(|env| -> jni::errors::Result<jint> {
        let quality = quality.try_to_string(env)?;
        Ok(match startup::fast_startup(&quality).decision_with_payload(
            elapsed_ms.max(0) as u64, recent_progress, stalled_range, verified_alternative,
            u64::try_from(first_payload_ms).ok(),
        ) {
            Some("no_download_progress") => 1,
            Some("video_start_timeout") => 2,
            _ => 0,
        })
    }).resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interstellar_queue_tries_the_working_release_as_second() {
        let mut candidates: Vec<_> = (0..6).map(|_| ColdCandidate {
            provider: "comet".to_owned(),
            seeders: None,
        }).collect();
        for seeders in [2, 18] {
            candidates.push(ColdCandidate {
                provider: "torrentio".to_owned(),
                seeders: Some(seeders),
            });
        }
        assert_eq!(
            evaluate(Request::ColdFallbacks { candidates }),
            json!([0, 7, 1, 6, 2, 3, 4, 5])
        );
    }
}
