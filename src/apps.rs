use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;

use crate::compose;
use crate::config::{self, InstalledAppState};
use crate::error::AppError;
use crate::registry::{AppDefinition, InstallVariable};

/// Result returned after a successful install.
pub struct InstallResult {
    pub instance_id: String,
    pub port: u16,
}

pub const PORT_RANGE_START: u16 = 9000;
pub const PORT_RANGE_END: u16 = 9999;

// ── Port allocation ─────────────────────────────────────────────────────────

/// Collect all ports already in use by installed apps.
pub fn used_ports(base: &Path) -> HashSet<u16> {
    let mut ports = HashSet::new();

    for id in config::list_installed_apps(base) {
        if let Ok(state) = config::load_app_state(base, &id) {
            if let Some(p) = state.port {
                ports.insert(p);
            }
            for val in state.env_overrides.values() {
                if let Ok(p) = val.parse::<u16>() {
                    ports.insert(p);
                }
            }
        }
    }

    ports
}

/// Check if a port is actually bound on the system (defense-in-depth).
fn is_port_bound(port: u16) -> bool {
    std::net::TcpListener::bind(("0.0.0.0", port)).is_err()
        || std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
}

/// Allocate the next free port in 9000-9999.
/// Checks both MyGround state files and system-level port availability.
pub fn allocate_port(base: &Path) -> Result<u16, AppError> {
    allocate_port_with(base, is_port_bound)
}

/// `allocate_port` with an injectable system-level probe, so tests don't
/// depend on which host ports happen to be free.
fn allocate_port_with(base: &Path, is_bound: impl Fn(u16) -> bool) -> Result<u16, AppError> {
    let in_use = used_ports(base);
    for port in PORT_RANGE_START..=PORT_RANGE_END {
        if !in_use.contains(&port) && !is_bound(port) {
            return Ok(port);
        }
    }
    Err(AppError::Invalid(
        "No free ports in range 9000-9999".to_string(),
    ))
}

// ── Instance ID management ──────────────────────────────────────────────────

/// Generate the next instance ID for a multi-instance app.
pub fn next_instance_id(base: &Path, base_id: &str) -> String {
    let installed = config::list_installed_apps(base);
    if !installed.contains(&base_id.to_string()) {
        return base_id.to_string();
    }
    for n in 2u32.. {
        let candidate = format!("{base_id}-{n}");
        if !installed.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

/// Determine the instance ID for an app install.
/// All apps support multiple instances: the first install uses the base ID,
/// subsequent installs get `-2`, `-3`, etc.
fn resolve_instance_id(base: &Path, app_id: &str) -> Result<String, AppError> {
    let existing = config::load_app_state(base, app_id);
    if existing.is_ok() && existing.unwrap().installed {
        Ok(next_instance_id(base, app_id))
    } else {
        Ok(app_id.to_string())
    }
}

// ── Definition lookup ───────────────────────────────────────────────────────

/// Look up an app definition by ID: check registry first, then check if
/// the app state has a `definition_id` pointing to a parent template.
pub fn lookup_definition<'a>(
    app_id: &str,
    registry: &'a HashMap<String, AppDefinition>,
    base: &Path,
) -> Result<&'a AppDefinition, AppError> {
    if let Some(def) = registry.get(app_id) {
        return Ok(def);
    }
    let state = config::load_app_state(base, app_id).unwrap_or_default();
    if let Some(ref parent_id) = state.definition_id {
        if let Some(def) = registry.get(parent_id) {
            return Ok(def);
        }
    }
    Err(AppError::NotFound(app_id.to_string()))
}

// ── Compose pipeline helpers ────────────────────────────────────────────────

/// Build the full merged environment for compose template substitution.
///
/// Combines defaults, env_overrides, storage paths, BIND_IP, and SERVER_IP.
/// Inject the current user's UID/GID (`user: "${PUID}:${PGID}"`, linuxserver.io PUID/PGID).
/// Must be set on every render: if missing, compose renders `user: ":"` and the
/// container runs as root, leaving root-owned files the real user can't write.
fn insert_host_ids(env: &mut HashMap<String, String>) {
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    env.insert("PUID".to_string(), uid.to_string());
    env.insert("PGID".to_string(), gid.to_string());
}

pub fn build_merged_env(
    base: &Path,
    id: &str,
    def: &AppDefinition,
    svc_state: &InstalledAppState,
) -> HashMap<String, String> {
    let global_config = config::load_global_config(base).unwrap_or_default();
    let storage_env = config::resolve_storage_paths(base, id, def, &global_config, svc_state);

    let mut merged = compose::merge_env(&def.defaults, &svc_state.env_overrides);
    for (k, v) in &storage_env {
        merged.insert(k.clone(), v.clone());
    }

    // Inject EXIT_PORT from saved app state
    if let Some(port) = svc_state.port {
        merged.insert("EXIT_PORT".to_string(), port.to_string());
    }

    let bind_ip = if svc_state.lan_accessible {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    };
    merged.insert("BIND_IP".to_string(), bind_ip.to_string());

    insert_host_ids(&mut merged);

    if def.compose_template.contains("${SERVER_IP}") {
        if let Some(ip) = crate::stats::get_server_ip() {
            merged.insert("SERVER_IP".to_string(), ip);
        }
    }

    // Pi-hole: when the host has no IPv6 internet egress, tell Pi-hole to filter
    // out AAAA records. The Tailscale exit node advertises a `::/0` route it can't
    // serve on such hosts, so clients' IPv6 connections black-hole and stall on
    // Happy-Eyeballs timeouts. Suppressing AAAA keeps every lookup IPv4-only.
    // Re-evaluated on each render, so it clears automatically if real IPv6 egress
    // later appears (e.g. the ISP enables IPv6).
    if def.compose_template.contains("${PIHOLE_DNSMASQ_LINES}") {
        let lines = if crate::stats::host_has_ipv6_egress() {
            String::new()
        } else {
            "filter-AAAA".to_string()
        };
        merged.insert("PIHOLE_DNSMASQ_LINES".to_string(), lines);
    }

    if uses_public_url(def) {
        insert_public_urls(
            &mut merged,
            &app_public_urls(base, id, svc_state, svc_state.port),
        );
    }

    // Inject NEXTCLOUD_TRUSTED_DOMAINS if the template uses it
    if def
        .compose_template
        .contains("${NEXTCLOUD_TRUSTED_DOMAINS}")
    {
        let ts_cfg = config::load_tailscale_config(base)
            .unwrap_or(None)
            .unwrap_or_default();
        let default_hostname = format!("myground-{id}");
        let hostname = svc_state
            .tailscale_hostname
            .as_deref()
            .unwrap_or(&default_hostname);
        let mut domains = vec!["localhost".to_string()];
        if let Some(ref tailnet) = ts_cfg.tailnet {
            domains.push(format!("{hostname}.{tailnet}"));
        }
        if let Some(ip) = crate::stats::get_server_ip() {
            domains.push(ip);
        }
        merged.insert("NEXTCLOUD_TRUSTED_DOMAINS".to_string(), domains.join(" "));
    }

    merged
}

/// Whether the app's compose template needs its public address
/// (`${APP_PUBLIC_URL}` or the comma-separated `${APP_PUBLIC_URLS}`).
pub fn uses_public_url(def: &AppDefinition) -> bool {
    def.compose_template.contains("${APP_PUBLIC_URL}")
        || def.compose_template.contains("${APP_PUBLIC_URLS}")
}

fn insert_public_urls(env: &mut HashMap<String, String>, urls: &[String]) {
    if let Some(first) = urls.first() {
        env.insert("APP_PUBLIC_URL".to_string(), first.clone());
        env.insert("APP_PUBLIC_URLS".to_string(), urls.join(","));
    }
}

/// Every address the app is reachable at, preferred first: the bound
/// Cloudflare domain (while Cloudflare is enabled), then the Tailscale URL,
/// or else http://<server-ip>:<port>.
fn app_public_urls(
    base: &Path,
    id: &str,
    svc_state: &InstalledAppState,
    port: Option<u16>,
) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(ref domain) = svc_state.domain
        && config::try_load_cloudflare(base).enabled
    {
        urls.push(format!(
            "https://{}",
            crate::cloudflare::build_fqdn(&domain.subdomain, &domain.zone_name)
        ));
    }
    urls.extend(resolve_internal_url(base, id, svc_state, port));
    urls
}

fn resolve_internal_url(
    base: &Path,
    id: &str,
    svc_state: &InstalledAppState,
    port: Option<u16>,
) -> Option<String> {
    if !svc_state.tailscale_disabled {
        if let Ok(Some(ts_cfg)) = config::load_tailscale_config(base) {
            if ts_cfg.enabled {
                if ts_cfg.tailnet.is_some() {
                    let default_hostname = format!("myground-{id}");
                    let hostname = svc_state
                        .tailscale_hostname
                        .as_deref()
                        .unwrap_or(&default_hostname);
                    return crate::tailscale::internal_app_url(&ts_cfg, hostname);
                }
            }
        }
    }

    match (crate::stats::get_server_ip(), port) {
        (Some(ip), Some(port)) => Some(format!("http://{ip}:{port}")),
        _ => None,
    }
}

/// Determine effective Tailscale mode, accounting for VPN.
///
/// When VPN is active, "sidecar" mode is forced to "network" because
/// only one `network_mode` is allowed per container.
pub fn effective_tailscale_mode<'a>(mode: &'a str, vpn_active: bool) -> &'a str {
    if vpn_active && mode == "sidecar" {
        "network"
    } else {
        mode
    }
}

/// Build the Tailscale proxy target URL.
///
/// `main_service` is the Docker Compose service name (YAML key) of the main app
/// service.  In "network" mode the sidecar and main service share a Docker
/// network, so the compose service name is used for DNS resolution.
/// When the main app uses `network_mode: host`, the sidecar must reach it via
/// the Docker host gateway instead of Docker DNS.
pub fn tailscale_proxy_target(
    id: &str,
    port: u16,
    effective_mode: &str,
    vpn_active: bool,
    main_service: Option<&str>,
    uses_host_network: bool,
) -> String {
    if effective_mode == "network" {
        if vpn_active {
            format!("http://myground-{id}-vpn:{port}")
        } else if uses_host_network {
            // App is on the host network — Docker DNS won't resolve the
            // service name from the sidecar's bridge network.
            format!("http://host.docker.internal:{port}")
        } else {
            // Use the compose service name for DNS resolution on the shared
            // ts-net-{id} network.  Docker Compose creates DNS aliases for
            // service names on every attached network, so this always works.
            // Falls back to container-name format if service name is unknown.
            let host = main_service.unwrap_or_else(|| id);
            format!("http://{host}:{port}")
        }
    } else {
        format!("http://127.0.0.1:{port}")
    }
}

/// Apply all sidecar injections (VPN → Tailscale → GPU) to compose content.
///
/// Returns an error only if VPN injection fails (e.g. host-network app).
/// Tailscale and GPU failures are logged and swallowed.
pub fn inject_all_sidecars(
    compose_content: &str,
    base: &Path,
    id: &str,
    def: &AppDefinition,
    svc_state: &InstalledAppState,
    svc_dir: &Path,
    tailscale_auth_key: Option<&str>,
) -> Result<String, AppError> {
    let mut content = compose_content.to_string();
    let vpn_active = crate::vpn::is_vpn_enabled(svc_state);

    // 1. VPN sidecar
    if vpn_active {
        if let Some(ref vpn_cfg) = svc_state.vpn {
            content = crate::vpn::inject_vpn_sidecar(&content, id, vpn_cfg)?;
            crate::vpn::write_vpn_env(
                svc_dir,
                vpn_cfg,
                def.metadata.vpn_port_forward_command.as_deref(),
            )?;
        }
    }

    // 2. Tailscale sidecar
    if let Ok(Some(ts_cfg)) = config::load_tailscale_config(base) {
        if ts_cfg.enabled && !svc_state.tailscale_disabled {
            let mode = &def.metadata.tailscale_mode;
            let eff_mode = effective_tailscale_mode(mode, vpn_active);
            if eff_mode != "skip" {
                let toml_port = def
                    .health
                    .as_ref()
                    .and_then(|h| h.container_port)
                    .unwrap_or(80);
                let main_svc = crate::tailscale::extract_main_service_name(&content);
                let port = crate::tailscale::extract_main_service_container_port(&content)
                    .unwrap_or(toml_port);
                let host_net = crate::tailscale::main_service_uses_host_network(&content);
                let proxy_target = tailscale_proxy_target(
                    id,
                    port,
                    eff_mode,
                    vpn_active,
                    main_svc.as_deref(),
                    host_net,
                );
                match crate::tailscale::inject_tailscale_sidecar(
                    &content,
                    id,
                    port,
                    eff_mode,
                    tailscale_auth_key,
                    svc_state.tailscale_hostname.as_deref(),
                ) {
                    Ok(injected) => {
                        content = if ts_cfg.is_headscale() {
                            match ts_cfg.login_server.as_deref() {
                                Some(login_server) => {
                                    crate::tailscale::configure_headscale_sidecar(
                                        &injected,
                                        id,
                                        login_server,
                                        &proxy_target,
                                    )?
                                }
                                None => {
                                    return Err(AppError::Io(
                                        "Headscale provider requires a login server URL"
                                            .to_string(),
                                    ));
                                }
                            }
                        } else {
                            let _ = crate::tailscale::write_serve_config(svc_dir, &proxy_target);
                            injected
                        };
                        let env_path = svc_dir.join("ts-sidecar.env");
                        if let Some(key) = tailscale_auth_key {
                            let _ = std::fs::write(&env_path, format!("TS_AUTHKEY={key}\n"));
                            compose::restrict_file_permissions(&env_path);
                        } else if !env_path.exists() {
                            let _ = std::fs::write(&env_path, "");
                            compose::restrict_file_permissions(&env_path);
                        }
                    }
                    Err(e) => tracing::warn!("Tailscale sidecar inject failed for {id}: {e}"),
                }
            }
        }
    }

    // 3. Shared Docker network for app linking (myground-media)
    //
    // Two cases require the shared network:
    // a) This app has outbound links that need network connectivity.
    // b) Another installed app has a link pointing at this app (it is a target).
    {
        use crate::config::LinkType;

        // (a) Source: this app has network-requiring links.
        let needs_as_source = svc_state
            .app_links
            .iter()
            .any(|link| link.link_type != LinkType::MediaServer);

        // (b) Target: scan installed apps to see if any link to this instance.
        //     Skip the expensive scan when (a) already determined we need it.
        let needs_as_target = if needs_as_source {
            false
        } else {
            config::list_installed_apps_with_state(base)
                .iter()
                .any(|(other_id, other_state)| {
                    other_id.as_str() != id
                        && other_state.app_links.iter().any(|link| {
                            link.target_id == id && link.link_type != LinkType::MediaServer
                        })
                })
        };

        if needs_as_source || needs_as_target {
            let has_vpn = svc_state.vpn.as_ref().map_or(false, |v| v.enabled);
            match crate::linking::inject_shared_network(&content, has_vpn) {
                Ok(injected) => content = injected,
                Err(e) => tracing::warn!("Shared network inject failed for {id}: {e}"),
            }
        }
    }

    // 4. GPU passthrough
    if let Some(ref gpu_mode) = svc_state.gpu_mode {
        if !def.metadata.gpu_apps.is_empty() {
            if let Ok(injected) = crate::gpu::inject_gpu(&content, &def.metadata.gpu_apps, gpu_mode)
            {
                content = injected;
            }
        }
    }

    Ok(content)
}

/// Inject extra folder volumes into a compose YAML string.
///
/// Each extra folder is bind-mounted read-write into the main service at its
/// `container_path` (e.g. `/drumeo`, `/audiobooks`).
pub fn inject_extra_folders(
    compose_content: &str,
    extra_folders: &[config::ExtraFolder],
) -> Result<String, AppError> {
    if extra_folders.is_empty() {
        return Ok(compose_content.to_string());
    }

    let mut doc: serde_yaml::Value = serde_yaml::from_str(compose_content)
        .map_err(|e| AppError::Io(format!("Parse compose YAML: {e}")))?;

    let services = doc
        .get_mut("services")
        .and_then(|s| s.as_mapping_mut())
        .ok_or_else(|| AppError::Io("No services in compose".to_string()))?;

    // Find the first (main) service
    let main_svc = services
        .iter_mut()
        .next()
        .map(|(_, v)| v)
        .ok_or_else(|| AppError::Io("No services found".to_string()))?;

    let volumes = main_svc
        .get_mut("volumes")
        .and_then(|v| v.as_sequence_mut())
        .ok_or_else(|| AppError::Io("No volumes key in main service".to_string()))?;

    for folder in extra_folders {
        let mount = format!("{}:{}", folder.host_path, folder.container_path);
        volumes.push(serde_yaml::Value::String(mount));
    }

    serde_yaml::to_string(&doc).map_err(|e| AppError::Io(format!("Serialize compose YAML: {e}")))
}

/// Regenerate an app's compose file with all sidecars, validate, and write.
///
/// Returns the app's service directory path on success.
/// Does NOT restart the app — caller handles that.
pub fn regenerate_compose(
    base: &Path,
    id: &str,
    def: &AppDefinition,
    svc_state: &InstalledAppState,
) -> Result<std::path::PathBuf, AppError> {
    let merged_env = build_merged_env(base, id, def, svc_state);
    let svc_dir = config::app_dir(base, id);
    let compose_content = compose::generate_compose(def, &merged_env, svc_state.escaped_values)?;

    let mut final_content =
        inject_all_sidecars(&compose_content, base, id, def, svc_state, &svc_dir, None)?;

    // Inject extra folders if the app supports them
    if def.metadata.extra_folders && !svc_state.extra_folders.is_empty() {
        final_content = inject_extra_folders(&final_content, &svc_state.extra_folders)?;
    }

    compose::validate_compose(&final_content)?;

    let compose_path = svc_dir.join("docker-compose.yml");
    std::fs::write(&compose_path, &final_content)
        .map_err(|e| AppError::Io(format!("Write compose file: {e}")))?;
    compose::restrict_file_permissions(&compose_path);

    Ok(svc_dir)
}

/// Regenerate compose files for all apps that are linked to/from the given
/// set of instance IDs.
///
/// This is called after a source app's `app_links` change to ensure every
/// *target* app also joins (or leaves) the `myground-media` shared network.
/// The `inject_all_sidecars` path inside `regenerate_compose` detects whether
/// a given app is a link target by scanning installed states, so simply
/// re-running `regenerate_compose` for each affected ID is sufficient.
///
/// Returns the service directories of all apps that were successfully
/// regenerated so that callers can restart them.
pub fn regenerate_linked_apps(
    base: &Path,
    registry: &HashMap<String, AppDefinition>,
    instance_ids: &[String],
) -> Vec<(String, std::path::PathBuf)> {
    let mut regenerated = Vec::new();
    for id in instance_ids {
        let state = match config::load_app_state(base, id) {
            Ok(s) if s.installed => s,
            _ => continue,
        };
        let def = match lookup_definition(id, registry, base) {
            Ok(d) => d,
            Err(_) => continue,
        };
        match regenerate_compose(base, id, def, &state) {
            Ok(svc_dir) => regenerated.push((id.clone(), svc_dir)),
            Err(e) => tracing::warn!("Failed to regenerate compose for linked app {id}: {e}"),
        }
    }
    regenerated
}

// ── Install helpers ─────────────────────────────────────────────────────────

/// Write docker-compose.yml and .env files for an app.
/// If Tailscale is enabled, injects TSDProxy labels into the compose file.
fn write_app_files(
    base: &Path,
    svc_dir: &Path,
    instance_id: &str,
    def: &AppDefinition,
    merged_env: &HashMap<String, String>,
    env_overrides: &HashMap<String, String>,
    storage_env: &HashMap<String, String>,
    tailscale_auth_key: Option<&str>,
) -> Result<(), AppError> {
    std::fs::create_dir_all(svc_dir).map_err(|e| AppError::Io(format!("Create app dir: {e}")))?;

    let mut compose_content = compose::generate_compose(def, merged_env, true)?;

    // Apply all sidecar injections (VPN → Tailscale → GPU)
    let svc_state = config::load_app_state(base, instance_id).unwrap_or_default();
    match inject_all_sidecars(
        &compose_content,
        base,
        instance_id,
        def,
        &svc_state,
        svc_dir,
        tailscale_auth_key,
    ) {
        Ok(injected) => compose_content = injected,
        Err(e) => tracing::warn!("Sidecar injection failed for {instance_id}: {e}"),
    }

    compose::validate_compose(&compose_content)?;

    let compose_path = svc_dir.join("docker-compose.yml");
    std::fs::write(&compose_path, &compose_content)
        .map_err(|e| AppError::Io(format!("Write compose file: {e}")))?;
    compose::restrict_file_permissions(&compose_path);

    let mut env_with_storage = env_overrides.clone();
    for (k, v) in storage_env {
        env_with_storage.insert(k.clone(), v.clone());
    }
    let env_content = compose::generate_env_file(&def.defaults, &env_with_storage);
    let env_path = svc_dir.join(".env");
    std::fs::write(&env_path, &env_content)
        .map_err(|e| AppError::Io(format!("Write .env: {e}")))?;
    compose::restrict_file_permissions(&env_path);

    Ok(())
}

/// Auto-generate a display name for multi-instance apps.
/// e.g. instance "filebrowser-3" of "filebrowser" → "File Browser 3"
fn auto_display_name(app_id: &str, instance_id: &str, base_name: &str) -> Option<String> {
    if instance_id == app_id {
        return None;
    }
    let suffix = instance_id.strip_prefix(app_id)?.strip_prefix('-')?;
    Some(format!("{base_name} {suffix}"))
}

/// Automatically create app_links for an app based on its `link_targets` and
/// which target apps are already installed.
fn auto_link(base: &Path, app_id: &str, def: &AppDefinition) -> Vec<config::AppLink> {
    let mut links = Vec::new();
    for target in &def.metadata.link_targets {
        let link_type = match target.link_type.as_str() {
            "download_client" => config::LinkType::DownloadClient,
            "indexer" => config::LinkType::Indexer,
            "media_server" => config::LinkType::MediaServer,
            "indexer_proxy" => config::LinkType::IndexerProxy,
            _ => continue,
        };
        // Find the first installed target app
        for target_id in &target.target_app_ids {
            // Check both exact id and instances (e.g. "qbittorrent-2")
            let installed = config::list_installed_apps(base);
            for inst_id in &installed {
                let def_id = config::load_app_state(base, inst_id)
                    .ok()
                    .and_then(|s| s.definition_id.clone())
                    .unwrap_or_else(|| inst_id.clone());
                if &def_id == target_id && inst_id != app_id {
                    links.push(config::AppLink {
                        target_id: inst_id.clone(),
                        link_type: link_type.clone(),
                    });
                    break; // only link to the first matching instance
                }
            }
        }
    }
    if !links.is_empty() {
        tracing::info!("Auto-linked {app_id}: {} link(s)", links.len());
    }
    links
}

/// When a new app is installed, check if any existing installed app has
/// `link_targets` that include this new app's definition ID. If so,
/// add a link from that existing app to this newly installed app.
///
/// For example, installing FlareSolverr will add an `IndexerProxy` link
/// to any already-installed Prowlarr instance.
fn reverse_auto_link(
    base: &Path,
    registry: &HashMap<String, AppDefinition>,
    new_instance_id: &str,
    new_app_type: &str,
) {
    let installed = config::list_installed_apps_with_state(base);
    for (other_id, mut other_state) in installed {
        if other_id == new_instance_id {
            continue;
        }
        let other_type = other_state
            .definition_id
            .as_deref()
            .unwrap_or(&other_id)
            .to_string();
        let Some(other_def) = registry.get(&other_type) else {
            continue;
        };
        for lt in &other_def.metadata.link_targets {
            if !lt.target_app_ids.iter().any(|a| a == new_app_type) {
                continue;
            }
            let link_type = config::LinkType::from_str(&lt.link_type);
            let already_linked = other_state
                .app_links
                .iter()
                .any(|l| l.target_id == new_instance_id && l.link_type == link_type);
            if already_linked {
                continue;
            }
            other_state.app_links.push(config::AppLink {
                target_id: new_instance_id.to_string(),
                link_type,
            });
            if let Err(e) = config::save_app_state(base, &other_id, &other_state) {
                tracing::warn!(
                    "Failed to save reverse auto-link {other_id} → {new_instance_id}: {e}"
                );
            } else {
                tracing::info!("Reverse auto-linked {other_id} → {new_instance_id}");
            }
        }
    }
}

/// Resolve `default_from` references in install variables.
///
/// For each variable with `default_from = "app_id:ENV_VAR"`, look up the
/// installed app's `env_overrides` and replace the default value if found.
/// This lets Sonarr auto-fill its downloads path from qBittorrent, etc.
pub fn enrich_install_variables(vars: &[InstallVariable], data_dir: &Path) -> Vec<InstallVariable> {
    vars.iter()
        .map(|v| {
            let mut v = v.clone();
            if let Some(ref spec) = v.default_from {
                if let Some((app_id, env_key)) = spec.split_once(':') {
                    if let Ok(state) = config::load_app_state(data_dir, app_id) {
                        if state.installed {
                            if let Some(val) = state.env_overrides.get(env_key) {
                                v.default = Some(val.clone());
                            }
                        }
                    }
                }
            }
            v
        })
        .collect()
}

/// Older versions deleted dismissed credentials from `env_overrides`, so the
/// next .env re-render blanked them. Put them back from the app's current
/// .env (while it still has them) and mark them dismissed. Idempotent.
pub fn restore_dismissed_credentials(base: &Path, registry: &HashMap<String, AppDefinition>) {
    for (id, mut state) in config::list_installed_apps_with_state(base) {
        let Ok(def) = lookup_definition(&id, registry, base) else {
            continue;
        };
        let Ok(env) = std::fs::read_to_string(config::app_dir(base, &id).join(".env")) else {
            continue;
        };
        let mut restored = false;
        for iv in &def.install_variables {
            if !(iv.input_type == "password" || iv.input_type == "text")
                || iv.hash
                || state.env_overrides.contains_key(&iv.key)
            {
                continue;
            }
            let prefix = format!("{}=", iv.key);
            let Some(raw) = env.lines().find_map(|l| l.strip_prefix(&prefix)) else {
                continue;
            };
            // Older versions single-quoted values that contain `$`.
            let v = raw
                .strip_prefix('\'')
                .and_then(|r| r.strip_suffix('\''))
                .unwrap_or(raw);
            if v.is_empty() || def.defaults.get(&iv.key).is_some_and(|d| d == v) {
                continue;
            }
            state.env_overrides.insert(iv.key.clone(), v.to_string());
            restored = true;
        }
        if restored {
            state.credentials_dismissed = true;
            match config::save_app_state(base, &id, &state) {
                Ok(()) => tracing::info!("Restored dismissed credentials for {id} from its .env"),
                Err(e) => tracing::warn!("Failed to restore dismissed credentials for {id}: {e}"),
            }
        }
    }
}

/// Required install variables that are absent or blank. An empty one renders
/// as an empty env value (no admin password, a setup code anyone can skip), so
/// an install with any of these is refused.
pub fn missing_required_variables<'a>(
    def: &'a AppDefinition,
    variables: Option<&HashMap<String, String>>,
) -> Vec<&'a str> {
    def.install_variables
        .iter()
        .filter(|iv| {
            iv.required
                && variables
                    .and_then(|vars| vars.get(&iv.key))
                    .is_none_or(|v| v.trim().is_empty())
        })
        .map(|iv| iv.key.as_str())
        .collect()
}

/// Fill install variables for a non-interactive (CLI) install: a given value
/// wins, then the declared default, then a generated value for passwords.
/// Returns the generated `(key, value)` pairs so the caller can show them.
pub fn fill_install_variables(
    base: &Path,
    def: &AppDefinition,
    vars: &mut HashMap<String, String>,
) -> Vec<(String, String)> {
    let mut generated = Vec::new();
    for iv in enrich_install_variables(&def.install_variables, base) {
        if vars.get(&iv.key).is_some_and(|v| !v.trim().is_empty()) {
            continue;
        }
        if let Some(d) = iv.default.filter(|d| !d.trim().is_empty()) {
            vars.insert(iv.key, d);
        } else if iv.input_type == "password" {
            let pw = config::generate_password(32);
            generated.push((iv.key.clone(), pw.clone()));
            vars.insert(iv.key, pw);
        }
    }
    generated
}

// ── Install ─────────────────────────────────────────────────────────────────

/// Install an app: setup files + pull + start (blocking).
///
/// For streaming progress, use `install_app_setup` + `compose::deploy_streaming`.
pub async fn install_app(
    base: &Path,
    registry: &HashMap<String, AppDefinition>,
    app_id: &str,
    storage_path: Option<&str>,
    variables: Option<&HashMap<String, String>>,
    tailscale_auth_key: Option<&str>,
) -> Result<InstallResult, AppError> {
    let result = install_app_setup(
        base,
        registry,
        app_id,
        storage_path,
        variables,
        None,
        tailscale_auth_key,
    )?;

    let svc_dir = config::app_dir(base, &result.instance_id);
    let compose_cmd = compose::detect_command().await?;
    compose::run(&compose_cmd, &svc_dir, &["pull"]).await?;
    compose::run(&compose_cmd, &svc_dir, &["up", "-d"]).await?;

    Ok(result)
}

/// Setup-only install: write files, save state, allocate port. Does NOT pull or start.
pub fn install_app_setup(
    base: &Path,
    registry: &HashMap<String, AppDefinition>,
    app_id: &str,
    storage_path: Option<&str>,
    variables: Option<&HashMap<String, String>>,
    display_name: Option<&str>,
    tailscale_auth_key: Option<&str>,
) -> Result<InstallResult, AppError> {
    // A removed instance (e.g. filebrowser-2) is installed again under its own id.
    let kept_instance = config::load_app_state(base, app_id)
        .ok()
        .filter(|s| !s.installed && !registry.contains_key(app_id))
        .and_then(|s| s.definition_id);
    let (app_id, instance_id) = match kept_instance.as_deref() {
        Some(def_id) => (def_id, Some(app_id.to_string())),
        None => (app_id, None),
    };
    let def = registry
        .get(app_id)
        .ok_or_else(|| AppError::NotFound(app_id.to_string()))?;

    let missing = missing_required_variables(def, variables);
    if !missing.is_empty() {
        return Err(AppError::Invalid(format!(
            "Missing required variables: {}",
            missing.join(", ")
        )));
    }

    let instance_id = match instance_id {
        Some(id) => id,
        None => resolve_instance_id(base, app_id)?,
    };
    let port = allocate_port(base)?;

    // A removed app keeps its state: reuse its env, storage paths and backups.
    let kept_path = config::app_dir(base, &instance_id).join("state.toml");
    // An unreadable kept state is refused, not overwritten: it holds the
    // restic password that keeps the app's snapshots readable.
    let kept = if kept_path.exists() {
        Some(config::load_app_state(base, &instance_id)?)
    } else {
        None
    };

    // Validate storage path against traversal
    if let Some(sp) = storage_path {
        config::validate_storage_path(sp)?;
    }

    // Build storage path overrides — no myground/ prefix, just volume subdirs.
    // Without a path, a removed app's kept data is where it goes back to.
    let mut storage_overrides = match (storage_path, &kept) {
        (None, Some(k)) => k.storage_paths.clone(),
        _ => HashMap::new(),
    };
    if let Some(sp) = storage_path {
        let sp = sp.trim_end_matches('/');
        for vol in &def.storage {
            storage_overrides.insert(vol.name.clone(), format!("{sp}/{}/", vol.name));
        }
    }

    // Resolve storage directories (created once the compose file checks out)
    let global_config = config::load_global_config(base).unwrap_or_default();
    let pre_state = InstalledAppState {
        storage_paths: storage_overrides.clone(),
        ..Default::default()
    };
    let storage_env =
        config::resolve_storage_paths(base, &instance_id, def, &global_config, &pre_state);

    // The reinstall goes back into the removed app's kept folders.
    let reuses_kept_data = kept.as_ref().is_some_and(|k| {
        let kept_env = config::resolve_storage_paths(base, &instance_id, def, &global_config, k);
        def.storage.iter().all(|vol| {
            let key = format!("STORAGE_{}", vol.name);
            let trim = |p: &String| p.trim_end_matches('/').to_string();
            kept_env.get(&key).map(trim) == storage_env.get(&key).map(trim)
        })
    });

    // Build env overrides with allocated port + install variables
    let mut env_overrides = kept
        .as_ref()
        .map(|k| k.env_overrides.clone())
        .unwrap_or_default();
    env_overrides.insert("EXIT_PORT".to_string(), port.to_string());
    if let Some(vars) = variables {
        for (k, v) in vars {
            // Only declared variables: the rest of the template (database
            // passwords in URLs and healthcheck commands) holds fixed values.
            let Some(iv) = def.install_variables.iter().find(|iv| iv.key == *k) else {
                return Err(AppError::Invalid(format!("{app_id} has no variable {k}")));
            };
            // The kept data (and any database dump restored later) holds the
            // old password, so a new one would lock the app out of it. A hashed
            // admin token lives only in the env, so a new one replaces it, and
            // so does any password when the app starts over in a new folder.
            if iv.input_type == "password"
                && !iv.hash
                && reuses_kept_data
                && kept
                    .as_ref()
                    .and_then(|s| s.env_overrides.get(k))
                    .is_some_and(|old| !old.is_empty())
            {
                continue;
            }
            compose::validate_env_value(v)?;
            // Path-type variables are used as Docker bind-mount volumes — validate
            // them the same way we validate storage paths to block sensitive dirs.
            if iv.input_type == "path" {
                config::validate_storage_path(v)
                    .map_err(|e| AppError::Invalid(format!("{}: {e}", iv.label)))?;
            }
            if let Some(format) = iv.format {
                format
                    .check(v)
                    .map_err(|why| AppError::Invalid(format!("{} {why}", iv.label)))?;
            }
            let v = if iv.hash {
                compose::argon2_hash(v)?
            } else {
                v.clone()
            };
            env_overrides.insert(k.clone(), v);
        }
    }

    // Build full environment
    let mut merged_env = compose::merge_env(&def.defaults, &env_overrides);
    for (k, v) in &storage_env {
        merged_env.insert(k.clone(), v.clone());
    }

    // Inject SERVER_IP for templates that need it (e.g. Pi-hole DNS port binding)
    if def.compose_template.contains("${SERVER_IP}") {
        if let Some(ip) = crate::stats::get_server_ip() {
            merged_env.insert("SERVER_IP".to_string(), ip);
        }
    }

    // A reinstall keeps the removed app's network settings.
    let tailscale_disabled = kept.as_ref().is_some_and(|k| k.tailscale_disabled);
    let tailscale_hostname = kept.as_ref().and_then(|k| k.tailscale_hostname.clone());
    if uses_public_url(def) {
        let pre_public_state = InstalledAppState {
            storage_paths: storage_overrides.clone(),
            display_name: display_name.map(|s| s.to_string()),
            tailscale_disabled,
            tailscale_hostname: tailscale_hostname.clone(),
            ..Default::default()
        };
        insert_public_urls(
            &mut merged_env,
            &app_public_urls(base, &instance_id, &pre_public_state, Some(port)),
        );
    }

    // Default to localhost-only binding (security hardening), or the LAN
    // Access a removed app had.
    let lan_accessible = kept.as_ref().is_some_and(|k| k.lan_accessible);
    let bind_ip = if lan_accessible {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    };
    merged_env.insert("BIND_IP".to_string(), bind_ip.to_string());
    insert_host_ids(&mut merged_env);

    // For multi-instance, adjust container names in compose template
    let prefix = crate::docker::CONTAINER_PREFIX;
    let adjusted_def = if instance_id != app_id {
        AppDefinition {
            compose_template: def.compose_template.replace(
                &format!("{prefix}{app_id}"),
                &format!("{prefix}{instance_id}"),
            ),
            ..def.clone()
        }
    } else {
        def.clone()
    };

    // Refuse values the compose file can't hold before anything touches disk,
    // so a refused install leaves no half-installed app behind.
    compose::validate_compose(&compose::generate_compose(
        &adjusted_def,
        &merged_env,
        true,
    )?)?;

    for path in storage_env.values() {
        std::fs::create_dir_all(path)
            .map_err(|e| AppError::Io(format!("Create storage dir: {e}")))?;
    }

    // Build state storage_paths (vol name → resolved path)
    let mut state_storage_paths = storage_overrides;
    for vol in &def.storage {
        state_storage_paths
            .entry(vol.name.clone())
            .or_insert_with(|| {
                storage_env
                    .get(&format!("STORAGE_{}", vol.name))
                    .cloned()
                    .unwrap_or_default()
            });
    }

    // Save state BEFORE writing compose files so that inject_all_sidecars
    // (called inside write_app_files) can load the app_links and inject the
    // shared Docker network into the compose from the very first write.
    let svc_dir = config::app_dir(base, &instance_id);
    let state = InstalledAppState {
        installed: true,
        env_overrides: env_overrides.clone(),
        storage_paths: state_storage_paths,
        port: Some(port),
        definition_id: if instance_id != app_id {
            Some(app_id.to_string())
        } else {
            None
        },
        display_name: display_name
            .map(|s| s.to_string())
            .or_else(|| auto_display_name(app_id, &instance_id, &def.metadata.name)),
        backup_jobs: kept
            .as_ref()
            .map(|k| k.backup_jobs.clone())
            .unwrap_or_default(),
        _backup_legacy: None,
        backup_password: kept.as_ref().and_then(|k| k.backup_password.clone()),
        last_backup_at: kept.as_ref().and_then(|k| k.last_backup_at.clone()),
        // Network and GPU settings come back too (its domain was unbound).
        tailscale_disabled,
        tailscale_hostname,
        lan_accessible,
        gpu_mode: kept.as_ref().and_then(|k| k.gpu_mode.clone()),
        image_digest: None,
        latest_image_digest: None,
        update_available: false,
        last_update_check: None,
        domain: None,
        vpn: None,
        extra_folders: Vec::new(),
        app_links: auto_link(base, app_id, def),
        credentials_dismissed: false,
        // Kept values render the way the kept data got them.
        escaped_values: kept
            .as_ref()
            .is_none_or(|k| k.escaped_values || k.env_overrides.is_empty()),
        old_images: kept
            .as_ref()
            .map(|k| k.old_images.clone())
            .unwrap_or_default(),
        // Still the images to go back to if it was removed over a failed update.
        good_images: kept
            .as_ref()
            .map(|k| k.good_images.clone())
            .unwrap_or_default(),
    };
    config::save_app_state(base, &instance_id, &state)?;

    // Reverse auto-link: add links FROM existing apps TO this newly installed app.
    // e.g. installing FlareSolverr adds an IndexerProxy link to Prowlarr.
    reverse_auto_link(base, registry, &instance_id, app_id);

    // Ensure the shared Docker network exists before writing the compose file,
    // because the compose will reference it as external when links are present.
    if !state.app_links.is_empty() {
        if let Err(e) = crate::linking::ensure_shared_network_exists() {
            tracing::warn!("Failed to create shared network during install: {e}");
        }
    }

    // Write compose + .env files (loads state from disk to pick up app_links)
    write_app_files(
        base,
        &svc_dir,
        &instance_id,
        &adjusted_def,
        &merged_env,
        &env_overrides,
        &storage_env,
        tailscale_auth_key,
    )?;

    Ok(InstallResult { instance_id, port })
}

// ── Lifecycle ───────────────────────────────────────────────────────────────

/// Verify an app is installed, returning its state.
fn require_installed(base: &Path, app_id: &str) -> Result<InstalledAppState, AppError> {
    let state = config::load_app_state(base, app_id)?;
    if !state.installed {
        return Err(AppError::NotInstalled(app_id.to_string()));
    }
    Ok(state)
}

/// Start an app.
pub async fn start_app(base: &Path, app_id: &str) -> Result<(), AppError> {
    require_installed(base, app_id)?;
    let svc_dir = config::app_dir(base, app_id);
    let compose_cmd = compose::detect_command().await?;
    compose::run(&compose_cmd, &svc_dir, &["up", "-d"]).await?;
    Ok(())
}

/// Stop an app.
pub async fn stop_app(base: &Path, app_id: &str) -> Result<(), AppError> {
    require_installed(base, app_id)?;
    let svc_dir = config::app_dir(base, app_id);
    let compose_cmd = compose::detect_command().await?;
    compose::run(&compose_cmd, &svc_dir, &["down"]).await?;
    Ok(())
}

/// Remove an app: compose down, delete app metadata directory.
/// Does NOT delete user data in storage paths — user data is sacred.
pub async fn remove_app(base: &Path, app_id: &str) -> Result<(), AppError> {
    let state = require_installed(base, app_id)?;
    let svc_dir = config::app_dir(base, app_id);
    let compose_cmd = compose::detect_command().await?;

    // Clean up Cloudflare domain binding if present (non-fatal)
    if state.domain.is_some() {
        if let Err(e) = crate::cloudflare::unbind_domain(base, app_id).await {
            tracing::warn!("Failed to clean up domain binding for {app_id}: {e}");
        }
    }

    // Log out Tailscale sidecar so the machine is removed from tailnet (best-effort)
    crate::tailscale::logout_sidecar(app_id).await;

    // Try to bring down containers and remove named volumes; ignore errors (may already be stopped)
    let _ = compose::run(
        &compose_cmd,
        &svc_dir,
        &["down", "--remove-orphans", "--volumes"],
    )
    .await;

    // Warn about external storage paths that will be left intact
    for (name, path) in &state.storage_paths {
        if !path.starts_with(&svc_dir.to_string_lossy().to_string()) {
            tracing::info!("Keeping storage data for '{name}' at: {path}");
        }
    }

    // A backup may have written its status since the state was read.
    let _lock = crate::backup::STATE_PERSIST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let state = config::load_app_state(base, app_id).unwrap_or(state);
    keep_removed_app(base, app_id, state)
}

/// What MyGround writes into an app's folder besides `state.toml`.
const GENERATED_FILES: [&str; 5] = [
    "docker-compose.yml",
    ".env",
    "ts-sidecar.env",
    "ts-serve.json",
    "vpn-sidecar.env",
];

/// Delete the files MyGround generated for a removed app and mark its state not
/// installed. Anything else in its folder may be user data (with the setup
/// wizard's default storage, volumes sit right next to the compose file), so it
/// stays. So does the state: the backup jobs and restic password keep its
/// snapshots readable, and its install env (database passwords baked into the
/// kept data) is what a reinstall reuses.
fn keep_removed_app(
    base: &Path,
    app_id: &str,
    mut state: InstalledAppState,
) -> Result<(), AppError> {
    let svc_dir = config::app_dir(base, app_id);
    for name in GENERATED_FILES {
        let path = svc_dir.join(name);
        // Best-effort. Docker makes an empty folder for a missing file it mounts.
        let _ = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path));
    }
    state.installed = false;
    state.port = None;
    state.domain = None;
    // A removed app's backups aren't scheduled or recovered, so a "running"
    // left now would block Forget for good. A backup still finishing (its
    // restic container outlives `compose down`) overwrites this when done.
    for job in &mut state.backup_jobs {
        if job.last_status.as_deref() == Some("running") {
            job.last_status = Some("failed".to_string());
            job.last_error = Some("Interrupted (app removed)".to_string());
        }
    }
    config::save_app_state(base, app_id, &state)
}

/// What [`purge_app`] left behind.
#[derive(Debug, Default)]
pub struct Purged {
    /// Its storage folders left in place: picked by the user, its old default
    /// folder after a move, or one holding a folder of the user's.
    pub kept_folders: Vec<String>,
    /// Its folders in the default storage location (outside its app folder),
    /// deleted with it.
    pub deleted_folders: Vec<String>,
    /// The backup passwords the app's snapshots were encrypted with: they
    /// can't be read without them now.
    pub backup_passwords: Vec<String>,
}

/// Forget an app: remove it if it is installed, then delete everything Remove
/// keeps (state with its passwords and backup jobs, and its data in MyGround's
/// folders), so a reinstall starts fresh. Folders the user picked for its data
/// are left in place; snapshots in the backup repositories are not touched.
pub async fn purge_app(
    base: &Path,
    registry: &HashMap<String, AppDefinition>,
    app_id: &str,
) -> Result<Purged, AppError> {
    config::validate_app_id(app_id)?;
    let svc_dir = config::app_dir(base, app_id);
    let state_path = svc_dir.join("state.toml");
    if !state_path.exists() {
        return Err(AppError::NotInstalled(app_id.to_string()));
    }
    // It may hold the only copy of the backup password, so it isn't deleted unseen.
    let st = config::load_app_state(base, app_id).map_err(|e| {
        AppError::Invalid(format!(
            "{app_id}'s saved settings can't be read ({e}), so nothing was deleted. \
             {} may hold the only copy of its backup password: fix it, or keep a \
             copy before deleting it yourself.",
            state_path.display()
        ))
    })?;

    // A running backup reads the folders a purge deletes. (A server crash
    // leaves "running" until the next start marks it failed; Remove clears it.)
    if st.installed
        && st
            .backup_jobs
            .iter()
            .any(|j| j.last_status.as_deref() == Some("running"))
    {
        return Err(AppError::Invalid(format!(
            "A backup of {app_id} is running, so nothing was deleted. Try again once it's done \
             (if MyGround stopped during a backup, start it and let the backup it resumes finish)."
        )));
    }

    // Folders are compared through symlinks where they exist.
    let canon = |p: std::path::PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    let norm = |p: &str| {
        let p = config::expand_tilde(p).replace("//", "/");
        canon(std::path::PathBuf::from(p.trim_end_matches('/')))
    };

    // Its data in MyGround's folders goes; folders the user picked stay.
    let mut purged = Purged::default();
    let mut doomed = Vec::new();
    let def_id = st.definition_id.as_deref().unwrap_or(app_id);
    let global = config::load_global_config(base).unwrap_or_default();
    let def = registry.get(def_id);
    if def.is_none() {
        // No longer in the catalogue: its folders can't be told apart, so all stay.
        purged.kept_folders = st
            .storage_paths
            .values()
            .map(|p| p.trim_end_matches('/').to_string())
            .filter(|p| !Path::new(p).starts_with(&svc_dir))
            .collect();
    }
    if let Some(def) = def {
        let paths = config::resolve_storage_paths(base, app_id, def, &global, &st);
        let defaults =
            config::resolve_storage_paths(base, app_id, def, &global, &Default::default());
        for vol in &def.storage {
            let key = format!("STORAGE_{}", vol.name);
            let trim = |p: &String| std::path::PathBuf::from(p.trim_end_matches('/'));
            let (Some(path), Some(default)) = (paths.get(&key), defaults.get(&key)) else {
                continue;
            };
            let (path, default) = (trim(path), trim(default));
            let outside = |p: &std::path::PathBuf| !p.starts_with(&svc_dir);
            if path == default {
                // `<default storage path>/<app id>/<volume>`: MyGround's own.
                if outside(&default) {
                    doomed.push(default);
                }
                continue;
            }
            // Named differently from the default, it was picked: it stays,
            // even when a symlink makes it the same place.
            if outside(&path) {
                purged
                    .kept_folders
                    .push(path.to_string_lossy().into_owned());
            }
            // Its default folder may hold what it had before it was moved (a
            // reinstall with defaults would pick that up), or be someone
            // else's: it stays, and is named.
            let (cpath, cdefault) = (canon(path.clone()), canon(default.clone()));
            let overlaps = cpath.starts_with(&cdefault) || cdefault.starts_with(&cpath);
            if outside(&default) && default.exists() && !overlaps {
                purged
                    .kept_folders
                    .push(default.to_string_lossy().into_owned());
            }
        }
        // Folders of volumes the catalogue no longer has stay, and are named.
        for (name, p) in &st.storage_paths {
            let p = p.trim_end_matches('/');
            if !def.storage.iter().any(|v| &v.name == name) && !Path::new(p).starts_with(&svc_dir) {
                purged.kept_folders.push(p.to_string());
            }
        }
    }

    // A folder it keeps is never deleted, also through a symlink or under
    // another volume's name; nor is a folder of the user's that it mounts
    // (extra folders, path settings such as a media folder) and that sits
    // inside one about to go. Whatever stays for that is named.
    let kept: Vec<std::path::PathBuf> = purged.kept_folders.iter().map(|p| norm(p)).collect();
    let mounted: Vec<std::path::PathBuf> = st
        .extra_folders
        .iter()
        .map(|f| &f.host_path)
        .chain(
            st.env_overrides
                .values()
                .filter(|v| v.starts_with('/') || v.starts_with('~')),
        )
        .map(|p| norm(p))
        .filter(|p| p.components().count() > 1) // never `/` itself
        .collect();
    let (stay, go): (Vec<_>, Vec<_>) = doomed.into_iter().partition(|d| {
        let d = canon(d.clone());
        kept.iter().any(|k| k.starts_with(&d) || d.starts_with(k))
            || mounted.iter().any(|m| m.starts_with(&d))
    });
    doomed = go;
    for d in stay {
        let d = d.to_string_lossy().into_owned();
        if !purged.kept_folders.contains(&d) {
            purged.kept_folders.push(d);
        }
    }

    // Never delete a folder another app uses, or one its local backups live in.
    doomed.push(svc_dir.clone());
    let ours: Vec<std::path::PathBuf> = doomed.iter().cloned().map(canon).collect();
    // A restic repository on disk (any job not on S3, also another app's) is
    // never touched: not when it lies in a folder about to go, nor its own
    // folders (`data` holds every snapshot) when a volume shares the name.
    const RESTIC: [&str; 6] = ["config", "data", "index", "keys", "locks", "snapshots"];
    let mut repos = Vec::new();
    for (owner, owner_st) in config::list_app_states(base) {
        for job in &owner_st.backup_jobs {
            let dest = crate::backup::resolve_job_destination(
                job,
                &owner,
                &global,
                owner_st.backup_password.as_deref(),
            );
            let shown = dest.repository.unwrap_or_default();
            let shown = shown.trim_end_matches('/').to_string();
            if !shown.is_empty() && !shown.starts_with("s3:") {
                repos.push((owner.clone(), norm(&shown), shown));
            }
        }
    }
    for (owner, repo, shown) in &repos {
        let hits_repo = |d: &std::path::PathBuf| {
            repo.starts_with(d)
                || d.strip_prefix(repo).is_ok_and(|rest| {
                    rest.components()
                        .next()
                        .is_some_and(|c| RESTIC.iter().any(|r| c.as_os_str() == *r))
                })
        };
        // A file: apps such as Sonarr have a `config` volume folder.
        if is_file_or_unknown(&repo.join("config")) && ours.iter().any(hits_repo) {
            return Err(AppError::Invalid(format!(
                "{owner}'s backups are stored in {shown}, and deleting {app_id}'s data \
                 folders would delete them too, so nothing was deleted. To forget it \
                 anyway, move that backup repository elsewhere first."
            )));
        }
    }
    // A repository no job points to any more (a forgotten app's, a deleted
    // job's) still holds snapshots someone may have the password for.
    let is_repo = |p: &Path| is_file_or_unknown(&p.join("config")) && p.join("keys").is_dir();
    for d in &ours {
        let in_repo = d.parent().is_some_and(is_repo)
            && d.file_name()
                .is_some_and(|n| RESTIC.iter().any(|r| n == *r));
        if is_repo(d) || in_repo {
            return Err(AppError::Invalid(format!(
                "{} holds a backup repository, and deleting {app_id}'s data folders \
                 would delete it too, so nothing was deleted. To forget it anyway, \
                 move that backup repository elsewhere first.",
                if in_repo { d.parent().unwrap_or(d) } else { d }.display()
            )));
        }
    }
    // An app whose settings can't be read might use one of them.
    let apps_dir = base.join("apps");
    for entry in std::fs::read_dir(&apps_dir).into_iter().flatten().flatten() {
        let other_id = entry.file_name().to_string_lossy().into_owned();
        if other_id != app_id
            && entry.path().join("state.toml").exists()
            && config::load_app_state(base, &other_id).is_err()
        {
            return Err(AppError::Invalid(format!(
                "{other_id}'s saved settings can't be read, so it can't be told whether \
                 it uses {app_id}'s folders. Nothing was deleted."
            )));
        }
    }
    for (other_id, other) in config::list_app_states(base) {
        if other_id == app_id {
            continue;
        }
        let used = other
            .storage_paths
            .values()
            .chain(other.extra_folders.iter().map(|f| &f.host_path))
            .chain(
                other
                    .env_overrides
                    .values()
                    .filter(|v| v.starts_with('/') || v.starts_with('~')),
            );
        for path in used {
            let path = norm(path);
            if let Some(ours) = ours.iter().find(|d| path.starts_with(d)) {
                return Err(AppError::Invalid(format!(
                    "{other_id} uses {}, so nothing of {app_id} was deleted",
                    ours.display()
                )));
            }
        }
    }
    doomed.pop();

    for pw in st
        .backup_jobs
        .iter()
        .filter_map(|j| j.password.as_ref())
        .chain(st.backup_password.as_ref())
    {
        if !purged.backup_passwords.contains(pw) {
            purged.backup_passwords.push(pw.clone());
        }
    }

    purged.deleted_folders = doomed
        .iter()
        .filter(|d| std::fs::symlink_metadata(d).is_ok())
        .map(|d| d.to_string_lossy().into_owned())
        .collect();

    if st.installed {
        remove_app(base, app_id).await?;
    }
    // Data first, state (the backup password) last: a failed purge keeps it.
    for path in &doomed {
        remove_tree(path).await?;
        if let Some(app_folder) = path.parent() {
            let _ = std::fs::remove_dir(app_folder); // only once empty
        }
    }
    let entries = std::fs::read_dir(&svc_dir).map_err(|e| AppError::Io(e.to_string()))?;
    for entry in entries.flatten() {
        if entry.file_name() != "state.toml" {
            remove_tree(&entry.path()).await?;
        }
    }
    remove_tree(&svc_dir).await?;
    Ok(purged)
}

/// A file is there, or it can't be told (so whatever it guards stays).
fn is_file_or_unknown(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(m) => m.is_file(),
        Err(e) => !matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        ),
    }
}

/// Delete a file or folder, falling back to a throwaway container for files
/// an app's containers wrote as root.
async fn remove_tree(path: &Path) -> Result<(), AppError> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    // A photo library takes a while: off the async workers.
    let owned = path.to_path_buf();
    let removed = tokio::task::spawn_blocking(move || {
        if meta.is_dir() {
            std::fs::remove_dir_all(&owned)
        } else {
            std::fs::remove_file(&owned)
        }
    })
    .await;
    if matches!(removed, Ok(Ok(()))) {
        return Ok(());
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let _ = tokio::process::Command::new("docker")
            .arg("run")
            .arg("--rm")
            .arg("-v")
            .arg(format!("{}:/p", parent.display()))
            .args(["--entrypoint", "rm", crate::backup::RESTIC_IMAGE, "-rf"])
            .arg(Path::new("/p").join(name))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    if std::fs::symlink_metadata(path).is_ok() {
        return Err(AppError::Io(format!("Could not delete {}", path.display())));
    }
    Ok(())
}

/// Nuke everything: stop all apps, remove all containers, delete all data.
pub async fn nuke_all(base: &Path) -> Vec<String> {
    let mut actions = Vec::new();

    // Clean up Tailscale exit node
    let exit_actions = crate::tailscale::cleanup_exit_node(base).await;
    actions.extend(exit_actions);

    // Clean up old TSDProxy if it exists (migration leftovers)
    let ts_actions = crate::tailscale::cleanup_tsdproxy(base).await;
    actions.extend(ts_actions);

    // Clean up Cloudflare tunnel
    let cf_actions = crate::cloudflare::cleanup_cloudflared(base).await;
    actions.extend(cf_actions);

    let installed = config::list_installed_apps(base);
    if let Ok(compose_cmd) = compose::detect_command().await {
        for id in &installed {
            let svc_dir = config::app_dir(base, id);
            if svc_dir.join("docker-compose.yml").exists() {
                crate::tailscale::logout_sidecar(id).await;
                let result = compose::run(
                    &compose_cmd,
                    &svc_dir,
                    &["down", "--remove-orphans", "--volumes"],
                )
                .await;
                match result {
                    Ok(_) => actions.push(format!("Stopped and removed containers for {id}")),
                    Err(e) => actions.push(format!("Warning: compose down for {id}: {e}")),
                }
            }
        }
    }

    // Force-remove any straggling myground-* containers
    let filter = format!("name={}", crate::docker::CONTAINER_PREFIX);
    if let Ok(output) = tokio::process::Command::new("docker")
        .args(["ps", "-a", "--filter", &filter, "--format", "{{.Names}}"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
    {
        let names = String::from_utf8_lossy(&output.stdout);
        for name in names.lines().filter(|n| !n.is_empty()) {
            let _ = tokio::process::Command::new("docker")
                .args(["rm", "-f", name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .await;
            actions.push(format!("Removed straggling container: {name}"));
        }
    }

    // Remove the entire data directory
    if base.exists() {
        match std::fs::remove_dir_all(base) {
            Ok(()) => actions.push(format!("Removed data directory: {}", base.display())),
            Err(e) => actions.push(format!("Warning: failed to remove {}: {e}", base.display())),
        }
    }

    actions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::dummy_app_def;

    #[test]
    fn used_ports_returns_empty_when_no_apps() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();
        assert!(used_ports(base).is_empty());
    }

    #[test]
    fn used_ports_includes_installed_app_ports() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();

        let state = config::InstalledAppState {
            installed: true,
            port: Some(9005),
            ..Default::default()
        };
        config::save_app_state(base, "whoami", &state).unwrap();

        let ports = used_ports(base);
        assert!(ports.contains(&9005));
    }

    #[test]
    fn allocate_port_returns_first_free_in_range() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();
        let port = allocate_port_with(base, |_| false).unwrap();
        assert_eq!(port, PORT_RANGE_START);
    }

    #[test]
    fn allocate_port_skips_host_bound_ports() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();
        let port = allocate_port_with(base, |p| p <= PORT_RANGE_START + 1).unwrap();
        assert_eq!(port, PORT_RANGE_START + 2);
    }

    #[test]
    fn allocate_port_errors_when_range_exhausted() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();
        assert!(matches!(
            allocate_port_with(base, |_| true),
            Err(AppError::Invalid(_))
        ));
    }

    #[test]
    fn is_port_bound_detects_listener() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(is_port_bound(port));
    }

    #[test]
    fn allocate_port_skips_used_ports() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();

        let state = config::InstalledAppState {
            installed: true,
            port: Some(9000),
            ..Default::default()
        };
        config::save_app_state(base, "test", &state).unwrap();

        let port = allocate_port_with(base, |_| false).unwrap();
        assert_eq!(port, 9001);
    }

    #[test]
    fn next_instance_id_returns_base_when_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();

        assert_eq!(next_instance_id(base, "filebrowser"), "filebrowser");
    }

    #[test]
    fn next_instance_id_returns_dash_2_when_installed() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();

        let state = config::InstalledAppState {
            installed: true,
            ..Default::default()
        };
        config::save_app_state(base, "filebrowser", &state).unwrap();

        assert_eq!(next_instance_id(base, "filebrowser"), "filebrowser-2");
    }

    #[test]
    fn auto_display_name_base_returns_none() {
        assert_eq!(
            auto_display_name("filebrowser", "filebrowser", "File Browser"),
            None
        );
    }

    #[test]
    fn auto_display_name_instance_returns_suffixed() {
        assert_eq!(
            auto_display_name("filebrowser", "filebrowser-2", "File Browser"),
            Some("File Browser 2".to_string())
        );
        assert_eq!(
            auto_display_name("filebrowser", "filebrowser-3", "File Browser"),
            Some("File Browser 3".to_string())
        );
    }

    #[test]
    fn auto_display_name_unrelated_returns_none() {
        assert_eq!(auto_display_name("immich", "filebrowser-2", "Immich"), None);
    }

    #[test]
    fn resolve_instance_id_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();

        let result = resolve_instance_id(base, "whoami").unwrap();
        assert_eq!(result, "whoami");
    }

    #[test]
    fn resolve_instance_id_increments() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();

        let result = resolve_instance_id(base, "whoami").unwrap();
        assert_eq!(result, "whoami");

        let state = config::InstalledAppState {
            installed: true,
            ..Default::default()
        };
        config::save_app_state(base, "whoami", &state).unwrap();

        let result = resolve_instance_id(base, "whoami").unwrap();
        assert_eq!(result, "whoami-2");
    }

    #[test]
    fn lookup_definition_direct_hit() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();

        let mut registry = HashMap::new();
        let def = dummy_app_def("whoami", "", HashMap::new(), Vec::new());
        registry.insert("whoami".to_string(), def);

        let result = lookup_definition("whoami", &registry, base);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().metadata.id, "whoami");
    }

    #[test]
    fn lookup_definition_via_parent() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();

        let mut registry = HashMap::new();
        let def = dummy_app_def("filebrowser", "", HashMap::new(), Vec::new());
        registry.insert("filebrowser".to_string(), def);

        let state = config::InstalledAppState {
            installed: true,
            definition_id: Some("filebrowser".to_string()),
            ..Default::default()
        };
        config::save_app_state(base, "filebrowser-2", &state).unwrap();

        let result = lookup_definition("filebrowser-2", &registry, base);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().metadata.id, "filebrowser");
    }

    #[test]
    fn lookup_definition_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();
        let registry = HashMap::new();

        let result = lookup_definition("nonexistent", &registry, base);
        assert!(result.is_err());
    }

    fn public_url_render(cf_enabled: bool, subdomain: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();
        let cf = config::CloudflareConfig {
            enabled: cf_enabled,
            ..Default::default()
        };
        config::save_cloudflare_config(base, &cf).unwrap();
        // Tailscale gives a deterministic fallback address (server IP varies by host).
        let ts = config::TailscaleConfig {
            enabled: true,
            tailnet: Some("tail1.ts.net".to_string()),
            ..Default::default()
        };
        config::save_tailscale_config(base, &ts).unwrap();
        let state = InstalledAppState {
            installed: true,
            port: Some(9100),
            domain: Some(config::DomainBinding {
                subdomain: subdomain.to_string(),
                zone_id: "z".to_string(),
                zone_name: "example.com".to_string(),
                dns_record_id: None,
            }),
            ..Default::default()
        };
        config::save_app_state(base, "web", &state).unwrap();
        std::fs::create_dir_all(config::app_dir(base, "web")).unwrap();
        let def = dummy_app_def(
            "web",
            "services:\n  web:\n    image: x\n    environment:\n      ONE: \"${APP_PUBLIC_URL}\"\n      ALL: \"${APP_PUBLIC_URLS}\"\n",
            HashMap::new(),
            Vec::new(),
        );
        let svc_dir = regenerate_compose(base, "web", &def, &state).unwrap();
        // Sidecar injection re-serializes the YAML, which drops the quotes.
        std::fs::read_to_string(svc_dir.join("docker-compose.yml"))
            .unwrap()
            .replace('"', "")
    }

    #[test]
    fn public_url_prefers_bound_cloudflare_domain() {
        let yaml = public_url_render(true, "docs");
        assert!(yaml.contains("ONE: https://docs.example.com\n"), "{yaml}");
        assert!(
            yaml.contains("ALL: https://docs.example.com,https://myground-web.tail1.ts.net\n"),
            "{yaml}"
        );
    }

    #[test]
    fn public_url_apex_domain() {
        let yaml = public_url_render(true, "");
        assert!(yaml.contains("ONE: https://example.com\n"), "{yaml}");
    }

    #[test]
    fn public_url_ignores_domain_while_cloudflare_disabled() {
        let yaml = public_url_render(false, "docs");
        assert!(!yaml.contains("example.com"), "{yaml}");
        assert!(
            yaml.contains("ONE: https://myground-web.tail1.ts.net\n"),
            "{yaml}"
        );
        assert!(
            yaml.contains("ALL: https://myground-web.tail1.ts.net\n"),
            "{yaml}"
        );
    }

    #[test]
    fn uses_public_url_matches_list_form() {
        let def = dummy_app_def("a", "X: ${APP_PUBLIC_URLS}", HashMap::new(), Vec::new());
        assert!(uses_public_url(&def));
        let def = dummy_app_def("a", "X: ${SERVER_IP}", HashMap::new(), Vec::new());
        assert!(!uses_public_url(&def));
    }

    #[test]
    fn install_keeps_a_password_with_quotes_intact() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let pw = r#"p"a\ss'w #d$"#;
        let vars = HashMap::from([
            ("GROCERIES_ADMIN_USER".to_string(), "admin".to_string()),
            ("GROCERIES_ADMIN_PASSWORD".to_string(), pw.to_string()),
        ]);
        install_app_setup(
            dir.path(),
            &registry,
            "groceries",
            None,
            Some(&vars),
            None,
            None,
        )
        .unwrap();
        let svc_dir = config::app_dir(dir.path(), "groceries");
        let yaml = std::fs::read_to_string(svc_dir.join("docker-compose.yml")).unwrap();
        let doc: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let got = &doc["services"]["groceries"]["environment"]["ADMIN_PASSWORD"];
        assert_eq!(got.as_str(), Some(pw.replace('$', "$$").as_str()));
        let env = std::fs::read_to_string(svc_dir.join(".env")).unwrap();
        assert!(
            env.contains(r#"GROCERIES_ADMIN_PASSWORD="p\"a\\ss'w #d\$""#),
            "{env}"
        );
    }

    /// The setup wizard installs into `<data dir>/apps/<id>` by default.
    #[test]
    fn remove_keeps_data_stored_inside_the_app_folder() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let svc_dir = config::app_dir(base, "immich");
        // tempdirs are under a path `validate_storage_path` refuses on Linux,
        // so the wizard's path is set on the global config instead.
        config::save_global_config(
            base,
            &config::GlobalConfig {
                default_storage_path: Some(base.join("apps").to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .unwrap();
        let vars = HashMap::from([("IMMICH_DB_PASSWORD".to_string(), "pw".to_string())]);
        install_app_setup(base, &registry, "immich", None, Some(&vars), None, None).unwrap();
        let st = config::load_app_state(base, "immich").unwrap();
        let library = std::path::PathBuf::from(&st.storage_paths["library"]);
        assert_eq!(library, svc_dir.join("library"));
        std::fs::write(library.join("photo.jpg"), "jpg").unwrap();
        // Where the data was before its storage folder was changed.
        let old = svc_dir.join("old-library");
        std::fs::create_dir(&old).unwrap();
        for name in GENERATED_FILES {
            std::fs::write(svc_dir.join(name), "x").unwrap();
        }

        keep_removed_app(base, "immich", st).unwrap();
        assert!(library.join("photo.jpg").exists(), "data stays");
        assert!(old.exists(), "data in a former storage folder stays");
        for name in GENERATED_FILES {
            assert!(!svc_dir.join(name).exists(), "{name}");
        }
    }

    #[test]
    fn remove_keeps_backups_and_reinstall_reuses_the_kept_env() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let install = |pw: &str| {
            let vars = HashMap::from([("IMMICH_DB_PASSWORD".to_string(), pw.to_string())]);
            install_app_setup(base, &registry, "immich", None, Some(&vars), None, None).unwrap()
        };
        install("first-password");
        let mut st = config::load_app_state(base, "immich").unwrap();
        st.backup_jobs = vec![crate::testutil::dummy_backup_job("job1")];
        st.backup_password = Some("restic-pw".to_string());
        st.lan_accessible = true;
        st.tailscale_hostname = Some("photos".to_string());
        config::save_app_state(base, "immich", &st).unwrap();
        let svc_dir = config::app_dir(base, "immich");
        let library = std::path::PathBuf::from(&st.storage_paths["library"]);
        std::fs::write(library.join("photo.jpg"), "jpg").unwrap();

        keep_removed_app(base, "immich", st).unwrap();
        assert!(!svc_dir.join("docker-compose.yml").exists());
        assert!(!svc_dir.join(".env").exists());
        assert!(library.join("photo.jpg").exists(), "data stays");
        let kept = config::load_app_state(base, "immich").unwrap();
        assert!(!kept.installed);
        assert_eq!(kept.backup_jobs.len(), 1);
        assert_eq!(kept.backup_password.as_deref(), Some("restic-pw"));
        assert!(config::list_installed_apps(base).is_empty());
        assert_eq!(config::list_apps_with_backups(base).len(), 1);

        // The install modal always sends a fresh password.
        let again = install("second-password");
        assert_eq!(again.instance_id, "immich");
        let st = config::load_app_state(base, "immich").unwrap();
        assert!(st.installed);
        assert_eq!(st.env_overrides["IMMICH_DB_PASSWORD"], "first-password");
        assert_eq!(st.backup_jobs.len(), 1);
        assert_eq!(st.backup_password.as_deref(), Some("restic-pw"));
        assert_eq!(st.storage_paths["library"], library.to_string_lossy());
        let env = std::fs::read_to_string(svc_dir.join(".env")).unwrap();
        assert!(env.contains("first-password"), "{env}");
        assert!(st.lan_accessible, "LAN Access stays on");
        assert_eq!(st.tailscale_hostname.as_deref(), Some("photos"));
        let compose = std::fs::read_to_string(svc_dir.join("docker-compose.yml")).unwrap();
        assert!(compose.contains("0.0.0.0:"), "{compose}");
    }

    #[test]
    fn reinstall_keeps_tailscale_and_gpu_settings() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::ensure_data_dir(base).unwrap();
        let ts = config::TailscaleConfig {
            enabled: true,
            tailnet: Some("tail1.ts.net".to_string()),
            ..Default::default()
        };
        config::save_tailscale_config(base, &ts).unwrap();
        let def = dummy_app_def(
            "web",
            "services:\n  web:\n    image: x\n    environment:\n      ONE: \"${APP_PUBLIC_URL}\"\n",
            HashMap::new(),
            Vec::new(),
        );
        let registry = HashMap::from([("web".to_string(), def)]);
        install_app_setup(base, &registry, "web", None, None, None, None).unwrap();
        let mut st = config::load_app_state(base, "web").unwrap();
        st.tailscale_hostname = Some("docs".to_string());
        st.gpu_mode = Some(config::GpuMode::Nvidia);
        keep_removed_app(base, "web", st).unwrap();

        install_app_setup(base, &registry, "web", None, None, None, None).unwrap();
        let st = config::load_app_state(base, "web").unwrap();
        assert_eq!(st.tailscale_hostname.as_deref(), Some("docs"));
        assert!(matches!(st.gpu_mode, Some(config::GpuMode::Nvidia)));
        // The install-time public URL uses the kept hostname, not the default.
        let yaml = std::fs::read_to_string(config::app_dir(base, "web").join("docker-compose.yml"))
            .unwrap()
            .replace('"', "");
        assert!(yaml.contains("ONE: https://docs.tail1.ts.net\n"), "{yaml}");
    }

    #[test]
    fn reinstall_takes_a_new_hashed_admin_token() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let install = |token: &str| {
            let vars = HashMap::from([("ADMIN_TOKEN".to_string(), token.to_string())]);
            install_app_setup(
                base,
                &registry,
                "vaultwarden",
                None,
                Some(&vars),
                None,
                None,
            )
            .unwrap();
            config::load_app_state(base, "vaultwarden")
                .unwrap()
                .env_overrides["ADMIN_TOKEN"]
                .clone()
        };
        let first = install("first-token");
        let st = config::load_app_state(base, "vaultwarden").unwrap();
        keep_removed_app(base, "vaultwarden", st).unwrap();
        let second = install("second-token");
        assert_ne!(first, second);
        use argon2::PasswordVerifier;
        let hash = argon2::PasswordHash::new(&second).unwrap();
        assert!(
            argon2::Argon2::default()
                .verify_password(b"second-token", &hash)
                .is_ok(),
            "the token the user was just shown must work"
        );
    }

    #[test]
    fn reinstall_into_a_new_folder_takes_the_new_password() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let vars = |pw: &str| HashMap::from([("IMMICH_DB_PASSWORD".to_string(), pw.to_string())]);
        install_app_setup(
            base,
            &registry,
            "immich",
            None,
            Some(&vars("old")),
            None,
            None,
        )
        .unwrap();
        let st = config::load_app_state(base, "immich").unwrap();
        keep_removed_app(base, "immich", st).unwrap();
        let fresh = base.join("fresh");
        std::fs::create_dir_all(&fresh).unwrap();
        install_app_setup(
            base,
            &registry,
            "immich",
            Some(&fresh.to_string_lossy()),
            Some(&vars("new")),
            None,
            None,
        )
        .unwrap();
        let st = config::load_app_state(base, "immich").unwrap();
        assert_eq!(st.env_overrides["IMMICH_DB_PASSWORD"], "new");
    }

    #[tokio::test]
    async fn purge_deletes_what_remove_kept_and_reinstall_starts_fresh() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let vars = |pw: &str| HashMap::from([("IMMICH_DB_PASSWORD".to_string(), pw.to_string())]);
        install_app_setup(
            base,
            &registry,
            "immich",
            None,
            Some(&vars("old")),
            None,
            None,
        )
        .unwrap();
        let mut st = config::load_app_state(base, "immich").unwrap();
        st.backup_jobs = vec![crate::testutil::dummy_backup_job("job1")];
        st.backup_password = Some("restic-pw".to_string());
        let library = config::app_dir(base, "immich").join("volumes/library");
        std::fs::create_dir_all(&library).unwrap();
        std::fs::write(library.join("photo.jpg"), "jpg").unwrap();
        keep_removed_app(base, "immich", st).unwrap();

        let purged = purge_app(base, &registry, "immich").await.unwrap();
        assert_eq!(purged.backup_passwords, ["restic-pw"]);
        assert!(purged.kept_folders.is_empty());
        assert!(!config::app_dir(base, "immich").exists());
        assert!(config::list_app_states(base).is_empty());

        install_app_setup(
            base,
            &registry,
            "immich",
            None,
            Some(&vars("new")),
            None,
            None,
        )
        .unwrap();
        let st = config::load_app_state(base, "immich").unwrap();
        assert_eq!(st.env_overrides["IMMICH_DB_PASSWORD"], "new");
        assert!(st.backup_jobs.is_empty());
        assert!(st.backup_password.is_none());
        assert!(!library.join("photo.jpg").exists());
    }

    #[tokio::test]
    async fn purge_deletes_default_storage_folders_but_keeps_picked_ones() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let shared = base.join("disk");
        let global = config::GlobalConfig {
            default_storage_path: Some(shared.to_string_lossy().into_owned()),
            ..Default::default()
        };
        config::save_global_config(base, &global).unwrap();
        let vars = |pw: &str| HashMap::from([("IMMICH_DB_PASSWORD".to_string(), pw.to_string())]);
        install_app_setup(
            base,
            &registry,
            "immich",
            None,
            Some(&vars("old")),
            None,
            None,
        )
        .unwrap();
        let mut st = config::load_app_state(base, "immich").unwrap();
        let db = std::path::PathBuf::from(&st.storage_paths["postgres"]);
        assert!(db.starts_with(shared.join("immich")), "{}", db.display());
        std::fs::write(db.join("PG_VERSION"), "18").unwrap();
        // The user moved the library to a disk of their own.
        let picked = base.join("photos/library");
        std::fs::create_dir_all(&picked).unwrap();
        std::fs::write(picked.join("photo.jpg"), "jpg").unwrap();
        st.storage_paths
            .insert("library".into(), format!("{}/", picked.display()));
        keep_removed_app(base, "immich", st).unwrap();
        // Another app's data next to it stays.
        std::fs::create_dir_all(shared.join("jellyfin")).unwrap();

        let purged = purge_app(base, &registry, "immich").await.unwrap();
        // The library's old default folder may hold what it had before the
        // move, or be someone else's: it stays too, and is named.
        let old_library = shared.join("immich/library");
        assert_eq!(
            purged.kept_folders,
            [picked.to_string_lossy(), old_library.to_string_lossy()]
        );
        assert!(purged.backup_passwords.is_empty());
        assert!(picked.join("photo.jpg").exists());
        assert!(old_library.exists());
        assert!(!shared.join("immich/postgres").exists());
        let db_folder = db.to_string_lossy().trim_end_matches('/').to_string();
        assert!(purged.deleted_folders.contains(&db_folder), "{purged:?}");
        assert!(shared.join("jellyfin").exists());

        // A reinstall lands in the same default folders, now empty, with the new password.
        install_app_setup(
            base,
            &registry,
            "immich",
            None,
            Some(&vars("new")),
            None,
            None,
        )
        .unwrap();
        let st = config::load_app_state(base, "immich").unwrap();
        assert_eq!(st.env_overrides["IMMICH_DB_PASSWORD"], "new");
        assert!(!db.join("PG_VERSION").exists());
    }

    #[tokio::test]
    async fn purge_refuses_a_folder_another_app_uses() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let vars = HashMap::from([("IMMICH_DB_PASSWORD".to_string(), "pw".to_string())]);
        install_app_setup(base, &registry, "immich", None, Some(&vars), None, None).unwrap();
        let st = config::load_app_state(base, "immich").unwrap();
        let library = st.storage_paths["library"].clone();
        keep_removed_app(base, "immich", st).unwrap();
        let reader = InstalledAppState {
            installed: true,
            extra_folders: vec![config::ExtraFolder {
                container_path: "/photos".into(),
                host_path: library.clone(),
            }],
            ..Default::default()
        };
        config::save_app_state(base, "photoprism", &reader).unwrap();

        let err = purge_app(base, &registry, "immich").await.unwrap_err();
        assert!(err.to_string().contains("photoprism"), "{err}");
        assert!(Path::new(&library).exists());
        assert!(config::app_dir(base, "immich").join("state.toml").exists());
    }

    #[tokio::test]
    async fn purge_refuses_an_unreadable_kept_state() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let app_dir = config::app_dir(base, "immich");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(app_dir.join("state.toml"), "not = [valid").unwrap();
        let err = purge_app(base, &registry, "immich").await.unwrap_err();
        assert!(err.to_string().contains("state.toml"), "{err}");
        let kept = std::fs::read_to_string(app_dir.join("state.toml")).unwrap();
        assert_eq!(kept, "not = [valid");
    }

    /// Default storage and default local backups both on `<base>/hdd`.
    fn same_disk(base: &Path) -> String {
        let hdd = base.join("hdd").to_string_lossy().into_owned();
        let global = config::GlobalConfig {
            default_storage_path: Some(hdd.clone()),
            default_local_destination: Some(config::BackupConfig {
                repository: Some(hdd.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        config::save_global_config(base, &global).unwrap();
        hdd
    }

    #[tokio::test]
    async fn purge_keeps_a_repo_that_shares_its_folder() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let hdd = Path::new(&same_disk(base)).to_path_buf();
        let vars = HashMap::from([("IMMICH_DB_PASSWORD".to_string(), "pw".to_string())]);
        install_app_setup(base, &registry, "immich", None, Some(&vars), None, None).unwrap();
        let mut st = config::load_app_state(base, "immich").unwrap();
        st.backup_jobs = vec![crate::testutil::dummy_backup_job("job1")];
        st.backup_jobs[0].repository = None;
        keep_removed_app(base, "immich", st).unwrap();
        // The repository is <hdd>/immich, next to the data folders.
        std::fs::write(hdd.join("immich/config"), "restic").unwrap();
        std::fs::create_dir_all(hdd.join("immich/data/00")).unwrap();

        let purged = purge_app(base, &registry, "immich").await.unwrap();
        assert!(!hdd.join("immich/library").exists());
        assert!(hdd.join("immich/config").exists());
        assert!(hdd.join("immich/data/00").exists());
        let library = hdd.join("immich/library").to_string_lossy().into_owned();
        assert!(purged.deleted_folders.contains(&library), "{purged:?}");
    }

    #[tokio::test]
    async fn purge_refuses_when_a_volume_is_a_restic_folder_of_its_repo() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let hdd = Path::new(&same_disk(base)).to_path_buf();
        // Gitea's one volume is `data`: <hdd>/gitea/data is also the repo's pack folder.
        let mut job = crate::testutil::dummy_backup_job("job1");
        job.repository = None;
        let st = InstalledAppState {
            backup_jobs: vec![job],
            ..Default::default()
        };
        config::save_app_state(base, "gitea", &st).unwrap();
        std::fs::create_dir_all(hdd.join("gitea/data/00")).unwrap();
        std::fs::write(hdd.join("gitea/config"), "restic").unwrap();

        let err = purge_app(base, &registry, "gitea").await.unwrap_err();
        assert!(err.to_string().contains("would delete them too"), "{err}");
        assert!(hdd.join("gitea/data/00").exists());

        // Also for a "remote" job whose repository is a plain folder.
        let mut st = config::load_app_state(base, "gitea").unwrap();
        st.backup_jobs[0].destination_type = "remote".into();
        st.backup_jobs[0].repository = Some(hdd.to_string_lossy().into_owned());
        config::save_app_state(base, "gitea", &st).unwrap();
        assert!(purge_app(base, &registry, "gitea").await.is_err());
        assert!(hdd.join("gitea/data/00").exists());

        // Before the first backup there is no repository to lose.
        std::fs::remove_file(hdd.join("gitea/config")).unwrap();
        purge_app(base, &registry, "gitea").await.unwrap();
    }

    #[tokio::test]
    async fn purge_tells_a_config_volume_from_a_repo() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let hdd = Path::new(&same_disk(base)).to_path_buf();
        let mut job = crate::testutil::dummy_backup_job("job1");
        job.repository = None;
        let st = InstalledAppState {
            backup_jobs: vec![job],
            ..Default::default()
        };
        // <hdd>/sonarr/config is Sonarr's volume folder, not a repo's config file.
        config::save_app_state(base, "sonarr", &st).unwrap();
        std::fs::create_dir_all(hdd.join("sonarr/config")).unwrap();
        purge_app(base, &registry, "sonarr").await.unwrap();
        assert!(!hdd.join("sonarr/config").exists());
    }

    #[tokio::test]
    async fn purge_keeps_a_repo_no_job_points_to() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let hdd = Path::new(&same_disk(base)).to_path_buf();
        // A fresh gitea, no jobs; <hdd>/gitea still holds a forgotten install's repo.
        config::save_app_state(base, "gitea", &InstalledAppState::default()).unwrap();
        std::fs::create_dir_all(hdd.join("gitea/data/00")).unwrap();
        std::fs::create_dir_all(hdd.join("gitea/keys")).unwrap();
        std::fs::write(hdd.join("gitea/config"), "restic").unwrap();

        let err = purge_app(base, &registry, "gitea").await.unwrap_err();
        assert!(
            err.to_string().contains("holds a backup repository"),
            "{err}"
        );
        assert!(hdd.join("gitea/data/00").exists());
    }

    #[tokio::test]
    async fn purge_refuses_when_a_repo_lies_in_its_folders() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let backups = config::app_dir(base, "jellyfin").join("volumes/backups");
        let mut job = crate::testutil::dummy_backup_job("job1");
        job.repository = Some(backups.to_string_lossy().into_owned());
        // Another app's backups, kept in jellyfin's folder.
        let other = InstalledAppState {
            installed: true,
            backup_jobs: vec![job],
            ..Default::default()
        };
        config::save_app_state(base, "immich", &other).unwrap();
        config::save_app_state(base, "jellyfin", &InstalledAppState::default()).unwrap();
        std::fs::create_dir_all(backups.join("immich")).unwrap();
        std::fs::write(backups.join("immich/config"), "restic").unwrap();

        let err = purge_app(base, &registry, "jellyfin").await.unwrap_err();
        assert!(err.to_string().contains("immich's backups"), "{err}");
        assert!(backups.join("immich/config").exists());
    }

    #[tokio::test]
    async fn purge_protects_mounted_folders_inside_its_own_only() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let home = base.join("home");
        let global = config::GlobalConfig {
            default_storage_path: Some(home.join("me/data").to_string_lossy().into_owned()),
            ..Default::default()
        };
        config::save_global_config(base, &global).unwrap();
        let library = home.join("me/data/immich/library");
        let mounted = home.join("me/data/immich/postgres/shared");
        for d in [&library, &mounted] {
            std::fs::create_dir_all(d).unwrap();
        }
        let st = InstalledAppState {
            // A media folder above its data (e.g. `/home`) protects nothing.
            env_overrides: HashMap::from([
                ("MEDIA_PATH".into(), home.to_string_lossy().into_owned()),
                ("ROOT".into(), "/".into()),
            ]),
            // A folder of the user's mounted from inside one is kept, and so is that one.
            extra_folders: vec![config::ExtraFolder {
                container_path: "/shared".into(),
                host_path: mounted.to_string_lossy().into_owned(),
            }],
            ..Default::default()
        };
        config::save_app_state(base, "immich", &st).unwrap();

        let purged = purge_app(base, &registry, "immich").await.unwrap();
        assert!(!library.exists());
        assert!(mounted.exists());
        let postgres = home.join("me/data/immich/postgres");
        assert_eq!(purged.kept_folders, [postgres.to_string_lossy()]);
    }

    #[tokio::test]
    async fn purge_keeps_a_picked_folder_that_is_another_default() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let shared = base.join("disk");
        let global = config::GlobalConfig {
            default_storage_path: Some(shared.to_string_lossy().into_owned()),
            ..Default::default()
        };
        config::save_global_config(base, &global).unwrap();
        // The library was pointed at postgres's default folder, and the
        // ml_cache inside its own default folder.
        let postgres_default = shared.join("immich/postgres");
        let cache = shared.join("immich/ml_cache/sub");
        for d in [&postgres_default, &cache] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("f"), "x").unwrap();
        }
        let st = InstalledAppState {
            storage_paths: HashMap::from([
                ("library".into(), format!("{}/", postgres_default.display())),
                ("ml_cache".into(), format!("{}/", cache.display())),
            ]),
            ..Default::default()
        };
        config::save_app_state(base, "immich", &st).unwrap();

        let purged = purge_app(base, &registry, "immich").await.unwrap();
        assert!(postgres_default.join("f").exists());
        assert!(cache.join("f").exists());
        assert!(purged.deleted_folders.is_empty(), "{purged:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn purge_keeps_a_picked_folder_reached_through_a_symlinked_default() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let real = base.join("real");
        std::fs::create_dir_all(real.join("immich/library")).unwrap();
        std::fs::write(real.join("immich/library/photo.jpg"), "jpg").unwrap();
        std::os::unix::fs::symlink(&real, base.join("link")).unwrap();
        let global = config::GlobalConfig {
            default_storage_path: Some(base.join("link").to_string_lossy().into_owned()),
            ..Default::default()
        };
        config::save_global_config(base, &global).unwrap();
        let st = InstalledAppState {
            storage_paths: HashMap::from([(
                "library".into(),
                format!("{}/", real.join("immich/library").display()),
            )]),
            ..Default::default()
        };
        config::save_app_state(base, "immich", &st).unwrap();

        let purged = purge_app(base, &registry, "immich").await.unwrap();
        assert!(real.join("immich/library/photo.jpg").exists());
        let library = real.join("immich/library").to_string_lossy().into_owned();
        assert!(purged.kept_folders.contains(&library), "{purged:?}");
    }

    #[tokio::test]
    async fn purge_waits_for_a_running_backup() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let mut job = crate::testutil::dummy_backup_job("job1");
        job.last_status = Some("running".into());
        let st = InstalledAppState {
            installed: true,
            backup_jobs: vec![job],
            ..Default::default()
        };
        config::save_app_state(base, "immich", &st).unwrap();
        let err = purge_app(base, &registry, "immich").await.unwrap_err();
        assert!(err.to_string().contains("running"), "{err}");
        assert!(config::app_dir(base, "immich").join("state.toml").exists());

        // Remove clears a backup it cut short, so Forget isn't blocked for good.
        let st = config::load_app_state(base, "immich").unwrap();
        keep_removed_app(base, "immich", st).unwrap();
        let st = config::load_app_state(base, "immich").unwrap();
        assert_eq!(st.backup_jobs[0].last_status.as_deref(), Some("failed"));
        purge_app(base, &registry, "immich").await.unwrap();
    }

    #[tokio::test]
    async fn purge_refuses_while_another_apps_settings_are_unreadable() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        config::save_app_state(base, "immich", &InstalledAppState::default()).unwrap();
        let broken = config::app_dir(base, "jellyfin");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("state.toml"), "not = [valid").unwrap();
        let err = purge_app(base, &registry, "immich").await.unwrap_err();
        assert!(err.to_string().contains("jellyfin"), "{err}");
        assert!(config::app_dir(base, "immich").join("state.toml").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn purge_deletes_a_symlink_not_its_target() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let elsewhere = base.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("keep.txt"), "x").unwrap();
        config::save_app_state(base, "immich", &InstalledAppState::default()).unwrap();
        let volumes = config::app_dir(base, "immich").join("volumes");
        std::fs::create_dir_all(&volumes).unwrap();
        std::os::unix::fs::symlink(&elsewhere, volumes.join("library")).unwrap();

        purge_app(base, &registry, "immich").await.unwrap();
        assert!(!config::app_dir(base, "immich").exists());
        assert!(elsewhere.join("keep.txt").exists());
    }

    #[tokio::test]
    async fn purge_of_an_app_no_longer_in_the_catalogue_keeps_its_folders() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let data = base.join("data/old");
        std::fs::create_dir_all(&data).unwrap();
        // (Also: a volume a catalogue app no longer has stays and is named.)
        let st = InstalledAppState {
            storage_paths: HashMap::from([("data".into(), format!("{}/", data.display()))]),
            ..Default::default()
        };
        config::save_app_state(base, "retired", &st).unwrap();
        let purged = purge_app(base, &registry, "retired").await.unwrap();
        assert_eq!(purged.kept_folders, [data.to_string_lossy()]);
        assert!(data.exists());
        assert!(!config::app_dir(base, "retired").exists());
    }

    #[tokio::test]
    async fn purge_names_the_folder_of_a_volume_the_catalogue_dropped() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let old = base.join("disk/immich/thumbs");
        std::fs::create_dir_all(&old).unwrap();
        let st = InstalledAppState {
            storage_paths: HashMap::from([("thumbs".into(), format!("{}/", old.display()))]),
            ..Default::default()
        };
        config::save_app_state(base, "immich", &st).unwrap();
        let purged = purge_app(base, &registry, "immich").await.unwrap();
        assert_eq!(purged.kept_folders, [old.to_string_lossy()]);
        assert!(old.exists());
    }

    #[test]
    fn a_removed_instance_installs_again_under_its_own_id() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let kept = InstalledAppState {
            definition_id: Some("filebrowser".into()),
            ..Default::default()
        };
        config::save_app_state(base, "filebrowser-2", &kept).unwrap();
        let vars = HashMap::from([
            ("FB_USERNAME".to_string(), "admin".to_string()),
            ("FB_PASSWORD".to_string(), "secret-password".to_string()),
        ]);
        let res = install_app_setup(
            base,
            &registry,
            "filebrowser-2",
            None,
            Some(&vars),
            None,
            None,
        )
        .unwrap();
        assert_eq!(res.instance_id, "filebrowser-2");
        let st = config::load_app_state(base, "filebrowser-2").unwrap();
        assert!(st.installed);
        assert_eq!(st.definition_id.as_deref(), Some("filebrowser"));
        assert!(!config::app_dir(base, "filebrowser").exists());
    }

    #[tokio::test]
    async fn purge_refuses_unknown_and_bad_ids() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("apps")).unwrap();
        std::fs::write(base.join("keep.txt"), "x").unwrap();
        assert!(purge_app(base, &registry, "immich").await.is_err());
        assert!(purge_app(base, &registry, "..").await.is_err());
        assert!(purge_app(base, &registry, "").await.is_err());
        assert!(base.join("keep.txt").exists());
    }

    #[test]
    fn reinstall_refuses_an_unreadable_kept_state() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let app_dir = config::app_dir(base, "immich");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(app_dir.join("state.toml"), "not = [valid").unwrap();
        let vars = HashMap::from([("IMMICH_DB_PASSWORD".to_string(), "pw".to_string())]);
        assert!(
            install_app_setup(base, &registry, "immich", None, Some(&vars), None, None).is_err()
        );
        let kept = std::fs::read_to_string(app_dir.join("state.toml")).unwrap();
        assert_eq!(kept, "not = [valid");
    }

    #[test]
    fn regenerate_keeps_an_installs_escaped_rendering() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        // Raw, YAML would read `\t` in this "…" slot as a tab.
        let pw = r"C:\temp";
        let vars = HashMap::from([
            ("GROCERIES_ADMIN_USER".to_string(), "admin".to_string()),
            ("GROCERIES_ADMIN_PASSWORD".to_string(), pw.to_string()),
        ]);
        install_app_setup(
            dir.path(),
            &registry,
            "groceries",
            None,
            Some(&vars),
            None,
            None,
        )
        .unwrap();
        let path = config::app_dir(dir.path(), "groceries").join("docker-compose.yml");
        let installed = std::fs::read_to_string(&path).unwrap();
        let state = config::load_app_state(dir.path(), "groceries").unwrap();
        assert!(state.escaped_values);
        regenerate_compose(dir.path(), "groceries", &registry["groceries"], &state).unwrap();
        let regenerated = std::fs::read_to_string(&path).unwrap();
        assert_eq!(regenerated, installed);
        let doc: serde_yaml::Value = serde_yaml::from_str(&regenerated).unwrap();
        let got = &doc["services"]["groceries"]["environment"]["ADMIN_PASSWORD"];
        assert_eq!(got.as_str(), Some(pw));
        // State files written before the flag existed read as not escaped.
        let old: InstalledAppState = toml::from_str("installed = true").unwrap();
        assert!(!old.escaped_values);
    }

    #[test]
    fn install_refuses_an_unholdable_value_without_writing() {
        let def = dummy_app_def(
            "t",
            "services:\n  t:\n    image: x\n    command: run ${T_ARG}\n",
            HashMap::new(),
            crate::testutil::dummy_storage_volumes(),
        );
        let registry = HashMap::from([("t".to_string(), def)]);
        let dir = tempfile::tempdir().unwrap();
        let vars = HashMap::from([("T_ARG".to_string(), "a #b".to_string())]);
        let Err(err) = install_app_setup(dir.path(), &registry, "t", None, Some(&vars), None, None)
        else {
            panic!("installed a value the compose file can't hold");
        };
        assert!(err.to_string().contains("T_ARG"), "{err}");
        assert!(!err.to_string().starts_with("IO error"), "{err}");
        assert!(!config::app_dir(dir.path(), "t").exists());
    }

    #[test]
    fn install_refuses_undeclared_and_misshapen_values() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let ok = HashMap::from([
            (
                "HEADSCALE_SERVER_URL".to_string(),
                "https://vpn.example.com".to_string(),
            ),
            (
                "HEADSCALE_BASE_DOMAIN".to_string(),
                "in.vpn.example.com".to_string(),
            ),
        ]);
        for (k, v, want) in [
            (
                "HEADSCALE_SERVER_URL",
                "https://a\".com",
                "Public Headscale URL must be a URL",
            ),
            (
                "HEADSCALE_BASE_DOMAIN",
                "a b",
                "MagicDNS base domain may only contain",
            ),
            (
                "KANEO_DB_PASSWORD",
                "x",
                "has no variable KANEO_DB_PASSWORD",
            ),
        ] {
            let mut vars = ok.clone();
            vars.insert(k.to_string(), v.to_string());
            let Err(err) = install_app_setup(
                dir.path(),
                &registry,
                "headscale",
                None,
                Some(&vars),
                None,
                None,
            ) else {
                panic!("installed {k}={v}");
            };
            assert!(matches!(err, AppError::Invalid(_)), "{err}");
            assert!(err.to_string().contains(want), "{err}");
            assert!(!config::app_dir(dir.path(), "headscale").exists());
        }
        install_app_setup(
            dir.path(),
            &registry,
            "headscale",
            None,
            Some(&ok),
            None,
            None,
        )
        .unwrap();
        let vars = HashMap::from([("MEDIA_PATH".to_string(), "/mnt/a:b".to_string())]);
        let Err(err) = install_app_setup(
            dir.path(),
            &registry,
            "jellyfin",
            None,
            Some(&vars),
            None,
            None,
        ) else {
            panic!("installed a path with ':'");
        };
        assert!(err.to_string().contains("must not contain ':'"), "{err}");
        let vars = HashMap::from([("MEDIA_PATH".to_string(), "/mnt/media".to_string())]);
        let Err(err) = install_app_setup(
            dir.path(),
            &registry,
            "jellyfin",
            Some("/mnt/a:b"),
            Some(&vars),
            None,
            None,
        ) else {
            panic!("installed a storage path with ':'");
        };
        assert!(err.to_string().contains("must not contain ':'"), "{err}");
    }

    #[test]
    fn install_rejects_missing_required_variables_without_writing() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let mut vars = HashMap::new();
        vars.insert("GROCERIES_ADMIN_USER".to_string(), "  ".to_string());
        let Err(err) = install_app_setup(
            dir.path(),
            &registry,
            "groceries",
            None,
            Some(&vars),
            None,
            None,
        ) else {
            panic!("installed without required variables");
        };
        let err = err.to_string();
        assert!(
            err.contains("GROCERIES_ADMIN_USER, GROCERIES_ADMIN_PASSWORD"),
            "{err}"
        );
        assert!(
            install_app_setup(dir.path(), &registry, "groceries", None, None, None, None).is_err()
        );
        assert!(!config::app_dir(dir.path(), "groceries").exists());
    }

    #[test]
    fn cli_fill_installs_every_app_or_names_what_it_needs() {
        // What `myground app install <id>` does with no --var flags.
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        for (id, def) in &registry {
            let mut vars = HashMap::new();
            let generated = fill_install_variables(base, def, &mut vars);
            for iv in &def.install_variables {
                if iv.input_type == "password" && iv.default.is_none() {
                    let pw = &vars[&iv.key];
                    assert_eq!(pw.len(), 32);
                    assert!(
                        pw.chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                    );
                    assert!(generated.iter().any(|(k, v)| k == &iv.key && v == pw));
                }
            }
            let unfillable: Vec<&str> = def
                .install_variables
                .iter()
                .filter(|iv| iv.required && !vars.contains_key(&iv.key))
                .map(|iv| iv.key.as_str())
                .collect();
            // Only a non-password variable without a default can be left unfilled.
            for iv in &def.install_variables {
                if unfillable.contains(&iv.key.as_str()) {
                    assert!(
                        iv.input_type != "password" && iv.default.is_none(),
                        "{id} {}",
                        iv.key
                    );
                }
            }
            match install_app_setup(base, &registry, id, None, Some(&vars), None, None) {
                Ok(_) => assert!(
                    unfillable.is_empty(),
                    "{id} installed without {unfillable:?}"
                ),
                Err(e) => assert_eq!(
                    e.to_string(),
                    format!("Missing required variables: {}", unfillable.join(", ")),
                    "{id}"
                ),
            }
        }
        // A --var value is kept and nothing is generated for it.
        let mut vars = HashMap::from([("PIHOLE_PASSWORD".to_string(), "mine".to_string())]);
        assert!(fill_install_variables(base, &registry["pihole"], &mut vars).is_empty());
        assert_eq!(vars["PIHOLE_PASSWORD"], "mine");
    }

    #[test]
    fn restores_credentials_an_older_dismiss_deleted() {
        let registry = crate::registry::load_registry();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let vars = HashMap::from([
            ("PAPERLESS_SECRET_KEY".to_string(), "s3cr$t".to_string()),
            ("PAPERLESS_DB_PASSWORD".to_string(), "dbpw".to_string()),
            ("PAPERLESS_TIME_ZONE".to_string(), "UTC".to_string()),
            ("PAPERLESS_OCR_LANGUAGE".to_string(), "eng".to_string()),
        ]);
        install_app_setup(
            base,
            &registry,
            "paperless-ngx",
            None,
            Some(&vars),
            None,
            None,
        )
        .unwrap();
        // What the old dismiss did.
        let mut st = config::load_app_state(base, "paperless-ngx").unwrap();
        for k in vars.keys() {
            st.env_overrides.remove(k);
        }
        config::save_app_state(base, "paperless-ngx", &st).unwrap();

        restore_dismissed_credentials(base, &registry);
        let st = config::load_app_state(base, "paperless-ngx").unwrap();
        assert!(st.credentials_dismissed);
        for (k, v) in &vars {
            assert_eq!(&st.env_overrides[k], v, "{k}");
        }
    }
}
