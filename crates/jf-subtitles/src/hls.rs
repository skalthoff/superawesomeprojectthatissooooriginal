//! The HLS subtitle playlist (`subtitles.m3u8`): the track cut into
//! WebVTT segments that line up with the video's.

use std::fmt::Write as _;

/// .NET ticks per second.
const TICKS_PER_SECOND: i64 = 10_000_000;

/// Upstream's `GetSubtitlePlaylist`. Each segment URL is relative to the
/// playlist, so it resolves to `.../Subtitles/{index}/stream.vtt`.
#[must_use]
pub fn playlist(runtime_ticks: i64, segment_seconds: i64, token: &str) -> Option<String> {
    if runtime_ticks <= 0 || segment_seconds <= 0 {
        return None;
    }
    let seg = segment_seconds * TICKS_PER_SECOND;
    let mut out = format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:{segment_seconds}\n#EXT-X-VERSION:3\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n"
    );
    let mut pos = 0;
    while pos < runtime_ticks {
        let len = seg.min(runtime_ticks - pos);
        let end = (pos + seg).min(runtime_ticks);
        // Seconds with up to 7 decimals, like .NET's TotalSeconds.
        let secs = len as f64 / TICKS_PER_SECOND as f64;
        let _ = write!(
            out,
            "#EXTINF:{secs},\nstream.vtt?CopyTimestamps=true&AddVttTimeMap=true&StartPositionTicks={pos}&EndPositionTicks={end}&ApiKey={token}\n"
        );
        pos += seg;
    }
    out.push_str("#EXT-X-ENDLIST\n");
    Some(out)
}

/// Add HLS's timestamp map to a WebVTT document, as upstream does for
/// `AddVttTimeMap`: cue times are media times, MPEG-TS starts at 900000.
#[must_use]
pub fn add_time_map(vtt: &str) -> String {
    vtt.replacen(
        "WEBVTT",
        "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000",
        1,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_cover_the_runtime() {
        let p = playlist(25 * TICKS_PER_SECOND, 10, "tok").unwrap();
        let lines: Vec<&str> = p.lines().collect();
        assert_eq!(lines[1], "#EXT-X-TARGETDURATION:10");
        assert_eq!(lines.iter().filter(|l| l.starts_with("#EXTINF")).count(), 3);
        assert!(p.contains("#EXTINF:5,\nstream.vtt?CopyTimestamps=true&AddVttTimeMap=true&StartPositionTicks=200000000&EndPositionTicks=250000000&ApiKey=tok\n"));
        assert!(p.ends_with("#EXT-X-ENDLIST\n"));
        assert!(playlist(0, 10, "t").is_none());
    }
}
