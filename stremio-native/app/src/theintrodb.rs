use std::{sync::OnceLock, time::Duration};

use anyhow::Context;

#[derive(Clone, Debug, PartialEq)]
pub struct TidbSegment {
    pub segment_type: String,
    pub start_secs: f64,
    pub end_secs: f64,
}

#[derive(serde::Deserialize)]
struct TidbResponseSegment {
    start_ms: Option<f64>,
    end_ms: Option<f64>,
}

#[derive(serde::Deserialize)]
struct TidbResponse {
    intro: Option<Vec<TidbResponseSegment>>,
    recap: Option<Vec<TidbResponseSegment>>,
    credits: Option<Vec<TidbResponseSegment>>,
    preview: Option<Vec<TidbResponseSegment>>,
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "could not configure TheIntroDB HTTP client; using defaults");
                reqwest::Client::new()
            })
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the TheIntroDB query parameters one-to-one; a request struct would be built and destructured at a single call site"
)]
pub fn fetch_segments(
    runtime_handle: &tokio::runtime::Handle,
    api_key: String,
    media_id: String,
    season: Option<u32>,
    episode: Option<u32>,
    duration_secs: i64,
    on_complete: impl FnOnce(Vec<TidbSegment>) + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    runtime_handle.spawn(async move {
        let segments = request_segments(&api_key, &media_id, season, episode, duration_secs)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "TheIntroDB request failed");
                Vec::new()
            });
        on_complete(segments);
    })
}

#[derive(Debug, PartialEq, Eq)]
struct MediaIdentity {
    parameter: &'static str,
    value: String,
    season: Option<u32>,
    episode: Option<u32>,
}

fn media_identity(
    media_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
) -> Option<MediaIdentity> {
    let (parameter, value, embedded_season, embedded_episode) = external_id(media_id.trim())?;
    let (season, episode) = match (season, episode) {
        (Some(season), Some(episode)) => (Some(season), Some(episode)),
        _ => (embedded_season, embedded_episode),
    };
    Some(MediaIdentity {
        parameter,
        value,
        season,
        episode,
    })
}

fn external_id(media_id: &str) -> Option<(&'static str, String, Option<u32>, Option<u32>)> {
    if let Some(rest) = media_id.strip_prefix("tt") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !(7..=8).contains(&digits.len()) {
            return None;
        }
        let (season, episode) = trailing_season_episode(&rest[digits.len()..])?;
        return Some(("imdb_id", format!("tt{digits}"), season, episode));
    }
    for (prefix, parameter) in [("tvdb:", "tvdb_id"), ("tmdb:", "tmdb_id")] {
        if let Some(rest) = media_id.strip_prefix(prefix) {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.is_empty() {
                return None;
            }
            let (season, episode) = trailing_season_episode(&rest[digits.len()..])?;
            return Some((parameter, digits, season, episode));
        }
    }
    None
}

fn trailing_season_episode(suffix: &str) -> Option<(Option<u32>, Option<u32>)> {
    if suffix.is_empty() {
        return Some((None, None));
    }
    let mut parts = suffix.strip_prefix(':')?.split(':');
    let season = parts.next()?.parse().ok()?;
    let episode = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((Some(season), Some(episode)))
}

fn media_url(
    identity: &MediaIdentity,
    duration_secs: i64,
) -> anyhow::Result<url::Url> {
    let mut url = url::Url::parse("https://api.theintrodb.org/v4/media")
        .context("invalid TheIntroDB endpoint")?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair(identity.parameter, &identity.value);
        if let (Some(season), Some(episode)) = (identity.season, identity.episode) {
            query.append_pair("season", &season.to_string());
            query.append_pair("episode", &episode.to_string());
        }
        if duration_secs > 0 {
            query.append_pair(
                "duration_ms",
                &duration_secs.saturating_mul(1_000).to_string(),
            );
        }
    }
    Ok(url)
}

async fn request_segments(
    api_key: &str,
    media_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
    duration_secs: i64,
) -> anyhow::Result<Vec<TidbSegment>> {
    let Some(identity) = media_identity(media_id, season, episode) else {
        tracing::info!(media_id, "TheIntroDB skipped a title without an IMDb, TMDB, or TVDB id");
        return Ok(Vec::new());
    };
    let url = media_url(&identity, duration_secs)?;

    tracing::info!(%url, "fetching TheIntroDB segments");
    let mut request = client().get(url).header("Accept", "application/json").header(
        "User-Agent",
        "Pajdflix TheIntroDB Client",
    );
    let api_key = api_key.trim();
    if !api_key.is_empty() {
        request = request.bearer_auth(api_key);
    }
    let response = request
        .send()
        .await
        .context("could not reach TheIntroDB")?;
    let status = response.status();
    let body = response
        .text()
        .await
        .context("could not read TheIntroDB response")?;
    if !status.is_success() {
        let detail: String = body.chars().take(180).collect();
        anyhow::bail!("TheIntroDB returned {status}: {detail}");
    }
    let response = serde_json::from_str::<TidbResponse>(&body)
        .context("could not decode TheIntroDB response")?;

    let mut segments = Vec::new();
    append_segments(&mut segments, response.intro, "intro", duration_secs);
    append_segments(&mut segments, response.recap, "recap", duration_secs);
    append_segments(&mut segments, response.credits, "credits", duration_secs);
    append_segments(&mut segments, response.preview, "preview", duration_secs);
    tracing::info!(count = segments.len(), "loaded TheIntroDB segments");
    Ok(segments)
}

fn append_segments(
    segments: &mut Vec<TidbSegment>,
    source: Option<Vec<TidbResponseSegment>>,
    segment_type: &str,
    duration_secs: i64,
) {
    let Some(source) = source else {
        return;
    };
    segments.extend(source.into_iter().map(|segment| {
        TidbSegment {
            segment_type: segment_type.to_owned(),
            start_secs: segment.start_ms.unwrap_or_default() / 1_000.0,
            end_secs: segment
                .end_ms
                .map(|milliseconds| milliseconds / 1_000.0)
                .unwrap_or(duration_secs as f64),
        }
    }));
}

pub fn check_active_segment(current_time: f64, segments: &[TidbSegment]) -> Option<&TidbSegment> {
    segments
        .iter()
        .find(|segment| current_time >= segment.start_secs && current_time < segment.end_secs)
}

#[cfg(test)]
mod tests {
    use super::{MediaIdentity, TidbSegment, check_active_segment, media_identity, media_url};

    #[test]
    fn movie_lookup_uses_v4_and_the_imdb_id() {
        let identity = media_identity("tt0133093", None, None).expect("imdb id");
        let url = media_url(&identity, 7_200).expect("url");
        assert_eq!(url.path(), "/v4/media");
        assert_eq!(
            url.query(),
            Some("imdb_id=tt0133093&duration_ms=7200000")
        );
    }

    #[test]
    fn episode_lookup_sends_season_and_episode_together() {
        let identity = media_identity("tt0944947", Some(1), Some(1)).expect("series id");
        let url = media_url(&identity, 3_600).expect("url");
        assert_eq!(
            url.query(),
            Some("imdb_id=tt0944947&season=1&episode=1&duration_ms=3600000")
        );
    }

    #[test]
    fn embedded_episode_id_is_split_and_tvdb_is_preferred_shape() {
        let episode = media_identity("tt0944947:2:3", None, None).expect("embedded episode");
        assert_eq!(
            (episode.parameter, episode.value.as_str(), episode.season, episode.episode),
            ("imdb_id", "tt0944947", Some(2), Some(3))
        );
        let tvdb = media_identity("tvdb:71663", Some(1), Some(1)).expect("tvdb");
        assert_eq!(tvdb.parameter, "tvdb_id");
        assert_eq!(tvdb.value, "71663");
        assert!(media_identity("kitsu:123", None, None).is_none());
    }

    #[test]
    fn player_season_overrides_the_suffix() {
        let identity = media_identity("tmdb:1399:1:1", Some(4), Some(2)).expect("tmdb");
        assert_eq!(
            identity,
            MediaIdentity {
                parameter: "tmdb_id",
                value: "1399".to_owned(),
                season: Some(4),
                episode: Some(2),
            }
        );
    }

    #[test]
    fn active_segment_uses_inclusive_start_and_exclusive_end() {
        let segments = [TidbSegment {
            segment_type: "intro".to_owned(),
            start_secs: 10.0,
            end_secs: 20.0,
        }];

        assert_eq!(
            check_active_segment(10.0, &segments).map(|segment| segment.segment_type.as_str()),
            Some("intro")
        );
        assert!(check_active_segment(20.0, &segments).is_none());
    }
}
