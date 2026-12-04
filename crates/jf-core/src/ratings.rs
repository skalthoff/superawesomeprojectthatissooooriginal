//! Parental rating scores, as upstream's `LocalizationManager.GetRatingScore`.
//!
//! `parental_ratings.json` is upstream's `Localization/Ratings/*.json`,
//! compacted to `{country: [[names], score, subScore]}`.

use std::collections::HashMap;
use std::sync::LazyLock;

/// A rating's age score and sub-score (`TV-PG` < `TV-PG-V`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RatingScore {
    pub score: i32,
    pub sub_score: Option<i32>,
}

type Table = HashMap<String, RatingScore>;

/// Countries in file order (`0-prefer` first), each with its lowercased
/// rating names.
static TABLES: LazyLock<Vec<(String, Table)>> = LazyLock::new(|| {
    static RAW: &str = include_str!("parental_ratings.json");
    let raw: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(RAW).unwrap_or_default();
    raw.into_iter()
        .map(|(country, rows)| {
            let mut t = Table::new();
            for row in rows.as_array().into_iter().flatten() {
                let score = RatingScore {
                    score: row[1]
                        .as_i64()
                        .and_then(|s| i32::try_from(s).ok())
                        .unwrap_or(0),
                    sub_score: row[2].as_i64().and_then(|s| i32::try_from(s).ok()),
                };
                for name in row[0].as_array().into_iter().flatten() {
                    if let Some(n) = name.as_str() {
                        t.entry(n.to_lowercase()).or_insert(score);
                    }
                }
            }
            (country, t)
        })
        .collect()
});

const UNRATED: [&str; 4] = ["n/a", "unrated", "not rated", "nr"];

/// The score of an official rating, or `None` when it is unrated or not
/// a rating any country uses.
#[must_use]
pub fn rating_score(rating: &str) -> Option<RatingScore> {
    score_in(rating, None)
}

fn score_in(rating: &str, country: Option<&str>) -> Option<RatingScore> {
    let rating = rating.trim();
    if rating.is_empty() || UNRATED.iter().any(|u| rating.eq_ignore_ascii_case(u)) {
        return None;
    }
    if let Ok(age) = rating.parse::<i32>() {
        return Some(RatingScore {
            score: age,
            sub_score: None,
        });
    }
    // "Rated R" and the like.
    let lower = rating.to_lowercase();
    let lower = ["rated :", "rated:", "rated "]
        .iter()
        .fold(lower, |s, p| s.replace(p, ""))
        .trim()
        .to_owned();
    let tables = &*TABLES;
    let find = |c: &str| {
        tables
            .iter()
            .find(|(n, _)| n == c)
            .and_then(|(_, t)| t.get(&lower).copied())
    };
    if let Some(c) = country {
        return find(c);
    }
    if let Some(s) = find("us") {
        return Some(s);
    }
    if let Some(s) = tables.iter().find_map(|(_, t)| t.get(&lower).copied()) {
        return Some(s);
    }
    // "Germany: FSK-18"
    if let Some((_, right)) = lower.rsplit_once(':')
        && !right.trim().is_empty()
    {
        return rating_score(right);
    }
    // "DE-18": the rest in that country's system.
    if let Some((left, right)) = lower.split_once('-')
        && !right.is_empty()
    {
        return score_in(right, Some(left));
    }
    None
}

/// Whether `rating` falls within `[min, max]`. Unrated items pass, as
/// upstream's `MinParentalRating`/`MaxParentalRating` filters let them.
#[must_use]
pub fn within(rating: &str, min: Option<RatingScore>, max: Option<RatingScore>) -> bool {
    let Some(s) = rating_score(rating) else {
        return true;
    };
    let key = |r: RatingScore| (r.score, r.sub_score.unwrap_or(0));
    min.is_none_or(|m| key(s) >= key(m)) && max.is_none_or(|m| key(s) <= key(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores() {
        let s = |r| rating_score(r).map(|s| (s.score, s.sub_score));
        assert_eq!(s("PG-13"), Some((13, Some(0))));
        assert_eq!(s("Rated R"), Some((17, Some(0))));
        assert_eq!(s("TV-MA"), Some((17, Some(1))));
        assert_eq!(s("16"), Some((16, None)));
        assert_eq!(s("NR"), None);
        assert_eq!(s("Germany: FSK-18"), s("FSK-18"));
        assert!(s("FSK-18").is_some());
        assert_eq!(s("nonsense"), None);
    }

    #[test]
    fn range() {
        let pg13 = rating_score("PG-13");
        assert!(within("PG", None, pg13));
        assert!(!within("R", None, pg13));
        assert!(within("", None, pg13));
        assert!(within("R", pg13, None));
        assert!(!within("G", pg13, None));
    }
}
