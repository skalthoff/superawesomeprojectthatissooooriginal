//! The `DeviceProfile` a Jellyfin client sends with `PlaybackInfo`: what it
//! can play directly, what it wants transcodes in, and the limits on each
//! codec. Field names and the condition language follow upstream's
//! `MediaBrowser.Model.Dlna`.

use serde::{Deserialize, Deserializer};

/// A client's playback capabilities.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct DeviceProfile {
    /// e.g. "iOS 13+ Download Profile".
    #[serde(deserialize_with = "lenient_string")]
    pub name: String,
    #[serde(deserialize_with = "lenient_i64")]
    pub max_streaming_bitrate: Option<i64>,
    #[serde(deserialize_with = "lenient_i64")]
    pub max_static_bitrate: Option<i64>,
    #[serde(deserialize_with = "lenient_i64")]
    pub music_streaming_transcoding_bitrate: Option<i64>,
    #[serde(deserialize_with = "nullable_vec")]
    pub direct_play_profiles: Vec<DirectPlayProfile>,
    #[serde(deserialize_with = "nullable_vec")]
    pub transcoding_profiles: Vec<TranscodingProfile>,
    #[serde(deserialize_with = "nullable_vec")]
    pub container_profiles: Vec<ContainerProfile>,
    #[serde(deserialize_with = "nullable_vec")]
    pub codec_profiles: Vec<CodecProfile>,
    #[serde(deserialize_with = "nullable_vec")]
    pub subtitle_profiles: Vec<SubtitleProfile>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct DirectPlayProfile {
    #[serde(deserialize_with = "lenient_string")]
    pub container: String,
    #[serde(deserialize_with = "lenient_string")]
    pub audio_codec: String,
    #[serde(deserialize_with = "lenient_string")]
    pub video_codec: String,
    #[serde(rename = "Type", deserialize_with = "lenient_string")]
    pub kind: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct TranscodingProfile {
    #[serde(deserialize_with = "lenient_string")]
    pub container: String,
    #[serde(rename = "Type", deserialize_with = "lenient_string")]
    pub kind: String,
    #[serde(deserialize_with = "lenient_string")]
    pub video_codec: String,
    #[serde(deserialize_with = "lenient_string")]
    pub audio_codec: String,
    /// `hls` or `http`.
    #[serde(deserialize_with = "lenient_string")]
    pub protocol: String,
    /// `Streaming` or `Static`.
    #[serde(deserialize_with = "lenient_string")]
    pub context: String,
    #[serde(deserialize_with = "lenient_i64")]
    pub max_audio_channels: Option<i64>,
    #[serde(deserialize_with = "lenient_i64")]
    pub min_segments: Option<i64>,
    #[serde(deserialize_with = "lenient_i64")]
    pub segment_length: Option<i64>,
    #[serde(deserialize_with = "lenient_bool")]
    pub break_on_non_key_frames: bool,
    #[serde(deserialize_with = "lenient_bool")]
    pub copy_timestamps: bool,
    #[serde(deserialize_with = "lenient_bool")]
    pub enable_subtitles_in_manifest: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ContainerProfile {
    #[serde(rename = "Type", deserialize_with = "lenient_string")]
    pub kind: String,
    #[serde(deserialize_with = "lenient_string")]
    pub container: String,
    #[serde(deserialize_with = "nullable_vec")]
    pub conditions: Vec<ProfileCondition>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct CodecProfile {
    /// `Video`, `VideoAudio` or `Audio`.
    #[serde(rename = "Type", deserialize_with = "lenient_string")]
    pub kind: String,
    #[serde(deserialize_with = "lenient_string")]
    pub codec: String,
    #[serde(deserialize_with = "lenient_string")]
    pub container: String,
    #[serde(deserialize_with = "lenient_string")]
    pub sub_container: String,
    #[serde(deserialize_with = "nullable_vec")]
    pub conditions: Vec<ProfileCondition>,
    /// The profile only applies when all of these hold.
    #[serde(deserialize_with = "nullable_vec")]
    pub apply_conditions: Vec<ProfileCondition>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ProfileCondition {
    /// `Equals`, `NotEquals`, `LessThanEqual`, `GreaterThanEqual`,
    /// `EqualsAny`.
    #[serde(deserialize_with = "lenient_string")]
    pub condition: String,
    #[serde(deserialize_with = "lenient_string")]
    pub property: String,
    #[serde(deserialize_with = "lenient_string")]
    pub value: String,
    #[serde(deserialize_with = "lenient_bool")]
    pub is_required: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SubtitleProfile {
    #[serde(deserialize_with = "lenient_string")]
    pub format: String,
    /// `Encode`, `Embed`, `External`, `Hls`, `Drop`.
    #[serde(deserialize_with = "lenient_string")]
    pub method: String,
    #[serde(deserialize_with = "lenient_string")]
    pub container: String,
}

/// Does a comma-separated profile list allow `value`? An empty list allows
/// everything, as upstream.
#[must_use]
pub fn list_allows(list: &str, value: Option<&str>) -> bool {
    let list = list.trim();
    if list.is_empty() {
        return true;
    }
    let Some(value) = value else {
        return false;
    };
    let wanted = normalize_codec(value);
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .any(|item| {
            // `-mkv` style negation is legal in profiles.
            if let Some(neg) = item.strip_prefix('-') {
                return normalize_codec(neg) != wanted;
            }
            normalize_codec(item) == wanted
        })
}

/// Does a container list allow this file's container? Containers have
/// aliases (`mkv`/`matroska`/`webm`, `mp4`/`m4v`/`mov`).
#[must_use]
pub fn container_allows(list: &str, container: Option<&str>) -> bool {
    let list = list.trim();
    if list.is_empty() {
        return true;
    }
    let Some(container) = container else {
        return false;
    };
    // A probed container can itself be a list (`mov,mp4,m4a`).
    container.split(',').map(normalize_container).any(|have| {
        list.split(',')
            .map(normalize_container)
            .any(|allowed| allowed == have)
    })
}

fn normalize_container(c: &str) -> String {
    match c.trim().to_ascii_lowercase().as_str() {
        "matroska" | "mkv" => "mkv".into(),
        "m4v" | "mov" | "mp4" | "m4a" | "3gp" => "mp4".into(),
        "mpegts" | "m2ts" | "mts" | "ts" => "ts".into(),
        other => other.into(),
    }
}

/// Codec names as profiles spell them.
#[must_use]
pub fn normalize_codec(c: &str) -> String {
    match c.trim().to_ascii_lowercase().as_str() {
        "h265" | "hevc" | "hvc1" | "hev1" => "hevc".into(),
        "avc" | "h264" | "avc1" => "h264".into(),
        "mpeg2" | "mpeg2video" => "mpeg2video".into(),
        "dts" | "dca" => "dts".into(),
        other => other.into(),
    }
}

fn nullable_vec<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

/// Strings, but clients send `null` and numbers too.
fn lenient_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => s,
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    })
}

/// Numbers, but some clients send them as strings.
fn lenient_i64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

fn lenient_bool<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::Bool(b) => b,
        serde_json::Value::String(s) => s.eq_ignore_ascii_case("true"),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_web_client_profile() {
        let p: DeviceProfile = serde_json::from_str(
            r#"{
              "MaxStreamingBitrate": 120000000,
              "DirectPlayProfiles": [
                {"Container":"webm","Type":"Video","VideoCodec":"vp8,vp9,av1","AudioCodec":"vorbis,opus"},
                {"Container":"mp4,m4v","Type":"Video","VideoCodec":"h264,hevc","AudioCodec":"aac,mp3"}
              ],
              "TranscodingProfiles": [
                {"Container":"ts","Type":"Video","AudioCodec":"aac,mp3","VideoCodec":"h264",
                 "Context":"Streaming","Protocol":"hls","MaxAudioChannels":"2",
                 "MinSegments":"1","BreakOnNonKeyFrames":true}
              ],
              "CodecProfiles": [
                {"Type":"Video","Codec":"h264","Conditions":[
                  {"Condition":"LessThanEqual","Property":"VideoLevel","Value":"52","IsRequired":false}
                ]}
              ],
              "SubtitleProfiles": null
            }"#,
        )
        .unwrap();
        assert_eq!(p.max_streaming_bitrate, Some(120_000_000));
        assert_eq!(p.transcoding_profiles[0].max_audio_channels, Some(2));
        assert!(p.transcoding_profiles[0].break_on_non_key_frames);
        assert_eq!(p.codec_profiles[0].conditions[0].value, "52");
        assert!(p.subtitle_profiles.is_empty());
    }

    #[test]
    fn lists() {
        assert!(list_allows("", Some("anything")));
        assert!(list_allows("h264,hevc", Some("h265")));
        assert!(!list_allows("h264", Some("hevc")));
        assert!(!list_allows("h264", None));
        assert!(list_allows("-mkv", Some("mp4")));
        assert!(container_allows("mp4,m4v", Some("mov,mp4,m4a,3gp")));
        assert!(container_allows("mkv", Some("matroska")));
        assert!(!container_allows("webm", Some("mkv")));
    }
}
