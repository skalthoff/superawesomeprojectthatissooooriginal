//! String ordering that approximates .NET's culture-aware comparison (ICU
//! root collation), which upstream uses to sort file names. Only ordering
//! matters here: it decides which file becomes the primary version.

use std::cmp::Ordering;

/// ICU puts whitespace first, then punctuation and symbols (in this order),
/// then digits, then letters case-insensitively.
const PUNCTUATION: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";

fn class(c: char) -> (u8, u32) {
    if c.is_whitespace() {
        (0, c as u32)
    } else if let Some(i) = PUNCTUATION.find(c) {
        (1, i as u32)
    } else if c.is_ascii_digit() {
        (2, c as u32)
    } else if c.is_alphanumeric() {
        let lower = c.to_lowercase().next().unwrap_or(c);
        (4, lower as u32)
    } else {
        (3, c as u32)
    }
}

/// Culture-style comparison: primary differences first, then lowercase
/// before uppercase, then ordinal.
pub(crate) fn compare(a: &str, b: &str) -> Ordering {
    let primary = a.chars().map(class).cmp(b.chars().map(class));
    primary
        .then_with(|| {
            // ICU tertiary strength: lowercase sorts before uppercase.
            a.chars()
                .map(char::is_uppercase)
                .cmp(b.chars().map(char::is_uppercase))
        })
        .then_with(|| a.cmp(b))
}

enum Chunk<'a> {
    Digits(&'a str),
    Text(&'a str),
}

fn chunks(s: &str) -> Vec<Chunk<'_>> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut digits = None;
    for (i, c) in s.char_indices() {
        let d = c.is_ascii_digit();
        if digits.is_some_and(|prev| prev != d) {
            out.push(if digits == Some(true) {
                Chunk::Digits(&s[start..i])
            } else {
                Chunk::Text(&s[start..i])
            });
            start = i;
        }
        digits = Some(d);
    }
    if start < s.len() {
        out.push(if digits == Some(true) {
            Chunk::Digits(&s[start..])
        } else {
            Chunk::Text(&s[start..])
        });
    }
    out
}

/// Like [`compare`], but runs of digits compare by value
/// (`CompareOptions.NumericOrdering`): `Movie-2` sorts before `Movie-10`.
pub(crate) fn compare_numeric(a: &str, b: &str) -> Ordering {
    let (ca, cb) = (chunks(a), chunks(b));
    for (x, y) in ca.iter().zip(&cb) {
        let o = match (x, y) {
            (Chunk::Digits(x), Chunk::Digits(y)) => {
                let (tx, ty) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                tx.len().cmp(&ty.len()).then_with(|| tx.cmp(ty))
            }
            (Chunk::Text(x), Chunk::Text(y)) => {
                // Compare only primary differences here; ties are settled
                // over the whole string below.
                x.chars().map(class).cmp(y.chars().map(class))
            }
            (Chunk::Digits(_), Chunk::Text(y)) => {
                (2u8, 0).cmp(&y.chars().next().map_or((0, 0), class))
            }
            (Chunk::Text(x), Chunk::Digits(_)) => {
                x.chars().next().map_or((0, 0), class).cmp(&(2u8, 0))
            }
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    ca.len().cmp(&cb.len()).then_with(|| compare(a, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_like_dotnet() {
        assert_eq!(compare_numeric("Movie-2", "Movie-10"), Ordering::Less);
        assert_eq!(compare("Movie [x]", "Movie A"), Ordering::Less);
        assert_eq!(compare("a", "B"), Ordering::Less);
        assert_eq!(compare("a", "A"), Ordering::Less);
        assert_eq!(compare_numeric("1080p", "720p"), Ordering::Greater);
    }
}
