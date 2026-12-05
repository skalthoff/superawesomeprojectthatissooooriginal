//! The "Sync Spotify and Tidal likes" scheduled task: for every linked
//! account, two-way sync of liked tracks with Jellyfin favourites.

use jf_streaming::{Provider, StreamingError};

use crate::tasks::Ctx;

pub(crate) async fn run(ctx: &Ctx) -> Result<(), String> {
    let s = &ctx.state;
    let mut accounts = Vec::new();
    for p in Provider::ALL {
        if !s.streaming.configured(p) {
            continue;
        }
        for a in
            s.db.streaming_accounts_for(p.key())
                .await
                .map_err(|e| e.to_string())?
        {
            accounts.push((a.user_id, p));
        }
    }
    if accounts.is_empty() {
        return Ok(());
    }
    let index = s
        .streaming
        .library_index()
        .await
        .map_err(|e| e.to_string())?;
    let mut failed = Vec::new();
    for (n, (user, p)) in accounts.iter().enumerate() {
        if ctx.cancelled() {
            break;
        }
        match s.streaming.sync_favourites(*user, *p, &index).await {
            Ok(_) => {}
            // A sign-in that needs renewing is the user's to fix.
            Err(StreamingError::Relink(_)) => {
                tracing::info!(user = %user, provider = %p, "account needs linking again");
            }
            Err(e) => failed.push(format!("{p} for {user}: {e}")),
        }
        #[allow(clippy::cast_precision_loss)]
        ctx.report_progress((n + 1) as f64 * 100.0 / accounts.len() as f64);
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("; "))
    }
}
