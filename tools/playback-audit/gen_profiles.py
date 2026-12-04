"""Write the native client device profiles used by the playback audit.

Each is a hand translation of the client's own profile builder, for one
typical device, so the two servers can be asked the same thing:

- android-tv.json: jellyfin-androidtv util/profile/deviceProfile.kt
  (master, Dec 2026) on a SHIELD-like box: HEVC Main 10, no AV1, AC-3 and
  E-AC-3 passthrough on, DTS and TrueHD off, PGS and ASS direct play off,
  default 100 Mbit/s cap.
- android-app.json: jellyfin-android player/deviceprofile/
  DeviceProfileBuilder.kt (ExoPlayer) on a Pixel-like phone that decodes
  H.264, HEVC, VP8, VP9 and AV1.

Jellyfin Web's profile is captured from headless Chromium (capture_web.js).
"""
import json, os

def cond(c, p, v, req=False):
    return {"Condition": c, "Property": p, "Value": str(v), "IsRequired": req}

def atv():
    audio = ["aac", "aac_latm", "ac3", "alac", "eac3", "flac", "mlp", "mp2", "mp3", "opus",
             "pcm_alaw", "pcm_mulaw", "pcm_s16le", "pcm_s20le", "pcm_s24le", "vorbis"]
    ts_audio = [c for c in ["aac", "ac3", "eac3", "mp3"] if c in audio]
    fmp4_audio = [c for c in ["aac", "ac3", "eac3", "mp3", "alac", "flac", "opus", "dts"] if c in audio]
    vid = "hevc,h264"
    hevc_bad = ["DOVIInvalid", "DOVIWithEL", "DOVIWithELHDR10Plus", "DOVI", "HDR10Plus"]
    subs = []
    def sp(fmt, embed=False, ext=False, hls=False, enc=False):
        for on, m in [(embed, "Embed"), (ext, "External"), (hls, "Hls"), (enc, "Encode")]:
            if on: subs.append({"Format": fmt, "Method": m})
    sp("vtt", True, True, True); sp("webvtt", True, True, True)
    sp("srt", True, True); sp("subrip", True, True); sp("ttml", True, True)
    for f in ["dvbsub", "dvdsub", "idx"]: sp(f, True, enc=True)
    sp("pgs", enc=True); sp("pgssub", enc=True)
    sp("ass", enc=True); sp("ssa", enc=True)
    return {
        "Name": "AndroidTV-Default",
        "MaxStaticBitrate": 100_000_000, "MaxStreamingBitrate": 100_000_000,
        "TranscodingProfiles": [
            {"Type": "Video", "Context": "Streaming", "Container": "ts", "Protocol": "hls",
             "VideoCodec": vid, "AudioCodec": ",".join(ts_audio), "CopyTimestamps": False,
             "EnableSubtitlesInManifest": True, "Conditions": []},
            {"Type": "Video", "Context": "Streaming", "Container": "mp4", "Protocol": "hls",
             "VideoCodec": vid, "AudioCodec": ",".join(fmp4_audio), "CopyTimestamps": False,
             "EnableSubtitlesInManifest": True, "Conditions": []},
            {"Type": "Audio", "Context": "Streaming", "Container": "ts", "Protocol": "hls",
             "AudioCodec": "aac", "Conditions": []},
        ],
        "DirectPlayProfiles": [
            {"Type": "Video", "Container": "asf,hls,m4v,mkv,mov,mp4,ogm,ogv,ts,vob,webm,wmv,xvid",
             "VideoCodec": "av1,h264,hevc,mpeg,mpeg2video,vc1,vp8,vp9", "AudioCodec": ",".join(audio)},
            {"Type": "Audio", "AudioCodec": ",".join(audio)},
        ],
        "ContainerProfiles": [],
        "CodecProfiles": [
            {"Type": "Video", "Codec": "h264", "Conditions": [cond("EqualsAny", "VideoProfile", "high|main|baseline|constrained baseline|high 10")], "ApplyConditions": []},
            {"Type": "Video", "Codec": "h264", "Conditions": [cond("LessThanEqual", "VideoLevel", 52)],
             "ApplyConditions": [cond("EqualsAny", "VideoProfile", "high|main|baseline|constrained baseline")]},
            {"Type": "Video", "Codec": "h264", "Conditions": [cond("LessThanEqual", "VideoLevel", 52)],
             "ApplyConditions": [cond("Equals", "VideoProfile", "high 10")]},
            {"Type": "Video", "Codec": "h264", "Conditions": [cond("LessThanEqual", "RefFrames", 12)],
             "ApplyConditions": [cond("GreaterThanEqual", "Width", 1200)]},
            {"Type": "Video", "Codec": "h264", "Conditions": [cond("LessThanEqual", "RefFrames", 4)],
             "ApplyConditions": [cond("GreaterThanEqual", "Width", 1900)]},
            {"Type": "Video", "Codec": "hevc", "Conditions": [cond("EqualsAny", "VideoProfile", "main|main 10")], "ApplyConditions": []},
            {"Type": "Video", "Codec": "hevc", "Conditions": [cond("LessThanEqual", "VideoLevel", 153)],
             "ApplyConditions": [cond("Equals", "VideoProfile", "main")]},
            {"Type": "Video", "Codec": "hevc", "Conditions": [cond("LessThanEqual", "VideoLevel", 153)],
             "ApplyConditions": [cond("Equals", "VideoProfile", "main 10")]},
            {"Type": "Video", "Codec": "av1", "Conditions": [cond("Equals", "VideoProfile", "none")], "ApplyConditions": []},
            {"Type": "Video", "Codec": "vc1", "Conditions": [cond("NotEquals", "VideoProfile", "none")], "ApplyConditions": []},
            {"Type": "Video", "Codec": "h264", "Conditions": [cond("LessThanEqual", "Width", 4096), cond("LessThanEqual", "Height", 2304)], "ApplyConditions": []},
            {"Type": "Video", "Codec": "hevc", "Conditions": [cond("LessThanEqual", "Width", 4096), cond("LessThanEqual", "Height", 2304)], "ApplyConditions": []},
            {"Type": "Video", "Codec": "hevc", "Conditions": [cond("NotEquals", "VideoRangeType", "|".join(hevc_bad))],
             "ApplyConditions": [cond("EqualsAny", "VideoRangeType", "|".join(hevc_bad))]},
            {"Type": "VideoAudio", "Conditions": [cond("LessThanEqual", "AudioChannels", 8)], "ApplyConditions": []},
        ],
        "SubtitleProfiles": subs,
    }

def android_app():
    pcm = ["pcm_s8", "pcm_s16be", "pcm_s16le", "pcm_s24le", "pcm_s32le", "pcm_f32le", "pcm_alaw", "pcm_mulaw"]
    device_video = {"mpeg2video", "h263", "mpeg4", "h264", "hevc", "av1", "vp8", "vp9"}
    device_audio = {"mp3", "aac", "opus", "vorbis", "flac", "alac", "ac3", "eac3", *pcm}
    forced = set(pcm) | {"alac", "aac", "ac3", "eac3", "dts", "mlp", "truehd"}
    table = [
        ("mp4", ["mpeg1video", "mpeg2video", "h263", "mpeg4", "h264", "hevc", "av1", "vp9"], ["mp1", "mp2", "mp3", "aac", "alac", "ac3", "opus"]),
        ("fmp4", ["mpeg1video", "mpeg2video", "h263", "mpeg4", "h264", "hevc", "av1", "vp9"], ["mp3", "aac", "ac3", "eac3"]),
        ("webm", ["vp8", "vp9", "av1"], ["vorbis", "opus"]),
        ("mkv", ["mpeg1video", "mpeg2video", "h263", "mpeg4", "h264", "hevc", "av1", "vp8", "vp9"], pcm + ["mp1", "mp2", "mp3", "aac", "vorbis", "opus", "flac", "alac", "ac3", "eac3", "dts", "mlp", "truehd"]),
        ("mp3", [], ["mp3"]), ("ogg", [], ["vorbis", "opus", "flac"]), ("wav", [], pcm),
        ("mpegts", ["mpeg1video", "mpeg2video", "mpeg4", "h264", "hevc"], pcm + ["mp1", "mp2", "mp3", "aac", "ac3", "eac3", "dts", "mlp", "truehd"]),
        ("flv", ["mpeg4", "h264"], ["mp3", "aac"]), ("aac", [], ["aac"]), ("flac", [], ["flac"]),
        ("3gp", ["h263", "mpeg4", "h264", "hevc"], ["3gpp", "aac", "flac"]),
    ]
    vprofiles = {"h264": "baseline|constrained baseline|main|high", "hevc": "main|main 10", "vp9": "profile 0|profile 2", "av1": "main"}
    dp, cp, codec = [], [], []
    for c, vs, as_ in table:
        v = [x for x in vs if x in device_video]
        a = [x for x in as_ if x in device_audio or x in forced]
        if v:
            cp.append({"Type": "Video", "Container": c, "Conditions": []})
            dp.append({"Type": "Video", "Container": c, "VideoCodec": ",".join(v), "AudioCodec": ",".join(a)})
            for x in v:
                if x in vprofiles:
                    codec.append({"Type": "Video", "Container": c, "Codec": x, "ApplyConditions": [],
                                  "Conditions": [cond("EqualsAny", "VideoProfile", vprofiles[x])]})
        if a:
            cp.append({"Type": "Audio", "Container": c, "Conditions": []})
            dp.append({"Type": "Audio", "Container": c, "AudioCodec": ",".join(a)})
    mkv_audio = ",".join(table[3][2])
    subs = [{"Format": f, "Method": "Embed"} for f in ["dvbsub", "pgssub", "srt", "subrip", "ttml"]] + \
           [{"Format": f, "Method": "External"} for f in ["srt", "subrip", "ttml", "vtt", "webvtt"]]
    return {
        "Name": "Jellyfin Android",
        "DirectPlayProfiles": dp,
        "TranscodingProfiles": [
            {"Type": "Video", "Container": "ts", "VideoCodec": "h264", "AudioCodec": "mp1,mp2,mp3,aac,ac3,eac3,dts,mlp,truehd", "Protocol": "hls", "Conditions": []},
            {"Type": "Video", "Container": "mkv", "VideoCodec": "h264", "AudioCodec": mkv_audio, "Protocol": "hls", "Conditions": []},
            {"Type": "Audio", "Container": "mp3", "VideoCodec": "", "AudioCodec": "mp3", "Protocol": "http", "Conditions": []},
        ],
        "ContainerProfiles": cp, "CodecProfiles": codec, "SubtitleProfiles": subs,
        "MaxStreamingBitrate": 120000000, "MaxStaticBitrate": 100000000, "MusicStreamingTranscodingBitrate": 384000,
    }

d = os.path.join(os.path.dirname(os.path.abspath(__file__)), "profiles")
for name, p in [("android-tv", atv()), ("android-app", android_app())]:
    with open(os.path.join(d, name + ".json"), "w") as f:
        json.dump(p, f, indent=1)
    print(name, len(json.dumps(p)))
