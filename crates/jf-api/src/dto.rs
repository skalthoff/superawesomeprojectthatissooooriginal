//! JSON shapes matching upstream Jellyfin's DTOs (PascalCase field names).

use chrono::{DateTime, SecondsFormat, Utc};
use jf_core::id::JfId;
use jf_db::{ServerSettings, Session, User};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Jellyfin formats dates with seven fractional digits and a `Z`.
pub fn jf_date(t: DateTime<Utc>) -> String {
    let s = t.to_rfc3339_opts(SecondsFormat::Nanos, true);
    // "...T12:34:56.123456789Z" -> "...T12:34:56.1234567Z"
    match s.rsplit_once('.') {
        Some((head, frac)) => {
            let digits: String = frac.trim_end_matches('Z').chars().take(7).collect();
            format!("{head}.{digits:0<7}Z")
        }
        None => s,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PublicSystemInfo {
    pub local_address: String,
    pub server_name: String,
    pub version: String,
    pub product_name: String,
    pub operating_system: String,
    pub id: JfId,
    pub startup_wizard_completed: bool,
}

impl PublicSystemInfo {
    pub fn new(s: &ServerSettings, local_address: String) -> Self {
        Self {
            local_address,
            server_name: s.server_name.clone(),
            version: jf_core::COMPAT_API_VERSION.to_owned(),
            product_name: jf_core::PRODUCT_NAME.to_owned(),
            operating_system: String::new(),
            id: s.server_id,
            startup_wizard_completed: s.startup_wizard_completed,
        }
    }
}

/// Default `UserPolicy`, mirroring upstream's constructor.
pub fn default_policy(is_admin: bool) -> Value {
    json!({
        "IsAdministrator": is_admin,
        "IsHidden": true,
        "EnableCollectionManagement": is_admin,
        "EnableSubtitleManagement": is_admin,
        "EnableLyricManagement": is_admin,
        "IsDisabled": false,
        "BlockedTags": [],
        "AllowedTags": [],
        "EnableUserPreferenceAccess": true,
        "AccessSchedules": [],
        "BlockUnratedItems": [],
        "EnableRemoteControlOfOtherUsers": is_admin,
        "EnableSharedDeviceControl": true,
        "EnableRemoteAccess": true,
        "EnableLiveTvManagement": true,
        "EnableLiveTvAccess": true,
        "EnableMediaPlayback": true,
        "EnableAudioPlaybackTranscoding": true,
        "EnableVideoPlaybackTranscoding": true,
        "EnablePlaybackRemuxing": true,
        "ForceRemoteSourceTranscoding": false,
        "EnableContentDeletion": is_admin,
        "EnableContentDeletionFromFolders": [],
        "EnableContentDownloading": true,
        "EnableSyncTranscoding": true,
        "EnableMediaConversion": true,
        "EnabledDevices": [],
        "EnableAllDevices": true,
        "EnabledChannels": [],
        "EnableAllChannels": true,
        "EnabledFolders": [],
        "EnableAllFolders": true,
        "InvalidLoginAttemptCount": 0,
        "LoginAttemptsBeforeLockout": -1,
        "MaxActiveSessions": 0,
        "EnablePublicSharing": true,
        "BlockedMediaFolders": [],
        "BlockedChannels": [],
        "RemoteClientBitrateLimit": 0,
        "AuthenticationProviderId": "Jellyfin.Server.Implementations.Users.DefaultAuthenticationProvider",
        "PasswordResetProviderId": "Jellyfin.Server.Implementations.Users.DefaultPasswordResetProvider",
        "SyncPlayAccess": "CreateAndJoinGroups"
    })
}

/// Default `UserConfiguration`, mirroring upstream's constructor.
pub fn default_configuration() -> Value {
    json!({
        "PlayDefaultAudioTrack": true,
        "SubtitleLanguagePreference": "",
        "DisplayMissingEpisodes": false,
        "GroupedFolders": [],
        "SubtitleMode": "Default",
        "DisplayCollectionsView": false,
        "EnableLocalPassword": false,
        "OrderedViews": [],
        "LatestItemsExcludes": [],
        "MyMediaExcludes": [],
        "HidePlayedInLatest": true,
        "RememberAudioSelections": true,
        "RememberSubtitleSelections": true,
        "EnableNextEpisodeAutoPlay": true
    })
}

/// Overlay `stored` on `defaults` so fields added later get a value.
fn merged(mut defaults: Value, stored: &Value) -> Value {
    if let (Some(d), Some(s)) = (defaults.as_object_mut(), stored.as_object()) {
        for (k, v) in s {
            d.insert(k.clone(), v.clone());
        }
    }
    defaults
}

pub fn user_dto(user: &User, s: &ServerSettings) -> Value {
    let is_admin = crate::auth::is_admin(user);
    let has_password = user.password_hash.is_some();
    let mut v = json!({
        "Name": user.name,
        "ServerId": s.server_id,
        "ServerName": s.server_name,
        "Id": user.id,
        "HasPassword": has_password,
        "HasConfiguredPassword": has_password,
        "HasConfiguredEasyPassword": false,
        "EnableAutoLogin": false,
        "LastLoginDate": user.last_login_at.map(jf_date),
        "LastActivityDate": user.last_activity_at.map(jf_date),
        "Configuration": merged(default_configuration(), &user.configuration),
        "Policy": merged(default_policy(is_admin), &user.policy),
    });
    if let Some(tag) = crate::routes::user_images::image_tag(user) {
        v["PrimaryImageTag"] = tag.into();
    }
    v
}

pub fn session_dto(session: &Session, user: &User, s: &ServerSettings) -> Value {
    json!({
        "PlayState": { "CanSeek": false, "IsPaused": false, "IsMuted": false, "RepeatMode": "RepeatNone", "PlaybackOrder": "Default" },
        "AdditionalUsers": [],
        "Capabilities": { "PlayableMediaTypes": [], "SupportedCommands": [], "SupportsMediaControl": false, "SupportsPersistentIdentifier": true },
        "PlayableMediaTypes": [],
        "Id": crate::hub::session_id(&session.token),
        "UserId": user.id,
        "UserName": user.name,
        "Client": session.client,
        "LastActivityDate": jf_date(session.last_used_at),
        "LastPlaybackCheckIn": "0001-01-01T00:00:00.0000000Z",
        "DeviceName": session.device_name,
        "DeviceId": session.device_id,
        "ApplicationVersion": session.app_version,
        "IsActive": true,
        "SupportsMediaControl": false,
        "SupportsRemoteControl": false,
        "NowPlayingQueue": [],
        "NowPlayingQueueFullItems": [],
        "HasCustomDeviceName": false,
        "ServerId": s.server_id,
        "SupportedCommands": [],
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct StartupConfigurationDto {
    pub server_name: Option<String>,
    #[serde(rename = "UICulture")]
    pub ui_culture: Option<String>,
    pub metadata_country_code: Option<String>,
    pub preferred_metadata_language: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct StartupRemoteAccessDto {
    pub enable_remote_access: bool,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct StartupUserDto {
    pub name: Option<String>,
    pub password: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AuthenticateUserByName {
    pub username: Option<String>,
    pub pw: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_have_seven_fraction_digits() {
        let t = DateTime::parse_from_rfc3339("2026-12-03T06:00:00.5Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(jf_date(t), "2026-12-03T06:00:00.5000000Z");
    }

    #[test]
    fn stored_policy_overrides_defaults() {
        let m = merged(
            default_policy(false),
            &json!({"IsAdministrator": true, "Custom": 1}),
        );
        assert_eq!(m["IsAdministrator"], true);
        assert_eq!(m["EnableMediaPlayback"], true);
        assert_eq!(m["Custom"], 1);
    }
}
