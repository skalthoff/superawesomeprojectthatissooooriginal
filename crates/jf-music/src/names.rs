//! Artist and genre names: splitting multi-artist tags and the ids
//! Jellyfin gives artists and genres that exist only by name.

use jf_core::id::JfId;
use jf_core::item::ItemKind;

/// How a library splits artist and genre tags, from Jellyfin's
/// `LibraryOptions`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagOptions {
    /// Read the `ARTISTS` and `ALBUMARTISTS` tags before `ARTIST` and
    /// `ALBUMARTIST` (`PreferNonstandardArtistsTag`).
    pub prefer_nonstandard_artists_tag: bool,
    /// Also split values on these characters (`UseCustomTagDelimiters` and
    /// `CustomTagDelimiters`); empty means off, Jellyfin's default.
    pub delimiters: Vec<char>,
    /// Names never split, such as `AC/DC` (`DelimiterWhitelist`).
    pub whitelist: Vec<String>,
}

impl TagOptions {
    /// Read the relevant keys of a Jellyfin `LibraryOptions` object.
    #[must_use]
    pub fn from_library_options(o: &serde_json::Value) -> Self {
        let strings = |key: &str| -> Vec<String> {
            o.get(key)
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        let flag = |key: &str| o.get(key).and_then(serde_json::Value::as_bool) == Some(true);
        let delimiters = if flag("UseCustomTagDelimiters") {
            let given = strings("CustomTagDelimiters");
            if o.get("CustomTagDelimiters").is_some() {
                given.iter().filter_map(|s| s.chars().next()).collect()
            } else {
                vec!['/', '|', ';', '\\']
            }
        } else {
            Vec::new()
        };
        Self {
            prefer_nonstandard_artists_tag: flag("PreferNonstandardArtistsTag"),
            delimiters,
            whitelist: strings("DelimiterWhitelist"),
        }
    }

    /// Split one tag value into names: on NUL (the multi-value separator
    /// several tag formats use), then on the custom delimiters if enabled.
    /// Trimmed, empty names dropped, duplicates (ignoring case) dropped.
    #[must_use]
    pub fn split<'a>(&self, values: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for value in values {
            for part in value.split('\0') {
                if self.delimiters.is_empty() {
                    push_name(&mut out, part);
                } else {
                    for name in self.split_custom(part) {
                        push_name(&mut out, &name);
                    }
                }
            }
        }
        out
    }

    /// Port of upstream's `SplitWithCustomDelimiter`: whitelisted names
    /// come out whole and first, the rest is split.
    fn split_custom(&self, value: &str) -> Vec<String> {
        let mut items = Vec::new();
        let mut rest = value.to_owned();
        for w in self.whitelist.iter().filter(|w| !w.trim().is_empty()) {
            let replaced = replace_ignore_case(&rest, w);
            if replaced != rest {
                items.push(w.clone());
                rest = replaced;
            }
        }
        items.extend(
            rest.split(|c| self.delimiters.contains(&c))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        );
        items
    }
}

fn replace_ignore_case(haystack: &str, needle: &str) -> String {
    let lower_h = haystack.to_lowercase();
    let lower_n = needle.to_lowercase();
    // Lowercasing can change byte lengths outside ASCII; fall back to an
    // exact match there.
    if lower_h.len() != haystack.len() || lower_n.len() != needle.len() {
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

fn push_name(out: &mut Vec<String>, name: &str) {
    let name = name.trim();
    if !name.is_empty() && !out.iter().any(|n| n.to_lowercase() == name.to_lowercase()) {
        out.push(name.to_owned());
    }
}

/// Characters upstream's `GetValidFilename` turns into spaces.
fn is_invalid_filename_char(c: char) -> bool {
    matches!(c, '"' | '<' | '>' | '|' | ':' | '*' | '?' | '\\' | '/') || (c as u32) < 32
}

/// The id Jellyfin gives a by-name item: MD5 of the type name and its
/// metadata folder `metadata\<folder>\<name>`, lowercased. Port of
/// `MusicArtist.GetPath` / `MusicGenre.GetPath` and
/// `LibraryManager.GetItemByNameId` with the default
/// `EnableNormalizedItemByNameIds`.
fn by_name_id(kind: ItemKind, folder: &str, name: &str) -> JfId {
    let valid: String = name
        .chars()
        .map(|c| if is_invalid_filename_char(c) { ' ' } else { c })
        .collect();
    let valid = valid.trim().trim_end_matches('.');
    JfId::for_item(
        kind.type_full_name(),
        &format!("metadata\\{folder}\\{valid}"),
        true,
    )
}

/// The id of the by-name artist item for `name`.
#[must_use]
pub fn artist_id(name: &str) -> JfId {
    by_name_id(ItemKind::MusicArtist, "artists", name)
}

/// The id of the by-name music genre item for `name`.
#[must_use]
pub fn music_genre_id(name: &str) -> JfId {
    by_name_id(ItemKind::MusicGenre, "MusicGenre", name)
}

/// The key artists are matched on: names differing only in case are one
/// artist, as their by-name ids are equal.
#[must_use]
pub fn match_key(name: &str) -> String {
    name.trim().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn by_name_ids_match_jellyfin() {
        // .NET: new Guid(MD5(UTF-16LE(type.FullName + key.ToLowerInvariant())))
        // with key "metadata\artists\<name>".
        let expected = JfId::for_item(
            "MediaBrowser.Controller.Entities.Audio.MusicArtist",
            "metadata\\artists\\weezer",
            false,
        );
        assert_eq!(artist_id("Weezer"), expected);
        assert_eq!(artist_id("WEEZER "), expected);
        // Invalid file name characters become spaces, a trailing dot goes.
        assert_eq!(artist_id("AC/DC"), artist_id("AC DC"));
        assert_eq!(artist_id("R.E.M."), artist_id("r.e.m"));
        assert_ne!(artist_id("Björk"), artist_id("Bjork"));
        assert_eq!(
            music_genre_id("Rock"),
            JfId::for_item(
                "MediaBrowser.Controller.Entities.Audio.MusicGenre",
                "metadata\\musicgenre\\rock",
                false
            )
        );
    }

    #[test]
    fn splitting() {
        let plain = TagOptions::default();
        assert_eq!(
            plain.split(["A\0B", " a ", "C/D"]),
            ["A", "B", "C/D"].map(String::from)
        );
        let custom = TagOptions::from_library_options(&serde_json::json!({
            "UseCustomTagDelimiters": true,
            "DelimiterWhitelist": ["AC/DC"],
        }));
        assert_eq!(custom.delimiters, ['/', '|', ';', '\\']);
        assert_eq!(
            custom.split(["Foo; ac/dc / Bar"]),
            ["AC/DC", "Foo", "Bar"].map(String::from)
        );
        let chosen = TagOptions::from_library_options(&serde_json::json!({
            "UseCustomTagDelimiters": true,
            "CustomTagDelimiters": [";"],
            "PreferNonstandardArtistsTag": true,
        }));
        assert_eq!(chosen.delimiters, [';']);
        assert!(chosen.prefer_nonstandard_artists_tag);
        assert_eq!(chosen.split(["A/B; C"]), ["A/B", "C"].map(String::from));
    }
}
