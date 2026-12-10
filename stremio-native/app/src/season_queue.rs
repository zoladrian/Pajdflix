pub(crate) fn upcoming<'a>(
    current: (u32, u32),
    videos: impl Iterator<Item = (u32, u32, bool, &'a str)>,
) -> Vec<&'a str> {
    let mut later_in_season = false;
    let mut remaining = Vec::new();
    let mut next_premiere = None;
    for (season, episode, released, id) in videos {
        if season == current.0 && episode > current.1 {
            later_in_season = true;
            if released {
                remaining.push((episode, id));
            }
        } else if current.0.checked_add(1) == Some(season) && episode == 1 && released {
            next_premiere.get_or_insert(id);
        }
    }
    if !later_in_season {
        return next_premiere.into_iter().collect();
    }
    remaining.sort_by_key(|&(episode, _)| episode);
    remaining.into_iter().map(|(_, id)| id).collect()
}

pub(crate) fn best_three(verified: Vec<String>, previous: &[String]) -> Vec<String> {
    let mut result = Vec::new();
    for id in verified.iter().chain(previous) {
        if !result.contains(id) {
            result.push(id.clone());
            if result.len() == 3 { break; }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepares_nearest_first_then_only_the_next_premiere_at_the_finale() {
        let videos = [(2, 2, true, "b2"), (1, 3, true, "a3"), (2, 1, true, "b1"), (1, 2, true, "a2")];
        assert_eq!(upcoming((1, 1), videos.into_iter()), ["a2", "a3"]);
        assert_eq!(upcoming((1, 3), videos.into_iter()), ["b1"]);
        assert!(upcoming((2, 2), videos.into_iter()).is_empty());
    }

    #[test]
    fn waits_for_unreleased_episodes() {
        assert!(upcoming((1, 1), [(1, 2, false, "a2"), (2, 1, true, "b1")].into_iter()).is_empty());
        assert!(upcoming((1, 2), [(2, 1, false, "b1")].into_iter()).is_empty());
    }

    #[test]
    fn fresh_proofs_lead_and_previous_winners_fill_remaining_places() {
        let old = ["a", "b", "c"].map(String::from);
        assert_eq!(best_three(vec!["b".into(), "d".into()], &old), ["b", "d", "a"]);
        assert_eq!(best_three(vec![], &old), old);
    }
}
