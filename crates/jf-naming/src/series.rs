//! Series names from folder names. Ported from `SeriesPathParser`.

use crate::episode::EPISODE_EXPRESSIONS;

/// The series name in `path` (e.g. `The.Show.S01` gives `The.Show`), if a
/// named rule finds both a name and a season number.
#[must_use]
pub fn parse(path: &str) -> Option<String> {
    EPISODE_EXPRESSIONS.iter().find_map(|e| {
        if !e.is_named {
            return None;
        }
        let c = e.regex.captures(path).ok()??;
        let name = c.name("seriesname").map(|m| m.as_str())?;
        let has_season = c
            .name("seasonnumber")
            .is_some_and(|m| !m.as_str().is_empty());
        (!name.is_empty() && has_season).then(|| name.trim_matches([' ', '_', '.', '-']).to_owned())
    })
}
