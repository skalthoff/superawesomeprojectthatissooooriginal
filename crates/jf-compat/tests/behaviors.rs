//! Classifies every upstream Jellyfin behavior (`behaviors/upstream.json`)
//! against jellyfin-rs and holds the result to `behaviors/status.toml`:
//! an item may move up (missing → stub → partial → implemented) but never
//! down. Refresh the ratchet and `behaviors/GAPS.md` with
//! `JF_COMPAT_BLESS=1 cargo test -p jf-compat --test behaviors`.

use std::path::PathBuf;

use jf_compat::behaviors::{self, Overrides, Source, Upstream};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn behaviors_only_improve() {
    let up = Upstream::load().expect("behaviors/upstream.json");
    let ov = Overrides::load().expect("behaviors/overrides.toml parses");
    let src = Source::scan(&behaviors::workspace()).expect("jellyfin-rs source parses");

    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let run_dir = tmp.join(format!("behaviors-{}", uuid::Uuid::new_v4().simple()));
    let local = jf_compat::server::start(&run_dir)
        .await
        .expect("start jellyfin-rs");
    let probe = behaviors::probe(&local.url, &up)
        .await
        .expect("probe routes");
    drop(local);
    assert!(
        probe.crashed.is_empty(),
        "requests that crashed jellyfin-rs (a handler panicked):\n  {}",
        probe.crashed.join("\n  ")
    );
    let _ = std::fs::remove_dir_all(&run_dir);

    let now = behaviors::classify(&up, &src, &probe, &ov);
    let report = behaviors::report(&up, &now);
    std::fs::write(tmp.join("behaviors-report.md"), &report).unwrap();

    if std::env::var_os("JF_COMPAT_BLESS").is_some() {
        std::fs::write(behaviors::status_file(), behaviors::render_status(&now)).unwrap();
        std::fs::write(behaviors::dir().join("GAPS.md"), &report).unwrap();
        eprintln!("wrote {}", behaviors::status_file().display());
        return;
    }
    let known = behaviors::parse_status(
        &std::fs::read_to_string(behaviors::status_file()).unwrap_or_default(),
    )
    .expect("status.toml parses");
    let (worse, better) = behaviors::compare(&known, &now);
    if !better.is_empty() {
        eprintln!(
            "{} behaviors improved; run with JF_COMPAT_BLESS=1 to raise the ratchet:",
            better.len()
        );
        for b in &better {
            eprintln!("  + {b}");
        }
    }
    let new: Vec<_> = now.keys().filter(|k| !known.contains_key(*k)).collect();
    assert!(
        new.is_empty(),
        "{} inventory items have no recorded status; run with JF_COMPAT_BLESS=1",
        new.len()
    );
    assert!(
        worse.is_empty(),
        "{} behaviors regressed:\n  {}",
        worse.len(),
        worse.join("\n  ")
    );
}
