//! Series names from folder names. Ported from `SeriesPathParser`.

use crate::episode::EPISODE_EXPRESSIONS;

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
