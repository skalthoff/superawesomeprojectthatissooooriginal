//! Library item kinds, named as Jellyfin names them.

use std::fmt;
use std::str::FromStr;

/// The kinds of library item this server produces. The string form is
/// Jellyfin's `BaseItemKind`, which clients see as an item's `Type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    AggregateFolder,
    UserRootFolder,
    CollectionFolder,
    Folder,
    Movie,
    Series,
    Season,
    Episode,
    Video,
    Trailer,
    BoxSet,
    MusicArtist,
    MusicAlbum,
    Audio,
    Playlist,
    UserView,
    Person,
    Genre,
    MusicGenre,
    Studio,
}

impl ItemKind {
    const ALL: [Self; 20] = [
        Self::AggregateFolder,
        Self::UserRootFolder,
        Self::CollectionFolder,
        Self::Folder,
        Self::Movie,
        Self::Series,
        Self::Season,
        Self::Episode,
        Self::Video,
        Self::Trailer,
        Self::BoxSet,
        Self::MusicArtist,
        Self::MusicAlbum,
        Self::Audio,
        Self::Playlist,
        Self::UserView,
        Self::Person,
        Self::Genre,
        Self::MusicGenre,
        Self::Studio,
    ];

    /// Jellyfin's `BaseItemKind` name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AggregateFolder => "AggregateFolder",
            Self::UserRootFolder => "UserRootFolder",
            Self::CollectionFolder => "CollectionFolder",
            Self::Folder => "Folder",
            Self::Movie => "Movie",
            Self::Series => "Series",
            Self::Season => "Season",
            Self::Episode => "Episode",
            Self::Video => "Video",
            Self::Trailer => "Trailer",
            Self::BoxSet => "BoxSet",
            Self::MusicArtist => "MusicArtist",
            Self::MusicAlbum => "MusicAlbum",
            Self::Audio => "Audio",
            Self::Playlist => "Playlist",
            Self::UserView => "UserView",
            Self::Person => "Person",
            Self::Genre => "Genre",
            Self::MusicGenre => "MusicGenre",
            Self::Studio => "Studio",
        }
    }

    /// The .NET type name Jellyfin hashes into item ids (see
    /// [`crate::id::JfId::for_item`]) and stores in its database.
    #[must_use]
    pub const fn type_full_name(self) -> &'static str {
        match self {
            Self::AggregateFolder => "MediaBrowser.Controller.Entities.AggregateFolder",
            Self::UserRootFolder => "MediaBrowser.Controller.Entities.UserRootFolder",
            Self::CollectionFolder => "MediaBrowser.Controller.Entities.CollectionFolder",
            Self::Folder => "MediaBrowser.Controller.Entities.Folder",
            Self::Movie => "MediaBrowser.Controller.Entities.Movies.Movie",
            Self::Series => "MediaBrowser.Controller.Entities.TV.Series",
            Self::Season => "MediaBrowser.Controller.Entities.TV.Season",
            Self::Episode => "MediaBrowser.Controller.Entities.TV.Episode",
            Self::Video => "MediaBrowser.Controller.Entities.Video",
            Self::Trailer => "MediaBrowser.Controller.Entities.Trailer",
            Self::BoxSet => "MediaBrowser.Controller.Entities.Movies.BoxSet",
            Self::MusicArtist => "MediaBrowser.Controller.Entities.Audio.MusicArtist",
            Self::MusicAlbum => "MediaBrowser.Controller.Entities.Audio.MusicAlbum",
            Self::Audio => "MediaBrowser.Controller.Entities.Audio.Audio",
            Self::Playlist => "MediaBrowser.Controller.Playlists.Playlist",
            Self::UserView => "MediaBrowser.Controller.Entities.UserView",
            Self::Person => "MediaBrowser.Controller.Entities.Person",
            Self::Genre => "MediaBrowser.Controller.Entities.Genre",
            Self::MusicGenre => "MediaBrowser.Controller.Entities.Audio.MusicGenre",
            Self::Studio => "MediaBrowser.Controller.Entities.Studio",
        }
    }

    /// The kind for a .NET type name from Jellyfin's database.
    #[must_use]
    pub fn from_type_full_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.type_full_name() == name)
    }

    /// Whether items of this kind contain other items.
    #[must_use]
    pub const fn is_folder(self) -> bool {
        matches!(
            self,
            Self::AggregateFolder
                | Self::UserRootFolder
                | Self::CollectionFolder
                | Self::Folder
                | Self::Series
                | Self::Season
                | Self::BoxSet
                | Self::MusicArtist
                | Self::MusicAlbum
                | Self::Playlist
                | Self::UserView
        )
    }

    /// Jellyfin's `MediaType` for playable kinds.
    #[must_use]
    pub const fn media_type(self) -> Option<&'static str> {
        match self {
            Self::Movie | Self::Episode | Self::Video | Self::Trailer => Some("Video"),
            Self::Audio => Some("Audio"),
            _ => None,
        }
    }
}

impl fmt::Display for ItemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ItemKind {
    type Err = UnknownKind;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str().eq_ignore_ascii_case(s))
            .ok_or(UnknownKind)
    }
}

/// A string that names no [`ItemKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown item kind")]
pub struct UnknownKind;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for k in ItemKind::ALL {
            assert_eq!(k.as_str().parse::<ItemKind>(), Ok(k));
            assert_eq!(ItemKind::from_type_full_name(k.type_full_name()), Some(k));
        }
    }
}

/// How a video is stored on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoType {
    VideoFile,
    Dvd,
    BluRay,
}

impl VideoType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VideoFile => "VideoFile",
            Self::Dvd => "Dvd",
            Self::BluRay => "BluRay",
        }
    }
}

/// An item as the scanner found it on disk: structure and file facts, no
/// downloaded metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct ScannedItem {
    pub id: crate::id::JfId,
    pub kind: ItemKind,
    pub parent_id: Option<crate::id::JfId>,
    pub library_id: crate::id::JfId,
    pub series_id: Option<crate::id::JfId>,
    pub season_id: Option<crate::id::JfId>,
    pub owner_id: Option<crate::id::JfId>,
    pub primary_version_id: Option<crate::id::JfId>,
    /// For tracks: the album folder they sit in (maybe a few folders up,
    /// for multi-disc albums).
    pub album_id: Option<crate::id::JfId>,
    /// Jellyfin `ExtraType` name, e.g. `Trailer`.
    pub extra_type: Option<&'static str>,
    pub name: String,
    pub path: Option<String>,
    pub is_virtual: bool,
    pub video_type: Option<VideoType>,
    /// Further parts of a multi-part (cd1/cd2) video.
    pub additional_parts: Vec<String>,
    pub production_year: Option<i32>,
    pub premiere_date: Option<chrono::NaiveDate>,
    pub index_number: Option<i32>,
    pub index_number_end: Option<i32>,
    pub parent_index_number: Option<i32>,
    pub container: Option<String>,
    pub size: Option<u64>,
    pub file_modified_at: Option<chrono::DateTime<chrono::Utc>>,
    /// A video sharing its folder with other items, so folder-wide files
    /// (`poster.jpg`, `movie.nfo`) are not its own.
    pub in_mixed_folder: bool,
}

impl ScannedItem {
    /// A bare item; fill in the rest with struct update syntax.
    #[must_use]
    pub fn new(
        id: crate::id::JfId,
        kind: ItemKind,
        library_id: crate::id::JfId,
        name: impl Into<String>,
    ) -> Self {
        Self {
            id,
            kind,
            parent_id: None,
            library_id,
            series_id: None,
            season_id: None,
            owner_id: None,
            primary_version_id: None,
            album_id: None,
            extra_type: None,
            name: name.into(),
            path: None,
            is_virtual: false,
            video_type: None,
            additional_parts: Vec::new(),
            production_year: None,
            premiere_date: None,
            index_number: None,
            index_number_end: None,
            parent_index_number: None,
            container: None,
            size: None,
            file_modified_at: None,
            in_mixed_folder: false,
        }
    }
}

/// Jellyfin's sort name (`BaseItem.GetSortName` with the default server
/// settings): lowercased, the words "the", "a" and "an" dropped, some
/// punctuation removed or turned into spaces, numbers zero-padded to ten
/// digits and accents removed. `The 10th Kingdom` gives `0000000010th kingdom`.
///
/// Upstream also transliterates non-Latin scripts; that is not done here.
#[must_use]
pub fn sort_name(name: &str) -> String {
    let mut s = name.trim().to_lowercase();
    for word in ["the", "a", "an"] {
        if let Some(rest) = s.strip_prefix(&format!("{word} ")) {
            s = rest.to_owned();
        }
        s = s.replace(&format!(" {word} "), " ");
        if let Some(rest) = s.strip_suffix(&format!(" {word}")) {
            s = rest.to_owned();
        }
    }
    s.retain(|c| !matches!(c, ',' | '&' | '-' | '{' | '}' | '\''));
    let s = s.replace(['.', '+', '%'], " ");

    let mut out = String::with_capacity(s.len() + 16);
    let mut digits = String::new();
    let flush = |out: &mut String, digits: &mut String| {
        if !digits.is_empty() {
            for _ in digits.chars().count()..10 {
                out.push('0');
            }
            out.push_str(digits);
            digits.clear();
        }
    };
    for c in s.chars() {
        if c.is_numeric() {
            digits.push(c);
        } else {
            flush(&mut out, &mut digits);
            out.push(c);
        }
    }
    flush(&mut out, &mut digits);
    remove_diacritics(&out)
}

fn remove_diacritics(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    use unicode_normalization::char::is_combining_mark;
    s.nfd().filter(|c| !is_combining_mark(*c)).nfc().collect()
}

#[cfg(test)]
mod sort_tests {
    use super::sort_name;

    #[test]
    fn sort_names_match_jellyfin() {
        assert_eq!(sort_name("The 10th Kingdom"), "0000000010th kingdom");
        assert_eq!(sort_name("Alien"), "alien");
        assert_eq!(sort_name("Tom & Jerry"), "tom  jerry");
        assert_eq!(sort_name("Amélie"), "amelie");
        assert_eq!(sort_name("Mr. Robot"), "mr  robot");
        assert_eq!(sort_name("A"), "a");
    }
}
