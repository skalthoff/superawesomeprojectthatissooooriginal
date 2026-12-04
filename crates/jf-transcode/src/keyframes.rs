//! Where a file's video keyframes are, for remuxing without re-encoding.
//!
//! Copied video can only be cut at the source's own keyframes, so a remux
//! needs to know them before it can promise a playlist. Matroska files
//! carry them in their Cues (the seek index), which sits in one place and
//! is a few hundred kilobytes at most: reading it takes milliseconds,
//! where scanning the packets of a 30 GB file would take minutes. Other
//! containers get no index, and their copies are encoded instead (most of
//! them can be played directly anyway).
//!
//! The Cues may list fewer keyframes than the file has (some muxers index
//! only one per cluster). That is fine: every cue is a real keyframe, so
//! cutting at cues is exact, and segments only get longer.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const CUES: u32 = 0x1C53_BB6B;
const CUE_POINT: u32 = 0xBB;
const CUE_TIME: u32 = 0xB3;
const CUE_TRACK_POSITIONS: u32 = 0xB7;
const CUE_TRACK: u32 = 0xF7;
const CLUSTER: u32 = 0x1F43_B675;

/// Elements read whole: Info and Tracks are small, Cues of a long film a
/// few megabytes at most.
const MAX_ELEMENT: u64 = 64 << 20;

/// Is this a container whose index [`matroska`] can read?
#[must_use]
pub fn is_matroska(container: Option<&str>) -> bool {
    container.is_some_and(|c| {
        c.split(',')
            .any(|c| matches!(c.trim(), "mkv" | "matroska" | "webm" | "mk3d"))
    })
}

/// The keyframe times (seconds, ascending) of the video stream that
/// ffprobe numbers `stream_index`, from a Matroska file's Cues. `None`
/// when the file has no usable Cues.
///
/// # Errors
/// If the file can't be read.
pub fn matroska(path: &Path, stream_index: i32) -> io::Result<Option<Vec<f64>>> {
    let mut r = BufReader::with_capacity(64 << 10, File::open(path)?);
    // Anything that doesn't start like Matroska isn't an error here.
    let Ok(Some((id, size))) = header(&mut r) else {
        return Ok(None);
    };
    if id != EBML {
        return Ok(None);
    }
    skip(&mut r, size)?;
    // The segment: everything else lives inside it, and positions in the
    // SeekHead count from where its data starts.
    let Some((id, seg_size)) = header(&mut r)? else {
        return Ok(None);
    };
    if id != SEGMENT {
        return Ok(None);
    }
    let seg_start = r.stream_position()?;
    let seg_end = seg_size.map(|s| seg_start + s);

    let mut scale: u64 = 1_000_000;
    let mut tracks: Option<Vec<(u64, u64)>> = None;
    let mut cues: Option<Vec<u8>> = None;
    let mut seeks: Vec<(u32, u64)> = Vec::new();
    let mut info_seen = false;

    // Top-level elements in order, until the first cluster: the header
    // elements usually come first, the Cues often last.
    loop {
        let pos = r.stream_position()?;
        if seg_end.is_some_and(|e| pos >= e) {
            break;
        }
        let Some((id, size)) = header(&mut r)? else {
            break;
        };
        match id {
            SEEK_HEAD => seeks.extend(seek_head(&read_body(&mut r, size)?)),
            INFO => {
                scale = timestamp_scale(&read_body(&mut r, size)?);
                info_seen = true;
            }
            TRACKS => tracks = Some(track_list(&read_body(&mut r, size)?)),
            CUES => cues = Some(read_body(&mut r, size)?),
            CLUSTER => break,
            _ => match size {
                Some(s) => skip(&mut r, Some(s))?,
                None => break,
            },
        }
    }
    // Whatever wasn't before the clusters, through the SeekHead.
    for (id, rel) in seeks {
        let wanted = match id {
            CUES => cues.is_none(),
            INFO => !info_seen,
            TRACKS => tracks.is_none(),
            _ => false,
        };
        if !wanted {
            continue;
        }
        r.seek(SeekFrom::Start(seg_start + rel))?;
        let Some((found, size)) = header(&mut r)? else {
            continue;
        };
        if found != id {
            continue;
        }
        let body = read_body(&mut r, size)?;
        match id {
            CUES => cues = Some(body),
            INFO => {
                scale = timestamp_scale(&body);
                info_seen = true;
            }
            TRACKS => tracks = Some(track_list(&body)),
            _ => {}
        }
    }
    let (Some(tracks), Some(cues)) = (tracks, cues) else {
        return Ok(None);
    };
    // ffprobe numbers streams in track order.
    let track = usize::try_from(stream_index)
        .ok()
        .and_then(|i| tracks.get(i))
        .filter(|(_, kind)| *kind == 1)
        .or_else(|| tracks.iter().find(|(_, kind)| *kind == 1))
        .map(|(n, _)| *n);
    let Some(track) = track else {
        return Ok(None);
    };
    let mut times: Vec<f64> = cue_times(&cues, track)
        .into_iter()
        .map(|t| t as f64 * scale as f64 / 1e9)
        .collect();
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    Ok((times.len() >= 2).then_some(times))
}

/// An element ID (marker bits kept) and size (`None`: unknown), or `None`
/// at the end of the file.
fn header(r: &mut impl Read) -> io::Result<Option<(u32, Option<u64>)>> {
    let mut first = [0u8; 1];
    if r.read(&mut first)? == 0 {
        return Ok(None);
    }
    let len = first[0].leading_zeros() as usize + 1;
    if len > 4 {
        return Err(bad("element ID"));
    }
    let mut id = u32::from(first[0]);
    for _ in 1..len {
        let mut b = [0u8; 1];
        r.read_exact(&mut b)?;
        id = (id << 8) | u32::from(b[0]);
    }
    let size = vint(r)?;
    Ok(Some((id, size)))
}

/// A size: a variable-length integer with its marker bit removed. All
/// value bits set means "unknown".
fn vint(r: &mut impl Read) -> io::Result<Option<u64>> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first)?;
    let len = first[0].leading_zeros() as usize + 1;
    if len > 8 {
        return Err(bad("size"));
    }
    let mask = if len == 8 { 0 } else { 0xFFu8 >> len };
    let mut v = u64::from(first[0] & mask);
    let mut all_ones = first[0] & mask == mask;
    for _ in 1..len {
        let mut b = [0u8; 1];
        r.read_exact(&mut b)?;
        all_ones &= b[0] == 0xFF;
        v = (v << 8) | u64::from(b[0]);
    }
    Ok((!all_ones).then_some(v))
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("bad Matroska {what}"))
}

fn skip(r: &mut (impl Read + Seek), size: Option<u64>) -> io::Result<()> {
    let s = size.ok_or_else(|| bad("element of unknown size"))?;
    r.seek(SeekFrom::Current(
        i64::try_from(s).map_err(|_| bad("size"))?,
    ))?;
    Ok(())
}

fn read_body(r: &mut impl Read, size: Option<u64>) -> io::Result<Vec<u8>> {
    let s = size
        .filter(|s| *s <= MAX_ELEMENT)
        .ok_or_else(|| bad("index element size"))?;
    let mut buf = vec![0u8; s as usize];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

/// The children of an element body: (id, body).
fn children(mut body: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    std::iter::from_fn(move || {
        let mut cur = io::Cursor::new(body);
        let (id, size) = header(&mut cur).ok()??;
        let start = cur.position() as usize;
        let end = start.checked_add(usize::try_from(size?).ok()?)?;
        let child = body.get(start..end)?;
        body = &body[end..];
        Some((id, child))
    })
}

fn uint(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0, |v, x| (v << 8) | u64::from(*x))
}

fn seek_head(body: &[u8]) -> Vec<(u32, u64)> {
    children(body)
        .filter(|(id, _)| *id == SEEK)
        .filter_map(|(_, seek)| {
            let mut id = None;
            let mut pos = None;
            for (cid, v) in children(seek) {
                match cid {
                    SEEK_ID => id = u32::try_from(uint(v)).ok(),
                    SEEK_POSITION => pos = Some(uint(v)),
                    _ => {}
                }
            }
            Some((id?, pos?))
        })
        .collect()
}

fn timestamp_scale(body: &[u8]) -> u64 {
    children(body)
        .find(|(id, _)| *id == TIMESTAMP_SCALE)
        .map(|(_, v)| uint(v))
        .filter(|s| *s > 0)
        .unwrap_or(1_000_000)
}

/// (track number, track type) in file order.
fn track_list(body: &[u8]) -> Vec<(u64, u64)> {
    children(body)
        .filter(|(id, _)| *id == TRACK_ENTRY)
        .map(|(_, entry)| {
            let mut number = 0;
            let mut kind = 0;
            for (id, v) in children(entry) {
                match id {
                    TRACK_NUMBER => number = uint(v),
                    TRACK_TYPE => kind = uint(v),
                    _ => {}
                }
            }
            (number, kind)
        })
        .collect()
}

/// Cue times (in timestamp-scale units) that index `track`.
fn cue_times(body: &[u8], track: u64) -> Vec<u64> {
    children(body)
        .filter(|(id, _)| *id == CUE_POINT)
        .filter_map(|(_, point)| {
            let mut time = None;
            let mut ours = false;
            for (id, v) in children(point) {
                match id {
                    CUE_TIME => time = Some(uint(v)),
                    CUE_TRACK_POSITIONS => {
                        ours |= children(v).any(|(cid, t)| cid == CUE_TRACK && uint(t) == track);
                    }
                    _ => {}
                }
            }
            time.filter(|_| ours)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(id: u32, body: &[u8]) -> Vec<u8> {
        let mut v: Vec<u8> = id
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        // 8-byte size, as some muxers write.
        v.push(0x01);
        v.extend_from_slice(&(body.len() as u64).to_be_bytes()[1..]);
        v.extend_from_slice(body);
        v
    }

    fn uint_el(id: u32, n: u64) -> Vec<u8> {
        el(id, &n.to_be_bytes())
    }

    fn cue(time: u64, track: u64) -> Vec<u8> {
        let mut p = uint_el(CUE_TIME, time);
        p.extend(el(CUE_TRACK_POSITIONS, &uint_el(CUE_TRACK, track)));
        el(CUE_POINT, &p)
    }

    /// A file with the Cues after a cluster, found through the SeekHead.
    fn file(scale: u64) -> Vec<u8> {
        let mut tracks = Vec::new();
        for (n, kind) in [(1, 1), (2, 2)] {
            let mut e = uint_el(TRACK_NUMBER, n);
            e.extend(uint_el(TRACK_TYPE, kind));
            tracks.extend(el(TRACK_ENTRY, &e));
        }
        let info = el(INFO, &uint_el(TIMESTAMP_SCALE, scale));
        let tracks = el(TRACKS, &tracks);
        let cluster = el(CLUSTER, &[0u8; 100]);
        let mut cues = Vec::new();
        for (t, track) in [(0, 1), (2000, 1), (2500, 2), (4100, 1)] {
            cues.extend(cue(t, track));
        }
        let cues = el(CUES, &cues);
        // SeekHead with a fixed size: one Seek entry pointing at the Cues.
        let seek_head_len = el(SEEK_HEAD, &el(SEEK, &[0u8; 2 + 8 + 4 + 2 + 8 + 8])).len();
        let cues_pos = (seek_head_len + info.len() + tracks.len() + cluster.len()) as u64;
        let mut seek = el(SEEK_ID, &CUES.to_be_bytes());
        seek.extend(uint_el(SEEK_POSITION, cues_pos));
        let seek_head = el(SEEK_HEAD, &el(SEEK, &seek));
        assert_eq!(seek_head.len(), seek_head_len);
        let mut seg = seek_head;
        seg.extend(info);
        seg.extend(tracks);
        seg.extend(cluster);
        seg.extend(cues);
        let mut f = el(EBML, &[0x42, 0x82, 0x84, b'w', b'e', b'b', b'm']);
        f.extend(el(SEGMENT, &seg));
        f
    }

    #[test]
    fn reads_video_cues_through_the_seek_head() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.mkv");
        std::fs::write(&p, file(1_000_000)).unwrap();
        assert_eq!(matroska(&p, 0).unwrap(), Some(vec![0.0, 2.0, 4.1]));
        // Stream 1 is audio: the video track is still the one used.
        assert_eq!(matroska(&p, 1).unwrap(), Some(vec![0.0, 2.0, 4.1]));
        std::fs::write(&p, file(500_000)).unwrap();
        assert_eq!(matroska(&p, 0).unwrap(), Some(vec![0.0, 1.0, 2.05]));
    }

    #[test]
    fn not_matroska() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.mp4");
        std::fs::write(&p, b"\0\0\0\x18ftypisom").unwrap();
        assert_eq!(matroska(&p, 0).unwrap(), None);
        assert!(is_matroska(Some("mkv")));
        assert!(is_matroska(Some("matroska,webm")));
        assert!(!is_matroska(Some("mp4")));
    }
}
