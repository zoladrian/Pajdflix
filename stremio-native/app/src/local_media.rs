use stream_server::startup_ranges::{HTTP_CAPTURE_QUERY, PlaybackHttpCapture};

pub(crate) fn tag_startup_http(url: String, hash: Option<&str>) -> (String, Option<PlaybackHttpCapture>) {
    let Some(hash) = hash else { return (url, None); };
    let Ok(mut parsed) = url::Url::parse(&url) else { return (url, None); };
    let is_local = stream_server::GLOBAL_STATE.read().ok()
        .and_then(|state| state.as_ref().and_then(|server| url::Url::parse(&server.base_url).ok()))
        .is_some_and(|base| base.origin() == parsed.origin());
    let path_matches = parsed.path_segments().is_some_and(|mut segments| {
        let Some(first) = segments.next() else { return false; };
        let media_hash = if first == "stream" { segments.next() } else { Some(first) };
        media_hash.is_some_and(|value| value.eq_ignore_ascii_case(hash))
            && segments.next().is_some() && segments.next().is_none()
    });
    if !is_local || !path_matches {
        return (url, None);
    }

    let capture = PlaybackHttpCapture::new(hash.to_owned());
    parsed.query_pairs_mut().append_pair(HTTP_CAPTURE_QUERY, &capture.id().to_string());
    (parsed.into(), Some(capture))
}

/// Signs one local stream-server URL for mpv or another HTTP reader.
/// Remote, file and magnet inputs are returned unchanged.
pub(crate) fn media_url_for_player(url: String) -> String {
    match stream_server::security::authorize_local_media_url(&url) {
        Ok(signed) => signed,
        Err(error) => {
            if let Some(capture_id) = url::Url::parse(&url).ok().and_then(|url| {
                url.query_pairs().find(|(key, _)| key == HTTP_CAPTURE_QUERY)
                    .and_then(|(_, value)| value.parse::<u64>().ok())
            }) {
                tracing::warn!(event = "playback_http_sign_failed", capture_id, "could not authorize playback URL");
            }
            tracing::debug!(%error, "playback URL left unchanged");
            url
        }
    }
}
