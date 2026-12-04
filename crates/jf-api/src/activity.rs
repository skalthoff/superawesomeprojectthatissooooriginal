//! The dashboard's activity log: what is recorded, and the admins'
//! sockets that hear about new entries.

use jf_db::NewActivity;

use crate::state::AppState;

/// Add an entry and tell admin sockets that asked (`ActivityLogEntryStart`)
/// to fetch the log again. A failure is logged, never returned: the
/// activity log must not break what it records.
pub async fn record_activity(s: &AppState, a: NewActivity) {
    match s.db.add_activity(&a).await {
        Ok(_) => {
            let _ = s.activity_feed.send(());
        }
        Err(e) => tracing::warn!(error = %e, kind = %a.kind, "recording activity"),
    }
}

/// "Name successfully authenticated".
pub async fn signed_in(s: &AppState, user: &jf_db::User, ip: Option<String>) {
    record_activity(
        s,
        NewActivity {
            name: format!("{} successfully authenticated", user.name),
            kind: "AuthenticationSucceeded".into(),
            user_id: Some(user.id),
            short_overview: ip.map(|ip| format!("IP address: {ip}")),
            ..NewActivity::default()
        },
    )
    .await;
}

/// "Failed login attempt from name".
pub async fn sign_in_failed(s: &AppState, name: &str, ip: Option<String>) {
    record_activity(
        s,
        NewActivity {
            name: format!("Failed login attempt from {name}"),
            kind: "AuthenticationFailed".into(),
            severity: Some("Error".into()),
            short_overview: ip.map(|ip| format!("IP address: {ip}")),
            ..NewActivity::default()
        },
    )
    .await;
}

/// User created, deleted or password changed.
pub async fn user_changed(s: &AppState, user: &jf_db::User, kind: &str) {
    let (name, uid) = match kind {
        "UserCreated" => (
            format!("User {} has been created", user.name),
            Some(user.id),
        ),
        "UserDeleted" => (format!("User {} has been deleted", user.name), None),
        "UserPasswordChanged" => (
            format!("Password has been changed for user {}", user.name),
            Some(user.id),
        ),
        _ => return,
    };
    record_activity(
        s,
        NewActivity {
            name,
            kind: kind.into(),
            user_id: uid,
            ..NewActivity::default()
        },
    )
    .await;
}

/// "user is playing / has finished playing item on device", as Jellyfin's
/// playback loggers write it.
pub async fn playback_entry(
    s: &AppState,
    user: jf_core::id::JfId,
    item: &jf_db::Item,
    device: &str,
    stopped: bool,
) {
    use jf_core::item::ItemKind;
    let Ok(Some(u)) = s.db.user_by_id(user).await else {
        return;
    };
    let mut name = item.name.clone();
    if let Some(series) = item.series_id
        && let Ok(Some(series)) = s.db.item(series).await
    {
        name = format!("{} - {name}", series.name);
    }
    if let Some(artist) = item.metadata["Artists"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|a| a.as_str())
    {
        name = format!("{artist} - {name}");
    }
    let audio = item.kind == ItemKind::Audio;
    let kind = match (audio, stopped) {
        (true, false) => "AudioPlayback",
        (true, true) => "AudioPlaybackStopped",
        (false, false) => "VideoPlayback",
        (false, true) => "VideoPlaybackStopped",
    };
    let text = if stopped {
        format!("{} has finished playing {name} on {device}", u.name)
    } else {
        format!("{} is playing {name} on {device}", u.name)
    };
    record_activity(
        s,
        NewActivity {
            name: text,
            kind: kind.into(),
            user_id: Some(user),
            item_id: Some(item.id.to_n()),
            ..NewActivity::default()
        },
    )
    .await;
}
