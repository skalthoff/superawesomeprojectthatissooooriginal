//! Season numbers from folder names. Ported from `SeasonPathParser`.

use std::sync::LazyLock;

use fancy_regex::Regex;

static CLEAN_NAME: LazyLock<Regex> = LazyLock::new(|| crate::re(r"[ ._\-\[\]]"));

// The alternation of "season" words in many languages, shared by both rules.
const SEASON_WORDS: &str = r"(?:[\[시즌]*|[シーズン]*|[sS](?:eason|æson|aison|taffel|eries|tagione|äsong|eizoen|easong|ezon|ezona|ezóna|ezonul)*|[tT](?:emporada)*|[kK](?:ausi)*|[Сс](?:езон)*)";

static PROCESS_PRE: LazyLock<Regex> = LazyLock::new(|| {
    crate::re(&format!(
        r"(?i)^\s*((?<seasonnumber>(?>\d+))(?:st|nd|rd|th|\.)*(?!\s*[Ee]\d+))\s*{SEASON_WORDS}\s*(?<rightpart>.*)$"
    ))
});

static PROCESS_POST: LazyLock<Regex> = LazyLock::new(|| {
    crate::re(&format!(
        r"(?i)^\s*{SEASON_WORDS}\s*(?<seasonnumber>\d+?)(?=\d{{3,4}}p|[^\d]|$)(?!\s*[Ee]\d)(?<rightpart>.*)$"
    ))
});

// Case-sensitive, as upstream.
static SEASON_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| crate::re(r"[sS](\d{1,4})(?!\d|[eE]\d)(?=\.|_|-|\[|\]|\s|$)"));

/// A recognised season folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Season {
    pub number: i32,
    pub is_season_folder: bool,
}

/// Read a season number from a folder path. `parent_path` is the series
/// folder; its name is ignored when it appears in the season folder's name.
#[must_use]
pub fn parse(
    path: &str,
    parent_path: Option<&str>,
    support_special_aliases: bool,
    support_numeric_season_folders: bool,
) -> Option<Season> {
    let file_name = crate::file_name(path);

    if let Ok(Some(c)) = SEASON_PREFIX.captures(file_name)
        && let Some(n) = c.get(1).and_then(|m| m.as_str().parse().ok())
    {
        return Some(Season {
            number: n,
            is_season_folder: true,
        });
    }

    let mut name = CLEAN_NAME.replace_all(file_name, "").into_owned();
    if let Some(parent) = parent_path {
        let parent_name = crate::file_name(parent.trim_end_matches('/'));
        let clean_parent = CLEAN_NAME.replace_all(parent_name, "");
        name = replace_ignore_case(&name, &clean_parent);
    }

    if support_special_aliases
        && (name.eq_ignore_ascii_case("specials") || name.eq_ignore_ascii_case("extras"))
    {
        return Some(Season {
            number: 0,
            is_season_folder: true,
        });
    }

    if support_numeric_season_folders && let Ok(n) = name.parse::<i32>() {
        return Some(Season {
            number: n,
            is_season_folder: true,
        });
    }

    let caps = match PROCESS_PRE.captures(&name) {
        Ok(Some(c)) => Some(c),
        _ => PROCESS_POST.captures(&name).ok().flatten(),
    };
    caps.and_then(|c| c.name("seasonnumber")?.as_str().parse().ok())
        .map(|number| Season {
            number,
            is_season_folder: true,
        })
}

/// Remove every case-insensitive occurrence of `needle` from `haystack`.
fn replace_ignore_case(haystack: &str, needle: &str) -> String {
    if needle.is_empty() {
        return haystack.to_owned();
    }
    let lower_h = haystack.to_lowercase();
    let lower_n = needle.to_lowercase();
    if lower_h.len() != haystack.len() || lower_n.len() != needle.len() {
        // Lowercasing changed byte lengths (rare non-ASCII); fall back to an
        // exact-case replace rather than risk slicing mid-character.
        return haystack.replace(needle, "");
    }
    let mut out = String::with_capacity(haystack.len());
    let mut i = 0;
    while let Some(pos) = lower_h[i..].find(&lower_n) {
        out.push_str(&haystack[i..i + pos]);
        i += pos + needle.len();
    }
    out.push_str(&haystack[i..]);
    out
}
