//! Deleting the image versions that app updates and update checks replace.
//!
//! A pull moves a tag to the new version and leaves the old one behind untagged. Only old versions
//! of images MyGround manages (an installed app's compose file, its own helpers, restic) are
//! deleted, never by force and never while a container, running or stopped, uses them.
//!
//! An app's state keeps two records by image id:
//! - `old_images`: versions the app used or pulled, which a later one may replace. Docker's
//!   containerd image store (the default since Docker 29) forgets which repository an untagged
//!   image came from, so this is the only way to recognise them there.
//! - `good_images`: what all its services ran on when it was last up. While the app isn't up, for
//!   instance after a failed update, these stay.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use crate::backup::{RESTIC_IMAGE, STATE_PERSIST_LOCK};
use crate::config::{self, InstalledAppState};
use crate::error::AppError;
use bollard::Docker;
use bollard::models::{ContainerSummary, ContainerSummaryStateEnum, ImageInspect, ImageSummary};
use bollard::query_parameters::{
    ListContainersOptionsBuilder, ListImagesOptionsBuilder, RemoveImageOptions,
};

/// How long an updated app gets to come up before its old images are left for the next sweep.
const SETTLE_CHECKS: u32 = 60;
const SETTLE_INTERVAL: Duration = Duration::from_secs(10);

/// One sweep at a time.
static SWEEP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ── Image references ────────────────────────────────────────────────────────

/// `redis` → `redis:latest`, `docker.io/library/redis:7` → `redis:7`, `redis:7@sha256:…` →
/// `redis@sha256:…`: the form Docker lists tags and digests in.
fn normalize(image: &str) -> String {
    let image = ["docker.io/", "index.docker.io/"]
        .iter()
        .find_map(|p| image.strip_prefix(p))
        .unwrap_or(image);
    let image = image.strip_prefix("library/").unwrap_or(image);
    let repo = repo_of(image);
    match image.split_once('@') {
        Some((_, digest)) => format!("{repo}@{digest}"),
        None if image == repo => format!("{repo}:latest"),
        None => image.to_string(),
    }
}

/// The repository of a normalized reference, without its tag or digest.
fn repo_of(image: &str) -> &str {
    let image = image.split_once('@').map_or(image, |(name, _)| name);
    match image.rsplit_once(':') {
        // A colon before the last slash is a registry port.
        Some((repo, tag)) if !tag.contains('/') => repo,
        _ => image,
    }
}

/// Each service of a compose file with the image it pulls, or None when it is built locally.
fn compose_services(compose: &str) -> HashMap<String, Option<String>> {
    let Ok(doc) = serde_yaml::from_str::<serde_yaml::Value>(compose) else {
        return HashMap::new();
    };
    let Some(services) = doc.get("services").and_then(|s| s.as_mapping()) else {
        return HashMap::new();
    };
    services
        .iter()
        .filter_map(|(name, service)| {
            let image = service
                .get("image")
                .and_then(|i| i.as_str())
                .filter(|i| !i.is_empty() && !i.contains('$') && service.get("build").is_none())
                .map(normalize);
            Some((name.as_str()?.to_string(), image))
        })
        .collect()
}

fn read_services(dir: &Path) -> HashMap<String, Option<String>> {
    std::fs::read_to_string(dir.join("docker-compose.yml"))
        .map(|c| compose_services(&c))
        .unwrap_or_default()
}

// ── Container state ─────────────────────────────────────────────────────────

fn label<'a>(container: &'a ContainerSummary, key: &str) -> Option<&'a str> {
    container.labels.as_ref()?.get(key).map(String::as_str)
}

fn is_app_container(container: &ContainerSummary, app_id: &str) -> bool {
    label(container, "com.docker.compose.project").is_some_and(|p| p.eq_ignore_ascii_case(app_id))
}

/// Whether every service of an app is up: running for a minute (not crash-looping) and not
/// unhealthy, or a one-shot that finished.
fn is_up(
    app_id: &str,
    services: &HashMap<String, Option<String>>,
    containers: &[ContainerSummary],
) -> bool {
    let mut any_running = false;
    for service in services.keys() {
        let mut own = containers
            .iter()
            .filter(|c| is_app_container(c, app_id))
            .filter(|c| label(c, "com.docker.compose.service") == Some(service))
            .peekable();
        if own.peek().is_none() {
            return false;
        }
        for container in own {
            let status = container.status.as_deref().unwrap_or("");
            match container.state {
                // "Up 5 seconds", "Up 2 minutes (health: starting)", "Up 3 days (unhealthy)"
                Some(ContainerSummaryStateEnum::RUNNING)
                    if !["second", "health: starting", "unhealthy"]
                        .iter()
                        .any(|s| status.contains(s)) =>
                {
                    any_running = true
                }
                Some(ContainerSummaryStateEnum::EXITED) if status.starts_with("Exited (0)") => {}
                _ => return false,
            }
        }
    }
    any_running
}

// ── What to delete ──────────────────────────────────────────────────────────

/// What a sweep goes by, besides the images themselves.
#[derive(Default)]
struct Rules {
    /// Image ids that containers use or an app that isn't up may need back.
    keep: HashSet<String>,
    /// What compose files and backups point to now (normalized).
    current: HashSet<String>,
    /// Recorded old images: id → the reference they were pulled as.
    recorded: HashMap<String, String>,
    /// Repositories whose old versions may go even when unrecorded: every app on them is up.
    repos: HashSet<String>,
}

fn rules(
    apps: &[(String, InstalledAppState)],
    services: &[HashMap<String, Option<String>>],
    helpers: HashSet<String>,
    containers: &[ContainerSummary],
) -> Rules {
    let mut rules = Rules {
        keep: containers
            .iter()
            .filter_map(|c| c.image_id.clone())
            .collect(),
        ..Default::default()
    };
    let mut blocked = HashSet::new();
    let mut any_up = false;
    for ((app_id, state), services) in apps.iter().zip(services) {
        let images = services.values().flatten();
        let repos = images.clone().map(|i| repo_of(i).to_string());
        if is_up(app_id, services, containers) {
            any_up = true;
            rules.repos.extend(repos);
        } else {
            blocked.extend(repos);
            rules.keep.extend(state.good_images.iter().cloned());
        }
        rules.current.extend(images.cloned());
        rules.recorded.extend(state.old_images.clone());
    }
    // Without a container of any app this may not even be the Docker daemon the apps run on.
    let is_ours = |c| apps.iter().any(|(id, _)| is_app_container(c, id));
    if !containers.iter().any(is_ours) {
        rules.recorded.clear();
    }
    if any_up {
        rules
            .repos
            .extend(helpers.iter().map(|i| repo_of(i).to_string()));
    }
    rules.repos.retain(|r| !blocked.contains(r));
    rules.current.extend(helpers);
    rules
}

fn may_delete(img: &ImageSummary, rules: &Rules) -> bool {
    let mut names = img.repo_tags.iter().chain(&img.repo_digests);
    if rules.keep.contains(&img.id) || names.any(|n| rules.current.contains(&normalize(n))) {
        return false;
    }
    let recorded = rules.recorded.get(&img.id);
    if !img.repo_tags.is_empty() {
        // Still tagged: goes when the app moved to another tag of it, not when it just dropped the
        // service. Any other tag is someone else's.
        return recorded.is_some_and(|r| {
            img.repo_tags.iter().all(|t| normalize(t) == *r)
                && rules.current.iter().any(|c| repo_of(c) == repo_of(r))
        });
    }
    // Only the containerd store has descriptors (listed since Docker 28.1). It keeps no digest when
    // a pull takes the tag; an untagged image with one was pulled by digest, which no app does. The
    // classic store keeps the digest of everything it pulled; an image without one was built here.
    match (img.descriptor.is_some(), img.repo_digests.is_empty()) {
        (true, _) => recorded.is_some(),
        (false, true) => false,
        (false, false) => {
            recorded.is_some()
                || img
                    .repo_digests
                    .iter()
                    .all(|d| rules.repos.contains(repo_of(&normalize(d))))
        }
    }
}

/// The images an app's containers run on, except the ones built here: id → compose reference.
fn running(
    app_id: &str,
    services: &HashMap<String, Option<String>>,
    containers: &[ContainerSummary],
) -> HashMap<String, String> {
    let mut found = HashMap::new();
    for container in containers.iter().filter(|c| is_app_container(c, app_id)) {
        let Some(service) = label(container, "com.docker.compose.service") else {
            continue;
        };
        let Some(Some(current)) = services.get(service) else {
            continue; // built locally, or no longer part of the app
        };
        let Some(id) = container.image_id.clone().filter(|id| !id.is_empty()) else {
            continue;
        };
        // `<project>-<service>` is compose's name for an image it built, before the app's template
        // switched to a published one.
        let image = container.image.as_deref().unwrap_or("");
        let built = ["-", "_"].map(|sep| format!("{app_id}{sep}{service}"));
        if built.iter().any(|b| b == repo_of(image)) {
            continue;
        }
        // Docker shows the image id once the tag has moved on.
        let hex = id.strip_prefix("sha256:").unwrap_or(&id);
        let image = if image.starts_with("sha256:") || hex.starts_with(image) {
            current.clone()
        } else {
            normalize(image)
        };
        found.insert(id, image);
    }
    found
}

/// The local image a normalized reference points to.
fn tagged_id(images: &[ImageSummary], image: &str) -> Option<String> {
    images
        .iter()
        .find(|i| i.repo_tags.iter().any(|t| normalize(t) == image))
        .map(|i| i.id.clone())
}

/// Before a deploy replaces them, record the images an app runs on and the ones its tags point to
/// (an update check may have pulled those without the app ever running them).
fn record(
    state: &mut InstalledAppState,
    app_id: &str,
    services: &HashMap<String, Option<String>>,
    containers: &[ContainerSummary],
    images: &[ImageSummary],
) {
    let running = running(app_id, services, containers);
    // Before the first deploy a tag may point to anything, like the user's own build.
    let deployed =
        !running.is_empty() || state.image_digest.is_some() || !state.good_images.is_empty();
    let tagged: HashMap<String, String> = services
        .values()
        .flatten()
        .filter(|_| deployed)
        .filter_map(|image| Some((tagged_id(images, image)?, image.clone())))
        .collect();
    if is_up(app_id, services, containers) {
        state.good_images = running.keys().cloned().collect();
    } else if state.good_images.is_empty()
        || state
            .good_images
            .iter()
            .any(|id| images.iter().all(|i| i.id != *id))
    {
        // Never seen up, for instance because it is stopped, or its images are gone: keep all it
        // may go back to.
        state.good_images = running.keys().chain(tagged.keys()).cloned().collect();
    }
    state.old_images.extend(tagged);
    state.old_images.extend(running);
}

// ── Docker ──────────────────────────────────────────────────────────────────

fn connect() -> Result<Docker, AppError> {
    crate::docker::connect().ok_or_else(|| AppError::Compose("Docker is not reachable".into()))
}

fn docker_err(e: bollard::errors::Error) -> AppError {
    AppError::Compose(format!("Docker: {e}"))
}

async fn list_images(docker: &Docker, shared_size: bool) -> Result<Vec<ImageSummary>, AppError> {
    let opts = ListImagesOptionsBuilder::default()
        .shared_size(shared_size)
        .build();
    docker.list_images(Some(opts)).await.map_err(docker_err)
}

async fn list_containers(docker: &Docker) -> Result<Vec<ContainerSummary>, AppError> {
    let all = ListContainersOptionsBuilder::default().all(true).build();
    docker.list_containers(Some(all)).await.map_err(docker_err)
}

/// Delete an image unless it got a tag since it was listed, and return the bytes that freed. Never
/// forced, so Docker refuses when a container uses it.
async fn remove(docker: &Docker, id: &str, tags: &[String]) -> Option<u64> {
    // Listed again for every image: what one deletion frees depends on the layers still shared.
    let images = list_images(docker, true).await.ok()?;
    let img = images.iter().find(|i| i.id == id && i.repo_tags == tags)?;
    match docker
        .remove_image(id, None::<RemoveImageOptions>, None)
        .await
    {
        Ok(_) => Some((img.size - img.shared_size.max(0)).max(0) as u64),
        Err(e) => {
            tracing::info!("Old image {id} not deleted: {e}");
            None
        }
    }
}

/// The local image a reference points to now.
pub async fn inspect(image: &str) -> Option<ImageInspect> {
    connect().ok()?.inspect_image(image).await.ok()
}

// ── Entry points ────────────────────────────────────────────────────────────

fn update_state(base: &Path, app_id: &str, change: impl FnOnce(&mut InstalledAppState)) {
    let _lock = STATE_PERSIST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(mut state) = config::load_existing_app_state(base, app_id) else {
        return;
    };
    let before = (state.old_images.clone(), state.good_images.clone());
    change(&mut state);
    if (&state.old_images, &state.good_images) != (&before.0, &before.1)
        && let Err(e) = config::save_app_state(base, app_id, &state)
    {
        tracing::warn!("Failed to record the old images of {app_id}: {e}");
    }
}

/// Record an app's images before a deploy or an update check pulls newer ones. Failures are only
/// logged. `checked` is the image an update check pulls: the app's current template can name
/// another one than its compose file.
pub async fn remember(base: &Path, app_id: &str, checked: Option<&str>) {
    let listed = async {
        let docker = connect()?;
        Ok::<_, AppError>((
            list_containers(&docker).await?,
            list_images(&docker, false).await?,
        ))
    };
    let (containers, images) = match listed.await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("Failed to list the images {app_id} runs on: {e}");
            return;
        }
    };
    let services = read_services(&config::app_dir(base, app_id));
    update_state(base, app_id, |state| {
        record(state, app_id, &services, &containers, &images);
        let deployed = state.image_digest.is_some() || !state.good_images.is_empty();
        if let Some(id) = checked.and_then(|i| tagged_id(&images, &normalize(i)))
            && deployed
        {
            // Without a reference it goes only once untagged, not while it waits to be deployed.
            state.old_images.entry(id).or_default();
        }
    });
}

/// After a deploy: once the app is up on its new images, delete the ones it replaced. If it
/// doesn't come up they stay, and a later sweep deletes them when it has.
pub async fn clean_up_after_deploy(base: &Path, app_id: &str) {
    let services = read_services(&config::app_dir(base, app_id));
    for _ in 0..SETTLE_CHECKS {
        tokio::time::sleep(SETTLE_INTERVAL).await;
        let up = async {
            Ok::<_, AppError>(is_up(
                app_id,
                &services,
                &list_containers(&connect()?).await?,
            ))
        };
        if up.await.unwrap_or(false) {
            break;
        }
    }
    sweep(base).await;
}

/// Delete the replaced versions of every image MyGround manages. Failures are only logged.
pub async fn sweep(base: &Path) {
    let _lock = SWEEP_LOCK.lock().await;
    if let Err(e) = try_sweep(base).await {
        tracing::warn!("Failed to delete old images: {e}");
    }
}

/// Every installed app with its state and services. Fails if one can't be read, since the images it
/// needs aren't known then.
#[allow(clippy::type_complexity)]
fn load_apps(
    base: &Path,
) -> Result<
    (
        Vec<(String, InstalledAppState)>,
        Vec<HashMap<String, Option<String>>>,
    ),
    AppError,
> {
    let mut apps = Vec::new();
    let mut services = Vec::new();
    for entry in std::fs::read_dir(base.join("apps")).into_iter().flatten() {
        let id = entry
            .map_err(|e| AppError::Io(format!("Read apps: {e}")))?
            .file_name()
            .to_string_lossy()
            .to_string();
        let state = match config::load_existing_app_state(base, &id) {
            Ok(s) if s.installed => s,
            Ok(_) | Err(AppError::NotInstalled(_)) => continue,
            Err(e) => return Err(e),
        };
        let dir = config::app_dir(base, &id);
        let own = read_services(&dir);
        if own.is_empty() && dir.join("docker-compose.yml").exists() {
            return Err(AppError::Io(format!("{id}'s compose file can't be read")));
        }
        apps.push((id, state));
        services.push(own);
    }
    Ok((apps, services))
}

async fn try_sweep(base: &Path) -> Result<(), AppError> {
    let (apps, services) = load_apps(base)?;
    if apps.is_empty() {
        return Ok(());
    }
    let docker = connect()?;
    let images = list_images(&docker, false).await?;
    let containers = list_containers(&docker).await?;

    let mut helpers = HashSet::from([normalize(RESTIC_IMAGE)]);
    for dir in ["cloudflared", "tailscale-exit"] {
        helpers.extend(read_services(&base.join(dir)).into_values().flatten());
    }
    let rules = rules(&apps, &services, helpers, &containers);

    let mut removed = HashSet::new();
    let mut freed = 0;
    for img in images.iter().filter(|i| may_delete(i, &rules)) {
        if let Some(bytes) = remove(&docker, &img.id, &img.repo_tags).await {
            let name = img
                .repo_digests
                .first()
                .or(rules.recorded.get(&img.id).filter(|r| !r.is_empty()))
                .unwrap_or(&img.id);
            tracing::info!("Deleted old image {name}, freed {}", format_bytes(bytes));
            removed.insert(img.id.as_str());
            freed += bytes;
        }
    }
    if !removed.is_empty() {
        tracing::info!(
            "Deleted {} old image(s), freed {} in total",
            removed.len(),
            format_bytes(freed)
        );
    }

    // Forget the ones that are gone, whoever deleted them, and note what the apps that are up run on.
    let present: HashSet<&str> = images
        .iter()
        .map(|i| i.id.as_str())
        .filter(|id| !removed.contains(id))
        .collect();
    for ((app_id, before), services) in apps.iter().zip(&services) {
        let good = is_up(app_id, services, &containers)
            .then(|| running(app_id, services, &containers).into_keys().collect());
        update_state(base, app_id, |state| {
            // Not the ones recorded since this sweep read the state
            state.old_images.retain(|id, _| {
                present.contains(id.as_str()) || !before.old_images.contains_key(id)
            });
            if let Some(good) = good {
                state.good_images = good;
            }
        });
    }
    Ok(())
}

/// Delete the version of `image` that a pull just replaced, given what it pointed to before.
/// ponytail: for restic only. On the containerd store a version a running backup still uses is left
/// behind for good (it loses its name); record it like the apps' images if that ever adds up.
pub async fn delete_replaced(image: &str, before: Option<ImageInspect>) {
    let before = before.and_then(|i| i.id);
    let after = inspect(image).await.and_then(|i| i.id);
    if let (Some(before), Some(after)) = (before, after)
        && before != after
        && let Ok(docker) = connect()
        && let Some(freed) = remove(&docker, &before, &[]).await
    {
        tracing::info!(
            "Deleted old {image} ({before}), freed {}",
            format_bytes(freed)
        );
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    const TIB: u64 = GIB * 1024;

    if bytes >= TIB {
        format!("{:.1}T", bytes as f64 / TIB as f64)
    } else if bytes >= GIB {
        format!("{:.1}G", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1}M", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1}K", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes}B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPOSE: &str = "services:
  app:
    image: ghcr.io/org/app:latest
  db:
    image: docker.io/library/postgres:16
  local:
    build: .
    image: org/built
";

    fn image(id: &str, tags: &[&str], digests: &[&str]) -> ImageSummary {
        ImageSummary {
            id: id.to_string(),
            repo_tags: tags.iter().map(|s| s.to_string()).collect(),
            repo_digests: digests.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn container(service: &str, id: &str, image: &str, status: &str) -> ContainerSummary {
        ContainerSummary {
            image: Some(image.to_string()),
            image_id: Some(id.to_string()),
            labels: Some(HashMap::from([
                ("com.docker.compose.project".to_string(), "demo".to_string()),
                (
                    "com.docker.compose.service".to_string(),
                    service.to_string(),
                ),
            ])),
            state: Some(match status.split(' ').next().unwrap() {
                "Up" => ContainerSummaryStateEnum::RUNNING,
                "Exited" => ContainerSummaryStateEnum::EXITED,
                "Created" => ContainerSummaryStateEnum::CREATED,
                _ => ContainerSummaryStateEnum::RESTARTING,
            }),
            status: Some(status.to_string()),
            ..Default::default()
        }
    }

    fn containers(app_id: &str, status: &str) -> Vec<ContainerSummary> {
        vec![
            container("app", app_id, "ghcr.io/org/app:latest", status),
            container("db", "db1", "postgres:16", "Up 3 days (healthy)"),
            container("local", "built", "org/built", "Up 3 days"),
        ]
    }

    /// The ids a sweep deletes, with `demo` (COMPOSE) as the only app.
    fn swept(
        images: &[ImageSummary],
        containers: &[ContainerSummary],
        state: &InstalledAppState,
    ) -> Vec<String> {
        let apps = [(
            "demo".to_string(),
            InstalledAppState {
                old_images: state.old_images.clone(),
                good_images: state.good_images.clone(),
                ..Default::default()
            },
        )];
        let helpers = HashSet::from([normalize(RESTIC_IMAGE)]);
        let rules = rules(&apps, &[compose_services(COMPOSE)], helpers, containers);
        images
            .iter()
            .filter(|i| may_delete(i, &rules))
            .map(|i| i.id.clone())
            .collect()
    }

    /// Images after an update pulled `v2` over `v1`, classic image store.
    fn updated_images() -> Vec<ImageSummary> {
        vec![
            image(
                "v2",
                &["ghcr.io/org/app:latest"],
                &["ghcr.io/org/app@sha256:2"],
            ),
            image("v1", &[], &["ghcr.io/org/app@sha256:1"]),
            image("db1", &["postgres:16"], &["postgres@sha256:1"]),
        ]
    }

    /// The images before that update.
    fn images_before() -> Vec<ImageSummary> {
        vec![
            image(
                "v1",
                &["ghcr.io/org/app:latest"],
                &["ghcr.io/org/app@sha256:1"],
            ),
            image("db1", &["postgres:16"], &["postgres@sha256:1"]),
        ]
    }

    fn recorded(containers: &[ContainerSummary]) -> InstalledAppState {
        let mut state = InstalledAppState {
            image_digest: Some("ghcr.io/org/app@sha256:1".to_string()),
            ..Default::default()
        };
        let services = compose_services(COMPOSE);
        record(&mut state, "demo", &services, containers, &images_before());
        state
    }

    fn ids(list: &[&str]) -> std::collections::BTreeSet<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// Every way an app can fail to be up on `v2`.
    fn not_up() -> Vec<Vec<ContainerSummary>> {
        let mut all: Vec<_> = [
            "Created",
            "Restarting (1) 5 seconds ago",
            "Exited (1) 2 minutes ago",
            "Up 5 seconds",
            "Up 5 minutes (health: starting)",
            "Up 2 hours (unhealthy)",
        ]
        .iter()
        .map(|status| containers("v2", status))
        .collect();
        // One container that wasn't even created, and none at all (stopped, or a failed deploy)
        all.push(containers("v2", "Up 2 minutes")[..2].to_vec());
        all.push(vec![]);
        all
    }

    #[test]
    fn normalizes_references() {
        for (image, want) in [
            ("redis", "redis:latest"),
            ("docker.io/library/redis:7", "redis:7"),
            ("docker.io/org/app", "org/app:latest"),
            ("reg.lan:5000/app", "reg.lan:5000/app:latest"),
            ("reg.lan:5000/app:1", "reg.lan:5000/app:1"),
            ("redis:7@sha256:ab", "redis@sha256:ab"),
        ] {
            assert_eq!(normalize(image), want);
        }
        assert_eq!(repo_of("reg.lan:5000/app:1"), "reg.lan:5000/app");
        assert_eq!(repo_of("redis@sha256:ab"), "redis");
    }

    #[test]
    fn deletes_the_replaced_image() {
        let now = containers("v2", "Up 2 minutes");
        let state = recorded(&containers("v1", "Up 3 days"));
        assert_eq!(swept(&updated_images(), &now, &state), ["v1"]);
        // Also when nothing was recorded: left by an earlier MyGround version.
        assert_eq!(swept(&updated_images(), &now, &Default::default()), ["v1"]);
    }

    #[test]
    fn deletes_replaced_sidecar_and_database_images() {
        let mut images = updated_images();
        images.push(image("db0", &[], &["postgres@sha256:0"]));
        let now = containers("v2", "Up 2 minutes");
        assert_eq!(swept(&images, &now, &Default::default()), ["v1", "db0"]);
    }

    #[test]
    fn keeps_images_in_use() {
        // Another container, even a stopped one, still runs the old version.
        let mut now = containers("v2", "Up 2 minutes");
        now.push(ContainerSummary {
            image_id: Some("v1".to_string()),
            state: Some(ContainerSummaryStateEnum::EXITED),
            ..Default::default()
        });
        let state = recorded(&containers("v1", "Up 3 days"));
        assert!(swept(&updated_images(), &now, &state).is_empty());
    }

    #[test]
    fn keeps_unrelated_local_and_restic_images() {
        let pinned = ImageSummary {
            descriptor: Some(Default::default()),
            ..image("pinned", &[], &["postgres@sha256:7"])
        };
        let images = [
            image(
                "restic",
                &["restic/restic:latest"],
                &["restic/restic@sha256:2"],
            ),
            image("other", &[], &["someone/else@sha256:1"]),
            image(
                "tagged",
                &["ghcr.io/org/app:mine"],
                &["ghcr.io/org/app@sha256:9"],
            ),
            image(
                "both",
                &[],
                &["ghcr.io/org/app@sha256:8", "mine/app@sha256:8"],
            ),
            image("build", &[], &[]),
            image("db1", &["postgres:16"], &["postgres@sha256:1"]),
            pinned,
        ];
        let now = containers("v2", "Up 2 minutes");
        assert!(swept(&images, &now, &Default::default()).is_empty());
        let old_restic = [image("r1", &[], &["restic/restic@sha256:1"])];
        assert_eq!(swept(&old_restic, &now, &Default::default()), ["r1"]);
        // No app up: possibly another Docker daemon than the apps'
        assert!(swept(&old_restic, &[], &Default::default()).is_empty());
    }

    #[test]
    fn keeps_the_old_image_when_the_update_fails() {
        let state = recorded(&containers("v1", "Up 3 days"));
        for now in not_up() {
            assert!(swept(&updated_images(), &now, &state).is_empty(), "{now:?}");
            // Nor when it wasn't recorded: updated by an earlier MyGround version
            let unrecorded = swept(&updated_images(), &now, &Default::default());
            assert!(unrecorded.is_empty(), "{now:?}");
        }
    }

    #[test]
    fn keeps_every_image_of_an_app_updated_while_stopped_or_restarting() {
        let mut images = updated_images();
        images[2] = image("db1", &[], &["postgres@sha256:1"]);
        images.push(image("db2", &["postgres:16"], &["postgres@sha256:2"]));
        for before in [vec![], containers("v1", "Up 5 seconds")] {
            let state = recorded(&before);
            assert_eq!(state.good_images, ids(&["v1", "db1"]));
            for now in not_up() {
                let now: Vec<_> = now
                    .into_iter()
                    .filter(|c| c.image_id.as_deref() != Some("db1"))
                    .collect();
                assert!(swept(&images, &now, &state).is_empty(), "{now:?}");
            }
        }
    }

    #[test]
    fn records_no_snapshot_before_the_first_deploy_nor_a_stale_one() {
        let services = compose_services(COMPOSE);
        // The first deploy, next to an app that shares the database image
        let mut state = InstalledAppState::default();
        record(&mut state, "demo", &services, &[], &images_before()[1..]);
        assert!(state.good_images.is_empty());
        record(&mut state, "demo", &services, &[], &images_before());
        assert!(state.good_images.is_empty() && state.old_images.is_empty());
        // Then updated without having been seen up
        let starting = containers("v1", "Up 5 seconds");
        record(&mut state, "demo", &services, &starting, &images_before());
        assert_eq!(state.good_images, ids(&["v1", "db1"]));
        // Even when the compose file already names an image that isn't pulled yet
        let mut state = InstalledAppState::default();
        record(
            &mut state,
            "demo",
            &services,
            &starting,
            &images_before()[..1],
        );
        assert_eq!(state.good_images, ids(&["v1", "db1"]));
        // Something deleted a recorded image
        state.good_images = ids(&["gone", "db1"]);
        record(&mut state, "demo", &services, &starting, &images_before());
        assert_eq!(state.good_images, ids(&["v1", "db1"]));
    }

    #[test]
    fn a_checked_image_goes_only_once_untagged() {
        let state = InstalledAppState {
            old_images: [("new1".to_string(), String::new())].into(),
            ..Default::default()
        };
        let now = containers("v1", "Up 3 days");
        let waiting = [image("new1", &["org/new:latest"], &["org/new@sha256:1"])];
        assert!(swept(&waiting, &now, &state).is_empty());
        let replaced = [image("new1", &[], &["org/new@sha256:1"])];
        assert_eq!(swept(&replaced, &now, &state), ["new1"]);
    }

    #[test]
    fn retries_after_a_failed_update_keep_only_the_version_that_worked() {
        let services = compose_services(COMPOSE);
        let mut state = recorded(&containers("v1", "Up 3 days"));
        let broken = containers("v2", "Restarting (1) 5 seconds ago");
        record(&mut state, "demo", &services, &broken, &updated_images());
        assert_eq!(state.good_images, ids(&["v1", "db1"]));

        let images = [
            image(
                "v3",
                &["ghcr.io/org/app:latest"],
                &["ghcr.io/org/app@sha256:3"],
            ),
            image("v2", &[], &["ghcr.io/org/app@sha256:2"]),
            image("v1", &[], &["ghcr.io/org/app@sha256:1"]),
        ];
        assert_eq!(swept(&images, &containers("v3", "Created"), &state), ["v2"]);
        let fixed = containers("v3", "Up 2 minutes");
        assert_eq!(swept(&images, &fixed, &state), ["v2", "v1"]);
    }

    #[test]
    fn containerd_store_deletes_only_recorded_images() {
        let nameless = |id: &str| ImageSummary {
            descriptor: Some(Default::default()),
            ..image(id, &[], &[])
        };
        let images = [nameless("v1"), nameless("someones")];
        let state = recorded(&containers("v1", "Up 3 days"));
        let now = containers("v2", "Up 2 minutes");
        assert_eq!(swept(&images, &now, &state), ["v1"]);
    }

    #[test]
    fn deletes_the_old_tag_an_app_moved_off() {
        let state = InstalledAppState {
            old_images: [("pg15".to_string(), "postgres:15".to_string())].into(),
            ..Default::default()
        };
        let now = containers("v2", "Up 2 minutes");
        let own = [image("pg15", &["postgres:15"], &["postgres@sha256:15"])];
        assert_eq!(swept(&own, &now, &state), ["pg15"]);
        let shared = [image(
            "pg15",
            &["postgres:15", "mine:1"],
            &["postgres@sha256:15"],
        )];
        assert!(swept(&shared, &now, &state).is_empty());
        assert!(swept(&own, &now, &Default::default()).is_empty());
        // The app dropped the service: nothing replaced its image.
        let state = InstalledAppState {
            old_images: [("vpn".to_string(), "qmcgaw/gluetun:latest".to_string())].into(),
            ..Default::default()
        };
        let dropped = [image("vpn", &["qmcgaw/gluetun:latest"], &[])];
        assert!(swept(&dropped, &now, &state).is_empty());
    }

    #[test]
    fn keeps_recorded_images_without_the_apps_containers() {
        // Possibly another Docker daemon than the app's
        let state = InstalledAppState {
            old_images: [("v1".to_string(), "ghcr.io/org/app:latest".to_string())].into(),
            ..Default::default()
        };
        assert!(swept(&updated_images(), &[], &state).is_empty());
        // Another app's are here, so this one is only stopped: what the update checks replaced goes.
        let apps = [
            ("stopped".to_string(), state),
            ("demo".to_string(), Default::default()),
        ];
        let services = [compose_services(COMPOSE), compose_services(COMPOSE)];
        let now = containers("v2", "Up 2 minutes");
        let rules = rules(&apps, &services, HashSet::new(), &now);
        assert!(!rules.repos.contains("ghcr.io/org/app"));
        assert!(may_delete(&updated_images()[1], &rules));
    }

    #[test]
    fn an_unreadable_app_stops_the_sweep() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        assert!(load_apps(base).unwrap().0.is_empty());
        let state = InstalledAppState {
            installed: true,
            ..Default::default()
        };
        config::save_app_state(base, "demo", &state).unwrap();
        config::save_app_state(base, "removed", &Default::default()).unwrap();
        let compose = config::app_dir(base, "demo").join("docker-compose.yml");
        std::fs::write(&compose, COMPOSE).unwrap();
        let (apps, services) = load_apps(base).unwrap();
        assert_eq!((apps.len(), services[0].len()), (1, 3));
        std::fs::write(&compose, "services: [").unwrap();
        assert!(load_apps(base).is_err());
        std::fs::write(&compose, COMPOSE).unwrap();
        let state = config::app_dir(base, "removed").join("state.toml");
        std::fs::write(state, "not toml").unwrap();
        assert!(load_apps(base).is_err());
    }

    #[test]
    fn records_what_an_app_runs_on_and_what_is_pulled() {
        let services = compose_services(COMPOSE);
        let mut state = InstalledAppState::default();
        let mut running = containers("sha256:abcdef", "Up 3 days");
        running[0].image = Some("abcdef".to_string()); // the tag moved on
        running[1].image = Some("postgres:15".to_string()); // the template did
        running.push(container("app", "tpl", "demo-app", "Up 3 days")); // built by compose
        let pulled = [image("v2", &["ghcr.io/org/app:latest"], &[])];
        record(&mut state, "demo", &services, &running, &pulled);
        assert_eq!(state.good_images, ids(&["sha256:abcdef", "db1"]));
        let old: Vec<_> = state
            .old_images
            .iter()
            .map(|(id, image)| (id.as_str(), image.as_str()))
            .collect();
        assert_eq!(
            old,
            [
                ("db1", "postgres:15"),
                ("sha256:abcdef", "ghcr.io/org/app:latest"),
                ("v2", "ghcr.io/org/app:latest"),
            ]
        );
    }

    #[test]
    fn state_round_trips() {
        let state = recorded(&containers("v1", "Up 3 days"));
        let read: InstalledAppState = toml::from_str(&toml::to_string(&state).unwrap()).unwrap();
        assert_eq!(read.old_images, state.old_images);
        assert_eq!(read.good_images, state.good_images);
    }
}
