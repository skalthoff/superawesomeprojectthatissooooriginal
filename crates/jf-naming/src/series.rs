//! Series names from folder names. Ported from `SeriesPathParser` and
//! `SeriesResolver`.

use std::sync::LazyLock;

use fancy_regex::Regex;

use crate::episode::EPISODE_EXPRESSIONS;
use crate::re;

static SERIES_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?<=[^\s\._]{2})[\._]+|[\._]+(?=[^\s\._]{2})"));
static TITLE_WITH_YEAR: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?<title>.+?)\s*\((?<year>[0-9]{4})\)"));

/// A series folder's display name and year.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesInfo {
    pub name: String,
    pub year: Option<i32>,
}

/// The series name for a folder, e.g. `The.Show.S01` gives `The Show` and
/// `1923 (2022)` gives `1923` (year 2022).
#[must_use]
pub fn resolve(path: &str) -> SeriesInfo {
    let mut name = crate::file_name(path).to_owned();
    if !name.is_empty()
        && let Ok(Some(c)) = TITLE_WITH_YEAR.captures(&name)
    {
        return SeriesInfo {
            name: c.name("title").map_or("", |m| m.as_str()).trim().to_owned(),
            year: c.name("year").and_then(|m| m.as_str().parse().ok()),
        };
    }
    if let Some(parsed) = parse(path)
        && !parsed.is_empty()
    {
        name = parsed;
    }
    if !name.is_empty() {
        name = SERIES_NAME.replace_all(&name, " ").trim().to_owned();
    }
    SeriesInfo { name, year: None }
}

/// The series name in `path` (e.g. `The.Show.S01` gives `The.Show`), if a
/// named rule finds both a name and a season number.
///
/// Optimistic rules are skipped: they are meant for episode files and read
/// release names like `Silo.S03.1080p.WEB-DL.H.264` as S02E64.
#[must_use]
pub fn parse(path: &str) -> Option<String> {
    EPISODE_EXPRESSIONS.iter().find_map(|e| {
        if !e.is_named || e.is_optimistic {
            return None;
        }
        let c = e.regex.captures(path).ok()??;
        let season = c.name("seasonnumber").map(|m| m.as_str());
        // Resolutions like 1280x720 are not season 1280.
        if season
            .and_then(|s| s.parse::<i32>().ok())
            .is_some_and(|n| (200..1928).contains(&n) || n > 2500)
        {
            return None;
        }
        let name = c.name("seriesname").map(|m| m.as_str())?;
        (!name.is_empty() && season.is_some_and(|s| !s.is_empty()))
            .then(|| name.trim_matches([' ', '_', '.', '-']).to_owned())
    })
}
