//! The quality ladder: the levels an adaptive player can switch between.
//!
//! Every level is encoded on the same segment grid (keyframes at the same
//! source times), so a player can switch at any segment boundary. Levels
//! are only encoded when a player asks for them.

use crate::types::{HdrHandling, VideoCodec};

/// One quality level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Level {
    pub width: i32,
    pub height: i32,
    /// Video bitrate, bits per second.
    pub video_bitrate: i64,
}

impl Level {
    /// Short stable name used in URLs and cache paths, e.g. `1080p-8000k`.
    #[must_use]
    pub fn name(&self) -> String {
        format!("{}p-{}k", self.height, self.video_bitrate / 1000)
    }
}

/// Source facts the ladder needs.
#[derive(Debug, Clone, Copy)]
pub struct Source {
    pub width: i32,
    pub height: i32,
    pub fps: f64,
    /// Whole-file bitrate, if known.
    pub bitrate: Option<i64>,
    /// How many bits this picture needs relative to typical content, from
    /// [`complexity`]: 1.0 when unknown.
    pub complexity: f64,
}

/// How hard a source is to encode, relative to the H.264 table: the bits
/// its own encoder spent per pixel against what the table expects at its
/// size, adjusted for that encoder's efficiency (`source_efficiency`,
/// H.264 = 1). A TV episode at 4 Mbps 1080p is easy (about 0.45); a
/// grainy Blu-ray at 30 Mbps is hard (capped at 1.25).
#[must_use]
pub fn complexity(
    height: i32,
    fps: f64,
    video_bitrate: Option<i64>,
    source_efficiency: f64,
) -> f64 {
    let Some(b) = video_bitrate.filter(|b| *b > 0) else {
        return 1.0;
    };
    let fps_factor = if fps > 31.0 { 1.4 } else { 1.0 };
    let expected = base_bitrate(height) as f64 * fps_factor * source_efficiency;
    (b as f64 / expected).clamp(0.35, 1.25)
}

/// H.264 bitrates for 30 fps, by height. Generous: the A380 encodes in
/// low-power mode, which needs more bits than x264 for the same quality.
const H264_TABLE: &[(i32, i64)] = &[
    (2160, 30_000_000),
    (1440, 16_000_000),
    (1080, 9_000_000),
    (720, 4_500_000),
    (480, 2_000_000),
    (360, 1_000_000),
    // Only for thin connections (see `build`).
    (240, 550_000),
];

/// Below this the top level only goes for very low budgets, and lower
/// levels stop here.
const SMALLEST_USUAL: i32 = 360;

fn base_bitrate(height: i32) -> i64 {
    // Interpolate between table rows for odd heights.
    let mut above = H264_TABLE[0];
    for &(h, b) in H264_TABLE {
        if height >= h {
            let (ah, ab) = above;
            if ah == h {
                return b;
            }
            let t = f64::from(height - h) / f64::from(ah - h);
            return b + ((ab - b) as f64 * t) as i64;
        }
        above = (h, b);
    }
    let (h, b) = H264_TABLE[H264_TABLE.len() - 1];
    b * i64::from(height) / i64::from(h)
}

/// Even dimensions scaled to `height`, keeping the aspect ratio.
fn scaled(src: Source, height: i32) -> (i32, i32) {
    let h = height.min(src.height);
    let w = (f64::from(src.width) * f64::from(h) / f64::from(src.height.max(1))).round() as i32;
    (w & !1, h & !1)
}

/// Build the ladder for `src`, top level first.
///
/// `max_total` caps the top level (video plus `audio_bitrate`), as the
/// client asked; `max_width`/`max_height` come from its codec profile.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn build(
    src: Source,
    codec: VideoCodec,
    hdr: HdrHandling,
    max_total: i64,
    audio_bitrate: i64,
    max_width: Option<i32>,
    max_height: Option<i32>,
    max_levels: usize,
) -> Vec<Level> {
    let fps_factor = if src.fps > 31.0 { 1.4 } else { 1.0 };
    let hdr_factor = if hdr == HdrHandling::Keep { 1.2 } else { 1.0 };
    let factor = codec.efficiency() * fps_factor * hdr_factor;
    // A thin connection is honoured down to this, rather than stalling.
    let budget = (max_total - audio_bitrate).max(100_000);
    // Never spend more than the source used (plus headroom for the
    // generation loss of re-encoding).
    let source_cap = src.bitrate.map(|b| (b as f64 * 1.1) as i64);

    let mut top_height = src.height;
    if let Some(mh) = max_height {
        top_height = top_height.min(mh);
    }
    if let Some(mw) = max_width {
        let h_for_w = (f64::from(mw) * f64::from(src.height) / f64::from(src.width.max(1))) as i32;
        top_height = top_height.min(h_for_w);
    }
    // Lower the top level until its natural bitrate fits the budget, down
    // to 240p for the thinnest connections; there the bitrate is squeezed
    // instead. AV1 keeps 360p down to about 300 kbps, H.264 needs 500.
    // The bits each size needs for this codec and this picture: an easy
    // source keeps its full size at budgets that would shrink a hard one.
    let natural = |h: i32| (base_bitrate(h) as f64 * factor * src.complexity) as i64;
    let rungs: Vec<i32> = H264_TABLE.iter().map(|(h, _)| *h).collect();
    let smallest = rungs[rungs.len() - 1];
    while top_height > smallest && natural(top_height) / 2 > budget {
        top_height = rungs
            .iter()
            .copied()
            .find(|h| *h < top_height)
            .unwrap_or(smallest);
    }

    let cap = |b: i64| {
        let b = b.min(budget);
        source_cap.map_or(b, |c| b.min(c)).max(100_000)
    };
    let (w, h) = scaled(src, top_height);
    let mut levels = vec![Level {
        width: w,
        height: h,
        video_bitrate: cap(natural(top_height)),
    }];
    for rung in rungs
        .into_iter()
        .filter(|r| *r < top_height && (*r >= SMALLEST_USUAL || top_height <= SMALLEST_USUAL))
    {
        if levels.len() >= max_levels.max(1) {
            break;
        }
        let (w, h) = scaled(src, rung);
        let b = cap(natural(rung));
        let last = levels[levels.len() - 1];
        // Each step down should save a useful amount.
        if b > last.video_bitrate * 7 / 10 {
            continue;
        }
        levels.push(Level {
            width: w,
            height: h,
            video_bitrate: b,
        });
    }
    levels
}

#[cfg(test)]
mod tests {
    use super::*;

    const UHD: Source = Source {
        width: 3840,
        height: 2160,
        fps: 23.976,
        bitrate: Some(60_000_000),
        complexity: 1.0,
    };

    #[test]
    fn uhd_on_the_lan_gets_four_levels() {
        let l = build(
            UHD,
            VideoCodec::H264,
            HdrHandling::Tonemap,
            120_000_000,
            192_000,
            None,
            None,
            4,
        );
        let heights: Vec<i32> = l.iter().map(|l| l.height).collect();
        assert_eq!(heights, vec![2160, 1440, 1080, 720]);
        assert_eq!(l[0].video_bitrate, 30_000_000);
        assert_eq!(l[0].width, 3840);
        assert!(
            l.windows(2)
                .all(|w| w[0].video_bitrate > w[1].video_bitrate)
        );
    }

    #[test]
    fn a_tight_budget_lowers_the_top_level() {
        let l = build(
            UHD,
            VideoCodec::H264,
            HdrHandling::Tonemap,
            4_000_000,
            192_000,
            None,
            None,
            4,
        );
        assert_eq!(l[0].height, 720);
        assert!(l[0].video_bitrate <= 4_000_000 - 192_000);
        assert_eq!(l.last().unwrap().height, 360);
    }

    #[test]
    fn hevc_needs_fewer_bits_and_client_limits_apply() {
        let l = build(
            UHD,
            VideoCodec::Hevc,
            HdrHandling::Keep,
            120_000_000,
            640_000,
            Some(1920),
            None,
            3,
        );
        assert_eq!(l[0].height, 1080);
        assert_eq!(l[0].width, 1920);
        assert!(l[0].video_bitrate < 9_000_000);
        assert_eq!(l.len(), 3);
    }

    #[test]
    fn never_more_than_the_source() {
        let src = Source {
            width: 1920,
            height: 800,
            fps: 24.0,
            bitrate: Some(3_000_000),
            complexity: 1.0,
        };
        let l = build(
            src,
            VideoCodec::H264,
            HdrHandling::Sdr,
            120_000_000,
            192_000,
            None,
            None,
            4,
        );
        assert_eq!(l[0].height, 800);
        assert_eq!(l[0].video_bitrate, 3_300_000);
        assert!(l.iter().all(|x| x.width % 2 == 0 && x.height % 2 == 0));
    }

    #[test]
    fn thin_connections_with_av1() {
        let film = Source {
            width: 1920,
            height: 1080,
            fps: 23.976,
            bitrate: Some(10_000_000),
            complexity: 1.0,
        };
        let top = |codec, total, audio| {
            build(film, codec, HdrHandling::Sdr, total, audio, None, None, 3)[0]
        };
        // Jellyfin's quality menu: 1.5 Mbps, 720 kbps, 420 kbps.
        let l = top(VideoCodec::Av1, 1_500_000, 96_000);
        assert_eq!((l.height, l.video_bitrate), (720, 1_404_000));
        let l = top(VideoCodec::Av1, 720_000, 48_000);
        assert_eq!((l.height, l.video_bitrate), (480, 672_000));
        let l = top(VideoCodec::Av1, 420_000, 48_000);
        assert_eq!((l.height, l.video_bitrate), (360, 372_000));
        // H.264 at 420 kbps drops to 240p instead of smearing 360p.
        let l = top(VideoCodec::H264, 420_000, 96_000);
        assert_eq!((l.height, l.video_bitrate), (240, 324_000));
        // Never over the budget, however thin.
        let l = top(VideoCodec::Av1, 200_000, 48_000);
        assert_eq!((l.height, l.video_bitrate), (240, 152_000));
        // Ordinary ladders don't grow a 240p level.
        let l = build(
            film,
            VideoCodec::H264,
            HdrHandling::Sdr,
            120_000_000,
            192_000,
            None,
            None,
            4,
        );
        assert_eq!(l.last().unwrap().height, 360);
    }

    #[test]
    fn easy_sources_keep_their_size() {
        // A 1080p episode at 4 Mbps of H.264, watched with 3 Mbps to spare.
        let c = complexity(1080, 23.976, Some(3_800_000), 1.0);
        assert!((0.4..0.45).contains(&c), "{c}");
        let ep = Source {
            width: 1920,
            height: 1080,
            fps: 23.976,
            bitrate: Some(4_000_000),
            complexity: c,
        };
        let l = build(
            ep,
            VideoCodec::H264,
            HdrHandling::Sdr,
            3_000_000,
            192_000,
            None,
            None,
            3,
        );
        assert_eq!(l[0].height, 1080);
        // A hard source at the same budget steps down.
        let hard = Source {
            complexity: complexity(1080, 23.976, Some(30_000_000), 1.0),
            bitrate: Some(32_000_000),
            ..ep
        };
        let l = build(
            hard,
            VideoCodec::H264,
            HdrHandling::Sdr,
            3_000_000,
            192_000,
            None,
            None,
            3,
        );
        assert!(l[0].height < 1080);
        // HEVC keeps 1080p where H.264 can't.
        let l = build(
            hard,
            VideoCodec::Hevc,
            HdrHandling::Sdr,
            5_000_000,
            192_000,
            None,
            None,
            3,
        );
        assert_eq!(l[0].height, 1080);
        let l = build(
            hard,
            VideoCodec::H264,
            HdrHandling::Sdr,
            5_000_000,
            192_000,
            None,
            None,
            3,
        );
        assert!(l[0].height < 1080);
    }
}
