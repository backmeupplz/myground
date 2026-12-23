use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use tower::ServiceExt;

mod testdir;

fn data_dir() -> std::path::PathBuf {
    tempfile::tempdir_in(testdir::dir()).unwrap().keep()
}

/// Create a router with NO auth configured (for testing setup flow + public endpoints).
fn app() -> axum::Router {
    let state = myground::AppState::with_docker(None, data_dir());
    myground::build_router(state)
}

/// Create a router WITH auth pre-configured and return a session cookie for authenticated requests.
/// The test password's hash, at bcrypt's lowest cost: verifying reads the cost from the hash, so logins against it are
/// quick (the production cost takes ~0.25 s per hash). `auth_setup_creates_account` covers the real hashing.
fn secret_hash() -> String {
    static HASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HASH.get_or_init(|| bcrypt::hash("secret123", 4).unwrap())
        .clone()
}

fn app_authed() -> (axum::Router, String) {
    let data_dir = data_dir();
    let state = myground::AppState::with_docker(None, data_dir.clone());

    // Pre-configure auth in the data dir
    let hash = secret_hash();
    let auth = myground::config::AuthConfig {
        username: "admin".to_string(),
        password_hash: hash,
        cli_token_hash: None,
        api_keys: vec![],
    };
    myground::config::save_auth_config(&data_dir, &auth).unwrap();

    // Create a session token
    let token = myground::auth::generate_session_token();
    state.sessions.write().unwrap().insert(token.clone());
    let cookie = format!("myground_session={token}");

    (myground::build_router(state), cookie)
}

async fn json_body(response: Response) -> serde_json::Value {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

/// GET a path (unauthenticated) and return (status, json).
async fn get(app: axum::Router, path: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

/// GET a path with session cookie and return (status, json).
async fn get_auth(app: axum::Router, path: &str, cookie: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(
            Request::get(path)
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

/// POST a path (unauthenticated) and return (status, json).
#[allow(dead_code)]
async fn post(app: axum::Router, path: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(Request::post(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

/// POST a path with session cookie and return (status, json).
async fn post_auth(app: axum::Router, path: &str, cookie: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(
            Request::post(path)
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

/// POST a path with JSON body and return (status, json).
#[allow(dead_code)]
async fn post_json(app: axum::Router, path: &str, body: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(
            Request::post(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

/// POST a path with JSON body and session cookie.
async fn post_json_auth(
    app: axum::Router,
    path: &str,
    body: &str,
    cookie: &str,
) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(
            Request::post(path)
                .header("content-type", "application/json")
                .header("cookie", cookie)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

/// PUT a path with JSON body and return (status, json).
#[allow(dead_code)]
async fn put_json(app: axum::Router, path: &str, body: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(
            Request::put(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

/// PUT a path with JSON body and session cookie.
async fn put_json_auth(
    app: axum::Router,
    path: &str,
    body: &str,
    cookie: &str,
) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(
            Request::put(path)
                .header("content-type", "application/json")
                .header("cookie", cookie)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

/// DELETE a path with session cookie.
async fn delete_auth(
    app: axum::Router,
    path: &str,
    cookie: &str,
) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(
            Request::delete(path)
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

// ── Health ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn health_returns_ok() {
    let (status, json) = get(app(), "/api/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["status"], "ok");
    assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn health_returns_json_content_type() {
    let response = app()
        .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();

    let content_type = response
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(content_type.contains("application/json"));
}

#[tokio::test]
async fn unknown_api_route_returns_404() {
    let (app, cookie) = app_authed();
    let response = app
        .oneshot(
            Request::get("/api/nonexistent")
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// ── Unauthenticated requests are blocked ─────────────────────────────────

#[tokio::test]
async fn unauthenticated_api_returns_401() {
    let (app, _cookie) = app_authed();
    let (status, _) = get(app, "/api/apps").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn no_auth_setup_blocks_api() {
    let (status, _) = get(app(), "/api/apps").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ── OpenAPI ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn openapi_spec_is_valid_json() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/docs/openapi.json", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["openapi"], "3.1.0");
    assert_eq!(json["info"]["title"], "MyGround API");
    assert!(json["paths"]["/health"].is_object());
}

#[tokio::test]
async fn swagger_ui_is_accessible() {
    let (app, cookie) = app_authed();
    let response = app
        .oneshot(
            Request::get("/api/docs/")
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

// ── Frontend ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn frontend_serves_index_html() {
    let response = app()
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("MyGround"));
    assert!(html.contains("<div id=\"app\">"));
}

#[tokio::test]
async fn spa_fallback_serves_index_for_unknown_routes() {
    let response = app()
        .oneshot(
            Request::get("/some/random/route")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("<div id=\"app\">"));
}

#[tokio::test]
async fn frontend_assets_are_served() {
    let response = app()
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();

    let js_path = html
        .split("src=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("should find JS asset path in HTML");

    let response = app()
        .oneshot(Request::get(js_path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let content_type = response
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        content_type.contains("javascript"),
        "expected javascript, got: {content_type}"
    );
}

// ── Docker status ───────────────────────────────────────────────────────────

#[tokio::test]
async fn docker_status_returns_json() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/docker/status", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["connected"], false);
}

// ── Apps available ──────────────────────────────────────────────────────

#[tokio::test]
async fn apps_available_returns_all_registered() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/apps/available", &cookie).await;
    assert_eq!(status, StatusCode::OK);

    let registry = myground::registry::load_registry();
    let arr = json.as_array().unwrap();
    assert_eq!(arr.len(), registry.len());

    let ids: Vec<&str> = arr.iter().map(|s| s["id"].as_str().unwrap()).collect();
    for id in registry.keys() {
        assert!(
            ids.contains(&id.as_str()),
            "Registry app {id} missing from available list"
        );
    }
}

#[tokio::test]
async fn apps_available_includes_metadata() {
    let (app, cookie) = app_authed();
    let (_, json) = get_auth(app, "/api/apps/available", &cookie).await;
    for svc in json.as_array().unwrap() {
        assert!(svc["id"].is_string());
        assert!(svc["name"].is_string());
        assert!(svc["description"].is_string());
        assert!(svc["icon"].is_string());
        assert!(svc["category"].is_string());
        assert!(svc["website"].is_string());
    }
}

// ── post_install_notes in available apps ────────────────────────────────

#[tokio::test]
async fn available_pihole_has_post_install_notes() {
    let (app, cookie) = app_authed();
    let (_, json) = get_auth(app, "/api/apps/available", &cookie).await;
    let pihole = json
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "pihole")
        .expect("pihole should be in available apps");
    let notes = pihole["post_install_notes"].as_str().unwrap();
    assert!(notes.contains("${SERVER_IP}"));
    assert!(notes.contains("${PORT}"));
}

#[tokio::test]
async fn available_whoami_has_no_post_install_notes() {
    let (app, cookie) = app_authed();
    let (_, json) = get_auth(app, "/api/apps/available", &cookie).await;
    let whoami = json
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "whoami")
        .expect("whoami should be in available apps");
    assert!(whoami.get("post_install_notes").is_none() || whoami["post_install_notes"].is_null());
}

// ── Apps list ───────────────────────────────────────────────────────────

#[tokio::test]
async fn apps_list_returns_all_with_status() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/apps", &cookie).await;
    assert_eq!(status, StatusCode::OK);

    let registry = myground::registry::load_registry();
    let arr = json.as_array().unwrap();
    assert_eq!(arr.len(), registry.len());
    for svc in arr {
        assert_eq!(svc["installed"], false);
        assert!(svc["containers"].as_array().unwrap().is_empty());
        assert!(svc["storage"].as_array().unwrap().is_empty());
    }
}

// ── Disks ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn disks_list_returns_json_array() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/disks", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!json.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn disks_smart_returns_json_array() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/disks/smart", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json.as_array().is_some());
}

// ── App lifecycle ───────────────────────────────────────────────────────

#[tokio::test]
async fn install_unknown_app_returns_404() {
    let (app, cookie) = app_authed();
    let (status, json) = post_auth(app, "/api/apps/nonexistent/install", &cookie).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json["ok"], false);
    assert!(json["message"].as_str().unwrap().contains("nonexistent"));
}

#[tokio::test]
async fn start_not_installed_returns_400() {
    let (app, cookie) = app_authed();
    let (status, json) = post_auth(app, "/api/apps/whoami/start", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
}

#[tokio::test]
async fn stop_not_installed_returns_400() {
    let (app, cookie) = app_authed();
    let (status, json) = post_auth(app, "/api/apps/whoami/stop", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
}

#[tokio::test]
async fn remove_not_installed_returns_400() {
    let (app, cookie) = app_authed();
    let (status, json) = delete_auth(app, "/api/apps/whoami", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
}

#[tokio::test]
async fn start_unknown_app_returns_400() {
    let (app, cookie) = app_authed();
    let (status, _) = post_auth(app, "/api/apps/nonexistent/start", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn storage_update_unknown_app_returns_404() {
    let (app, cookie) = app_authed();
    let (status, _) = put_json_auth(
        app,
        "/api/apps/nonexistent/storage",
        r#"{"paths":{"data":"/tmp"}}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn storage_update_not_installed_returns_400() {
    let (app, cookie) = app_authed();
    let (status, json) = put_json_auth(
        app,
        "/api/apps/whoami/storage",
        r#"{"paths":{"data":"/tmp"}}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
    assert!(json["message"].as_str().unwrap().contains("not installed"));
}

// ── Backup endpoints ────────────────────────────────────────────────────────

#[tokio::test]
async fn backup_config_get_returns_default() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/backup/config", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json["repository"].is_null());
    assert!(json["password"].is_null());
}

#[tokio::test]
async fn backup_config_update_persists() {
    let data_dir = data_dir();
    let state = myground::AppState::with_docker(None, data_dir.clone());

    // Set up auth
    let hash = secret_hash();
    myground::config::save_auth_config(
        &data_dir,
        &myground::config::AuthConfig {
            username: "admin".to_string(),
            password_hash: hash,
            cli_token_hash: None,
            api_keys: vec![],
        },
    )
    .unwrap();
    let token = myground::auth::generate_session_token();
    state.sessions.write().unwrap().insert(token.clone());
    let cookie = format!("myground_session={token}");

    let router = myground::build_router(state);

    let (status, json) = put_json_auth(
        router.clone(),
        "/api/backup/config",
        r#"{"repository":"/backups","password":"secret"}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);

    let (status, json) = get_auth(router, "/api/backup/config", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["repository"], "/backups");
    assert_eq!(json["password"], "secret");
}

#[tokio::test]
async fn backup_snapshots_returns_error_when_no_config() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/backup/snapshots", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
    assert!(
        json["message"]
            .as_str()
            .unwrap()
            .contains("No backup config")
    );
}

#[tokio::test]
async fn backup_init_returns_error_when_no_config() {
    let (app, cookie) = app_authed();
    let (status, json) = post_auth(app, "/api/backup/init", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
}

// ── Apps list with port field ──────────────────────────────────────────

#[tokio::test]
async fn apps_list_includes_port_field() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/apps", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    // Not installed apps should have port: null
    for svc in json.as_array().unwrap() {
        assert!(svc.get("port").is_some(), "Missing port field on app");
        assert!(svc["port"].is_null());
    }
}

// ── Per-app backup config ──────────────────────────────────────────────

#[tokio::test]
async fn app_backup_config_not_installed_returns_400() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/apps/whoami/backup", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
}

#[tokio::test]
async fn app_backup_config_update_not_installed_returns_400() {
    let (app, cookie) = app_authed();
    let (status, json) = put_json_auth(
        app,
        "/api/apps/whoami/backup",
        r#"{"enabled":true}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
}

// ── Per-app backup endpoints ────────────────────────────────────────

#[tokio::test]
async fn app_backup_snapshots_not_installed_returns_400() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/apps/whoami/backup/snapshots", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
}

#[tokio::test]
async fn removed_app_keeps_its_snapshots_listed() {
    let (app, cookie, data_dir) = app_authed_with_dir();
    let kept = myground::config::InstalledAppState {
        installed: false,
        storage_paths: [(
            "library".to_string(),
            "/mnt/data/immich/library/".to_string(),
        )]
        .into(),
        backup_jobs: vec![myground::config::BackupJob {
            id: "job1".to_string(),
            destination_type: "local".to_string(),
            ..Default::default()
        }],
        backup_password: Some("restic-pw".to_string()),
        ..Default::default()
    };
    myground::config::save_app_state(&data_dir, "immich", &kept).unwrap();

    // No Docker in tests, so the repo can't be read: an empty list, not "not installed".
    let (status, json) = get_auth(app.clone(), "/api/apps/immich/backup/snapshots", &cookie).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert!(json.is_array());

    let (_, apps) = get_auth(app, "/api/apps", &cookie).await;
    let immich = apps
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "immich")
        .unwrap();
    assert_eq!(immich["installed"], false);
    assert_eq!(immich["kept_backups"], true);
    let library = immich["storage"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "library")
        .unwrap();
    assert_eq!(library["host_path"], "/mnt/data/immich/library/");
}

#[tokio::test]
async fn purge_forgets_a_removed_app() {
    let (app, cookie, data_dir) = app_authed_with_dir();
    let kept = myground::config::InstalledAppState {
        installed: false,
        backup_jobs: vec![myground::config::BackupJob {
            id: "job1".to_string(),
            destination_type: "local".to_string(),
            ..Default::default()
        }],
        backup_password: Some("restic-pw".to_string()),
        ..Default::default()
    };
    myground::config::save_app_state(&data_dir, "immich", &kept).unwrap();
    let volume = data_dir.join("apps/immich/volumes/library");
    std::fs::create_dir_all(&volume).unwrap();

    let (_, apps) = get_auth(app.clone(), "/api/apps", &cookie).await;
    let immich = apps
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "immich")
        .unwrap();
    assert_eq!(immich["kept_data"], true);
    assert_eq!(immich["has_backup_password"], true);
    // The dialog copies it before the purge.
    let (status, pw) = get_auth(app.clone(), "/api/apps/immich/backup-password", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(pw["password"], "restic-pw");

    // Plain Remove of a removed app still says it isn't installed.
    let (status, _) = delete_auth(app.clone(), "/api/apps/immich", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(volume.exists());

    let (status, json) = delete_auth(app.clone(), "/api/apps/immich?purge=true", &cookie).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert!(!data_dir.join("apps/immich").exists());
    let (_, jobs) = get_auth(app.clone(), "/api/backup/jobs", &cookie).await;
    assert!(jobs.as_array().unwrap().is_empty(), "{jobs}");
    let (_, apps) = get_auth(app.clone(), "/api/apps", &cookie).await;
    let immich = apps
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "immich")
        .unwrap();
    assert_eq!(immich["kept_data"], false);

    // Nothing left to purge.
    let (status, _) = delete_auth(app, "/api/apps/immich?purge=true", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn purge_waits_for_a_running_backup() {
    let data_dir = data_dir();
    let state = myground::AppState::with_docker(None, data_dir.clone());
    myground::config::save_auth_config(
        &data_dir,
        &myground::config::AuthConfig {
            username: "admin".to_string(),
            password_hash: secret_hash(),
            cli_token_hash: None,
            api_keys: vec![],
        },
    )
    .unwrap();
    let token = myground::auth::generate_session_token();
    state.sessions.write().unwrap().insert(token.clone());
    let cookie = format!("myground_session={token}");
    myground::config::save_app_state(&data_dir, "immich", &Default::default()).unwrap();
    state.backup_progress.write().unwrap().insert(
        "job1".into(),
        myground::state::BackupJobProgress {
            job_id: "job1".into(),
            app_id: "immich".into(),
            status: "running".into(),
            percent_done: 0.0,
            seconds_remaining: None,
            bytes_done: 0,
            bytes_total: 0,
            current_file: None,
            error: None,
            log_lines: vec![],
            started_at: String::new(),
        },
    );
    let busy = myground::config::InstalledAppState {
        installed: true,
        backup_jobs: vec![myground::config::BackupJob {
            id: "job2".into(),
            destination_type: "local".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    myground::config::save_app_state(&data_dir, "jellyfin", &busy).unwrap();
    state.deploying.write().unwrap().insert("jellyfin".into());
    // A restore of a removed app's snapshot holds its purge too.
    myground::config::save_app_state(&data_dir, "paperless", &Default::default()).unwrap();
    state.restore_progress.write().unwrap().insert(
        "r1".into(),
        myground::state::RestoreProgress {
            restore_id: "r1".into(),
            snapshot_id: "s1".into(),
            app_id: "paperless".into(),
            status: "running".into(),
            phase: "restoring".into(),
            started_at: String::new(),
            error: None,
            log_lines: vec![],
        },
    );
    myground::config::save_app_state(&data_dir, "whoami", &Default::default()).unwrap();
    let handle = state.clone();
    let app = myground::build_router(state);
    let (status, _) = delete_auth(app.clone(), "/api/apps/paperless?purge=true", &cookie).await;
    assert_eq!(status, StatusCode::CONFLICT);
    // A purge that runs leaves no busy mark behind.
    let (status, _) = delete_auth(app.clone(), "/api/apps/whoami?purge=true", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(handle.purging.read().unwrap().is_empty());
    // While one is being deleted, no backup or deploy of it starts.
    handle.purging.write().unwrap().insert("immich".into());
    let (status, _) = post_auth(app.clone(), "/api/backup/run/immich", &cookie).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = post_auth(app.clone(), "/api/apps/immich/deploy", &cookie).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(!handle.deploying.read().unwrap().contains("immich"));
    // Nor a plain Remove, which would save its state again.
    let (status, _) = delete_auth(app.clone(), "/api/apps/immich", &cookie).await;
    assert_eq!(status, StatusCode::CONFLICT);
    handle.purging.write().unwrap().clear();
    let (status, _) = delete_auth(app.clone(), "/api/apps/immich?purge=true", &cookie).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = delete_auth(app.clone(), "/api/apps/jellyfin?purge=true", &cookie).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(data_dir.join("apps/jellyfin/state.toml").exists());
    // And no backup of it starts while it is busy (e.g. being deleted).
    let (status, _) = post_auth(app.clone(), "/api/backup/jobs/job2/run", &cookie).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(data_dir.join("apps/immich/state.toml").exists());
    // And no password for an app that was never there.
    let (status, _) = get_auth(app, "/api/apps/nope/backup-password", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_removed_instance_without_backups_still_has_a_page() {
    let (app, cookie, data_dir) = app_authed_with_dir();
    let kept = myground::config::InstalledAppState {
        definition_id: Some("filebrowser".to_string()),
        ..Default::default()
    };
    myground::config::save_app_state(&data_dir, "filebrowser-2", &kept).unwrap();
    let (_, apps) = get_auth(app, "/api/apps", &cookie).await;
    let fb = apps
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "filebrowser-2")
        .unwrap();
    assert_eq!(fb["kept_data"], true);
    assert_eq!(fb["installed"], false);
}

#[tokio::test]
async fn install_backup_step_creates_only_the_picked_jobs() {
    let (app, cookie, data_dir) = app_authed_with_dir();
    mark_installed(&data_dir, "immich");
    // What the install modal sends when only a local backup was picked
    let body = r#"{"enabled":true,"local":[{}],"remote":[]}"#;
    let (status, _) = put_json_auth(app, "/api/apps/immich/backup", body, &cookie).await;
    assert_eq!(status, StatusCode::OK);
    let st = myground::config::load_app_state(&data_dir, "immich").unwrap();
    let kinds: Vec<_> = st
        .backup_jobs
        .iter()
        .map(|j| j.destination_type.as_str())
        .collect();
    assert_eq!(kinds, ["local"]);
}

#[tokio::test]
async fn app_backup_run_not_installed_returns_400() {
    let (app, cookie) = app_authed();
    let (status, json) = post_auth(app, "/api/apps/whoami/backup/run", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
}

// ── OpenAPI spec completeness ───────────────────────────────────────────────

#[tokio::test]
async fn openapi_spec_lists_all_endpoints() {
    let (app, cookie) = app_authed();
    let (_, json) = get_auth(app, "/api/docs/openapi.json", &cookie).await;
    let paths = json["paths"].as_object().unwrap();

    let expected = [
        "/health",
        "/auth/status",
        "/auth/setup",
        "/auth/login",
        "/auth/logout",
        "/docker/status",
        "/apps",
        "/apps/available",
        "/apps/{id}/install",
        "/apps/{id}/start",
        "/apps/{id}/stop",
        "/apps/{id}",
        "/apps/{id}/storage",
        "/apps/{id}/backup",
        "/apps/{id}/backup/snapshots",
        "/apps/{id}/backup/run",
        "/disks",
        "/disks/smart",
        "/backup/config",
        "/backup/init",
        "/backup/run",
        "/backup/run/{id}",
        "/backup/snapshots",
        "/backup/restore/{snapshot_id}",
        "/tailscale/status",
        "/tailscale/config",
        "/tailscale/refresh",
        "/auth/api-keys",
        "/auth/api-keys/{id}",
        "/apps/{id}/gpu",
        "/apps/{id}/lan",
        "/apps/{id}/rename",
        "/apps/{id}/tailscale",
        "/apps/{id}/dismiss-credentials",
        "/apps/{id}/dismiss-backup-password",
        "/apps/{id}/backup-password",
        "/updates/status",
        "/updates/check",
        "/updates/update-all",
        "/updates/config",
        "/cloudflare/status",
        "/cloudflare/config",
        "/cloudflare/zones",
        "/apps/{id}/domain",
        "/backup/aws-setup",
        "/backup/jobs",
        "/backup/jobs/{id}",
        "/backup/jobs/{id}/run",
        "/backup/jobs/{id}/progress",
        "/backup/verify",
    ];

    for path in expected {
        assert!(paths.contains_key(path), "Missing endpoint: {path}");
    }
}

// ── OpenAPI includes new schemas ───────────────────────────────────────

// ── Browse endpoint ────────────────────────────────────────────────────────

#[tokio::test]
async fn browse_root_returns_entries() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/browse?path=/", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["path"], "/");
    assert!(json["entries"].as_array().is_some());
}

#[tokio::test]
async fn browse_default_path_returns_root() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/browse", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["path"], "/");
}

// ── System stats ────────────────────────────────────────────────────────

#[tokio::test]
async fn stats_returns_cpu_and_memory() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/stats", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json["cpu_count"].as_u64().unwrap() > 0);
    assert!(json["ram_total_bytes"].as_u64().unwrap() > 0);
}

// ── Global config ───────────────────────────────────────────────────────

#[tokio::test]
async fn global_config_get_returns_version() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/config", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json["version"].is_string());
}

#[tokio::test]
async fn global_config_update_persists() {
    let data_dir = data_dir();
    let state = myground::AppState::with_docker(None, data_dir.clone());

    let hash = secret_hash();
    myground::config::save_auth_config(
        &data_dir,
        &myground::config::AuthConfig {
            username: "admin".to_string(),
            password_hash: hash,
            cli_token_hash: None,
            api_keys: vec![],
        },
    )
    .unwrap();
    let token = myground::auth::generate_session_token();
    state.sessions.write().unwrap().insert(token.clone());
    let cookie = format!("myground_session={token}");

    let router = myground::build_router(state);

    let (status, json) = put_json_auth(
        router.clone(),
        "/api/config",
        r#"{"version":"0.1.0","default_storage_path":"/mnt/data"}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);

    let (status, json) = get_auth(router, "/api/config", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["default_storage_path"], "/mnt/data");
}

#[tokio::test]
async fn saving_the_config_it_read_keeps_backup_secrets() {
    let (app, cookie, data_dir) = app_authed_with_dir();
    let body = r#"{"version":"0.1.0","default_remote_destination":{"repository":"s3:s3.amazonaws.com/b","password":"pw","s3_access_key":"AK","s3_secret_key":"SK"}}"#;
    let (status, _) = put_json_auth(app.clone(), "/api/config", body, &cookie).await;
    assert_eq!(status, StatusCode::OK);

    let (_, mut json) = get_auth(app.clone(), "/api/config", &cookie).await;
    assert_eq!(json["default_remote_destination"]["s3_secret_key"], "***");
    json["default_storage_path"] = "/mnt/data".into();
    let (status, _) = put_json_auth(app.clone(), "/api/config", &json.to_string(), &cookie).await;
    assert_eq!(status, StatusCode::OK);
    let stored = || {
        let cfg = myground::config::load_global_config(&data_dir).unwrap();
        cfg.default_remote_destination.unwrap()
    };
    assert_eq!(stored().s3_secret_key.as_deref(), Some("SK"));
    assert_eq!(stored().password.as_deref(), Some("pw"));

    json["default_remote_destination"]["s3_secret_key"] = "NEW".into();
    put_json_auth(app, "/api/config", &json.to_string(), &cookie).await;
    assert_eq!(stored().s3_secret_key.as_deref(), Some("NEW"));
}

// ── Test a backup destination ───────────────────────────────────────

#[tokio::test]
async fn verify_uses_the_stored_secret_for_a_redacted_one() {
    let (app, cookie, data_dir) = app_authed_with_dir();
    // Refused only once both keys are there, so no request goes out.
    let repo = "s3:http://localhost/b".to_string();
    let dest =
        serde_json::json!({"repository": repo, "s3_access_key": "AK", "s3_secret_key": "***"});
    let path = "/api/backup/verify";

    let (status, json) = post_json_auth(app.clone(), path, &dest.to_string(), &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["error"], "Enter the S3 access key and secret key");

    let mut cfg = myground::config::load_global_config(&data_dir).unwrap();
    cfg.default_remote_destination = Some(myground::config::BackupConfig {
        repository: Some(repo),
        s3_access_key: Some("AK".into()),
        s3_secret_key: Some("SK".into()),
        ..Default::default()
    });
    myground::config::save_global_config(&data_dir, &cfg).unwrap();
    let (_, json) = post_json_auth(app, path, &dest.to_string(), &cookie).await;
    let error = json["error"].as_str().unwrap();
    assert!(error.starts_with("Backups run in a container"), "{error}");
}

#[tokio::test]
async fn verify_tests_the_folder_of_a_local_destination() {
    let (app, cookie, data_dir) = app_authed_with_dir();
    // Its password opens nothing: only the apps' own folders in it hold repositories.
    let verify = async |repo: std::path::PathBuf| {
        let body = serde_json::json!({ "repository": repo, "password": "pw" }).to_string();
        let (_, json) = post_json_auth(app.clone(), "/api/backup/verify", &body, &cookie).await;
        json
    };

    let json = verify(data_dir.clone()).await;
    assert_eq!(json["ok"], true, "{json}");
    assert!(
        json["message"]
            .as_str()
            .unwrap()
            .starts_with("Folder found")
    );
    assert!(json.get("snapshot_count").is_none());

    let missing = data_dir.join("missing");
    let json = verify(missing.clone()).await;
    assert_eq!(json["ok"], false);
    assert!(
        json["error"]
            .as_str()
            .unwrap()
            .starts_with("Folder not found")
    );
    assert!(!missing.exists());
}

#[tokio::test]
async fn verify_tests_the_repository_of_a_backup_job() {
    let (app, cookie, data_dir) = app_authed_with_dir();
    let verify = async |app_id: &str, repo: &std::path::Path| {
        let body = serde_json::json!({
            "app_id": app_id, "destination_type": "local", "repository": repo, "password": "pw",
        });
        let path = "/api/backup/verify";
        post_json_auth(app.clone(), path, &body.to_string(), &cookie).await
    };

    // The folder is there, the app's own one in it isn't until the first backup.
    let repo = data_dir.join("backups");
    std::fs::create_dir(&repo).unwrap();
    let (_, json) = verify("memos", &repo).await;
    assert_eq!(json["ok"], true, "{json}");
    let message = json["message"].as_str().unwrap();
    assert!(message.ends_with("no backups there yet."), "{message}");
    assert_eq!(std::fs::read_dir(&repo).unwrap().count(), 0);

    let missing = data_dir.join("missing");
    let (_, json) = verify("memos", &missing).await;
    let error = format!("Folder not found: {}", missing.display());
    assert_eq!(json["error"], error);
    assert!(!missing.exists());

    let (status, _) = verify("../memos", &repo).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn verify_gives_a_backup_job_what_the_backup_would() {
    let (app, cookie, data_dir) = app_authed_with_dir();
    let verify = async |job: serde_json::Value| {
        post_json_auth(app.clone(), "/api/backup/verify", &job.to_string(), &cookie)
            .await
            .1
    };

    // A new job brings a password along; one that exists has the app's.
    let mut job =
        serde_json::json!({"app_id": "memos", "destination_type": "local", "repository": data_dir});
    assert_eq!(verify(job.clone()).await["ok"], true);
    job["id"] = "j".into();
    let json = verify(job.clone()).await;
    assert!(
        json["error"].as_str().unwrap().contains("password"),
        "{json}"
    );
    let state = myground::config::InstalledAppState {
        installed: true,
        backup_password: Some("pw".into()),
        ..Default::default()
    };
    myground::config::save_app_state(&data_dir, "memos", &state).unwrap();
    assert_eq!(verify(job).await["ok"], true);

    // The default destination's repository and keys: refused only once all of them are there.
    let mut cfg = myground::config::load_global_config(&data_dir).unwrap();
    cfg.default_remote_destination = Some(myground::config::BackupConfig {
        repository: Some("s3:http://localhost/b".into()),
        s3_access_key: Some("AK".into()),
        s3_secret_key: Some("SK".into()),
        ..Default::default()
    });
    myground::config::save_global_config(&data_dir, &cfg).unwrap();
    let json = verify(serde_json::json!({"app_id": "memos", "destination_type": "remote"})).await;
    let error = json["error"].as_str().unwrap();
    assert!(error.starts_with("Backups run in a container"), "{error}");
}

// ── App rename ──────────────────────────────────────────────────────

#[tokio::test]
async fn rename_not_installed_returns_400() {
    let (app, cookie) = app_authed();
    let (status, json) = put_json_auth(
        app,
        "/api/apps/whoami/rename",
        r#"{"display_name":"My Whoami"}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
}

// ── Dismiss endpoints ───────────────────────────────────────────────────

#[tokio::test]
async fn dismiss_credentials_not_installed_returns_400() {
    let (app, cookie) = app_authed();
    let (status, json) = post_auth(app, "/api/apps/whoami/dismiss-credentials", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
}

#[tokio::test]
async fn dismiss_backup_password_not_installed_returns_400() {
    let (app, cookie) = app_authed();
    let (status, json) = post_auth(app, "/api/apps/whoami/dismiss-backup-password", &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
}

// ── OpenAPI includes new schemas ───────────────────────────────────────

#[tokio::test]
async fn openapi_spec_includes_new_schemas() {
    let (app, cookie) = app_authed();
    let (_, json) = get_auth(app, "/api/docs/openapi.json", &cookie).await;
    let schemas = json["components"]["schemas"].as_object().unwrap();
    assert!(
        schemas.contains_key("InstallRequest"),
        "Missing InstallRequest schema"
    );
    assert!(
        schemas.contains_key("InstallResponse"),
        "Missing InstallResponse schema"
    );
    assert!(
        schemas.contains_key("AppBackupConfig"),
        "Missing AppBackupConfig schema"
    );
    assert!(
        schemas.contains_key("AuthStatus"),
        "Missing AuthStatus schema"
    );
    assert!(
        schemas.contains_key("TailscaleStatus"),
        "Missing TailscaleStatus schema"
    );
    assert!(
        schemas.contains_key("TailscaleConfig"),
        "Missing TailscaleConfig schema"
    );
}

// ── Auth endpoints ──────────────────────────────────────────────────────

#[tokio::test]
async fn auth_status_returns_setup_required() {
    let (status, json) = get(app(), "/api/auth/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["setup_required"], true);
    assert_eq!(json["authenticated"], false);
}

#[tokio::test]
async fn auth_setup_creates_account() {
    let state = myground::AppState::with_docker(None, data_dir());
    let router = myground::build_router(state);

    let (status, json) = post_json(
        router.clone(),
        "/api/auth/setup",
        r#"{"username":"admin","password":"secret123"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);
}

#[tokio::test]
async fn auth_setup_rejects_short_password() {
    let state = myground::AppState::with_docker(None, data_dir());
    let router = myground::build_router(state);

    let (status, json) = post_json(
        router.clone(),
        "/api/auth/setup",
        r#"{"username":"admin","password":"short"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(json["message"].as_str().unwrap().contains("at least 8"));
}

#[tokio::test]
async fn auth_setup_rejects_duplicate() {
    let state = myground::AppState::with_docker(None, data_dir());
    let router = myground::build_router(state);

    let _ = post_json(
        router.clone(),
        "/api/auth/setup",
        r#"{"username":"admin","password":"secret123"}"#,
    )
    .await;

    // Second setup attempt — needs auth now since setup was already done
    let (status, _json) = post_json_auth(
        router.clone(),
        "/api/auth/setup",
        r#"{"username":"admin2","password":"othersecret"}"#,
        "myground_session=invalid",
    )
    .await;
    // It will get 401 since we don't have a valid session, OR 400 if the middleware lets setup through
    // Actually, /auth/setup is only allowed when auth isn't configured. After setup, it requires auth.
    // But once auth is configured, /auth/setup is no longer in the "no auth required" list.
    // So it will hit the session check and fail with 401.
    assert!(status == StatusCode::BAD_REQUEST || status == StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn auth_login_with_valid_credentials() {
    let state = myground::AppState::with_docker(None, data_dir());
    let router = myground::build_router(state);

    // Setup first
    let _ = post_json(
        router.clone(),
        "/api/auth/setup",
        r#"{"username":"admin","password":"secret123"}"#,
    )
    .await;

    // Login
    let (status, json) = post_json(
        router.clone(),
        "/api/auth/login",
        r#"{"username":"admin","password":"secret123"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);
}

#[tokio::test]
async fn auth_login_with_wrong_password() {
    let (router, _, _) = app_authed_with_dir();

    let (status, json) = post_json(
        router.clone(),
        "/api/auth/login",
        r#"{"username":"admin","password":"wrongpass"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(json["ok"], false);
}

#[tokio::test]
async fn auth_login_rate_limited_after_failures() {
    let (router, _, _) = app_authed_with_dir();

    // 5 failed attempts
    for _ in 0..5 {
        let _ = post_json(
            router.clone(),
            "/api/auth/login",
            r#"{"username":"admin","password":"wrongpass"}"#,
        )
        .await;
    }

    // 6th attempt should be rate limited
    let (status, json) = post_json(
        router.clone(),
        "/api/auth/login",
        r#"{"username":"admin","password":"secret123"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(json["message"].as_str().unwrap().contains("Too many"));
}

// ── Tailscale endpoints ─────────────────────────────────────────────────

#[tokio::test]
async fn tailscale_status_returns_disabled_by_default() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/tailscale/status", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["enabled"], false);
    assert_eq!(json["exit_node_running"], false);
}

// ── GPU toggle endpoint ─────────────────────────────────────────────────

#[tokio::test]
async fn gpu_toggle_unknown_app_returns_404() {
    let (app, cookie) = app_authed();
    let (status, json) = put_json_auth(
        app,
        "/api/apps/nonexistent/gpu",
        r#"{"mode":"nvidia"}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json["ok"], false);
}

#[tokio::test]
async fn gpu_toggle_unsupported_app_returns_400() {
    let (app, cookie) = app_authed();
    // whoami has no gpu support configured
    let (status, json) =
        put_json_auth(app, "/api/apps/whoami/gpu", r#"{"mode":"nvidia"}"#, &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
    assert!(
        json["message"]
            .as_str()
            .unwrap()
            .contains("does not support GPU")
    );
}

#[tokio::test]
async fn gpu_toggle_invalid_mode_returns_400() {
    let (app, cookie) = app_authed();
    let (status, json) =
        put_json_auth(app, "/api/apps/jellyfin/gpu", r#"{"mode":"amd"}"#, &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
    assert!(
        json["message"]
            .as_str()
            .unwrap()
            .contains("Invalid GPU mode")
    );
}

#[tokio::test]
async fn gpu_toggle_not_installed_returns_400() {
    let (app, cookie) = app_authed();
    // jellyfin supports GPU but isn't installed
    let (status, json) = put_json_auth(
        app,
        "/api/apps/jellyfin/gpu",
        r#"{"mode":"nvidia"}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
    assert!(json["message"].as_str().unwrap().contains("not installed"));
}

#[tokio::test]
async fn apps_list_includes_gpu_fields() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/apps", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    for svc in json.as_array().unwrap() {
        assert!(
            svc.get("supports_gpu").is_some(),
            "Missing supports_gpu field"
        );
        // gpu_mode is skip_serializing_if None, so check it's absent when not set
    }
    // jellyfin should have supports_gpu: true
    let jellyfin = json
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "jellyfin")
        .unwrap();
    assert_eq!(jellyfin["supports_gpu"], true);
    // whoami should have supports_gpu: false
    let whoami = json
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "whoami")
        .unwrap();
    assert_eq!(whoami["supports_gpu"], false);
}

// ── Updates endpoints ───────────────────────────────────────────────────

#[tokio::test]
async fn update_status_returns_version() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/updates/status", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["myground_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(json["myground_update_available"], false);
    assert!(json["apps"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn update_check_returns_ok() {
    let (app, cookie) = app_authed();
    let (status, json) = post_auth(app, "/api/updates/check", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);
    assert!(json["message"].as_str().unwrap().contains("check"));
}

#[tokio::test]
async fn update_all_returns_ok() {
    let (app, cookie) = app_authed();
    let (status, json) = post_auth(app, "/api/updates/update-all", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);
}

#[tokio::test]
async fn self_update_rejects_non_ws_request() {
    let (app, cookie) = app_authed();
    // Self-update is now a WebSocket endpoint; plain GET (no upgrade) should be rejected
    let response = app
        .oneshot(
            Request::get("/api/updates/self-update")
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn update_config_get_returns_defaults() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/updates/config", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["auto_update_apps"], false);
    assert_eq!(json["auto_update_myground"], false);
}

#[tokio::test]
async fn update_config_update_persists() {
    let data_dir = data_dir();
    let state = myground::AppState::with_docker(None, data_dir.clone());

    let hash = secret_hash();
    myground::config::save_auth_config(
        &data_dir,
        &myground::config::AuthConfig {
            username: "admin".to_string(),
            password_hash: hash,
            cli_token_hash: None,
            api_keys: vec![],
        },
    )
    .unwrap();
    let token = myground::auth::generate_session_token();
    state.sessions.write().unwrap().insert(token.clone());
    let cookie = format!("myground_session={token}");

    let router = myground::build_router(state);

    let (status, json) = put_json_auth(
        router.clone(),
        "/api/updates/config",
        r#"{"auto_update_apps":true,"auto_update_myground":true}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);

    let (status, json) = get_auth(router, "/api/updates/config", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["auto_update_apps"], true);
    assert_eq!(json["auto_update_myground"], true);
}

// ── Auth config round-trip ──────────────────────────────────────────────

#[tokio::test]
async fn global_config_with_auth_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    myground::config::ensure_data_dir(base).unwrap();

    let auth = myground::config::AuthConfig {
        username: "admin".to_string(),
        password_hash: "hash123".to_string(),
        cli_token_hash: None,
        api_keys: vec![],
    };
    myground::config::save_auth_config(base, &auth).unwrap();

    let loaded = myground::config::load_auth_config(base).unwrap().unwrap();
    assert_eq!(loaded.username, "admin");
    assert_eq!(loaded.password_hash, "hash123");
}

#[tokio::test]
async fn global_config_with_tailscale_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    myground::config::ensure_data_dir(base).unwrap();

    let ts = myground::config::TailscaleConfig {
        enabled: true,
        provider: "headscale".to_string(),
        login_server: Some("https://vpn.example.com".to_string()),
        auth_key: None, // auth_key is skip_serializing — not stored
        tailnet: Some("tail1234b.ts.net".to_string()),
        pihole_dns: true,
        exit_hostname: None,
        ssh_forward: false,
    };
    myground::config::save_tailscale_config(base, &ts).unwrap();

    let loaded = myground::config::load_tailscale_config(base)
        .unwrap()
        .unwrap();
    assert!(loaded.enabled);
    assert!(loaded.auth_key.is_none()); // auth_key is never written
    assert_eq!(loaded.provider_name(), "headscale");
    assert_eq!(
        loaded.login_server.as_deref(),
        Some("https://vpn.example.com")
    );
    assert_eq!(loaded.tailnet.unwrap(), "tail1234b.ts.net");
}

// ── API key endpoints ───────────────────────────────────────────────────

/// GET with Bearer token auth.
async fn get_bearer(app: axum::Router, path: &str, key: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(
            Request::get(path)
                .header("authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (status, json_body(response).await)
}

#[tokio::test]
async fn api_key_create_list_revoke() {
    let data_dir = data_dir();
    let state = myground::AppState::with_docker(None, data_dir.clone());

    let hash = secret_hash();
    myground::config::save_auth_config(
        &data_dir,
        &myground::config::AuthConfig {
            username: "admin".to_string(),
            password_hash: hash,
            cli_token_hash: None,
            api_keys: vec![],
        },
    )
    .unwrap();
    let token = myground::auth::generate_session_token();
    state.sessions.write().unwrap().insert(token.clone());
    let cookie = format!("myground_session={token}");

    let router = myground::build_router(state);

    // Create a key
    let (status, json) = post_json_auth(
        router.clone(),
        "/api/auth/api-keys",
        r#"{"name":"test-key"}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);
    assert!(json["key"].as_str().unwrap().starts_with("myground_ak_"));
    let key_id = json["id"].as_str().unwrap().to_string();
    let raw_key = json["key"].as_str().unwrap().to_string();

    // List keys
    let (status, json) = get_auth(router.clone(), "/api/auth/api-keys", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    let keys = json.as_array().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["name"], "test-key");
    // key_hash should NOT be in the response
    assert!(keys[0].get("key_hash").is_none());

    // Use key to authenticate
    let (status, _) = get_bearer(router.clone(), "/api/health", &raw_key).await;
    assert_eq!(status, StatusCode::OK);

    // Use key for a protected endpoint
    let (status, _) = get_bearer(router.clone(), "/api/apps", &raw_key).await;
    assert_eq!(status, StatusCode::OK);

    // Revoke key
    let (status, json) = delete_auth(
        router.clone(),
        &format!("/api/auth/api-keys/{key_id}"),
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);

    // Key should no longer work
    let (status, _) = get_bearer(router.clone(), "/api/apps", &raw_key).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // List should be empty
    let (status, json) = get_auth(router.clone(), "/api/auth/api-keys", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn api_key_empty_name_rejected() {
    let (app, cookie) = app_authed();
    let (status, json) = post_json_auth(app, "/api/auth/api-keys", r#"{"name":""}"#, &cookie).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(json["message"].as_str().unwrap().contains("Name required"));
}

#[tokio::test]
async fn api_key_revoke_nonexistent_returns_404() {
    let (app, cookie) = app_authed();
    let (status, json) = delete_auth(app, "/api/auth/api-keys/deadbeef", &cookie).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json["ok"], false);
}

#[tokio::test]
async fn openapi_includes_api_key_endpoints() {
    let (app, cookie) = app_authed();
    let (_, json) = get_auth(app, "/api/docs/openapi.json", &cookie).await;
    let paths = json["paths"].as_object().unwrap();
    assert!(
        paths.contains_key("/auth/api-keys"),
        "Missing /auth/api-keys endpoint"
    );
    assert!(
        paths.contains_key("/auth/api-keys/{id}"),
        "Missing /auth/api-keys/{{id}} endpoint"
    );
}

// ── AWS auto-setup endpoint ─────────────────────────────────────────────

#[tokio::test]
async fn aws_setup_requires_auth() {
    let (app, _cookie) = app_authed();
    let (status, _) = post_json(
        app,
        "/api/backup/aws-setup",
        r#"{"access_key":"AKIA1234","secret_key":"secret","region":"us-east-1"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn aws_setup_rejects_empty_credentials() {
    let (app, cookie) = app_authed();
    let (status, json) = post_json_auth(
        app,
        "/api/backup/aws-setup",
        r#"{"access_key":"","secret_key":"secret","region":"us-east-1"}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
    assert!(json["message"].as_str().unwrap().contains("access key"));
}

#[tokio::test]
async fn aws_setup_rejects_empty_secret() {
    let (app, cookie) = app_authed();
    let (status, json) = post_json_auth(
        app,
        "/api/backup/aws-setup",
        r#"{"access_key":"AKIA1234","secret_key":"","region":"us-east-1"}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
    assert!(json["message"].as_str().unwrap().contains("secret key"));
}

#[tokio::test]
async fn aws_setup_rejects_empty_region() {
    let (app, cookie) = app_authed();
    let (status, json) = post_json_auth(
        app,
        "/api/backup/aws-setup",
        r#"{"access_key":"AKIA1234","secret_key":"secret","region":""}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
    assert!(json["message"].as_str().unwrap().contains("region"));
}

#[tokio::test]
async fn openapi_includes_aws_setup_schemas() {
    let (app, cookie) = app_authed();
    let (_, json) = get_auth(app, "/api/docs/openapi.json", &cookie).await;
    let schemas = json["components"]["schemas"].as_object().unwrap();
    assert!(
        schemas.contains_key("AwsSetupRequest"),
        "Missing AwsSetupRequest schema"
    );
    assert!(
        schemas.contains_key("AwsSetupResult"),
        "Missing AwsSetupResult schema"
    );
}

// ── Backup job API tests ────────────────────────────────────────────────

/// Create an authed router with a known data_dir, returning (router, cookie, data_dir).
fn app_authed_with_dir() -> (axum::Router, String, std::path::PathBuf) {
    let data_dir = data_dir();
    let state = myground::AppState::with_docker(None, data_dir.clone());

    let hash = secret_hash();
    myground::config::save_auth_config(
        &data_dir,
        &myground::config::AuthConfig {
            username: "admin".to_string(),
            password_hash: hash,
            cli_token_hash: None,
            api_keys: vec![],
        },
    )
    .unwrap();
    let token = myground::auth::generate_session_token();
    state.sessions.write().unwrap().insert(token.clone());
    let cookie = format!("myground_session={token}");

    (myground::build_router(state), cookie, data_dir)
}

/// Mark an app as installed by writing a state.toml with installed=true.
fn mark_installed(data_dir: &std::path::Path, app_id: &str) {
    let mut st = myground::config::InstalledAppState::default();
    st.installed = true;
    myground::config::save_app_state(data_dir, app_id, &st).unwrap();
}

#[tokio::test]
async fn backup_job_create_returns_job_with_id() {
    let (router, cookie, data_dir) = app_authed_with_dir();
    mark_installed(&data_dir, "whoami");

    let (status, json) = post_json_auth(
        router,
        "/api/backup/jobs",
        r#"{"app_id":"whoami","destination_type":"local"}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(json["id"].as_str().is_some(), "Job should have an id");
    assert_eq!(json["destination_type"], "local");
}

#[tokio::test]
async fn backup_job_list_returns_created_jobs() {
    let (router, cookie, data_dir) = app_authed_with_dir();
    mark_installed(&data_dir, "whoami");

    // Create two jobs
    let (s1, _) = post_json_auth(
        router.clone(),
        "/api/backup/jobs",
        r#"{"app_id":"whoami","destination_type":"local"}"#,
        &cookie,
    )
    .await;
    assert_eq!(s1, StatusCode::OK);

    let (s2, _) = post_json_auth(
        router.clone(),
        "/api/backup/jobs",
        r#"{"app_id":"whoami","destination_type":"remote"}"#,
        &cookie,
    )
    .await;
    assert_eq!(s2, StatusCode::OK);

    let (status, json) = get_auth(router, "/api/backup/jobs", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    let jobs = json.as_array().unwrap();
    assert_eq!(jobs.len(), 2);
    assert!(jobs.iter().any(|j| j["destination_type"] == "local"));
    assert!(jobs.iter().any(|j| j["destination_type"] == "remote"));
}

#[tokio::test]
async fn backup_job_update_persists_changes() {
    let (router, cookie, data_dir) = app_authed_with_dir();
    mark_installed(&data_dir, "whoami");

    let (_, created) = post_json_auth(
        router.clone(),
        "/api/backup/jobs",
        r#"{"app_id":"whoami","destination_type":"local"}"#,
        &cookie,
    )
    .await;
    let job_id = created["id"].as_str().unwrap();

    let (status, json) = put_json_auth(
        router.clone(),
        &format!("/api/backup/jobs/{job_id}"),
        r#"{"schedule":"daily","repository":"/my/backups"}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);

    // Verify via list
    let (_, list) = get_auth(router, "/api/backup/jobs", &cookie).await;
    let jobs = list.as_array().unwrap();
    let updated = jobs
        .iter()
        .find(|j| j["id"].as_str() == Some(job_id))
        .unwrap();
    assert_eq!(updated["schedule"], "daily");
    assert_eq!(updated["repository"], "/my/backups");
}

#[tokio::test]
async fn backup_job_delete_removes_it() {
    let (router, cookie, data_dir) = app_authed_with_dir();
    mark_installed(&data_dir, "whoami");

    let (_, created) = post_json_auth(
        router.clone(),
        "/api/backup/jobs",
        r#"{"app_id":"whoami","destination_type":"local"}"#,
        &cookie,
    )
    .await;
    let job_id = created["id"].as_str().unwrap();

    let (status, json) = delete_auth(
        router.clone(),
        &format!("/api/backup/jobs/{job_id}"),
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);

    let (_, list) = get_auth(router, "/api/backup/jobs", &cookie).await;
    assert!(list.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn backup_job_create_not_installed_returns_400() {
    let (router, cookie, _data_dir) = app_authed_with_dir();
    // whoami is NOT installed
    let (status, json) = post_json_auth(
        router,
        "/api/backup/jobs",
        r#"{"app_id":"whoami","destination_type":"local"}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["ok"], false);
}

#[tokio::test]
async fn backup_job_run_not_installed_returns_error() {
    let (router, cookie, data_dir) = app_authed_with_dir();
    mark_installed(&data_dir, "whoami");

    // Create a job
    let (_, created) = post_json_auth(
        router.clone(),
        "/api/backup/jobs",
        r#"{"app_id":"whoami","destination_type":"local"}"#,
        &cookie,
    )
    .await;
    let job_id = created["id"].as_str().unwrap();

    // Un-install by overwriting state
    let mut st = myground::config::InstalledAppState::default();
    st.installed = false;
    // Keep the job in state for the run attempt
    st.backup_jobs.push(myground::config::BackupJob {
        id: job_id.to_string(),
        destination_type: "local".to_string(),
        ..Default::default()
    });
    myground::config::save_app_state(&data_dir, "whoami", &st).unwrap();

    let (status, json) =
        post_auth(router, &format!("/api/backup/jobs/{job_id}/run"), &cookie).await;
    // Should fail because the app is not installed
    assert_ne!(status, StatusCode::OK);
    assert_eq!(json["ok"], false);
}

#[tokio::test]
async fn restore_progress_nonexistent_returns_404() {
    let (app, cookie) = app_authed();
    let (status, json) =
        get_auth(app, "/api/backup/restore/nonexistent-id/progress", &cookie).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json["ok"], false);
}

#[tokio::test]
async fn restore_list_returns_empty_initially() {
    let (app, cookie) = app_authed();
    let (status, json) = get_auth(app, "/api/backup/restores", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn backup_jobs_survive_state_reload() {
    let (router, cookie, data_dir) = app_authed_with_dir();
    mark_installed(&data_dir, "whoami");

    // Create a job
    let (_, created) = post_json_auth(
        router.clone(),
        "/api/backup/jobs",
        r#"{"app_id":"whoami","destination_type":"local","schedule":"daily"}"#,
        &cookie,
    )
    .await;
    let job_id = created["id"].as_str().unwrap();

    // Rebuild router from same data_dir (simulates restart)
    let state2 = myground::AppState::with_docker(None, data_dir.clone());
    let token2 = myground::auth::generate_session_token();
    state2.sessions.write().unwrap().insert(token2.clone());
    let cookie2 = format!("myground_session={token2}");
    let router2 = myground::build_router(state2);

    let (status, json) = get_auth(router2, "/api/backup/jobs", &cookie2).await;
    assert_eq!(status, StatusCode::OK);
    let jobs = json.as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["id"].as_str(), Some(job_id));
    assert_eq!(jobs[0]["schedule"], "daily");
}

#[tokio::test]
async fn extra_folder_host_path_with_colon_returns_400() {
    let (router, cookie, data_dir) = app_authed_with_dir();
    mark_installed(&data_dir, "jellyfin");
    let (status, json) = put_json_auth(
        router,
        "/api/apps/jellyfin/folders",
        r#"{"folders":[{"container_path":"/extra","host_path":"/mnt/a:b"}]}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        json["message"]
            .as_str()
            .unwrap()
            .contains("must not contain ':'"),
        "{json}"
    );
}

#[tokio::test]
async fn saving_repository_or_storage_path_with_colon_returns_400() {
    let (router, cookie, data_dir) = app_authed_with_dir();
    mark_installed(&data_dir, "whoami");
    let (_, created) = post_json_auth(
        router.clone(),
        "/api/backup/jobs",
        r#"{"app_id":"whoami","destination_type":"local"}"#,
        &cookie,
    )
    .await;
    let job_id = created["id"].as_str().unwrap();
    let cases = [
        (
            "POST",
            "/api/backup/jobs".to_string(),
            r#"{"app_id":"whoami","destination_type":"local","repository":"/mnt/a:b"}"#,
        ),
        (
            "PUT",
            format!("/api/backup/jobs/{job_id}"),
            r#"{"repository":"/mnt/a:b"}"#,
        ),
        (
            "PUT",
            "/api/backup/config".to_string(),
            r#"{"repository":"/mnt/a:b"}"#,
        ),
        (
            "PUT",
            "/api/config".to_string(),
            r#"{"version":"0.1.0","default_storage_path":"/mnt/a:b"}"#,
        ),
        (
            "PUT",
            "/api/config".to_string(),
            r#"{"version":"0.1.0","default_local_destination":{"repository":"/mnt/a:b"}}"#,
        ),
    ];
    for (method, path, body) in cases {
        let (status, json) = if method == "POST" {
            post_json_auth(router.clone(), &path, body, &cookie).await
        } else {
            put_json_auth(router.clone(), &path, body, &cookie).await
        };
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path} {body}");
        assert!(
            json["message"]
                .as_str()
                .unwrap()
                .contains("must not contain ':'"),
            "{json}"
        );
    }
    // S3 repositories keep their scheme.
    let (status, _) = put_json_auth(
        router,
        "/api/backup/config",
        r#"{"repository":"s3:https://s3.amazonaws.com/bucket"}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn saving_paths_under_blocked_folders_still_works() {
    // Root installs keep their data under /root, and Settings sends the defaults it was given back.
    let (router, cookie) = app_authed();
    let (status, json) = put_json_auth(
        router,
        "/api/config",
        r#"{"version":"0.1.0","default_storage_path":"/root/.myground/apps","default_local_destination":{"repository":"/root/backups"}}"#,
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
}
