//! End-to-end transcoding: PlaybackInfo with an app's DeviceProfile, then
//! the HLS master playlist, a level playlist, segments and a seek, as
//! hls.js and AVPlayer fetch them. Needs ffmpeg (the CPU path).

use std::process::Command;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jf_api::{AppState, app, service};
use jf_core::config::{Config, HwAccel, Transcoding};
use jf_db::{Db, NewSession};
use serde_json::{Value, json};
use tower::ServiceExt;

const CLIENT: &str =
    r#"MediaBrowser Client="Jellyfin iOS", Device="iPhone", DeviceId="dev-ios", Version="1.6.0""#;

struct H {
    state: AppState,
    svc: jf_api::Service,
    _cache: tempfile::TempDir,
}

impl H {
    async fn new() -> Self {
        let db = Db::open_in_memory().await.unwrap();
        let user = db
            .create_user("admin", None, &json!({"IsAdministrator": true}), &json!({}))
            .await
            .unwrap();
        db.create_session(
            "tok",
            &NewSession {
                user_id: user.id,
                device_id: "dev-ios",
                device_name: "iPhone",
                client: "Jellyfin iOS",
                app_version: "1.6.0",
            },
        )
        .await
        .unwrap();
        let cache = tempfile::tempdir().unwrap();
        let config = Config {
            cache_dir: cache.path().to_owned(),
            transcoding: Transcoding {
                hw_accel: HwAccel::None,
                ..Transcoding::default()
            },
            ..Config::default()
        };
        let state = AppState::new(db, config).await.unwrap();
        Self {
            svc: service(app(state.clone())),
            state,
            _cache: cache,
        }
    }

    async fn raw(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Vec<u8>, String) {
        self.raw_as("tok", method, uri, body).await
    }

    async fn raw_as(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Vec<u8>, String) {
        let req = Request::builder().method(method).uri(uri).header(
            header::AUTHORIZATION,
            format!(r#"{CLIENT}, Token="{token}""#),
        );
        let req = match body {
            Some(b) => req
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let resp = self.svc.clone().oneshot(req).await.unwrap();
        let st = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        (st, bytes, ct)
    }

    async fn text(&self, uri: &str) -> String {
        let (st, b, _) = self.raw("GET", uri, None).await;
        let s = String::from_utf8_lossy(&b).into_owned();
        assert_eq!(st, StatusCode::OK, "GET {uri}: {s}");
        s
    }
}

/// The iOS app: direct plays MP4 only, HLS fMP4 with H.264/HEVC otherwise.
fn ios_profile() -> Value {
    json!({
        "MaxStreamingBitrate": 20000000,
        "DirectPlayProfiles": [
            {"Container": "mp4,m4v,mov", "Type": "Video", "VideoCodec": "h264,hevc", "AudioCodec": "aac,ac3,eac3"}
        ],
        "TranscodingProfiles": [
            {"Container": "mp4", "Type": "Video", "Protocol": "hls", "Context": "Streaming",
             "VideoCodec": "h264,hevc", "AudioCodec": "aac,ac3,eac3", "MaxAudioChannels": "6"}
        ],
        "SubtitleProfiles": [{"Format": "vtt", "Method": "External"}]
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn mkv_on_ios_gets_hls_with_levels_and_seekable_segments() {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        return;
    }
    let media = tempfile::tempdir().unwrap();
    let dir = media.path().join("movies/Clip (2020)");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("Clip (2020).mkv");
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=24000/1001",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=300:sample_rate=48000",
            "-t",
            "20",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "ac3",
        ])
        .arg(&file)
        .status()
        .unwrap();
    assert!(ok.success());

    let h = H::new().await;
    let path = media
        .path()
        .join("movies")
        .to_string_lossy()
        .replace('/', "%2F");
    let (st, _, _) = h
        .raw(
            "POST",
            &format!("/Library/VirtualFolders?collectionType=movies&name=Movies&paths={path}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, b, _) = h.raw("GET", "/Library/VirtualFolders", None).await;
    let lib: Value = serde_json::from_slice(&b).unwrap();
    let lib = lib[0]["ItemId"].as_str().unwrap().to_owned();
    h.state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    let (_, b, _) = h
        .raw("GET", "/Items?Recursive=true&IncludeItemTypes=Movie", None)
        .await;
    let items: Value = serde_json::from_slice(&b).unwrap();
    let id = items["Items"][0]["Id"].as_str().unwrap().to_owned();

    // PlaybackInfo with the iOS profile: no direct play for MKV.
    let (st, b, _) = h
        .raw(
            "POST",
            &format!("/Items/{id}/PlaybackInfo"),
            Some(json!({"DeviceProfile": ios_profile()})),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let info: Value = serde_json::from_slice(&b).unwrap();
    let src = &info["MediaSources"][0];
    assert_eq!(src["SupportsDirectPlay"], false, "{src}");
    assert_eq!(src["TranscodingSubProtocol"], "hls");
    assert_eq!(src["TranscodingContainer"], "mp4");
    let url = src["TranscodingUrl"].as_str().unwrap().to_owned();
    assert!(
        url.starts_with(&format!("/videos/{id}/master.m3u8?")),
        "{url}"
    );
    assert!(
        url.contains("TranscodeReasons=ContainerNotSupported"),
        "{url}"
    );
    // The quality menu: Jellyfin Web asks where it is, then for
    // PlaybackInfo again with the chosen bitrate in the body.
    let (st, b, _) = h.raw("GET", "/System/Endpoint", None).await;
    assert_eq!(st, StatusCode::OK);
    let ep: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(ep["IsInNetwork"], true);
    let (st, b, _) = h
        .raw(
            "POST",
            &format!("/Items/{id}/PlaybackInfo"),
            Some(json!({
                "DeviceProfile": ios_profile(),
                "MaxStreamingBitrate": 1_500_000,
                "StartTimeTicks": 50_000_000
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let low: Value = serde_json::from_slice(&b).unwrap();
    let low = &low["MediaSources"][0];
    let low_url = low["TranscodingUrl"].as_str().unwrap();
    assert!(low_url.contains("MaxStreamingBitrate=1500000"), "{low_url}");
    assert!(low_url.contains("StartTimeTicks=50000000"), "{low_url}");
    let low_master = h.text(low_url).await;
    let top: i64 = low_master
        .lines()
        .filter_map(|l| l.split("BANDWIDTH=").nth(1))
        .filter_map(|b| b.split(',').next()?.parse().ok())
        .max()
        .unwrap();
    assert!(top <= 1_500_000 * 12 / 10, "{low_master}");
    // The speed test behind "Auto".
    let (st, b, _) = h
        .raw("GET", "/Playback/BitrateTest?Size=500000", None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b.len(), 500_000);

    // Without a profile, nothing changes for clients that decide themselves.
    let (_, b, _) = h
        .raw("POST", &format!("/Items/{id}/PlaybackInfo"), None)
        .await;
    let plain: Value = serde_json::from_slice(&b).unwrap();
    assert!(plain["MediaSources"][0]["TranscodingUrl"].is_null());

    // The user's "Max resolution" (Dashboard, Streaming resolution).
    let (_, b, _) = h.raw("GET", "/Users/Me", None).await;
    let me: Value = serde_json::from_slice(&b).unwrap();
    let uid = me["Id"].as_str().unwrap().to_owned();
    let mut config = me["Configuration"].clone();
    config["MaxStreamingHeight"] = json!(480);
    let (st, _, _) = h
        .raw(
            "POST",
            &format!("/Users/{uid}/Configuration"),
            Some(config.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    // An app saving its own settings keeps it, through either route.
    config.as_object_mut().unwrap().remove("MaxStreamingHeight");
    h.raw(
        "POST",
        &format!("/Users/{uid}/Configuration"),
        Some(config.clone()),
    )
    .await;
    let (st, _, _) = h
        .raw(
            "POST",
            &format!("/Users/{uid}"),
            Some(json!({"Name": "admin", "Configuration": config})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    // An API key playing for a named user gets that user's cap.
    let (st, _, _) = h.raw("POST", "/Auth/Keys?App=Kodi", None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, b, _) = h.raw("GET", "/Auth/Keys", None).await;
    let key = serde_json::from_slice::<Value>(&b).unwrap()["Items"][0]["AccessToken"]
        .as_str()
        .unwrap()
        .to_owned();
    let (st, b, _) = h
        .raw_as(
            &key,
            "POST",
            &format!("/Items/{id}/PlaybackInfo?UserId={uid}"),
            Some(json!({"DeviceProfile": ios_profile()})),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let keyed: Value = serde_json::from_slice(&b).unwrap();
    let keyed_url = keyed["MediaSources"][0]["TranscodingUrl"].as_str().unwrap();
    assert!(keyed_url.contains("MaxHeight=480"), "{keyed_url}");
    let (_, b, _) = h
        .raw(
            "POST",
            &format!("/Items/{id}/PlaybackInfo"),
            Some(json!({"DeviceProfile": ios_profile()})),
        )
        .await;
    let capped: Value = serde_json::from_slice(&b).unwrap();
    let capped_url = capped["MediaSources"][0]["TranscodingUrl"]
        .as_str()
        .unwrap();
    assert!(capped_url.contains("MaxHeight=480"), "{capped_url}");
    assert!(
        capped_url.contains("VideoResolutionNotSupported"),
        "{capped_url}"
    );
    let capped_master = h.text(capped_url).await;
    assert!(capped_master.contains("x480"), "{capped_master}");
    let (_, b, _) = h.raw("GET", "/Users/Me", None).await;
    let mut config = serde_json::from_slice::<Value>(&b).unwrap()["Configuration"].clone();
    config["MaxStreamingHeight"] = json!(0);
    h.raw("POST", &format!("/Users/{uid}/Configuration"), Some(config))
        .await;

    // H.264 the client can play: the video is remuxed, cut at the MKV's
    // keyframes (every 250 frames here), one level.
    // Not "direct stream": clients would fetch the file as it is.
    assert_eq!(src["SupportsDirectStream"], false, "{src}");
    let master = h.text(&url).await;
    let variants: Vec<&str> = master.lines().filter(|l| l.starts_with("hls1/")).collect();
    assert_eq!(variants.len(), 1, "{master}");
    let base = format!("/videos/{id}/");
    let level = h.text(&format!("{base}{}", variants[0])).await;
    let segs: Vec<&str> = level.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(segs.len(), 2, "{level}");
    assert!(level.contains("#EXTINF:10.427"), "{level}");
    for file in [
        format!("init.mp4?{}", segs[0].split_once('?').unwrap().1),
        segs[1].to_owned(),
        segs[0].to_owned(),
    ] {
        let (st, body, _) = h.raw("GET", &format!("{base}hls1/0/{file}"), None).await;
        assert_eq!(st, StatusCode::OK, "{file}");
        assert!(!body.is_empty());
    }

    // The same without stream copy: encoded.
    let url = url.replace("AllowVideoStreamCopy=true", "AllowVideoStreamCopy=false");
    // Master playlist: several levels, all advertising codecs.
    let master = h.text(&url).await;
    assert!(master.starts_with("#EXTM3U"));
    assert!(!master.contains("IMAGE-STREAM"), "{master}");
    // With trickplay tiles, the master playlist lists them, as upstream.
    let jid: jf_core::id::JfId = id.parse().unwrap();
    let set = jf_db::TrickplayInfo {
        width: 320,
        height: 180,
        tile_width: 10,
        tile_height: 10,
        thumbnail_count: 12,
        interval_ms: 10_000,
        bandwidth: 5000,
    };
    h.state.db.save_trickplay(jid, &[set]).await.unwrap();
    let with = h.text(&url).await;
    assert!(
        with.contains(&format!(
            "#EXT-X-IMAGE-STREAM-INF:BANDWIDTH=5000,RESOLUTION=320x180,CODECS=\"jpeg\",URI=\"Trickplay/320/tiles.m3u8?MediaSourceId={}&ApiKey=",
            jid.to_n()
        )),
        "{with}"
    );
    let without = h.text(&format!("{url}&EnableTrickplay=false")).await;
    assert!(!without.contains("IMAGE-STREAM"), "{without}");
    let variants: Vec<&str> = master.lines().filter(|l| l.starts_with("hls1/")).collect();
    assert!(variants.len() >= 2, "{master}");
    assert!(master.contains("CODECS=\"avc1."));

    // Level playlist, init segment and segments, relative to the master.
    let base = format!("/videos/{id}/");
    let level = h.text(&format!("{base}{}", variants[0])).await;
    assert!(level.contains("#EXT-X-MAP:URI=\"init.mp4?"));
    let segs: Vec<&str> = level.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(segs.len(), 7);
    let level_base = format!("{base}hls1/0/");
    let (st, init, ct) = h
        .raw(
            "GET",
            &format!(
                "{level_base}init.mp4?{}",
                segs[0].split_once('?').unwrap().1
            ),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ct, "video/mp4");
    assert!(!init.is_empty());
    let (st, seg0, _) = h
        .raw("GET", &format!("{level_base}{}", segs[0]), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!seg0.is_empty());
    // Seek to the end: a new encode starts there.
    let (st, _, _) = h
        .raw("GET", &format!("{level_base}{}", segs[6]), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    // A lower level, same grid.
    let (st, _, _) = h
        .raw("GET", &format!("{base}hls1/1/{}", segs[3]), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    // Past the end.
    let past = segs[0].replacen("0.mp4", "99.mp4", 1);
    let (st, _, _) = h.raw("GET", &format!("{level_base}{past}"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // The player stops: encodes end.
    let (st, _, _) = h
        .raw(
            "DELETE",
            "/Videos/ActiveEncodings?DeviceId=dev-ios&PlaySessionId=x",
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
}

/// Bytes in a temporary file, for ffprobe.
fn media_dir_file(bytes: &[u8]) -> tempfile::NamedTempFile {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut f, bytes).unwrap();
    f
}

fn ffmpeg_audio(file: &std::path::Path, codec: &str) {
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=8",
            "-ac",
            "2",
            "-c:a",
            codec,
        ])
        .arg(file)
        .status()
        .unwrap();
    assert!(ok.success());
}

/// `/Audio/{id}/universal` as Jellify and Jellyfin Web call it: FLAC is
/// sent as is, ALAC is transcoded for Web (AAC) and Jellify (MP3), and a
/// replay comes from the cache with byte ranges.
#[tokio::test(flavor = "multi_thread")]
async fn universal_audio_direct_and_transcoded() {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        return;
    }
    let media = tempfile::tempdir().unwrap();
    let dir = media.path().join("music/Artist/Album");
    std::fs::create_dir_all(&dir).unwrap();
    ffmpeg_audio(&dir.join("01 Flac.flac"), "flac");
    ffmpeg_audio(&dir.join("02 Alac.m4a"), "alac");

    let h = H::new().await;
    let path = media
        .path()
        .join("music")
        .to_string_lossy()
        .replace('/', "%2F");
    let (st, _, _) = h
        .raw(
            "POST",
            &format!("/Library/VirtualFolders?collectionType=music&name=Music&paths={path}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, b, _) = h.raw("GET", "/Library/VirtualFolders", None).await;
    let lib: Value = serde_json::from_slice(&b).unwrap();
    let lib = lib[0]["ItemId"].as_str().unwrap().to_owned();
    h.state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    let (_, b, _) = h
        .raw(
            "GET",
            "/Items?Recursive=true&IncludeItemTypes=Audio&SortBy=SortName",
            None,
        )
        .await;
    let items: Value = serde_json::from_slice(&b).unwrap();
    let id_of = |name: &str| {
        items["Items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["Name"].as_str().unwrap_or_default().contains(name))
            .unwrap_or_else(|| panic!("no {name} in {items}"))["Id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let flac = id_of("Flac");
    let alac = id_of("Alac");

    let jellify = "container=mp3,aac,m4a|aac,m4b|aac,flac,alac,m4a|alac,m4b|alac,wav,opus,ogg\
                   &transcodingContainer=mp3&transcodingProtocol=http&audioCodec=mp3\
                   &maxStreamingBitrate=140000000";
    // Jellify before it listed ALAC.
    let jellify_old = "container=mp3,aac,m4a|aac,m4b|aac,flac,wav,opus,ogg\
                       &transcodingContainer=mp3&transcodingProtocol=http&audioCodec=mp3\
                       &maxStreamingBitrate=140000000";
    let web = "Container=opus,webm|opus,ts|mp3,mp3,aac,m4a|aac,m4b|aac,flac,webma,webm|webma,wav,ogg\
               &TranscodingContainer=mp4&TranscodingProtocol=hls&AudioCodec=aac\
               &MaxStreamingBitrate=140000000";

    // FLAC: the file itself.
    let (st, b, ct) = h
        .raw("GET", &format!("/Audio/{flac}/universal?{jellify}"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ct, "audio/flac");
    assert_eq!(&b[..4], b"fLaC");
    assert_eq!(
        b.len() as u64,
        std::fs::metadata(dir.join("01 Flac.flac")).unwrap().len()
    );

    // Jellify below "Original" quality: FLAC left out, 320k MP3 asked
    // for. PlaybackInfo hands back a transcoding URL, and it plays MP3.
    let low = json!({
        "EnableDirectStream": false,
        "EnableTranscoding": true,
        "MaxStreamingBitrate": 320000,
        "DeviceProfile": {
            "MaxStreamingBitrate": 320000,
            "DirectPlayProfiles": [
                {"Container": "mp3", "Type": "Audio"},
                {"Container": "m4a", "AudioCodec": "aac", "Type": "Audio"}
            ],
            "TranscodingProfiles": [
                {"Type": "Audio", "Container": "mp3", "AudioCodec": "mp3",
                 "Protocol": "http", "Context": "Streaming"}
            ]
        }
    });
    let (st, b, _) = h
        .raw(
            "POST",
            &format!("/Items/{flac}/PlaybackInfo"),
            Some(low.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let info: Value = serde_json::from_slice(&b).unwrap();
    let src = &info["MediaSources"][0];
    assert_eq!(src["SupportsDirectPlay"], false, "{src}");
    let url = src["TranscodingUrl"]
        .as_str()
        .unwrap_or_else(|| panic!("{src}"));
    assert!(
        url.contains("/universal?") && url.contains("MaxStreamingBitrate=320000"),
        "{url}"
    );
    let (st, b, ct) = h.raw("GET", url, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ct, "audio/mpeg");
    assert_ne!(&b[..4], b"fLaC");
    // At "Original" (FLAC listed): no transcoding URL.
    let mut orig = low;
    orig["MaxStreamingBitrate"] = json!(140_000_000);
    orig["EnableDirectStream"] = json!(true);
    orig["DeviceProfile"]["DirectPlayProfiles"]
        .as_array_mut()
        .unwrap()
        .push(json!({"Container": "flac", "Type": "Audio"}));
    orig["DeviceProfile"]["MaxStreamingBitrate"] = json!(140_000_000);
    // Jellify's profile also names a 320k music transcoding bitrate: that
    // sets the encode, not whether FLAC plays.
    orig["DeviceProfile"]["MusicStreamingTranscodingBitrate"] = json!(320_000);
    orig.as_object_mut().unwrap().remove("MaxStreamingBitrate");
    let (_, b, _) = h
        .raw("POST", &format!("/Items/{flac}/PlaybackInfo"), Some(orig))
        .await;
    let info: Value = serde_json::from_slice(&b).unwrap();
    assert!(
        info["MediaSources"][0]["TranscodingUrl"].is_null(),
        "{info}"
    );

    // ALAC on Web: AAC over HLS, as upstream (master playlist from the
    // universal URL, `main.m3u8` and fMP4 segments under `/Audio/{id}`).
    let (st, b, ct) = h
        .raw("GET", &format!("/Audio/{alac}/universal?{web}"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ct, "application/vnd.apple.mpegurl");
    let master = String::from_utf8(b.to_vec()).unwrap();
    assert!(master.contains("CODECS=\"mp4a.40.2\""), "{master}");
    let variant = master
        .lines()
        .find(|l| l.starts_with("main.m3u8?"))
        .unwrap();
    let (st, b, _) = h
        .raw("GET", &format!("/Audio/{alac}/{variant}"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    let media = String::from_utf8(b.to_vec()).unwrap();
    let init = media
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-MAP:URI=\""))
        .map(|l| l.trim_end_matches('"'))
        .unwrap();
    assert!(init.starts_with("hls1/main/-1.mp4?"), "{media}");
    let segs: Vec<&str> = media
        .lines()
        .filter(|l| l.starts_with("hls1/main/"))
        .collect();
    assert!(segs.len() >= 2, "{media}");
    let mut whole = Vec::new();
    for uri in std::iter::once(init).chain(segs.iter().copied()) {
        let (st, b, ct) = h.raw("GET", &format!("/Audio/{alac}/{uri}"), None).await;
        assert_eq!(st, StatusCode::OK, "{uri}");
        assert_eq!(ct, "audio/mp4");
        whole.extend_from_slice(&b);
    }
    let out = media_dir_file(&whole);
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
        ])
        .arg(out.path())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "aac");

    // ALAC on Jellify today: the file.
    let (st, _, ct) = h
        .raw("GET", &format!("/Audio/{alac}/universal?{jellify}"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ct, "audio/mp4");

    // ALAC where it isn't listed: MP3, from a seek point too.
    let (st, b, ct) = h
        .raw(
            "GET",
            &format!("/Audio/{alac}/universal?{jellify_old}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ct, "audio/mpeg");
    let full = b.len();
    assert!(full > 10_000, "{full} bytes");
    let (st, b, _) = h
        .raw(
            "GET",
            &format!("/Audio/{alac}/universal?{jellify_old}&StartTimeTicks=40000000"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(b.len() < full * 3 / 4, "{} of {full}", b.len());

    // The finished transcode is kept: the replay has byte ranges.
    let mut ranged = false;
    for _ in 0..50 {
        let req = Request::builder()
            .uri(format!("/Audio/{alac}/universal?{jellify_old}"))
            .header(header::AUTHORIZATION, format!(r#"{CLIENT}, Token="tok""#))
            .header(header::RANGE, "bytes=0-99")
            .body(Body::empty())
            .unwrap();
        let resp = h.svc.clone().oneshot(req).await.unwrap();
        if resp.status() == StatusCode::PARTIAL_CONTENT {
            assert_eq!(resp.headers()[header::CONTENT_TYPE], "audio/mpeg");
            let b = resp.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(b.len(), 100);
            ranged = true;
            break;
        }
        let _ = resp.into_body().collect().await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(ranged, "replay never came from the cache");
}
