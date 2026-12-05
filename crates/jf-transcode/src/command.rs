//! ffmpeg command lines for one encode: from segment `n` of a file, at one
//! quality level, written as HLS segments into a directory.
//!
//! The GPU chain follows upstream Jellyfin's Intel path on Linux: VA-API
//! decodes, `scale_vaapi` scales (and `tonemap_vaapi` or `tonemap_opencl`
//! tone maps) without leaving video memory, and the frames are mapped to
//! QSV for the encoder. Nothing is copied to the CPU.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::decision::AudioTarget;
use crate::ladder::Level;
use crate::segments::{Layout, TIMESTAMP_BASE, secs};
use crate::types::{HdrHandling, SegmentContainer, VideoCodec};

/// Which hardware API drives the GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Accel {
    Qsv,
    Vaapi,
}

/// How much of the work is on the GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tier {
    /// Decode, filters and encode on the GPU.
    Gpu(Accel),
    /// CPU decode (for codecs the GPU can't decode, or text subtitle
    /// burn-in), then upload once and encode on the GPU.
    CpuDecode(Accel),
    /// Everything on the CPU.
    Cpu,
}

impl Tier {
    #[must_use]
    pub fn uses_gpu(self) -> bool {
        !matches!(self, Self::Cpu)
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Gpu(Accel::Qsv) => "qsv",
            Self::Gpu(Accel::Vaapi) => "vaapi",
            Self::CpuDecode(Accel::Qsv) => "cpu-decode+qsv",
            Self::CpuDecode(Accel::Vaapi) => "cpu-decode+vaapi",
            Self::Cpu => "cpu",
        }
    }

    /// The family of encoder, which decides whether segments from two
    /// encodes can be mixed.
    #[must_use]
    pub fn encoder_family(self) -> &'static str {
        match self {
            Self::Gpu(Accel::Qsv) | Self::CpuDecode(Accel::Qsv) => "qsv",
            Self::Gpu(Accel::Vaapi) | Self::CpuDecode(Accel::Vaapi) => "vaapi",
            Self::Cpu => "cpu",
        }
    }
}

/// How the GPU tone maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GpuTonemap {
    Opencl,
    Vpp,
}

/// How the CPU tone maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CpuTonemap {
    /// jellyfin-ffmpeg's SIMD `tonemapx`.
    Tonemapx,
    /// Stock ffmpeg: zscale + tonemap.
    Zscale,
    None,
}

/// How VA-API frames reach the QSV encoder when nothing else in the
/// chain (OpenCL tone mapping) has already moved them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QsvMap {
    /// Map the VA-API surfaces as they are (upstream's chain).
    Derive,
    /// Have the last VA-API filter write into a QSV-allocated pool, as
    /// the OpenCL tone-mapping chain does.
    Reverse,
}

impl QsvMap {
    /// The filters, ending in `format=qsv`.
    #[must_use]
    pub fn filters(self) -> &'static [&'static str] {
        match self {
            Self::Derive => &["hwmap=derive_device=qsv", "format=qsv"],
            Self::Reverse => &[
                "hwmap=derive_device=qsv:mode=write:reverse=1:extra_hw_frames=16",
                "format=qsv",
            ],
        }
    }
}

/// What the machine offers; filled in by the hardware self-test.
#[derive(Debug, Clone)]
pub struct Toolbox {
    pub render_node: PathBuf,
    pub gpu_tonemap: Option<GpuTonemap>,
    pub cpu_tonemap: CpuTonemap,
    /// How decoded frames reach a QSV encoder; `None` when no way works
    /// on this machine, and frames are decoded on the CPU instead.
    pub qsv_map: Option<QsvMap>,
    /// Codecs a full VA-API chain (decode, scale, encode) handles for SDR
    /// video. Used when the QSV hand-off doesn't work (`qsv_map: None`).
    pub vaapi_sdr: VaapiSdr,
}

/// Which codecs the full VA-API chain encodes (see `Toolbox::vaapi_sdr`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VaapiSdr {
    pub h264: bool,
    pub hevc: bool,
    pub av1: bool,
}

impl VaapiSdr {
    #[must_use]
    pub fn any(self) -> bool {
        self.h264 || self.hevc || self.av1
    }

    #[must_use]
    pub fn has(self, codec: VideoCodec) -> bool {
        match codec {
            VideoCodec::H264 => self.h264,
            VideoCodec::Hevc => self.hevc,
            VideoCodec::Av1 => self.av1,
        }
    }
}

/// The video stream being read.
#[derive(Debug, Clone, Default)]
pub struct VideoIn {
    /// ffprobe's stream index.
    pub index: i32,
    pub codec: String,
    pub pix_fmt: Option<String>,
    pub width: i32,
    pub height: i32,
    pub interlaced: bool,
    /// `SDR`, `HDR10`, `HLG`, `DOVI...`.
    pub range_type: Option<String>,
    pub color_transfer: Option<String>,
}

/// A subtitle burned into the picture.
#[derive(Debug, Clone)]
pub enum BurnIn {
    /// A bitmap stream (PGS, DVD) in the input; ffprobe index.
    Bitmap { index: i32 },
    /// A text stream in the input: ffprobe index, its position among the
    /// input's subtitle streams, and extracted fonts for ASS.
    EmbeddedText {
        subtitle_ordinal: usize,
        fonts_dir: Option<PathBuf>,
    },
    /// An external text subtitle file.
    ExternalText {
        path: PathBuf,
        fonts_dir: Option<PathBuf>,
    },
}

impl BurnIn {
    #[must_use]
    pub fn is_text(&self) -> bool {
        !matches!(self, Self::Bitmap { .. })
    }
}

/// What the encode produces.
#[derive(Debug, Clone)]
pub enum VideoOut {
    Copy,
    /// Music: audio only, cut on the fixed grid like an encode.
    None,
    Encode {
        codec: VideoCodec,
        hdr: HdrHandling,
        level: Level,
    },
}

/// Everything about one encode except where it starts.
#[derive(Debug, Clone)]
pub struct EncodeSpec {
    pub input: PathBuf,
    pub video_in: VideoIn,
    pub audio_index: Option<i32>,
    pub layout: Layout,
    pub container: SegmentContainer,
    pub video_out: VideoOut,
    pub audio_out: Option<AudioTarget>,
    pub burn_in: Option<BurnIn>,
    /// Output sample rate; `None` is 48 kHz.
    pub audio_sample_rate: Option<i32>,
}

/// Can the Arc GPU decode this stream? Intel hardware has no H.264 High 10
/// or 4:2:2/4:4:4 decode for most codecs; those go through the CPU.
#[must_use]
pub fn gpu_decodes(v: &VideoIn) -> bool {
    let codec = crate::profile::normalize_codec(&v.codec);
    let pix = v.pix_fmt.as_deref().unwrap_or("yuv420p");
    let eight = matches!(pix, "yuv420p" | "yuvj420p" | "nv12");
    let ten = matches!(pix, "yuv420p10le" | "p010le");
    match codec.as_str() {
        "h264" | "mpeg2video" | "vc1" => eight,
        "hevc" | "vp9" | "av1" => eight || ten,
        _ => false,
    }
}

fn push(args: &mut Vec<OsString>, items: &[&str]) {
    args.extend(items.iter().map(OsString::from));
}

/// Escape a path for use as a filter option value inside a filter graph.
#[must_use]
pub fn filter_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    // Level 1: option value.
    let mut lvl1 = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        if matches!(c, '\\' | '\'' | ':') {
            lvl1.push('\\');
        }
        lvl1.push(c);
    }
    // Level 2: filter graph.
    let mut out = String::with_capacity(lvl1.len() + 8);
    for c in lvl1.chars() {
        if matches!(c, '\\' | '\'' | '[' | ']' | ',' | ';') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn hdr_tags(v: &VideoIn) -> [&'static str; 6] {
    let trc = match v.color_transfer.as_deref() {
        Some("arib-std-b67") => "arib-std-b67",
        _ => "smpte2084",
    };
    [
        "-color_primaries",
        "bt2020",
        "-color_trc",
        trc,
        "-colorspace",
        "bt2020nc",
    ]
}

const SDR_TAGS: [&str; 6] = [
    "-color_primaries",
    "bt709",
    "-color_trc",
    "bt709",
    "-colorspace",
    "bt709",
];

fn setparams_hdr(v: &VideoIn) -> String {
    let trc = match v.color_transfer.as_deref() {
        Some("arib-std-b67") => "arib-std-b67",
        _ => "smpte2084",
    };
    format!("setparams=color_primaries=bt2020:color_trc={trc}:colorspace=bt2020nc")
}

/// The CPU part of a chain: deinterlace, text subtitles, scale, tone map,
/// pixel format. Ends in software frames of `format`.
fn cpu_filters(
    spec: &EncodeSpec,
    level: &Level,
    hdr: HdrHandling,
    tb: &Toolbox,
    start: f64,
    format: &str,
) -> Vec<String> {
    let mut f = Vec::new();
    if spec.video_in.interlaced {
        f.push("bwdif=mode=send_frame:parity=auto:deint=interlaced".to_owned());
    }
    if let Some(text) = text_subtitle_filter(spec, start) {
        f.push(text);
    }
    f.push(format!(
        "scale=w={}:h={}:flags=bicubic",
        level.width, level.height
    ));
    if hdr == HdrHandling::Tonemap {
        f.push(setparams_hdr(&spec.video_in));
        match tb.cpu_tonemap {
            CpuTonemap::Tonemapx => f.push(format!(
                "tonemapx=tonemap=bt2390:desat=0:peak=100:t=bt709:m=bt709:p=bt709:format={format}"
            )),
            CpuTonemap::Zscale => f.push(
                "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,\
                 tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv"
                    .to_owned(),
            ),
            CpuTonemap::None => {}
        }
    }
    f.push(format!("format={format}"));
    f
}

/// `subtitles=` for text burn-in. The input was seeked, so frame times
/// start at zero; shift them to source time for the subtitle lookup and
/// back afterwards.
fn text_subtitle_filter(spec: &EncodeSpec, start: f64) -> Option<String> {
    let (file, si, fonts) = match spec.burn_in.as_ref()? {
        BurnIn::EmbeddedText {
            subtitle_ordinal,
            fonts_dir,
        } => (spec.input.as_path(), Some(*subtitle_ordinal), fonts_dir),
        BurnIn::ExternalText { path, fonts_dir } => (path.as_path(), None, fonts_dir),
        BurnIn::Bitmap { .. } => return None,
    };
    let mut s = format!(
        "setpts=PTS+{}/TB,subtitles=f={}",
        secs(start),
        filter_path(file)
    );
    if let Some(si) = si {
        s.push_str(&format!(":si={si}"));
    }
    if let Some(dir) = fonts {
        s.push_str(&format!(":fontsdir={}", filter_path(dir)));
    }
    s.push_str(",setpts=PTS-STARTPTS");
    Some(s)
}

/// Build the ffmpeg arguments for an encode of `spec` from segment `start`
/// into `out_dir`, on `tier`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn build(
    spec: &EncodeSpec,
    tier: Tier,
    tb: &Toolbox,
    start: u32,
    out_dir: &Path,
) -> Vec<OsString> {
    let (mut a, seek) = head(spec, tier, tb, start, None);
    let encode = !matches!(spec.video_out, VideoOut::Copy);

    // Output: HLS segments on the grid.
    let ext = spec.container.extension();
    push(
        &mut a,
        &[
            "-max_muxing_queue_size",
            "2048",
            "-output_ts_offset",
            &secs(seek + TIMESTAMP_BASE),
        ],
    );
    if spec.container == SegmentContainer::Ts {
        push(&mut a, &["-muxdelay", "0", "-muxpreload", "0"]);
    }
    // A copy is cut at every keyframe (`hls_time` 0) into GOP files,
    // which the manager joins into the segments of the keyframe grid: the
    // muxer's own cuts depend on where the encode started.
    let copy = !encode;
    push(
        &mut a,
        &[
            "-f",
            "hls",
            "-hls_time",
            &if copy {
                "0".to_owned()
            } else {
                secs(spec.layout.segment)
            },
            "-hls_list_size",
            "0",
            // The joiner reads a copy's playlist as GOPs arrive; with `vod`
            // and `temp_file`, ffmpeg writes it only at the end, so the
            // first segment would wait for the whole file.
            "-hls_playlist_type",
            if copy { "event" } else { "vod" },
            "-hls_flags",
            "temp_file",
            "-start_number",
            &if copy { 0 } else { start }.to_string(),
        ],
    );
    match spec.container {
        SegmentContainer::Ts => push(&mut a, &["-hls_segment_type", "mpegts"]),
        SegmentContainer::Mp4 => push(
            &mut a,
            &[
                "-hls_segment_type",
                "fmp4",
                "-hls_fmp4_init_filename",
                &format!("init-{start}.mp4"),
                "-hls_segment_options",
                "movflags=+frag_discont",
            ],
        ),
    }
    a.push("-hls_segment_filename".into());
    if copy {
        a.push(
            gop_dir(out_dir, start)
                .join(format!("%d.{ext}"))
                .into_os_string(),
        );
    } else {
        a.push(out_dir.join(format!("%d.{ext}")).into_os_string());
    }
    a.push(out_dir.join(format!("job-{start}.m3u8")).into_os_string());
    a
}

/// Devices, input, video and audio: everything before the output. Also
/// returns where in the source the input was seeked to.
#[allow(clippy::too_many_lines)]
fn head(
    spec: &EncodeSpec,
    tier: Tier,
    tb: &Toolbox,
    start: u32,
    file_subtitles: Option<&[i32]>,
) -> (Vec<OsString>, f64) {
    let t0 = spec.layout.start(start);
    let mut a: Vec<OsString> = Vec::with_capacity(96);
    push(
        &mut a,
        &[
            "-hide_banner",
            "-nostdin",
            "-nostats",
            "-loglevel",
            "warning",
            "-y",
        ],
    );

    let render = tb.render_node.to_string_lossy().into_owned();
    let encode = match &spec.video_out {
        VideoOut::Copy | VideoOut::None => None,
        VideoOut::Encode { codec, hdr, level } => Some((*codec, *hdr, *level)),
    };
    let ocl = encode.is_some_and(|(_, h, _)| h == HdrHandling::Tonemap)
        && tb.gpu_tonemap == Some(GpuTonemap::Opencl);

    // Devices.
    if encode.is_some() {
        match tier {
            Tier::Gpu(Accel::Qsv) | Tier::CpuDecode(Accel::Qsv) => {
                push(
                    &mut a,
                    &["-init_hw_device", &format!("vaapi=va:{render},driver=iHD")],
                );
                push(&mut a, &["-init_hw_device", "qsv=qs@va"]);
                if ocl && matches!(tier, Tier::Gpu(_)) {
                    push(&mut a, &["-init_hw_device", "opencl=ocl@va"]);
                }
                push(&mut a, &["-filter_hw_device", "qs"]);
            }
            Tier::Gpu(Accel::Vaapi) | Tier::CpuDecode(Accel::Vaapi) => {
                push(
                    &mut a,
                    &["-init_hw_device", &format!("vaapi=va:{render},driver=iHD")],
                );
                if ocl && matches!(tier, Tier::Gpu(_)) {
                    push(&mut a, &["-init_hw_device", "opencl=ocl@va"]);
                }
                push(&mut a, &["-filter_hw_device", "va"]);
            }
            Tier::Cpu => {}
        }
    }

    // Input. Probing is kept short: the streams are already known, and
    // this is time the viewer waits for.
    push(
        &mut a,
        &["-analyzeduration", "3000000", "-probesize", "20000000"],
    );
    if matches!(tier, Tier::Gpu(_)) && encode.is_some() {
        push(
            &mut a,
            &[
                "-hwaccel",
                "vaapi",
                "-hwaccel_output_format",
                "vaapi",
                "-hwaccel_device",
                "va",
                "-hwaccel_flags",
                "+allow_profile_mismatch",
            ],
        );
    }
    push(&mut a, &["-noautorotate"]);
    // A copy starts at a keyframe a little before its first segment (see
    // `Layout::copy_entry`), so the audio is there from the segment's
    // first frame; the video before it is thrown away.
    let seek = match spec.layout.copy_entry(start) {
        Some((_, seek)) if matches!(spec.video_out, VideoOut::Copy) => seek,
        _ => t0,
    };
    if seek > 0.0 {
        push(&mut a, &["-ss", &secs(seek)]);
    }
    a.push("-i".into());
    a.push(spec.input.clone().into_os_string());

    // Video.
    let vin = &spec.video_in;
    let mut map_video = format!("0:{}", vin.index);
    let audio_only = matches!(spec.video_out, VideoOut::None);
    match encode {
        None if audio_only => a.push("-vn".into()),
        None => {
            push(&mut a, &["-c:v:0", "copy"]);
            // Apple players take HEVC in fMP4 only as `hvc1`.
            if spec.container == SegmentContainer::Mp4
                && crate::profile::normalize_codec(&vin.codec) == "hevc"
            {
                push(&mut a, &["-tag:v:0", "hvc1"]);
            }
        }
        Some((codec, hdr, level)) => {
            let chain = video_chain(spec, tier, tb, codec, hdr, &level, t0, ocl);
            match chain {
                Chain::Simple(vf) => {
                    push(&mut a, &["-vf", &vf]);
                }
                Chain::Complex(fc) => {
                    push(&mut a, &["-filter_complex", &fc]);
                    map_video = "[vout]".to_owned();
                }
            }
            encoder_args(&mut a, codec, hdr, &level, tier, spec, vin);
        }
    }

    // Maps.
    if !audio_only {
        push(&mut a, &["-map", &map_video]);
    }
    if let Some(ai) = spec.audio_index {
        push(&mut a, &["-map", &format!("0:{ai}")]);
    }
    match file_subtitles {
        // A whole file keeps its chapters and the subtitles asked for.
        Some(subs) => {
            push(&mut a, &["-map_metadata", "-1"]);
            for i in subs {
                push(&mut a, &["-map", &format!("0:{i}")]);
            }
            if subs.is_empty() {
                a.push("-sn".into());
            } else {
                push(&mut a, &["-c:s", "copy"]);
            }
            a.push("-dn".into());
        }
        None => push(
            &mut a,
            &["-map_metadata", "-1", "-map_chapters", "-1", "-sn", "-dn"],
        ),
    }

    // Audio.
    match spec.audio_out {
        None => a.push("-an".into()),
        Some(AudioTarget::Copy) => push(&mut a, &["-c:a:0", "copy"]),
        Some(AudioTarget::Encode {
            codec,
            channels,
            bitrate,
        }) => {
            push(
                &mut a,
                &[
                    "-c:a:0",
                    codec.encoder(),
                    "-ac:a:0",
                    &channels.to_string(),
                    "-ar:a:0",
                    &spec.audio_sample_rate.unwrap_or(48_000).to_string(),
                ],
            );
            if let Some(b) = bitrate {
                push(&mut a, &["-b:a:0", &b.to_string()]);
            }
            // Fill holes in the source's audio (broadcast recordings
            // have them) with silence, so players that lay audio end to
            // end don't drift ahead of the picture.
            push(&mut a, &["-af:a:0", "aresample=async=1"]);
        }
    }

    (a, seek)
}

/// The container of a whole-file encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileContainer {
    /// MP4 with the index at the front, for players that read it as a
    /// download or over HTTP (Apple's need this).
    Mp4,
    /// Matroska: keeps text and bitmap subtitles.
    Mkv,
    /// Fragmented MP4: written front to back, never revisited, so it can
    /// be sent while it is being made (iPhone downloads). Players read
    /// it like any MP4.
    Fmp4,
}

impl FileContainer {
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 | Self::Fmp4 => "mp4",
            Self::Mkv => "mkv",
        }
    }
}

/// Build the ffmpeg arguments for encoding all of `spec`'s input into one
/// file `out` (a download copy), on `tier`. `subtitles` are ffprobe
/// indexes of subtitle streams copied along (Matroska only). Progress is
/// written to stdout (`-progress pipe:1`).
#[must_use]
pub fn build_file(
    spec: &EncodeSpec,
    tier: Tier,
    tb: &Toolbox,
    container: FileContainer,
    subtitles: &[i32],
    out: &Path,
) -> Vec<OsString> {
    let subs: &[i32] = match container {
        FileContainer::Mkv => subtitles,
        FileContainer::Mp4 | FileContainer::Fmp4 => &[],
    };
    let (mut a, _) = head(spec, tier, tb, 0, Some(subs));
    // A file is not played as it arrives, so the rate can swing more
    // than a stream's: hard scenes get bits from easy ones.
    if let VideoOut::Encode { level, .. } = &spec.video_out {
        for (flag, factor) in [("-maxrate:v:0", 2), ("-bufsize:v:0", 4)] {
            if let Some(i) = a.iter().position(|x| x == flag)
                && let Some(v) = a.get_mut(i + 1)
            {
                *v = (level.video_bitrate * factor).to_string().into();
            }
        }
    }
    push(
        &mut a,
        &["-max_muxing_queue_size", "4096", "-progress", "pipe:1"],
    );
    match container {
        FileContainer::Mp4 => push(&mut a, &["-f", "mp4", "-movflags", "+faststart"]),
        // A fragment per keyframe; the empty `moov` up front never needs
        // rewriting.
        FileContainer::Fmp4 => push(
            &mut a,
            &[
                "-f",
                "mp4",
                "-movflags",
                "+frag_keyframe+empty_moov+default_base_moof",
            ],
        ),
        // Room for the seek index at the front, so a player can seek
        // without reading to the end first.
        FileContainer::Mkv => push(
            &mut a,
            &["-f", "matroska", "-reserve_index_space", "1048576"],
        ),
    }
    a.push(out.as_os_str().to_owned());
    a
}

/// Where a copy started at segment `start` writes its GOP files (its
/// playlist is `job-{start}.m3u8` beside the segments, as for encodes).
#[must_use]
pub fn gop_dir(out_dir: &Path, start: u32) -> PathBuf {
    out_dir.join(format!("gop-{start}"))
}

enum Chain {
    Simple(String),
    Complex(String),
}

#[allow(clippy::too_many_arguments)]
fn video_chain(
    spec: &EncodeSpec,
    tier: Tier,
    tb: &Toolbox,
    codec: VideoCodec,
    hdr: HdrHandling,
    level: &Level,
    t0: f64,
    ocl: bool,
) -> Chain {
    let _ = codec;
    let vin = &spec.video_in;
    let ten_bit_out = hdr == HdrHandling::Keep;
    let bitmap = match spec.burn_in {
        Some(BurnIn::Bitmap { index }) => Some(index),
        _ => None,
    };
    let (w, h) = (level.width, level.height);
    let mut f: Vec<String> = Vec::new();
    let (sub_chain, overlay) = match tier {
        Tier::Gpu(accel) => {
            if hdr == HdrHandling::Tonemap {
                f.push(setparams_hdr(vin));
            }
            if vin.interlaced {
                f.push("deinterlace_vaapi=rate=frame:auto=1".to_owned());
            }
            let tonemap = hdr == HdrHandling::Tonemap && tb.gpu_tonemap.is_some();
            // `out_range` also keeps scale_vaapi from passing frames
            // through untouched when the size and format already match:
            // the decoder's own surfaces, mapped to QSV, make the encoder
            // fail to open (-22) on the Arc.
            let fmt = if tonemap {
                String::new()
            } else if ten_bit_out {
                ":format=p010:out_range=tv".to_owned()
            } else {
                ":format=nv12:out_range=tv".to_owned()
            };
            f.push(format!("scale_vaapi=w={w}:h={h}{fmt}:extra_hw_frames=24"));
            if tonemap && ocl {
                f.push("hwmap=derive_device=opencl:mode=read".to_owned());
                f.push("tonemap_opencl=format=nv12:p=bt709:t=bt709:m=bt709:tonemap=bt2390:peak=100:desat=0".to_owned());
                match accel {
                    Accel::Qsv => {
                        f.push(
                            "hwmap=derive_device=qsv:mode=write:reverse=1:extra_hw_frames=16"
                                .to_owned(),
                        );
                        f.push("format=qsv".to_owned());
                    }
                    Accel::Vaapi => {
                        f.push("hwmap=derive_device=vaapi:mode=write:reverse=1".to_owned());
                        f.push("format=vaapi".to_owned());
                    }
                }
            } else {
                if tonemap {
                    f.push(
                        "tonemap_vaapi=format=nv12:p=bt709:t=bt709:m=bt709:extra_hw_frames=32"
                            .to_owned(),
                    );
                }
                if accel == Accel::Qsv {
                    let map = tb.qsv_map.unwrap_or(QsvMap::Derive);
                    f.extend(map.filters().iter().map(|x| (*x).to_owned()));
                }
            }
            let up = match accel {
                Accel::Qsv => "hwupload=derive_device=qsv:extra_hw_frames=64",
                Accel::Vaapi => "hwupload",
            };
            let ov = match accel {
                Accel::Qsv => format!("overlay_qsv=eof_action=pass:repeatlast=0:w={w}:h={h}"),
                Accel::Vaapi => format!("overlay_vaapi=eof_action=pass:repeatlast=0:w={w}:h={h}"),
            };
            (format!("format=bgra,{up}"), ov)
        }
        Tier::CpuDecode(accel) => {
            let fmt = if ten_bit_out { "p010le" } else { "nv12" };
            f.extend(cpu_filters(spec, level, hdr, tb, t0, fmt));
            let upload = match accel {
                Accel::Qsv => "hwupload=extra_hw_frames=64,format=qsv",
                Accel::Vaapi => "hwupload",
            };
            if bitmap.is_none() {
                f.push(upload.to_owned());
            }
            (
                format!("scale=w={w}:h={h}"),
                format!("overlay=eof_action=pass:repeatlast=0,format={fmt},{upload}"),
            )
        }
        Tier::Cpu => {
            let fmt = if ten_bit_out {
                "yuv420p10le"
            } else {
                "yuv420p"
            };
            f.extend(cpu_filters(spec, level, hdr, tb, t0, fmt));
            (
                format!("scale=w={w}:h={h}"),
                format!("overlay=eof_action=pass:repeatlast=0,format={fmt}"),
            )
        }
    };
    match bitmap {
        None => Chain::Simple(f.join(",")),
        Some(si) => Chain::Complex(format!(
            "[0:{}]{}[main];[0:{si}]{sub_chain}[sub];[main][sub]{overlay}[vout]",
            vin.index,
            f.join(","),
        )),
    }
}

fn encoder_args(
    a: &mut Vec<OsString>,
    codec: VideoCodec,
    hdr: HdrHandling,
    level: &Level,
    tier: Tier,
    spec: &EncodeSpec,
    vin: &VideoIn,
) {
    let b = level.video_bitrate;
    let rate = [
        "-b:v:0".to_owned(),
        b.to_string(),
        "-maxrate:v:0".to_owned(),
        b.to_string(),
        "-bufsize:v:0".to_owned(),
        (b * 2).to_string(),
    ];
    let accel = match tier {
        Tier::Gpu(x) | Tier::CpuDecode(x) => Some(x),
        Tier::Cpu => None,
    };
    let enc = match (accel, codec) {
        (Some(Accel::Qsv), c) => format!("{}_qsv", c.name()),
        (Some(Accel::Vaapi), c) => format!("{}_vaapi", c.name()),
        (None, VideoCodec::H264) => "libx264".to_owned(),
        (None, VideoCodec::Hevc) => "libx265".to_owned(),
        (None, VideoCodec::Av1) => "libsvtav1".to_owned(),
    };
    push(a, &["-c:v:0", &enc]);
    match accel {
        Some(Accel::Qsv) => {
            push(
                a,
                &[
                    "-preset",
                    "veryfast",
                    "-look_ahead",
                    "0",
                    "-forced_idr",
                    "1",
                ],
            );
            a.extend(rate.iter().map(OsString::from));
        }
        Some(Accel::Vaapi) => {
            push(a, &["-rc_mode", "VBR"]);
            a.extend(rate.iter().map(OsString::from));
        }
        None => match codec {
            VideoCodec::H264 => {
                push(
                    a,
                    &[
                        "-preset",
                        "veryfast",
                        "-crf",
                        "23",
                        "-sc_threshold:v:0",
                        "0",
                    ],
                );
                a.extend(rate[2..].iter().map(OsString::from));
                push(a, &["-profile:v:0", "high"]);
            }
            VideoCodec::Hevc => {
                push(
                    a,
                    &[
                        "-preset",
                        "ultrafast",
                        "-crf",
                        "26",
                        "-x265-params",
                        "scenecut=0:log-level=error",
                    ],
                );
                a.extend(rate[2..].iter().map(OsString::from));
            }
            VideoCodec::Av1 => {
                push(
                    a,
                    &["-preset", "10", "-crf", "34", "-svtav1-params", "scd=0"],
                );
            }
        },
    }
    if codec == VideoCodec::H264 && accel.is_some() {
        push(a, &["-profile:v:0", "high"]);
    }
    if codec == VideoCodec::Hevc && spec.container == SegmentContainer::Mp4 {
        // Apple players want the hvc1 sample entry.
        push(a, &["-tag:v:0", "hvc1"]);
    }
    if spec.container == SegmentContainer::Mp4 && codec != VideoCodec::Av1 {
        // No B-frames in fMP4: with them the muxer delays the video and
        // undoes it with an edit list, which players that ignore edit
        // lists (Firefox through hls.js) don't apply, so the picture
        // runs two to four frames behind the sound. AV1 doesn't reorder
        // its output.
        push(a, &["-bf:v:0", "0"]);
    }
    // Keyframes exactly on the segment grid: forced by time, and the GOP
    // set to one segment so the encoder adds none in between.
    push(
        a,
        &[
            "-force_key_frames:0",
            &format!("expr:gte(t,n_forced*{})", secs(spec.layout.segment)),
        ],
    );
    if let Some(frames) = spec.layout.frames {
        let g = frames.to_string();
        push(a, &["-g:v:0", &g, "-keyint_min:v:0", &g]);
    }
    if tier == Tier::Gpu(Accel::Vaapi) {
        // Output colour options make ffmpeg add a software conversion after
        // scale_vaapi, which can't take VA-API frames ("Impossible to
        // convert between the formats"). The frames keep the source's
        // colour description, and the encoder writes it from them.
    } else if hdr == HdrHandling::Keep {
        push(a, &hdr_tags(vin));
    } else {
        push(a, &SDR_TAGS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> EncodeSpec {
        EncodeSpec {
            input: PathBuf::from("/mnt/speedy/plex/movies/A: B's/a.mkv"),
            video_in: VideoIn {
                index: 0,
                codec: "hevc".into(),
                pix_fmt: Some("yuv420p10le".into()),
                width: 3840,
                height: 2160,
                interlaced: false,
                range_type: Some("HDR10".into()),
                color_transfer: Some("smpte2084".into()),
            },
            audio_index: Some(1),
            layout: Layout::new(7200.0, Some(23.976), 3.0),
            container: SegmentContainer::Ts,
            video_out: VideoOut::Encode {
                codec: VideoCodec::H264,
                hdr: HdrHandling::Tonemap,
                level: Level {
                    width: 1920,
                    height: 1080,
                    video_bitrate: 9_000_000,
                },
            },
            audio_out: Some(AudioTarget::Encode {
                codec: crate::types::AudioCodec::Aac,
                channels: 2,
                bitrate: Some(192_000),
            }),
            burn_in: None,
            audio_sample_rate: None,
        }
    }

    fn tb(t: Option<GpuTonemap>) -> Toolbox {
        Toolbox {
            render_node: PathBuf::from("/dev/dri/renderD128"),
            gpu_tonemap: t,
            cpu_tonemap: CpuTonemap::Tonemapx,
            qsv_map: Some(QsvMap::Derive),
            vaapi_sdr: VaapiSdr::default(),
        }
    }

    fn joined(a: &[OsString]) -> String {
        a.iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn audio_only_music_segments() {
        let mut s = spec();
        s.video_out = VideoOut::None;
        s.audio_index = Some(0);
        s.container = SegmentContainer::Mp4;
        // AAC at 48 kHz: 141 frames of 1024 samples per segment.
        s.layout = Layout::new(240.0, Some(46.875), 3.0);
        let a = joined(&build(
            &s,
            Tier::Gpu(Accel::Qsv),
            &tb(None),
            10,
            Path::new("/cache/x"),
        ));
        assert!(!a.contains("hw"), "{a}");
        assert!(a.contains("-ss 30.080000 -i"), "{a}");
        assert!(a.contains("-vn"), "{a}");
        assert!(
            !a.contains("-c:v") && !a.contains("-map 0:0 -map 0:0"),
            "{a}"
        );
        assert!(a.contains("-map 0:0 -map_metadata"), "{a}");
        assert!(a.contains("-hls_time 3.008000"), "{a}");
        assert!(a.contains("-start_number 10"), "{a}");
    }

    #[test]
    fn full_gpu_with_opencl_tonemap() {
        let a = joined(&build(
            &spec(),
            Tier::Gpu(Accel::Qsv),
            &tb(Some(GpuTonemap::Opencl)),
            100,
            Path::new("/cache/x"),
        ));
        assert!(a.contains("-init_hw_device vaapi=va:/dev/dri/renderD128,driver=iHD -init_hw_device qsv=qs@va -init_hw_device opencl=ocl@va -filter_hw_device qs"));
        assert!(a.contains("-hwaccel vaapi -hwaccel_output_format vaapi"));
        assert!(a.contains("-ss 300.300000 -i"));
        assert!(a.contains("-vf setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc,scale_vaapi=w=1920:h=1080:extra_hw_frames=24,hwmap=derive_device=opencl:mode=read,tonemap_opencl="));
        assert!(a.contains("hwmap=derive_device=qsv:mode=write:reverse=1:extra_hw_frames=16,format=qsv -c:v:0 h264_qsv"));
        assert!(a.contains(
            "-force_key_frames:0 expr:gte(t,n_forced*3.003000) -g:v:0 72 -keyint_min:v:0 72"
        ));
        assert!(a.contains("-output_ts_offset 310.300000"));
        assert!(a.contains("-hls_time 3.003000"));
        assert!(a.contains("-start_number 100"));
        assert!(a.ends_with("/cache/x/%d.ts /cache/x/job-100.m3u8"));
        // Nothing leaves video memory.
        assert!(!a.contains("hwdownload"));
    }

    #[test]
    fn vpp_tonemap_and_sdr_scaling() {
        let a = joined(&build(
            &spec(),
            Tier::Gpu(Accel::Qsv),
            &tb(Some(GpuTonemap::Vpp)),
            0,
            Path::new("/c"),
        ));
        assert!(a.contains("scale_vaapi=w=1920:h=1080:extra_hw_frames=24,tonemap_vaapi=format=nv12:p=bt709:t=bt709:m=bt709:extra_hw_frames=32,hwmap=derive_device=qsv,format=qsv"));
        assert!(!a.contains("-ss "));
        assert!(!a.contains("opencl"));

        let mut s = spec();
        s.video_in.range_type = None;
        s.video_out = VideoOut::Encode {
            codec: VideoCodec::H264,
            hdr: HdrHandling::Sdr,
            level: Level {
                width: 1280,
                height: 720,
                video_bitrate: 4_500_000,
            },
        };
        let a = joined(&build(
            &s,
            Tier::Gpu(Accel::Qsv),
            &tb(Some(GpuTonemap::Vpp)),
            0,
            Path::new("/c"),
        ));
        assert!(a.contains("-vf scale_vaapi=w=1280:h=720:format=nv12:out_range=tv:extra_hw_frames=24,hwmap=derive_device=qsv,format=qsv"));
    }

    #[test]
    fn bitmap_burn_in_on_the_gpu() {
        let mut s = spec();
        s.burn_in = Some(BurnIn::Bitmap { index: 4 });
        let a = joined(&build(
            &s,
            Tier::Gpu(Accel::Qsv),
            &tb(Some(GpuTonemap::Vpp)),
            0,
            Path::new("/c"),
        ));
        assert!(a.contains("[0:4]format=bgra,hwupload=derive_device=qsv:extra_hw_frames=64[sub];[main][sub]overlay_qsv=eof_action=pass:repeatlast=0:w=1920:h=1080[vout]"));
        assert!(a.contains("-map [vout] -map 0:1"));
    }

    #[test]
    fn cpu_paths() {
        let mut s = spec();
        s.burn_in = Some(BurnIn::ExternalText {
            path: PathBuf::from("/m/a: b's.srt"),
            fonts_dir: None,
        });
        let a = joined(&build(
            &s,
            Tier::CpuDecode(Accel::Qsv),
            &tb(None),
            10,
            Path::new("/c"),
        ));
        assert!(a.contains("-init_hw_device qsv=qs@va -filter_hw_device qs"));
        assert!(!a.contains("-hwaccel "));
        assert!(a.contains(
            "setpts=PTS+30.030000/TB,subtitles=f=/m/a\\\\: b\\\\\\'s.srt,setpts=PTS-STARTPTS"
        ));
        assert!(a.contains("format=nv12,hwupload=extra_hw_frames=64,format=qsv -c:v:0 h264_qsv"));

        let a = joined(&build(&spec(), Tier::Cpu, &tb(None), 0, Path::new("/c")));
        assert!(!a.contains("init_hw_device"));
        assert!(a.contains("tonemapx=tonemap=bt2390"));
        assert!(a.contains("format=yuv420p -c:v:0 libx264 -preset veryfast -crf 23 -sc_threshold:v:0 0 -maxrate:v:0 9000000"));
    }

    #[test]
    fn hdr_kept_in_hevc_fmp4() {
        let mut s = spec();
        s.container = SegmentContainer::Mp4;
        s.video_out = VideoOut::Encode {
            codec: VideoCodec::Hevc,
            hdr: HdrHandling::Keep,
            level: Level {
                width: 3840,
                height: 2160,
                video_bitrate: 20_000_000,
            },
        };
        let a = joined(&build(
            &s,
            Tier::Gpu(Accel::Qsv),
            &tb(Some(GpuTonemap::Opencl)),
            3,
            Path::new("/c"),
        ));
        assert!(a.contains("scale_vaapi=w=3840:h=2160:format=p010:out_range=tv:extra_hw_frames=24,hwmap=derive_device=qsv,format=qsv"));
        assert!(a.contains("-c:v:0 hevc_qsv"));
        assert!(a.contains("-tag:v:0 hvc1"));
        assert!(a.contains("-color_trc smpte2084"));
        assert!(a.contains("-hls_segment_type fmp4 -hls_fmp4_init_filename init-3.mp4"));
        assert!(!a.contains("-init_hw_device opencl"));
    }

    #[test]
    fn reverse_qsv_map_when_derive_fails() {
        let mut t = tb(None);
        t.qsv_map = Some(QsvMap::Reverse);
        let a = joined(&build(
            &spec(),
            Tier::Gpu(Accel::Qsv),
            &t,
            0,
            Path::new("/c"),
        ));
        assert!(a.contains(
            "format=nv12:out_range=tv:extra_hw_frames=24,hwmap=derive_device=qsv:mode=write:reverse=1:extra_hw_frames=16,format=qsv"
        ), "{a}");
    }

    #[test]
    fn full_vaapi_has_no_output_colour_options() {
        let mut t = tb(None);
        t.qsv_map = None;
        let a = joined(&build(
            &spec(),
            Tier::Gpu(Accel::Vaapi),
            &t,
            0,
            Path::new("/c"),
        ));
        assert!(a.contains("scale_vaapi="), "{a}");
        assert!(!a.contains("-color_primaries"), "{a}");
        let a = joined(&build(
            &spec(),
            Tier::CpuDecode(Accel::Qsv),
            &t,
            0,
            Path::new("/c"),
        ));
        assert!(a.contains("-color_primaries"), "{a}");
    }

    #[test]
    fn decodable_on_arc() {
        let mut v = spec().video_in;
        assert!(gpu_decodes(&v));
        v.codec = "h264".into();
        assert!(!gpu_decodes(&v), "no H.264 High 10 decode");
        v.pix_fmt = Some("yuv420p".into());
        assert!(gpu_decodes(&v));
        v.codec = "mpeg4".into();
        assert!(!gpu_decodes(&v));
    }
}
