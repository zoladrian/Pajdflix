//! The home page has an explicit movie/series plan, independent of addon order.
use chrono::Datelike;
use futures::StreamExt;
use serde::Serialize;
use std::{collections::HashSet, ops::Deref};
use stremio_core::{
    constants::{CINEMETA_URL, GENRES_LINK_CATEGORY, IMDB_LINK_CATEGORY},
    models::{
        catalogs_with_extra::{CatalogsWithExtra, Selected},
        common::{Loadable, ResourceLoadable},
        ctx::Ctx,
    },
    runtime::{
        EffectFuture, Effects, Env, EnvError, EnvFutureExt, UpdateWithCtx,
        msg::{Action, ActionCatalogsWithExtra, ActionLoad, Internal, Msg},
    },
    types::{
        addon::{Descriptor, ExtraValue, ResourcePath, ResourceRequest, ResourceResponse},
        resource::MetaItemPreview,
    },
};

pub const MOVIE_GENRES: [(&str, &str); 4] = [
    ("Horror", "Horrory"),
    ("Thriller", "Thrillery"),
    ("Comedy", "Komedie"),
    ("Crime", "Filmy kryminalne"),
];
pub const CHILDREN_GENRES: [(&str, &str); 4] = [
    ("Family", "Dziecięce i rodzinne"),
    ("Animation", "Animacje dla dzieci"),
    ("Adventure", "Rodzinne przygody"),
    ("Comedy", "Rodzinne komedie"),
];

/// Cinemeta catalog ids. Science fiction is stored as `Sci-Fi`, which is the
/// name the addon filters and the name on title metadata.
pub const GENRE_CHOICES: &[(&str, &str)] = &[
    ("Action", "Akcja"),
    ("Adventure", "Przygodowy"),
    ("Animation", "Animacja"),
    ("Comedy", "Komedia"),
    ("Crime", "Kryminał"),
    ("Documentary", "Dokumentalny"),
    ("Drama", "Dramat"),
    ("Family", "Familijny"),
    ("Fantasy", "Fantasy"),
    ("History", "Historyczny"),
    ("Horror", "Horror"),
    ("Music", "Muzyczny"),
    ("Mystery", "Tajemnica"),
    ("Romance", "Romans"),
    ("Sci-Fi", "Science fiction"),
    ("Thriller", "Thriller"),
    ("War", "Wojenny"),
    ("Western", "Western"),
];

pub const MAX_HOME_GENRES: usize = 6;

pub fn default_movie_genre_ids() -> Vec<String> {
    MOVIE_GENRES.iter().map(|(id, _)| (*id).to_owned()).collect()
}

pub fn parse_genre_setting(value: &str) -> Vec<String> {
    sanitize_genres(value.split(',').map(str::trim).filter(|id| !id.is_empty()))
}

/// Empty or unknown values stay empty. That keeps the single popular-series row.
pub fn parse_series_genre_setting(value: &str) -> Vec<String> {
    normalize_genre_ids(value.split(',').map(str::trim).filter(|id| !id.is_empty()))
}

pub(crate) fn canonical_genre_id(id: &str) -> Option<&'static str> {
    let id = id.trim();
    if id.eq_ignore_ascii_case("Science Fiction") || id.eq_ignore_ascii_case("Science-Fiction") {
        return Some("Sci-Fi");
    }
    GENRE_CHOICES
        .iter()
        .find(|(genre, label)| genre.eq_ignore_ascii_case(id) || label.eq_ignore_ascii_case(id))
        .map(|(genre, _)| *genre)
}

pub fn normalize_genre_ids(ids: impl IntoIterator<Item = impl AsRef<str>>) -> Vec<String> {
    let mut chosen = Vec::new();
    for id in ids {
        let Some(canon) = canonical_genre_id(id.as_ref()) else {
            continue;
        };
        if !chosen.iter().any(|genre: &String| genre == canon) {
            chosen.push(canon.to_owned());
        }
        if chosen.len() == MAX_HOME_GENRES {
            break;
        }
    }
    chosen
}

pub fn sanitize_genres(ids: impl IntoIterator<Item = impl AsRef<str>>) -> Vec<String> {
    let chosen = normalize_genre_ids(ids);
    if chosen.is_empty() {
        default_movie_genre_ids()
    } else {
        chosen
    }
}

pub fn selected_movie_genre_ids() -> Vec<String> {
    let stored = crate::config::with_config(|config| config.home_movie_genres.clone());
    if stored.is_empty() {
        default_movie_genre_ids()
    } else {
        sanitize_genres(stored)
    }
}

pub fn chosen_series_genre_ids() -> Vec<String> {
    let stored = crate::config::with_config(|config| config.home_series_genres.clone());
    normalize_genre_ids(stored)
}

pub fn series_row_title(id: &str) -> String {
    match id {
        "Drama" => "Seriale dramatyczne".to_owned(),
        "Crime" => "Seriale kryminalne".to_owned(),
        "Comedy" => "Seriale komediowe".to_owned(),
        "Sci-Fi" => "Seriale science fiction".to_owned(),
        other => {
            let label = GENRE_CHOICES
                .iter()
                .find(|(genre, _)| *genre == other)
                .map(|(_, label)| *label)
                .unwrap_or(other);
            format!("Seriale: {label}")
        }
    }
}

/// Empty when the profile has not chosen series categories.
pub fn series_genres() -> Vec<(&'static str, String)> {
    chosen_series_genre_ids()
        .into_iter()
        .filter_map(|id| {
            GENRE_CHOICES
                .iter()
                .find(|(genre, _)| *genre == id)
                .map(|(genre, _)| (*genre, series_row_title(genre)))
        })
        .collect()
}

pub fn movie_genres() -> Vec<(&'static str, String)> {
    if crate::config::with_config(|config| config.children_recommendations) {
        return CHILDREN_GENRES
            .iter()
            .map(|(id, title)| (*id, (*title).to_owned()))
            .collect();
    }
    selected_movie_genre_ids()
        .into_iter()
        .filter_map(|id| {
            if let Some((genre, title)) = MOVIE_GENRES.iter().find(|(genre, _)| *genre == id) {
                return Some((*genre, (*title).to_owned()));
            }
            GENRE_CHOICES
                .iter()
                .find(|(genre, _)| *genre == id)
                .map(|(genre, label)| (*genre, (*label).to_owned()))
        })
        .collect()
}

const MOVIE_PAGES: usize = 5;

#[derive(Default, Clone, Debug, Serialize)]
#[serde(transparent)]
pub struct HomeCatalogs(CatalogsWithExtra);

impl Deref for HomeCatalogs {
    type Target = CatalogsWithExtra;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

fn request(base: url::Url, kind: &str, id: &str) -> ResourceRequest {
    ResourceRequest {
        base,
        path: ResourcePath {
            resource: "catalog".into(),
            r#type: kind.into(),
            id: id.into(),
            extra: vec![],
        },
    }
}

pub fn fallback_request(kind: &str, genre: Option<&str>, addons: &[Descriptor]) -> ResourceRequest {
    let base = addons
        .iter()
        .find(|a| a.manifest.id == "com.linvo.cinemeta")
        .map(|a| a.transport_url.clone())
        .unwrap_or_else(|| CINEMETA_URL.clone());
    let mut request = request(
        base,
        kind,
        if kind == "movie" { "imdbRating" } else { "top" },
    );
    if let Some(genre) = genre {
        request.path.extra.push(ExtraValue {
            name: "genre".into(),
            value: genre.into(),
        });
    }
    request
}

fn planned_requests(addons: &[Descriptor]) -> Vec<ResourceRequest> {
    planned_requests_for(
        addons,
        crate::config::with_config(|c| c.children_recommendations),
    )
}

fn planned_requests_for(addons: &[Descriptor], children: bool) -> Vec<ResourceRequest> {
    let mut requests: Vec<ResourceRequest> = if children {
        ["movie", "series"]
            .into_iter()
            .map(|kind| fallback_request(kind, Some("Family"), addons))
            .collect()
    } else {
        let cinema = addons
            .iter()
            .find(|a| a.manifest.id == "org.debridin.cinema");
        [
            ("movie", "tmdb_discover_top_movie"),
            ("series", "tmdb_discover_trending_series"),
        ]
        .into_iter()
        .map(|(kind, id)| {
            cinema
                .filter(|a| {
                    a.manifest
                        .catalogs
                        .iter()
                        .any(|c| c.r#type == kind && c.id == id)
                })
                .map(|a| request(a.transport_url.clone(), kind, id))
                .unwrap_or_else(|| fallback_request(kind, None, addons))
        })
        .collect()
    };
    requests.push(premiere_request(addons, children));
    requests
}

pub fn premiere_request(addons: &[Descriptor], children: bool) -> ResourceRequest {
    let mut request = fallback_request("movie", children.then_some("Family"), addons);
    if children {
        request.path.id = "top".into();
    } else {
        request.path.id = "year".into();
        request.path.extra.push(ExtraValue {
            name: "genre".into(),
            value: chrono::Utc::now().year().to_string(),
        });
    }
    request
}

pub const PREMIERES_CATALOG: usize = 2;
pub const PREMIERES_TITLE: &str = "Najnowsze premiery";

impl HomeCatalogs {
    fn select(&mut self, addons: &[Descriptor]) -> Effects {
        let requests = planned_requests(addons);
        if self.0.selected.is_some()
            && self
                .0
                .catalogs
                .iter()
                .filter_map(|c| c.first())
                .map(|p| &p.request)
                .eq(requests.iter())
        {
            return Effects::none().unchanged();
        }
        self.0.selected = Some(Selected {
            r#type: None,
            extra: vec![],
        });
        self.0.catalogs = requests
            .into_iter()
            .map(|request| {
                vec![ResourceLoadable {
                    request,
                    content: None,
                }]
            })
            .collect();
        Effects::none()
    }

    fn load_range<E: Env + 'static>(
        &mut self,
        range: &std::ops::Range<usize>,
        addons: &[Descriptor],
    ) -> Effects {
        let mut effects = Vec::new();
        for (index, catalog) in self.0.catalogs.iter_mut().enumerate() {
            let Some(page) = catalog.first_mut() else {
                continue;
            };
            if index < range.start || index > range.end || page.content.is_some() {
                continue;
            }
            page.content = Some(Loadable::Loading);
            let request = page.request.clone();
            let genre = request
                .path
                .extra
                .iter()
                .find(|extra| extra.name == "genre")
                .map(|extra| extra.value.as_str());
            let fallback = if index == PREMIERES_CATALOG {
                let mut fallback =
                    fallback_request("movie", genre.filter(|genre| *genre == "Family"), addons);
                fallback.path.id = "top".into();
                fallback
            } else {
                fallback_request(&request.path.r#type, genre, addons)
            };
            effects.push(
                EffectFuture::Concurrent(
                    async move {
                        let result = match fetch_pool::<E>(&request).await {
                            Ok(items) => Ok(items),
                            Err(_) if request != fallback => fetch_pool::<E>(&fallback).await,
                            Err(error) => Err(error),
                        }
                        .map(|metas| ResourceResponse::Metas { metas });
                        Msg::Internal(Internal::ResourceRequestResult(request, Box::new(result)))
                    }
                    .boxed_env(),
                )
                .into(),
            );
        }
        if effects.is_empty() {
            Effects::none().unchanged()
        } else {
            Effects::many(effects)
        }
    }
}

impl HomeCatalogs {
    /// A chosen series category needs more than the first trending page.
    /// The popular-series row keeps that first page when no category is saved.
    fn invalidate_short_series_pool(&mut self) {
        if crate::config::with_config(|config| config.children_recommendations)
            || chosen_series_genre_ids().is_empty()
        {
            return;
        }
        let Some(page) = self
            .0
            .catalogs
            .get_mut(1)
            .and_then(|catalog| catalog.first_mut())
        else {
            return;
        };
        let short = matches!(&page.content, Some(Loadable::Ready(items)) if items.len() < 80);
        if short {
            page.content = None;
        }
    }
}

impl<E: Env + 'static> UpdateWithCtx<E> for HomeCatalogs {
    fn update(&mut self, msg: &Msg, ctx: &Ctx) -> Effects {
        match msg {
            Msg::Action(Action::Load(ActionLoad::CatalogsWithExtra(_))) => {
                let effects = self.select(&ctx.profile.addons);
                self.invalidate_short_series_pool();
                effects.join(self.load_range::<E>(
                    &(PREMIERES_CATALOG..PREMIERES_CATALOG + 1),
                    &ctx.profile.addons,
                ))
            }
            Msg::Internal(Internal::ProfileChanged) if self.0.selected.is_some() => {
                let effects = self.select(&ctx.profile.addons);
                self.invalidate_short_series_pool();
                effects.join(self.load_range::<E>(
                    &(PREMIERES_CATALOG..PREMIERES_CATALOG + 1),
                    &ctx.profile.addons,
                ))
            }
            Msg::Action(Action::CatalogsWithExtra(ActionCatalogsWithExtra::LoadRange(range))) => {
                self.load_range::<E>(range, &ctx.profile.addons)
            }
            // The movie pool is already bounded and paginated. "See all" opens Discover.
            Msg::Action(Action::CatalogsWithExtra(ActionCatalogsWithExtra::LoadNextPage(_))) => {
                Effects::none().unchanged()
            }
            _ => <CatalogsWithExtra as UpdateWithCtx<E>>::update(&mut self.0, msg, ctx),
        }
    }
}

async fn fetch_page<E: Env + 'static>(
    request: &ResourceRequest,
) -> Result<Vec<MetaItemPreview>, EnvError> {
    let pending = E::addon_transport(&request.base).resource(&request.path);
    let response = pending.await?;
    Vec::<MetaItemPreview>::try_from(response)
        .map_err(|_| EnvError::Other("Katalog nie zwrócił listy filmów lub seriali.".into()))
}

async fn fetch_pool<E: Env + 'static>(
    request: &ResourceRequest,
) -> Result<Vec<MetaItemPreview>, EnvError> {
    let mut items = fetch_page::<E>(request).await?;
    if items.is_empty() {
        return Err(EnvError::Other(
            "Katalog jest pusty. Spróbuj ponownie później.".into(),
        ));
    }
    let widen_series = request.path.r#type == "series"
        && !crate::config::with_config(|config| config.children_recommendations)
        && !chosen_series_genre_ids().is_empty();
    if (request.path.r#type == "movie" && request.path.id != "top") || widen_series {
        // Known providers page in batches of 100 (Cinema) or 50 (Cinemeta).
        // Fetch a broad pool once, shared by the selected genre rows.
        let page_size = if request.path.id.starts_with("tmdb_") {
            100
        } else {
            50
        };
        let pages = futures::stream::iter((1..MOVIE_PAGES).map(|index| {
            let mut page = request.clone();
            page.path.extra.push(ExtraValue {
                name: "skip".into(),
                value: (index * page_size).to_string(),
            });
            async move { fetch_page::<E>(&page).await }
        }))
        .buffered(2)
        .collect::<Vec<_>>()
        .await;
        for page in pages {
            match page {
                Ok(page) => items.extend(page.into_iter().take(page_size)),
                Err(_) => tracing::warn!(
                    "A supplementary home movie page was unavailable; keeping loaded results"
                ),
            }
        }
        items.truncate(page_size * MOVIE_PAGES);
    }
    let mut seen = HashSet::new();
    items.retain(|item| home_pool_item(item, &request.path.r#type) && seen.insert(item.id.clone()));
    Ok(items)
}

/// Adult pools keep animation so a chosen Animation row can be filled.
/// Other rows still drop it through `recommendable`.
fn home_pool_item(item: &MetaItemPreview, kind: &str) -> bool {
    if crate::config::with_config(|config| config.children_recommendations) {
        return recommendable_for(item, kind, true);
    }
    item.r#type == kind
        && matches!(kind, "movie" | "series")
        && !has_genre(item, "Anime")
        && !["kitsu:", "mal:", "anilist:"]
            .iter()
            .any(|prefix| item.id.starts_with(prefix))
        && item
            .released
            .is_none_or(|released| released <= chrono::Utc::now())
}

fn has_genre(item: &MetaItemPreview, genre: &str) -> bool {
    let canonical = canonical_genre_id(genre);
    item.links.iter().any(|link| {
        (link.category.eq_ignore_ascii_case(GENRES_LINK_CATEGORY)
            || link.category.eq_ignore_ascii_case("Genre"))
            && (link.name.trim().eq_ignore_ascii_case(genre)
                || canonical.is_some_and(|id| canonical_genre_id(&link.name) == Some(id)))
    })
}

pub(crate) fn matches_catalog_genre(item: &MetaItemPreview, genre: &str) -> bool {
    has_genre(item, genre)
        && (canonical_genre_id(genre) != Some("Comedy") || !has_genre(item, "Horror"))
}

pub fn recommendable(item: &MetaItemPreview, kind: &str) -> bool {
    recommendable_for(
        item,
        kind,
        crate::config::with_config(|c| c.children_recommendations),
    )
}

fn recommendable_for(item: &MetaItemPreview, kind: &str, children: bool) -> bool {
    if children {
        return item.r#type == kind && children_content(item);
    }
    item.r#type == kind
        && matches!(kind, "movie" | "series")
        && !has_genre(item, "Animation")
        && !has_genre(item, "Anime")
        && !["kitsu:", "mal:", "anilist:"]
            .iter()
            .any(|prefix| item.id.starts_with(prefix))
        && item
            .released
            .is_none_or(|released| released <= chrono::Utc::now())
}

pub fn children_content(item: &MetaItemPreview) -> bool {
    let kind = item.r#type.as_str();
    matches!(kind, "movie" | "series")
        && ["Family", "Kids", "Children"]
            .iter()
            .any(|genre| has_genre(item, genre))
        && !["Horror", "Thriller", "Crime", "War", "Adult", "Erotic"]
            .iter()
            .any(|genre| has_genre(item, genre))
        && item
            .released
            .is_none_or(|released| released <= chrono::Utc::now())
}

/// Library/history records lack genres. Only show them when a loaded family
/// catalog supplies matching metadata; never infer suitability from a title.
pub fn known_children_ids(catalogs: &CatalogsWithExtra) -> HashSet<String> {
    catalogs
        .catalogs
        .iter()
        .flatten()
        .filter_map(|page| page.content.as_ref().and_then(Loadable::ready))
        .flatten()
        .filter(|item| children_content(item))
        .map(|item| item.id.clone())
        .collect()
}

pub fn rating(item: &MetaItemPreview) -> Option<f64> {
    item.links
        .iter()
        .find(|link| link.category.eq_ignore_ascii_case(IMDB_LINK_CATEGORY))
        .and_then(|link| link.name.replace(',', ".").parse::<f64>().ok())
        .filter(|rating| rating.is_finite() && *rating > 0.0 && *rating <= 10.0)
}

pub fn recent_premieres(items: &[MetaItemPreview]) -> Vec<MetaItemPreview> {
    let year = chrono::Utc::now().year();
    let recent_years = year - 1..=year;
    let mut items = items
        .iter()
        .filter(|item| {
            recommendable(item, "movie")
                && release_year(item).is_some_and(|release_year| recent_years.contains(&release_year))
        })
        .cloned()
        .collect::<Vec<_>>();
    items.sort_by_key(|item| std::cmp::Reverse((release_year(item), item.released)));
    items.truncate(20);
    items
}

fn release_year(item: &MetaItemPreview) -> Option<i32> {
    item.released
        .map(|released| released.year())
        .or_else(|| {
            let digits = item
                .release_info
                .as_deref()
                .unwrap_or_default()
                .chars()
                .filter(|c| c.is_ascii_digit())
                .take(4)
                .collect::<String>();
            (digits.len() == 4).then(|| digits.parse().ok()).flatten()
        })
}

#[cfg(test)]
fn ranked_genre(items: &[MetaItemPreview], genre: &str) -> Vec<MetaItemPreview> {
    ranked_titles(items, "movie", genre)
}

pub fn ranked_titles(items: &[MetaItemPreview], kind: &str, genre: &str) -> Vec<MetaItemPreview> {
    let mut seen = HashSet::new();
    let mut items = items
        .iter()
        .filter(|item| {
            genre_member(item, kind, genre)
                && rating(item).is_some()
                && seen.insert(item.id.clone())
        })
        .cloned()
        .collect::<Vec<_>>();
    items.sort_by(|a, b| rating(b).unwrap().total_cmp(&rating(a).unwrap()));
    items
}

fn genre_member(item: &MetaItemPreview, kind: &str, genre: &str) -> bool {
    let children = crate::config::with_config(|config| config.children_recommendations);
    if children || !genre.eq_ignore_ascii_case("Animation") {
        return recommendable(item, kind) && matches_catalog_genre(item, genre);
    }
    item.r#type == kind
        && has_genre(item, "Animation")
        && !has_genre(item, "Anime")
        && !["kitsu:", "mal:", "anilist:"]
            .iter()
            .any(|prefix| item.id.starts_with(prefix))
        && item
            .released
            .is_none_or(|released| released <= chrono::Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, TimeZone};
    use serde_json::json;

    fn item(id: &str, kind: &str, score: &str, genres: &[&str]) -> MetaItemPreview {
        serde_json::from_value(json!({
            "id": id, "type": kind, "name": id, "imdbRating": score, "genres": genres
        }))
        .unwrap()
    }

    #[test]
    fn children_catalog_requests_keep_family_filter_for_movies_and_series() {
        let requests = planned_requests_for(&[], true);
        assert_eq!(requests.len(), 3);
        for request in requests {
            assert!(
                request
                    .path
                    .extra
                    .iter()
                    .any(|extra| extra.name == "genre" && extra.value == "Family")
            );
        }
    }

    #[test]
    fn history_and_library_require_known_family_metadata() {
        let mut home = HomeCatalogs::default();
        home.select(&[]);
        assert!(home.0.catalogs.len() > 1);
        home.0.catalogs[0][0].content = Some(Loadable::Ready(vec![
            item("family", "movie", "8.0", &["Family", "Animation"]),
            item("adult", "movie", "8.0", &["Animation", "Comedy"]),
            item("scary", "movie", "8.0", &["Family", "Horror"]),
        ]));
        assert_eq!(
            known_children_ids(&home.0),
            HashSet::from(["family".into()])
        );
    }

    #[test]
    fn children_recommendations_require_family_metadata_and_exclude_adult_animation() {
        assert!(recommendable_for(
            &item("family", "movie", "8.1", &["Family", "Animation"]),
            "movie",
            true
        ));
        assert!(!recommendable_for(
            &item("adult-animation", "movie", "8.1", &["Animation", "Comedy"]),
            "movie",
            true
        ));
        assert!(!recommendable_for(
            &item("scary", "movie", "8.1", &["Family", "Horror"]),
            "movie",
            true
        ));
        assert!(!recommendable_for(
            &item("unknown", "movie", "8.1", &[]),
            "movie",
            true
        ));
        assert!(recommendable_for(
            &item("thriller", "movie", "8.1", &["Thriller"]),
            "movie",
            false
        ));
    }

    #[test]
    fn comedy_requires_a_comedy_tag_and_excludes_horror_comedies() {
        let romantic_comedy = item("romcom", "movie", "8", &["Komedia", "Romance"]);
        let adventure = item("adventure", "movie", "9", &["Sci-Fi", "Adventure"]);
        let horror_comedy = item("buddy", "movie", "7", &["Horror", "Comedy"]);
        let unclassified = item("unknown", "movie", "10", &[]);

        assert!(matches_catalog_genre(&romantic_comedy, "Comedy"));
        assert!(!matches_catalog_genre(&adventure, "Comedy"));
        assert!(!matches_catalog_genre(&horror_comedy, "Comedy"));
        assert!(!matches_catalog_genre(&unclassified, "Comedy"));
        assert!(matches_catalog_genre(&horror_comedy, "Horror"));
        assert!(matches_catalog_genre(&adventure, "Science Fiction"));
        assert_eq!(canonical_genre_id("2026"), None);
    }

    #[test]
    fn genre_ranking_excludes_unrated_animation_wrong_types_and_duplicates() {
        let items = vec![
            item("low", "movie", "6.1", &["Horror"]),
            item("best", "movie", "8.5", &["Horror", "Thriller"]),
            item("best", "movie", "8.5", &["Horror"]),
            item("anime", "movie", "9.9", &["Horror", "Animation"]),
            item("channel", "tv", "9.8", &["Horror"]),
            item("series", "series", "9.8", &["Horror"]),
            item("other-genre", "movie", "9.7", &["Comedy"]),
            item("unrated", "movie", "", &["Horror"]),
            item("invalid-score", "movie", "NaN", &["Horror"]),
        ];
        let result = ranked_genre(&items, "Horror");
        assert_eq!(
            result.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["best", "low"]
        );
    }

    #[test]
    fn recent_premieres_include_releases_without_a_high_rating() {
        let now = chrono::Utc::now();
        let year = now.year();
        let mut future = item("future", "movie", "8.4", &["Thriller"]);
        future.released = Some(chrono::Utc::now() + chrono::Duration::days(40));
        future.release_info = Some((year + 1).to_string());
        let mut classic = item("classic", "movie", "9.3", &["Drama"]);
        classic.release_info = Some("1994".into());
        classic.released = chrono::Utc.with_ymd_and_hms(1994, 1, 1, 0, 0, 0).single();
        let mut weak = item("weak", "movie", "4.2", &["Horror"]);
        weak.release_info = Some(year.to_string());
        weak.released = Some(now - chrono::Duration::hours(2));
        let mut newest = item("newest", "movie", "7.4", &["Thriller"]);
        newest.release_info = Some(year.to_string());
        newest.released = Some(now - chrono::Duration::hours(1));
        let mut earlier = item("earlier", "movie", "7.1", &["Crime"]);
        earlier.release_info = Some((year - 1).to_string());
        earlier.released = chrono::Utc
            .with_ymd_and_hms(year - 1, 8, 1, 0, 0, 0)
            .single();
        let result = recent_premieres(&[future, classic, weak, earlier, newest]);
        assert_eq!(
            result.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(),
            ["newest", "weak", "earlier"]
        );
    }

    #[test]
    fn equal_ratings_keep_provider_order_and_unreleased_titles_are_hidden() {
        let mut future = item("future", "movie", "9.9", &["Crime"]);
        future.released = Some(chrono::Utc::now() + chrono::Duration::days(365));
        let items = vec![
            item("first", "movie", "8.2", &["Crime"]),
            future,
            item("second", "movie", "8.2", &["Crime"]),
        ];
        assert_eq!(
            ranked_genre(&items, "Crime")
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
    }

    #[test]
    fn unrelated_addons_cannot_add_home_sections() {
        let addon: Descriptor = serde_json::from_value(json!({
            "transportUrl": "https://example.test/manifest.json",
            "manifest": { "id": "unrelated", "version": "1.0.0", "name": "Anime and TV",
                "resources": ["catalog"], "types": ["anime", "tv"],
                "catalogs": [{"id":"anime", "type":"anime"}, {"id":"live", "type":"tv"}] }
        }))
        .unwrap();
        let mut home = HomeCatalogs::default();
        home.select(&[addon]);
        assert_eq!(home.catalogs.len(), 3);
        assert_eq!(home.catalogs[0][0].request.path.r#type, "movie");
        assert_eq!(home.catalogs[1][0].request.path.r#type, "series");
        assert_eq!(home.catalogs[1][0].request.path.id, "top");
        assert_eq!(home.catalogs[2][0].request.path.id, "year");
        assert_eq!(
            home.catalogs[2][0].request.path.extra[0].value,
            chrono::Utc::now().year().to_string()
        );
        assert_eq!(home.catalogs[2][0].request.path.r#type, "movie");
        assert!(!home.select(&[]).has_changed);
    }

    #[test]
    fn installed_trending_catalog_is_preferred_and_fallback_keeps_genre() {
        let addon: Descriptor = serde_json::from_value(json!({
            "transportUrl": "https://example.test/manifest.json",
            "manifest": { "id": "org.debridin.cinema", "version": "1.0.0", "name": "Cinema",
                "resources": ["catalog"], "types": ["movie", "series"],
                "catalogs": [{"id":"tmdb_discover_top_movie", "type":"movie"},
                    {"id":"tmdb_discover_trending_series", "type":"series"}] }
        }))
        .unwrap();
        let plan = planned_requests(&[addon]);
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].path.id, "tmdb_discover_top_movie");
        assert_eq!(plan[1].path.id, "tmdb_discover_trending_series");
        assert_eq!(plan[2].path.id, "year");
        assert_eq!(plan[2].path.r#type, "movie");
        assert_eq!(
            fallback_request("movie", Some("Thriller"), &[]).path.extra[0].value,
            "Thriller"
        );
    }

    #[test]
    fn empty_movie_choice_stays_on_the_shipped_rows_and_series_choice_stays_empty() {
        assert_eq!(
            parse_genre_setting(""),
            ["Horror", "Thriller", "Comedy", "Crime"]
        );
        assert!(parse_series_genre_setting("").is_empty());
        assert!(parse_series_genre_setting("Not A Genre").is_empty());
        assert_eq!(
            parse_series_genre_setting("Science Fiction, Drama, Drama"),
            ["Sci-Fi", "Drama"]
        );
        assert_eq!(series_row_title("Sci-Fi"), "Seriale science fiction");
    }

    #[test]
    fn animation_row_keeps_animation_and_other_rows_still_skip_it() {
        let items = vec![
            item("cartoon", "movie", "8.0", &["Animation", "Comedy"]),
            item("horror", "movie", "8.2", &["Horror"]),
        ];
        assert_eq!(
            ranked_titles(&items, "movie", "Animation")
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["cartoon"]
        );
        assert_eq!(
            ranked_genre(&items, "Horror")
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["horror"]
        );
        assert!(ranked_titles(&items, "series", "Animation").is_empty());
    }
}
