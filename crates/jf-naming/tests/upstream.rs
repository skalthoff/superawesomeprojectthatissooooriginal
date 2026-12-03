//! Upstream Jellyfin's naming test cases, replayed against the port.
//!
//! Fixtures in `tests/fixtures` are extracted from
//! `tests/Jellyfin.Naming.Tests` in the Jellyfin repository, keyed by the
//! upstream test method name. Every case must pass; failures are collected
//! so one run shows all of them.

use jf_naming::{clean, episode, extensions, season, series, video};
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn rows<'a>(v: &'a Value, method: &str) -> &'a [Value] {
    v[method]
        .as_array()
        .unwrap_or_else(|| panic!("no fixture rows for {method}"))
}

fn s(v: &Value) -> Option<&str> {
    v.as_str()
}

fn i(v: &Value) -> Option<i32> {
    v.as_i64().map(|n| i32::try_from(n).unwrap())
}

/// Case-insensitive, with upstream's empty string meaning "no name".
fn eq_ci(a: Option<&str>, b: Option<&str>) -> bool {
    let a = a.filter(|x| !x.is_empty());
    let b = b.filter(|x| !x.is_empty());
    match (a, b) {
        (Some(a), Some(b)) => a.to_lowercase() == b.to_lowercase(),
        (a, b) => a == b,
    }
}

/// Upstream's `EpisodeResolver.Resolve`: only video files are parsed.
fn resolve(path: &str, filter: episode::Filter) -> Option<episode::EpisodePath> {
    if !extensions::is_video(path) {
        return None;
    }
    episode::parse_with(path, false, filter, true)
}

struct Failures(Vec<String>);

impl Failures {
    fn check(&mut self, ok: bool, msg: impl FnOnce() -> String) {
        if !ok {
            self.0.push(msg());
        }
    }
}

impl Drop for Failures {
    fn drop(&mut self) {
        if !self.0.is_empty() && !std::thread::panicking() {
            panic!(
                "{} case(s) failed:\n  {}",
                self.0.len(),
                self.0.join("\n  ")
            );
        }
    }
}

#[test]
fn episode_path_parser() {
    let f = fixture("episode_path_parser");
    let mut fails = Failures(vec![]);
    for r in rows(&f, "ParseEpisodesCorrectly") {
        let path = s(&r[0]).unwrap();
        let res = episode::parse(path, r[1].as_bool().unwrap());
        fails.check(
            res.as_ref().is_some_and(|res| {
                eq_ci(res.series_name.as_deref(), s(&r[2]))
                    && res.series_name.as_deref().unwrap_or("") == s(&r[2]).unwrap_or("")
                    && res.season_number == i(&r[3])
                    && res.episode_number == i(&r[4])
            }),
            || format!("{path}: got {res:?}, want {r}"),
        );
    }
    for r in rows(&f, "EpisodePathParserTest_DifferentExpressionsParameters") {
        let filter = episode::Filter {
            is_named: r[1].as_bool(),
            is_optimistic: r[2].as_bool(),
            supports_absolute_numbers: None,
        };
        let path = s(&r[0]).unwrap();
        fails.check(
            episode::parse_with(path, false, filter, true).is_some(),
            || format!("{path}: expected a match with {filter:?}"),
        );
    }
    fails.check(
        episode::parse("Series Special (1920x1080).mkv", false).is_none(),
        || "pixel size parsed as an episode".into(),
    );
}

#[test]
fn season_path_parser() {
    let f = fixture("season_path_parser");
    let mut fails = Failures(vec![]);
    for r in rows(&f, "GetSeasonNumberFromPathTest") {
        let path = s(&r[0]).unwrap();
        let res = season::parse(path, s(&r[1]), true, true);
        let number = res.map(|x| x.number);
        let is_folder = res.is_some_and(|x| x.is_season_folder);
        fails.check(
            number == i(&r[2]) && is_folder == r[3].as_bool().unwrap(),
            || {
                format!(
                    "{path} (parent {:?}): got {res:?}, want {} / {}",
                    r[1], r[2], r[3]
                )
            },
        );
    }
}

#[test]
fn clean_date_time() {
    let f = fixture("clean_date_time");
    let mut fails = Failures(vec![]);
    for r in rows(&f, "CleanDateTimeTest") {
        let input = s(&r[0]).unwrap();
        let name = input.rsplit('/').next().unwrap();
        let res = clean::clean_date_time(name);
        fails.check(
            eq_ci(Some(&res.name), s(&r[1])) && res.year == i(&r[2]),
            || format!("{input:?}: got {res:?}, want {} / {}", r[1], r[2]),
        );
    }
}

#[test]
fn clean_string() {
    let f = fixture("clean_string");
    let mut fails = Failures(vec![]);
    for r in rows(&f, "CleanStringTest_NeedsCleaning_Success") {
        let input = s(&r[0]).unwrap();
        let res = clean::clean_string(input);
        fails.check(res.as_deref() == s(&r[1]), || {
            format!("{input:?}: got {res:?}, want {}", r[1])
        });
    }
    for r in rows(&f, "CleanStringTest_DoesntNeedCleaning_False") {
        let input = s(&r[0]).unwrap_or("");
        let res = clean::clean_string(input);
        fails.check(res.is_none(), || {
            format!("{input:?}: expected no cleaning, got {res:?}")
        });
    }
}

#[test]
fn episode_numbers() {
    let mut fails = Failures(vec![]);
    let f = fixture("episode_number");
    for r in rows(&f, "GetEpisodeNumberFromFileTest") {
        let path = s(&r[0]).unwrap();
        let got = episode::parse(path, false).and_then(|x| x.episode_number);
        fails.check(got == i(&r[1]), || {
            format!("{path}: got {got:?}, want {}", r[1])
        });
    }
    let f = fixture("episode_number_without_season");
    for r in rows(&f, "GetEpisodeNumberFromFileTest") {
        let path = s(&r[1]).unwrap();
        let got = resolve(path, episode::Filter::default()).and_then(|x| x.episode_number);
        fails.check(got == i(&r[0]), || {
            format!("{path}: got {got:?}, want {}", r[0])
        });
    }
    let f = fixture("absolute_episode_number");
    for r in rows(&f, "GetEpisodeNumberFromFileTest") {
        let path = s(&r[0]).unwrap();
        let filter = episode::Filter {
            supports_absolute_numbers: Some(true),
            ..Default::default()
        };
        let got = resolve(path, filter).and_then(|x| x.episode_number);
        fails.check(got == i(&r[1]), || {
            format!("{path}: got {got:?}, want {}", r[1])
        });
    }
}

#[test]
fn multi_episode() {
    let f = fixture("multi_episode");
    let mut fails = Failures(vec![]);
    for r in rows(&f, "TestGetEndingEpisodeNumberFromFile") {
        let path = s(&r[0]).unwrap();
        let got = episode::parse(path, false).and_then(|x| x.ending_episode_number);
        fails.check(got == i(&r[1]), || {
            format!("{path}: got {got:?}, want {}", r[1])
        });
    }
}

#[test]
fn season_numbers_from_episode_files() {
    let f = fixture("season_number");
    let mut fails = Failures(vec![]);
    for r in rows(&f, "GetSeasonNumberFromEpisodeFileTest") {
        let path = s(&r[0]).unwrap();
        let got = resolve(path, episode::Filter::default()).and_then(|x| x.season_number);
        fails.check(got == i(&r[1]), || {
            format!("{path}: got {got:?}, want {}", r[1])
        });
    }
}

#[test]
fn series_path_parser() {
    let f = fixture("series_path_parser");
    let mut fails = Failures(vec![]);
    for r in rows(&f, "SeriesPathParserParseTest") {
        let path = s(&r[0]).unwrap();
        let got = series::parse(path);
        fails.check(got.as_deref() == s(&r[1]), || {
            format!("{path}: got {got:?}, want {}", r[1])
        });
    }
}

#[test]
fn simple_episodes() {
    let f = fixture("simple_episode");
    let mut fails = Failures(vec![]);
    for r in rows(&f, "TestSimple") {
        let path = s(&r[0]).unwrap();
        let res = resolve(path, episode::Filter::default());
        fails.check(
            res.as_ref().is_some_and(|x| {
                eq_ci(x.series_name.as_deref(), s(&r[1]))
                    && x.season_number == i(&r[2])
                    && x.episode_number == i(&r[3])
                    && r.get(4).is_none_or(|e| x.ending_episode_number == i(e))
            }),
            || format!("{path}: got {res:?}, want {r}"),
        );
    }
}

#[test]
fn daily_episodes() {
    let f = fixture("daily_episode");
    let mut fails = Failures(vec![]);
    for r in rows(&f, "Test") {
        let path = s(&r[0]).unwrap();
        let res = resolve(path, episode::Filter::default());
        fails.check(
            res.as_ref().is_some_and(|x| {
                x.season_number.is_none()
                    && x.episode_number.is_none()
                    && x.year == i(&r[2])
                    && x.month == r[3].as_u64().map(|n| u32::try_from(n).unwrap())
                    && x.day == r[4].as_u64().map(|n| u32::try_from(n).unwrap())
                    && eq_ci(x.series_name.as_deref(), s(&r[1]))
            }),
            || format!("{path}: got {res:?}, want {r}"),
        );
    }
}

/// Cases from code review, beyond upstream's own suite.
#[test]
fn review_regressions() {
    let r = episode::parse("/Show/Show S01E25-10.mkv", false).unwrap();
    assert_eq!(r.episode_number, Some(25));
    assert_eq!(
        r.ending_episode_number, None,
        "a range can't end before it starts"
    );

    assert_eq!(
        season::parse("/movies/2001 A Space Odyssey", None, false, false),
        None
    );
    assert_eq!(season::parse("/movies/2", None, false, false), None);

    // Optimistic rules must not run on series folders ("264" is not S02E64).
    assert_eq!(
        series::parse("/TV/Silo.S03.1080p.WEB-DL.DDP5.1.H.264-GROUP").as_deref(),
        Some("Silo")
    );
    let r = episode::parse("/Show S01E12 - S01E03-E04.mkv", false).unwrap();
    assert_eq!(
        (r.episode_number, r.ending_episode_number),
        (Some(12), None)
    );
    assert_eq!(
        video::extra_type("/m/trailer2.mp4", None),
        Some(video::ExtraType::Trailer)
    );
    assert_eq!(
        season::parse("/tv/Show/Season 2", Some("/tv/Show"), false, false).map(|s| s.number),
        Some(2)
    );
}
