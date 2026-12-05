//! Two-way sync of liked tracks: Jellyfin favourites with Spotify Liked
//! Songs and the Tidal collection.
//!
//! Each run compares both sides with how they stood after the last run
//! (the snapshot): a like on one side that the snapshot doesn't have is
//! new and is copied over; a pair in the snapshot that one side no longer
//! likes was unliked there and is unliked on the other side too. The
//! first run only adds, in both directions.

use std::collections::{HashMap, HashSet};

use jf_core::id::JfId;

use crate::matcher::LibraryIndex;
use crate::{Provider, Result, Streaming, StreamingError};

/// Never unlike more than this many tracks on one side in one run unless
/// they are under this share of the side: a service hiccup that returns
/// an empty list must not wipe a library's likes.
const MAX_REMOVALS: usize = 25;
const MAX_REMOVAL_SHARE: f64 = 0.2;
/// Service searches per run, so a first sync of a big library spreads
/// over a few runs instead of using up the service's request quota.
const MAX_SEARCHES_PER_RUN: usize = 150;
/// Don't search again for a track the service didn't have for this long.
const SEARCH_MISS_DAYS: i64 = 14;

/// What a sync did.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct FavouritesReport {
    pub liked_here: usize,
    pub unliked_here: usize,
    pub liked_there: usize,
    pub unliked_there: usize,
    /// Liked on the service but not in the library.
    pub not_in_library: usize,
    /// Liked here but not found on the service.
    pub not_on_service: usize,
    /// Removals skipped by the safety limit.
    pub removals_held: bool,
}

/// What to change, worked out from both sides and the snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub like_here: Vec<JfId>,
    pub unlike_here: Vec<JfId>,
    /// Library items to like on the service (their service ids are found
    /// after planning).
    pub like_there: Vec<JfId>,
    /// Service ids to unlike.
    pub unlike_there: Vec<String>,
    pub removals_held: bool,
}

/// Work out a sync. `remote` maps matched library items to the service
/// track liked there; `local` is the library's liked tracks; `snapshot`
/// is the agreed pairs after the last run.
#[must_use]
pub fn plan(
    remote: &HashMap<JfId, String>,
    local: &HashSet<JfId>,
    snapshot: &HashMap<JfId, String>,
) -> Plan {
    let mut p = Plan::default();
    for (item, ext) in remote {
        if local.contains(item) {
            continue;
        }
        if snapshot.contains_key(item) {
            p.unlike_there.push(ext.clone());
        } else {
            p.like_here.push(*item);
        }
    }
    for item in local {
        if remote.contains_key(item) {
            continue;
        }
        if snapshot.contains_key(item) {
            p.unlike_here.push(*item);
        } else {
            p.like_there.push(*item);
        }
    }
    let too_many = |n: usize, of: usize| {
        #[allow(clippy::cast_precision_loss)]
        let share = n as f64 / of.max(1) as f64;
        n > MAX_REMOVALS && share > MAX_REMOVAL_SHARE
    };
    if too_many(p.unlike_here.len(), local.len()) || too_many(p.unlike_there.len(), remote.len()) {
        p.unlike_here.clear();
        p.unlike_there.clear();
        p.removals_held = true;
    }
    p.like_here.sort_unstable();
    p.unlike_here.sort_unstable();
    p.like_there.sort_unstable();
    p.unlike_there.sort_unstable();
    p
}

impl Streaming {
    /// Sync one user's likes with one service.
    pub async fn sync_favourites(
        &self,
        user: JfId,
        p: Provider,
        index: &LibraryIndex,
    ) -> Result<FavouritesReport> {
        let db = &self.inner.db;
        let liked = self.liked_tracks(user, p).await?;
        let matches = self.match_tracks(p, index, &liked).await?;
        let mut remote: HashMap<JfId, String> = HashMap::new();
        // Every liked copy of each item (an album and a compilation can
        // share a recording), so an unfavourite here unlikes them all.
        let mut copies: HashMap<JfId, Vec<String>> = HashMap::new();
        let mut report = FavouritesReport::default();
        for (t, m) in liked.iter().zip(&matches) {
            match m {
                Some(m) => {
                    remote.entry(m.item).or_insert_with(|| t.id.clone());
                    copies.entry(m.item).or_default().push(t.id.clone());
                }
                None => report.not_in_library += 1,
            }
        }
        let local: HashSet<JfId> = db.favourite_audio(user).await?.into_iter().collect();
        let snapshot: HashMap<JfId, String> = db
            .favourite_snapshot(user, p.key())
            .await?
            .into_iter()
            .collect();
        // A pair agreed last time whose service track is still liked stays
        // liked, even if it no longer matches (or the catalog hid it).
        let liked_ids: HashSet<&str> = liked.iter().map(|t| t.id.as_str()).collect();
        for (item, ext) in &snapshot {
            if !remote.contains_key(item) && liked_ids.contains(ext.as_str()) {
                remote.insert(*item, ext.clone());
                copies.entry(*item).or_default().push(ext.clone());
            }
        }
        let mut plan = plan(&remote, &local, &snapshot);
        let by_ext: HashMap<&str, JfId> = remote.iter().map(|(i, e)| (e.as_str(), *i)).collect();
        let mut all_unlikes: Vec<String> = Vec::new();
        for ext in &plan.unlike_there {
            match by_ext.get(ext.as_str()).and_then(|i| copies.get(i)) {
                Some(c) => all_unlikes.extend(c.iter().cloned()),
                None => all_unlikes.push(ext.clone()),
            }
        }
        all_unlikes.sort_unstable();
        all_unlikes.dedup();
        plan.unlike_there = all_unlikes;
        report.removals_held = plan.removals_held;
        if plan.removals_held {
            tracing::warn!(provider = %p, user = %user, "favourites sync held back removals");
        }

        for item in &plan.like_here {
            db.set_favorite(user, *item, true).await?;
        }
        report.liked_here = plan.like_here.len();
        for item in &plan.unlike_here {
            db.set_favorite(user, *item, false).await?;
        }
        report.unliked_here = plan.unlike_here.len();

        let mut to_like = Vec::new();
        let mut paired: Vec<(JfId, String)> = Vec::new();
        let mut searches = 0;
        for item in &plan.like_there {
            match self
                .service_id_for(user, p, index, *item, &mut searches)
                .await?
            {
                Some(ext) => {
                    to_like.push(ext.clone());
                    paired.push((*item, ext));
                }
                None => report.not_on_service += 1,
            }
        }
        self.like(user, p, &to_like).await?;
        report.liked_there = to_like.len();
        self.unlike(user, p, &plan.unlike_there).await?;
        report.unliked_there = plan.unlike_there.len();

        // The new snapshot: every pair liked on both sides now.
        let unliked_there: HashSet<&String> = plan.unlike_there.iter().collect();
        let unliked_here: HashSet<JfId> = plan.unlike_here.iter().copied().collect();
        let mut agreed: Vec<(JfId, String)> = remote
            .into_iter()
            .filter(|(i, e)| !unliked_there.contains(e) && !unliked_here.contains(i))
            .filter(|(i, _)| local.contains(i) || plan.like_here.contains(i))
            .collect();
        agreed.extend(paired);
        if plan.removals_held {
            // Keep the old pairs that were held, so the next run sees them.
            for (i, e) in &snapshot {
                if !agreed.iter().any(|(a, _)| a == i) {
                    agreed.push((*i, e.clone()));
                }
            }
        }
        db.save_favourite_snapshot(user, p.key(), &agreed).await?;
        tracing::info!(provider = %p, user = %user, ?report, "favourites synced");
        Ok(report)
    }

    /// The service's id for a library track: from an earlier match, else
    /// by searching the service (and remembering what was found).
    pub(crate) async fn service_id_for(
        &self,
        user: JfId,
        p: Provider,
        index: &LibraryIndex,
        item: JfId,
        searches: &mut usize,
    ) -> Result<Option<String>> {
        let db = &self.inner.db;
        if let Some(ext) = db.external_for_item(p.key(), item).await? {
            return Ok(Some(ext));
        }
        let Some(want) = index.track(item) else {
            return Ok(None);
        };
        if *searches >= MAX_SEARCHES_PER_RUN
            || db
                .recent_search_miss(p.key(), item, SEARCH_MISS_DAYS)
                .await?
        {
            return Ok(None);
        }
        *searches += 1;
        let found = match self.find_track(user, p, want).await {
            Ok(f) => f,
            Err(e @ StreamingError::RateLimited { .. }) => return Err(e),
            Err(e) => {
                tracing::debug!(provider = %p, error = %e, "service search");
                None
            }
        };
        {
            let t = want.clone();
            db.save_streaming_match(&jf_db::StoredMatch {
                provider: p.key().to_owned(),
                external_id: found
                    .clone()
                    .unwrap_or_else(|| format!("miss:{}", item.to_n())),
                item_id: Some(item),
                method: Some(
                    if found.is_some() {
                        "search"
                    } else {
                        "search-miss"
                    }
                    .into(),
                ),
                score: Some(0.9),
                isrc: t.isrc.clone(),
                title: t.title.clone(),
                artist: t.artists.join(", "),
                album: t.album.clone(),
                duration_ms: t.duration_ms,
                manual: false,
            })
            .await?;
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(n: usize) -> Vec<JfId> {
        (0..n).map(|_| JfId::new_random()).collect()
    }

    #[test]
    fn first_run_only_adds() {
        let i = ids(3);
        let remote: HashMap<JfId, String> = [(i[0], "a".into()), (i[1], "b".into())].into();
        let local: HashSet<JfId> = [i[1], i[2]].into();
        let p = plan(&remote, &local, &HashMap::new());
        assert_eq!(p.like_here, vec![i[0]]);
        assert_eq!(p.like_there, vec![i[2]]);
        assert!(p.unlike_here.is_empty() && p.unlike_there.is_empty());
    }

    #[test]
    fn unlikes_follow_the_side_that_changed() {
        let i = ids(2);
        let snapshot: HashMap<JfId, String> = [(i[0], "a".into()), (i[1], "b".into())].into();
        // Unliked i0 here; unliked b (i1) there.
        let remote: HashMap<JfId, String> = [(i[0], "a".into())].into();
        let local: HashSet<JfId> = [i[1]].into();
        let p = plan(&remote, &local, &snapshot);
        assert_eq!(p.unlike_there, vec!["a".to_owned()]);
        assert_eq!(p.unlike_here, vec![i[1]]);
        assert!(p.like_here.is_empty() && p.like_there.is_empty());
    }

    #[test]
    fn an_empty_side_does_not_wipe_the_other() {
        let i = ids(100);
        let snapshot: HashMap<JfId, String> = i.iter().map(|x| (*x, x.to_n())).collect();
        let local: HashSet<JfId> = i.iter().copied().collect();
        let p = plan(&HashMap::new(), &local, &snapshot);
        assert!(p.removals_held);
        assert!(p.unlike_here.is_empty());
    }
}
