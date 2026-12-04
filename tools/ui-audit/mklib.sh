#!/bin/bash
# Sample library for the UI audit.
set -e
R=${1:-/srv/media}
F="ffmpeg -hide_banner -loglevel error -y"
mkdir -p "$R"/{movies,tv,music}
vid() { # out dur codec extra...
  out=$1; dur=$2; shift 2
  [ -f "$out" ] && return; mkdir -p "$(dirname "$out")"
  $F -f lavfi -i "testsrc2=size=1280x720:rate=24:duration=$dur" -f lavfi -i "sine=frequency=440:duration=$dur" "$@" -shortest "$out"
}
img() { [ -f "$1" ] || { mkdir -p "$(dirname "$1")"; $F -f lavfi -i "color=c=$2:size=${3:-600x900}" -frames:v 1 "$1"; }; }
srt() { [ -f "$1" ] || printf '1\n00:00:01,000 --> 00:00:05,000\n%s line one\n\n2\n00:00:10,000 --> 00:00:15,000\n%s line two\n' "$2" "$2" > "$1"; }

M="$R/movies"
d="$M/Night Watch (2019)"; srt /tmp/nw.srt English
if [ ! -f "$d/Night Watch (2019).mkv" ]; then mkdir -p "$d"
 $F -f lavfi -i "testsrc2=size=1280x720:rate=24:duration=120" -f lavfi -i "sine=f=440:d=120" -f lavfi -i "sine=f=660:d=120" -i /tmp/nw.srt \
  -map 0 -map 1 -map 2 -map 3 -c:v libx264 -preset ultrafast -c:a:0 aac -ac:a:0 2 -c:a:1 ac3 -ac:a:1 6 -c:s srt \
  -metadata:s:a:0 language=eng -metadata:s:a:1 language=fre -metadata:s:a:1 title="French 5.1" -metadata:s:s:0 language=eng "$d/Night Watch (2019).mkv"; fi
srt "$d/Night Watch (2019).es.srt" Spanish
img "$d/poster.jpg" 0x2b4c7e; img "$d/fanart.jpg" 0x1b2c3e 1920x1080
cat > "$d/Night Watch (2019).nfo" <<N
<movie><title>Night Watch</title><year>2019</year><plot>A test movie about watching at night.</plot><genre>Drama</genre><genre>Thriller</genre><actor><name>Jane Tester</name><role>Lead</role></actor><director>Joe Director</director><studio>Test Studio</studio><mpaa>PG-13</mpaa><rating>7.4</rating></movie>
N
d="$M/Hevc Feature (2020)"; vid "$d/Hevc Feature (2020).mkv" 120 -c:v libx265 -preset ultrafast -pix_fmt yuv420p10le -x265-params log-level=none -c:a eac3 -ac 6
img "$d/poster.jpg" 0x7e5b2b
d="$M/Second Feature (2021)"; vid "$d/Second Feature (2021).mp4" 60 -c:v libx264 -preset ultrafast -c:a aac
img "$d/poster.jpg" 0x5b7e2b
d="$M/Old Classic (1975)"; vid "$d/Old Classic (1975).avi" 30 -c:v mpeg4 -c:a mp3

T="$R/tv/Test Show (2020)"
img "$T/poster.jpg" 0x7e2b4c; img "$T/fanart.jpg" 0x3e1b2c 1920x1080
echo '<tvshow><title>Test Show</title><year>2020</year><plot>A show for testing.</plot><genre>Comedy</genre></tvshow>' > "$T/tvshow.nfo"
for s in 1 2; do for e in 1 2 3; do vid "$T/Season 0$s/Test Show S0${s}E0$e.mkv" 60 -c:v libx264 -preset ultrafast -c:a aac; done; done
T2="$R/tv/Other Series (2018)"; img "$T2/poster.jpg" 0x2b7e7e
for e in 1 2; do vid "$T2/Season 01/Other Series S01E0$e.mp4" 40 -c:v libx264 -preset ultrafast -c:a aac; done

aud() { # file track title artist album albumartist year genre
  [ -f "$1" ] && return; mkdir -p "$(dirname "$1")"
  $F -f lavfi -i "sine=frequency=$((300+$2*50)):duration=45" -metadata title="$3" -metadata artist="$4" -metadata album="$5" -metadata album_artist="$6" -metadata date="$7" -metadata genre="$8" -metadata track="$2" "${@:9}" "$1"; }
A="$R/music/Test Artist/Test Album (2021)"
aud "$A/01 - First Song.flac" 1 "First Song" "Test Artist" "Test Album" "Test Artist" 2021 Rock
aud "$A/02 - Second Song.flac" 2 "Second Song" "Test Artist feat. Guest" "Test Album" "Test Artist" 2021 Rock
aud "$A/03 - Third Song.flac" 3 "Third Song" "Test Artist" "Test Album" "Test Artist" 2021 Rock
img "$A/cover.jpg" 0x4c7e2b 600x600
printf '[ti:First Song]\n[ar:Test Artist]\n[00:00.50]First line\n[00:02.00]Second line\n' > "$A/01 - First Song.lrc"
A="$R/music/Test Artist/Later Album (2023)"
aud "$A/01 - Late One.mp3" 1 "Late One" "Test Artist" "Later Album" "Test Artist" 2023 Pop -c:a libmp3lame
aud "$A/02 - Late Two.mp3" 2 "Late Two" "Test Artist" "Later Album" "Test Artist" 2023 Pop -c:a libmp3lame
img "$A/folder.jpg" 0x7e4c2b 600x600
A="$R/music/Various/Compilation (2010)"
aud "$A/01 - Comp A.m4a" 1 "Comp A" "Band A" "Compilation" "Various Artists" 2010 Jazz -c:a aac
aud "$A/02 - Comp B.m4a" 2 "Comp B" "Band B" "Compilation" "Various Artists" 2010 Jazz -c:a aac
echo done
