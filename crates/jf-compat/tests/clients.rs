//! Replays every client scenario against jellyfin-rs and compares the steps
//! that fail with `known-gaps.toml`.
//!
//! - A step that is not a known gap and fails is a regression: the test fails.
//! - A known gap that now passes is printed; refresh the list with
//!   `JF_COMPAT_BLESS=1 cargo test -p jf-compat --test clients`.
//!
//! The full report is written to `target/tmp/compat-report.md` (and to
//! `$JF_COMPAT_REPORT` if set).

use std::path::PathBuf;

use jf_compat::{base_vars, fixtures, report, runner, scenario, server};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clients_against_jellyfin_rs() {
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let media = tmp.join("compat-media");
    let ffmpeg =
        std::env::var_os("JF_COMPAT_FFMPEG").map_or_else(|| "ffmpeg".into(), PathBuf::from);
    fixtures::generate(&media, &ffmpeg).expect("fixture media (is ffmpeg installed?)");

    let run_dir = tmp.join(format!("compat-run-{}", uuid::Uuid::new_v4().simple()));
    let local = server::start(&run_dir).await.expect("start jellyfin-rs");
    let scenarios = scenario::load_dir(&jf_compat::scenario_dir()).expect("scenarios parse");
    let mut r = runner::Runner::new(
        &local.url,
        base_vars(
            &media.display().to_string(),
            "compat-admin",
            "compat-pass-1",
        ),
    );
    // jellyfin-rs scans the tiny fixture library in well under a second.
    r.max_wait = std::time::Duration::from_secs(15);
    let results = r.run_all(&scenarios).await;
    drop(local);
    let _ = std::fs::remove_dir_all(&run_dir);

    let total = jf_compat::openapi::coverage(&r.spec, &r.coverage).len();
    let md = report::markdown(
        "jellyfin-rs (in-process)",
        &results,
        r.coverage.len(),
        total,
    );
    let report_path = tmp.join("compat-report.md");
    std::fs::write(&report_path, &md).unwrap();
    if let Some(p) = std::env::var_os("JF_COMPAT_REPORT") {
        std::fs::write(p, &md).unwrap();
    }

    let now = report::current_gaps(&results);
    let gaps_path = jf_compat::gaps_file();
    if std::env::var_os("JF_COMPAT_BLESS").is_some() {
        std::fs::write(&gaps_path, report::render_gaps(&now)).unwrap();
        eprintln!("wrote {}", gaps_path.display());
        return;
    }
    let known = report::parse_gaps(&std::fs::read_to_string(&gaps_path).unwrap_or_default())
        .expect("known-gaps.toml parses");
    let (regressions, fixed) = report::compare(&known, &now);
    if !fixed.is_empty() {
        eprintln!(
            "{} client requests listed as gaps work now; run with JF_COMPAT_BLESS=1 to update known-gaps.toml:",
            fixed.len()
        );
        for f in &fixed {
            eprintln!("  + {f}");
        }
    }
    assert!(
        regressions.is_empty(),
        "{} client requests that used to work now fail (see {}):\n  {}",
        regressions.len(),
        report_path.display(),
        regressions.join("\n  ")
    );
}
