//! Where API tests keep their data: one temp dir per test process, deleted when it exits (a router can outlive its test).
//! A killed test process still leaves its dir.

use std::path::PathBuf;
use std::sync::OnceLock;

static DIR: OnceLock<PathBuf> = OnceLock::new();

unsafe extern "C" {
    fn atexit(f: extern "C" fn()) -> std::ffi::c_int;
}

extern "C" fn delete() {
    let Some(dir) = DIR.get() else { return };
    // A server still running can add a file meanwhile.
    for _ in 0..10 {
        if std::fs::remove_dir_all(dir).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

pub fn dir() -> PathBuf {
    DIR.get_or_init(|| {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let dir =
            std::env::temp_dir().join(format!("myground-test-{}-{now:x}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        unsafe { atexit(delete) };
        dir
    })
    .clone()
}
