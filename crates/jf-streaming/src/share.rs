//! Links for a public share page: the same music on Spotify and Tidal,
//! found with our own API access (stored matches, ISRC, barcode, then a
//! confirmed name search). Never a plain search link.

use jf_core::id::JfId;
use jf_core::item::ItemKind;
use serde_json::{Map, Value, json};

use crate::matcher::LibraryIndex;
use crate::{Provider, Result, Streaming, StreamingError};

/// Album tracks tried when looking an album up through its tracks.
const ALBUM_TRACK_TRIES: usize = 3;

/// The web address of a service item.
#[must_use]
pub fn service_url(p: Provider, kind: &str, id: &str) -> String {
    match p {
        Provider::Spotify => format!("https://open.spotify.com/{kind}/{id}"),
        Provider::Tidal => format!("https://tidal.com/browse/{kind}/{id}"),
    }
}

/// A new share token. Lowercase, because request paths are lowercased
/// before routing.
#[must_use]
pub fn new_token() -> String {
    let u = uuid::Uuid::new_v4().simple().to_string();
    u[..20].to_owned()
}

impl Streaming {
    /// `{"spotify": url, "tidal": url}` for a library track or album, as
    /// far as each configured service has it. A service that fails is
    /// left out, not an error, except for rate limits.
    pub async fn share_links(
        &self,
        user: JfId,
        item: &jf_db::Item,
        index: &LibraryIndex,
    ) -> Result<Value> {
        let mut out = Map::new();
        for p in Provider::ALL {
            if !self.configured(p) {
                continue;
            }
            let found = match item.kind {
                ItemKind::Audio => self
                    .track_link(user, p, index, item.id)
                    .await
                    .map(|o| o.map(|id| service_url(p, "track", &id))),
                ItemKind::MusicAlbum => self
                    .album_link(user, p, index, item)
                    .await
                    .map(|o| o.map(|id| service_url(p, "album", &id))),
                _ => Ok(None),
            };
            match found {
                Ok(Some(url)) => {
                    out.insert(p.key().to_owned(), json!(url));
                }
                Ok(None) => {}
                Err(e @ StreamingError::RateLimited { .. }) => return Err(e),
                Err(e) => tracing::debug!(provider = %p, error = %e, "share link"),
            }
        }
        Ok(Value::Object(out))
    }

    async fn track_link(
        &self,
        user: JfId,
        p: Provider,
        index: &LibraryIndex,
        item: JfId,
    ) -> Result<Option<String>> {
        let mut searches = 0;
        self.service_id_for(user, p, index, item, &mut searches)
            .await
    }

    async fn album_link(
        &self,
        user: JfId,
        p: Provider,
        index: &LibraryIndex,
        album: &jf_db::Item,
    ) -> Result<Option<String>> {
        let db = &self.inner.db;
        // By barcode first: it names this exact release.
        let barcode = db
            .external_ids_for(&[album.id])
            .await?
            .remove(&album.id)
            .and_then(|m| m.get("Barcode").cloned());
        if let Some(b) = barcode
            && let Some(id) = self.album_by_barcode(user, p, &b).await?
        {
            return Ok(Some(id));
        }
        // Else the album of one of its tracks on the service, when its
        // name is this album's (a recording also sits on singles and
        // compilations).
        let want = crate::matcher::title_key(&album.name);
        let tracks = db.album_track_names(album.id).await?;
        for (track, _) in tracks.into_iter().take(ALBUM_TRACK_TRIES) {
            let Some(tid) = self.track_link(user, p, index, track).await? else {
                continue;
            };
            if let Some((id, name)) = self.album_of_track(user, p, &tid).await?
                && !want.is_empty()
                && crate::matcher::title_key(&name) == want
            {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    async fn album_by_barcode(
        &self,
        user: JfId,
        p: Provider,
        barcode: &str,
    ) -> Result<Option<String>> {
        let code = crate::oauth::encode(barcode);
        let v = match p {
            Provider::Spotify => {
                self.catalog(
                    p,
                    Some(user),
                    &format!("/search?type=album&limit=1&q=upc:{code}"),
                )
                .await?
            }
            Provider::Tidal => {
                self.catalog(
                    p,
                    Some(user),
                    &format!("/albums?countryCode=US&filter%5BbarcodeId%5D={code}"),
                )
                .await?
            }
        };
        Ok(match p {
            Provider::Spotify => v["albums"]["items"][0]["id"].as_str(),
            Provider::Tidal => v["data"][0]["id"]
                .as_str()
                .or_else(|| v["data"]["id"].as_str()),
        }
        .map(str::to_owned))
    }

    /// The id and name of a service track's album.
    async fn album_of_track(
        &self,
        user: JfId,
        p: Provider,
        track: &str,
    ) -> Result<Option<(String, String)>> {
        let id = crate::oauth::encode(track);
        Ok(match p {
            Provider::Spotify => {
                let v = self
                    .catalog(p, Some(user), &format!("/tracks/{id}"))
                    .await?;
                let a = &v["album"];
                a["id"].as_str().map(|i| {
                    (
                        i.to_owned(),
                        a["name"].as_str().unwrap_or_default().to_owned(),
                    )
                })
            }
            Provider::Tidal => {
                let v = self
                    .catalog(
                        p,
                        Some(user),
                        &format!("/tracks/{id}?countryCode=US&include=albums"),
                    )
                    .await?;
                let aid = v["data"]["relationships"]["albums"]["data"][0]["id"].as_str();
                aid.map(|aid| {
                    let name = v["included"]
                        .as_array()
                        .and_then(|inc| {
                            inc.iter()
                                .find(|x| x["type"] == "albums" && x["id"].as_str() == Some(aid))
                        })
                        .and_then(|x| x["attributes"]["title"].as_str())
                        .unwrap_or_default()
                        .to_owned();
                    (aid.to_owned(), name)
                })
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_lowercase() {
        let t = new_token();
        assert_eq!(t.len(), 20);
        assert_eq!(t, t.to_ascii_lowercase());
    }

    #[test]
    fn urls() {
        assert_eq!(
            service_url(Provider::Spotify, "track", "abc"),
            "https://open.spotify.com/track/abc"
        );
        assert_eq!(
            service_url(Provider::Tidal, "album", "12"),
            "https://tidal.com/browse/album/12"
        );
    }
}
