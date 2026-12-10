use serde::Deserialize;
use std::{path::Path, time::Duration};
use stream_ranking::playback_policy::{SubtitleRelease, SubtitleTarget, subtitle_release};
use url::Url;

const API: &str = "https://api.subdl.com";
const CDN: &str = "https://dl.subdl.com";
const MAX_SEARCH_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct SearchResponse {
    status: Option<bool>,
    #[serde(default)]
    subtitles: Vec<Subtitle>,
}

#[derive(Deserialize)]
struct Subtitle {
    #[serde(default)]
    release_name: String,
    #[serde(default, alias = "language")]
    lang: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    unpack_files: Vec<SubtitleFile>,
}

#[derive(Deserialize)]
struct SubtitleFile {
    #[serde(alias = "file_name", alias = "filename")]
    name: String,
    #[serde(alias = "download_url")]
    url: String,
}

pub(crate) enum Lookup {
    Found(SubtitleRelease, crate::subtitle_download::LocalSubtitle),
    Unavailable(&'static str),
}

pub(crate) async fn lookup(media_id: &str, filename: Option<&str>, directory: &Path) -> Lookup {
    let Some(target) = SubtitleTarget::parse(media_id) else {
        return Lookup::Unavailable("unsupported_id");
    };
    let Ok(key) = std::env::var("SUBDL_API_KEY") else {
        return Lookup::Unavailable("missing_key");
    };
    if key.trim().is_empty() {
        return Lookup::Unavailable("missing_key");
    }
    let Ok(client) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
    else {
        return Lookup::Unavailable("client_error");
    };
    let mut query = vec![
        ("imdb_id", target.imdb_id.to_owned()),
        ("languages", "pl".to_owned()),
        (
            "type",
            if target.episode.is_some() {
                "tv"
            } else {
                "movie"
            }
            .to_owned(),
        ),
    ];
    if let Some((season, episode)) = target.episode {
        query.extend([
            ("season", season.to_string()),
            ("episode", episode.to_string()),
        ]);
    }
    let mut response = match client
        .get(format!("{API}/api/v2/subtitles/search"))
        .query(&query)
        .bearer_auth(key.trim())
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => response,
        Ok(response) if matches!(response.status().as_u16(), 401 | 403) => {
            return Lookup::Unavailable("authorization");
        }
        Ok(response) if response.status().as_u16() == 429 => {
            return Lookup::Unavailable("rate_limit");
        }
        Ok(response) if response.status().as_u16() == 404 => {
            return Lookup::Unavailable("no_polish");
        }
        Ok(_) => return Lookup::Unavailable("provider_error"),
        Err(error) if error.is_timeout() => return Lookup::Unavailable("timeout"),
        Err(_) => return Lookup::Unavailable("network_error"),
    };
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if bytes.len().saturating_add(chunk.len()) <= MAX_SEARCH_BYTES => {
                bytes.extend_from_slice(&chunk);
            }
            Ok(Some(_)) => return Lookup::Unavailable("unexpected_response"),
            Ok(None) => break,
            Err(_) => return Lookup::Unavailable("provider_error"),
        }
    }
    let Ok(search) = serde_json::from_slice::<SearchResponse>(&bytes) else {
        return Lookup::Unavailable("unexpected_response");
    };
    if search.status == Some(false) {
        return Lookup::Unavailable("provider_error");
    }
    let mut candidates = Vec::new();
    for subtitle in search.subtitles {
        if crate::subtitle_policy::language_key(&subtitle.lang) != "pol" {
            continue;
        }
        if subtitle.unpack_files.is_empty() && target.episode.is_none() {
            // Without a single named file the archive cannot establish sync.
            candidates.push((SubtitleRelease::Manual, subtitle.url, subtitle.release_name));
        } else {
            for file in subtitle.unpack_files {
                if let Some(release) =
                    subtitle_release(&target, filename, &file.name, &subtitle.release_name)
                {
                    candidates.push((release, file.url, file.name));
                }
            }
        }
    }
    candidates.sort_by_key(|(release, _, _)| *release == SubtitleRelease::Manual);
    let mut attempted = 0;
    for (release, path, file) in candidates {
        let Some(url) = download_url(&path) else {
            continue;
        };
        attempted += 1;
        let mut request = client.get(url.clone());
        if url.host_str() == Some("api.subdl.com") {
            request = request.bearer_auth(key.trim());
        }
        if let Ok(response) = request.send().await
            && let Ok(local) = crate::subtitle_download::store_remote_response(
                response,
                crate::subtitle_download::subtitle_extension(&file),
                directory,
                &blake3::hash(url.as_str().as_bytes()).to_hex(),
            )
            .await
            && local.replacements == 0
        {
            return Lookup::Found(release, local);
        }
        if attempted >= 3 {
            break;
        }
    }
    Lookup::Unavailable(if attempted == 0 {
        "no_polish"
    } else {
        "download_failed"
    })
}

fn download_url(path: &str) -> Option<Url> {
    if path.is_empty() {
        return None;
    }
    let base = if path.starts_with("/api/v2/") {
        API
    } else {
        CDN
    };
    let url = Url::parse(base).ok()?.join(path).ok()?;
    (url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && match url.host_str() {
            Some("api.subdl.com") => url.path().starts_with("/api/v2/"),
            Some("dl.subdl.com") => true,
            _ => false,
        })
    .then_some(url)
}
