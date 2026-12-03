//! Static localisation tables used by the setup wizard and metadata settings.
//!
//! The data files are taken from upstream Jellyfin so clients see the same
//! lists they do today.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

/// A language, as returned by `/Localization/Cultures`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Culture {
    pub name: String,
    pub display_name: String,
    #[serde(rename = "TwoLetterISOLanguageName")]
    pub two_letter_iso_language_name: String,
    #[serde(rename = "ThreeLetterISOLanguageName")]
    pub three_letter_iso_language_name: Option<String>,
    #[serde(rename = "ThreeLetterISOLanguageNames")]
    pub three_letter_iso_language_names: Vec<String>,
}

/// A country, as returned by `/Localization/Countries`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Country {
    pub name: String,
    pub display_name: String,
    #[serde(rename = "TwoLetterISORegionName")]
    pub two_letter_iso_region_name: String,
    #[serde(rename = "ThreeLetterISORegionName")]
    pub three_letter_iso_region_name: String,
}

/// A UI language choice, as returned by `/Localization/Options`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct LocalizationOption {
    pub name: String,
    pub value: String,
}

static CULTURES: LazyLock<Vec<Culture>> =
    LazyLock::new(|| parse_cultures(include_str!("localization/iso6392.txt")));

static COUNTRIES: LazyLock<Vec<Country>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("localization/countries.json"))
        .expect("bundled countries.json is valid")
});

static OPTIONS: LazyLock<Vec<LocalizationOption>> = LazyLock::new(|| {
    include_str!("localization/options.txt")
        .lines()
        .filter_map(|line| line.split_once('|'))
        .map(|(name, value)| LocalizationOption {
            name: name.to_owned(),
            value: value.to_owned(),
        })
        .collect()
});

/// All known languages that have a two-letter code.
#[must_use]
pub fn cultures() -> &'static [Culture] {
    &CULTURES
}

/// All known countries.
#[must_use]
pub fn countries() -> &'static [Country] {
    &COUNTRIES
}

/// UI languages the web client ships translations for.
#[must_use]
pub fn options() -> &'static [LocalizationOption] {
    &OPTIONS
}

/// Parse the ISO 639-2 table: `T|B|two|English name|French name` per line.
/// Mirrors upstream: entries without a display name or two-letter code are
/// skipped, and a two-letter code containing `-` becomes the culture name.
fn parse_cultures(text: &str) -> Vec<Culture> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| {
            let parts: Vec<&str> = line.split('|').collect();
            if parts.len() != 5 {
                return None;
            }
            let display = parts[3].trim();
            let two = parts[2].trim();
            if display.is_empty() || two.is_empty() {
                return None;
            }
            let name = if two.contains('-') { two } else { display };
            let three: Vec<String> = if parts[1].trim().is_empty() {
                vec![parts[0].to_owned()]
            } else {
                vec![parts[0].to_owned(), parts[1].to_owned()]
            };
            Some(Culture {
                name: name.to_owned(),
                display_name: display.to_owned(),
                two_letter_iso_language_name: two.to_owned(),
                three_letter_iso_language_name: three.first().cloned(),
                three_letter_iso_language_names: three,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_load() {
        assert!(
            cultures()
                .iter()
                .any(|c| c.two_letter_iso_language_name == "en")
        );
        assert!(
            countries()
                .iter()
                .any(|c| c.two_letter_iso_region_name == "US")
        );
        assert!(options().iter().any(|o| o.value == "en-US"));
    }

    #[test]
    fn german_has_both_three_letter_codes() {
        let de = cultures()
            .iter()
            .find(|c| c.two_letter_iso_language_name == "de")
            .unwrap();
        assert_eq!(de.three_letter_iso_language_names, vec!["deu", "ger"]);
    }
}
