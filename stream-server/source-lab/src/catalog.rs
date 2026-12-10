use std::{collections::HashMap, time::Duration};

use anyhow::{Context, Result, ensure};
use enginefs::source_preview::Candidate;
use serde::{Deserialize, Serialize};
use stream_ranking::{RankInput, RankingMode, polish_versions::Version};

#[derive(Deserialize)]
pub struct Suite {
    #[serde(default)]
    pub addons: Vec<Addon>,
    pub cases: Vec<Case>,
}

#[derive(Deserialize)]
pub struct Addon {
    pub name: String,
    pub base: String,
}

#[derive(Deserialize)]
pub struct Case {
    pub id: String,
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub quality: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub episode_air_date: Option<u32>,
    #[serde(default)]
    pub absolute_episode: Option<u16>,
    #[serde(default)]
    pub series_names: Vec<String>,
    #[serde(default)]
    pub streams: Option<Vec<AddonStream>>,
}

impl Case {
    pub fn validate(&self) -> Result<()> {
        let fields: Vec<_> = self.id.split(':').collect();
        let id = fields[0].strip_prefix("tt").unwrap_or_default();
        let valid = id.len() >= 7 && id.bytes().all(|byte| byte.is_ascii_digit());
        let shape = match self.kind.as_str() {
            "movie" => fields.len() == 1,
            "series" => {
                fields.len() == 3 && fields[1..].iter().all(|part| part.parse::<u32>().is_ok())
            }
            _ => false,
        };
        ensure!(
            valid && shape,
            "Niepoprawny identyfikator filmu lub odcinka"
        );
        ensure!(
            self.version
                .as_deref()
                .is_none_or(|v| Version::from_label(v).is_some()),
            "Obsługiwane wersje to Napisy, Lektor i Dubbing"
        );
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddonStream {
    pub info_hash: Option<String>,
    pub file_idx: Option<i64>,
    #[serde(default)]
    pub sources: Vec<String>,
    pub name: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub provider: Option<String>,
    pub seeders: Option<u32>,
    #[serde(alias = "size_bytes")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behavior_hints: Option<BehaviorHints>,
}

#[derive(Deserialize, Serialize)]
pub struct BehaviorHints {
    pub filename: Option<String>,
}

#[derive(Deserialize)]
struct AddonResponse {
    streams: Vec<serde_json::Value>,
}

#[derive(Clone)]
pub struct RankedCandidate {
    pub source: Candidate,
    pub provider: String,
    pub quality: &'static str,
    pub seeders: Option<u32>,
    pub size: Option<u64>,
    pub score: i32,
}

pub struct Discovery {
    pub streams: Vec<AddonStream>,
    pub failed_addons: usize,
}

pub async fn discover(client: &reqwest::Client, addons: &[Addon], case: &mut Case) -> Discovery {
    if let Some(streams) = case.streams.take() {
        return Discovery {
            streams,
            failed_addons: 0,
        };
    }
    let mut discovery = Discovery {
        streams: Vec::new(),
        failed_addons: 0,
    };
    for result in
        futures::future::join_all(addons.iter().map(|addon| fetch(client, addon, case))).await
    {
        match result {
            Ok(streams) => discovery.streams.extend(streams),
            Err(()) => discovery.failed_addons += 1,
        }
    }
    discovery
}

async fn fetch(
    client: &reqwest::Client,
    addon: &Addon,
    case: &Case,
) -> Result<Vec<AddonStream>, ()> {
    let mut url = reqwest::Url::parse(&addon.base).map_err(|_| ())?;
    {
        let mut segments = url.path_segments_mut().map_err(|_| ())?;
        segments
            .pop_if_empty()
            .extend(["stream", &case.kind, &format!("{}.json", case.id)]);
    }
    let timeout = if addon.name.eq_ignore_ascii_case("torrentio") {
        15
    } else {
        6
    };
    let response = client
        .get(url)
        .timeout(Duration::from_secs(timeout))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| ())?;
    let response: AddonResponse = response.json().await.map_err(|_| ())?;
    Ok(response
        .streams
        .into_iter()
        .filter_map(|stream| serde_json::from_value::<AddonStream>(stream).ok())
        .map(|mut stream| {
            stream.provider = Some(addon.name.clone());
            stream
        })
        .collect())
}

pub fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(4))
        .user_agent("Pajdflix-Source-Lab/0.1")
        .build()
        .context("Nie udało się przygotować klienta HTTP")
}

pub fn rank(streams: Vec<AddonStream>, case: &Case, mode: RankingMode) -> Vec<RankedCandidate> {
    let mut sources: HashMap<String, Candidate> = HashMap::new();
    let mut inputs = Vec::new();
    let version = case.version.as_deref().and_then(Version::from_label);
    for (original_index, stream) in streams.into_iter().enumerate() {
        let Some(hash) = stream
            .info_hash
            .map(|hash| hash.to_ascii_lowercase())
            .filter(|hash| hash.len() == 40 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        else {
            continue;
        };
        let file_index = stream
            .file_idx
            .and_then(|value| usize::try_from(value).ok());
        let filename = stream.behavior_hints.as_ref().and_then(|hints| hints.filename.as_deref());
        if case.kind == "series" && filename.is_some_and(|filename|
            stream_ranking::torrent_selection::mismatched_episode(&case.id, filename)
        ) {
            continue;
        }
        let id = format!(
            "{hash}:{}",
            file_index.map_or_else(|| "auto".to_owned(), |value| value.to_string())
        );
        let name = stream.name.unwrap_or_default();
        let description = stream.description.or(stream.title).unwrap_or_default();
        let versions = stream_ranking::polish_versions::classify(&name, &description);
        if version.is_some_and(|v| !versions.contains(&v))
            || case.kind == "movie" && (
                stream_ranking::movie_autoplay_exclusion(false, &name, &description).is_some()
                || stream_ranking::unresolved_movie_collection(
                    &name, &description, Some(&case.name), file_index.and(filename),
                )
            )
        {
            continue;
        }
        sources
            .entry(id.clone())
            .or_insert_with(|| Candidate {
                id: id.clone(),
                hash,
                file_index,
                trackers: Vec::new(),
                expected_episode: (case.kind == "series").then(|| case.id.clone()),
                episode_air_date: case.episode_air_date,
                absolute_episode: case.absolute_episode,
                expected_series_names: case.series_names.clone(),
            })
            .trackers
            .extend(stream.sources);
        inputs.push(RankInput {
            id,
            name,
            description,
            addon: stream.provider.unwrap_or_default(),
            original_index,
            size_bytes: stream.size_bytes,
            seeders: stream.seeders,
            debrid: None,
            http: false,
        });
    }
    stream_ranking::rank_streams(inputs, mode, false)
        .into_iter()
        .filter_map(|ranked| {
            let input = ranked.input;
            let quality = stream_ranking::quality_tab(ranked.parsed.quality_height);
            if case
                .quality
                .as_deref()
                .is_some_and(|value| value != "Automatycznie" && value != quality)
            {
                return None;
            }
            let mut source = sources.remove(&input.id)?;
            let mut seen = std::collections::HashSet::new();
            source
                .trackers
                .retain(|tracker| seen.insert(tracker.clone()));
            Some(RankedCandidate {
                source,
                provider: input.addon,
                quality,
                score: ranked.score,
                seeders: input
                    .seeders
                    .or_else(|| stream_ranking::parse_seeders_from_text(&input.description))
                    .or_else(|| stream_ranking::parse_seeders_from_text(&input.name)),
                size: input
                    .size_bytes
                    .or_else(|| stream_ranking::parse_size_bytes_from_text(&input.description))
                    .or_else(|| stream_ranking::parse_size_bytes_from_text(&input.name)),
            })
        })
        .collect()
}
