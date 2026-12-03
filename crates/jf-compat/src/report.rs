//! The Markdown report and the known-gaps ratchet.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use crate::runner::{Outcome, ScenarioResult, tally};

/// Which part of the rewrite owns a route, so gaps reach the right people.
pub fn area(operation: &str) -> &'static str {
    let path = operation
        .split_once(' ')
        .map_or(operation, |(_, p)| p)
        .split('?')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let starts = |p: &str| path.starts_with(p);
    if starts("/audio/") && path.contains("lyrics")
        || starts("/artists")
        || starts("/musicgenres")
        || starts("/albums")
        || starts("/playlists")
        || starts("/songs")
        || starts("/audio/")
    {
        "music"
    } else if starts("/mediasegments") || path.contains("/subtitles") {
        "subtitles & intros"
    } else if path.contains("/trickplay") || path.contains(".m3u8") || path.contains("/hls") {
        "transcoding"
    } else if starts("/items/remotesearch") || path.contains("/remoteimages") {
        "metadata"
    } else {
        "core API"
    }
}

pub fn markdown(
    server: &str,
    results: &[ScenarioResult],
    coverage_ops: usize,
    total_ops: usize,
) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "# Client compatibility report\n");
    let _ = writeln!(s, "Server: {server}\n");
    let _ = writeln!(s, "| Client | Passed | Failed | Skipped |");
    let _ = writeln!(s, "| --- | ---: | ---: | ---: |");
    for (client, (p, f, k)) in tally(results) {
        let _ = writeln!(s, "| {client} | {p} | {f} | {k} |");
    }
    let _ = writeln!(
        s,
        "\nRequests covered {coverage_ops} of the {total_ops} operations in Jellyfin's OpenAPI document.\n"
    );

    for r in results {
        let bad: Vec<_> = r
            .steps
            .iter()
            .filter(|st| st.outcome != Outcome::Pass)
            .collect();
        let warnings: Vec<_> = r
            .steps
            .iter()
            .filter(|st| st.outcome == Outcome::Pass && !st.notes.is_empty())
            .collect();
        if bad.is_empty() && warnings.is_empty() {
            continue;
        }
        let _ = writeln!(s, "## {} — {} (`{}`)\n", r.client, r.title, r.id);
        for st in bad {
            let tag = if st.outcome == Outcome::Fail {
                "FAIL"
            } else {
                "skip"
            };
            let owner = area(st.operation.as_deref().unwrap_or(&st.req));
            let status = st.status.map(|c| format!(" → {c}")).unwrap_or_default();
            let _ = writeln!(s, "- **{tag}** `{}`{status} _({owner})_", st.req);
            if let Some(why) = &st.why {
                let _ = writeln!(s, "  - why the client asks: {why}");
            }
            for n in st.notes.iter().take(12) {
                let _ = writeln!(s, "  - {n}");
            }
            if st.notes.len() > 12 {
                let _ = writeln!(s, "  - … {} more", st.notes.len() - 12);
            }
        }
        for st in warnings {
            let _ = writeln!(s, "- warn `{}`", st.req);
            for n in st.notes.iter().take(6) {
                let _ = writeln!(s, "  - {n}");
            }
        }
        let _ = writeln!(s);
    }
    s
}

/// Scenario id -> keys of steps known not to pass on jellyfin-rs.
pub type Gaps = BTreeMap<String, BTreeSet<String>>;

pub fn parse_gaps(text: &str) -> anyhow::Result<Gaps> {
    #[derive(serde::Deserialize)]
    struct File {
        #[serde(default)]
        gaps: Gaps,
    }
    Ok(toml::from_str::<File>(text)?.gaps)
}

pub fn current_gaps(results: &[ScenarioResult]) -> Gaps {
    let mut g = Gaps::new();
    for r in results {
        for st in &r.steps {
            if st.outcome != Outcome::Pass {
                g.entry(r.id.clone()).or_default().insert(st.key.clone());
            }
        }
    }
    g
}

pub fn render_gaps(g: &Gaps) -> String {
    let mut s = String::from(
        "# Client requests that do not work on jellyfin-rs yet, by scenario.\n\
         #\n\
         # The compat test fails when a step NOT listed here stops working (a\n\
         # regression), and prints a notice when a listed one starts working.\n\
         # After implementing something, refresh this file with:\n\
         #\n\
         #   JF_COMPAT_BLESS=1 cargo test -p jf-compat --test clients\n\
         \n[gaps]\n",
    );
    for (id, keys) in g {
        let _ = writeln!(s, "{id:?} = [");
        for k in keys {
            let _ = writeln!(s, "  {k:?},");
        }
        s.push_str("]\n");
    }
    s
}

/// (regressions, newly passing) relative to the known gaps.
pub fn compare(known: &Gaps, now: &Gaps) -> (Vec<String>, Vec<String>) {
    let flat = |g: &Gaps| -> BTreeSet<String> {
        g.iter()
            .flat_map(|(id, ks)| ks.iter().map(move |k| format!("{id}: {k}")))
            .collect()
    };
    let (k, n) = (flat(known), flat(now));
    (
        n.difference(&k).cloned().collect(),
        k.difference(&n).cloned().collect(),
    )
}
