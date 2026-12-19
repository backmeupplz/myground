use std::process::Command;

#[test]
fn app_remove_purge_forgets_a_removed_app() {
    let dir = tempfile::tempdir().unwrap();
    let kept = myground::config::InstalledAppState {
        backup_jobs: vec![myground::config::BackupJob {
            id: "job1".to_string(),
            destination_type: "local".to_string(),
            ..Default::default()
        }],
        backup_password: Some("restic-pw".to_string()),
        ..Default::default()
    };
    myground::config::save_app_state(dir.path(), "immich", &kept).unwrap();
    std::fs::create_dir_all(dir.path().join("apps/immich/volumes/library")).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_myground"))
        .args(["--data-dir", &dir.path().to_string_lossy()])
        .args(["app", "remove", "immich", "--purge"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("restic-pw"),
        "the password is shown once: {stdout}"
    );
    assert!(!dir.path().join("apps/immich").exists());

    let again = Command::new(env!("CARGO_BIN_EXE_myground"))
        .args(["--data-dir", &dir.path().to_string_lossy()])
        .args(["app", "remove", "immich", "--purge"])
        .output()
        .unwrap();
    assert!(!again.status.success(), "nothing left to delete");
}

#[test]
fn app_remove_of_a_removed_app_points_to_purge() {
    let dir = tempfile::tempdir().unwrap();
    myground::config::save_app_state(dir.path(), "immich", &Default::default()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_myground"))
        .args(["--data-dir", &dir.path().to_string_lossy()])
        .args(["app", "remove", "immich"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--purge"), "{stderr}");
    assert!(dir.path().join("apps/immich/state.toml").exists());
}
