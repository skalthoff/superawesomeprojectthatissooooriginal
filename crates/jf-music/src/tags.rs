//! Reading audio tags and stream facts with `lofty`, mapped onto item
//! fields the way upstream's `AudioFileProber` maps ATL's.
//!
//! Reading tags this way touches only the start (and for some formats the
//! end) of each file, where ffprobe would decode headers through a
//! subprocess; on 157,000 tracks on spinning disks that is the difference
//! between minutes and hours.

use std::path::Path;

use chrono::NaiveDate;
use jf_core::media::{MediaInfo, MediaStream};
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};

use crate::names::TagOptions;

/// What a track's tags and stream say.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioTags {
    pub title: Option<String>,
    pub album: Option<String>,
    pub artists: Vec<String>,
    /// Falls back to `artists` when the file has no album artist, as
    /// upstream does.
    pub album_artists: Vec<String>,
    pub composers: Vec<String>,
    pub genres: Vec<String>,
    pub track_number: Option<i32>,
    pub disc_number: Option<i32>,
    pub year: Option<i32>,
    pub premiere_date: Option<NaiveDate>,
    /// Jellyfin provider name (`MusicBrainzAlbum`, ...) to id.
    pub provider_ids: Vec<(&'static str, String)>,
    /// ReplayGain track gain in dB (`NormalizationGain`).
    pub normalization_gain: Option<f32>,
    /// The file carries lyrics in its tags.
    pub has_embedded_lyrics: bool,
    /// Container, bitrate, runtime and the audio stream.
    pub media: MediaInfo,
}

/// Why a file's tags could not be read.
#[derive(Debug, thiserror::Error)]
#[error("cannot read tags: {0}")]
pub struct TagError(String);

impl From<lofty::error::FileParseError> for TagError {
    fn from(e: lofty::error::FileParseError) -> Self {
        Self(e.to_string())
    }
}

impl From<std::io::Error> for TagError {
    fn from(e: std::io::Error) -> Self {
        Self(e.to_string())
    }
}

/// Read a track's tags and stream facts. Blocking.
///
/// # Errors
/// If the file can't be opened or isn't a format lofty reads (WMA, DSF,
/// MKA and a few others); those fall back to ffprobe.
pub fn read(path: &Path, opts: &TagOptions) -> Result<AudioTags, TagError> {
    let file = Probe::open(path)?
        .options(ParseOptions::new().read_cover_art(false))
        .guess_file_type()?
        .read()?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let media = media_info(file.file_type(), file.properties(), ext.as_deref());
    let mut tags = file
        .primary_tag()
        .or_else(|| file.first_tag())
        .map(|t| from_tag(t, opts))
        .unwrap_or_default();
    tags.media = media;
    Ok(tags)
}

/// Text cut at the first NUL, trimmed, `None` when empty. Upstream drops
/// what follows a stray NUL the same way.
fn clean(s: &str) -> Option<String> {
    let s = s.split('\0').next().unwrap_or_default().trim();
    (!s.is_empty()).then(|| s.to_owned())
}

fn strings(tag: &Tag, key: ItemKey) -> Vec<&str> {
    tag.get_strings(key).collect()
}

/// The first MusicBrainz id in a possibly multi-valued tag.
fn first_mbid(tag: &Tag, key: ItemKey) -> Option<String> {
    let raw = tag.get_strings(key).next()?;
    let first = raw.split(['\0', ';', '/']).next()?.trim();
    (!first.is_empty()).then(|| first.to_owned())
}

/// An ISRC in its canonical 12-character form (`USRC17607839`), from a
/// tag that may hold hyphens, spaces, lower case or several values.
pub fn isrc(raw: &str) -> Option<String> {
    raw.split(['\0', ';', '/', ','])
        .map(|v| {
            v.chars()
                .filter(|c| !matches!(c, '-' | ' ' | '_'))
                .collect::<String>()
                .to_ascii_uppercase()
        })
        .find(|v| {
            let b = v.as_bytes();
            b.len() == 12
                && b[..2].iter().all(u8::is_ascii_uppercase)
                && b[2..5].iter().all(u8::is_ascii_alphanumeric)
                && b[5..].iter().all(u8::is_ascii_digit)
        })
}

/// A UPC/EAN barcode as 8 to 14 digits, from a tag that may hold spaces
/// or hyphens. Anything else (catalogue numbers, "none") is dropped.
pub fn barcode(raw: &str) -> Option<String> {
    raw.split(['\0', ';', '/', ','])
        .map(|v| {
            v.chars()
                .filter(|c| !matches!(c, '-' | ' '))
                .collect::<String>()
        })
        .find(|v| (8..=14).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit()))
}

fn from_tag(tag: &Tag, opts: &TagOptions) -> AudioTags {
    let names = |preferred: ItemKey, standard: ItemKey| -> Vec<String> {
        let mut v = Vec::new();
        if opts.prefer_nonstandard_artists_tag {
            v = opts.split(strings(tag, preferred));
        }
        if v.is_empty() {
            v = opts.split(strings(tag, standard));
        }
        v
    };
    let artists = names(ItemKey::TrackArtists, ItemKey::TrackArtist);
    let mut album_artists = names(ItemKey::AlbumArtists, ItemKey::AlbumArtist);
    if album_artists.is_empty() {
        album_artists.clone_from(&artists);
    }
    let positive = |n: Option<u32>| n.filter(|&n| n > 0).and_then(|n| i32::try_from(n).ok());
    let date = tag.date();
    let year = date
        .map(|d| i32::from(d.year))
        .filter(|&y| y > 0 && y < 10_000);
    let premiere_date = date.and_then(|d| {
        NaiveDate::from_ymd_opt(
            i32::from(d.year),
            u32::from(d.month.unwrap_or(1)),
            u32::from(d.day.unwrap_or(1)),
        )
    });

    let mut provider_ids = Vec::new();
    for (key, name) in [
        (ItemKey::MusicBrainzArtistId, "MusicBrainzArtist"),
        (
            ItemKey::MusicBrainzReleaseArtistId,
            "MusicBrainzAlbumArtist",
        ),
        (ItemKey::MusicBrainzReleaseId, "MusicBrainzAlbum"),
        (
            ItemKey::MusicBrainzReleaseGroupId,
            "MusicBrainzReleaseGroup",
        ),
        (ItemKey::MusicBrainzTrackId, "MusicBrainzTrack"),
        (ItemKey::MusicBrainzRecordingId, "MusicBrainzRecording"),
    ] {
        if let Some(id) = first_mbid(tag, key) {
            provider_ids.push((name, id));
        }
    }
    if let Some(isrc) = tag.get_strings(ItemKey::Isrc).find_map(isrc) {
        provider_ids.push(("Isrc", isrc));
    }
    if let Some(code) = tag.get_strings(ItemKey::Barcode).find_map(barcode) {
        provider_ids.push(("Barcode", code));
    }

    let normalization_gain = tag
        .get_string(ItemKey::ReplayGainTrackGain)
        .and_then(|g| {
            let g = g.trim();
            let g = g
                .strip_suffix("dB")
                .or_else(|| g.strip_suffix("db"))
                .or_else(|| g.strip_suffix("DB"))
                .unwrap_or(g);
            g.trim().parse::<f32>().ok()
        })
        .filter(|g| g.is_finite());

    let has_embedded_lyrics = [ItemKey::Lyrics, ItemKey::UnsyncLyrics]
        .into_iter()
        .any(|k| tag.get_strings(k).any(|l| !l.trim().is_empty()));

    AudioTags {
        title: tag.title().as_deref().and_then(clean),
        album: tag.album().as_deref().and_then(clean),
        artists,
        album_artists,
        composers: opts.split(strings(tag, ItemKey::Composer)),
        genres: opts.split(strings(tag, ItemKey::Genre)),
        track_number: positive(tag.track()),
        disc_number: positive(tag.disk()),
        year,
        premiere_date,
        provider_ids,
        normalization_gain,
        has_embedded_lyrics,
        media: MediaInfo::default(),
    }
}

/// The lyrics stored in a file's tags, synced (LRC) ones first. Blocking.
#[must_use]
pub fn embedded_lyrics(path: &Path) -> Option<String> {
    let file = Probe::open(path)
        .ok()?
        .options(
            ParseOptions::new()
                .read_cover_art(false)
                .read_properties(false),
        )
        .guess_file_type()
        .ok()?
        .read()
        .ok()?;
    let tag = file.primary_tag().or_else(|| file.first_tag())?;
    [ItemKey::Lyrics, ItemKey::UnsyncLyrics]
        .into_iter()
        .flat_map(|k| tag.get_strings(k))
        .find(|l| !l.trim().is_empty())
        .map(str::to_owned)
}

/// Container and codec names as ffprobe and Jellyfin spell them.
fn names(ft: FileType, bit_depth: Option<u8>, ext: Option<&str>) -> (&'static str, String) {
    match ft {
        FileType::Mpeg => {
            let codec = if ext == Some("mp2") { "mp2" } else { "mp3" };
            (codec, codec.to_owned())
        }
        FileType::Flac => ("flac", "flac".to_owned()),
        FileType::Mp4 => {
            let container = match ext {
                Some("mp4") => "mp4",
                Some("m4b") => "m4b",
                _ => "m4a",
            };
            // ALAC is lossless and reports a bit depth; AAC doesn't.
            let codec = if bit_depth.is_some() { "alac" } else { "aac" };
            (container, codec.to_owned())
        }
        FileType::Aac => ("aac", "aac".to_owned()),
        FileType::Vorbis => ("ogg", "vorbis".to_owned()),
        FileType::Opus => ("ogg", "opus".to_owned()),
        FileType::Speex => ("ogg", "speex".to_owned()),
        FileType::Wav => ("wav", format!("pcm_s{}le", bit_depth.unwrap_or(16))),
        FileType::Aiff => ("aiff", format!("pcm_s{}be", bit_depth.unwrap_or(16))),
        FileType::Ape => ("ape", "ape".to_owned()),
        FileType::WavPack => ("wv", "wavpack".to_owned()),
        FileType::Mpc => ("mpc", "musepack8".to_owned()),
        _ => ("", String::new()),
    }
}

fn channel_layout(channels: u8) -> Option<&'static str> {
    Some(match channels {
        1 => "mono",
        2 => "stereo",
        3 => "2.1",
        4 => "quad",
        5 => "5.0",
        6 => "5.1",
        8 => "7.1",
        _ => return None,
    })
}

fn media_info(ft: FileType, p: &lofty::properties::FileProperties, ext: Option<&str>) -> MediaInfo {
    let (container, codec) = names(ft, p.bit_depth(), ext);
    let ticks = i64::try_from(p.duration().as_nanos() / 100).unwrap_or(i64::MAX);
    let kbps = |k: Option<u32>| k.filter(|&k| k > 0).map(|k| i64::from(k) * 1000);
    let mut stream = MediaStream {
        kind: "Audio".to_owned(),
        index: 0,
        codec: (!codec.is_empty()).then_some(codec),
        time_base: Some(format!("1/{}", p.sample_rate().unwrap_or(1))),
        bit_rate: kbps(p.audio_bitrate()).or_else(|| kbps(p.overall_bitrate())),
        bit_depth: p.bit_depth().map(i32::from),
        channels: p.channels().map(i32::from),
        channel_layout: p.channels().and_then(channel_layout).map(str::to_owned),
        sample_rate: p.sample_rate().and_then(|s| i32::try_from(s).ok()),
        is_default: true,
        ..MediaStream::default()
    };
    stream.finish();
    MediaInfo {
        container: (!container.is_empty()).then(|| container.to_owned()),
        bitrate: kbps(p.overall_bitrate()).or_else(|| kbps(p.audio_bitrate())),
        run_time_ticks: (ticks > 0).then_some(ticks),
        streams: vec![stream],
        ..MediaInfo::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleaning() {
        assert_eq!(clean(" a\0b "), Some("a".to_owned()));
        assert_eq!(clean("\0"), None);
    }
}
