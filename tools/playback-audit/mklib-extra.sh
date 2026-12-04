#!/bin/bash
# Extra media for the playback audit, on top of tools/ui-audit/mklib.sh:
# codecs and stream layouts that drive the direct play / remux / transcode
# decision, default stream selection and subtitle burn-in.
set -e
R=${1:-/srv/media}
F="ffmpeg -hide_banner -loglevel error -y"
V="testsrc2=size=1280x720:rate=24"
M="$R/movies"
mk() { [ -f "$1" ] && return 1; mkdir -p "$(dirname "$1")"; }
ass() { cat > "$1" <<A
[Script Info]
ScriptType: v4.00+
PlayResX: 1280
PlayResY: 720

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Arial,48,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,{\b1}Styled{\b0} line one
Dialogue: 0,0:00:10.00,0:00:15.00,Default,,0,0,0,,Styled line two
A
}

# Several audio and subtitle tracks with non-first defaults: German SRT
# default, English ASS, English SRT forced, AC-3 5.1 default. (ffmpeg
# can't make a bitmap track from text, so there is none.)
f="$M/Subs Galore (2022)/Subs Galore (2022).mkv"
if mk "$f"; then
  ass /tmp/sg.ass
  printf '1\n00:00:01,000 --> 00:00:05,000\nDeutsch eins\n\n2\n00:00:10,000 --> 00:00:15,000\nDeutsch zwei\n' > /tmp/sg.de.srt
  printf '1\n00:00:02,000 --> 00:00:06,000\nForced line\n' > /tmp/sg.forced.srt
  $F -f lavfi -i "$V:duration=90" -f lavfi -i "sine=f=440:d=90" -f lavfi -i "sine=f=550:d=90" \
     -i /tmp/sg.de.srt -i /tmp/sg.ass -i /tmp/sg.forced.srt \
     -map 0 -map 1 -map 2 -map 3 -map 4 -map 5 \
     -c:v libx264 -preset ultrafast -c:a:0 aac -ac:a:0 2 -c:a:1 ac3 -ac:a:1 6 \
     -c:s:0 srt -c:s:1 ass -c:s:2 srt \
     -metadata:s:a:0 language=eng -metadata:s:a:1 language=eng -metadata:s:a:1 title="Surround" \
     -metadata:s:s:0 language=ger -metadata:s:s:1 language=eng -metadata:s:s:2 language=eng \
     -disposition:a:0 0 -disposition:a:1 default \
     -disposition:s:0 default -disposition:s:1 0 -disposition:s:2 forced \
     -shortest "$f"
fi

# Far above any auto cap: 1080p H.264 at about 60 Mbit/s.
f="$M/High Bitrate (2022)/High Bitrate (2022).mp4"
mk "$f" && $F -f lavfi -i "testsrc2=size=1920x1080:rate=24:duration=20" -f lavfi -i "sine=f=440:d=20" \
  -c:v libx264 -preset ultrafast -b:v 60M -minrate 60M -maxrate 60M -bufsize 60M -x264-params nal-hrd=cbr \
  -c:a aac -shortest -movflags +faststart "$f"

# AV1 + Opus in Matroska.
f="$M/Av1 Movie (2023)/Av1 Movie (2023).mkv"
mk "$f" && $F -f lavfi -i "$V:duration=40" -f lavfi -i "sine=f=440:d=40" \
  -c:v libsvtav1 -preset 12 -c:a libopus -shortest "$f"

# VP9 + Opus WebM.
f="$M/Vp9 Web (2021)/Vp9 Web (2021).webm"
mk "$f" && $F -f lavfi -i "$V:duration=30" -f lavfi -i "sine=f=440:d=30" \
  -c:v libvpx-vp9 -deadline realtime -cpu-used 8 -b:v 1M -c:a libopus -shortest "$f"

# DTS 5.1 only.
f="$M/Dts Movie (2018)/Dts Movie (2018).mkv"
mk "$f" && $F -f lavfi -i "$V:duration=40" -f lavfi -i "sine=f=440:d=40" \
  -c:v libx264 -preset ultrafast -c:a dca -strict -2 -ac 6 -shortest "$f"

# HEVC in MP4 (hvc1), stereo AAC: Swift/Apple direct plays, Chrome doesn't.
f="$M/Hevc Mp4 (2024)/Hevc Mp4 (2024).mp4"
mk "$f" && $F -f lavfi -i "$V:duration=40" -f lavfi -i "sine=f=440:d=40" \
  -c:v libx265 -preset ultrafast -tag:v hvc1 -x265-params log-level=none -c:a aac -shortest "$f"

# Music in formats browsers and TVs disagree on.
A="$R/music/Format Band/Formats (2024)"
aud() { mk "$A/$1" || return 0; $F -f lavfi -i "sine=frequency=$((300+$2*50)):duration=40" \
  -metadata title="$3" -metadata artist="Format Band" -metadata album="Formats" \
  -metadata album_artist="Format Band" -metadata date=2024 -metadata track="$2" "${@:4}" "$A/$1"; }
aud "01 - Alac.m4a" 1 "Alac" -c:a alac
aud "02 - Opus.opus" 2 "Opus" -c:a libopus
aud "03 - Wav.wav" 3 "Wav" -c:a pcm_s16le
aud "04 - HiRes.flac" 4 "HiRes" -c:a flac -sample_fmt s32 -ar 96000
aud "05 - Vorbis.ogg" 5 "Vorbis" -c:a libvorbis
echo done
