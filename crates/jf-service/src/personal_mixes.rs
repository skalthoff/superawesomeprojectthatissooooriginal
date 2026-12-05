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
        if mixes.is_empty() {
            continue;
        }
        report.users += 1;
        let existing: HashMap<String, jf_db::GeneratedPlaylist> = db
            .generated_playlists(l.user)
            .await?
            .into_iter()
            .map(|g| (g.slot.clone(), g))
            .collect();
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
