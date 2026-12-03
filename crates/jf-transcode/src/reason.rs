//! Why a file can't be played as it is: upstream's `TranscodeReason` names,
//! which clients show in their playback info overlays.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TranscodeReason {
    ContainerNotSupported,
    VideoCodecNotSupported,
    AudioCodecNotSupported,
    SubtitleCodecNotSupported,
    AudioIsExternal,
    SecondaryAudioNotSupported,
    VideoProfileNotSupported,
    VideoLevelNotSupported,
    VideoResolutionNotSupported,
    VideoBitDepthNotSupported,
    VideoFramerateNotSupported,
    RefFramesNotSupported,
    AnamorphicVideoNotSupported,
    InterlacedVideoNotSupported,
    AudioChannelsNotSupported,
    AudioProfileNotSupported,
    AudioSampleRateNotSupported,
    AudioBitDepthNotSupported,
    ContainerBitrateExceedsLimit,
    VideoBitrateNotSupported,
    AudioBitrateNotSupported,
    UnknownVideoStreamInfo,
    UnknownAudioStreamInfo,
    DirectPlayError,
    VideoRangeTypeNotSupported,
    VideoCodecTagNotSupported,
}

impl TranscodeReason {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        use TranscodeReason as R;
        match self {
            R::ContainerNotSupported => "ContainerNotSupported",
            R::VideoCodecNotSupported => "VideoCodecNotSupported",
            R::AudioCodecNotSupported => "AudioCodecNotSupported",
            R::SubtitleCodecNotSupported => "SubtitleCodecNotSupported",
            R::AudioIsExternal => "AudioIsExternal",
            R::SecondaryAudioNotSupported => "SecondaryAudioNotSupported",
            R::VideoProfileNotSupported => "VideoProfileNotSupported",
            R::VideoLevelNotSupported => "VideoLevelNotSupported",
            R::VideoResolutionNotSupported => "VideoResolutionNotSupported",
            R::VideoBitDepthNotSupported => "VideoBitDepthNotSupported",
            R::VideoFramerateNotSupported => "VideoFramerateNotSupported",
            R::RefFramesNotSupported => "RefFramesNotSupported",
            R::AnamorphicVideoNotSupported => "AnamorphicVideoNotSupported",
            R::InterlacedVideoNotSupported => "InterlacedVideoNotSupported",
            R::AudioChannelsNotSupported => "AudioChannelsNotSupported",
            R::AudioProfileNotSupported => "AudioProfileNotSupported",
            R::AudioSampleRateNotSupported => "AudioSampleRateNotSupported",
            R::AudioBitDepthNotSupported => "AudioBitDepthNotSupported",
            R::ContainerBitrateExceedsLimit => "ContainerBitrateExceedsLimit",
            R::VideoBitrateNotSupported => "VideoBitrateNotSupported",
            R::AudioBitrateNotSupported => "AudioBitrateNotSupported",
            R::UnknownVideoStreamInfo => "UnknownVideoStreamInfo",
            R::UnknownAudioStreamInfo => "UnknownAudioStreamInfo",
            R::DirectPlayError => "DirectPlayError",
            R::VideoRangeTypeNotSupported => "VideoRangeTypeNotSupported",
            R::VideoCodecTagNotSupported => "VideoCodecTagNotSupported",
        }
    }

    /// Does this reason concern the video stream (so video can't be copied)?
    #[must_use]
    pub fn is_video(self) -> bool {
        use TranscodeReason as R;
        matches!(
            self,
            R::VideoCodecNotSupported
                | R::VideoProfileNotSupported
                | R::VideoLevelNotSupported
                | R::VideoResolutionNotSupported
                | R::VideoBitDepthNotSupported
                | R::VideoFramerateNotSupported
                | R::RefFramesNotSupported
                | R::AnamorphicVideoNotSupported
                | R::InterlacedVideoNotSupported
                | R::VideoBitrateNotSupported
                | R::UnknownVideoStreamInfo
                | R::VideoRangeTypeNotSupported
                | R::VideoCodecTagNotSupported
        )
    }
}

impl fmt::Display for TranscodeReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
