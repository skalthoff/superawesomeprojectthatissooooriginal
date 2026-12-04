//! What a video's versions are called in the "Version" menu, as Jellyfin
//! 12.4 names them: each file's name without what all the versions' names
//! share (`Movie (2012) - 2160p.mkv` next to `Movie (2012).mkv` is `2160p`),
//! with `/3D` added for 3D files.

/// Characters that separate words in file names.
fn is_sep(c: char) -> bool {
    matches!(c, ' ' | '-' | '_' | '.' | '(' | ')' | '[' | ']')
}

/// Whether the char at `j` separates words. A dot inside a number
/// (`S01E04.1080p` read as `04.1080`) does not, as upstream's split keeps it.
fn sep_at(s: &[char], j: usize) -> bool {
    let c = s[j];
    if c == '.'
        && j > 0
        && s[j - 1].is_ascii_digit()
        && s.get(j + 1).is_some_and(char::is_ascii_digit)
    {
        return false;
    }
    is_sep(c)
}

/// Whether `i` (a char index) falls between two words of `s`.
fn is_break(s: &[char], i: usize) -> bool {
    i == 0 || i >= s.len() || sep_at(s, i - 1) || sep_at(s, i)
}

/// Each version's name, from the file names without extension (`stems`,
/// in the order the versions are listed).
#[must_use]
pub fn version_names(stems: &[&str]) -> Vec<String> {
    if stems.len() < 2 {
        return stems.iter().map(|s| (*s).to_owned()).collect();
    }
    let chars: Vec<Vec<char>> = stems.iter().map(|s| s.chars().collect()).collect();
    let shortest = chars.iter().map(Vec::len).min().unwrap_or(0);
    let mut shared = (0..shortest)
        .take_while(|&i| {
            let c = chars[0][i].to_lowercase().next();
            chars.iter().all(|s| s[i].to_lowercase().next() == c)
        })
        .count();
    // Back off to a word break in every name.
    while shared > 0 && !chars.iter().all(|s| is_break(s, shared)) {
        shared -= 1;
    }
    chars
        .iter()
        .zip(stems)
        .map(|(c, stem)| {
            let rest: String = c[shared..].iter().collect();
            let rest = rest.trim_start_matches([' ', '-', '_', '.']);
            if rest.is_empty() {
                (*stem).to_owned()
            } else {
                rest.to_owned()
            }
        })
        .collect()
}

/// Whether a video's path marks it as 3D (`Movie.3D.SBS.mkv`,
/// `Movie [HSBS].mkv`). Upstream's `Format3DParser` rules.
#[must_use]
pub fn is_3d(path: &str) -> bool {
    const RULES: [(Option<&str>, &str); 12] = [
        (Some("3d"), "hsbs"),
        (Some("3d"), "sbs"),
        (Some("3d"), "htab"),
        (Some("3d"), "tab"),
        (None, "fsbs"),
        (None, "hsbs"),
        (None, "sbs"),
        (None, "ftab"),
        (None, "htab"),
        (None, "tab"),
        (None, "sbs3d"),
        (None, "mvc"),
    ];
    let is_delim = |c: char| matches!(c, '(' | ')' | '-' | '.' | '_' | '[' | ']' | ' ');
    // Upstream's split: the last piece loses its final character.
    let mut tokens: Vec<&str> = Vec::new();
    let mut rest = path;
    while !rest.is_empty() {
        match rest.find(is_delim) {
            Some(i) => {
                tokens.push(&rest[..i]);
                rest = &rest[i + 1..];
            }
            None => {
                let end = rest.char_indices().last().map_or(0, |(i, _)| i);
                tokens.push(&rest[..end]);
                break;
            }
        }
    }
    RULES.iter().any(|(preceding, token)| {
        let start = match preceding {
            None => 0,
            Some(p) => match tokens.iter().position(|t| t.eq_ignore_ascii_case(p)) {
                Some(i) => i + 1,
                None => return false,
            },
        };
        tokens[start..]
            .iter()
            .any(|t| t.eq_ignore_ascii_case(token))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names Jellyfin 12.4 gives the same files (checked against a real
    /// server, 2026-12-04).
    #[test]
    fn names_match_jellyfin() {
        let cases: [(&[&str], &[&str]); 12] = [
            (
                &[
                    "Ted (2012)",
                    "Ted (2012) - 2160p",
                    "Ted (2012) - 1080p",
                    "Ted (2012) - Unrated Edition",
                ],
                &["Ted (2012)", "2160p", "1080p", "Unrated Edition"],
            ),
            (
                &["Alpha Extended (2001)", "Alpha (2001)"],
                &["Extended (2001)", "(2001)"],
            ),
            (
                &["Delta (2005) - 1080p", "Delta (2005) - 720p"],
                &["1080p", "720p"],
            ),
            (
                &["Gamma (2004)", "Gamma (2004) [4K]"],
                &["Gamma (2004)", "[4K]"],
            ),
            (
                &["Eps (2006)", "Eps (2006).3D.SBS"],
                &["Eps (2006)", "3D.SBS"],
            ),
            (
                &["Show S01E01 - 1080p", "Show S01E01 - 720p"],
                &["1080p", "720p"],
            ),
            (
                &["Show (2020) S01E03", "Show (2020) S01E03 - Director's Cut"],
                &["Show (2020) S01E03", "Director's Cut"],
            ),
            (
                &["Show.S01E04.1080p", "Show.S01E04.720p"],
                &["S01E04.1080p", "S01E04.720p"],
            ),
            (&["S01E05", "S01E05 - 4K"], &["S01E05", "4K"]),
            (&["Foo S01E07 Bar", "Foo S01E07 Baz"], &["Bar", "Baz"]),
            (
                &["Show.S01E08.Name.1080p", "Show.S01E08.Name.720p"],
                &["1080p", "720p"],
            ),
            (
                &["Show_S01E10_1080p", "Show_S01E10_720p"],
                &["1080p", "720p"],
            ),
        ];
        for (stems, want) in cases {
            assert_eq!(version_names(stems), want, "{stems:?}");
        }
        assert_eq!(version_names(&["Solo (2018)"]), ["Solo (2018)"]);
    }

    #[test]
    fn three_d() {
        assert!(is_3d("/m/Eps (2006)/Eps (2006).3D.SBS.mkv"));
        assert!(is_3d("/m/Avatar (2009)/Avatar (2009) [HSBS].mkv"));
        assert!(is_3d("/m/x/Movie.mvc.mkv"));
        assert!(!is_3d("/m/Eps (2006)/Eps (2006).mkv"));
        assert!(!is_3d("/m/Tabula Rasa (2015)/Tabula Rasa (2015).mkv"));
    }
}
