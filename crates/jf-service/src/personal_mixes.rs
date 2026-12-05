//! Saves each listener's personal mixes (My Mix n, Daily Discovery, New
//! Arrivals) as playlists they own, refreshed by a daily task.
//!
//! A mix's playlist keeps its id from day to day; only its tracks change.
//! If the listener renames one, the new name stays. If they delete one, it
//! isn't made again.

use std::collections::HashMap;

use jf_core::id::JfId;
use jf_db::{Db, DbError, NewPlaylist};
use jf_recommend::{Model, PersonalMixOptions, Scope};

/// A listener and the libraries they may see (`None`: all).
#[derive(Debug, Clone)]
pub struct Listener {
    pub user: JfId,
    pub libraries: Option<Vec<JfId>>,
}

/// What a refresh did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PersonalMixReport {
    pub users: usize,
    pub created: usize,
    pub updated: usize,
    /// Mixes left alone because the listener deleted their playlist.
    pub dismissed: usize,
    /// Mixes emptied because there was nothing for them today.
    pub emptied: usize,
}

/// Write `listeners`' mixes for the day `day` (any number that changes
/// daily, e.g. days since the epoch).
pub async fn refresh_personal_mixes(
    db: &Db,
    model: &Model,
    listeners: &[Listener],
    opts: &PersonalMixOptions,
    day: u64,
) -> Result<PersonalMixReport, DbError> {
    let mut report = PersonalMixReport::default();
    for l in listeners {
        let scope = Scope {
            user: Some(l.user),
            libraries: l.libraries.as_deref(),
        };
        let nonce = day.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ hash_id(l.user);
        let mixes = model.personal_mixes(l.user, &scope, opts, nonce);
        let existing: HashMap<String, jf_db::GeneratedPlaylist> = db
            .generated_playlists(l.user)
            .await?
            .into_iter()
            .map(|g| (g.slot.clone(), g))
            .collect();
        let made: std::collections::HashSet<String> = mixes.iter().map(|m| m.kind.slot()).collect();
        // A mix with nothing in it today (no new albums, a corner of taste
        // that faded) is emptied rather than left stale.
        for (slot, g) in &existing {
            if !made.contains(slot) && !g.dismissed && g.current_name.is_some() {
                db.replace_playlist_items(g.playlist_id, &[]).await?;
                report.emptied += 1;
            }
        }
        if mixes.is_empty() {
            continue;
        }
        report.users += 1;
        for mix in mixes {
            let slot = mix.kind.slot();
            let title = mix.title();
            match existing.get(&slot) {
                Some(g) if g.dismissed => report.dismissed += 1,
                Some(g) if g.current_name.is_none() => {
                    db.dismiss_generated_playlist(l.user, &slot).await?;
                    report.dismissed += 1;
                }
                Some(g) => {
                    let renamed = g.current_name.as_deref() != Some(g.last_name.as_str());
                    if !renamed && g.last_name != title {
                        db.update_playlist(g.playlist_id, Some(&title), None, None)
                            .await?;
                        db.set_generated_playlist(l.user, &slot, g.playlist_id, &title)
                            .await?;
                    }
                    db.replace_playlist_items(g.playlist_id, &mix.tracks)
                        .await?;
                    report.updated += 1;
                }
                None => {
                    let id = JfId::new_random();
                    db.create_playlist_with_id(&NewPlaylist {
                        id,
                        name: title.clone(),
                        owner_user_id: Some(l.user),
                        media_type: Some("Audio".into()),
                        ..NewPlaylist::default()
                    })
                    .await?;
                    db.replace_playlist_items(id, &mix.tracks).await?;
                    db.set_generated_playlist(l.user, &slot, id, &title).await?;
                    report.created += 1;
                }
            }
        }
    }
    Ok(report)
}

fn hash_id(id: JfId) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, Utc};
    use jf_core::item::ItemKind;
    use jf_recommend::{ItemInput, Params, Snapshot, UserDataInput};
    use serde_json::json;

    use super::*;

    fn model(user: JfId, added_days_ago: i64) -> Model {
        let now = Utc::now();
        let id = |s: &str| JfId::for_item("test", s, false);
        let mut items = Vec::new();
        let mut user_data = Vec::new();
        for (a, genre) in [("A", "Jazz"), ("B", "Jazz"), ("C", "Jazz"), ("D", "Folk")] {
            let album = format!("{a} album");
            items.push(ItemInput {
                album_artists: vec![a.to_owned()],
                genres: vec![genre.to_owned()],
                created_at: now - Duration::days(added_days_ago),
                ..ItemInput::new(id(&album), ItemKind::MusicAlbum, &album)
            });
            for t in 0..10 {
                let track = format!("{a} {t}");
                items.push(ItemInput {
                    parent_id: Some(id(&album)),
                    artists: vec![a.to_owned()],
                    genres: vec![genre.to_owned()],
                    run_time_ticks: Some(4 * 60 * 10_000_000),
                    created_at: now - Duration::days(added_days_ago),
                    ..ItemInput::new(id(&track), ItemKind::Audio, &track)
                });
                if a != "D" && t < 5 {
                    user_data.push(UserDataInput {
                        user_id: user,
                        item_id: id(&track),
                        played: true,
                        play_count: 3,
                        last_played_at: Some(now - Duration::days(3)),
                        is_favorite: true,
                        rating: None,
                    });
                }
            }
        }
        Model::build(
            Snapshot {
                items,
                user_data,
                ..Snapshot::default()
            },
            Params::default(),
            now,
        )
    }

    #[tokio::test]
    async fn mixes_with_nothing_today_are_emptied() {
        let db = Db::open_in_memory().await.unwrap();
        let user = db
            .create_user("me", None, &json!({}), &json!({}))
            .await
            .unwrap()
            .id;
        let listeners = [Listener {
            user,
            libraries: None,
        }];
        let opts = PersonalMixOptions::default();
        let r = refresh_personal_mixes(&db, &model(user, 2), &listeners, &opts, 1)
            .await
            .unwrap();
        assert!(r.created >= 2, "{r:?}");
        let arrivals = db
            .generated_playlists(user)
            .await
            .unwrap()
            .into_iter()
            .find(|g| g.slot == "new-arrivals")
            .expect("new arrivals");
        assert!(
            !db.playlist_entries(arrivals.playlist_id)
                .await
                .unwrap()
                .is_empty()
        );

        // A month later nothing is new: the playlist empties, it isn't left stale.
        let r = refresh_personal_mixes(&db, &model(user, 60), &listeners, &opts, 2)
            .await
            .unwrap();
        assert_eq!(r.emptied, 1, "{r:?}");
        assert!(
            db.playlist_entries(arrivals.playlist_id)
                .await
                .unwrap()
                .is_empty()
        );
        // Nothing at all for the listener today: every mix still empties.
        let r = refresh_personal_mixes(&db, &Model::empty(), &listeners, &opts, 3)
            .await
            .unwrap();
        assert!(r.emptied >= 1, "{r:?}");
        for g in db.generated_playlists(user).await.unwrap() {
            assert!(db.playlist_entries(g.playlist_id).await.unwrap().is_empty());
        }
    }
}
