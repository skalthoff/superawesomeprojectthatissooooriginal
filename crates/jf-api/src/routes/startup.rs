//! The first-run setup wizard (`/Startup/*`).

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::auth::{SetupOrAdmin, hash_password};
use crate::dto::{
    StartupConfigurationDto, StartupRemoteAccessDto, StartupUserDto, default_configuration,
    default_policy,
};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/startup/configuration", get(get_config).post(set_config))
        .route("/startup/user", get(get_user).post(set_user))
        .route("/startup/firstuser", get(get_user))
        .route("/startup/remoteaccess", post(set_remote_access))
        .route("/startup/complete", post(complete))
}

async fn get_config(State(state): State<AppState>, _: SetupOrAdmin) -> Json<Value> {
    let s = state.settings().await;
    Json(json!({
        "ServerName": s.server_name,
        "UICulture": s.ui_culture,
        "MetadataCountryCode": s.metadata_country_code,
        "PreferredMetadataLanguage": s.preferred_metadata_language,
    }))
}

async fn set_config(
    State(state): State<AppState>,
    _: SetupOrAdmin,
    Json(dto): Json<StartupConfigurationDto>,
) -> ApiResult<StatusCode> {
    state
        .update_settings(|s| {
            if let Some(v) = dto.server_name.filter(|v| !v.trim().is_empty()) {
                s.server_name = v;
            }
            if let Some(v) = dto.ui_culture {
                s.ui_culture = v;
            }
            if let Some(v) = dto.metadata_country_code {
                s.metadata_country_code = v;
            }
            if let Some(v) = dto.preferred_metadata_language {
                s.preferred_metadata_language = v;
            }
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Upstream creates a default admin on first start and the wizard renames
/// it. We create it lazily here, named after the OS user like upstream.
async fn ensure_first_user(state: &AppState) -> ApiResult<jf_db::User> {
    if let Some(u) = state.db.users().await?.into_iter().next() {
        return Ok(u);
    }
    let name = std::env::var("USER")
        .ok()
        .filter(|n| !n.is_empty() && n != "root")
        .unwrap_or_else(|| "admin".to_owned());
    Ok(state
        .db
        .create_user(&name, None, &default_policy(true), &default_configuration())
        .await?)
}

async fn get_user(
    State(state): State<AppState>,
    _: SetupOrAdmin,
) -> ApiResult<Json<StartupUserDto>> {
    let u = ensure_first_user(&state).await?;
    Ok(Json(StartupUserDto {
        name: Some(u.name),
        password: None,
    }))
}

async fn set_user(
    State(state): State<AppState>,
    _: SetupOrAdmin,
    Json(dto): Json<StartupUserDto>,
) -> ApiResult<StatusCode> {
    let password = dto
        .password
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| ApiError::BadRequest("Password must not be empty".into()))?;
    let u = ensure_first_user(&state).await?;
    if let Some(name) = dto.name.filter(|n| !n.trim().is_empty()) {
        state.db.rename_user(u.id, name.trim()).await?;
    }
    state
        .db
        .set_password_hash(u.id, Some(&hash_password(password).await?))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_remote_access(
    State(state): State<AppState>,
    _: SetupOrAdmin,
    Json(dto): Json<StartupRemoteAccessDto>,
) -> ApiResult<StatusCode> {
    state
        .update_settings(|s| s.enable_remote_access = dto.enable_remote_access)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Finish the wizard. Refused until an administrator with a password
/// exists; otherwise nobody could sign in afterwards to manage the server.
async fn complete(State(state): State<AppState>, _: SetupOrAdmin) -> ApiResult<StatusCode> {
    let has_admin = state
        .db
        .users()
        .await?
        .iter()
        .any(|u| crate::auth::is_admin(u) && u.password_hash.is_some());
    if !has_admin {
        return Err(ApiError::BadRequest(
            "Set the administrator's name and password before completing setup".into(),
        ));
    }
    state
        .update_settings(|s| s.startup_wizard_completed = true)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
