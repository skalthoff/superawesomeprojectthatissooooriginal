//! Album facts rolled up from their tracks, as upstream's
//! `AlbumMetadataService` and `MetadataService.UpdateMetadataFromChildren`
//! do it.

use chrono::NaiveDate;

/// What an album needs to know about one of its tracks. Give tracks in
/// disc and track order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackFacts {
    pub album: Option<String>,
    pub artists: Vec<String>,
    pub album_artists: Vec<String>,
    pub genres: Vec<String>,
    pub year: Option<i32>,
    pub premiere_date: Option<NaiveDate>,
    pub run_time_ticks: Option<i64>,
    /// Jellyfin provider name to id.
    pub provider_ids: Vec<(String, String)>,
}

/// What an album takes from its tracks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AlbumFacts {
    /// The first album tag among the tracks.
    pub name: Option<String>,
    /// Most frequent first.
    pub artists: Vec<String>,
    /// Most frequent first.
    pub album_artists: Vec<String>,
    pub genres: Vec<String>,
    pub year: Option<i32>,
    pub premiere_date: Option<NaiveDate>,
    /// Sum of the tracks' runtimes.
    pub run_time_ticks: Option<i64>,
    /// `MusicBrainzAlbum`, `MusicBrainzReleaseGroup` and
    /// `MusicBrainzAlbumArtist`, each the value most tracks agree on.
    pub provider_ids: Vec<(&'static str, String)>,
}

/// Names grouped ignoring case, most frequent first; ties keep the order
/// they first appeared in (LINQ's `OrderByDescending` is stable).
fn by_frequency<'a>(names: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut groups: Vec<(String, String, usize)> = Vec::new();
    for n in names {
        let key = n.to_lowercase();
        match groups.iter_mut().find(|g| g.0 == key) {
            Some(g) => g.2 += 1,
            None => groups.push((key, n.clone(), 1)),
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.2));
    groups.into_iter().map(|g| g.1).collect()
}

/// The most common value of a provider id across tracks, where tracks
/// without one count as a group too (as upstream groups nulls).
fn common_id(tracks: &[TrackFacts], provider: &str) -> Option<String> {
    let mut groups: Vec<(Option<&str>, usize)> = Vec::new();
    for t in tracks {
        let v = t
            .provider_ids
            .iter()
            .find(|(k, _)| k == provider)
            .map(|(_, v)| v.as_str());
        match groups.iter_mut().find(|g| g.0 == v) {
            Some(g) => g.1 += 1,
            None => groups.push((v, 1)),
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.1));
    groups
        .first()
        .and_then(|g| g.0)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

#[must_use]
pub fn album_from_tracks(tracks: &[TrackFacts]) -> AlbumFacts {
    let name = tracks
        .iter()
        .find_map(|t| t.album.as_ref().filter(|a| !a.is_empty()).cloned());
    let mut genres: Vec<String> = Vec::new();
    for g in tracks.iter().flat_map(|t| &t.genres) {
        if !genres.iter().any(|x| x.to_lowercase() == g.to_lowercase()) {
            genres.push(g.clone());
        }
    }
    let premiere_date = tracks.iter().filter_map(|t| t.premiere_date).min();
    let year = premiere_date
        .map(|d| chrono::Datelike::year(&d))
        .or_else(|| {
            tracks
                .iter()
                .filter_map(|t| t.year)
                .filter(|&y| y > 0)
                .min()
        });
    let runtimes: Vec<i64> = tracks.iter().filter_map(|t| t.run_time_ticks).collect();
    let mut provider_ids = Vec::new();
    for p in [
        "MusicBrainzAlbum",
        "MusicBrainzReleaseGroup",
        "MusicBrainzAlbumArtist",
        "Barcode",
    ] {
        if let Some(v) = common_id(tracks, p) {
            provider_ids.push((p, v));
        }
    }
    AlbumFacts {
        name,
        artists: by_frequency(tracks.iter().flat_map(|t| &t.artists)),
        album_artists: by_frequency(tracks.iter().flat_map(|t| &t.album_artists)),
        genres,
        year,
        premiere_date,
        run_time_ticks: (!runtimes.is_empty()).then(|| runtimes.iter().sum()),
        provider_ids,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(
        album: &str,
        artists: &[&str],
        album_artists: &[&str],
        mb: Option<&str>,
    ) -> TrackFacts {
        TrackFacts {
            album: (!album.is_empty()).then(|| album.to_owned()),
            artists: artists.iter().map(|s| (*s).to_owned()).collect(),
            album_artists: album_artists.iter().map(|s| (*s).to_owned()).collect(),
            genres: vec!["Rock".into()],
            year: Some(1996),
            premiere_date: None,
            run_time_ticks: Some(100),
            provider_ids: mb
                .map(|m| vec![("MusicBrainzAlbum".to_owned(), m.to_owned())])
                .unwrap_or_default(),
        }
    }

    #[test]
    fn compilation() {
        let tracks = [
            track("", &["A"], &["Various Artists"], Some("x")),
            track("Hits", &["B", "a"], &["Various Artists"], Some("x")),
            track("Hits", &["B"], &["various artists"], None),
        ];
        let a = album_from_tracks(&tracks);
        assert_eq!(a.name.as_deref(), Some("Hits"));
        assert_eq!(a.artists, ["A", "B"]);
        assert_eq!(a.album_artists, ["Various Artists"]);
        assert_eq!(a.genres, ["Rock"]);
        assert_eq!(a.year, Some(1996));
        assert_eq!(a.run_time_ticks, Some(300));
        assert_eq!(a.provider_ids, [("MusicBrainzAlbum", "x".to_owned())]);
    }

    #[test]
    fn untagged_majority_wins_over_an_id() {
        let tracks = [
            track("X", &[], &[], Some("x")),
            track("X", &[], &[], None),
            track("X", &[], &[], None),
        ];
        assert!(album_from_tracks(&tracks).provider_ids.is_empty());
        assert_eq!(album_from_tracks(&[]), AlbumFacts::default());
    }
}
