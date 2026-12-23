use axum::Json;
use axum::extract::State;
use axum::response::IntoResponse;

use crate::config::{self, BackupConfig, GlobalConfig};
use crate::state::AppState;

use super::response::{ActionResponse, action_err, action_ok};

#[utoipa::path(
    get,
    path = "/config",
    responses(
        (status = 200, description = "Global configuration", body = GlobalConfig)
    )
)]
pub async fn global_config_get(State(state): State<AppState>) -> impl IntoResponse {
    match config::load_global_config(&state.data_dir) {
        Ok(mut cfg) => {
            // Fill in default storage path if not explicitly configured
            if cfg.default_storage_path.is_none() {
                let default = state.data_dir.join("apps").to_string_lossy().to_string();
                cfg.default_storage_path = Some(default);
            }
            // Redact sensitive fields from API response
            cfg.auth = None;
            if let Some(ref mut ts) = cfg.tailscale {
                ts.auth_key = ts.auth_key.as_ref().map(|_| "***".to_string());
            }
            if let Some(ref mut backup) = cfg.default_remote_destination {
                backup.password = backup.password.as_ref().map(|_| "***".to_string());
                backup.s3_secret_key = backup.s3_secret_key.as_ref().map(|_| "***".to_string());
            }
            if let Some(ref mut backup) = cfg.default_local_destination {
                backup.password = backup.password.as_ref().map(|_| "***".to_string());
            }
            if let Some(ref mut vpn) = cfg.vpn {
                for v in vpn.env_vars.values_mut() {
                    *v = "***".to_string();
                }
            }
            Json(cfg).into_response()
        }
        Err(e) => {
            action_err(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

/// Put the stored secrets back where `new` holds the "***" that GET shows for them.
pub(super) fn restore_redacted(new: &mut Option<BackupConfig>, stored: &Option<BackupConfig>) {
    let Some(new) = new else { return };
    let stored = stored.clone().unwrap_or_default();
    if new.password.as_deref() == Some("***") {
        new.password = stored.password;
    }
    if new.s3_secret_key.as_deref() == Some("***") {
        new.s3_secret_key = stored.s3_secret_key;
    }
}

#[utoipa::path(
    put,
    path = "/config",
    request_body = GlobalConfig,
    responses(
        (status = 200, description = "Configuration updated", body = ActionResponse),
        (status = 400, description = "Update error", body = ActionResponse)
    )
)]
pub async fn global_config_update(
    State(state): State<AppState>,
    Json(mut body): Json<GlobalConfig>,
) -> impl IntoResponse {
    let repos = [
        &body.default_local_destination,
        &body.default_remote_destination,
    ]
    .into_iter()
    .flatten()
    .filter_map(|d| d.repository.as_deref());
    let checks = body
        .default_storage_path
        .as_deref()
        .map(config::validate_mount_source)
        .into_iter()
        .chain(repos.map(config::validate_repository));
    for check in checks {
        if let Err(e) = check {
            return action_err(axum::http::StatusCode::BAD_REQUEST, e.to_string()).into_response();
        }
    }

    // Load existing config and only allow updating safe fields.
    // Auth and Tailscale must be modified through their own endpoints.
    let existing = match config::load_global_config(&state.data_dir) {
        Ok(c) => c,
        Err(e) => {
            return action_err(axum::http::StatusCode::BAD_REQUEST, e.to_string()).into_response();
        }
    };

    // The UI sends back the whole config it read, with the secrets redacted.
    restore_redacted(
        &mut body.default_local_destination,
        &existing.default_local_destination,
    );
    restore_redacted(
        &mut body.default_remote_destination,
        &existing.default_remote_destination,
    );

    let safe_config = GlobalConfig {
        version: body.version,
        default_storage_path: body.default_storage_path,
        default_local_destination: body.default_local_destination,
        default_remote_destination: body.default_remote_destination,
        auth: existing.auth, // preserve — cannot be changed via this endpoint
        tailscale: existing.tailscale, // preserve — cannot be changed via this endpoint
        updates: existing.updates, // preserve — managed via /updates/config
        cloudflare: existing.cloudflare, // preserve — cannot be changed via this endpoint
        vpn: existing.vpn,   // preserve — managed via /vpn/config
    };

    match config::save_global_config(&state.data_dir, &safe_config) {
        Ok(()) => action_ok("Configuration saved").into_response(),
        Err(e) => action_err(axum::http::StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_secrets_come_from_the_stored_destination() {
        let dest = |password: &str, secret: &str| {
            Some(BackupConfig {
                password: Some(password.into()),
                s3_secret_key: Some(secret.into()),
                ..Default::default()
            })
        };
        let stored = dest("pw", "SK");

        let mut new = dest("***", "***");
        restore_redacted(&mut new, &stored);
        assert_eq!(new.as_ref().unwrap().password.as_deref(), Some("pw"));
        assert_eq!(new.unwrap().s3_secret_key.as_deref(), Some("SK"));

        let mut new = dest("typed", "NEW");
        restore_redacted(&mut new, &stored);
        assert_eq!(new.as_ref().unwrap().password.as_deref(), Some("typed"));
        assert_eq!(new.unwrap().s3_secret_key.as_deref(), Some("NEW"));

        let mut new = dest("***", "***");
        restore_redacted(&mut new, &None);
        assert_eq!(new.unwrap().s3_secret_key, None);
    }
}
