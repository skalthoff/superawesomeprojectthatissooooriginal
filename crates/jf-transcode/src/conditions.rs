//! Evaluating a profile's conditions (`VideoLevel <= 51`, `VideoRangeType
//! EqualsAny SDR|HDR10`) against a stream.

use jf_core::media::MediaStream;

use crate::profile::ProfileCondition;
use crate::reason::TranscodeReason;

/// What a condition can look at: the video or audio stream being checked
/// plus a few container facts.
#[derive(Debug, Clone, Copy, Default)]
pub struct Subject<'a> {
    pub video: Option<&'a MediaStream>,
    pub audio: Option<&'a MediaStream>,
    pub container_bitrate: Option<i64>,
    pub num_audio_streams: Option<i64>,
    pub num_video_streams: Option<i64>,
    pub is_secondary_audio: bool,
}

enum Val {
    Num(f64),
    Str(String),
    Bool(bool),
}

impl Subject<'_> {
    fn get(&self, property: &str) -> Option<Val> {
        let v = self.video;
        let a = self.audio;
        let num = |x: Option<f64>| x.map(Val::Num);
        let int = |x: Option<i32>| x.map(|i| Val::Num(f64::from(i)));
        match property {
            "Width" => int(v?.width),
            "Height" => int(v?.height),
            "VideoBitDepth" => int(v?.bit_depth),
            "VideoBitrate" => v?.bit_rate.map(|b| Val::Num(b as f64)),
            "VideoFramerate" => num(v?.real_frame_rate.or(v?.average_frame_rate)),
            "VideoLevel" => num(v?.level),
            "VideoProfile" => v?.profile.clone().map(Val::Str),
            "VideoCodecTag" => v?.codec_tag.clone().map(Val::Str),
            "VideoRangeType" => Some(Val::Str(
                v?.video_range_type.clone().unwrap_or_else(|| "SDR".into()),
            )),
            "VideoRange" => Some(Val::Str(
                v?.video_range.clone().unwrap_or_else(|| "SDR".into()),
            )),
            "RefFrames" => int(v?.ref_frames),
            "IsAnamorphic" => Some(Val::Bool(v?.is_anamorphic.unwrap_or(false))),
            "IsInterlaced" => Some(Val::Bool(v?.is_interlaced)),
            "IsAvc" => Some(Val::Bool(v?.is_avc.unwrap_or(true))),
            "NumVideoStreams" => self.num_video_streams.map(|n| Val::Num(n as f64)),
            "AudioChannels" => int(a?.channels),
            "AudioBitrate" => a?.bit_rate.map(|b| Val::Num(b as f64)),
            "AudioSampleRate" => int(a?.sample_rate),
            "AudioBitDepth" => int(a?.bit_depth),
            "AudioProfile" => a?.profile.clone().map(Val::Str),
            "NumAudioStreams" => self.num_audio_streams.map(|n| Val::Num(n as f64)),
            "IsSecondaryAudio" => Some(Val::Bool(self.is_secondary_audio)),
            "ContainerBitrate" => self.container_bitrate.map(|b| Val::Num(b as f64)),
            _ => None,
        }
    }
}

/// Does `cond` hold? Unknown values pass unless the condition is required,
/// as upstream.
#[must_use]
pub fn holds(cond: &ProfileCondition, subject: &Subject<'_>) -> bool {
    let Some(actual) = subject.get(&cond.property) else {
        return !cond.is_required;
    };
    let op = cond.condition.as_str();
    let expected = cond.value.trim();
    match actual {
        Val::Num(n) => {
            if op == "EqualsAny" {
                return expected
                    .split('|')
                    .filter_map(|s| s.trim().parse::<f64>().ok())
                    .any(|e| (e - n).abs() < 1e-6);
            }
            let Ok(e) = expected.parse::<f64>() else {
                return true;
            };
            match op {
                "Equals" => (n - e).abs() < 1e-6,
                "NotEquals" => (n - e).abs() >= 1e-6,
                "LessThanEqual" => n <= e + 1e-6,
                "GreaterThanEqual" => n + 1e-6 >= e,
                _ => true,
            }
        }
        Val::Bool(b) => {
            let e = expected.eq_ignore_ascii_case("true");
            match op {
                "Equals" => b == e,
                "NotEquals" => b != e,
                _ => true,
            }
        }
        Val::Str(s) => {
            let any = || {
                expected
                    .split('|')
                    .map(str::trim)
                    .any(|e| e.eq_ignore_ascii_case(&s))
            };
            match op {
                "Equals" => expected.eq_ignore_ascii_case(&s),
                "NotEquals" => !expected.eq_ignore_ascii_case(&s),
                "EqualsAny" => any(),
                _ => true,
            }
        }
    }
}

/// The reason upstream gives when a condition on `property` fails.
#[must_use]
pub fn failure_reason(property: &str, is_video: bool) -> TranscodeReason {
    use TranscodeReason as R;
    match property {
        "Width" | "Height" => R::VideoResolutionNotSupported,
        "VideoBitDepth" => R::VideoBitDepthNotSupported,
        "VideoBitrate" => R::VideoBitrateNotSupported,
        "VideoFramerate" => R::VideoFramerateNotSupported,
        "VideoLevel" => R::VideoLevelNotSupported,
        "VideoProfile" => R::VideoProfileNotSupported,
        "VideoCodecTag" => R::VideoCodecTagNotSupported,
        "VideoRangeType" | "VideoRange" => R::VideoRangeTypeNotSupported,
        "RefFrames" => R::RefFramesNotSupported,
        "IsAnamorphic" => R::AnamorphicVideoNotSupported,
        "IsInterlaced" => R::InterlacedVideoNotSupported,
        "AudioChannels" => R::AudioChannelsNotSupported,
        "AudioBitrate" => R::AudioBitrateNotSupported,
        "AudioSampleRate" => R::AudioSampleRateNotSupported,
        "AudioBitDepth" => R::AudioBitDepthNotSupported,
        "AudioProfile" => R::AudioProfileNotSupported,
        "IsSecondaryAudio" => R::SecondaryAudioNotSupported,
        "ContainerBitrate" => R::ContainerBitrateExceedsLimit,
        _ if is_video => R::VideoCodecNotSupported,
        _ => R::AudioCodecNotSupported,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cond(c: &str, p: &str, v: &str) -> ProfileCondition {
        ProfileCondition {
            condition: c.into(),
            property: p.into(),
            value: v.into(),
            is_required: false,
        }
    }

    #[test]
    fn numbers_strings_and_bools() {
        let v = MediaStream {
            kind: "Video".into(),
            level: Some(51.0),
            profile: Some("High 10".into()),
            is_interlaced: true,
            video_range_type: Some("HDR10".into()),
            ..MediaStream::default()
        };
        let s = Subject {
            video: Some(&v),
            ..Subject::default()
        };
        assert!(holds(&cond("LessThanEqual", "VideoLevel", "52"), &s));
        assert!(!holds(&cond("LessThanEqual", "VideoLevel", "41"), &s));
        assert!(holds(
            &cond("EqualsAny", "VideoProfile", "high|main|high 10"),
            &s
        ));
        assert!(!holds(&cond("EqualsAny", "VideoProfile", "high|main"), &s));
        assert!(!holds(&cond("NotEquals", "IsInterlaced", "true"), &s));
        assert!(!holds(&cond("EqualsAny", "VideoRangeType", "SDR"), &s));
        assert!(holds(&cond("EqualsAny", "VideoRangeType", "SDR|HDR10"), &s));
        // Unknown values pass unless required.
        assert!(holds(&cond("LessThanEqual", "RefFrames", "4"), &s));
        let mut req = cond("LessThanEqual", "RefFrames", "4");
        req.is_required = true;
        assert!(!holds(&req, &s));
    }
}
