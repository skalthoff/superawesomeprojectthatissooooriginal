//! Cleaning release names: pulling out the year and stripping quality and
//! release-group noise. Ported from `CleanDateTimeParser` and
//! `CleanStringParser`.

use std::sync::LazyLock;

use fancy_regex::Regex;

static CLEAN_DATE_TIMES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)(.+[^_\,\.\(\)\[\]\-])[_\.\(\)\[\]\-](19[0-9]{2}|20[0-9]{2})(?![0-9]+|\W[0-9]{2}\W[0-9]{2})([ _\,\.\(\)\[\]\-][^0-9]|).*(19[0-9]{2}|20[0-9]{2})*",
        r"(?i)(.+[^_\,\.\(\)\[\]\-])[ _\.\(\)\[\]\-]+(19[0-9]{2}|20[0-9]{2})(?![0-9]+|\W[0-9]{2}\W[0-9]{2})([ _\,\.\(\)\[\]\-][^0-9]|).*(19[0-9]{2}|20[0-9]{2})*",
    ]
    .into_iter()
    .map(crate::re)
    .collect()
});

static CLEAN_STRINGS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)^\s*(?<cleaned>.+?)[ _\,\.\(\)\[\]\-](3d|sbs|tab|hsbs|htab|mvc|HDR|HDC|UHD|UltraHD|4k|ac3|dts|custom|dc|divx|divx5|dsr|dsrip|dutch|dvd|dvdrip|dvdscr|dvdscreener|screener|dvdivx|cam|fragment|fs|hdtv|hdrip|hdtvrip|internal|limited|multi|subs|ntsc|ogg|ogm|pal|pdtv|proper|repack|rerip|retail|cd[1-9]|r5|bd5|bd|se|svcd|swedish|german|read.nfo|nfofix|unrated|ws|web-dl|telesync|ts|telecine|tc|brrip|bdrip|480p|480i|576p|576i|720p|720i|1080p|1080i|2160p|hrhd|hrhdtv|hddvd|bluray|blu-ray|x264|x265|h264|h265|xvid|xvidvd|xxx|www.www|AAC|DTS)(?=[ _\,\.\(\)\[\]\-]|$)",
        r"(?i)^\s*(?<cleaned>.+?)((\s*\[[^\]]+\]\s*)+)(\.[^\s]+)?$",
        r"(?i)^\s*(?<cleaned>.+?)\WE[0-9]+(-|~)E?[0-9]+(\W|$)",
        r"(?i)^\s*\[[^\]]+\](?!\.\w+$)\s*(?<cleaned>.+)",
        r"(?i)^\s*(?<cleaned>.+?)\s+-\s+[0-9]+\s*$",
        r"(?i)^\s*(?<cleaned>.+?)(([-._ ](trailer|sample))|-(scene|clip|behindthescenes|deleted|deletedscene|featurette|short|interview|other|extra))$",
    ]
    .into_iter()
    .map(crate::re)
    .collect()
});

/// A name with the year split out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameAndYear {
    pub name: String,
    pub year: Option<i32>,
}

/// Split a trailing release year off a name: `"Heat (1995)"` gives
/// `("Heat", 1995)`. Names without a year come back unchanged.
#[must_use]
pub fn clean_date_time(name: &str) -> NameAndYear {
    for re in CLEAN_DATE_TIMES.iter() {
        let Ok(Some(c)) = re.captures(name) else {
            continue;
        };
        if let (Some(n), Some(y)) = (c.get(1), c.get(2))
            && let Ok(year) = y.as_str().parse()
        {
            return NameAndYear {
                name: n.as_str().trim_end().to_owned(),
                year: Some(year),
            };
        }
    }
    NameAndYear {
        name: name.to_owned(),
        year: None,
    }
}

/// Strip quality tags, release groups and similar noise. Returns `None` when
/// nothing needed cleaning.
#[must_use]
pub fn clean_string(name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let mut current = name.to_owned();
    let mut cleaned = false;
    for re in CLEAN_STRINGS.iter() {
        if let Ok(Some(c)) = re.captures(&current)
            && let Some(m) = c.name("cleaned")
        {
            current = m.as_str().trim().to_owned();
            cleaned = true;
        }
    }
    cleaned.then_some(current)
}
