//! Known file extensions (lowercase, with the leading dot), from upstream.

pub const VIDEO: &[&str] = &[
    ".001", ".3g2", ".3gp", ".amv", ".asf", ".asx", ".avi", ".bin", ".bivx", ".divx", ".dv",
    ".dvr-ms", ".f4v", ".fli", ".flv", ".ifo", ".img", ".iso", ".m2t", ".m2ts", ".m2v", ".m4v",
    ".mkv", ".mk3d", ".mov", ".mp4", ".mpe", ".mpeg", ".mpg", ".mts", ".mxf", ".nrg", ".nsv",
    ".nuv", ".ogm", ".ogv", ".pva", ".qt", ".rec", ".rm", ".rmvb", ".strm", ".svq3", ".tp", ".ts",
    ".ty", ".viv", ".vob", ".vp3", ".webm", ".wmv", ".wtv", ".xvid",
];

pub const SUBTITLE: &[&str] = &[
    ".ass", ".mks", ".sami", ".smi", ".srt", ".ssa", ".sub", ".sup", ".vtt",
];

pub const LYRIC: &[&str] = &[".lrc", ".elrc", ".txt"];

pub const AUDIO: &[&str] = &[
    ".669", ".3gp", ".aa", ".aac", ".aax", ".ac3", ".act", ".adp", ".adplug", ".adx", ".afc",
    ".amf", ".aif", ".aifc", ".aiff", ".alac", ".amr", ".ape", ".ast", ".au", ".awb", ".cda",
    ".cue", ".dmf", ".dsf", ".dsm", ".dsp", ".dts", ".dvf", ".eac3", ".ec3", ".far", ".flac",
    ".gdm", ".gsm", ".gym", ".hps", ".imf", ".it", ".m15", ".m4a", ".m4b", ".mac", ".med", ".mka",
    ".mmf", ".mod", ".mogg", ".mp2", ".mp3", ".mpa", ".mpc", ".mpp", ".mp+", ".msv", ".nmf",
    ".nsf", ".nsv", ".oga", ".ogg", ".okt", ".opus", ".pls", ".ra", ".rf64", ".rm", ".s3m", ".sfx",
    ".shn", ".sid", ".stm", ".strm", ".ult", ".uni", ".vox", ".wav", ".wma", ".wv", ".xm", ".xsp",
    ".ymf",
];

/// The extension of `path` including the dot, lowercased, or `None`.
#[must_use]
pub fn extension(path: &str) -> Option<String> {
    let name = crate::file_name(path);
    let dot = name.rfind('.')?;
    (dot > 0 || name.len() > 1).then(|| name[dot..].to_ascii_lowercase())
}

fn has_ext(path: &str, list: &[&str]) -> bool {
    extension(path).is_some_and(|e| list.contains(&e.as_str()))
}

#[must_use]
pub fn is_video(path: &str) -> bool {
    has_ext(path, VIDEO)
}

#[must_use]
pub fn is_audio(path: &str) -> bool {
    has_ext(path, AUDIO)
}

#[must_use]
pub fn is_subtitle(path: &str) -> bool {
    has_ext(path, SUBTITLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies() {
        assert!(is_video("/m/Movie (2020)/Movie (2020).MKV"));
        assert!(is_audio("/m/a/01 - Song.flac"));
        assert!(is_subtitle("/m/x.en.srt"));
        assert!(!is_video("/m/x.nfo"));
        assert!(!is_video("/m/noext"));
    }
}
