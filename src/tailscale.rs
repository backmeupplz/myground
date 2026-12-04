use std::path::Path;
use std::process::Stdio;

use tokio::io::AsyncBufReadExt;

use crate::config;
use crate::error::AppError;
use crate::state::AppState;

const EXIT_NODE_CONTAINER: &str = "myground-tailscale-exit";
const PIHOLE_CONTAINER: &str = "myground-pihole";

// ── Exit Node ───────────────────────────────────────────────────────────────

/// Public wrapper for WebSocket handler.
pub async fn get_pihole_ip_public() -> Option<String> {
    get_pihole_dns_ip().await
}

/// Public wrapper for WebSocket handler.
pub fn generate_exit_node_compose_public(pihole_ip: Option<&str>, hostname: &str) -> String {
    generate_exit_node_compose(pihole_ip, hostname, None)
}

pub fn generate_exit_node_compose_for_config_public(
    pihole_ip: Option<&str>,
    hostname: &str,
    ts_cfg: &config::TailscaleConfig,
) -> String {
    let login_server = if ts_cfg.is_headscale() {
        ts_cfg.login_server.as_deref()
    } else {
        None
    };
    generate_exit_node_compose(pihole_ip, hostname, login_server)
}

/// Generate docker-compose.yml content for the exit node.
fn generate_exit_node_compose(
    pihole_ip: Option<&str>,
    hostname: &str,
    login_server: Option<&str>,
) -> String {
    let dns_line = match pihole_ip {
        Some(ip) => format!("\n    dns:\n      - \"{ip}\""),
        None => String::new(),
    };

    let provider_environment = match login_server {
        Some(url) => format!(
            r#"      TS_EXTRA_ARGS: "--login-server={url} --advertise-exit-node --accept-dns=true""#
        ),
        None => r#"      TS_SERVE_CONFIG: /config/ts-serve.json
      TS_EXTRA_ARGS: "--advertise-exit-node --accept-dns=false""#
            .to_string(),
    };
    let provider_volumes = if login_server.is_some() {
        "      - ./state:/var/lib/tailscale".to_string()
    } else {
        "      - ./state:/var/lib/tailscale\n      - ./ts-serve.json:/config/ts-serve.json:ro"
            .to_string()
    };
    let magicdns_proxy = if login_server.is_some() {
        format!(
            r#"
  magicdns-proxy:
    image: caddy:2-alpine
    container_name: myground-headscale-exit-proxy
    network_mode: service:tailscale-exit
    command: ["caddy", "reverse-proxy", "--from", ":80", "--to", "http://host.docker.internal:8080"]
    depends_on:
      - tailscale-exit
    restart: unless-stopped{dns_line}
"#
        )
    } else {
        String::new()
    };

    format!(
        r#"services:
  tailscale-exit:
    image: tailscale/tailscale:latest
    container_name: {EXIT_NODE_CONTAINER}
    hostname: {hostname}
    env_file: .env
    environment:
      TS_STATE_DIR: /var/lib/tailscale
      TS_USERSPACE: "false"
{provider_environment}
    volumes:
{provider_volumes}
    devices:
      - /dev/net/tun:/dev/net/tun
    sysctls:
      net.ipv4.ip_forward: "1"
      net.ipv6.conf.all.forwarding: "1"
    cap_add:
      - net_admin
      - sys_module
    extra_hosts:
      - "host.docker.internal:host-gateway"
    restart: unless-stopped{dns_line}{magicdns_proxy}
"#
    )
}

/// Ensure the exit node is running. Creates compose file and starts the container.
pub async fn ensure_exit_node(
    base: &Path,
    auth_key: Option<&str>,
    pihole_dns: bool,
) -> Result<(), AppError> {
    let exit_dir = base.join("tailscale-exit");
    std::fs::create_dir_all(&exit_dir)
        .map_err(|e| AppError::Io(format!("Create tailscale-exit dir: {e}")))?;

    let state_dir = exit_dir.join("state");
    std::fs::create_dir_all(&state_dir)
        .map_err(|e| AppError::Io(format!("Create tailscale state dir: {e}")))?;

    let ts_cfg = config::try_load_tailscale(base);
    let hostname = ts_cfg.exit_hostname.as_deref().unwrap_or("myground");
    let pihole_ip = if pihole_dns {
        get_pihole_dns_ip().await
    } else {
        None
    };
    let login_server = if ts_cfg.is_headscale() {
        ts_cfg.login_server.as_deref()
    } else {
        None
    };
    let compose = generate_exit_node_compose(pihole_ip.as_deref(), hostname, login_server);

    let compose_path = exit_dir.join("docker-compose.yml");
    std::fs::write(&compose_path, &compose)
        .map_err(|e| AppError::Io(format!("Write exit node compose: {e}")))?;
    crate::compose::restrict_file_permissions(&compose_path);

    // Write serve config so the exit node proxies HTTPS → MyGround UI
    // and optionally forwards SSH (port 22) to the host
    let serve_config =
        generate_exit_serve_config("http://host.docker.internal:8080", ts_cfg.ssh_forward);
    std::fs::write(exit_dir.join("ts-serve.json"), &serve_config)
        .map_err(|e| AppError::Io(format!("Write exit node ts-serve.json: {e}")))?;

    // Write auth key to .env (only when provided — first start)
    if let Some(key) = auth_key {
        write_exit_node_auth_key(base, key)?;
    }

    let compose_cmd = crate::compose::detect_command().await?;
    crate::compose::run(&compose_cmd, &exit_dir, &["up", "-d"]).await?;

    Ok(())
}

/// Store the auth key in the exit node's `.env`, where new app sidecars get it from.
pub fn write_exit_node_auth_key(base: &Path, key: &str) -> Result<(), AppError> {
    let env_path = base.join("tailscale-exit").join(".env");
    std::fs::write(&env_path, format!("TS_AUTHKEY={key}\n"))
        .map_err(|e| AppError::Io(format!("Write exit node .env: {e}")))?;
    crate::compose::restrict_file_permissions(&env_path);
    Ok(())
}

/// Read the Tailscale auth key from the exit node's `.env` file.
/// Returns `None` if the file doesn't exist or has no key.
pub fn read_exit_node_auth_key(base: &Path) -> Option<String> {
    let env_path = base.join("tailscale-exit").join(".env");
    let contents = std::fs::read_to_string(env_path).ok()?;
    for line in contents.lines() {
        if let Some(val) = line.strip_prefix("TS_AUTHKEY=") {
            let val = val.trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// Validate and normalize a Headscale control-server URL.
/// Headscale should be served from an HTTPS origin without a path or query string.
pub fn normalize_login_server(value: &str) -> Result<String, AppError> {
    let trimmed = value.trim().trim_end_matches('/');
    let url = reqwest::Url::parse(trimmed)
        .map_err(|_| AppError::Io("Headscale URL must be a valid HTTPS URL".to_string()))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || (url.path() != "" && url.path() != "/")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(AppError::Io(
            "Headscale URL must be an HTTPS origin without credentials, path, query, or fragment"
                .to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Log the exit node out of its current control server before disabling or switching providers.
pub async fn logout_exit_node() {
    if !is_exit_node_running().await {
        return;
    }
    let _ = tokio::process::Command::new("docker")
        .args(["exec", EXIT_NODE_CONTAINER, "tailscale", "logout"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await;
}

/// Stop the exit node.
pub async fn stop_exit_node(base: &Path) -> Result<(), AppError> {
    let exit_dir = base.join("tailscale-exit");
    if !exit_dir.join("docker-compose.yml").exists() {
        return Ok(());
    }

    let compose_cmd = crate::compose::detect_command().await?;
    let _ = crate::compose::run(&compose_cmd, &exit_dir, &["down", "--remove-orphans"]).await;

    Ok(())
}

/// Check if the exit node container is running.
pub async fn is_exit_node_running() -> bool {
    crate::docker::is_container_running(EXIT_NODE_CONTAINER).await
}

/// Check if the exit node has been approved in the Tailscale admin panel.
/// Returns `None` if the container isn't running or status can't be determined.
/// Approved means AllowedIPs includes 0.0.0.0/0 (exit routes enabled).
pub async fn is_exit_node_approved() -> Option<bool> {
    let output = tokio::process::Command::new("docker")
        .args(["exec", EXIT_NODE_CONTAINER, "tailscale", "status", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;

    let self_node = json.get("Self")?;

    // If AllowedIPs includes 0.0.0.0/0, the exit node has been approved
    let allowed_ips = self_node.get("AllowedIPs")?.as_array()?;
    let approved = allowed_ips.iter().any(|ip| {
        ip.as_str()
            .map_or(false, |s| s == "0.0.0.0/0" || s == "::/0")
    });

    Some(approved)
}

/// Update exit node DNS based on Pi-hole availability.
pub async fn update_exit_node_dns(base: &Path, pihole_dns: bool) -> Result<(), AppError> {
    let exit_dir = base.join("tailscale-exit");
    if !exit_dir.join("docker-compose.yml").exists() {
        return Ok(());
    }

    let ts_cfg = config::try_load_tailscale(base);
    let hostname = ts_cfg.exit_hostname.as_deref().unwrap_or("myground");
    let pihole_ip = if pihole_dns {
        get_pihole_dns_ip().await
    } else {
        None
    };
    let login_server = if ts_cfg.is_headscale() {
        ts_cfg.login_server.as_deref()
    } else {
        None
    };
    let compose = generate_exit_node_compose(pihole_ip.as_deref(), hostname, login_server);

    let compose_path = exit_dir.join("docker-compose.yml");
    std::fs::write(&compose_path, &compose)
        .map_err(|e| AppError::Io(format!("Write exit node compose: {e}")))?;
    crate::compose::restrict_file_permissions(&compose_path);

    let compose_cmd = crate::compose::detect_command().await?;
    crate::compose::run(&compose_cmd, &exit_dir, &["up", "-d"]).await?;

    Ok(())
}

/// Clean up exit node: stop container, remove directory.
pub async fn cleanup_exit_node(base: &Path) -> Vec<String> {
    let mut actions = Vec::new();

    let _ = stop_exit_node(base).await;

    // Force-remove container
    let _ = tokio::process::Command::new("docker")
        .args(["rm", "-f", EXIT_NODE_CONTAINER])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await;
    actions.push(format!(
        "Removed exit node container: {EXIT_NODE_CONTAINER}"
    ));

    let exit_dir = base.join("tailscale-exit");
    if exit_dir.exists() {
        if std::fs::remove_dir_all(&exit_dir).is_ok() {
            actions.push(format!("Removed exit node data: {}", exit_dir.display()));
        }
    }

    actions
}

// ── Pi-hole DNS ─────────────────────────────────────────────────────────────

/// Get the host-published Pi-hole DNS address.
///
/// The exit-node container must not point DNS at Pi-hole's private Docker IP
/// unless both containers are attached to the same network. Pi-hole publishes
/// port 53 on the host, so using that host-facing address survives Compose
/// project/network renames and container IP churn.
async fn get_pihole_dns_ip() -> Option<String> {
    let output = tokio::process::Command::new("docker")
        .args([
            "inspect",
            "-f",
            r#"{{range (index .NetworkSettings.Ports "53/udp")}}{{.HostIp}}{{"\n"}}{{end}}"#,
            PIHOLE_CONTAINER,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok();

    if let Some(output) = output {
        if output.status.success() {
            let out = String::from_utf8_lossy(&output.stdout);
            if let Some(ip) = first_usable_host_dns_ip(&out) {
                return Some(ip);
            }
            if has_wildcard_host_dns_ip(&out) {
                if let Some(ip) = crate::stats::get_server_ip() {
                    return Some(ip);
                }
            }
        }
    }

    crate::stats::get_server_ip()
}

fn first_usable_host_dns_ip(inspect_output: &str) -> Option<String> {
    inspect_output
        .lines()
        .map(str::trim)
        .find(|ip| {
            !ip.is_empty()
                && *ip != "0.0.0.0"
                && *ip != "::"
                && *ip != "[::]"
                && !ip.starts_with("127.")
                && *ip != "::1"
        })
        .map(ToString::to_string)
}

fn has_wildcard_host_dns_ip(inspect_output: &str) -> bool {
    inspect_output
        .lines()
        .map(str::trim)
        .any(|ip| ip == "0.0.0.0" || ip == "::" || ip == "[::]")
}

// ── Tailnet detection ───────────────────────────────────────────────────────

/// Try to detect the tailnet name from the exit node container.
pub async fn detect_tailnet() -> Option<String> {
    // Try tailscale status from exit node
    let output = tokio::process::Command::new("docker")
        .args(["exec", EXIT_NODE_CONTAINER, "tailscale", "status", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;

    if output.status.success() {
        if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
            if let Some(domain) = find_magic_dns_suffix(&json) {
                return Some(domain);
            }
        }
    }

    let content = String::from_utf8_lossy(&output.stdout);
    // Look for "MagicDNSSuffix" in the JSON output
    for line in content.lines() {
        if let Some(domain) = extract_tailnet_domain(line) {
            return Some(domain);
        }
    }

    // Fallback: check docker logs
    let logs = tokio::process::Command::new("docker")
        .args(["logs", "--tail", "50", EXIT_NODE_CONTAINER])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .ok()?;

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&logs.stdout),
        String::from_utf8_lossy(&logs.stderr)
    );
    for line in combined.lines() {
        if let Some(domain) = extract_tailnet_domain(line) {
            return Some(domain);
        }
    }

    None
}

fn find_magic_dns_suffix(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(domain) = map.get("MagicDNSSuffix").and_then(|v| v.as_str()) {
                let domain = domain.trim().trim_end_matches('.');
                if !domain.is_empty() && domain.contains('.') {
                    return Some(domain.to_string());
                }
            }
            map.values().find_map(find_magic_dns_suffix)
        }
        serde_json::Value::Array(values) => values.iter().find_map(find_magic_dns_suffix),
        _ => None,
    }
}

pub fn internal_app_url(ts_cfg: &config::TailscaleConfig, hostname: &str) -> Option<String> {
    ts_cfg.tailnet.as_ref().map(|domain| {
        let scheme = if ts_cfg.is_headscale() {
            "http"
        } else {
            "https"
        };
        format!("{scheme}://{hostname}.{domain}")
    })
}

/// Extract a tailnet domain (*.ts.net) from a string.
fn extract_tailnet_domain(s: &str) -> Option<String> {
    for word in s.split_whitespace() {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '.' && c != '-');
        if word.ends_with(".ts.net") && word.contains('.') {
            let parts: Vec<&str> = word.split('.').collect();
            if parts.len() >= 3 {
                let tailnet = parts[parts.len() - 3..].join(".");
                return Some(tailnet);
            }
        }
    }
    None
}

/// Check whether HTTPS certificates are available on the exit node.
///
/// Returns `Some(true)` if CertDomains is non-empty, `Some(false)` if empty,
/// or `None` if we can't determine (exit node not running).
pub async fn check_https_enabled() -> Option<bool> {
    let output = tokio::process::Command::new("docker")
        .args(["exec", EXIT_NODE_CONTAINER, "tailscale", "status", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let cert_domains = json.get("CertDomains").and_then(|v| v.as_array());

    Some(cert_domains.map_or(false, |a| !a.is_empty()))
}

// ── Service name / port extraction ──────────────────────────────────────────

/// Extract the first service key from a compose YAML (used as Docker DNS name).
pub fn extract_main_service_name(compose_yaml: &str) -> Option<String> {
    let doc: serde_yaml::Value = serde_yaml::from_str(compose_yaml).ok()?;
    let services = doc.get("services")?.as_mapping()?;
    let (key, _svc) = services.iter().next()?;
    key.as_str().map(|s| s.to_string())
}

/// Check whether the main (first) service in a compose YAML uses `network_mode: host`.
pub fn main_service_uses_host_network(compose_yaml: &str) -> bool {
    main_service_network_mode(compose_yaml).as_deref() == Some("host")
}

fn main_service_network_mode(compose_yaml: &str) -> Option<String> {
    let doc: serde_yaml::Value = serde_yaml::from_str(compose_yaml).ok()?;
    let (_, svc) = doc.get("services")?.as_mapping()?.iter().next()?;
    Some(svc.get("network_mode")?.as_str()?.to_string())
}

/// Tailscale mode the deployed compose actually uses.  A compose generated before
/// an app's `tailscale_mode` changed (Pi-hole went network → sidecar) keeps the old
/// shape until it's regenerated, so "sidecar" only holds if the main service really
/// shares the sidecar's network namespace.
fn deployed_tailscale_mode<'a>(eff_mode: &'a str, compose_yaml: &str) -> &'a str {
    if eff_mode == "sidecar"
        && main_service_network_mode(compose_yaml).as_deref() != Some("service:ts-sidecar")
    {
        "network"
    } else {
        eff_mode
    }
}

/// Extract the container port from the main service's port mapping in a deployed
/// compose file.  Parses formats like `"127.0.0.1:9000:9000"` or `"8080:80"` and
/// returns the last (container) port.
pub fn extract_main_service_container_port(compose_yaml: &str) -> Option<u16> {
    let doc: serde_yaml::Value = serde_yaml::from_str(compose_yaml).ok()?;
    let services = doc.get("services")?.as_mapping()?;
    let (_, svc) = services.iter().next()?;
    let ports = svc.get("ports")?.as_sequence()?;
    let s = ports.first()?.as_str()?;
    // "[ip:]host_port:container_port"
    let container_port = s.rsplit(':').next()?;
    container_port.parse().ok()
}

// ── Sidecar injection ───────────────────────────────────────────────────────

/// Container name for an app's Tailscale sidecar.
pub fn sidecar_container_name(instance_id: &str) -> String {
    format!("myground-{instance_id}-ts")
}

/// Log out the Tailscale sidecar so it is removed from the tailnet.
/// Best-effort — logs failures but does not propagate errors.
pub async fn logout_sidecar(instance_id: &str) {
    let container = sidecar_container_name(instance_id);

    // Ensure the container is running — it may be stopped if the app was
    // already stopped before removal.  `docker start` is a no-op if already
    // running and fails silently if the container doesn't exist at all.
    let _ = tokio::process::Command::new("docker")
        .args(["start", &container])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;

    // Give tailscaled a moment to initialize after a cold start
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;

    match tokio::process::Command::new("docker")
        .args(["exec", &container, "tailscale", "logout"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
    {
        Ok(output) if output.status.success() => {
            tracing::info!("Tailscale logout succeeded for {instance_id}");
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            tracing::warn!(
                "Tailscale logout failed for {instance_id} (exit {}): {stderr}",
                output.status.code().unwrap_or(-1)
            );
        }
        Err(e) => {
            tracing::warn!("Tailscale logout failed for {instance_id}: {e}");
        }
    }
}

/// Generate TS_SERVE_CONFIG JSON for a sidecar.
pub fn generate_serve_config(proxy_target: &str) -> String {
    serde_json::json!({
        "TCP": {
            "443": {
                "HTTPS": true
            }
        },
        "Web": {
            "${TS_CERT_DOMAIN}:443": {
                "Handlers": {
                    "/": {
                        "Proxy": proxy_target
                    }
                }
            }
        }
    })
    .to_string()
}

/// Generate serve config for the exit node, optionally including SSH TCP forward.
fn generate_exit_serve_config(proxy_target: &str, ssh_forward: bool) -> String {
    let mut tcp = serde_json::json!({
        "443": {
            "HTTPS": true
        }
    });
    if ssh_forward {
        tcp.as_object_mut().unwrap().insert(
            "22".to_string(),
            serde_json::json!({
                "TCPForward": "host.docker.internal:22"
            }),
        );
    }
    serde_json::json!({
        "TCP": tcp,
        "Web": {
            "${TS_CERT_DOMAIN}:443": {
                "Handlers": {
                    "/": {
                        "Proxy": proxy_target
                    }
                }
            }
        }
    })
    .to_string()
}

/// Write ts-serve.json alongside the compose file.
pub fn write_serve_config(svc_dir: &Path, proxy_target: &str) -> Result<(), AppError> {
    let config = generate_serve_config(proxy_target);
    std::fs::write(svc_dir.join("ts-serve.json"), config)
        .map_err(|e| AppError::Io(format!("Write ts-serve.json: {e}")))?;
    Ok(())
}

/// Build the common sidecar mapping shared by both sidecar and network modes.
fn build_sidecar_mapping(
    sidecar_name: &str,
    ts_hostname: &str,
    volume_name: &str,
) -> serde_yaml::Mapping {
    let mut sidecar = serde_yaml::Mapping::new();
    sidecar.insert(
        serde_yaml::Value::String("image".to_string()),
        serde_yaml::Value::String("tailscale/tailscale:latest".to_string()),
    );
    sidecar.insert(
        serde_yaml::Value::String("container_name".to_string()),
        serde_yaml::Value::String(sidecar_name.to_string()),
    );
    // NOTE: Do NOT set `hostname` here. Docker adds hostname to /etc/hosts,
    // which shadows the app container's name and breaks the proxy target.
    // TS_HOSTNAME env var handles the Tailscale machine name instead.
    sidecar.insert(
        serde_yaml::Value::String("restart".to_string()),
        serde_yaml::Value::String("unless-stopped".to_string()),
    );

    // Always reference the sidecar .env file — it's written during install
    // and must persist across compose regenerations (e.g. after storage updates).
    sidecar.insert(
        serde_yaml::Value::String("env_file".to_string()),
        serde_yaml::Value::String("./ts-sidecar.env".to_string()),
    );

    let mut env = serde_yaml::Mapping::new();
    env.insert(
        serde_yaml::Value::String("TS_STATE_DIR".to_string()),
        serde_yaml::Value::String("/var/lib/tailscale".to_string()),
    );
    env.insert(
        serde_yaml::Value::String("TS_SERVE_CONFIG".to_string()),
        serde_yaml::Value::String("/config/ts-serve.json".to_string()),
    );
    env.insert(
        serde_yaml::Value::String("TS_HOSTNAME".to_string()),
        serde_yaml::Value::String(ts_hostname.to_string()),
    );
    sidecar.insert(
        serde_yaml::Value::String("environment".to_string()),
        serde_yaml::Value::Mapping(env),
    );

    let volumes = serde_yaml::Value::Sequence(vec![
        serde_yaml::Value::String(format!("{volume_name}:/var/lib/tailscale")),
        serde_yaml::Value::String("./ts-serve.json:/config/ts-serve.json:ro".to_string()),
    ]);
    sidecar.insert(serde_yaml::Value::String("volumes".to_string()), volumes);

    // Allow sidecar to reach apps on the host network via host.docker.internal
    sidecar.insert(
        serde_yaml::Value::String("extra_hosts".to_string()),
        serde_yaml::Value::Sequence(vec![serde_yaml::Value::String(
            "host.docker.internal:host-gateway".to_string(),
        )]),
    );

    sidecar
}

fn service_network_names(value: &serde_yaml::Value) -> Vec<String> {
    if let Some(seq) = value.as_sequence() {
        return seq
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
    }

    value
        .as_mapping()
        .map(|m| {
            m.keys()
                .filter_map(|k| k.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// Inject a Tailscale sidecar into a compose YAML.
///
/// - `mode = "sidecar"`: main app uses `network_mode: service:ts-sidecar`, ports move to sidecar
/// - `mode = "network"`: main app keeps its own network, sidecar joins the same existing Compose network
pub fn inject_tailscale_sidecar(
    compose_yaml: &str,
    instance_id: &str,
    _container_port: u16,
    mode: &str,
    _auth_key: Option<&str>,
    custom_hostname: Option<&str>,
) -> Result<String, AppError> {
    let mut doc: serde_yaml::Value = serde_yaml::from_str(compose_yaml)
        .map_err(|e| AppError::Io(format!("Parse compose YAML: {e}")))?;

    let services = doc
        .get_mut("services")
        .and_then(|s| s.as_mapping_mut())
        .ok_or_else(|| AppError::Io("No 'services' key in compose YAML".to_string()))?;

    let sidecar_name = sidecar_container_name(instance_id);
    let default_hostname = format!("myground-{instance_id}");
    let ts_hostname = custom_hostname.unwrap_or(&default_hostname);
    let volume_name = format!("ts-{instance_id}-state");

    let first_key = services
        .keys()
        .next()
        .cloned()
        .ok_or_else(|| AppError::Io("No entries in compose YAML".to_string()))?;

    let main_svc = services
        .get_mut(&first_key)
        .and_then(|s| s.as_mapping_mut())
        .ok_or_else(|| AppError::Io("Main app entry is not a mapping".to_string()))?;

    let mut sidecar = build_sidecar_mapping(&sidecar_name, ts_hostname, &volume_name);

    if mode == "sidecar" {
        // Extract ports from main app and move to sidecar
        let ports_key = serde_yaml::Value::String("ports".to_string());
        let ports_value = main_svc.remove(&ports_key);

        main_svc.insert(
            serde_yaml::Value::String("network_mode".to_string()),
            serde_yaml::Value::String("service:ts-sidecar".to_string()),
        );

        main_svc.insert(
            serde_yaml::Value::String("depends_on".to_string()),
            serde_yaml::Value::Sequence(vec![serde_yaml::Value::String("ts-sidecar".to_string())]),
        );

        if let Some(ports) = ports_value {
            sidecar.insert(serde_yaml::Value::String("ports".to_string()), ports);
        }
    } else if mode == "network" {
        let network_mode_val = main_svc
            .get(&serde_yaml::Value::String("network_mode".to_string()))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let has_network_mode = network_mode_val.is_some();
        let networks_key = serde_yaml::Value::String("networks".to_string());
        let mut sidecar_networks = Vec::new();

        if !has_network_mode {
            if let Some(nets) = main_svc.get(&networks_key) {
                sidecar_networks = service_network_names(nets);
            }
        }

        // If main app uses network_mode: service:gluetun (VPN active), join the
        // same explicit networks as the VPN service. Without explicit networks,
        // Compose puts the sidecar and VPN service on the default app network.
        let vpn_service = network_mode_val
            .as_deref()
            .and_then(|nm| nm.strip_prefix("service:"))
            .map(|s| s.to_string());

        if let Some(ref vpn_svc_name) = vpn_service {
            let services_for_vpn = doc
                .get_mut("services")
                .and_then(|s| s.as_mapping_mut())
                .unwrap();
            if let Some(vpn_svc) = services_for_vpn
                .get_mut(&serde_yaml::Value::String(vpn_svc_name.clone()))
                .and_then(|s| s.as_mapping_mut())
            {
                if let Some(nets) = vpn_svc.get(&networks_key) {
                    sidecar_networks = service_network_names(nets);
                }
            }
        }

        if !sidecar_networks.is_empty() {
            sidecar_networks.sort();
            sidecar_networks.dedup();
            sidecar.insert(
                serde_yaml::Value::String("networks".to_string()),
                serde_yaml::Value::Sequence(
                    sidecar_networks
                        .into_iter()
                        .map(serde_yaml::Value::String)
                        .collect(),
                ),
            );
        }
    }

    // Re-borrow services after potential doc mutation
    let services = doc
        .get_mut("services")
        .and_then(|s| s.as_mapping_mut())
        .unwrap();
    services.insert(
        serde_yaml::Value::String("ts-sidecar".to_string()),
        serde_yaml::Value::Mapping(sidecar),
    );

    // Add named volume for sidecar state
    let mut volumes = doc
        .get("volumes")
        .and_then(|v| v.as_mapping())
        .cloned()
        .unwrap_or_default();
    volumes.insert(
        serde_yaml::Value::String(volume_name),
        serde_yaml::Value::Null,
    );
    doc.as_mapping_mut().unwrap().insert(
        serde_yaml::Value::String("volumes".to_string()),
        serde_yaml::Value::Mapping(volumes),
    );

    serde_yaml::to_string(&doc).map_err(|e| AppError::Io(format!("Serialize compose YAML: {e}")))
}

/// Convert a standard Tailscale sidecar into a Headscale client and add a tiny
/// HTTP reverse proxy on port 80. Headscale provides MagicDNS but not Tailscale's
/// managed HTTPS certificates, so this keeps clean, portless internal URLs.
pub fn configure_headscale_sidecar(
    compose_yaml: &str,
    instance_id: &str,
    login_server: &str,
    proxy_target: &str,
) -> Result<String, AppError> {
    let login_server = normalize_login_server(login_server)?;
    let mut doc: serde_yaml::Value = serde_yaml::from_str(compose_yaml)
        .map_err(|e| AppError::Io(format!("Parse compose YAML: {e}")))?;
    let services = doc
        .get_mut("services")
        .and_then(|s| s.as_mapping_mut())
        .ok_or_else(|| AppError::Io("No 'services' key in compose YAML".to_string()))?;

    let sidecar_key = serde_yaml::Value::String("ts-sidecar".to_string());
    let sidecar = services
        .get_mut(&sidecar_key)
        .and_then(|s| s.as_mapping_mut())
        .ok_or_else(|| AppError::Io("Tailscale sidecar is missing".to_string()))?;

    let environment_key = serde_yaml::Value::String("environment".to_string());
    let environment = sidecar
        .entry(environment_key)
        .or_insert_with(|| serde_yaml::Value::Mapping(serde_yaml::Mapping::new()))
        .as_mapping_mut()
        .ok_or_else(|| AppError::Io("Tailscale environment is not a mapping".to_string()))?;
    environment.remove(&serde_yaml::Value::String("TS_SERVE_CONFIG".to_string()));
    environment.insert(
        serde_yaml::Value::String("TS_EXTRA_ARGS".to_string()),
        serde_yaml::Value::String(format!("--login-server={login_server} --accept-dns=true")),
    );

    if let Some(volumes) = sidecar
        .get_mut(&serde_yaml::Value::String("volumes".to_string()))
        .and_then(|v| v.as_sequence_mut())
    {
        volumes.retain(|v| {
            v.as_str()
                .map(|s| !s.contains("ts-serve.json"))
                .unwrap_or(true)
        });
    }

    let mut proxy = serde_yaml::Mapping::new();
    proxy.insert(
        serde_yaml::Value::String("image".to_string()),
        serde_yaml::Value::String("caddy:2-alpine".to_string()),
    );
    proxy.insert(
        serde_yaml::Value::String("container_name".to_string()),
        serde_yaml::Value::String(format!("myground-{instance_id}-magicdns")),
    );
    proxy.insert(
        serde_yaml::Value::String("network_mode".to_string()),
        serde_yaml::Value::String("service:ts-sidecar".to_string()),
    );
    proxy.insert(
        serde_yaml::Value::String("command".to_string()),
        serde_yaml::Value::Sequence(
            [
                "caddy",
                "reverse-proxy",
                "--from",
                ":80",
                "--to",
                proxy_target,
            ]
            .into_iter()
            .map(|v| serde_yaml::Value::String(v.to_string()))
            .collect(),
        ),
    );
    proxy.insert(
        serde_yaml::Value::String("depends_on".to_string()),
        serde_yaml::Value::Sequence(vec![serde_yaml::Value::String("ts-sidecar".to_string())]),
    );
    proxy.insert(
        serde_yaml::Value::String("restart".to_string()),
        serde_yaml::Value::String("unless-stopped".to_string()),
    );
    services.insert(
        serde_yaml::Value::String("magicdns-proxy".to_string()),
        serde_yaml::Value::Mapping(proxy),
    );

    serde_yaml::to_string(&doc).map_err(|e| AppError::Io(format!("Serialize compose YAML: {e}")))
}

/// Remove the Tailscale sidecar from a compose YAML.
pub fn remove_tailscale_sidecar(compose_yaml: &str) -> Result<String, AppError> {
    let mut doc: serde_yaml::Value = serde_yaml::from_str(compose_yaml)
        .map_err(|e| AppError::Io(format!("Parse compose YAML: {e}")))?;

    let services = doc
        .get_mut("services")
        .and_then(|s| s.as_mapping_mut())
        .ok_or_else(|| AppError::Io("No 'services' key in compose YAML".to_string()))?;

    // Check if sidecar exists
    let proxy_key = serde_yaml::Value::String("magicdns-proxy".to_string());
    services.remove(&proxy_key);

    let sidecar_key = serde_yaml::Value::String("ts-sidecar".to_string());
    let had_sidecar = services.contains_key(&sidecar_key);

    if !had_sidecar {
        return serde_yaml::to_string(&doc)
            .map_err(|e| AppError::Io(format!("Serialize compose YAML: {e}")));
    }

    // Get sidecar's ports (to move back to main app if it was in sidecar mode)
    let sidecar_ports = services
        .get(&sidecar_key)
        .and_then(|s| s.get("ports"))
        .cloned();

    // Remove sidecar entry
    services.remove(&sidecar_key);

    // Check if main app has network_mode: service:ts-sidecar
    let first_key = services.keys().next().cloned();
    if let Some(key) = first_key {
        if let Some(main_svc) = services.get_mut(&key).and_then(|s| s.as_mapping_mut()) {
            let nm_key = serde_yaml::Value::String("network_mode".to_string());
            let is_sidecar_mode = main_svc
                .get(&nm_key)
                .and_then(|v| v.as_str())
                .map(|s| s == "service:ts-sidecar")
                .unwrap_or(false);

            if is_sidecar_mode {
                // Remove network_mode
                main_svc.remove(&nm_key);

                // Remove depends_on for ts-sidecar
                let deps_key = serde_yaml::Value::String("depends_on".to_string());
                if let Some(deps) = main_svc.get_mut(&deps_key) {
                    if let Some(seq) = deps.as_sequence_mut() {
                        seq.retain(|v| v.as_str() != Some("ts-sidecar"));
                        if seq.is_empty() {
                            main_svc.remove(&deps_key);
                        }
                    }
                }

                // Move ports back
                if let Some(ports) = sidecar_ports {
                    main_svc.insert(serde_yaml::Value::String("ports".to_string()), ports);
                }
            } else {
                // Network mode: remove the ts-net and default entries from networks
                let networks_key = serde_yaml::Value::String("networks".to_string());
                if let Some(nets) = main_svc.get_mut(&networks_key) {
                    if let Some(seq) = nets.as_sequence_mut() {
                        seq.retain(|v| {
                            v.as_str()
                                .map(|s| !s.starts_with("ts-net-") && s != "default")
                                .unwrap_or(true)
                        });
                        if seq.is_empty() {
                            main_svc.remove(&networks_key);
                        }
                    }
                }
            }
        }
    }

    // Clean up top-level volumes (remove ts-*-state)
    if let Some(volumes) = doc.get_mut("volumes").and_then(|v| v.as_mapping_mut()) {
        let ts_keys: Vec<_> = volumes
            .keys()
            .filter(|k| {
                k.as_str()
                    .map(|s| s.starts_with("ts-") && s.ends_with("-state"))
                    .unwrap_or(false)
            })
            .cloned()
            .collect();
        for k in ts_keys {
            volumes.remove(&k);
        }
        if volumes.is_empty() {
            doc.as_mapping_mut()
                .unwrap()
                .remove(&serde_yaml::Value::String("volumes".to_string()));
        }
    }

    // Clean up top-level networks (remove ts-net-* and the explicit default we added)
    if let Some(networks) = doc.get_mut("networks").and_then(|v| v.as_mapping_mut()) {
        let ts_keys: Vec<_> = networks
            .keys()
            .filter(|k| {
                k.as_str()
                    .map(|s| s.starts_with("ts-net-") || s == "default")
                    .unwrap_or(false)
            })
            .cloned()
            .collect();
        for k in ts_keys {
            networks.remove(&k);
        }
        if networks.is_empty() {
            doc.as_mapping_mut()
                .unwrap()
                .remove(&serde_yaml::Value::String("networks".to_string()));
        }
    }

    serde_yaml::to_string(&doc).map_err(|e| AppError::Io(format!("Serialize compose YAML: {e}")))
}

/// Check if a sidecar container is running for a specific app.
pub async fn is_sidecar_running(instance_id: &str) -> bool {
    crate::docker::is_container_running(&sidecar_container_name(instance_id)).await
}

/// Check if the Tailscale sidecar is actively serving (BackendState == "Running").
/// Returns `false` if the container isn't running or status can't be determined.
pub async fn is_sidecar_serving(instance_id: &str) -> bool {
    is_container_serving(&sidecar_container_name(instance_id)).await
}

async fn is_container_serving(container: &str) -> bool {
    let output = tokio::process::Command::new("docker")
        .args(["exec", container, "tailscale", "status", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await;

    let output = match output {
        Ok(o) if o.status.success() => o,
        _ => return false,
    };

    let json: serde_json::Value = match serde_json::from_slice(&output.stdout) {
        Ok(v) => v,
        Err(_) => return false,
    };

    json.get("BackendState")
        .and_then(|v| v.as_str())
        .map(|s| s == "Running")
        .unwrap_or(false)
}

/// Whether containerboot logged that the control server refused its auth key
/// (expired, revoked, deleted or already used). Tailscale says
/// `backend error: invalid key: API key does not exist`; the rest are
/// Headscale's pre-auth key errors.
fn logs_show_auth_key_rejected(logs: &str) -> bool {
    let logs = logs.to_ascii_lowercase();
    [
        "invalid key:",
        "invalid authkey",
        "invalid pre auth key",
        "authkey expired",
        "authkey revoked",
        "authkey already used",
        // older Headscale releases
        "authkey has already been used",
        "authkey not found",
    ]
    .iter()
    .any(|needle| logs.contains(needle))
}

/// Whether an app's sidecar is off the private network because its auth key
/// was refused. It then restart-loops until it gets a new key.
/// A stopped sidecar (the user stopped the app) never counts.
pub async fn is_sidecar_auth_key_rejected(instance_id: &str) -> bool {
    is_auth_key_rejected(&sidecar_container_name(instance_id)).await
}

/// Same check for the exit node.
pub async fn is_exit_node_auth_key_rejected() -> bool {
    is_auth_key_rejected(EXIT_NODE_CONTAINER).await
}

async fn is_auth_key_rejected(container: &str) -> bool {
    let state = tokio::process::Command::new("docker")
        .args(["inspect", "-f", "{{.State.Status}}", container])
        .output()
        .await;
    let looping = matches!(&state, Ok(o) if matches!(
        String::from_utf8_lossy(&o.stdout).trim(),
        "running" | "restarting"
    ));
    if !looping {
        return false;
    }
    // containerboot logs to stderr; `output()` captures both streams. One
    // failed boot logs ~80 lines, so 500 spans several attempts. The env (and
    // so the key) is fixed for the container's life, so older hits still hold.
    // Logs first: a healthy sidecar never matches, so it skips the exec.
    let Ok(out) = tokio::process::Command::new("docker")
        .args(["logs", "--tail", "500", container])
        .output()
        .await
    else {
        return false;
    };
    out.status.success()
        && (logs_show_auth_key_rejected(&String::from_utf8_lossy(&out.stderr))
            || logs_show_auth_key_rejected(&String::from_utf8_lossy(&out.stdout)))
        && !is_container_serving(container).await
}

/// Wait for the sidecar's Tailscale daemon to be running, then re-apply the
/// serve config with the resolved cert domain. Best-effort — logs warnings on failure.
///
/// When `expected_hostname` is provided (e.g. after a rename), polls longer (up to 30s)
/// and verifies that `CertDomains` contains a domain starting with the expected hostname
/// before proceeding — otherwise the old hostname's cert domain would be used.
pub async fn apply_serve_config(
    instance_id: &str,
    svc_dir: &Path,
    expected_hostname: Option<&str>,
) {
    let container = sidecar_container_name(instance_id);

    let max_polls: u32 = if expected_hostname.is_some() { 30 } else { 15 };
    let expected_prefix = expected_hostname.map(|h| format!("{h}."));

    // Poll until BackendState == "Running" and (if expected) CertDomains matches
    let mut cert_domain: Option<String> = None;
    for _ in 0..max_polls {
        let output = tokio::process::Command::new("docker")
            .args(["exec", &container, "tailscale", "status", "--json"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await;

        if let Ok(o) = output {
            if o.status.success() {
                if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&o.stdout) {
                    if json.get("BackendState").and_then(|v| v.as_str()) == Some("Running") {
                        let domain = json
                            .get("CertDomains")
                            .and_then(|v| v.as_array())
                            .and_then(|a| a.first())
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());

                        // If we expect a specific hostname, verify it matches
                        if let Some(ref prefix) = expected_prefix {
                            if let Some(ref d) = domain {
                                if d.starts_with(prefix.as_str()) {
                                    cert_domain = domain;
                                    break;
                                }
                                // Domain exists but doesn't match yet — keep polling
                                tracing::debug!(
                                    "Sidecar {instance_id}: CertDomain {d} doesn't match expected prefix {prefix}, retrying..."
                                );
                            }
                            // No domain yet — keep polling
                        } else {
                            cert_domain = domain;
                            break;
                        }
                    }
                }
            }
        }

        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }

    let Some(domain) = cert_domain else {
        tracing::warn!("Sidecar for {instance_id} did not become ready; skipping serve config");
        return;
    };

    // Read ts-serve.json and resolve ${TS_CERT_DOMAIN}
    let serve_path = svc_dir.join("ts-serve.json");
    let Ok(config) = std::fs::read_to_string(&serve_path) else {
        tracing::warn!("Cannot read ts-serve.json for {instance_id}");
        return;
    };
    let resolved = config.replace("${TS_CERT_DOMAIN}", &domain);

    // Pipe resolved config to `tailscale serve set-raw`
    let child = tokio::process::Command::new("docker")
        .args(["exec", "-i", &container, "tailscale", "serve", "set-raw"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();

    match child {
        Ok(mut c) => {
            if let Some(mut stdin) = c.stdin.take() {
                use tokio::io::AsyncWriteExt;
                let _ = stdin.write_all(resolved.as_bytes()).await;
                drop(stdin);
            }
            match c.wait().await {
                Ok(status) if !status.success() => {
                    tracing::warn!("tailscale serve set-raw failed for {instance_id}");
                }
                Err(e) => {
                    tracing::warn!("tailscale serve set-raw error for {instance_id}: {e}");
                }
                _ => {}
            }
        }
        Err(e) => {
            tracing::warn!("Failed to exec tailscale serve set-raw for {instance_id}: {e}");
        }
    }
}

// ── Post-deploy hooks ───────────────────────────────────────────────────────

/// Check whether a container is ready: running + healthy (or running with no healthcheck).
async fn is_container_ready(container: &str) -> bool {
    let output = tokio::process::Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{.State.Running}} {{if .State.Health}}{{.State.Health.Status}}{{else}}nohc{{end}}",
            container,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await;
    if let Ok(o) = output {
        let s = String::from_utf8_lossy(&o.stdout);
        let s = s.trim();
        // "true healthy" = running with passing healthcheck
        // "true nohc"    = running, no healthcheck defined
        s == "true healthy" || s == "true nohc"
    } else {
        false
    }
}

/// Wait for a container to become ready using `docker events` (event-driven, no polling).
/// Returns `true` if the container became ready within the timeout.
async fn wait_for_container_ready(container: &str, timeout: std::time::Duration) -> bool {
    // Fast path: already ready
    if is_container_ready(container).await {
        return true;
    }

    // Subscribe to Docker events for this container
    let mut child = match tokio::process::Command::new("docker")
        .args([
            "events",
            "--filter",
            &format!("container={container}"),
            "--filter",
            "type=container",
            "--format",
            "{{.Status}}",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("Failed to spawn docker events for {container}: {e}");
            return false;
        }
    };

    let stdout = child.stdout.take().expect("stdout piped");
    let mut lines = tokio::io::BufReader::new(stdout).lines();

    // Re-check after subscribing to close the TOCTOU gap
    if is_container_ready(container).await {
        let _ = child.kill().await;
        return true;
    }

    let result = tokio::time::timeout(timeout, async {
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    // health_status: healthy — container passed its healthcheck
                    if line.contains("health_status: healthy") {
                        return true;
                    }
                    // start event — container just started; check if it has no
                    // healthcheck (in which case "running" is sufficient)
                    if line == "start" && is_container_ready(container).await {
                        return true;
                    }
                }
                // Stream ended or error — container removed / docker daemon issue
                _ => return false,
            }
        }
    })
    .await;

    let _ = child.kill().await;
    result.unwrap_or(false)
}

/// Run on_tailscale_change commands from an app's definition inside its main container.
/// Replaces `${TAILSCALE_DOMAIN}` and `${SERVER_IP}` placeholders.
pub async fn run_on_tailscale_change(
    id: &str,
    def: &crate::registry::AppDefinition,
    svc_state: &crate::config::InstalledAppState,
    data_dir: &std::path::Path,
) {
    if def.metadata.on_tailscale_change.is_empty() {
        return;
    }

    let container = format!("{}{id}", crate::docker::CONTAINER_PREFIX);
    let default_hostname = format!("myground-{id}");
    let hostname = svc_state
        .tailscale_hostname
        .as_deref()
        .unwrap_or(&default_hostname);
    let ts_cfg = crate::config::load_tailscale_config(data_dir)
        .unwrap_or(None)
        .unwrap_or_default();
    let tailscale_domain = ts_cfg
        .tailnet
        .as_ref()
        .map(|tn| format!("{hostname}.{tn}"))
        .unwrap_or_default();
    let server_ip = crate::stats::get_server_ip().unwrap_or_default();

    // Wait for the container to be running + healthy (event-driven via docker events)
    if !wait_for_container_ready(&container, std::time::Duration::from_secs(180)).await {
        tracing::warn!(
            "on_tailscale_change for {id}: container {container} not ready after 180s, skipping hooks"
        );
        return;
    }

    for cmd_template in &def.metadata.on_tailscale_change {
        let cmd = cmd_template
            .replace("${TAILSCALE_DOMAIN}", &tailscale_domain)
            .replace("${SERVER_IP}", &server_ip);

        tracing::info!("on_tailscale_change for {id}: docker exec {container} sh -c '{cmd}'");
        let result = tokio::process::Command::new("docker")
            .args(["exec", &container, "sh", "-c", &cmd])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await;

        match result {
            Ok(o) if !o.status.success() => {
                let stderr = String::from_utf8_lossy(&o.stderr);
                tracing::warn!("on_tailscale_change for {id} failed: {stderr}");
            }
            Err(e) => {
                tracing::warn!("on_tailscale_change for {id} exec error: {e}");
            }
            _ => {}
        }
    }
}

// ── Migration from TSDProxy ─────────────────────────────────────────────────

/// Remove old TSDProxy labels from a compose YAML string.
pub fn remove_tsdproxy_labels(compose_yaml: &str) -> Result<String, AppError> {
    let mut doc: serde_yaml::Value = serde_yaml::from_str(compose_yaml)
        .map_err(|e| AppError::Io(format!("Parse compose YAML: {e}")))?;

    let services = doc
        .get_mut("services")
        .and_then(|s| s.as_mapping_mut())
        .ok_or_else(|| AppError::Io("No 'services' key in compose YAML".to_string()))?;

    for (_key, svc) in services.iter_mut() {
        if let Some(svc_map) = svc.as_mapping_mut() {
            let labels_key = serde_yaml::Value::String("labels".to_string());
            if let Some(labels) = svc_map.get_mut(&labels_key) {
                if let Some(labels_map) = labels.as_mapping_mut() {
                    labels_map.remove(&serde_yaml::Value::String("tsdproxy.enable".to_string()));
                    labels_map.remove(&serde_yaml::Value::String("tsdproxy.name".to_string()));
                    labels_map.remove(&serde_yaml::Value::String(
                        "tsdproxy.container_port".to_string(),
                    ));
                    if labels_map.is_empty() {
                        svc_map.remove(&labels_key);
                    }
                }
            }
        }
    }

    serde_yaml::to_string(&doc).map_err(|e| AppError::Io(format!("Serialize compose YAML: {e}")))
}

/// Migrate from old TSDProxy to new sidecar architecture.
/// Called on startup if tsdproxy/ directory exists.
pub async fn migrate_from_tsdproxy(base: &Path) {
    let tsdproxy_dir = base.join("tsdproxy");
    if !tsdproxy_dir.exists() {
        return;
    }

    tracing::info!("Migrating from TSDProxy to sidecar architecture...");

    // Read old auth key from config (still available since we read but don't write it)
    let old_auth_key = config::try_load_tailscale(base).auth_key;

    // Stop TSDProxy
    if tsdproxy_dir.join("docker-compose.yml").exists() {
        if let Ok(compose_cmd) = crate::compose::detect_command().await {
            let _ = crate::compose::run(
                &compose_cmd,
                &tsdproxy_dir,
                &["down", "--remove-orphans", "--volumes"],
            )
            .await;
        }
    }

    // Force-remove TSDProxy container
    let _ = tokio::process::Command::new("docker")
        .args(["rm", "-f", "myground-tsdproxy"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await;

    // Remove TSDProxy labels from all installed app compose files
    let installed = config::list_installed_apps(base);
    for id in &installed {
        let compose_path = config::app_dir(base, id).join("docker-compose.yml");
        if let Ok(yaml) = std::fs::read_to_string(&compose_path) {
            if let Ok(cleaned) = remove_tsdproxy_labels(&yaml) {
                let _ = std::fs::write(&compose_path, cleaned);
            }
        }
    }

    // Remove tsdproxy directory
    let _ = std::fs::remove_dir_all(&tsdproxy_dir);

    // Start exit node with old auth key (default pihole_dns=true for migration)
    if let Err(e) = ensure_exit_node(base, old_auth_key.as_deref(), true).await {
        tracing::warn!("Failed to start exit node during migration: {e}");
    }

    tracing::info!("TSDProxy migration complete.");
}

// ── Legacy cleanup (for nuke) ───────────────────────────────────────────────

/// Regenerate ts-serve.json for all installed apps on startup.
/// Compares new config with existing and restarts sidecar containers if changed.
pub async fn regenerate_all_serve_configs(state: &AppState) {
    let ts_cfg = config::try_load_tailscale(&state.data_dir);
    if !ts_cfg.enabled || ts_cfg.is_headscale() {
        return;
    }

    let installed = config::list_installed_apps_with_state(&state.data_dir);
    let compose_cmd = match crate::compose::detect_command().await {
        Ok(cmd) => cmd,
        Err(_) => return,
    };

    for (id, svc_state) in &installed {
        if svc_state.tailscale_disabled {
            continue;
        }

        let def = match crate::apps::lookup_definition(id, &state.registry, &state.data_dir) {
            Ok(def) => def,
            Err(_) => continue,
        };

        let mode = &def.metadata.tailscale_mode;
        let vpn_active = crate::vpn::is_vpn_enabled(svc_state);
        let eff_mode = crate::apps::effective_tailscale_mode(mode, vpn_active);
        if eff_mode == "skip" {
            continue;
        }

        let svc_dir = config::app_dir(&state.data_dir, id);
        let compose_path = svc_dir.join("docker-compose.yml");
        let Ok(yaml) = std::fs::read_to_string(&compose_path) else {
            continue;
        };

        let toml_port = def
            .health
            .as_ref()
            .and_then(|h| h.container_port)
            .unwrap_or(80);
        let main_svc = extract_main_service_name(&yaml);
        let port = extract_main_service_container_port(&yaml).unwrap_or(toml_port);
        let host_net = main_service_uses_host_network(&yaml);
        let proxy_target = crate::apps::tailscale_proxy_target(
            id,
            port,
            deployed_tailscale_mode(eff_mode, &yaml),
            vpn_active,
            main_svc.as_deref(),
            host_net,
        );

        let new_config = generate_serve_config(&proxy_target);
        let serve_path = svc_dir.join("ts-serve.json");
        let existing = std::fs::read_to_string(&serve_path).unwrap_or_default();

        if existing == new_config {
            continue;
        }

        tracing::info!("Regenerating ts-serve.json for {id}");
        if let Err(e) = write_serve_config(&svc_dir, &proxy_target) {
            tracing::warn!("Failed to write ts-serve.json for {id}: {e}");
            continue;
        }

        // Restart the sidecar so it picks up the new config
        let container = sidecar_container_name(id);
        if crate::docker::is_container_running(&container).await {
            let _ = crate::compose::run(&compose_cmd, &svc_dir, &["restart", "ts-sidecar"]).await;

            // In sidecar mode the app shares the sidecar's network namespace;
            // restart it too so it joins the sidecar's new one.
            if eff_mode == "sidecar" {
                if let Some(main) = main_svc.as_deref() {
                    let _ = crate::compose::run(&compose_cmd, &svc_dir, &["restart", main]).await;
                }
            }

            // Re-apply serve config after restart so ${TS_CERT_DOMAIN} resolves correctly
            let svc_dir_clone = svc_dir.clone();
            let id_clone = id.clone();
            tokio::spawn(async move {
                apply_serve_config(&id_clone, &svc_dir_clone, None).await;
            });
        }
    }
}

/// Clean up old TSDProxy directory if it exists (for nuke).
pub async fn cleanup_tsdproxy(base: &Path) -> Vec<String> {
    let mut actions = Vec::new();

    // Force-remove TSDProxy container
    let _ = tokio::process::Command::new("docker")
        .args(["rm", "-f", "myground-tsdproxy"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await;

    let tsdproxy_dir = base.join("tsdproxy");
    if tsdproxy_dir.exists() {
        if std::fs::remove_dir_all(&tsdproxy_dir).is_ok() {
            actions.push("Removed old TSDProxy data".to_string());
        }
    }

    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_tailnet_domain_from_string() {
        assert_eq!(
            extract_tailnet_domain("Connected to myhost.tail1234b.ts.net"),
            Some("tail1234b.ts.net".to_string())
        );
        assert_eq!(extract_tailnet_domain("no domain here"), None);
    }

    #[test]
    fn inject_sidecar_mode_adds_sidecar() {
        let yaml = r#"services:
  whoami:
    image: traefik/whoami
    container_name: myground-whoami
    ports:
      - "9000:80"
"#;
        let result = inject_tailscale_sidecar(yaml, "whoami", 80, "sidecar", None, None).unwrap();
        assert!(result.contains("ts-sidecar"));
        assert!(result.contains("myground-whoami-ts"));
        assert!(result.contains("network_mode"));
        assert!(result.contains("service:ts-sidecar"));
        assert!(result.contains("ts-whoami-state"));
    }

    #[test]
    fn inject_sidecar_mode_moves_ports() {
        let yaml = r#"services:
  whoami:
    image: traefik/whoami
    container_name: myground-whoami
    ports:
      - "9000:80"
"#;
        let result = inject_tailscale_sidecar(yaml, "whoami", 80, "sidecar", None, None).unwrap();
        // Main app should have network_mode instead of ports
        let doc: serde_yaml::Value = serde_yaml::from_str(&result).unwrap();
        let main = doc.get("services").unwrap().get("whoami").unwrap();
        assert!(main.get("ports").is_none());
        assert!(main.get("network_mode").is_some());

        // Sidecar should have the ports
        let sidecar = doc.get("services").unwrap().get("ts-sidecar").unwrap();
        assert!(sidecar.get("ports").is_some());
    }

    #[test]
    fn inject_sidecar_mode_exposes_pihole_dns_ports_on_sidecar() {
        let yaml = r#"services:
  pihole:
    image: pihole/pihole
    container_name: myground-pihole
    ports:
      - "192.168.1.145:53:53/tcp"
      - "192.168.1.145:53:53/udp"
      - "127.0.0.1:8086:80"
"#;
        let result = inject_tailscale_sidecar(yaml, "pihole", 80, "sidecar", None, None).unwrap();
        let doc: serde_yaml::Value = serde_yaml::from_str(&result).unwrap();
        let main = doc.get("services").unwrap().get("pihole").unwrap();
        assert!(main.get("ports").is_none());
        assert_eq!(
            main.get("network_mode").unwrap().as_str(),
            Some("service:ts-sidecar")
        );

        let sidecar = doc.get("services").unwrap().get("ts-sidecar").unwrap();
        let ports = sidecar.get("ports").unwrap().as_sequence().unwrap();
        let port_values: Vec<&str> = ports.iter().filter_map(|v| v.as_str()).collect();
        assert!(port_values.contains(&"192.168.1.145:53:53/tcp"));
        assert!(port_values.contains(&"192.168.1.145:53:53/udp"));
        assert!(port_values.contains(&"127.0.0.1:8086:80"));
    }

    #[test]
    fn inject_network_mode_keeps_main_ports() {
        let yaml = r#"services:
  pihole:
    image: pihole/pihole
    container_name: myground-pihole
    ports:
      - "53:53/tcp"
      - "8086:80"
"#;
        let result = inject_tailscale_sidecar(yaml, "pihole", 80, "network", None, None).unwrap();
        let doc: serde_yaml::Value = serde_yaml::from_str(&result).unwrap();
        let main = doc.get("services").unwrap().get("pihole").unwrap();
        // Main app keeps its ports
        assert!(main.get("ports").is_some());
        assert!(main.get("network_mode").is_none());
        // Main app and sidecar both use the implicit default Compose network.
        assert!(main.get("networks").is_none());
        let sidecar = doc.get("services").unwrap().get("ts-sidecar").unwrap();
        assert!(sidecar.get("networks").is_none());
        assert!(doc.get("networks").is_none());
    }

    #[test]
    fn inject_network_mode_multi_service_keeps_default() {
        // Multi-service app (like Beszel): services stay on the implicit
        // default network so inter-service DNS keeps working.
        let yaml = r#"services:
  beszel:
    image: henrygd/beszel
    container_name: myground-beszel
    ports:
      - "8085:8085"
  beszel-init:
    image: alpine:latest
    depends_on:
      beszel:
        condition: service_healthy
"#;
        let result = inject_tailscale_sidecar(yaml, "beszel", 8085, "network", None, None).unwrap();
        let doc: serde_yaml::Value = serde_yaml::from_str(&result).unwrap();
        let main = doc.get("services").unwrap().get("beszel").unwrap();

        // Main service stays untouched; all services share the implicit default network.
        assert!(main.get("networks").is_none());

        // beszel-init should NOT have networks added (only first service is modified)
        let init = doc.get("services").unwrap().get("beszel-init").unwrap();
        assert!(
            init.get("networks").is_none(),
            "init service should not have networks"
        );
        let sidecar = doc.get("services").unwrap().get("ts-sidecar").unwrap();
        assert!(sidecar.get("networks").is_none());
    }

    #[test]
    fn inject_network_mode_host_app() {
        // Beszel agent uses network_mode: host — should not add networks to main
        let yaml = r#"services:
  beszel:
    image: henrygd/beszel
    container_name: myground-beszel
    network_mode: host
"#;
        let result = inject_tailscale_sidecar(yaml, "beszel", 8085, "network", None, None).unwrap();
        let doc: serde_yaml::Value = serde_yaml::from_str(&result).unwrap();
        let main = doc.get("services").unwrap().get("beszel").unwrap();
        // Main app should NOT have networks (it uses network_mode: host)
        assert!(main.get("networks").is_none());
        assert_eq!(main.get("network_mode").unwrap().as_str(), Some("host"));

        // Sidecar uses the implicit default network and reaches host apps via host.docker.internal.
        let sidecar = doc.get("services").unwrap().get("ts-sidecar").unwrap();
        assert!(sidecar.get("networks").is_none());
    }

    #[test]
    fn inject_network_mode_uses_existing_explicit_network() {
        let yaml = r#"services:
  app:
    image: example/app
    networks:
      - myground-media
networks:
  myground-media:
    external: true
"#;
        let result = inject_tailscale_sidecar(yaml, "app", 80, "network", None, None).unwrap();
        let doc: serde_yaml::Value = serde_yaml::from_str(&result).unwrap();
        let sidecar = doc.get("services").unwrap().get("ts-sidecar").unwrap();
        let nets = sidecar.get("networks").unwrap().as_sequence().unwrap();
        let net_names: Vec<&str> = nets.iter().filter_map(|v| v.as_str()).collect();
        assert_eq!(net_names, vec!["myground-media"]);
        let top_nets = doc.get("networks").unwrap().as_mapping().unwrap();
        assert!(top_nets.contains_key(&serde_yaml::Value::String("myground-media".to_string())));
        assert!(!top_nets.contains_key(&serde_yaml::Value::String("ts-net-app".to_string())));
    }

    #[test]
    fn inject_with_auth_key() {
        let yaml = r#"services:
  whoami:
    image: traefik/whoami
    ports:
      - "9000:80"
"#;
        let result =
            inject_tailscale_sidecar(yaml, "whoami", 80, "sidecar", Some("tskey-auth-xxx"), None)
                .unwrap();
        // Auth key is now in a separate .env file, not inline
        assert!(!result.contains("tskey-auth-xxx"));
        assert!(result.contains("ts-sidecar.env"));
    }

    #[test]
    fn inject_with_custom_hostname() {
        let yaml = r#"services:
  whoami:
    image: traefik/whoami
    ports:
      - "9000:80"
"#;
        let result =
            inject_tailscale_sidecar(yaml, "whoami", 80, "sidecar", None, Some("my-web-app"))
                .unwrap();
        // hostname must NOT be set (it creates /etc/hosts conflicts with the app container)
        let doc: serde_yaml::Value = serde_yaml::from_str(&result).unwrap();
        let sidecar = doc.get("services").unwrap().get("ts-sidecar").unwrap();
        assert!(
            sidecar.get("hostname").is_none(),
            "sidecar must not have hostname field"
        );
        // TS_HOSTNAME env var handles the Tailscale machine name
        let env = sidecar.get("environment").unwrap();
        assert_eq!(env.get("TS_HOSTNAME").unwrap().as_str(), Some("my-web-app"));
        // Container name stays as myground-whoami-ts (Docker identity, not Tailscale hostname)
        assert_eq!(
            sidecar.get("container_name").unwrap().as_str(),
            Some("myground-whoami-ts")
        );
    }

    #[test]
    fn remove_sidecar_restores_sidecar_mode() {
        let yaml = r#"services:
  whoami:
    image: traefik/whoami
    container_name: myground-whoami
    ports:
      - "9000:80"
"#;
        let injected = inject_tailscale_sidecar(yaml, "whoami", 80, "sidecar", None, None).unwrap();
        let restored = remove_tailscale_sidecar(&injected).unwrap();
        let doc: serde_yaml::Value = serde_yaml::from_str(&restored).unwrap();
        let main = doc.get("services").unwrap().get("whoami").unwrap();
        // Should have ports back
        assert!(main.get("ports").is_some());
        // Should NOT have network_mode
        assert!(main.get("network_mode").is_none());
        // Should NOT have depends_on
        assert!(main.get("depends_on").is_none());
        // No sidecar entry
        assert!(doc.get("services").unwrap().get("ts-sidecar").is_none());
    }

    #[test]
    fn remove_sidecar_restores_network_mode() {
        let yaml = r#"services:
  pihole:
    image: pihole/pihole
    container_name: myground-pihole
    ports:
      - "53:53/tcp"
"#;
        let injected = inject_tailscale_sidecar(yaml, "pihole", 80, "network", None, None).unwrap();
        let restored = remove_tailscale_sidecar(&injected).unwrap();
        let doc: serde_yaml::Value = serde_yaml::from_str(&restored).unwrap();
        assert!(doc.get("services").unwrap().get("ts-sidecar").is_none());
        let main = doc.get("services").unwrap().get("pihole").unwrap();
        assert!(main.get("ports").is_some());
    }

    #[test]
    fn remove_sidecar_noop_when_none() {
        let yaml = r#"services:
  whoami:
    image: traefik/whoami
    ports:
      - "9000:80"
"#;
        let result = remove_tailscale_sidecar(yaml).unwrap();
        assert!(!result.contains("ts-sidecar"));
    }

    #[test]
    fn deployed_mode_follows_compose_shape() {
        let sidecar = "services:\n  app:\n    network_mode: service:ts-sidecar\n  ts-sidecar:\n    image: x\n";
        let network = "services:\n  pihole:\n    networks: [default, ts-net-pihole]\n  ts-sidecar:\n    image: x\n";
        assert_eq!(deployed_tailscale_mode("sidecar", sidecar), "sidecar");
        assert_eq!(deployed_tailscale_mode("sidecar", network), "network");
        assert_eq!(deployed_tailscale_mode("network", sidecar), "network");
    }

    #[test]
    fn main_service_host_network_only_checks_first_service() {
        // Beszel-like compose: main service on bridge, agent on host network
        let yaml = r#"services:
  beszel:
    image: henrygd/beszel:latest
    ports:
      - "127.0.0.1:9000:9000"
  beszel-agent:
    image: henrygd/beszel-agent:latest
    network_mode: host
"#;
        assert!(!main_service_uses_host_network(yaml));

        // App that genuinely uses host network
        let yaml2 = r#"services:
  myapp:
    image: myapp:latest
    network_mode: host
"#;
        assert!(main_service_uses_host_network(yaml2));
    }

    #[test]
    fn auth_key_rejection_is_read_from_containerboot_logs() {
        let rejected = "boot: Running 'tailscale up'\n\
            backend error: invalid key: API key does not exist\n\
            boot: failed to auth tailscale: tailscale up failed: exit status 1\n";
        assert!(logs_show_auth_key_rejected(rejected));
        assert!(logs_show_auth_key_rejected(
            "health(warnable=login-state): error: You are logged out. The last login error was: invalid key: API key kAbC not valid"
        ));
        // Headscale refusals
        assert!(logs_show_auth_key_rejected(
            "backend error: register request: http 401: AuthKey expired"
        ));
        assert!(logs_show_auth_key_rejected(
            "http 401: authkey already used"
        ));
        assert!(logs_show_auth_key_rejected("invalid pre auth key"));
        assert!(logs_show_auth_key_rejected("AuthKey not found"));
        assert!(!logs_show_auth_key_rejected(
            "boot: Running 'tailscale up'\nhealth(warnable=warming-up): error: Tailscale is starting. Please wait.\n"
        ));
    }

    #[test]
    fn generate_serve_config_valid_json() {
        let config = generate_serve_config("http://127.0.0.1:80");
        let parsed: serde_json::Value = serde_json::from_str(&config).unwrap();
        assert!(parsed.get("TCP").is_some());
        assert!(parsed.get("Web").is_some());
    }

    #[test]
    fn generate_exit_node_compose_basic() {
        let compose = generate_exit_node_compose(None, "myground", None);
        assert!(compose.contains(EXIT_NODE_CONTAINER));
        assert!(compose.contains("advertise-exit-node"));
        assert!(compose.contains("env_file: .env"));
        assert!(!compose.contains("dns:"));
        assert!(compose.contains("hostname: myground"));
        assert!(compose.contains("TS_SERVE_CONFIG: /config/ts-serve.json"));
        assert!(compose.contains("./ts-serve.json:/config/ts-serve.json:ro"));
        // Kernel TUN, not netstack: userspace forwarding capped exit-node downloads.
        assert!(compose.contains("TS_USERSPACE: \"false\""));
        assert!(compose.contains("/dev/net/tun:/dev/net/tun"));
    }

    #[test]
    fn generate_exit_node_compose_with_pihole_dns() {
        let compose = generate_exit_node_compose(Some("192.168.1.145"), "myground", None);
        assert!(compose.contains("dns:"));
        assert!(compose.contains("192.168.1.145"));
        assert!(!compose.contains("pihole_net"));
        assert!(!compose.contains("pihole_default"));
    }

    #[test]
    fn pihole_dns_host_ip_ignores_unusable_bindings() {
        assert_eq!(
            first_usable_host_dns_ip("127.0.0.1\n0.0.0.0\n192.168.1.145\n").as_deref(),
            Some("192.168.1.145")
        );
        assert_eq!(first_usable_host_dns_ip("127.0.0.1\n::1\n"), None);
        assert!(has_wildcard_host_dns_ip("0.0.0.0\n"));
    }

    #[test]
    fn generate_exit_node_compose_custom_hostname() {
        let compose = generate_exit_node_compose(None, "my-custom-exit", None);
        assert!(compose.contains("hostname: my-custom-exit"));
    }

    #[test]
    fn generate_headscale_exit_node_uses_login_server_and_magicdns_proxy() {
        let compose = generate_exit_node_compose(None, "myground", Some("https://vpn.example.com"));
        assert!(compose.contains("--login-server=https://vpn.example.com"));
        assert!(compose.contains("--accept-dns=true"));
        assert!(compose.contains("magicdns-proxy:"));
        assert!(compose.contains("--from\", \":80"));
        assert!(!compose.contains("TS_SERVE_CONFIG"));
        assert!(!compose.contains("ts-serve.json:/config"));
    }

    #[test]
    fn configure_headscale_sidecar_adds_http_proxy_and_removes_serve_config() {
        let yaml = r#"services:
  app:
    image: example/app
    ports:
      - "9000:8080"
"#;
        let injected = inject_tailscale_sidecar(yaml, "app", 8080, "sidecar", None, None).unwrap();
        let configured = configure_headscale_sidecar(
            &injected,
            "app",
            "https://vpn.example.com",
            "http://127.0.0.1:8080",
        )
        .unwrap();
        assert!(configured.contains("magicdns-proxy:"));
        assert!(configured.contains("--login-server=https://vpn.example.com"));
        assert!(configured.contains("http://127.0.0.1:8080"));
        assert!(!configured.contains("TS_SERVE_CONFIG"));

        let restored = remove_tailscale_sidecar(&configured).unwrap();
        assert!(!restored.contains("magicdns-proxy"));
        assert!(!restored.contains("ts-sidecar"));
    }

    #[test]
    fn headscale_login_server_requires_clean_https_origin() {
        assert_eq!(
            normalize_login_server("https://vpn.example.com/").unwrap(),
            "https://vpn.example.com"
        );
        assert!(normalize_login_server("http://vpn.example.com").is_err());
        assert!(normalize_login_server("https://vpn.example.com/path").is_err());
        assert!(normalize_login_server("https://user@vpn.example.com").is_err());
    }

    #[test]
    fn detects_non_tailscale_magicdns_suffix() {
        let json = serde_json::json!({
            "CurrentTailnet": {
                "MagicDNSSuffix": "internal.vpn.example.com",
                "MagicDNSEnabled": true
            }
        });
        assert_eq!(
            find_magic_dns_suffix(&json).as_deref(),
            Some("internal.vpn.example.com")
        );
    }

    #[test]
    fn exit_serve_config_without_ssh() {
        let config = generate_exit_serve_config("http://host.docker.internal:8080", false);
        let v: serde_json::Value = serde_json::from_str(&config).unwrap();
        assert!(v["TCP"]["443"]["HTTPS"].as_bool().unwrap());
        assert!(v["TCP"].get("22").is_none());
        assert!(v["Web"].is_object());
    }

    #[test]
    fn exit_serve_config_with_ssh() {
        let config = generate_exit_serve_config("http://host.docker.internal:8080", true);
        let v: serde_json::Value = serde_json::from_str(&config).unwrap();
        assert!(v["TCP"]["443"]["HTTPS"].as_bool().unwrap());
        assert_eq!(
            v["TCP"]["22"]["TCPForward"].as_str().unwrap(),
            "host.docker.internal:22"
        );
    }

    #[test]
    fn remove_tsdproxy_labels_cleans_old_labels() {
        let yaml = r#"services:
  whoami:
    image: traefik/whoami
    labels:
      tsdproxy.enable: 'true'
      tsdproxy.name: whoami
      tsdproxy.container_port: '80'
    ports:
      - "9000:80"
"#;
        let result = remove_tsdproxy_labels(yaml).unwrap();
        assert!(!result.contains("tsdproxy.enable"));
        assert!(!result.contains("tsdproxy.name"));
        assert!(!result.contains("tsdproxy.container_port"));
    }
}
