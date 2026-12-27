//! End-to-end test for deleting replaced images against a real Docker daemon.
//!
//! Requires a running Docker daemon that nothing else uses (it publishes images to a registry on
//! port 5000) and is skipped by default.
//! Run with: `cargo test --test images_e2e -- --ignored`

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use myground::{compose, config, images, updates};

const APP: &str = "mg-images-e2e";
const REGISTRY: &str = "mg-images-e2e-registry";
const STOPPED: &str = "mg-images-e2e-stopped";

fn docker_in(args: &[&str], stdin: &str) -> (bool, String) {
    let mut child = Command::new("docker")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run docker");
    let mut pipe = child.stdin.take().unwrap();
    let _ = pipe.write_all(stdin.as_bytes());
    drop(pipe);
    let out = child.wait_with_output().unwrap();
    let text = if out.status.success() {
        &out.stdout
    } else {
        &out.stderr
    };
    (
        out.status.success(),
        String::from_utf8_lossy(text).trim().to_string(),
    )
}

fn docker(args: &[&str]) -> String {
    let (ok, out) = docker_in(args, "");
    assert!(ok, "docker {args:?}: {out}");
    out
}

fn image(name: &str) -> String {
    format!("127.0.0.1:5000/{name}:latest")
}

/// Push a new version of an image to the registry, leaving nothing of it behind locally.
fn publish(name: &str, version: u32, cmd: &str) {
    let file = format!("FROM alpine:3.22\nRUN echo {name}-{version} > /version\nCMD {cmd}\n");
    let staged = format!("127.0.0.1:5000/{name}:staged");
    let (ok, out) = docker_in(&["build", "-q", "-t", &staged, "-"], &file);
    assert!(ok, "{out}");
    // Pushed from its own tag, so the local `latest` only moves when it is pulled.
    docker(&["push", "-q", &staged]);
    docker(&["rmi", &staged]);
    let tags = format!("/var/lib/registry/docker/registry/v2/repositories/{name}/_manifests/tags");
    let move_tag = format!("rm -rf {tags}/latest && cp -r {tags}/staged {tags}/latest");
    docker(&["exec", REGISTRY, "sh", "-c", &move_tag]);
}

fn id(name: &str) -> String {
    docker(&["image", "inspect", "-f", "{{.Id}}", &image(name)])
}

fn exists(id: &str) -> bool {
    docker_in(&["image", "inspect", id], "").0
}

fn cleanup() {
    for name in [
        REGISTRY.to_string(),
        STOPPED.to_string(),
        format!("{APP}-app-1"),
        format!("{APP}-side-1"),
    ] {
        let _ = docker_in(&["rm", "-f", "-v", &name], "");
    }
}

#[tokio::test]
#[ignore]
async fn updates_delete_the_images_they_replace() {
    const RUNS: &str = "[\"sleep\", \"1d\"]";
    cleanup();
    docker(&[
        "run",
        "-d",
        "--name",
        REGISTRY,
        "-p",
        "5000:5000",
        "registry:2",
    ]);
    tokio::time::sleep(Duration::from_secs(3)).await;

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let state = config::InstalledAppState {
        installed: true,
        ..Default::default()
    };
    config::save_app_state(base, APP, &state).unwrap();
    let (app, side) = (image("mg-app"), image("mg-side"));
    std::fs::write(
        config::app_dir(base, APP).join("docker-compose.yml"),
        format!(
            "services:\n  app:\n    image: {app}\n    init: true\n    restart: always\n  \
             side:\n    image: {side}\n    init: true\n"
        ),
    )
    .unwrap();

    publish("mg-app", 1, RUNS);
    publish("mg-side", 1, RUNS);
    publish("mg-other", 1, RUNS);
    compose::deploy(base, APP).await.unwrap();
    images::clean_up_after_deploy(base, APP).await;
    let (app1, side1) = (id("mg-app"), id("mg-side"));
    docker(&["create", "--name", STOPPED, &side1]);
    docker(&["pull", "-q", &image("mg-other")]);
    let other1 = id("mg-other");
    // Untagged, built here
    let (ok, built) = docker_in(
        &["build", "-q", "-"],
        "FROM alpine:3.22\nRUN echo mine > /mine\n",
    );
    assert!(ok, "{built}");

    publish("mg-app", 2, RUNS);
    publish("mg-side", 2, RUNS);
    publish("mg-other", 2, RUNS);
    docker(&["pull", "-q", &image("mg-other")]);
    updates::update_app(base, APP).await.unwrap();
    let app2 = id("mg-app");
    assert_ne!(app1, app2);
    assert_ne!(side1, id("mg-side"));
    images::sweep(base).await;
    assert!(exists(&app1), "deleted before the new containers were up");
    images::clean_up_after_deploy(base, APP).await;
    assert!(!exists(&app1), "replaced image left behind");
    assert!(exists(&side1), "a stopped container uses it");
    assert!(exists(&other1), "not MyGround's image");
    assert!(exists(&built), "built locally");

    // An update whose container keeps exiting
    publish("mg-app", 3, "[\"false\"]");
    updates::update_app(base, APP).await.unwrap();
    let app3 = id("mg-app");
    tokio::time::sleep(Duration::from_secs(5)).await;
    images::sweep(base).await;
    assert!(exists(&app2), "the failed update lost the working image");

    // The fixed version comes up: both the broken one and the one before it go
    docker(&["rm", STOPPED]);
    publish("mg-app", 4, RUNS);
    updates::update_app(base, APP).await.unwrap();
    images::clean_up_after_deploy(base, APP).await;
    for old in [&app2, &app3, &side1] {
        assert!(!exists(old), "replaced image left behind");
    }
    assert!(exists(&id("mg-app")) && exists(&id("mg-side")) && exists(&built));

    cleanup();
}
