//! Episode numbers from file paths. Ported from `EpisodePathParser`; the
//! expression list and its order are upstream's.

use std::sync::LazyLock;

use chrono::NaiveDate;
use fancy_regex::Regex;

/// One episode-matching rule.
pub(crate) struct Expression {
    pub regex: Regex,
    pub is_by_date: bool,
    pub is_optimistic: bool,
    pub is_named: bool,
    pub supports_absolute_numbers: bool,
}

#[derive(Clone, Copy, Default)]
struct Flags {
    by_date: bool,
    optimistic: bool,
    named: bool,
    no_absolute: bool,
}

const NAMED: Flags = Flags {
    by_date: false,
    optimistic: false,
    named: true,
    no_absolute: false,
};
const PLAIN: Flags = Flags {
    by_date: false,
    optimistic: false,
    named: false,
    no_absolute: false,
};
const DATE: Flags = Flags {
    by_date: true,
    optimistic: false,
    named: false,
    no_absolute: false,
};
const NAMED_OPTIMISTIC: Flags = Flags {
    by_date: false,
    optimistic: true,
    named: true,
    no_absolute: false,
};

fn expr(pattern: &str, f: Flags) -> Expression {
    Expression {
        regex: crate::re(&format!("(?i){pattern}")),
        is_by_date: f.by_date,
        is_optimistic: f.optimistic,
        is_named: f.named,
        supports_absolute_numbers: !f.no_absolute,
    }
}

/// Upstream's `EpisodeExpressions`, in order. Character classes that begin
/// with `[` or `]` are escaped for Rust's regex syntax.
pub(crate) static EPISODE_EXPRESSIONS: LazyLock<Vec<Expression>> = LazyLock::new(|| {
    vec![
        // Kodi standard naming
        expr(
            r".*(\\|\/)(?<seriesname>((?![Ss]([0-9]+)[\]\[ ._-]*[Ee]([0-9]+))[^\\\/])*)?[Ss](?<seasonnumber>[0-9]+)[\]\[ ._-]*[Ee](?<epnumber>[0-9]+)([^\\/]*)$",
            NAMED,
        ),
        expr(r"[\._ -]()[Ee][Pp]_?([0-9]+)([^\\/]*)$", PLAIN),
        expr(r"[^\\/]*?()\.?[Ee]([0-9]+)\.([^\\/]*)$", PLAIN),
        expr(
            r"(?<year>[0-9]{4})[._ -](?<month>[0-9]{2})[._ -](?<day>[0-9]{2})",
            DATE,
        ),
        expr(
            r"(?<day>[0-9]{2})[._ -](?<month>[0-9]{2})[._ -](?<year>[0-9]{4})",
            DATE,
        ),
        expr(
            r".*[\\\/]((?<seriesname>[^\\/]+?)\s)?[Ss](?:eason)?\s*(?<seasonnumber>[0-9]+)\s+[Ee](?:pisode)?\s*(?<epnumber>[0-9]+).*$",
            NAMED,
        ),
        // Names with an SxxEyy marker are skipped: the Kodi rule covers them,
        // and this one would read digits out of the title instead.
        expr(
            r".*[\\\/](?![Ee]pisode)(?![^\\\/]*[Ss][0-9]+[\]\[ ._-]*[Ee][0-9]+)(?<seriesname>[\w\s]+?)\s(?<epnumber>[0-9]{1,4})(-(?<endingepnumber>[0-9]{2,4}))*[^\\\/x]*$",
            NAMED,
        ),
        expr(
            r"[\\\/\._ \[\(-]([0-9]+)x([0-9]+(?:(?:[a-i]|\.[1-9])(?![0-9]))?)([^\\\/]*)$",
            PLAIN,
        ),
        expr(
            r".*[\\\/]?.*?(\[.*?\])+.*?(?<seriesname>[-\w\s]+?)[\s_]*-[\s_]*(?<epnumber>[0-9]+).*$",
            NAMED,
        ),
        // "Name - 101.mkv", "Name - 101 [720p].mkv": absolute numbers, common in anime.
        expr(
            r".*[\\\/](?<seriesname>[^\\\/]+?)[\s_]+-[\s_]+(?<epnumber>[0-9]+)[\s_]*(?:\[.*?\]|\(.*?\))*[\s_]*(?:\.\w+)?$",
            NAMED,
        ),
        expr(
            r"[\\/._ -](?<seriesname>(?![0-9]+[0-9][0-9])([^\\\/_])*)[\\\/._ -](?<seasonnumber>[0-9]+)(?<epnumber>[0-9][0-9](?:(?:[a-i]|\.[1-9])(?![0-9]))?)([._ -][^\\\/]*)$",
            Flags {
                no_absolute: true,
                ..NAMED_OPTIMISTIC
            },
        ),
        expr(
            r"[\/._ -]p(?:ar)?t[_. -]()([ivx]+|[0-9]+)([._ -][^\/]*)$",
            PLAIN,
        ),
        // End of Kodi standard naming
        expr(
            r"[Ee]pisode (?<epnumber>[0-9]+)(-(?<endingepnumber>[0-9]+))?[^\\\/]*$",
            NAMED,
        ),
        expr(
            r".*(\\|\/)[sS]?(?<seasonnumber>[0-9]+)[xX](?<epnumber>[0-9]+)[^\\\/]*$",
            NAMED,
        ),
        expr(
            r".*(\\|\/)[sS](?<seasonnumber>[0-9]+)[x,X]?[eE](?<epnumber>[0-9]+)[^\\\/]*$",
            NAMED,
        ),
        expr(
            r".*(\\|\/)(?<seriesname>((?![sS]?[0-9]{1,4}[xX][0-9]{1,3})[^\\\/])*)?([sS]?(?<seasonnumber>[0-9]{1,4})[xX](?<epnumber>[0-9]+))[^\\\/]*$",
            NAMED,
        ),
        expr(
            r".*(\\|\/)(?<seriesname>[^\\\/]*)[sS](?<seasonnumber>[0-9]{1,4})[xX\.]?[eE](?<epnumber>[0-9]+)[^\\\/]*$",
            NAMED,
        ),
        expr(
            r".*[\\\/](?<epnumber>[0-9]+)(-(?<endingepnumber>[0-9]+))*\.\w+$",
            NAMED_OPTIMISTIC,
        ),
        expr(r"([0-9]+)-([0-9]+)", PLAIN),
        expr(
            r".*(\\|\/)(?<epnumber>[0-9]{1,3})(-(?<endingepnumber>[0-9]{2,3}))*\s?-\s?[^\\\/]*$",
            NAMED_OPTIMISTIC,
        ),
        expr(
            r".*(\\|\/)(?<epnumber>[0-9]{1,3})(-(?<endingepnumber>[0-9]{2,3}))*\.[^\\\/]+$",
            NAMED_OPTIMISTIC,
        ),
        expr(
            r".*[\\\/][^\\\/]* - (?<epnumber>[0-9]{1,3})(-(?<endingepnumber>[0-9]{2,3}))*[^\\\/]*$",
            NAMED_OPTIMISTIC,
        ),
        expr(
            r"[Ss]eason[\._ ](?<seasonnumber>[0-9]+)[\\\/](?<epnumber>[0-9]{1,3})([^\\\/]*)$",
            NAMED_OPTIMISTIC,
        ),
        expr(
            r"(.*(\\|\/))*(?<seriesname>.+)\/[Ss](eason)?[\. _\-]*(?<seasonnumber>[0-9]+)",
            NAMED,
        ),
        expr(
            r"(.*(\\|\/))*(?<seriesname>.+)[\. _\-]+[sS](eason)?[\. _\-]*(?<seasonnumber>[0-9]+)",
            NAMED,
        ),
        expr(
            r"(?:\[(?:[^\]]+)\]\s*)?(?<seriesname>\[[^\]]+\]|[^\[\]]+)\s*\[(?<epnumber>[0-9]+)\]",
            NAMED,
        ),
    ]
});

/// Upstream's `MultipleEpisodeExpressions`, all named.
static MULTIPLE_EPISODE_EXPRESSIONS: LazyLock<Vec<Expression>> = LazyLock::new(|| {
    [
        r".*(\\|\/)[sS]?(?<seasonnumber>[0-9]{1,4})[xX](?<epnumber>[0-9]{1,3})((-| - )[0-9]{1,4}[eExX](?<endingepnumber>[0-9]{1,3}))+[^\\\/]*$",
        r".*(\\|\/)[sS]?(?<seasonnumber>[0-9]{1,4})[xX](?<epnumber>[0-9]{1,3})((-| - )[0-9]{1,4}[xX][eE](?<endingepnumber>[0-9]{1,3}))+[^\\\/]*$",
        r".*(\\|\/)[sS]?(?<seasonnumber>[0-9]{1,4})[xX](?<epnumber>[0-9]{1,3})((-| - )?[xXeE](?<endingepnumber>[0-9]{1,3}))+[^\\\/]*$",
        r".*(\\|\/)[sS]?(?<seasonnumber>[0-9]{1,4})[xX](?<epnumber>[0-9]{1,3})(-[xE]?[eE]?(?<endingepnumber>[0-9]{1,3}))+[^\\\/]*$",
        r".*(\\|\/)(?<seriesname>((?![sS]?[0-9]{1,4}[xX][0-9]{1,3})[^\\\/])*)?([sS]?(?<seasonnumber>[0-9]{1,4})[xX](?<epnumber>[0-9]{1,3}))((-| - )[0-9]{1,4}[xXeE](?<endingepnumber>[0-9]{1,3}))+[^\\\/]*$",
        r".*(\\|\/)(?<seriesname>((?![sS]?[0-9]{1,4}[xX][0-9]{1,3})[^\\\/])*)?([sS]?(?<seasonnumber>[0-9]{1,4})[xX](?<epnumber>[0-9]{1,3}))((-| - )[0-9]{1,4}[xX][eE](?<endingepnumber>[0-9]{1,3}))+[^\\\/]*$",
        r".*(\\|\/)(?<seriesname>((?![sS]?[0-9]{1,4}[xX][0-9]{1,3})[^\\\/])*)?([sS]?(?<seasonnumber>[0-9]{1,4})[xX](?<epnumber>[0-9]{1,3}))((-| - )?[xXeE](?<endingepnumber>[0-9]{1,3}))+[^\\\/]*$",
        r".*(\\|\/)(?<seriesname>((?![sS]?[0-9]{1,4}[xX][0-9]{1,3})[^\\\/])*)?([sS]?(?<seasonnumber>[0-9]{1,4})[xX](?<epnumber>[0-9]{1,3}))(-[xX]?[eE]?(?<endingepnumber>[0-9]{1,3}))+[^\\\/]*$",
        r".*(\\|\/)(?<seriesname>[^\\\/]*)[sS](?<seasonnumber>[0-9]{1,4})[xX\.]?[eE](?<epnumber>[0-9]{1,3})((-| - )?[xXeE](?<endingepnumber>[0-9]{1,3}))+[^\\\/]*$",
        r".*(\\|\/)(?<seriesname>[^\\\/]*)[sS](?<seasonnumber>[0-9]{1,4})[xX\.]?[eE](?<epnumber>[0-9]{1,3})(-[xX]?[eE]?(?<endingepnumber>[0-9]{1,3}))+[^\\\/]*$",
    ]
    .into_iter()
    .map(|p| expr(p, NAMED))
    .collect()
});

/// What could be read from an episode's path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EpisodePath {
    pub series_name: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub ending_episode_number: Option<i32>,
    pub is_by_date: bool,
    pub year: Option<i32>,
    pub month: Option<u32>,
    pub day: Option<u32>,
}

/// Which expressions to try; `None` means "any".
#[derive(Debug, Clone, Copy, Default)]
pub struct Filter {
    pub is_named: Option<bool>,
    pub is_optimistic: Option<bool>,
    pub supports_absolute_numbers: Option<bool>,
}

/// Parse episode information from `path`. Returns `None` when no rule
/// matches.
#[must_use]
pub fn parse(path: &str, is_directory: bool) -> Option<EpisodePath> {
    parse_with(path, is_directory, Filter::default(), true)
}

/// [`parse`] with control over which rules are tried and whether series
/// name and multi-episode ranges are filled in.
#[must_use]
pub fn parse_with(
    path: &str,
    is_directory: bool,
    filter: Filter,
    fill_extended_info: bool,
) -> Option<EpisodePath> {
    let owned;
    let path = if is_directory {
        owned = format!("{path}.mp4");
        owned.as_str()
    } else {
        path
    };

    let mut result = EPISODE_EXPRESSIONS
        .iter()
        .filter(|e| {
            filter
                .supports_absolute_numbers
                .is_none_or(|v| e.supports_absolute_numbers == v)
                && filter.is_named.is_none_or(|v| e.is_named == v)
                && filter.is_optimistic.is_none_or(|v| e.is_optimistic == v)
        })
        .find_map(|e| parse_one(path, e))?;

    if fill_extended_info {
        fill_additional(path, &mut result);
        if let Some(name) = result.series_name.take() {
            let n = name.trim().trim_matches(['_', '.', '-']).trim();
            result.series_name = (!n.is_empty()).then(|| n.to_owned());
        }
    }
    Some(result)
}

fn group_int(c: &fancy_regex::Captures<'_>, name: &str) -> Option<i32> {
    c.name(name).and_then(|m| m.as_str().parse().ok())
}

fn parse_one(name: &str, e: &Expression) -> Option<EpisodePath> {
    let replaced;
    let name = if e.is_by_date {
        replaced = name.replace('_', "-");
        replaced.as_str()
    } else {
        name
    };
    let c = e.regex.captures(name).ok()??;
    let mut r = EpisodePath::default();

    let success = if e.is_by_date {
        if let (Some(y), Some(m), Some(d)) = (
            group_int(&c, "year"),
            group_int(&c, "month"),
            group_int(&c, "day"),
        ) {
            let whole = c.get(0).map_or("", |m| m.as_str());
            if consistent_separators(whole) {
                let (m, d) = (u32::try_from(m).ok()?, u32::try_from(d).ok()?);
                if NaiveDate::from_ymd_opt(y, m, d).is_some() {
                    r.year = Some(y);
                    r.month = Some(m);
                    r.day = Some(d);
                }
            }
        }
        // Upstream reports success for any date-shaped match.
        true
    } else if e.is_named {
        r.season_number = group_int(&c, "seasonnumber");
        r.episode_number = group_int(&c, "epnumber");
        if let Some(end) = c.name("endingepnumber") {
            let next = name[end.end()..].chars().next();
            // A range can't end before it starts; a lower number belongs to
            // the episode title.
            if next.is_none_or(|ch| !"0123456789iIpP".contains(ch))
                && let Ok(n) = end.as_str().parse::<i32>()
                && r.episode_number.is_some_and(|start| n >= start)
            {
                r.ending_episode_number = Some(n);
            }
        }
        r.series_name = c.name("seriesname").map(|m| m.as_str().to_owned());
        r.episode_number.is_some()
    } else {
        r.season_number = c.get(1).and_then(|m| m.as_str().parse().ok());
        r.episode_number = c.get(2).and_then(|m| m.as_str().parse().ok());
        r.episode_number.is_some()
    };

    let implausible_season = r
        .season_number
        .is_some_and(|s| (200..1928).contains(&s) || s > 2500);
    if !success || implausible_season {
        return None;
    }
    r.is_by_date = e.is_by_date;
    Some(r)
}

/// Upstream parses dates with fixed formats (`yyyy.MM.dd`, `yyyy-MM-dd`,
/// ...), so both separators must be the same character.
fn consistent_separators(s: &str) -> bool {
    let seps: Vec<char> = s.chars().filter(|c| !c.is_ascii_digit()).collect();
    seps.len() == 2 && seps[0] == seps[1]
}

fn fill_additional(path: &str, info: &mut EpisodePath) {
    let primary: Vec<&Expression> = if info.series_name.as_deref().is_none_or(str::is_empty) {
        EPISODE_EXPRESSIONS.iter().filter(|e| e.is_named).collect()
    } else {
        Vec::new()
    };
    for e in primary
        .into_iter()
        .chain(MULTIPLE_EPISODE_EXPRESSIONS.iter())
    {
        let Some(r) = parse_one(path, e) else {
            continue;
        };
        if info.series_name.as_deref().is_none_or(str::is_empty) {
            info.series_name = r.series_name;
        }
        if info.ending_episode_number.is_none()
            && let (Some(end), Some(start)) = (r.ending_episode_number, info.episode_number)
            && end >= start
        {
            info.ending_episode_number = Some(end);
        }
        if info.series_name.as_deref().is_some_and(|n| !n.is_empty())
            && (info.episode_number.is_none() || info.ending_episode_number.is_some())
        {
            break;
        }
    }
}
