//! Keep the ListenBrainz cache fresh: similar artists for every artist in
//! the library, and worldwide listeners for its artists and recordings.
//! Each id is asked about again after [`REFRESH_DAYS`] days; the most
//! played artists go first, so a partial run covers what matters.

use jf_db::{Db, LbKind};
use jf_providers::listenbrainz::{ListenBrainz, POPULARITY_BATCH, PopularityOf};

/// How often each id is asked about again.
pub const REFRESH_DAYS: i64 = 14;
/// Failures in a row after which the run gives up: the service is down.
const GIVE_UP_AFTER: usize = 5;

/// What a refresh did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListenBrainzReport {
    /// Artists whose similar artists were fetched.
    pub similar: usize,
    /// Artists and recordings whose popularity was asked about.
    pub artists: usize,
    pub recordings: usize,
    /// Requests that failed.
    pub failed: usize,
    /// Due ids left for the next run.
    pub left: usize,
}

/// Refresh what's due. At most `max_similar` similar-artist requests (one
/// per artist); popularity is batched, so all of it fits. `cancelled` is
/// checked between requests.
///
/// # Errors
/// On a database error. Service errors are counted, not returned.
pub async fn refresh_listenbrainz(
    db: &Db,
    lb: &ListenBrainz,
    max_similar: usize,
    cancelled: impl Fn() -> bool,
) -> Result<ListenBrainzReport, jf_db::DbError> {
    let since = (chrono::Utc::now() - chrono::Duration::days(REFRESH_DAYS))
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let mut report = ListenBrainzReport::default();
    let mut in_a_row = 0usize;

    let artists = db.lb_library_ids(LbKind::Similar).await?;
    let due = db.lb_due(LbKind::Similar, &artists, &since).await?;
    for a in due.iter().take(max_similar) {
        if cancelled() || in_a_row >= GIVE_UP_AFTER {
            break;
        }
        match lb.similar_artists(a).await {
            Ok(list) => {
                in_a_row = 0;
                let rows: Vec<(String, f64)> =
                    list.into_iter().map(|s| (s.mbid, s.score)).collect();
                db.lb_set_similar(a, &rows).await?;
                db.lb_mark_fetched(LbKind::Similar, std::slice::from_ref(a))
                    .await?;
                report.similar += 1;
            }
            Err(e) => {
                tracing::warn!(artist = %a, error = %e, "ListenBrainz similar artists");
                report.failed += 1;
                in_a_row += 1;
            }
        }
    }

    report.left += due.len() - report.similar;

    for (kind, of) in [
        (LbKind::Artist, PopularityOf::Artist),
        (LbKind::Recording, PopularityOf::Recording),
    ] {
        let ids = if kind == LbKind::Artist {
            artists.clone()
        } else {
            db.lb_library_ids(kind).await?
        };
        let due = db.lb_due(kind, &ids, &since).await?;
        for chunk in due.chunks(POPULARITY_BATCH) {
            if cancelled() || in_a_row >= GIVE_UP_AFTER {
                report.left += chunk.len();
                continue;
            }
            match lb.popularity(of, chunk).await {
                Ok(rows) => {
                    in_a_row = 0;
                    let rows: Vec<(String, i64, i64)> = rows
                        .into_iter()
                        .map(|p| (p.mbid, p.listens, p.listeners))
                        .collect();
                    db.lb_set_popularity(kind, &rows).await?;
                    db.lb_mark_fetched(kind, chunk).await?;
                    if kind == LbKind::Artist {
                        report.artists += chunk.len();
                    } else {
                        report.recordings += chunk.len();
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "ListenBrainz popularity");
                    report.failed += 1;
                    in_a_row += 1;
                    report.left += chunk.len();
                }
            }
        }
    }
    Ok(report)
}
