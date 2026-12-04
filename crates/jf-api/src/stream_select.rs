//! Which audio and subtitle track a video starts with, from the user's
//! playback settings: a port of upstream's `MediaStreamSelector` and
//! `MediaSourceManager.SetDefaultAudioAndSubtitleStreamIndices`.
//!
//! Clients read `DefaultAudioStreamIndex` and `DefaultSubtitleStreamIndex`
//! from the media source to pick the starting tracks, and `PlaybackInfo`
//! uses them when the client doesn't name tracks itself, so a default
//! subtitle the device can't render is burned in from the start.

use jf_db::UserData;
use serde_json::Value;

/// The user's track settings (`UserConfiguration`).
#[derive(Debug, Clone)]
pub struct TrackPrefs {
    pub audio_language: Option<String>,
    pub play_default_audio_track: bool,
    pub subtitle_language: Option<String>,
    pub subtitle_mode: SubtitleMode,
    pub remember_audio: bool,
    pub remember_subtitles: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleMode {
    Default,
    Always,
    OnlyForced,
    None,
    Smart,
}

impl Default for TrackPrefs {
    fn default() -> Self {
        Self {
            audio_language: None,
            play_default_audio_track: true,
            subtitle_language: None,
            subtitle_mode: SubtitleMode::Default,
            remember_audio: true,
            remember_subtitles: true,
        }
    }
}

impl TrackPrefs {
    /// From a stored `UserConfiguration`; missing fields keep upstream's
    /// defaults.
    #[must_use]
    pub fn from_config(c: &Value) -> Self {
        let d = Self::default();
        let s = |k: &str| {
            c[k].as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let b = |k: &str, def: bool| c[k].as_bool().unwrap_or(def);
        Self {
            audio_language: s("AudioLanguagePreference"),
            play_default_audio_track: b("PlayDefaultAudioTrack", d.play_default_audio_track),
            subtitle_language: s("SubtitleLanguagePreference"),
            subtitle_mode: match s("SubtitleMode").as_deref() {
                Some("Always") => SubtitleMode::Always,
                Some("OnlyForced") => SubtitleMode::OnlyForced,
                Some("None") => SubtitleMode::None,
                Some("Smart") => SubtitleMode::Smart,
                _ => SubtitleMode::Default,
            },
            remember_audio: b("RememberAudioSelections", d.remember_audio),
            remember_subtitles: b("RememberSubtitleSelections", d.remember_subtitles),
        }
    }
}

/// The track settings of `user` (upstream defaults without one).
pub async fn prefs_for(
    state: &crate::state::AppState,
    user: Option<jf_core::id::JfId>,
) -> TrackPrefs {
    match user {
        Some(u) => match state.db.user_by_id(u).await {
            Ok(Some(user)) => TrackPrefs::from_config(&user.configuration),
            _ => TrackPrefs::default(),
        },
        None => TrackPrefs::default(),
    }
}

/// Every code a language preference can appear as in a file: upstream's
/// `GetMediaStreamLanguageCodes` (`fre` also matches `fra` and `fr`).
#[must_use]
pub fn language_codes(pref: Option<&str>) -> Vec<String> {
    let Some(pref) = pref.map(str::trim).filter(|p| !p.is_empty()) else {
        return Vec::new();
    };
    let lower = pref.to_ascii_lowercase();
    let mut out = vec![lower.clone()];
    if let Some(c) = jf_core::localization::cultures().iter().find(|c| {
        c.three_letter_iso_language_names.contains(&lower)
            || c.three_letter_iso_language_name.as_deref() == Some(lower.as_str())
            || c.two_letter_iso_language_name == lower
    }) {
        for code in c
            .three_letter_iso_language_names
            .iter()
            .chain(c.three_letter_iso_language_name.iter())
            .chain(std::iter::once(&c.two_letter_iso_language_name))
        {
            if !code.is_empty() && !out.contains(code) {
                out.push(code.clone());
            }
        }
    }
    out
}

/// The fields of a `MediaStream` the choice looks at.
struct S<'a> {
    index: i64,
    language: Option<&'a str>,
    default: bool,
    forced: bool,
    external: bool,
    text: bool,
    supports_external: bool,
}

fn streams<'a>(all: &'a [Value], kind: &str) -> Vec<S<'a>> {
    all.iter()
        .filter(|s| s["Type"] == kind)
        .filter_map(|s| {
            Some(S {
                index: s["Index"].as_i64()?,
                language: s["Language"].as_str(),
                default: s["IsDefault"].as_bool().unwrap_or(false),
                forced: s["IsForced"].as_bool().unwrap_or(false),
                external: s["IsExternal"].as_bool().unwrap_or(false),
                text: s["IsTextSubtitleStream"].as_bool().unwrap_or(false),
                supports_external: s["SupportsExternalStream"].as_bool().unwrap_or(false),
            })
        })
        .collect()
}

fn matches(lang: Option<&str>, prefs: &[String]) -> bool {
    prefs.is_empty() || lang.is_some_and(|l| prefs.iter().any(|p| p.eq_ignore_ascii_case(l)))
}

fn rank(lang: Option<&str>, prefs: &[String]) -> usize {
    lang.and_then(|l| prefs.iter().position(|p| p.eq_ignore_ascii_case(l)))
        .unwrap_or(usize::MAX)
}

fn undefined(lang: Option<&str>) -> bool {
    lang.is_none_or(|l| {
        l.is_empty()
            || ["und", "unknown", "undetermined", "mul", "zxx"]
                .iter()
                .any(|u| u.eq_ignore_ascii_case(l))
    })
}

/// Upstream's `GetStreamScore`.
fn score(s: &S, prefs: &[String]) -> i64 {
    let i = s
        .language
        .and_then(|l| prefs.iter().position(|p| p.eq_ignore_ascii_case(l)));
    let mut v = i.map_or(1, |i| 101 - i as i64);
    for flag in [s.forced, s.default, s.supports_external, s.text, s.external] {
        v = v * 10 + if flag { 2 } else { 1 };
    }
    v
}

fn sorted<'a>(all: &'a [Value], kind: &str, prefs: &[String]) -> Vec<S<'a>> {
    let mut v = streams(all, kind);
    // Stable, like LINQ's OrderByDescending.
    v.sort_by_key(|s| std::cmp::Reverse(score(s, prefs)));
    v
}

/// `MediaStreamSelector.GetDefaultAudioStreamIndex`.
fn default_audio(all: &[Value], prefs: &[String], prefer_default: bool) -> Option<i64> {
    let sorted = sorted(all, "Audio", prefs);
    if prefer_default && let Some(s) = sorted.iter().find(|s| s.default) {
        return Some(s.index);
    }
    sorted.first().map(|s| s.index)
}

fn only_forced<'a, 'b>(sorted: &'b [S<'a>], prefs: &[String]) -> Vec<&'b S<'a>> {
    let mut v: Vec<&S> = sorted
        .iter()
        .filter(|s| s.forced && (matches(s.language, prefs) || undefined(s.language)))
        .collect();
    v.sort_by_key(|s| {
        (
            std::cmp::Reverse(matches(s.language, prefs)),
            std::cmp::Reverse(undefined(s.language)),
        )
    });
    v
}

/// `MediaStreamSelector.GetDefaultSubtitleStreamIndex`.
fn default_subtitle(
    all: &[Value],
    prefs: &[String],
    mode: SubtitleMode,
    audio_language: Option<&str>,
) -> Option<i64> {
    if mode == SubtitleMode::None {
        return None;
    }
    let mut sorted = streams(all, "Subtitle");
    sorted.sort_by_key(|s| {
        (
            std::cmp::Reverse(s.external),
            std::cmp::Reverse(s.default),
            std::cmp::Reverse(!s.forced && matches(s.language, prefs)),
            std::cmp::Reverse(s.forced && matches(s.language, prefs)),
            rank(s.language, prefs),
            std::cmp::Reverse(s.forced && undefined(s.language)),
            std::cmp::Reverse(s.forced),
        )
    });
    let stream = match mode {
        SubtitleMode::Default => sorted.iter().find(|s| s.external || s.default || s.forced),
        SubtitleMode::Smart => {
            let audio_preferred =
                audio_language.is_some_and(|a| prefs.iter().any(|p| p.eq_ignore_ascii_case(a)));
            if audio_preferred {
                only_forced(&sorted, prefs).into_iter().next()
            } else {
                sorted.iter().find(|s| matches(s.language, prefs))
            }
        }
        SubtitleMode::Always => sorted
            .iter()
            .find(|s| !s.forced && matches(s.language, prefs))
            .or_else(|| only_forced(&sorted, prefs).into_iter().next()),
        SubtitleMode::OnlyForced => only_forced(&sorted, prefs).into_iter().next(),
        SubtitleMode::None => None,
    };
    stream.map(|s| s.index)
}

/// Set `DefaultAudioStreamIndex` and `DefaultSubtitleStreamIndex` on a
/// video's media source for this user, remembering their last picks for
/// this item when their settings say to.
pub fn apply(source: &mut Value, prefs: &TrackPrefs, data: Option<&UserData>) {
    let all: Vec<Value> = source["MediaStreams"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let has = |kind: &str, i: i64| all.iter().any(|s| s["Type"] == kind && s["Index"] == i);

    let remembered_audio = data
        .and_then(|d| d.audio_stream_index)
        .filter(|_| prefs.remember_audio)
        .map(i64::from)
        .filter(|i| has("Audio", *i));
    let audio = remembered_audio.or_else(|| {
        default_audio(
            &all,
            &language_codes(prefs.audio_language.as_deref()),
            prefs.play_default_audio_track,
        )
    });
    source["DefaultAudioStreamIndex"] = audio.into();

    let remembered_sub = data
        .and_then(|d| d.subtitle_stream_index)
        .filter(|_| prefs.remember_subtitles && prefs.subtitle_mode != SubtitleMode::None)
        .map(i64::from)
        .filter(|&i| {
            i == -1
                || all.iter().any(|s| {
                    s["Type"] == "Subtitle"
                        && s["Index"] == i
                        // "Only forced" rules full tracks out, remembered or not.
                        && (prefs.subtitle_mode != SubtitleMode::OnlyForced
                            || s["IsForced"].as_bool().unwrap_or(false))
                })
        });
    let sub = remembered_sub.or_else(|| {
        let audio_language = audio.and_then(|a| {
            all.iter()
                .find(|s| s["Type"] == "Audio" && s["Index"] == a)
                .and_then(|s| s["Language"].as_str())
        });
        default_subtitle(
            &all,
            &language_codes(prefs.subtitle_language.as_deref()),
            prefs.subtitle_mode,
            audio_language,
        )
    });
    source["DefaultSubtitleStreamIndex"] = sub.into();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn st(i: i64, kind: &str, lang: &str, default: bool, forced: bool, external: bool) -> Value {
        json!({
            "Index": i, "Type": kind, "Language": lang, "IsDefault": default,
            "IsForced": forced, "IsExternal": external, "IsTextSubtitleStream": kind == "Subtitle",
            "SupportsExternalStream": kind == "Subtitle",
        })
    }

    fn source() -> Value {
        // A Japanese film: jpn default, eng dub, eng signs (forced), eng
        // full subs, and a sidecar Spanish srt.
        json!({ "MediaStreams": [
            st(0, "Video", "", false, false, false),
            st(1, "Audio", "jpn", true, false, false),
            st(2, "Audio", "eng", false, false, false),
            st(3, "Subtitle", "eng", false, true, false),
            st(4, "Subtitle", "eng", false, false, false),
            st(5, "Subtitle", "spa", false, false, true),
        ]})
    }

    fn pick(prefs: &TrackPrefs, data: Option<&UserData>) -> (Value, Value) {
        let mut s = source();
        apply(&mut s, prefs, data);
        (
            s["DefaultAudioStreamIndex"].clone(),
            s["DefaultSubtitleStreamIndex"].clone(),
        )
    }

    #[test]
    fn defaults_follow_flags_and_sidecars() {
        // Default mode shows a sidecar file, like upstream.
        assert_eq!(pick(&TrackPrefs::default(), None), (json!(1), json!(5)));
    }

    #[test]
    fn language_preferences() {
        let p = TrackPrefs {
            audio_language: Some("eng".into()),
            play_default_audio_track: false,
            subtitle_language: Some("eng".into()),
            subtitle_mode: SubtitleMode::Smart,
            ..TrackPrefs::default()
        };
        // English audio, so Smart only shows forced English.
        assert_eq!(pick(&p, None), (json!(2), json!(3)));
        let p = TrackPrefs {
            audio_language: Some("eng".into()),
            subtitle_language: Some("eng".into()),
            subtitle_mode: SubtitleMode::Smart,
            ..TrackPrefs::default()
        };
        // The default (Japanese) track wins; Smart then shows full English.
        assert_eq!(pick(&p, None), (json!(1), json!(4)));
        let p = TrackPrefs {
            subtitle_language: Some("eng".into()),
            subtitle_mode: SubtitleMode::Always,
            ..TrackPrefs::default()
        };
        assert_eq!(pick(&p, None).1, json!(4));
        let p = TrackPrefs {
            subtitle_mode: SubtitleMode::None,
            ..TrackPrefs::default()
        };
        assert_eq!(pick(&p, None).1, Value::Null);
    }

    #[test]
    fn bibliographic_and_terminology_codes_match() {
        let mut s = json!({ "MediaStreams": [
            st(0, "Audio", "fra", false, false, false),
            st(1, "Audio", "ger", false, false, false),
        ]});
        let p = TrackPrefs {
            audio_language: Some("deu".into()),
            play_default_audio_track: false,
            ..TrackPrefs::default()
        };
        apply(&mut s, &p, None);
        assert_eq!(s["DefaultAudioStreamIndex"], 1);
    }

    #[test]
    fn remembered_picks_win_when_still_valid() {
        let d = UserData {
            audio_stream_index: Some(2),
            subtitle_stream_index: Some(-1),
            ..UserData::default()
        };
        assert_eq!(
            pick(&TrackPrefs::default(), Some(&d)),
            (json!(2), json!(-1))
        );
        let gone = UserData {
            audio_stream_index: Some(9),
            ..UserData::default()
        };
        assert_eq!(pick(&TrackPrefs::default(), Some(&gone)).0, json!(1));
        let off = TrackPrefs {
            remember_audio: false,
            ..TrackPrefs::default()
        };
        assert_eq!(pick(&off, Some(&d)).0, json!(1));
    }
}
