//! What the engine is built from: a read-only snapshot of the library and of
//! what people played. The database layer fills these; nothing here touches
//! storage.

use chrono::{DateTime, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;

/// A library item, reduced to what recommendations look at.
#[derive(Debug, Clone)]
pub struct ItemInput {
    pub id: JfId,
    pub kind: ItemKind,
    pub parent_id: Option<JfId>,
    /// For tracks: their album, when that isn't simply the parent folder.
    pub album_id: Option<JfId>,
    pub series_id: Option<JfId>,
    pub library_id: Option<JfId>,
    pub name: String,
    pub production_year: Option<i32>,
    pub community_rating: Option<f64>,
    pub run_time_ticks: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub genres: Vec<String>,
    pub studios: Vec<String>,
    pub tags: Vec<String>,
    /// `(PersonKind, name)` in billing order, e.g. `("Director", "Agnès Varda")`.
    pub people: Vec<(String, String)>,
    pub artists: Vec<String>,
    pub album_artists: Vec<String>,
    pub album: Option<String>,
    pub collection: Option<String>,
    /// Provider name to id, as Jellyfin names providers (`Tmdb`, `MusicBrainzArtist`).
    pub provider_ids: Vec<(String, String)>,
    /// A computed embedding (audio or text), if a feature job produced one.
    pub embedding: Option<Vec<f32>>,
}

impl ItemInput {
    /// A bare item; fill in the rest with struct update syntax or
    /// [`Self::apply_metadata`].
    #[must_use]
    pub fn new(id: JfId, kind: ItemKind, name: impl Into<String>) -> Self {
        Self {
            id,
            kind,
            parent_id: None,
            album_id: None,
            series_id: None,
            library_id: None,
            name: name.into(),
            production_year: None,
            community_rating: None,
            run_time_ticks: None,
            created_at: DateTime::<Utc>::default(),
            genres: Vec::new(),
            studios: Vec::new(),
            tags: Vec::new(),
            people: Vec::new(),
            artists: Vec::new(),
            album_artists: Vec::new(),
            album: None,
            collection: None,
            provider_ids: Vec::new(),
            embedding: None,
        }
    }

    /// Read the Jellyfin-named keys of an item's `metadata` JSON: `Genres`,
    /// `Studios`, `Tags`, `People`, `Artists`, `AlbumArtists`, `Album`,
    /// `CollectionName` and `ProviderIds`.
    pub fn apply_metadata(&mut self, m: &serde_json::Value) {
        let strings = |key: &str| -> Vec<String> {
            match m.get(key) {
                Some(serde_json::Value::Array(a)) => a
                    .iter()
                    .filter_map(|v| match v {
                        serde_json::Value::String(s) => Some(s.trim().to_owned()),
                        // AlbumArtists/ArtistItems as NameIdPair objects.
                        serde_json::Value::Object(o) => o
                            .get("Name")
                            .and_then(|n| n.as_str())
                            .map(|s| s.trim().to_owned()),
                        _ => None,
                    })
                    .filter(|s| !s.is_empty())
                    .collect(),
                Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
                    vec![s.trim().to_owned()]
                }
                _ => Vec::new(),
            }
        };
        self.genres = strings("Genres");
        self.studios = strings("Studios");
        self.tags = strings("Tags");
        self.artists = strings("Artists");
        self.album_artists = {
            let a = strings("AlbumArtists");
            if a.is_empty() {
                strings("AlbumArtist")
            } else {
                a
            }
        };
        self.album = strings("Album").into_iter().next();
        self.collection = strings("CollectionName").into_iter().next();
        if let Some(serde_json::Value::Array(people)) = m.get("People") {
            self.people = people
                .iter()
                .filter_map(|p| {
                    let name = p.get("Name")?.as_str()?.trim();
                    let kind = p.get("Type").and_then(|t| t.as_str()).unwrap_or("Actor");
                    (!name.is_empty()).then(|| (kind.to_owned(), name.to_owned()))
                })
                .collect();
        }
        if let Some(serde_json::Value::Object(ids)) = m.get("ProviderIds") {
            for (k, v) in ids {
                if let Some(v) = v.as_str().filter(|v| !v.is_empty())
                    && !self.provider_ids.iter().any(|(p, _)| p == k)
                {
                    self.provider_ids.push((k.clone(), v.to_owned()));
                }
            }
        }
    }
}

/// Per-user state carried over from Jellyfin's `UserData` (play counts,
/// favourites and ratings), which is all there is for plays that predate
/// the event log.
#[derive(Debug, Clone)]
pub struct UserDataInput {
    pub user_id: JfId,
    pub item_id: JfId,
    pub played: bool,
    pub play_count: i64,
    pub last_played_at: Option<DateTime<Utc>>,
    pub is_favorite: bool,
    /// 0 to 10.
    pub rating: Option<f64>,
}

/// The playback events that matter for taste. Progress, pause and seek
/// events are left out by the loader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Start,
    Skip,
    Stop,
    Finish,
    Favorite,
    Unfavorite,
}

impl EventKind {
    /// The event name as stored in `play_events.event`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "start" => Self::Start,
            "skip" => Self::Skip,
            "stop" => Self::Stop,
            "finish" => Self::Finish,
            "favorite" => Self::Favorite,
            "unfavorite" => Self::Unfavorite,
            _ => return None,
        })
    }
}

/// One row of the play-event log.
#[derive(Debug, Clone)]
pub struct EventInput {
    pub user_id: JfId,
    pub item_id: JfId,
    pub play_session_id: Option<String>,
    pub kind: EventKind,
    pub position_ticks: Option<i64>,
    pub duration_ticks: Option<i64>,
    pub at: DateTime<Utc>,
}

/// Everything the engine is built from.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub items: Vec<ItemInput>,
    pub user_data: Vec<UserDataInput>,
    /// In any order; the engine sorts them.
    pub events: Vec<EventInput>,
    /// Playlists and their entries in order.
    pub playlists: Vec<(JfId, Vec<JfId>)>,
    /// What the rest of the world listens to (ListenBrainz).
    pub world: WorldInput,
    /// What users listen to elsewhere (linked Spotify/Tidal accounts).
    pub streaming: Vec<StreamingSignal>,
}

/// One thing a user's linked streaming account says they like.
#[derive(Debug, Clone)]
pub struct StreamingSignal {
    pub user: JfId,
    /// `top_tracks_short|medium|long`, `top_artists_short|medium|long`,
    /// `recent`, `saved`, `followed_artist`, `collection_track`,
    /// `collection_artist`.
    pub kind: String,
    /// 0 = first in the service's list.
    pub rank: i64,
    /// The library track or artist it matched, if any.
    pub item: Option<JfId>,
    /// The artist's name (for artist signals, the artist itself), used when
    /// nothing matched.
    pub artist: String,
    /// Match confidence, 0 to 1 (1 when unknown).
    pub confidence: f32,
    /// When it was played or saved, when the service says.
    pub at: Option<DateTime<Utc>>,
}

impl StreamingSignal {
    /// How strongly this says "likes it", before match confidence, and
    /// whether it is about an artist rather than a track.
    #[must_use]
    pub fn strength(&self) -> Option<(f32, bool)> {
        let (base, artist) = match self.kind.as_str() {
            "top_tracks_short" => (1.0, false),
            "top_tracks_medium" => (0.9, false),
            "top_tracks_long" => (0.8, false),
            "saved" | "collection_track" => (0.7, false),
            "recent" => (0.5, false),
            "top_artists_short" => (0.9, true),
            "top_artists_medium" => (0.8, true),
            "top_artists_long" => (0.7, true),
            "followed_artist" | "collection_artist" => (0.5, true),
            _ => return None,
        };
        // The top of a list says more than its tail.
        let rank = 1.0 / (1.0 + self.rank.max(0) as f32 / 25.0);
        Some((base * (0.5 + 0.5 * rank), artist))
    }
}

/// Listening data from outside the server (ListenBrainz), by MusicBrainz
/// id. Ids are lowercase.
#[derive(Debug, Clone, Default)]
pub struct WorldInput {
    /// (artist, similar artist, 0 to 1), most alike near 1.
    pub similar_artists: Vec<(String, String, f32)>,
    /// Listeners per artist.
    pub artist_listeners: Vec<(String, i64)>,
    /// Listeners per recording (`MusicBrainzRecording` on tracks).
    pub recording_listeners: Vec<(String, i64)>,
}
