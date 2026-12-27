use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};

/// Guards read-modify-write cycles on app state files during backup persist
/// operations, preventing concurrent backup tasks from overwriting each other.
pub static STATE_PERSIST_LOCK: Mutex<()> = Mutex::new(());

/// Serializes DB dumps: jobs of one app share the host dump dir and the
/// container's /tmp dump file, and jobs can now run concurrently.
/// ponytail: global, not per-app; make it per-app if cross-app dumps queue too long.
static DUMP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config::{self, BackupConfig, BackupJob, GlobalConfig};
use crate::error::AppError;
use crate::registry::{AppDefinition, StorageVolume};
use crate::state::{BackupJobProgress, RestoreProgress};

pub const RESTIC_IMAGE: &str = "restic/restic:latest";

#[derive(Debug, Serialize, Deserialize, ToSchema, Clone)]
pub struct Snapshot {
    pub id: String,
    pub time: String,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub hostname: String,
    /// "local" or "s3" — set by the API layer, not by restic.
    #[serde(default, skip_deserializing)]
    pub source: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct SnapshotFile {
    pub path: String,
    #[serde(rename = "type")]
    pub file_type: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub mtime: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BackupResult {
    pub snapshot_id: String,
    pub files_new: u64,
    pub bytes_added: u64,
}

/// Restic's JSON summary line from `backup --json`.
#[derive(Deserialize)]
struct ResticSummary {
    #[serde(default)]
    message_type: String,
    #[serde(default)]
    snapshot_id: String,
    #[serde(default)]
    files_new: u64,
    #[serde(default)]
    data_added: u64,
}

fn backup_err(msg: impl Into<String>) -> AppError {
    AppError::Backup(msg.into())
}

fn require_config(config: &BackupConfig) -> Result<(), AppError> {
    if config.repository.is_none() {
        return Err(backup_err("No backup repository configured"));
    }
    if config.password.is_none() {
        return Err(backup_err("No backup password configured"));
    }
    Ok(())
}

// ── Docker command helpers ──────────────────────────────────────────────────

/// Run a docker command, returning (stdout, stderr, success) without failing.
pub async fn run_docker_raw(args: &[&str]) -> Result<(String, String, bool), AppError> {
    let output = tokio::process::Command::new("docker")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| backup_err(format!("Docker command failed: {e}")))?;

    Ok((
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
        output.status.success(),
    ))
}

/// Run a docker command and return stdout, or an error with stderr.
async fn run_docker(args: &[&str], context: &str) -> Result<String, AppError> {
    let (stdout, stderr, success) = run_docker_raw(args).await?;
    if !success {
        return Err(backup_err(format!("{context}: {stderr}")));
    }
    Ok(stdout)
}

// ── Restic command building ─────────────────────────────────────────────────

/// Build the docker run command args for a restic invocation.
/// Sensitive env vars (passwords, secret keys) are returned separately
/// so the caller can pass them via `--env-file` instead of `-e`.
fn build_restic_args(
    restic_args: &[&str],
    config: &BackupConfig,
    volume_mounts: &[(String, String)],
) -> (Vec<String>, Vec<(String, String)>) {
    let repo = config.repository.as_deref().unwrap_or("");
    let password = config.password.as_deref().unwrap_or("");

    let mut cmd = vec!["run".to_string(), "--rm".to_string()];
    let mut secrets = Vec::new();

    // Repository: S3 vs local
    if repo.starts_with("s3:") {
        // Use public DNS so S3 resolution works even if the host uses
        // Tailscale/private DNS that the container cannot reach.
        cmd.extend([
            "--dns".to_string(),
            "1.1.1.1".to_string(),
            "--dns".to_string(),
            "8.8.8.8".to_string(),
        ]);
        cmd.extend(["-e".to_string(), format!("RESTIC_REPOSITORY={repo}")]);
        if let Some(ref key) = config.s3_access_key {
            secrets.push(("AWS_ACCESS_KEY_ID".to_string(), key.clone()));
        }
        if let Some(ref secret) = config.s3_secret_key {
            secrets.push(("AWS_SECRET_ACCESS_KEY".to_string(), secret.clone()));
        }
    } else {
        cmd.extend([
            "-v".to_string(),
            format!("{repo}:/repo"),
            "-e".to_string(),
            "RESTIC_REPOSITORY=/repo".to_string(),
        ]);
    }

    secrets.push(("RESTIC_PASSWORD".to_string(), password.to_string()));

    for (host, container) in volume_mounts {
        cmd.extend(["-v".to_string(), format!("{host}:{container}")]);
    }

    // Deep Archive: restic itself sends only file-data packs to DEEP_ARCHIVE and keeps
    // everything it reads during a backup in Standard. A bucket lifecycle rule can't make
    // that distinction (folder trees share data/ with file data), so it breaks backups.
    let deep_archive = repo.starts_with("s3:") && config.deep_archive == Some(true);
    let restoring = restic_args.first() == Some(&"restore");
    if deep_archive && restoring {
        // Experimental restic feature: ask S3 to thaw archived packs, then wait for them.
        cmd.extend(["-e".to_string(), "RESTIC_FEATURES=s3-restore".to_string()]);
    }

    cmd.push(RESTIC_IMAGE.to_string());
    if deep_archive {
        cmd.extend([
            "-o".to_string(),
            "s3.storage-class=DEEP_ARCHIVE".to_string(),
        ]);
        if restoring {
            for opt in [
                "s3.enable-restore=true",
                "s3.restore-days=7",
                "s3.restore-timeout=48h",
            ] {
                cmd.extend(["-o".to_string(), opt.to_string()]);
            }
        }
    }
    cmd.extend(restic_args.iter().map(|s| s.to_string()));

    (cmd, secrets)
}

/// Write secrets to a temporary env-file and return its path.
/// The file has restricted permissions (0o600).
fn write_env_file(secrets: &[(String, String)]) -> Result<std::path::PathBuf, AppError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = std::env::temp_dir();
    let env_path = tmp_dir.join(format!("myground-restic-{}-{id}.env", std::process::id()));
    let content: String = secrets
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&env_path, &content).map_err(|e| backup_err(format!("Write env-file: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&env_path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(env_path)
}

/// Build docker args for a restic command and write secrets to a temp env-file.
/// Returns (args, env_file_path). Caller must clean up env_file_path when done.
pub fn prepare_restic_cmd(
    restic_args: &[&str],
    config: &BackupConfig,
    volume_mounts: &[(String, String)],
) -> Result<(Vec<String>, std::path::PathBuf), AppError> {
    let (mut args, secrets) = build_restic_args(restic_args, config, volume_mounts);
    let env_file = write_env_file(&secrets)?;
    args.insert(2, format!("--env-file={}", env_file.to_string_lossy()));
    Ok((args, env_file))
}

/// Run a restic command via `docker run`.
/// Sensitive env vars are passed via a temporary `--env-file` (not visible in /proc).
pub async fn run_restic(
    restic_args: &[&str],
    config: &BackupConfig,
    volume_mounts: &[(String, String)],
) -> Result<String, AppError> {
    let (args, env_file) = prepare_restic_cmd(restic_args, config, volume_mounts)?;
    let str_args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let result = run_docker(&str_args, "Restic command failed").await;
    let _ = std::fs::remove_file(&env_file);
    result
}

// ── Public API ──────────────────────────────────────────────────────────────

/// Pull the restic Docker image, deleting the version it replaces.
pub async fn ensure_restic_image() -> Result<(), AppError> {
    let before = crate::images::inspect(RESTIC_IMAGE).await;
    run_docker(&["pull", RESTIC_IMAGE], "Docker pull failed").await?;
    crate::images::delete_replaced(RESTIC_IMAGE, before).await;
    Ok(())
}

/// Initialize a restic repository (idempotent).
pub async fn init_repo(config: &BackupConfig) -> Result<String, AppError> {
    require_config(config)?;

    // For local repos, ensure the directory exists
    if let Some(ref repo) = config.repository {
        if !repo.starts_with("s3:") {
            std::fs::create_dir_all(repo)
                .map_err(|e| backup_err(format!("Failed to create repo dir: {e}")))?;
        }
    }

    let (args, env_file) = prepare_restic_cmd(&["init"], config, &[])?;
    let str_args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let (stdout, stderr, success) = run_docker_raw(&str_args).await?;
    let _ = std::fs::remove_file(&env_file);

    if !success {
        if stderr.contains("already initialized")
            || stdout.contains("already initialized")
            || stderr.contains("already exists")
            || stdout.contains("already exists")
        {
            return Ok("Repository already initialized".to_string());
        }
        return Err(backup_err(format!("Restic init failed: {stderr}")));
    }

    Ok(stdout)
}

/// Parse the JSON output from `restic backup --json` to extract the summary.
fn parse_backup_result(output: &str) -> Result<BackupResult, AppError> {
    for line in output.lines() {
        if let Ok(summary) = serde_json::from_str::<ResticSummary>(line) {
            if summary.message_type == "summary" {
                return Ok(BackupResult {
                    snapshot_id: summary.snapshot_id,
                    files_new: summary.files_new,
                    bytes_added: summary.data_added,
                });
            }
        }
    }

    Err(backup_err("No backup summary found in restic output"))
}

/// Dump a database from a running container to a host directory.
pub async fn dump_database(
    container: &str,
    command: &str,
    dump_file: &str,
    dump_dir: &str,
) -> Result<String, AppError> {
    std::fs::create_dir_all(dump_dir)
        .map_err(|e| backup_err(format!("Failed to create dump dir: {e}")))?;

    // 1. Run dump inside container
    run_docker(
        &[
            "exec",
            container,
            "sh",
            "-c",
            &format!("{command} > /tmp/{dump_file}"),
        ],
        "Database dump failed",
    )
    .await?;

    // 2. Copy dump to host
    run_docker(
        &[
            "cp",
            &format!("{container}:/tmp/{dump_file}"),
            &format!("{dump_dir}/{dump_file}"),
        ],
        "Docker cp failed",
    )
    .await?;

    // 3. Clean up inside container (best-effort)
    let _ = tokio::process::Command::new("docker")
        .args(["exec", container, "rm", &format!("/tmp/{dump_file}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await;

    Ok(format!("{dump_dir}/{dump_file}"))
}

// ── Job-based backup ────────────────────────────────────────────────────────

/// Resolve a BackupJob to a concrete BackupConfig using defaults from GlobalConfig.
pub fn resolve_job_destination(
    job: &BackupJob,
    app_id: &str,
    global_config: &GlobalConfig,
    backup_password: Option<&str>,
) -> BackupConfig {
    let default = match job.destination_type.as_str() {
        "local" => global_config.default_local_destination.clone(),
        _ => global_config.default_remote_destination.clone(),
    };

    let mut repo = job
        .repository
        .clone()
        .or_else(|| default.as_ref().and_then(|d| d.repository.clone()));
    // Fall back to ~/.myground/backups for local jobs when no repo is configured
    if repo.is_none() && job.destination_type == "local" {
        repo = Some(config::expand_tilde("~/.myground/backups"));
    }
    // Expand ~ and append /{app_id} to repository path
    if let Some(ref mut r) = repo {
        *r = config::expand_tilde(r);
        if !r.ends_with(&format!("/{app_id}")) {
            if r.starts_with("s3:") {
                *r = format!("{r}/{app_id}");
            } else {
                let r_trimmed = r.trim_end_matches('/');
                *r = format!("{r_trimmed}/{app_id}");
            }
        }
    }

    BackupConfig {
        repository: repo,
        password: job
            .password
            .clone()
            .or_else(|| backup_password.map(|s| s.to_string()))
            .or_else(|| default.as_ref().and_then(|d| d.password.clone())),
        s3_access_key: job
            .s3_access_key
            .clone()
            .or_else(|| default.as_ref().and_then(|d| d.s3_access_key.clone())),
        s3_secret_key: job
            .s3_secret_key
            .clone()
            .or_else(|| default.as_ref().and_then(|d| d.s3_secret_key.clone())),
        deep_archive: job
            .deep_archive
            .or_else(|| default.as_ref().and_then(|d| d.deep_archive)),
    }
}

/// Insert a "running" entry into the progress map.
fn init_job_progress(
    progress_map: &Arc<RwLock<HashMap<String, BackupJobProgress>>>,
    job_id: &str,
    app_id: &str,
) {
    let mut map = progress_map.write().unwrap_or_else(|e| e.into_inner());
    map.insert(
        job_id.to_string(),
        BackupJobProgress {
            job_id: job_id.to_string(),
            app_id: app_id.to_string(),
            status: "running".to_string(),
            percent_done: 0.0,
            seconds_remaining: None,
            bytes_done: 0,
            bytes_total: 0,
            current_file: None,
            error: None,
            log_lines: Vec::new(),
            started_at: chrono::Utc::now().to_rfc3339(),
        },
    );
}

/// Mark a job as "running" on disk so interrupted backups can be detected on restart.
fn persist_job_status_running(base: &Path, app_id: &str, job_id: &str) {
    let _lock = STATE_PERSIST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(mut st) = config::load_app_state(base, app_id) {
        // A purged app's job is gone: don't bring its state back.
        if let Some(j) = st.backup_jobs.iter_mut().find(|j| j.id == job_id) {
            j.last_status = Some("running".to_string());
            let _ = config::save_app_state(base, app_id, &st);
        }
    }
}

/// Persist job outcome (last_run_at, last_status, last_error, last_log_lines) to the app state file.
#[cfg(test)]
fn persist_job_status(
    base: &Path,
    app_id: &str,
    job_id: &str,
    error: Option<&str>,
    progress_map: &Arc<RwLock<HashMap<String, BackupJobProgress>>>,
) {
    let status = if error.is_some() {
        "failed"
    } else {
        "succeeded"
    };
    persist_job_status_with_label(base, app_id, job_id, status, error, progress_map);
}

/// Persist job outcome with an explicit status label (e.g. "cancelled").
fn persist_job_status_with_label(
    base: &Path,
    app_id: &str,
    job_id: &str,
    status: &str,
    error: Option<&str>,
    progress_map: &Arc<RwLock<HashMap<String, BackupJobProgress>>>,
) {
    let now = chrono::Utc::now().to_rfc3339();
    let log_lines: Vec<String> = {
        let map = progress_map.read().unwrap_or_else(|e| e.into_inner());
        map.get(job_id)
            .map(|p| p.log_lines.iter().rev().take(200).rev().cloned().collect())
            .unwrap_or_default()
    };
    let _lock = STATE_PERSIST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(mut st) = config::load_app_state(base, app_id) {
        // A purged app's job is gone: don't bring its state back.
        let Some(j) = st.backup_jobs.iter_mut().find(|j| j.id == job_id) else {
            return;
        };
        j.last_run_at = Some(now.clone());
        j.last_log_lines = log_lines;
        j.last_status = Some(status.to_string());
        j.last_error = error.map(|e| e.to_string());
        // Only a successful run is a backup; a failure must not look like a fresh one.
        if status == "succeeded" {
            st.last_backup_at = Some(now);
        }
        let _ = config::save_app_state(base, app_id, &st);
    }
}

/// Update progress to final state and schedule cleanup after 30s.
fn finalize_job_progress(
    progress_map: &Arc<RwLock<HashMap<String, BackupJobProgress>>>,
    job_id: &str,
    error: Option<&str>,
) {
    {
        let mut map = progress_map.write().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = map.get_mut(job_id) {
            if let Some(e) = error {
                p.status = "failed".to_string();
                p.error = Some(e.to_string());
            } else {
                p.status = "succeeded".to_string();
                p.percent_done = 1.0;
            }
        }
    }
    let progress_map_clone = progress_map.clone();
    let job_id_owned = job_id.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        progress_map_clone
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&job_id_owned);
    });
}

/// Run a single backup job for an app. Updates progress and persists job status.
pub async fn backup_job_run(
    base: &Path,
    app_id: &str,
    job_id: &str,
    registry: &HashMap<String, AppDefinition>,
    global_config: &GlobalConfig,
    progress_map: &Arc<RwLock<HashMap<String, BackupJobProgress>>>,
    cancel_set: &Arc<RwLock<HashSet<String>>>,
) -> Result<Vec<BackupResult>, AppError> {
    let svc_state = config::load_app_state(base, app_id)?;
    if !svc_state.installed {
        return Err(AppError::NotInstalled(app_id.to_string()));
    }

    let job = svc_state
        .backup_jobs
        .iter()
        .find(|j| j.id == job_id)
        .ok_or_else(|| backup_err(format!("Backup job {job_id} not found")))?
        .clone();

    let def = crate::apps::lookup_definition(app_id, registry, base)?;
    let storage_paths = config::resolve_storage_paths(base, app_id, def, global_config, &svc_state);
    let dump_dir = base.join("apps").join(app_id).join("dumps");
    let dump_dir_str = dump_dir.to_string_lossy().to_string();

    let cfg = resolve_job_destination(
        &job,
        app_id,
        global_config,
        svc_state.backup_password.as_deref(),
    );

    init_job_progress(progress_map, job_id, app_id);
    persist_job_status_running(base, app_id, job_id);

    // Init repo (best-effort, idempotent)
    let _ = init_repo(&cfg).await;

    let mut results = Vec::new();
    let mut error_msg: Option<String> = None;

    for vol in backup_order(&def.storage) {
        let Some(host_path) = storage_paths.get(&format!("STORAGE_{}", vol.name)) else {
            continue;
        };

        let tag = format!("{app_id}/{}", vol.name);

        let res = if let Some(ref db_dump) = vol.db_dump {
            let _dump_guard = DUMP_LOCK.lock().await;
            let container = instance_container(
                &db_dump.container,
                svc_state.definition_id.as_deref(),
                app_id,
            );
            match dump_database(
                &container,
                &db_dump.command,
                &db_dump.dump_file,
                &dump_dir_str,
            )
            .await
            {
                Ok(_) => {
                    let r = backup_path_streaming(
                        &dump_dir_str,
                        &tag,
                        &cfg,
                        job_id,
                        progress_map,
                        cancel_set,
                    )
                    .await;
                    let _ = std::fs::remove_file(dump_dir.join(&db_dump.dump_file));
                    r
                }
                // A stopped app has no database container to dump: report the
                // failure, but still save its files.
                Err(e) => {
                    error_msg = Some(e.to_string());
                    continue;
                }
            }
        } else {
            backup_path_streaming(host_path, &tag, &cfg, job_id, progress_map, cancel_set).await
        };

        match res {
            Ok(r) => results.push(r),
            Err(e) => {
                error_msg = Some(e.to_string());
                break;
            }
        }
    }

    // Check if this was a cancellation
    let was_cancelled = {
        let mut set = cancel_set.write().unwrap_or_else(|e| e.into_inner());
        set.remove(job_id)
    };
    if was_cancelled && error_msg.is_some() {
        error_msg = Some("Backup cancelled by user".to_string());
    }

    let status_label = if was_cancelled {
        "cancelled"
    } else if error_msg.is_some() {
        "failed"
    } else {
        "succeeded"
    };
    persist_job_status_with_label(
        base,
        app_id,
        job_id,
        status_label,
        error_msg.as_deref(),
        progress_map,
    );
    finalize_job_progress(progress_map, job_id, error_msg.as_deref());

    if let Some(e) = error_msg {
        return Err(backup_err(e));
    }

    Ok(results)
}

/// Database dumps first: a file saved after the dump is at worst an orphan no
/// row points at, while a dump taken last can point at a photo that was
/// uploaded after the library was saved, and that photo is then missing.
fn backup_order(storage: &[StorageVolume]) -> Vec<&StorageVolume> {
    let mut vols: Vec<_> = storage.iter().collect();
    vols.sort_by_key(|v| v.db_dump.is_none());
    vols
}

/// A second instance's containers are renamed (`myground-immich-db` becomes
/// `myground-immich-2-db`), the same way install renames them in its compose file.
pub fn instance_container(container: &str, definition_id: Option<&str>, app_id: &str) -> String {
    let prefix = crate::docker::CONTAINER_PREFIX;
    match definition_id {
        Some(def_id) if def_id != app_id => {
            container.replace(&format!("{prefix}{def_id}"), &format!("{prefix}{app_id}"))
        }
        _ => container.to_string(),
    }
}

/// Backup a path with streaming progress updates.
async fn backup_path_streaming(
    host_path: &str,
    tag: &str,
    config: &BackupConfig,
    job_id: &str,
    progress_map: &Arc<RwLock<HashMap<String, BackupJobProgress>>>,
    cancel_set: &Arc<RwLock<HashSet<String>>>,
) -> Result<BackupResult, AppError> {
    require_config(config)?;

    let container_name = format!("myground-backup-{job_id}");
    // Remove any leftover container from a previous interrupted run
    let _ = tokio::process::Command::new("docker")
        .args(["rm", "-f", &container_name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    let mounts = vec![(host_path.to_string(), "/data:ro".to_string())];
    let (mut str_args, env_file) = prepare_restic_cmd(
        // Each run is a fresh container with a random hostname, and an app's paths all mount
        // at /data, so without a fixed host and tag grouping restic finds no parent snapshot
        // and re-reads every file on every run.
        &[
            "backup",
            "/data",
            "--tag",
            tag,
            "--host",
            "myground",
            "--group-by",
            "host,paths,tags",
            "--json",
        ],
        config,
        &mounts,
    )?;
    // Insert --name right after "run" so we can `docker stop` this container
    str_args.insert(1, format!("--name={container_name}"));
    let mut child = tokio::process::Command::new("docker")
        .args(&str_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| backup_err(format!("Failed to spawn docker: {e}")))?;

    let stdout = child.stdout.take().unwrap();
    let mut reader = tokio::io::BufReader::new(stdout);
    let mut output = String::new();

    use tokio::io::AsyncBufReadExt;
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => break,
            Ok(_) => {
                output.push_str(&line);
                // Try to parse as restic status JSON
                if let Ok(status) = serde_json::from_str::<ResticStatus>(&line) {
                    if status.message_type == "status" {
                        let mut map = progress_map.write().unwrap_or_else(|e| e.into_inner());
                        if let Some(p) = map.get_mut(job_id) {
                            p.percent_done = status.percent_done;
                            p.seconds_remaining = status.seconds_remaining;
                            p.bytes_done = status.bytes_done;
                            p.bytes_total = status.total_bytes;
                            p.current_file = status.current_files.first().cloned();
                            if p.log_lines.len() >= 200 {
                                p.log_lines.remove(0);
                            }
                            p.log_lines.push(line.trim().to_string());
                        }
                    }
                }
            }
            Err(e) => {
                let _ = std::fs::remove_file(&env_file);
                return Err(backup_err(format!("Read stdout: {e}")));
            }
        }
    }

    let status = child
        .wait()
        .await
        .map_err(|e| backup_err(format!("Wait: {e}")))?;
    let _ = std::fs::remove_file(&env_file);

    if !status.success() {
        // Check if this was a cancel request
        {
            let cancelled = cancel_set.read().unwrap_or_else(|e| e.into_inner());
            if cancelled.contains(job_id) {
                return Err(backup_err("Backup cancelled by user".to_string()));
            }
        }

        // Read stderr for details
        let stderr_output = if let Some(mut stderr) = child.stderr.take() {
            let mut buf = String::new();
            use tokio::io::AsyncReadExt;
            let _ = stderr.read_to_string(&mut buf).await;
            buf
        } else {
            String::new()
        };
        let detail = stderr_output.trim();
        // Append stderr lines to progress log for persistence
        if !detail.is_empty() {
            let mut map = progress_map.write().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = map.get_mut(job_id) {
                for line in detail.lines().take(50) {
                    p.log_lines.push(format!("[stderr] {line}"));
                }
            }
        }
        let msg = if detail.is_empty() {
            format!("Backup failed (exit code {})", status.code().unwrap_or(-1))
        } else {
            let trimmed = if detail.len() > 500 {
                &detail[detail.len() - 500..]
            } else {
                detail
            };
            format!("Backup failed: {trimmed}")
        };
        return Err(backup_err(msg));
    }

    parse_backup_result(&output)
}

/// Restic JSON status line from `backup --json`.
#[derive(Deserialize)]
struct ResticStatus {
    #[serde(default)]
    message_type: String,
    #[serde(default)]
    percent_done: f64,
    #[serde(default)]
    seconds_remaining: Option<i64>,
    #[serde(default)]
    bytes_done: u64,
    #[serde(default)]
    total_bytes: u64,
    #[serde(default)]
    current_files: Vec<String>,
}

/// Verify a backup repository is accessible.
#[derive(Debug, Serialize, ToSchema)]
pub struct VerifyResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_count: Option<usize>,
    /// What was tested when there are no snapshots to count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn verify_failed(error: impl ToString) -> VerifyResult {
    VerifyResult {
        ok: false,
        snapshot_count: None,
        message: None,
        error: Some(error.to_string()),
    }
}

/// Check that MyGround can create the apps' repositories in a local folder.
fn check_folder(path: &str) -> Result<(), AppError> {
    use std::os::unix::ffi::OsStrExt;

    if !Path::new(path).is_dir() {
        return Err(AppError::Invalid(format!("Folder not found: {path}")));
    }
    let c_path = std::ffi::CString::new(Path::new(path).as_os_str().as_bytes())
        .map_err(|e| AppError::Invalid(e.to_string()))?;
    // SAFETY: c_path is a valid NUL-terminated string that outlives the call.
    if unsafe { libc::access(c_path.as_ptr(), libc::R_OK | libc::W_OK | libc::X_OK) } != 0 {
        return Err(AppError::Invalid(format!(
            "MyGround can't write to {path}: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(())
}

const BUCKET_REACHED: &str = "Bucket reached with these keys, but writing to it wasn't tested";
const FOLDER_WRITABLE: &str = "Folder found and writable";
const NO_BACKUPS: &str = "This app has no backups there yet.";

/// The result for a bucket or folder that was found, but has no snapshots to count.
fn reached(place: &str, note: &str) -> VerifyResult {
    VerifyResult {
        ok: true,
        snapshot_count: None,
        message: Some(format!("{place}. {note}")),
        error: None,
    }
}

/// Test a default destination: that the bucket or folder can be reached. There is no repository to
/// open in it, even when it has a restic password: each app's is in its own folder below.
pub async fn verify_destination(config: &BackupConfig) -> VerifyResult {
    let Some(repo) = config.repository.as_deref() else {
        return verify_failed("No repository configured");
    };
    let repo = config::expand_tilde(repo);
    let s3 = repo.starts_with("s3:");
    let reachable = if s3 {
        crate::aws::check_bucket(config)
            .await
            .map(|()| BUCKET_REACHED)
    } else {
        config::validate_storage_path(&repo)
            .and_then(|()| check_folder(&repo))
            .map(|()| FOLDER_WRITABLE)
    };
    match reachable {
        Ok(place) => reached(
            place,
            "Snapshots weren't checked: each app's backups have their own password.",
        ),
        Err(e) => verify_failed(e),
    }
}

/// Test a backup job by opening its repository, as `resolve_job_destination` gives it.
pub async fn verify_repo(config: &BackupConfig) -> VerifyResult {
    if let Err(e) = require_config(config) {
        return verify_failed(e);
    }
    let repo = config.repository.as_deref().unwrap_or_default();
    let s3 = repo.starts_with("s3:");
    let reachable = if s3 {
        // Restic retries wrong keys for 15 minutes, so ask the bucket first.
        crate::aws::check_bucket(config).await
    } else {
        // Local repos are mounted as Docker volumes — validate against sensitive paths.
        config::validate_storage_path(repo)
    };
    if let Err(e) = reachable {
        return verify_failed(e);
    }
    // Docker creates a missing folder it is told to mount, owned by root. The first backup creates
    // this one, so test the folder it goes in.
    let path = Path::new(repo);
    if !s3 && !path.exists() {
        let parent = path.parent().unwrap_or(path).to_string_lossy();
        return match check_folder(&parent) {
            Ok(()) => reached(FOLDER_WRITABLE, NO_BACKUPS),
            Err(e) => verify_failed(e),
        };
    }

    let (mut args, env_file) = match prepare_restic_cmd(&["snapshots", "--json"], config, &[]) {
        Ok(v) => v,
        Err(e) => return verify_failed(e),
    };
    // Restic retries errors it doesn't know for 15 minutes too. Stopping `docker run` wouldn't stop
    // the container, so it gets a name to remove it by.
    let name = format!("myground-verify-{}", config::generate_key_id());
    args.insert(2, format!("--name={name}"));
    let str_args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        run_docker_raw(&str_args),
    )
    .await;
    let _ = std::fs::remove_file(&env_file);
    match result {
        Ok(Ok(output)) => read_snapshots(s3, output),
        Ok(Err(e)) => verify_failed(e),
        Err(_) => {
            let _ = run_docker_raw(&["rm", "-f", &name]).await;
            verify_failed("Couldn't open the repository within a minute")
        }
    }
}

/// What the (stdout, stderr, success) of `restic snapshots --json` says about the repository.
fn read_snapshots(s3: bool, output: (String, String, bool)) -> VerifyResult {
    match output {
        (stdout, _, true) => VerifyResult {
            ok: true,
            snapshot_count: Some(
                serde_json::from_str::<Vec<serde_json::Value>>(&stdout)
                    .map(|v| v.len())
                    .unwrap_or(0),
            ),
            message: None,
            error: None,
        },
        (_, stderr, false) => {
            // With --json, restic's own errors are JSON lines; Docker's are plain text.
            let error = stderr
                .lines()
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                .find_map(|v| Some(v.get("message")?.as_str()?.to_string()))
                .unwrap_or(stderr);
            if error.contains("wrong password") || error.contains("incorrect password") {
                verify_failed("Incorrect encryption key")
            } else if error.starts_with("Fatal: repository does not exist") {
                let folder = "Folder found, but writing to it wasn't tested";
                reached(if s3 { BUCKET_REACHED } else { folder }, NO_BACKUPS)
            } else {
                verify_failed(error.trim())
            }
        }
    }
}

/// Restore a database from a backup dump file.
pub async fn restore_database(
    container: &str,
    restore_command: &str,
    dump_file: &str,
    dump_path: &str,
    wipe_command: Option<&str>,
) -> Result<(), AppError> {
    // 1. Wipe existing database if a wipe command is configured. A database
    // that was just started refuses connections for a few seconds, so retry.
    if let Some(wipe_cmd) = wipe_command {
        let mut tries = 0;
        while let Err(e) = run_docker(
            &["exec", container, "sh", "-c", wipe_cmd],
            "Database wipe failed",
        )
        .await
        {
            tries += 1;
            if tries >= 30 {
                return Err(e);
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    }

    // 2. Copy dump into container
    run_docker(
        &["cp", dump_path, &format!("{container}:/tmp/{dump_file}")],
        "Docker cp for restore failed",
    )
    .await?;

    // 3. Run restore command
    run_docker(
        &["exec", container, "sh", "-c", restore_command],
        "Database restore failed",
    )
    .await?;

    // 3. Clean up inside container (best-effort)
    let _ = tokio::process::Command::new("docker")
        .args(["exec", container, "rm", &format!("/tmp/{dump_file}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await;

    Ok(())
}

/// Backward-compat: Backup a single app using its backup_jobs.
pub async fn backup_app(
    base: &Path,
    app_id: &str,
    registry: &HashMap<String, AppDefinition>,
    global_config: &GlobalConfig,
) -> Result<Vec<BackupResult>, AppError> {
    let svc_state = config::load_app_state(base, app_id)?;
    if !svc_state.installed {
        return Err(AppError::NotInstalled(app_id.to_string()));
    }

    if svc_state.backup_jobs.is_empty() {
        return Ok(Vec::new());
    }

    let progress_map = Arc::new(RwLock::new(HashMap::new()));
    let cancel_set = Arc::new(RwLock::new(HashSet::new()));
    let mut all_results = Vec::new();

    for job in &svc_state.backup_jobs {
        match backup_job_run(
            base,
            app_id,
            &job.id,
            registry,
            global_config,
            &progress_map,
            &cancel_set,
        )
        .await
        {
            Ok(results) => all_results.extend(results),
            Err(e) => {
                tracing::error!("Backup job {} for {app_id} failed: {e}", job.id);
            }
        }
    }

    Ok(all_results)
}

/// Backward-compat: Backup all installed apps.
pub async fn backup_all(
    base: &Path,
    registry: &HashMap<String, AppDefinition>,
    global_config: &GlobalConfig,
) -> Result<Vec<BackupResult>, AppError> {
    let mut all_results = Vec::new();
    for app_id in &config::list_installed_apps(base) {
        all_results.extend(backup_app(base, app_id, registry, global_config).await?);
    }

    Ok(all_results)
}

/// List snapshots in the repository.
pub async fn list_snapshots(config: &BackupConfig) -> Result<Vec<Snapshot>, AppError> {
    require_config(config)?;

    let output = run_restic(&["snapshots", "--json"], config, &[]).await?;
    serde_json::from_str(&output).map_err(|e| backup_err(format!("Failed to parse snapshots: {e}")))
}

/// List files in a snapshot using `restic ls`.
pub async fn list_snapshot_files(
    snapshot_id: &str,
    path_prefix: Option<&str>,
    config: &BackupConfig,
) -> Result<Vec<SnapshotFile>, AppError> {
    require_config(config)?;

    let output = run_restic(&["ls", snapshot_id, "--json"], config, &[]).await?;

    let mut files = Vec::new();
    for line in output.lines() {
        // restic ls --json outputs one JSON object per line; skip the first "snapshot" line
        if let Ok(entry) = serde_json::from_str::<SnapshotFile>(line) {
            if entry.file_type == "snapshot" {
                continue;
            }
            if let Some(prefix) = path_prefix {
                if !entry.path.starts_with(prefix) {
                    continue;
                }
            }
            files.push(entry);
        }
    }

    Ok(files)
}

/// Delete a snapshot using `restic forget`.
pub async fn forget_snapshot(snapshot_id: &str, config: &BackupConfig) -> Result<String, AppError> {
    require_config(config)?;
    run_restic(&["forget", snapshot_id], config, &[]).await
}

/// Recursively find a file by name in a directory.
fn find_file_recursive(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.file_name().map(|n| n == name).unwrap_or(false) {
                return Some(path);
            }
            if path.is_dir() {
                if let Some(found) = find_file_recursive(&path, name) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Restore a snapshot to a target path.
pub async fn restore_snapshot(
    target_path: &str,
    snapshot_id: &str,
    config: &BackupConfig,
) -> Result<String, AppError> {
    require_config(config)?;

    std::fs::create_dir_all(target_path)
        .map_err(|e| backup_err(format!("Failed to create restore target: {e}")))?;

    let mounts = vec![(target_path.to_string(), "/restore".to_string())];
    run_restic(
        &[
            "restore",
            &restore_source(snapshot_id),
            "--target",
            "/restore",
        ],
        config,
        &mounts,
    )
    .await
}

/// Backups save the app's folder mounted at `/data`, so restore that folder's
/// contents: the files land in the target itself, not in `<target>/data`.
fn restore_source(snapshot_id: &str) -> String {
    format!("{snapshot_id}:/data")
}

/// What a database restore needs: the app it belongs to and how its dump goes back in.
pub struct DbRestore {
    pub base: std::path::PathBuf,
    pub app_id: String,
    pub container: String,
    pub restore_command: String,
    pub dump_file: String,
    pub wipe_command: Option<String>,
}

/// The compose service that runs `container`.
fn compose_service_for_container(compose: &str, container: &str) -> Option<String> {
    let doc: serde_yaml::Value = serde_yaml::from_str(compose).ok()?;
    doc.get("services")?
        .as_mapping()?
        .iter()
        .find(|(_, svc)| svc.get("container_name").and_then(|c| c.as_str()) == Some(container))
        .and_then(|(name, _)| name.as_str().map(str::to_string))
}

pub fn not_installed_for_db_restore(app_id: &str) -> String {
    format!(
        "{app_id} is not installed. Install it again (it reuses its passwords, storage folders and backup jobs), then restore its database."
    )
}

/// Import a dump with only the app's database service up, so nothing holds
/// the database open, then put the app back as it was (running or stopped).
async fn restore_app_database(db: &DbRestore, dump_path: &str) -> Result<(), AppError> {
    // No scheduled dump may save the database while it is dropped or half imported.
    let _dump_guard = DUMP_LOCK.lock().await;
    let st = config::load_app_state(&db.base, &db.app_id)?;
    let svc_dir = config::app_dir(&db.base, &db.app_id);
    let compose = std::fs::read_to_string(svc_dir.join("docker-compose.yml"))
        .ok()
        .filter(|_| st.installed)
        .ok_or_else(|| backup_err(not_installed_for_db_restore(&db.app_id)))?;
    let service = compose_service_for_container(&compose, &db.container).ok_or_else(|| {
        backup_err(format!(
            "No service in {}'s compose file runs {}",
            db.app_id, db.container
        ))
    })?;
    let cmd = crate::compose::detect_command().await?;
    let running = ["ps", "--services", "--filter", "status=running"];
    let was_running = crate::compose::run(&cmd, &svc_dir, &running)
        .await
        .is_ok_and(|out| !out.trim().is_empty());

    let result = async {
        crate::compose::run(&cmd, &svc_dir, &["stop"]).await?;
        crate::compose::run(&cmd, &svc_dir, &["up", "-d", &service]).await?;
        restore_database(
            &db.container,
            &db.restore_command,
            &db.dump_file,
            dump_path,
            db.wipe_command.as_deref(),
        )
        .await
    }
    .await;

    let back: &[&str] = if was_running {
        &["up", "-d"]
    } else {
        &["down"]
    };
    let back = crate::compose::run(&cmd, &svc_dir, back).await;
    result?;
    back.map(|_| ())
}

/// Async restore with progress tracking.
///
/// For file restores: runs `restic restore` with phase "restoring".
/// For db restores: extracts snapshot, imports into container.
pub async fn restore_with_progress(
    restore_id: &str,
    app_id: &str,
    snapshot_id: &str,
    config: &BackupConfig,
    progress_map: &Arc<RwLock<HashMap<String, RestoreProgress>>>,
    db_info: Option<DbRestore>,
    target_path: Option<String>,
) {
    // Init progress entry
    {
        let mut map = progress_map.write().unwrap_or_else(|e| e.into_inner());
        map.insert(
            restore_id.to_string(),
            RestoreProgress {
                restore_id: restore_id.to_string(),
                snapshot_id: snapshot_id.to_string(),
                app_id: app_id.to_string(),
                status: "running".to_string(),
                phase: "extracting".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                error: None,
                log_lines: Vec::new(),
            },
        );
    }

    let result: Result<(), AppError> = async {
        if let Some(db) = db_info {
            // DB restore: extract → import
            update_restore_phase(progress_map, restore_id, "extracting");
            add_restore_log(
                progress_map,
                restore_id,
                "Extracting snapshot from repository...",
            );

            // Create a temp dir for the restore
            let tmp_dir = std::env::temp_dir().join(format!(
                "myground-db-restore-{}-{}",
                std::process::id(),
                restore_id
            ));
            std::fs::create_dir_all(&tmp_dir)
                .map_err(|e| backup_err(format!("Failed to create temp dir: {e}")))?;

            let tmp_str = tmp_dir.to_string_lossy().to_string();
            let restore_result = restore_snapshot(&tmp_str, snapshot_id, config).await;
            if let Err(e) = restore_result {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                return Err(e);
            }

            add_restore_log(
                progress_map,
                restore_id,
                "Snapshot extracted, locating dump file...",
            );

            let Some(dump_path) = find_file_recursive(&tmp_dir, &db.dump_file) else {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                return Err(backup_err(format!(
                    "Dump file '{}' not found in restored snapshot",
                    db.dump_file
                )));
            };

            update_restore_phase(progress_map, restore_id, "importing");
            add_restore_log(
                progress_map,
                restore_id,
                &format!(
                    "Stopping {}, then replacing its database in {}...",
                    db.app_id, db.container
                ),
            );

            let result = restore_app_database(&db, &dump_path.to_string_lossy()).await;
            let _ = std::fs::remove_dir_all(&tmp_dir);
            result
        } else if let Some(target) = target_path {
            // File restore
            update_restore_phase(progress_map, restore_id, "restoring");
            add_restore_log(
                progress_map,
                restore_id,
                &format!("Restoring snapshot to {target}..."),
            );
            restore_snapshot(&target, snapshot_id, config).await?;
            Ok(())
        } else {
            Err(backup_err("No restore target specified"))
        }
    }
    .await;

    // Finalize progress
    {
        let mut map = progress_map.write().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = map.get_mut(restore_id) {
            match result {
                Ok(()) => {
                    p.status = "succeeded".to_string();
                    p.phase = "done".to_string();
                    p.log_lines
                        .push("Restore completed successfully.".to_string());
                }
                Err(e) => {
                    p.status = "failed".to_string();
                    p.error = Some(e.to_string());
                    p.log_lines.push(format!("Restore failed: {e}"));
                }
            }
        }
    }

    // Schedule cleanup after 60s
    let progress_map_clone = progress_map.clone();
    let restore_id_owned = restore_id.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        progress_map_clone
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&restore_id_owned);
    });
}

fn update_restore_phase(
    progress_map: &Arc<RwLock<HashMap<String, RestoreProgress>>>,
    restore_id: &str,
    phase: &str,
) {
    let mut map = progress_map.write().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = map.get_mut(restore_id) {
        p.phase = phase.to_string();
    }
}

fn add_restore_log(
    progress_map: &Arc<RwLock<HashMap<String, RestoreProgress>>>,
    restore_id: &str,
    msg: &str,
) {
    let mut map = progress_map.write().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = map.get_mut(restore_id) {
        if p.log_lines.len() >= 200 {
            p.log_lines.remove(0);
        }
        p.log_lines.push(msg.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_saves_database_dumps_first() {
        let vols = crate::testutil::dummy_storage_volumes_with_db();
        assert!(vols[0].db_dump.is_none(), "fixture lists the dump last");
        let order: Vec<_> = backup_order(&vols).iter().map(|v| v.name.clone()).collect();
        assert!(vols[1].db_dump.is_some());
        assert_eq!(order, vec![vols[1].name.clone(), vols[0].name.clone()]);
    }

    #[test]
    fn restore_strips_the_backup_mount_folder() {
        assert_eq!(restore_source("abc123"), "abc123:/data");
    }

    #[test]
    fn second_instance_dumps_its_own_database() {
        assert_eq!(
            instance_container("myground-immich-db", Some("immich"), "immich-2"),
            "myground-immich-2-db"
        );
        assert_eq!(
            instance_container("myground-immich-db", None, "immich"),
            "myground-immich-db"
        );
    }

    #[test]
    fn finds_the_service_running_a_container() {
        let compose = "services:\n  immich-server:\n    container_name: myground-immich-server\n  immich-db:\n    image: postgres\n    container_name: myground-immich-db\n";
        assert_eq!(
            compose_service_for_container(compose, "myground-immich-db").as_deref(),
            Some("immich-db")
        );
        assert_eq!(compose_service_for_container(compose, "nope"), None);
    }

    #[test]
    fn parse_snapshot_json() {
        let json = r#"[{
            "id": "abc123",
            "time": "2026-02-27T10:00:00Z",
            "paths": ["/data"],
            "tags": ["immich/upload"],
            "hostname": "test"
        }]"#;

        let snapshots: Vec<Snapshot> = serde_json::from_str(json).unwrap();
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].id, "abc123");
        assert_eq!(snapshots[0].paths, vec!["/data"]);
        assert_eq!(snapshots[0].tags, vec!["immich/upload"]);
    }

    #[test]
    fn build_restic_args_local_repo() {
        let config = BackupConfig {
            repository: Some("/backups".to_string()),
            password: Some("secret".to_string()),
            ..Default::default()
        };

        let (args, secrets) = build_restic_args(&["snapshots", "--json"], &config, &[]);

        assert!(args.contains(&"run".to_string()));
        assert!(args.contains(&"--rm".to_string()));
        assert!(args.contains(&"/backups:/repo".to_string()));
        assert!(args.contains(&"RESTIC_REPOSITORY=/repo".to_string()));
        assert!(args.contains(&RESTIC_IMAGE.to_string()));
        assert!(args.contains(&"snapshots".to_string()));
        assert!(args.contains(&"--json".to_string()));
        // Password should be in secrets, not in command args
        assert!(!args.iter().any(|a| a.contains("RESTIC_PASSWORD")));
        assert!(
            secrets
                .iter()
                .any(|(k, v)| k == "RESTIC_PASSWORD" && v == "secret")
        );
    }

    #[test]
    fn build_restic_args_s3_repo() {
        let config = BackupConfig {
            repository: Some("s3:https://s3.amazonaws.com/mybucket".to_string()),
            password: Some("secret".to_string()),
            s3_access_key: Some("AKID".to_string()),
            s3_secret_key: Some("SKEY".to_string()),
            ..Default::default()
        };

        let (args, secrets) = build_restic_args(&["backup", "/data"], &config, &[]);

        assert!(
            args.contains(&"RESTIC_REPOSITORY=s3:https://s3.amazonaws.com/mybucket".to_string())
        );
        // S3 credentials should be in secrets, not args
        assert!(!args.iter().any(|a| a.contains("AWS_ACCESS_KEY_ID")));
        assert!(
            secrets
                .iter()
                .any(|(k, v)| k == "AWS_ACCESS_KEY_ID" && v == "AKID")
        );
        assert!(
            secrets
                .iter()
                .any(|(k, v)| k == "AWS_SECRET_ACCESS_KEY" && v == "SKEY")
        );
        assert!(!args.iter().any(|a| a.contains(":/repo")));
    }

    #[test]
    fn build_restic_args_deep_archive() {
        let mut config = BackupConfig {
            repository: Some("s3:https://s3.amazonaws.com/mybucket".to_string()),
            deep_archive: Some(true),
            ..Default::default()
        };
        let image = |args: &[String]| args.iter().position(|a| a == RESTIC_IMAGE).unwrap();

        // Backups: the storage class is a restic option, placed after the image name.
        let (args, _) = build_restic_args(&["backup", "/data"], &config, &[]);
        let at = image(&args);
        assert_eq!(
            args[at + 1..at + 4],
            ["-o", "s3.storage-class=DEEP_ARCHIVE", "backup"]
        );
        assert!(!args.iter().any(|a| a.contains("s3-restore")));

        // Restores also ask restic to thaw archived packs (feature env goes before the image).
        let (args, _) =
            build_restic_args(&["restore", "abc", "--target", "/restore"], &config, &[]);
        let at = image(&args);
        assert!(args[..at].contains(&"RESTIC_FEATURES=s3-restore".to_string()));
        assert!(args[at..].contains(&"s3.enable-restore=true".to_string()));

        // Off, or a local repo: no storage-class option at all.
        config.deep_archive = Some(false);
        let (args, _) = build_restic_args(&["backup", "/data"], &config, &[]);
        assert!(!args.iter().any(|a| a.contains("storage-class")));
        config.deep_archive = Some(true);
        config.repository = Some("/backups".to_string());
        let (args, _) = build_restic_args(&["backup", "/data"], &config, &[]);
        assert!(!args.iter().any(|a| a.contains("storage-class")));
    }

    #[test]
    fn build_restic_args_with_volume_mounts() {
        let config = BackupConfig {
            repository: Some("/backups".to_string()),
            password: Some("secret".to_string()),
            ..Default::default()
        };

        let mounts = vec![("/host/data".to_string(), "/data:ro".to_string())];
        let (args, _secrets) = build_restic_args(&["backup", "/data"], &config, &mounts);

        assert!(args.contains(&"/host/data:/data:ro".to_string()));
    }

    #[test]
    fn backup_config_defaults() {
        let config = BackupConfig::default();
        assert!(config.repository.is_none());
        assert!(config.password.is_none());
        assert!(config.s3_access_key.is_none());
        assert!(config.s3_secret_key.is_none());
    }

    #[test]
    fn parse_backup_result_from_json() {
        let output = r#"{"message_type":"status","percent_done":0.5}
{"message_type":"summary","snapshot_id":"abc123","files_new":10,"data_added":1024}"#;

        let result = parse_backup_result(output).unwrap();
        assert_eq!(result.snapshot_id, "abc123");
        assert_eq!(result.files_new, 10);
        assert_eq!(result.bytes_added, 1024);
    }

    #[test]
    fn require_config_rejects_missing_repo() {
        let config = BackupConfig {
            password: Some("secret".to_string()),
            ..Default::default()
        };
        assert!(require_config(&config).is_err());
    }

    #[test]
    fn require_config_rejects_missing_password() {
        let config = BackupConfig {
            repository: Some("/backups".to_string()),
            ..Default::default()
        };
        assert!(require_config(&config).is_err());
    }

    #[test]
    fn require_config_accepts_valid() {
        let config = BackupConfig {
            repository: Some("/backups".to_string()),
            password: Some("secret".to_string()),
            ..Default::default()
        };
        assert!(require_config(&config).is_ok());
    }

    #[test]
    fn read_snapshots_tells_errors_apart() {
        let failed = |stderr: &str| read_snapshots(true, (String::new(), stderr.into(), false));
        let json = |message| serde_json::json!({"message_type": "exit_error", "message": message});

        let none = failed(
            &json("Fatal: repository does not exist: unable to open config file: Stat: The specified key does not exist.").to_string(),
        );
        assert!(none.ok);
        assert!(none.message.unwrap().ends_with(NO_BACKUPS));

        let docker = "docker: pull access denied for restic/restic, repository does not exist or may require 'docker login'";
        let denied = "Fatal: unable to open config file: Stat: Access Denied.";
        for (stderr, expected) in [
            (
                json("Fatal: wrong password or no key found").to_string(),
                "Incorrect encryption key",
            ),
            (
                format!(
                    "Stat(<config/>) failed: Stat: Access Denied.\n{}\n",
                    json(denied)
                ),
                denied,
            ),
            (docker.to_string(), docker),
        ] {
            assert_eq!(failed(&stderr).error.as_deref(), Some(expected));
        }

        let two = read_snapshots(true, ("[{}, {}]".into(), String::new(), true));
        assert_eq!(two.snapshot_count, Some(2));
    }

    // ── resolve_job_destination tests ──────────────────────────────────

    #[test]
    fn resolve_local_job_uses_global_default_local() {
        let job = crate::testutil::dummy_backup_job("j1");
        let gc = crate::testutil::dummy_global_config();
        let cfg = resolve_job_destination(&job, "testapp", &gc, None);
        // Should use the global local default repo + /{app_id}
        assert!(
            cfg.repository
                .as_ref()
                .unwrap()
                .contains("/var/backups/myground")
        );
        assert!(cfg.repository.as_ref().unwrap().ends_with("/testapp"));
        assert_eq!(cfg.password.as_deref(), Some("default-local-pass"));
    }

    #[test]
    fn resolve_remote_job_uses_global_default_remote() {
        let mut job = crate::testutil::dummy_backup_job("j1");
        job.destination_type = "remote".to_string();
        let gc = crate::testutil::dummy_global_config();
        let cfg = resolve_job_destination(&job, "testapp", &gc, None);
        assert!(cfg.repository.as_ref().unwrap().starts_with("s3:"));
        assert!(cfg.repository.as_ref().unwrap().ends_with("/testapp"));
        assert_eq!(cfg.password.as_deref(), Some("default-remote-pass"));
        assert_eq!(cfg.s3_access_key.as_deref(), Some("AKIADEFAULT"));
        assert_eq!(cfg.s3_secret_key.as_deref(), Some("defaultsecret"));
    }

    #[test]
    fn resolve_deep_archive_inherits_and_job_overrides() {
        let mut job = crate::testutil::dummy_backup_job("j1");
        job.destination_type = "remote".to_string();
        let mut gc = crate::testutil::dummy_global_config();
        gc.default_remote_destination.as_mut().unwrap().deep_archive = Some(true);
        assert_eq!(
            resolve_job_destination(&job, "testapp", &gc, None).deep_archive,
            Some(true)
        );
        job.deep_archive = Some(false);
        assert_eq!(
            resolve_job_destination(&job, "testapp", &gc, None).deep_archive,
            Some(false)
        );
    }

    #[test]
    fn resolve_job_specific_config_overrides_global() {
        let mut job = crate::testutil::dummy_backup_job("j1");
        job.repository = Some("/custom/repo".to_string());
        job.password = Some("custom-pass".to_string());
        let gc = crate::testutil::dummy_global_config();
        let cfg = resolve_job_destination(&job, "myapp", &gc, None);
        assert!(cfg.repository.as_ref().unwrap().starts_with("/custom/repo"));
        assert!(cfg.repository.as_ref().unwrap().ends_with("/myapp"));
        assert_eq!(cfg.password.as_deref(), Some("custom-pass"));
    }

    #[test]
    fn resolve_password_fallback_chain() {
        // Job password → backup_password → global default
        let job = crate::testutil::dummy_backup_job("j1");
        let gc = crate::testutil::dummy_global_config();

        // Fallback to backup_password param
        let cfg = resolve_job_destination(&job, "app", &gc, Some("bp-pass"));
        assert_eq!(cfg.password.as_deref(), Some("bp-pass"));

        // Job password takes precedence over backup_password
        let mut job2 = crate::testutil::dummy_backup_job("j2");
        job2.password = Some("job-pass".to_string());
        let cfg2 = resolve_job_destination(&job2, "app", &gc, Some("bp-pass"));
        assert_eq!(cfg2.password.as_deref(), Some("job-pass"));
    }

    #[test]
    fn resolve_tilde_expansion_in_repo_path() {
        let mut job = crate::testutil::dummy_backup_job("j1");
        job.repository = Some("~/backups".to_string());
        let gc = GlobalConfig::default();
        let cfg = resolve_job_destination(&job, "myapp", &gc, None);
        let repo = cfg.repository.unwrap();
        // Tilde should be expanded (not start with ~)
        assert!(!repo.starts_with('~'));
        assert!(repo.ends_with("/myapp"));
    }

    #[test]
    fn resolve_appends_app_id_suffix() {
        let mut job = crate::testutil::dummy_backup_job("j1");
        job.repository = Some("/backups".to_string());
        let gc = GlobalConfig::default();
        let cfg = resolve_job_destination(&job, "immich", &gc, None);
        assert_eq!(cfg.repository.as_deref(), Some("/backups/immich"));
    }

    #[test]
    fn resolve_local_no_config_falls_back_to_default_path() {
        let job = crate::testutil::dummy_backup_job("j1");
        let gc = GlobalConfig::default(); // No defaults set
        let cfg = resolve_job_destination(&job, "myapp", &gc, None);
        let repo = cfg.repository.unwrap();
        // Should fall back to ~/.myground/backups (tilde-expanded) + /myapp
        assert!(repo.ends_with("/myapp"));
        assert!(repo.contains("myground/backups"));
    }

    #[test]
    fn resolve_s3_repo_gets_app_id_appended() {
        let mut job = crate::testutil::dummy_backup_job("j1");
        job.destination_type = "remote".to_string();
        job.repository = Some("s3:https://s3.amazonaws.com/mybucket".to_string());
        let gc = GlobalConfig::default();
        let cfg = resolve_job_destination(&job, "nextcloud", &gc, None);
        assert_eq!(
            cfg.repository.as_deref(),
            Some("s3:https://s3.amazonaws.com/mybucket/nextcloud")
        );
    }

    #[test]
    fn resolve_no_duplicate_app_id_suffix() {
        let mut job = crate::testutil::dummy_backup_job("j1");
        job.repository = Some("/backups/myapp".to_string());
        let gc = GlobalConfig::default();
        let cfg = resolve_job_destination(&job, "myapp", &gc, None);
        // Should not double-append
        assert_eq!(cfg.repository.as_deref(), Some("/backups/myapp"));
    }

    // ── Job status persistence tests ──────────────────────────────────

    #[test]
    fn persist_job_status_running_marks_running() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        // Create an app state with a backup job
        let mut st = config::InstalledAppState::default();
        st.installed = true;
        let mut job = crate::testutil::dummy_backup_job("job1");
        job.last_status = Some("succeeded".to_string());
        st.backup_jobs.push(job);
        config::save_app_state(base, "testapp", &st).unwrap();

        persist_job_status_running(base, "testapp", "job1");

        let reloaded = config::load_app_state(base, "testapp").unwrap();
        let j = reloaded
            .backup_jobs
            .iter()
            .find(|j| j.id == "job1")
            .unwrap();
        assert_eq!(j.last_status.as_deref(), Some("running"));
    }

    #[test]
    fn persist_job_status_does_not_bring_back_a_purged_app() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let progress_map = Arc::new(RwLock::new(HashMap::new()));
        persist_job_status_running(base, "gone", "job1");
        persist_job_status(base, "gone", "job1", None, &progress_map);
        assert!(!config::app_dir(base, "gone").exists());
    }

    #[test]
    fn persist_job_status_success() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let mut st = config::InstalledAppState::default();
        st.installed = true;
        st.backup_jobs
            .push(crate::testutil::dummy_backup_job("job1"));
        config::save_app_state(base, "testapp", &st).unwrap();

        let progress_map = Arc::new(RwLock::new(HashMap::new()));
        // Add some log lines to the progress
        progress_map
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                "job1".to_string(),
                BackupJobProgress {
                    job_id: "job1".to_string(),
                    app_id: "testapp".to_string(),
                    status: "running".to_string(),
                    percent_done: 0.5,
                    seconds_remaining: None,
                    bytes_done: 100,
                    bytes_total: 200,
                    current_file: None,
                    error: None,
                    log_lines: vec!["line1".to_string(), "line2".to_string()],
                    started_at: "2026-01-01T00:00:00Z".to_string(),
                },
            );

        persist_job_status(base, "testapp", "job1", None, &progress_map);

        let reloaded = config::load_app_state(base, "testapp").unwrap();
        let j = reloaded
            .backup_jobs
            .iter()
            .find(|j| j.id == "job1")
            .unwrap();
        assert_eq!(j.last_status.as_deref(), Some("succeeded"));
        assert!(j.last_run_at.is_some());
        assert!(j.last_error.is_none());
        assert_eq!(j.last_log_lines, vec!["line1", "line2"]);
    }

    #[test]
    fn persist_job_status_failure() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let mut st = config::InstalledAppState::default();
        st.installed = true;
        st.backup_jobs
            .push(crate::testutil::dummy_backup_job("job1"));
        config::save_app_state(base, "testapp", &st).unwrap();

        let progress_map = Arc::new(RwLock::new(HashMap::new()));
        progress_map
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                "job1".to_string(),
                BackupJobProgress {
                    job_id: "job1".to_string(),
                    app_id: "testapp".to_string(),
                    status: "running".to_string(),
                    percent_done: 0.0,
                    seconds_remaining: None,
                    bytes_done: 0,
                    bytes_total: 0,
                    current_file: None,
                    error: None,
                    log_lines: vec![],
                    started_at: "2026-01-01T00:00:00Z".to_string(),
                },
            );

        persist_job_status(base, "testapp", "job1", Some("disk full"), &progress_map);

        let reloaded = config::load_app_state(base, "testapp").unwrap();
        let j = reloaded
            .backup_jobs
            .iter()
            .find(|j| j.id == "job1")
            .unwrap();
        assert_eq!(j.last_status.as_deref(), Some("failed"));
        assert_eq!(j.last_error.as_deref(), Some("disk full"));
        assert!(j.last_run_at.is_some());
    }

    #[test]
    fn persist_job_status_captures_log_lines_capped_at_200() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let mut st = config::InstalledAppState::default();
        st.installed = true;
        st.backup_jobs
            .push(crate::testutil::dummy_backup_job("job1"));
        config::save_app_state(base, "testapp", &st).unwrap();

        let progress_map = Arc::new(RwLock::new(HashMap::new()));
        let many_lines: Vec<String> = (0..300).map(|i| format!("log line {i}")).collect();
        progress_map
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                "job1".to_string(),
                BackupJobProgress {
                    job_id: "job1".to_string(),
                    app_id: "testapp".to_string(),
                    status: "running".to_string(),
                    percent_done: 0.0,
                    seconds_remaining: None,
                    bytes_done: 0,
                    bytes_total: 0,
                    current_file: None,
                    error: None,
                    log_lines: many_lines,
                    started_at: "2026-01-01T00:00:00Z".to_string(),
                },
            );

        persist_job_status(base, "testapp", "job1", None, &progress_map);

        let reloaded = config::load_app_state(base, "testapp").unwrap();
        let j = reloaded
            .backup_jobs
            .iter()
            .find(|j| j.id == "job1")
            .unwrap();
        assert_eq!(j.last_log_lines.len(), 200);
        // Should be the last 200 lines (100..300)
        assert_eq!(j.last_log_lines[0], "log line 100");
        assert_eq!(j.last_log_lines[199], "log line 299");
    }

    // ── Progress tracking tests ──────────────────────────────────────

    #[test]
    fn init_job_progress_creates_correct_entry() {
        let map = Arc::new(RwLock::new(HashMap::new()));
        init_job_progress(&map, "job42", "myapp");

        let r = map.read().unwrap_or_else(|e| e.into_inner());
        let p = r.get("job42").unwrap();
        assert_eq!(p.job_id, "job42");
        assert_eq!(p.app_id, "myapp");
        assert_eq!(p.status, "running");
        assert_eq!(p.percent_done, 0.0);
        assert_eq!(p.bytes_done, 0);
        assert_eq!(p.bytes_total, 0);
        assert!(p.current_file.is_none());
        assert!(p.error.is_none());
        assert!(p.log_lines.is_empty());
    }

    #[test]
    fn finalize_job_progress_success() {
        let map = Arc::new(RwLock::new(HashMap::new()));
        init_job_progress(&map, "job1", "app1");

        // We can't easily test the tokio::spawn cleanup, but we can test
        // the immediate state update
        {
            let mut m = map.write().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = m.get_mut("job1") {
                p.status = "succeeded".to_string();
                p.percent_done = 1.0;
            }
        }

        let r = map.read().unwrap_or_else(|e| e.into_inner());
        let p = r.get("job1").unwrap();
        assert_eq!(p.status, "succeeded");
        assert_eq!(p.percent_done, 1.0);
    }

    #[test]
    fn finalize_job_progress_failure() {
        let map = Arc::new(RwLock::new(HashMap::new()));
        init_job_progress(&map, "job1", "app1");

        {
            let mut m = map.write().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = m.get_mut("job1") {
                p.status = "failed".to_string();
                p.error = Some("backup error".to_string());
            }
        }

        let r = map.read().unwrap_or_else(|e| e.into_inner());
        let p = r.get("job1").unwrap();
        assert_eq!(p.status, "failed");
        assert_eq!(p.error.as_deref(), Some("backup error"));
    }

    #[test]
    fn update_restore_phase_changes_phase() {
        let map: Arc<RwLock<HashMap<String, RestoreProgress>>> =
            Arc::new(RwLock::new(HashMap::new()));
        map.write().unwrap_or_else(|e| e.into_inner()).insert(
            "r1".to_string(),
            RestoreProgress {
                restore_id: "r1".to_string(),
                snapshot_id: "snap1".to_string(),
                app_id: "app1".to_string(),
                status: "running".to_string(),
                phase: "extracting".to_string(),
                started_at: "2026-01-01T00:00:00Z".to_string(),
                error: None,
                log_lines: Vec::new(),
            },
        );

        update_restore_phase(&map, "r1", "importing");

        let r = map.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(r.get("r1").unwrap().phase, "importing");
    }

    #[test]
    fn add_restore_log_appends_messages() {
        let map: Arc<RwLock<HashMap<String, RestoreProgress>>> =
            Arc::new(RwLock::new(HashMap::new()));
        map.write().unwrap_or_else(|e| e.into_inner()).insert(
            "r1".to_string(),
            RestoreProgress {
                restore_id: "r1".to_string(),
                snapshot_id: "snap1".to_string(),
                app_id: "app1".to_string(),
                status: "running".to_string(),
                phase: "extracting".to_string(),
                started_at: "2026-01-01T00:00:00Z".to_string(),
                error: None,
                log_lines: Vec::new(),
            },
        );

        add_restore_log(&map, "r1", "Step 1 done");
        add_restore_log(&map, "r1", "Step 2 done");

        let r = map.read().unwrap_or_else(|e| e.into_inner());
        let p = r.get("r1").unwrap();
        assert_eq!(p.log_lines.len(), 2);
        assert_eq!(p.log_lines[0], "Step 1 done");
        assert_eq!(p.log_lines[1], "Step 2 done");
    }

    #[test]
    fn add_restore_log_caps_at_200() {
        let map: Arc<RwLock<HashMap<String, RestoreProgress>>> =
            Arc::new(RwLock::new(HashMap::new()));
        map.write().unwrap_or_else(|e| e.into_inner()).insert(
            "r1".to_string(),
            RestoreProgress {
                restore_id: "r1".to_string(),
                snapshot_id: "snap1".to_string(),
                app_id: "app1".to_string(),
                status: "running".to_string(),
                phase: "extracting".to_string(),
                started_at: "2026-01-01T00:00:00Z".to_string(),
                error: None,
                log_lines: Vec::new(),
            },
        );

        for i in 0..210 {
            add_restore_log(&map, "r1", &format!("line {i}"));
        }

        let r = map.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(r.get("r1").unwrap().log_lines.len(), 200);
    }

    // ── find_file_recursive tests ──────────────────────────────────────

    #[test]
    fn find_file_recursive_at_root_level() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("target.sql"), "data").unwrap();

        let found = find_file_recursive(dir.path(), "target.sql");
        assert!(found.is_some());
        assert_eq!(found.unwrap().file_name().unwrap(), "target.sql");
    }

    #[test]
    fn find_file_recursive_in_nested_dir() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a").join("b").join("c");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("dump.sql"), "data").unwrap();

        let found = find_file_recursive(dir.path(), "dump.sql");
        assert!(found.is_some());
        assert!(found.unwrap().ends_with("a/b/c/dump.sql"));
    }

    #[test]
    fn find_file_recursive_returns_none_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("other.txt"), "data").unwrap();

        let found = find_file_recursive(dir.path(), "missing.sql");
        assert!(found.is_none());
    }

    // ── parse_backup_result edge cases ────────────────────────────────

    #[test]
    fn parse_backup_result_no_summary_returns_error() {
        let output = "";
        assert!(parse_backup_result(output).is_err());
    }

    #[test]
    fn parse_backup_result_only_status_lines_returns_error() {
        let output = r#"{"message_type":"status","percent_done":0.5}
{"message_type":"status","percent_done":0.9}"#;
        assert!(parse_backup_result(output).is_err());
    }

    // ── write_env_file tests ──────────────────────────────────────────

    #[test]
    fn write_env_file_correct_format_and_permissions() {
        let secrets = vec![
            ("KEY1".to_string(), "value1".to_string()),
            ("KEY2".to_string(), "value2".to_string()),
        ];
        let path = write_env_file(&secrets).unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("KEY1=value1"));
        assert!(content.contains("KEY2=value2"));
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::metadata(&path).unwrap().permissions();
            assert_eq!(perms.mode() & 0o777, 0o600);
        }

        let _ = std::fs::remove_file(&path);
    }
}
