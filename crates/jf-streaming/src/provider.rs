//! The services: where to send people to sign in, where tokens come
//! from, and what access is asked for.

use std::fmt;
use std::str::FromStr;

/// A streaming service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provider {
    Spotify,
    Tidal,
}

impl Provider {
    pub const ALL: [Self; 2] = [Self::Spotify, Self::Tidal];

    /// The lower-case name used in URLs and the database.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Spotify => "spotify",
            Self::Tidal => "tidal",
        }
    }

    #[must_use]
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Spotify => "Spotify",
            Self::Tidal => "Tidal",
        }
    }

    /// The access asked for at sign-in: library and playlists both ways,
    /// plus listening history and top items to seed recommendations.
    #[must_use]
    pub fn scopes(self) -> &'static [&'static str] {
        match self {
            Self::Spotify => &[
                "user-library-read",
                "user-library-modify",
                "playlist-read-private",
                "playlist-read-collaborative",
                "playlist-modify-private",
                "playlist-modify-public",
                "user-top-read",
                "user-read-recently-played",
                "user-follow-read",
            ],
            Self::Tidal => &[
                "user.read",
                "collection.read",
                "collection.write",
                "playlists.read",
                "playlists.write",
                "search.read",
            ],
        }
    }

    /// Service endpoints. Tests point these at a local server.
    #[must_use]
    pub fn endpoints(self) -> Endpoints {
        match self {
            Self::Spotify => Endpoints {
                authorize: "https://accounts.spotify.com/authorize".into(),
                token: "https://accounts.spotify.com/api/token".into(),
                api: "https://api.spotify.com/v1".into(),
            },
            Self::Tidal => Endpoints {
                authorize: "https://login.tidal.com/authorize".into(),
                token: "https://auth.tidal.com/v1/oauth2/token".into(),
                api: "https://openapi.tidal.com/v2".into(),
            },
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

impl FromStr for Provider {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, ()> {
        match s.to_ascii_lowercase().as_str() {
            "spotify" => Ok(Self::Spotify),
            "tidal" => Ok(Self::Tidal),
            _ => Err(()),
        }
    }
}

/// Where a service's sign-in, token and API live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub authorize: String,
    pub token: String,
    pub api: String,
}
