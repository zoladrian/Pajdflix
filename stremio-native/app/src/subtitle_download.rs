//! Fetch addon subtitles with the application's TLS stack before handing them
//! to libmpv, whose bundled FFmpeg may not share the Windows certificate store.
//!
//! Downloads are receive-only HTTP GETs. Bytes are normalized to UTF-8 (with BOM)
//! before being cached and passed to mpv as a local `file://` URL — nothing from
//! this path is POSTed or uploaded back to a provider.
use anyhow::{Context, Result, ensure};
use futures::StreamExt;
use std::{
    io::{Cursor, Read},
    path::Path,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use stream_ranking::subtitle_repair;

const MAX_BYTES: usize = 8 * 1024 * 1024;
const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static DOWNLOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
static TEMP_ID: AtomicU64 = AtomicU64::new(0);
const DAMAGED_CACHE_TTL: Duration = Duration::from_secs(900);

pub struct LocalSubtitle {
    pub url: String,
    pub replacements: usize,
}

fn client() -> &'static reqwest::Client {
    CLIENT.get_or_init(|| {
        let builder = reqwest::Client::builder().timeout(Duration::from_secs(20));
        #[cfg(windows)]
        let builder = builder.use_native_tls();
        builder.build().expect("subtitle HTTP client configuration")
    })
}

pub async fn repair_damaged(
    source: &str,
    media_id: Option<&str>,
    directory: &Path,
) -> Result<Option<LocalSubtitle>> {
    let path = local_path(source).context("damaged subtitle is not a local file")?;
    let extension = subtitle_extension(path.to_string_lossy().as_ref());
    if !matches!(extension, "srt" | "vtt") {
        return Ok(None);
    }
    let text = tokio::fs::read_to_string(&path).await?;
    let mut references = Vec::new();
    if let Some(media_id) = media_id {
        let _ = tokio::time::timeout(Duration::from_secs(12), async {
            let urls = match reference_urls(media_id).await {
                Ok(urls) => urls,
                Err(error) => {
                    tracing::debug!(%error, "Polish subtitle reference lookup failed");
                    return;
                }
            };
            let mut downloads = futures::stream::iter(urls)
                .map(|address| async move {
                    let file = local_source(&address, directory).await.ok()?;
                    if file.replacements != 0 {
                        return None;
                    }
                    tokio::fs::read_to_string(local_path(&file.url)?).await.ok()
                })
                .buffer_unordered(3);
            while let Some(reference) = downloads.next().await {
                references.extend(reference);
            }
        })
        .await;
    }
    let fixed =
        tokio::task::spawn_blocking(move || subtitle_repair::repair(&text, &references)).await?;
    tracing::info!(
        reference_fixes = fixed.reference_fixes,
        context_fixes = fixed.context_fixes,
        remaining = fixed.remaining,
        "Polish subtitle repair finished"
    );
    if fixed.reference_fixes + fixed.context_fixes == 0 {
        return Ok(None);
    }
    let key = blake3::hash(fixed.text.as_bytes()).to_hex();
    let path = directory.join(format!("repair-{key}.{extension}"));
    if !path.is_file()
        && let Err(error) = write_cache_file(&path, &key, fixed.text.as_bytes()).await
        && !path.is_file()
    {
        return Err(error);
    }
    Ok(Some(LocalSubtitle {
        url: file_url(&path)?,
        replacements: fixed.remaining,
    }))
}

fn local_path(source: &str) -> Option<std::path::PathBuf> {
    url::Url::parse(source).ok()?.to_file_path().ok()
}

async fn reference_urls(media_id: &str) -> Result<Vec<String>> {
    let Some(address) = subtitle_repair::reference_lookup(media_id) else {
        return Ok(Vec::new());
    };
    let mut response = client().get(address).send().await?.error_for_status()?;
    let mut payload = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            payload.len() + chunk.len() <= 512 * 1024,
            "subtitle reference list exceeds size limit"
        );
        payload.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice::<subtitle_repair::ReferenceBundle>(&payload)?.urls(media_id))
}

pub async fn local_source(remote: &str, directory: &Path) -> Result<LocalSubtitle> {
    let parsed = url::Url::parse(remote).context("invalid subtitle URL")?;
    match parsed.scheme() {
        "http" | "https" => download_remote(remote, &parsed, directory).await,
        "file" => normalize_local_file(&parsed, directory).await,
        other => {
            tracing::info!(
                scheme = other,
                "subtitle source is neither http(s) nor file; passing URL through unchanged (no upload)"
            );
            Ok(LocalSubtitle {
                url: remote.to_owned(),
                replacements: 0,
            })
        }
    }
}

async fn download_remote(
    remote: &str,
    parsed: &url::Url,
    directory: &Path,
) -> Result<LocalSubtitle> {
    let _permit = DOWNLOADS.acquire().await?;
    let extension = subtitle_extension(parsed.path());
    let key = blake3::hash(remote.as_bytes()).to_hex();
    if let Some(cached) = cached_utf8(directory, &key).await? {
        return Ok(cached);
    }

    let safe = redact_subtitle_url(parsed);
    tracing::info!(
        method = "GET",
        host = %safe.host,
        path = %safe.path,
        query_redacted = %safe.query_redacted,
        request_body = false,
        authorization = false,
        content_type = Option::<&str>::None,
        "subtitle download request: receive-only GET, no request body, no Authorization"
    );

    let response = client()
        .get(parsed.clone())
        .send()
        .await
        .map_err(|e| anyhow::anyhow!(e.without_url().to_string()))?;
    store_remote_response(response, extension, directory, &key).await
}

pub(crate) async fn store_remote_response(
    mut response: reqwest::Response,
    extension: &'static str,
    directory: &Path,
    key: &str,
) -> Result<LocalSubtitle> {
    let status = response.status().as_u16();
    let declared_len = response.content_length();
    let response_content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    response = response
        .error_for_status()
        .map_err(|e| anyhow::anyhow!(e.without_url().to_string()))?;
    ensure!(
        declared_len.is_none_or(|size| size <= MAX_BYTES as u64),
        "subtitle exceeds size limit"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| anyhow::anyhow!(e.without_url().to_string()))?
    {
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= MAX_BYTES,
            "subtitle exceeds size limit"
        );
        bytes.extend_from_slice(&chunk);
    }
    ensure!(!bytes.is_empty(), "empty subtitle response");
    tracing::info!(
        status,
        content_length = ?declared_len,
        received_bytes = bytes.len(),
        response_content_type = ?response_content_type,
        upload = false,
        "subtitle download response received; body kept local only (no POST/PUT of subtitle contents)"
    );
    store_normalized(bytes, extension, directory, key).await
}

async fn normalize_local_file(parsed: &url::Url, directory: &Path) -> Result<LocalSubtitle> {
    let path = parsed
        .to_file_path()
        .map_err(|_| anyhow::anyhow!("invalid local subtitle path"))?;
    ensure!(path.is_file(), "local subtitle path is not a file");
    let metadata = tokio::fs::metadata(&path).await?;
    ensure!(
        metadata.len() > 0 && metadata.len() <= MAX_BYTES as u64,
        "local subtitle exceeds size limit"
    );
    let key = blake3::hash(path.to_string_lossy().as_bytes()).to_hex();
    if let Some(cached) = cached_utf8(directory, &key).await? {
        return Ok(cached);
    }
    let extension = subtitle_extension(path.to_string_lossy().as_ref());
    let bytes = tokio::fs::read(&path).await?;
    tracing::info!(
        local = true,
        received_bytes = bytes.len(),
        upload = false,
        "local subtitle file read for UTF-8 normalization; contents are not uploaded"
    );
    store_normalized(bytes, extension, directory, &key).await
}

async fn cached_utf8(directory: &Path, key: &str) -> Result<Option<LocalSubtitle>> {
    for cached_extension in ["srt", "ass", "ssa", "vtt", "sub", "txt"] {
        let path = directory.join(format!("{key}.{cached_extension}"));
        if let Ok(metadata) = tokio::fs::metadata(&path).await {
            if metadata.is_file() && metadata.len() > 0 && metadata.len() <= MAX_BYTES as u64 {
                // Files cached before UTF-8+BOM normalization are re-fetched below.
                if let Ok(bytes) = tokio::fs::read(&path).await
                    && bytes.starts_with(UTF8_BOM)
                    && std::str::from_utf8(&bytes).is_ok()
                {
                    let cleaned = strip_provider_promotions(&bytes);
                    let replacements = damaged_letters(&cleaned);
                    let fresh = metadata
                        .modified()
                        .ok()
                        .and_then(|time| time.elapsed().ok())
                        .is_some_and(|age| age < DAMAGED_CACHE_TTL);
                    if validate_subtitle_body(&cleaned).is_ok() && (replacements == 0 || fresh) {
                        if cleaned != bytes && replacements == 0 {
                            write_cache_file(&path, key, &cleaned).await?;
                        }
                        let summary = encoding_summary(&cleaned);
                        tracing::info!(
                            cache_hit = true,
                            received_bytes = cleaned.len(),
                            bom = summary.bom,
                            charset = summary.charset,
                            converted_to_utf8 = false,
                            first_cue_chars = summary.first_cue_chars,
                            polish_letters = summary.polish_letters,
                            upload = false,
                            "subtitle cache hit: UTF-8 file reused locally (no network upload)"
                        );
                        return Ok(Some(LocalSubtitle {
                            url: file_url(&path)?,
                            replacements,
                        }));
                    }
                }
            }
        }
    }
    Ok(None)
}

async fn store_normalized(
    bytes: Vec<u8>,
    extension: &str,
    directory: &Path,
    key: &str,
) -> Result<LocalSubtitle> {
    let (bytes, extension) = unpack_subtitle(bytes, extension)?;
    let before = encoding_summary(&bytes);
    let normalized = normalize_to_utf8(bytes);
    let cleaned = strip_provider_promotions(&normalized.bytes);
    let after = encoding_summary(&cleaned);
    tracing::info!(
        detected_charset = normalized.detected,
        bom_before = before.bom,
        bom_after = after.bom,
        converted_to_utf8 = normalized.converted,
        received_bytes = before.bytes,
        utf8_bytes = after.bytes,
        first_cue_chars = after.first_cue_chars,
        polish_letters = after.polish_letters,
        upload = false,
        "subtitle encoding normalized for mpv; file stays on disk only"
    );
    validate_subtitle_body(&cleaned)?;
    let replacements = damaged_letters(&cleaned);
    let path = directory.join(format!("{key}.{extension}"));
    tokio::fs::create_dir_all(directory).await?;
    if let Err(error) = write_cache_file(&path, key, &cleaned).await {
        // Another request may have cached the same subtitle concurrently.
        if !tokio::fs::read(&path)
            .await
            .is_ok_and(|cached| cached == cleaned)
        {
            return Err(error);
        }
    }
    Ok(LocalSubtitle {
        url: file_url(&path)?,
        replacements,
    })
}

async fn write_cache_file(path: &Path, key: &str, bytes: &[u8]) -> Result<()> {
    let temporary = path.with_file_name(format!(
        ".{key}-{}-{}.tmp",
        std::process::id(),
        TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    tokio::fs::write(&temporary, bytes).await?;
    if let Err(error) = tokio::fs::rename(&temporary, path).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error.into());
    }
    Ok(())
}

pub(crate) fn subtitle_extension(path: &str) -> &'static str {
    let extension = Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("srt")
        .to_ascii_lowercase();
    match extension.as_str() {
        "ass" => "ass",
        "ssa" => "ssa",
        "vtt" => "vtt",
        "sub" => "sub",
        "txt" => "txt",
        _ => "srt",
    }
}

struct RedactedUrl {
    host: String,
    path: String,
    query_redacted: String,
}

fn redact_subtitle_url(url: &url::Url) -> RedactedUrl {
    let host = url.host_str().unwrap_or("").to_owned();
    let path = url.path().to_owned();
    let query_redacted = url
        .query_pairs()
        .map(|(key, value)| {
            let key_lower = key.to_ascii_lowercase();
            let secret = key_lower.contains("token")
                || key_lower.contains("key")
                || key_lower.contains("auth")
                || key_lower.contains("secret")
                || key_lower.contains("password")
                || key_lower.contains("api");
            if secret {
                format!("{key}=<redacted>")
            } else if value.len() > 64 {
                format!("{key}=<omitted-len-{}>", value.len())
            } else {
                format!("{key}={value}")
            }
        })
        .collect::<Vec<_>>()
        .join("&");
    RedactedUrl {
        host,
        path,
        query_redacted: if query_redacted.is_empty() {
            "(none)".to_owned()
        } else {
            query_redacted
        },
    }
}

struct EncodingSummary {
    bytes: usize,
    bom: &'static str,
    charset: &'static str,
    first_cue_chars: usize,
    polish_letters: usize,
}

fn encoding_summary(bytes: &[u8]) -> EncodingSummary {
    let bom = match encoding_rs::Encoding::for_bom(bytes) {
        Some((encoding, _)) if encoding == encoding_rs::UTF_8 => "utf-8",
        Some((encoding, _)) if encoding == encoding_rs::UTF_16LE => "utf-16le",
        Some((encoding, _)) if encoding == encoding_rs::UTF_16BE => "utf-16be",
        Some(_) => "other",
        None => "none",
    };
    let charset = if std::str::from_utf8(bytes).is_ok() {
        "utf-8"
    } else if bom != "none" {
        bom
    } else {
        "legacy-or-unknown"
    };
    let text = String::from_utf8_lossy(bytes);
    let stripped = text.trim_start_matches('\u{feff}');
    let first_cue_chars = stripped
        .lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty() && !line.chars().all(|c| c.is_ascii_digit()) && !line.contains("-->")
        })
        .map(|line| line.chars().count())
        .unwrap_or(0);
    let polish_letters = stripped.chars().filter(|c| is_polish_letter(*c)).count();
    EncodingSummary {
        bytes: bytes.len(),
        bom,
        charset,
        first_cue_chars,
        polish_letters,
    }
}

fn is_polish_letter(character: char) -> bool {
    matches!(
        character,
        'ą' | 'ć'
            | 'ę'
            | 'ł'
            | 'ń'
            | 'ó'
            | 'ś'
            | 'ź'
            | 'ż'
            | 'Ą'
            | 'Ć'
            | 'Ę'
            | 'Ł'
            | 'Ń'
            | 'Ó'
            | 'Ś'
            | 'Ź'
            | 'Ż'
    )
}

/// Remove recognized provider banners after decoding, before writing the UTF-8 cache.
fn strip_provider_promotions(bytes: &[u8]) -> Vec<u8> {
    let body = bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes);
    std::str::from_utf8(body)
        .ok()
        .and_then(stream_ranking::subtitle_promotions::strip_leading_promotions)
        .map_or_else(|| bytes.to_vec(), |text| with_utf8_bom(text.into_bytes()))
}

fn validate_subtitle_body(bytes: &[u8]) -> Result<()> {
    let sample = String::from_utf8_lossy(&bytes[..bytes.len().min(32 * 1024)]);
    let sample = sample.trim_start_matches('\u{feff}').trim_start();
    let recognized = sample.contains("[Script Info]")
        || sample.lines().any(|line| {
            let line = line.trim();
            (line.contains("-->") && line.contains(':'))
                || line.starts_with("Dialogue:")
                || (line.starts_with('{') && line.contains("}{"))
                || (line.len() >= 22
                    && line.as_bytes()[0].is_ascii_digit()
                    && line.matches(':').count() >= 4
                    && line.contains(','))
        });
    ensure!(
        recognized,
        "provider returned no recognizable subtitle cues"
    );
    Ok(())
}

struct NormalizedSubtitle {
    bytes: Vec<u8>,
    detected: &'static str,
    converted: bool,
}

/// Polish subtitles are commonly Windows-1250 or ISO-8859-2. libmpv's
/// `sub-codepage` fallback can still mis-decode UTF-8 as cp1250, so every
/// external track is stored as UTF-8 with a BOM before `sub-add`.
fn normalize_to_utf8(bytes: Vec<u8>) -> NormalizedSubtitle {
    if let Some((encoding, bom_length)) = encoding_rs::Encoding::for_bom(&bytes) {
        if encoding == encoding_rs::UTF_8 {
            let body = &bytes[bom_length..];
            if let Some(repaired) = repair_utf8_mojibake(body) {
                return NormalizedSubtitle {
                    bytes: with_utf8_bom(repaired),
                    detected: "utf-8-mojibake",
                    converted: true,
                };
            }
            return NormalizedSubtitle {
                bytes: with_utf8_bom(body.to_vec()),
                detected: "utf-8-bom",
                converted: bom_length == 0,
            };
        }
        let (text, _) = encoding.decode_without_bom_handling(&bytes[bom_length..]);
        return NormalizedSubtitle {
            bytes: with_utf8_bom(text.into_owned().into_bytes()),
            detected: encoding.name(),
            converted: true,
        };
    }
    if let Ok(text) = std::str::from_utf8(&bytes) {
        if let Some(repaired) = repair_utf8_mojibake(text.as_bytes()) {
            return NormalizedSubtitle {
                bytes: with_utf8_bom(repaired),
                detected: "utf-8-mojibake",
                converted: true,
            };
        }
        return NormalizedSubtitle {
            bytes: with_utf8_bom(bytes),
            detected: "utf-8",
            converted: true, // BOM added for unambiguous mpv detection
        };
    }
    // On a tie `max_by_key` keeps the last candidate: Windows-1250 is the more common one.
    let (encoding, text) = [encoding_rs::ISO_8859_2, encoding_rs::WINDOWS_1250]
        .into_iter()
        .map(|encoding| {
            let (text, _, _) = encoding.decode(&bytes);
            (encoding, text)
        })
        .max_by_key(|(_, text)| polish_text_score(text))
        .expect("at least one legacy encoding candidate");
    NormalizedSubtitle {
        bytes: with_utf8_bom(text.into_owned().into_bytes()),
        detected: encoding.name(),
        converted: true,
    }
}

fn with_utf8_bom(mut body: Vec<u8>) -> Vec<u8> {
    if body.starts_with(UTF8_BOM) {
        return body;
    }
    let mut out = Vec::with_capacity(UTF8_BOM.len() + body.len());
    out.extend_from_slice(UTF8_BOM);
    out.append(&mut body);
    out
}

/// UTF-8 that is really cp1250/ISO-8859-2 mis-decoded as Windows-1252/Latin-1
/// shows markers like "Ä…" / "Ĺ‚" instead of ą/ł. Re-interpret when those
/// markers dominate real Polish letters.
fn repair_utf8_mojibake(utf8_body: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(utf8_body).ok()?;
    let mojibake = mojibake_marker_score(text);
    let polish = polish_text_score(text);
    if mojibake < 6 || mojibake <= polish {
        return None;
    }
    let mut raw = Vec::with_capacity(text.len());
    for character in text.chars() {
        let code = character as u32;
        if code <= 0xFF {
            raw.push(code as u8);
        } else {
            return None;
        }
    }
    let repaired = [encoding_rs::ISO_8859_2, encoding_rs::WINDOWS_1250]
        .into_iter()
        .map(|encoding| encoding.decode_without_bom_handling(&raw).0)
        .max_by_key(|candidate| polish_text_score(candidate))?;
    if polish_text_score(&repaired) <= polish {
        return None;
    }
    Some(repaired.into_owned().into_bytes())
}

fn mojibake_marker_score(text: &str) -> i64 {
    const MARKERS: &[&str] = &[
        "Ä…", "Ä™", "Ä‡", "Å‚", "Å„", "Å›", "Åº", "Å¼", "Ã³", "Ä„", "Ä˜", "Å", "Ã“", "Ĺ‚", "Ĺ„",
        "Ĺ›", "Ĺş", "ĹĽ",
    ];
    MARKERS
        .iter()
        .map(|marker| (text.matches(marker).count() as i64) * 3)
        .sum()
}

fn polish_text_score(text: &str) -> i64 {
    text.chars()
        .map(|character| match character {
            'ą' | 'ć' | 'ę' | 'ł' | 'ń' | 'ó' | 'ś' | 'ź' | 'ż' | 'Ą' | 'Ć' | 'Ę' | 'Ł' | 'Ń'
            | 'Ó' | 'Ś' | 'Ź' | 'Ż' => 2,
            '\u{80}'..='\u{9f}' => -10,
            _ => 0,
        })
        .sum()
}

/// Some providers convert legacy-encoded files to UTF-8 lossily, replacing every
/// national letter with U+FFFD. Such a track is
/// held back so the player can pick an intact version when available.
/// A few replacement characters (music notes, curly quotes) are tolerated.
fn damaged_letters(bytes: &[u8]) -> usize {
    let text = String::from_utf8_lossy(bytes);
    let replaced = text.matches('\u{fffd}').count();
    if replaced < 8 {
        return 0;
    }
    let letters = text
        .chars()
        .filter(|character| character.is_alphabetic())
        .count();
    if replaced.saturating_mul(200) < letters {
        0
    } else {
        replaced
    }
}

/// Read a single subtitle from a ZIP in memory, without extracting archive paths.
fn unpack_subtitle(bytes: Vec<u8>, extension: &str) -> Result<(Vec<u8>, String)> {
    ensure!(
        !bytes.starts_with(b"Rar!\x1a\x07"),
        "RAR subtitle archives are unsupported"
    );
    if !bytes.starts_with(b"PK\x03\x04") && !bytes.starts_with(b"PK\x05\x06") {
        return Ok((bytes, extension.to_owned()));
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).context("invalid subtitle ZIP")?;
    ensure!(archive.len() <= 64, "subtitle ZIP has too many entries");
    let mut selected = None;
    for index in 0..archive.len() {
        let file = archive.by_index(index)?;
        if !file.is_file()
            || file.enclosed_name().is_none()
            || file
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            continue;
        }
        let ext = Path::new(file.name())
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt" | "sub" | "txt") {
            continue;
        }
        ensure!(
            selected.is_none(),
            "subtitle ZIP contains multiple subtitle files; cannot choose a matching version"
        );
        ensure!(
            file.size() <= MAX_BYTES as u64,
            "unpacked subtitle exceeds size limit"
        );
        selected = Some((index, ext));
    }
    let (index, extension) =
        selected.context("subtitle ZIP contains no supported subtitle file")?;
    let mut subtitle = Vec::new();
    archive
        .by_index(index)?
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut subtitle)?;
    ensure!(
        !subtitle.is_empty() && subtitle.len() <= MAX_BYTES,
        "invalid unpacked subtitle size"
    );
    Ok((subtitle, extension))
}

fn file_url(path: &Path) -> Result<String> {
    url::Url::from_file_path(path)
        .map(|url| url.to_string())
        .map_err(|_| anyhow::anyhow!("invalid local subtitle path"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLISH: &str = "1\r\n00:00:01,000 --> 00:00:02,000\r\nZażółć gęślą jaźń. Śródźle Ąę.\r\n";

    fn strip_bom(bytes: &[u8]) -> &[u8] {
        bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes)
    }

    #[test]
    fn utf8_subtitles_gain_bom_only() {
        let bytes = POLISH.as_bytes().to_vec();
        let normalized = normalize_to_utf8(bytes);
        assert!(normalized.bytes.starts_with(UTF8_BOM));
        assert_eq!(strip_bom(&normalized.bytes), POLISH.as_bytes());
        assert_eq!(normalized.detected, "utf-8");
    }

    #[test]
    fn windows_1250_subtitles_become_utf8() {
        let (encoded, _, _) = encoding_rs::WINDOWS_1250.encode(POLISH);
        let normalized = normalize_to_utf8(encoded.into_owned());
        assert_eq!(strip_bom(&normalized.bytes), POLISH.as_bytes());
        assert!(normalized.converted);
    }

    #[test]
    fn iso_8859_2_subtitles_become_utf8() {
        let (encoded, _, _) = encoding_rs::ISO_8859_2.encode(POLISH);
        let normalized = normalize_to_utf8(encoded.into_owned());
        assert_eq!(strip_bom(&normalized.bytes), POLISH.as_bytes());
    }

    #[test]
    fn utf16_subtitles_with_bom_become_utf8() {
        let mut encoded = vec![0xff, 0xfe];
        encoded.extend(POLISH.encode_utf16().flat_map(u16::to_le_bytes));
        let normalized = normalize_to_utf8(encoded);
        assert_eq!(strip_bom(&normalized.bytes), POLISH.as_bytes());
    }

    #[test]
    fn lossily_converted_subtitles_are_classified_as_damaged() {
        let mangled = POLISH
            .repeat(20)
            .replace(['ż', 'ó', 'ł', 'ć', 'ę', 'ś', 'ą', 'ź', 'ń'], "\u{fffd}");
        assert!(damaged_letters(mangled.as_bytes()) > 0);
        assert_eq!(damaged_letters(POLISH.repeat(20).as_bytes()), 0);
    }

    #[test]
    fn occasional_replacement_characters_are_tolerated() {
        let text = format!(
            "{}\u{fffd} La la la \u{fffd}\r\n",
            "I am Jack's smirking revenge. ".repeat(300)
        );
        assert_eq!(damaged_letters(text.as_bytes()), 0);
    }

    #[test]
    fn redact_hides_api_keys_in_query() {
        let url =
            url::Url::parse("https://subs.example/pl.srt?api_key=super-secret&lang=pol&token=abc")
                .unwrap();
        let redacted = redact_subtitle_url(&url);
        assert_eq!(redacted.host, "subs.example");
        assert!(redacted.query_redacted.contains("api_key=<redacted>"));
        assert!(redacted.query_redacted.contains("token=<redacted>"));
        assert!(redacted.query_redacted.contains("lang=pol"));
        assert!(!redacted.query_redacted.contains("super-secret"));
    }

    #[test]
    fn provider_promotion_cues_are_removed() {
        let raw = concat!(
            "1\n00:00:00,000 --> 00:00:04,000\n",
            "www.NapiProjekt.pl - nowa jakość napisów.\n\n",
            "2\n00:00:05,000 --> 00:00:08,000\n",
            "Naciśnij play. Napisy się pojawiają.\nPonad 200 języków. Jedna aplikacja: tryray.app\n\n",
            "3\n00:02:00,000 --> 00:02:02,000\n",
            "Ludzie pytają mnie zawsze,\nczy znam Tylera Durdena.\n",
        );
        let cleaned = strip_provider_promotions(raw.as_bytes());
        let text = String::from_utf8_lossy(strip_bom(&cleaned));
        assert!(!text.contains("NapiProjekt"));
        assert!(!text.contains("tryray.app"));
        assert!(text.contains("Tylera Durdena"));
    }

    #[test]
    fn cleaning_preserves_polish_dialogue_and_timing_after_decoding() {
        let ad =
            "1\r\n00:00:00,000 --> 00:00:05,000\r\nYou're on the free plan. sub.wyzie.io\r\n\r\n";
        let dialogue = "2\r\n00:00:12,000 --> 00:00:15,000\r\nZażółć gęślą jaźń.\r\n";
        let text = format!("{ad}{dialogue}");
        let little_endian = [0xff, 0xfe]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let big_endian = [0xfe, 0xff]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        for encoded in [
            text.as_bytes().to_vec(),
            encoding_rs::WINDOWS_1250.encode(&text).0.into_owned(),
            little_endian,
            big_endian,
        ] {
            let normalized = normalize_to_utf8(encoded);
            let cleaned = strip_provider_promotions(&normalized.bytes);
            assert_eq!(strip_bom(&cleaned), dialogue.as_bytes());
            validate_subtitle_body(&cleaned).unwrap();
        }
        assert!(validate_subtitle_body(&strip_provider_promotions(ad.as_bytes())).is_err());
    }
}
