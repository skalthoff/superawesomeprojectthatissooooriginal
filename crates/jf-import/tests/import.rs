//! Importing a Jellyfin database (a small one built here with the same
//! tables and column types as 10.11's).

use std::path::Path;

use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{Db, ItemQuery};
use jf_import::{Options, Source, import};
use jf_media::Prober;
use jf_service::Refresher;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, Executor};

/// How EF Core stores a Guid.
fn g(id: JfId) -> String {
    let n = id.to_n().to_uppercase();
    format!(
        "{}-{}-{}-{}-{}",
        &n[..8],
        &n[8..12],
        &n[12..16],
        &n[16..20],
        &n[20..]
    )
}

fn touch(root: &Path, rel: &str, body: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

const SCHEMA: &str = r#"
CREATE TABLE Users (Id TEXT PRIMARY KEY, Username TEXT, Password TEXT, MustUpdatePassword INTEGER,
  AudioLanguagePreference TEXT, AuthenticationProviderId TEXT, PasswordResetProviderId TEXT,
  InvalidLoginAttemptCount INTEGER, LastActivityDate TEXT, LastLoginDate TEXT,
  LoginAttemptsBeforeLockout INTEGER, MaxActiveSessions INTEGER, SubtitleMode INTEGER,
  PlayDefaultAudioTrack INTEGER, SubtitleLanguagePreference TEXT, DisplayMissingEpisodes INTEGER,
  DisplayCollectionsView INTEGER, EnableLocalPassword INTEGER, HidePlayedInLatest INTEGER,
  RememberAudioSelections INTEGER, RememberSubtitleSelections INTEGER,
  EnableNextEpisodeAutoPlay INTEGER, EnableAutoLogin INTEGER, EnableUserPreferenceAccess INTEGER,
  MaxParentalRatingScore INTEGER, MaxParentalRatingSubScore INTEGER, RemoteClientBitrateLimit INTEGER,
  InternalId INTEGER, SyncPlayAccess INTEGER, CastReceiverId TEXT, RowVersion INTEGER);
CREATE TABLE Permissions (Id INTEGER PRIMARY KEY, Kind INTEGER, Value INTEGER, UserId TEXT,
  Permission_Permissions_Guid TEXT, RowVersion INTEGER);
CREATE TABLE Preferences (Id INTEGER PRIMARY KEY, Kind INTEGER, Value TEXT, UserId TEXT,
  Preference_Preferences_Guid TEXT, RowVersion INTEGER);
CREATE TABLE Devices (Id INTEGER PRIMARY KEY, AccessToken TEXT, AppName TEXT, AppVersion TEXT,
  DateCreated TEXT, DateLastActivity TEXT, DateModified TEXT, DeviceId TEXT, DeviceName TEXT,
  IsActive INTEGER, UserId TEXT);
CREATE TABLE ApiKeys (Id INTEGER PRIMARY KEY, AccessToken TEXT, DateCreated TEXT,
  DateLastActivity TEXT, Name TEXT);
CREATE TABLE ActivityLogs (Id INTEGER PRIMARY KEY, Name TEXT, Overview TEXT, ShortOverview TEXT,
  Type TEXT, UserId TEXT, ItemId TEXT, DateCreated TEXT, LogSeverity INTEGER, RowVersion INTEGER);
CREATE TABLE BaseItems (Id TEXT PRIMARY KEY, Type TEXT, Path TEXT, Name TEXT, OriginalTitle TEXT,
  ForcedSortName TEXT, Overview TEXT, Tagline TEXT, OfficialRating TEXT, CommunityRating REAL,
  CriticRating REAL, ProductionYear INTEGER, PremiereDate TEXT, EndDate TEXT, IndexNumber INTEGER,
  ParentIndexNumber INTEGER, Genres TEXT, Studios TEXT, Tags TEXT, ProductionLocations TEXT,
  IsLocked INTEGER, DateCreated TEXT, Size INTEGER, RunTimeTicks INTEGER, TotalBitrate INTEGER);
CREATE TABLE MediaStreamInfos (ItemId TEXT, StreamIndex INTEGER, StreamType INTEGER, Codec TEXT,
  Language TEXT, ChannelLayout TEXT, Width INTEGER, Height INTEGER, BitDepth INTEGER,
  AverageFrameRate REAL, ColorTransfer TEXT, IsDefault INTEGER, Channels INTEGER,
  IsExternal INTEGER);
CREATE TABLE Chapters (ItemId TEXT, ChapterIndex INTEGER, StartPositionTicks INTEGER, Name TEXT);
CREATE TABLE BaseItemProviders (ItemId TEXT, ProviderId TEXT, ProviderValue TEXT);
CREATE TABLE Peoples (Id TEXT PRIMARY KEY, Name TEXT, PersonType TEXT);
CREATE TABLE PeopleBaseItemMap (ItemId TEXT, PeopleId TEXT, Role TEXT, SortOrder INTEGER,
  ListOrder INTEGER);
CREATE TABLE BaseItemMetadataFields (Id INTEGER, ItemId TEXT);
CREATE TABLE BaseItemImageInfos (Id TEXT PRIMARY KEY, ItemId TEXT, Path TEXT, ImageType INTEGER,
  Width INTEGER, Height INTEGER, Blurhash BLOB, DateModified TEXT);
CREATE TABLE UserData (ItemId TEXT, UserId TEXT, CustomDataKey TEXT, AudioStreamIndex INTEGER,
  IsFavorite INTEGER, LastPlayedDate TEXT, Likes INTEGER, PlayCount INTEGER,
  PlaybackPositionTicks INTEGER, Played INTEGER, Rating REAL, RetentionDate TEXT,
  SubtitleStreamIndex INTEGER);
CREATE TABLE DisplayPreferences (Id INTEGER PRIMARY KEY, ChromecastVersion INTEGER, Client TEXT,
  DashboardTheme TEXT, EnableNextVideoInfoOverlay INTEGER, IndexBy INTEGER, ItemId TEXT,
  ScrollDirection INTEGER, ShowBackdrop INTEGER, ShowSidebar INTEGER, SkipBackwardLength INTEGER,
  SkipForwardLength INTEGER, TvHome TEXT, UserId TEXT);
CREATE TABLE HomeSection (Id INTEGER PRIMARY KEY, DisplayPreferencesId INTEGER, "Order" INTEGER,
  Type INTEGER);
CREATE TABLE CustomItemDisplayPreferences (Id INTEGER PRIMARY KEY, Client TEXT, ItemId TEXT,
  Key TEXT, UserId TEXT, Value TEXT);
CREATE TABLE MediaSegments (Id TEXT PRIMARY KEY, EndTicks INTEGER, ItemId TEXT,
  SegmentProviderId TEXT, StartTicks INTEGER, Type INTEGER);
CREATE TABLE TrickplayInfos (ItemId TEXT NOT NULL, Width INTEGER NOT NULL, Bandwidth INTEGER,
  Height INTEGER, Interval INTEGER, ThumbnailCount INTEGER, TileHeight INTEGER, TileWidth INTEGER,
  PRIMARY KEY (ItemId, Width));
CREATE TABLE ImageInfos (Id INTEGER PRIMARY KEY, LastModified TEXT, Path TEXT, UserId TEXT);
"#;

// A real Jellyfin hash of "pass" is PBKDF2-SHA512 with 210000 iterations;
// one iteration keeps the test quick. Value from the published vector
// shape: computed below.
fn hash(password: &str) -> String {
    // Recompute with the same parameters Jellyfin uses (64-byte output).
    use std::fmt::Write;
    let salt = b"0123456789abcdef";
    let mut out = [0u8; 64];
    pbkdf2_sha512(password.as_bytes(), salt, 1, &mut out);
    let hex = |b: &[u8]| {
        b.iter().fold(String::new(), |mut s, x| {
            let _ = write!(s, "{x:02X}");
            s
        })
    };
    format!("$PBKDF2-SHA512$iterations=1${}${}", hex(salt), hex(&out))
}

fn pbkdf2_sha512(p: &[u8], s: &[u8], c: u32, out: &mut [u8]) {
    // Through the API crate's verifier there is no public hasher, so use the
    // same algorithm via the pbkdf2 crate the API depends on.
    pbkdf2::pbkdf2_hmac::<sha2::Sha512>(p, s, c, out);
}

#[tokio::test]
async fn imports_users_libraries_metadata_and_history() {
    let tmp = tempfile::tempdir().unwrap();
    let media = tmp.path().join("media");
    let cfg = tmp.path().join("oldconfig");
    let movie_path = media.join("movies/Alien (1979)/Alien (1979).mkv");
    touch(&media, "movies/Alien (1979)/Alien (1979).mkv", b"x");
    touch(&media, "tv/Show/Season 1/Show S01E01.mkv", b"x");
    // Library definitions as Jellyfin keeps them.
    touch(&cfg, "root/default/Movies/movies.collection", b"");
    // Newer releases: folders in options.xml. Older: .mblink shortcuts.
    touch(
        &cfg,
        "root/default/Movies/options.xml",
        format!(
            "<?xml version=\"1.0\"?>\n<LibraryOptions>\n  <EnableLUFSScan>false</EnableLUFSScan>\n  <PathInfos>\n    <MediaPathInfo>\n      <Path>{}</Path>\n    </MediaPathInfo>\n  </PathInfos>\n</LibraryOptions>\n",
            media.join("movies").display()
        )
        .as_bytes(),
    );
    touch(&cfg, "root/default/Shows/tvshows.collection", b"");
    touch(
        &cfg,
        "root/default/Shows/tv.mblink",
        media.join("tv").to_string_lossy().as_bytes(),
    );
    // The collections "library" is only their folder; it isn't created.
    touch(&cfg, "root/default/Collections/boxsets.collection", b"");
    // A poster in Jellyfin's own metadata folder.
    touch(&cfg, "metadata/library/ab/alien/poster.jpg", b"jpeg");
    // The Movies library's tile picture.
    touch(&cfg, "metadata/library/cd/movies/poster.png", b"png");
    touch(&cfg, "users/alice/profile.png", b"png");
    touch(
        &cfg,
        "metadata/People/S/Sigourney Weaver/folder.jpg",
        b"jpeg",
    );

    let movie = JfId::for_item(
        ItemKind::Movie.type_full_name(),
        movie_path.to_str().unwrap(),
        false,
    );
    // Its trickplay tiles where upstream keeps them.
    let old_tiles = jf_trickplay::set_dir(&cfg.join("data/trickplay"), movie, 320, 10, 10);
    std::fs::create_dir_all(&old_tiles).unwrap();
    std::fs::write(old_tiles.join("0.jpg"), b"tile0").unwrap();
    std::fs::write(old_tiles.join("1.jpg"), b"tile1").unwrap();
    let gone = JfId::new_random();
    let song = JfId::new_random();
    let movies_lib = JfId::new_random();
    let shows_lib = JfId::new_random();
    let boxsets_lib = JfId::new_random();
    let alice = JfId::new_random();
    let bob = JfId::new_random();
    let person = JfId::new_random();

    std::fs::create_dir_all(cfg.join("data")).unwrap();
    let mut conn = SqliteConnectOptions::new()
        .filename(cfg.join("data/jellyfin.db"))
        .create_if_missing(true)
        .connect()
        .await
        .unwrap();
    conn.execute(SCHEMA).await.unwrap();
    let q = |sql: String| sql;
    for sql in [
        q(format!(
            "INSERT INTO Users (Id, Username, Password, SubtitleMode, PlayDefaultAudioTrack,
                LastLoginDate, SyncPlayAccess)
             VALUES ('{}', 'alice', '{}', 4, 1, '2026-11-30 20:01:02.1234567', 0),
                    ('{}', 'bob', NULL, 0, 1, NULL, 0)",
            g(alice),
            hash("pass"),
            g(bob)
        )),
        q(format!(
            "INSERT INTO Permissions (Kind, Value, UserId) VALUES (0, 1, '{0}'), (16, 1, '{0}'),
                (0, 0, '{1}'), (16, 0, '{1}')",
            g(alice),
            g(bob)
        )),
        q(format!(
            "INSERT INTO Preferences (Kind, Value, UserId) VALUES (5, '{}|{}', '{}'),
                (11, '{}|{}', '{}')",
            g(movies_lib),
            g(boxsets_lib),
            g(bob),
            g(shows_lib),
            g(movies_lib),
            g(alice)
        )),
        q(format!(
            "INSERT INTO Devices (AccessToken, AppName, AppVersion, DateCreated, DateLastActivity,
                DeviceId, DeviceName, UserId)
             VALUES ('oldtoken', 'Jellyfin Android TV', '0.18', '2025-01-01 00:00:00',
                     '{}', 'tv-1', 'Living room', '{}')",
            (chrono::Utc::now() - chrono::Duration::days(2)).format("%Y-%m-%d %H:%M:%S"),
            g(alice)
        )),
        q(format!(
            "INSERT INTO ActivityLogs (Name, ShortOverview, Type, UserId, DateCreated, LogSeverity)
             VALUES ('alice successfully authenticated', 'IP address: 10.0.0.2',
                     'AuthenticationSucceeded', '{}', '2025-03-01 10:00:00', 2),
                    ('Scan Media Library failed', NULL, 'TaskFailed',
                     '00000000-0000-0000-0000-000000000000', '2025-03-02 10:00:00', 4)",
            g(alice)
        )),
        q("INSERT INTO ApiKeys (AccessToken, Name, DateCreated)
             VALUES ('seerrkey', 'Jellyseerr', '2025-01-01 00:00:00')"
            .into()),
        q(format!(
            "INSERT INTO BaseItems (Id, Type, Path, Name) VALUES
               ('{}', 'MediaBrowser.Controller.Entities.CollectionFolder', '/config/root/default/Movies', 'Movies'),
               ('{}', 'MediaBrowser.Controller.Entities.CollectionFolder', '/config/root/default/Shows', 'Shows'),
               ('{}', 'MediaBrowser.Controller.Entities.CollectionFolder', '/config/root/default/Collections', 'Collections')",
            g(movies_lib),
            g(shows_lib),
            g(boxsets_lib)
        )),
        q(format!(
            "INSERT INTO BaseItems (Id, Type, Path, Name, Overview, OfficialRating, Genres,
                ProductionYear, IsLocked, DateCreated)
             VALUES ('{}', 'MediaBrowser.Controller.Entities.Movies.Movie', '{}', 'Alien',
                     'In space, no one can hear you scream.', 'R', 'Horror|Science Fiction',
                     1979, 0, '2019-03-04 05:06:07')",
            g(movie),
            movie_path.display()
        )),
        q(format!(
            "INSERT INTO BaseItemProviders VALUES ('{0}', 'Tmdb', '348'), ('{0}', 'Imdb', 'tt0078748')",
            g(movie)
        )),
        q(format!(
            "INSERT INTO Peoples VALUES ('{}', 'Sigourney Weaver', 'Actor')",
            g(person)
        )),
        q(format!(
            "INSERT INTO PeopleBaseItemMap VALUES ('{}', '{}', 'Ripley', 0, 0)",
            g(movie),
            g(person)
        )),
        q(format!("INSERT INTO BaseItemMetadataFields VALUES (6, '{}')", g(movie))),
        q(format!(
            "INSERT INTO ImageInfos (LastModified, Path, UserId)
             VALUES ('2025-06-01 00:00:00', '/config/users/alice/profile.png', '{}')",
            g(alice)
        )),
        q(format!(
            "INSERT INTO BaseItemImageInfos VALUES ('{}', '{}', '/config/metadata/library/ab/alien/poster.jpg',
                0, 1000, 1500, X'4c4b4e', '2024-01-01 00:00:00')",
            g(JfId::new_random()),
            g(movie)
        )),
        q(format!(
            "INSERT INTO BaseItemImageInfos VALUES ('{}', '{}', '/config/metadata/library/cd/movies/poster.png',
                0, 960, 540, NULL, '2024-01-01 00:00:00')",
            g(JfId::new_random()),
            g(movies_lib)
        )),
        // A cast photo, on the old Person item under metadata/People.
        q(format!(
            "INSERT INTO BaseItems (Id, Type, Path, Name) VALUES ('{p}',
               'MediaBrowser.Controller.Entities.Person',
               '%MetadataPath%/People/S/Sigourney Weaver', 'Sigourney Weaver');
             INSERT INTO BaseItemImageInfos VALUES ('{}', '{p}',
               '%MetadataPath%/People/S/Sigourney Weaver/folder.jpg', 0, 400, 600, NULL,
               '2024-01-01 00:00:00')",
            g(JfId::new_random()),
            p = g(person)
        )),
        q(format!(
            "INSERT INTO UserData (ItemId, UserId, CustomDataKey, IsFavorite, LastPlayedDate,
                PlayCount, PlaybackPositionTicks, Played)
             VALUES ('{m}', '{a}', 'k1', 1, '2026-11-01 21:00:00', 2, 0, 1),
                    ('{m}', '{a}', 'k2', 0, NULL, 0, 0, 0),
                    ('{m}', '{b}', 'k1', 0, '2026-11-02 21:00:00', 0, 9000000000, 0),
                    ('{gone}', '{a}', 'k1', 1, NULL, 1, 0, 1)",
            m = g(movie),
            a = g(alice),
            b = g(bob),
            gone = g(gone)
        )),
        q(format!(
            "INSERT INTO DisplayPreferences (Id, ChromecastVersion, Client, EnableNextVideoInfoOverlay,
                ItemId, ScrollDirection, ShowBackdrop, ShowSidebar, SkipBackwardLength,
                SkipForwardLength, UserId)
             VALUES (1, 0, 'emby', 1, '{}', 0, 1, 0, 10000, 30000, '{}')",
            g(JfId::for_item("", "usersettings", false)),
            g(alice)
        )),
        q("INSERT INTO HomeSection (DisplayPreferencesId, \"Order\", Type) VALUES (1, 0, 4), (1, 1, 7)"
            .into()),
        q(format!(
            "INSERT INTO MediaSegments VALUES ('{}', 900000000, '{}', 'intro-skipper', 300000000, 5)",
            g(JfId::new_random()),
            g(movie)
        )),
        // Tiles for the movie at two widths; only the 320 folder is there.
        q(format!(
            "INSERT INTO TrickplayInfos VALUES ('{m}', 320, 4100, 134, 10000, 150, 10, 10),
                                               ('{m}', 640, 9100, 268, 10000, 150, 10, 10)",
            m = g(movie)
        )),
    ] {
        conn.execute(sql.as_str()).await.unwrap();
    }
    conn.execute(
        format!(
            "INSERT INTO UserData (ItemId, UserId, CustomDataKey, IsFavorite, PlayCount, Played,
                PlaybackPositionTicks)
             VALUES ('00000000-0000-0000-0000-000000000001', '{b}', 'tt0078748', 1, 1, 1, 0),
                    ('00000000-0000-0000-0000-000000000001', '{b}', '81189001001', 0, 3, 1, 0),
                    ('00000000-0000-0000-0000-000000000001', '{b}', 'nothing-matches', 1, 1, 1, 0)",
            b = g(bob)
        )
        .as_str(),
    )
    .await
    .unwrap();
    // The show and its episode, so the detached "<tvdb>SSSEEE" row above
    // finds the episode.
    let series = JfId::new_random();
    let episode_path = media.join("tv/Show/Season 1/Show S01E01.mkv");
    let episode = JfId::for_item(
        ItemKind::Episode.type_full_name(),
        episode_path.to_str().unwrap(),
        false,
    );
    conn.execute(
        format!(
            "ALTER TABLE BaseItems ADD COLUMN SeriesId TEXT;
             INSERT INTO BaseItems (Id, Type, Name) VALUES
               ('{s}', 'MediaBrowser.Controller.Entities.TV.Series', 'Show');
             INSERT INTO BaseItems (Id, Type, Path, Name, SeriesId, ParentIndexNumber, IndexNumber)
               VALUES ('{e}', 'MediaBrowser.Controller.Entities.TV.Episode', '{p}', 'Pilot', '{s}', 1, 1);
             INSERT INTO BaseItemProviders VALUES ('{s}', 'Tvdb', '81189')",
            s = g(series),
            e = g(episode),
            p = episode_path.display()
        )
        .as_str(),
    )
    .await
    .unwrap();
    // A collection whose second entry is only known by path, and a third
    // entry that is gone.
    let boxset = JfId::new_random();
    conn.execute(
        format!(
            "ALTER TABLE BaseItems ADD COLUMN Data TEXT;
             INSERT INTO BaseItems (Id, Type, Path, Name, Overview, Data) VALUES ('{}',
               'MediaBrowser.Controller.Entities.Movies.BoxSet',
               '%AppDataPath%/collections/Alien Collection [boxset]', 'Alien Collection',
               'All the Alien films.',
               '{{\"LinkedChildren\":[{{\"Path\":\"{}\",\"Type\":\"Manual\"}},
                  {{\"ItemId\":\"{}\",\"Type\":\"Manual\"}}]}}')",
            g(boxset),
            movie_path.display(),
            g(gone)
        )
        .as_str(),
    )
    .await
    .unwrap();
    // A playlist as 10.11 stores it: a virtual path, no entries in Data,
    // the list in playlist.xml. The music server has one with the same
    // name, so the same id.
    let playlist = JfId::new_random();
    conn.execute(
        format!(
            "INSERT INTO BaseItems (Id, Type, Path, Name, Data) VALUES ('{}',
               'MediaBrowser.Controller.Playlists.Playlist',
               '%AppDataPath%/playlists/Road trip', 'Road trip', '{{}}')",
            g(playlist)
        )
        .as_str(),
    )
    .await
    .unwrap();
    touch(
        &cfg,
        "data/playlists/Road trip/playlist.xml",
        format!(
            "<?xml version=\"1.0\"?>\n<Item>\n  <OwnerUserId>{}</OwnerUserId>\n  <PlaylistItems>\n    <PlaylistItem>\n      <Path>{}</Path>\n    </PlaylistItem>\n  </PlaylistItems>\n</Item>\n",
            alice.to_n(),
            movie_path.display()
        )
        .as_bytes(),
    );
    // What the old server's probes found: the movie's file is unchanged
    // (same size), the episode's has changed since.
    conn.execute(
        format!(
            "UPDATE BaseItems SET Size = 1, RunTimeTicks = 70260000000, TotalBitrate = 8000000
               WHERE Id = '{m}';
             UPDATE BaseItems SET Size = 999 WHERE Id = '{e}';
             INSERT INTO MediaStreamInfos VALUES
               ('{m}', 0, 2, 'srt', 'eng', NULL, NULL, NULL, NULL, NULL, NULL, 0, NULL, 1),
               ('{m}', 1, 1, 'hevc', NULL, NULL, 1920, 1080, 10, 23.976, 'smpte2084', 1, NULL, 0),
               ('{m}', 2, 0, 'eac3', 'eng', '5.1', NULL, NULL, NULL, NULL, NULL, 1, 6, 0),
               ('{e}', 0, 1, 'h264', NULL, NULL, 1280, 720, 8, 25.0, NULL, 1, NULL, 0);
             INSERT INTO Chapters VALUES ('{m}', 0, 0, 'Opening'), ('{m}', 1, 6000000000, 'Nostromo');
             UPDATE UserData SET AudioStreamIndex = 2, SubtitleStreamIndex = 0
               WHERE ItemId = '{m}' AND UserId = '{a}' AND CustomDataKey = 'k1';",
            a = g(alice),
            m = g(movie),
            e = g(episode)
        )
        .as_str(),
    )
    .await
    .unwrap();
    // A test client nobody has used for a year.
    conn.execute(
        format!(
            "INSERT INTO Devices (AccessToken, AppName, DateCreated, DateLastActivity, DeviceId, UserId)
             VALUES ('staletoken', 'Lyrebird dev', '2025-01-01 00:00:00', '2025-06-01 00:00:00',
                     'dev-1', '{}')",
            g(alice)
        )
        .as_str(),
    )
    .await
    .unwrap();
    conn.close().await.unwrap();
    // Webhook plugin settings on both servers: one Discord hook each.
    touch(
        &cfg,
        "plugins/configurations/Jellyfin.Plugin.Webhook.xml",
        "\u{feff}<?xml version=\"1.0\"?>\n<PluginConfiguration>\n  <ServerUrl>https://jf.example</ServerUrl>\n  <DiscordOptions>\n    <DiscordOption>\n      <WebhookName>Movies</WebhookName>\n      <WebhookUri>https://discord.com/api/webhooks/1/a</WebhookUri>\n      <EnableMovies>true</EnableMovies>\n    </DiscordOption>\n  </DiscordOptions>\n</PluginConfiguration>\n"
            .as_bytes(),
    );
    let server_id = JfId::new_random();
    // Jellyfin writes device.txt with a byte-order mark.
    touch(
        &cfg,
        "data/device.txt",
        format!("\u{feff}{}", server_id.to_n()).as_bytes(),
    );
    touch(
        &cfg,
        "config/system.xml",
        b"<?xml version=\"1.0\"?>\n<ServerConfiguration>\n  <ServerName>kenmore &amp; co</ServerName>\n  <PreferredMetadataLanguage>de</PreferredMetadataLanguage>\n</ServerConfiguration>\n",
    );

    // Playback Reporting's own database.
    let mut pr = SqliteConnectOptions::new()
        .filename(cfg.join("data/playback_reporting.db"))
        .create_if_missing(true)
        .connect()
        .await
        .unwrap();
    pr.execute(
        format!(
            "CREATE TABLE PlaybackActivity (DateCreated TEXT, UserId TEXT, ItemId TEXT,
                ItemType TEXT, ItemName TEXT, PlaybackMethod TEXT, ClientName TEXT,
                DeviceName TEXT, PlayDuration INTEGER);
             INSERT INTO PlaybackActivity VALUES ('2026-11-01 21:00:00', '{}', '{}', 'Movie',
                'Alien', 'DirectPlay', 'Jellyfin Web', 'Firefox', 6600)",
            alice.to_n(),
            movie.to_n()
        )
        .as_str(),
    )
    .await
    .unwrap();
    pr.close().await.unwrap();

    // The music server: bob again (merged by name) and carol.
    let mcfg = tmp.path().join("musicconfig");
    std::fs::create_dir_all(mcfg.join("data")).unwrap();
    let bob_music = JfId::new_random();
    let carol = JfId::new_random();
    // Written in WAL mode and copied while still open, so carol and the
    // history exist only in the -wal file, as on a server that hasn't
    // checkpointed. An older fork schema: no MediaSegments, fewer columns.
    let live = tmp.path().join("live");
    std::fs::create_dir_all(&live).unwrap();
    let mut m = SqliteConnectOptions::new()
        .filename(live.join("jellyfin.db"))
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .connect()
        .await
        .unwrap();
    m.execute("PRAGMA wal_autocheckpoint = 0").await.unwrap();
    m.execute(SCHEMA).await.unwrap();
    m.execute(
        "DROP TABLE MediaSegments;
         ALTER TABLE Users DROP COLUMN CastReceiverId;
         ALTER TABLE DisplayPreferences DROP COLUMN TvHome;
         ALTER TABLE UserData DROP COLUMN Likes;",
    )
    .await
    .unwrap();
    m.execute("PRAGMA wal_checkpoint(TRUNCATE)").await.unwrap();
    // Bob's "Road trip" on the music server, shared with carol: the song
    // twice, then a track known only by path.
    m.execute(
        format!(
            "ALTER TABLE BaseItems ADD COLUMN Data TEXT;
             INSERT INTO BaseItems (Id, Type, Name, Data) VALUES ('{}',
               'MediaBrowser.Controller.Playlists.Playlist', 'Road trip',
               '{{\"OwnerUserId\":\"{}\",\"PlaylistMediaType\":\"Audio\",
                 \"Shares\":[{{\"UserId\":\"{}\",\"CanEdit\":true}}],
                 \"LinkedChildren\":[{{\"ItemId\":\"{song}\"}},{{\"ItemId\":\"{song}\"}},
                   {{\"Path\":\"/nowhere/b.flac\"}}]}}')",
            g(playlist),
            g(bob_music),
            g(carol),
            song = g(song),
        )
        .as_str(),
    )
    .await
    .unwrap();
    m.execute(
        format!(
            "INSERT INTO Users (Id, Username, SubtitleMode, SyncPlayAccess)
               VALUES ('{}', 'Bob', 0, 0), ('{}', 'carol', 0, 0);
             INSERT INTO UserData (ItemId, UserId, CustomDataKey, IsFavorite, PlayCount, Played,
               PlaybackPositionTicks) VALUES ('{}', '{}', 'k', 1, 12, 1, 0);
             INSERT INTO UserData (ItemId, UserId, CustomDataKey, LastPlayedDate,
               PlaybackPositionTicks, SubtitleStreamIndex, Played, PlayCount, IsFavorite)
               VALUES ('{}', '{}', 'k', '2026-01-01 00:00:00', 0, 3, 0, 0, 0)",
            g(bob_music),
            g(carol),
            g(song),
            g(bob_music),
            g(movie),
            g(bob_music)
        )
        .as_str(),
    )
    .await
    .unwrap();
    for f in ["jellyfin.db", "jellyfin.db-wal", "jellyfin.db-shm"] {
        if live.join(f).exists() {
            std::fs::copy(live.join(f), mcfg.join("data").join(f)).unwrap();
        }
    }
    assert!(
        std::fs::metadata(mcfg.join("data/jellyfin.db-wal"))
            .unwrap()
            .len()
            > 0
    );
    m.close().await.unwrap();

    touch(
        &mcfg,
        "plugins/configurations/Jellyfin.Plugin.Webhook.xml",
        "\u{feff}<?xml version=\"1.0\"?>\n<PluginConfiguration>\n  <ServerUrl>https://jf.example</ServerUrl>\n  <DiscordOptions>\n    <DiscordOption>\n      <WebhookName>Music</WebhookName>\n      <WebhookUri>https://discord.com/api/webhooks/2/b</WebhookUri>\n      <EnableMovies>true</EnableMovies>\n    </DiscordOption>\n  </DiscordOptions>\n</PluginConfiguration>\n"
            .as_bytes(),
    );
    let db = Db::open_in_memory().await.unwrap();
    let refresher = Refresher::new(db.clone(), Prober::new("ffprobe", 1));
    let image_dir = tmp.path().join("images");

    // A wrong path for the second server fails before anything is written,
    // so the import can be retried.
    let bad = import(
        &db,
        &refresher,
        &[
            Source {
                config_dir: cfg.clone(),
                config_prefix: "/config".into(),
                label: "video".into(),
                path_map: Vec::new(),
            },
            Source {
                config_dir: tmp.path().join("nowhere"),
                config_prefix: "/config".into(),
                label: "music".into(),
                path_map: Vec::new(),
            },
        ],
        &Options {
            scan: true,
            image_dir: image_dir.clone(),
            trickplay_dir: Some(tmp.path().join("trickplay")),
            timezone: None,
            session_max_age_days: Some(90),
        },
    )
    .await;
    assert!(bad.is_err());
    assert_eq!(db.user_count().await.unwrap(), 0);

    // A prescan creates and scans the libraries ahead of time; the import
    // then rescans them (picking up what changed) instead of creating them.
    let sources_for_prescan = [
        Source {
            config_dir: cfg.clone(),
            config_prefix: "/config".into(),
            label: "video".into(),
            path_map: Vec::new(),
        },
        Source {
            config_dir: mcfg.clone(),
            config_prefix: "/config".into(),
            label: "music".into(),
            path_map: Vec::new(),
        },
    ];
    let pre = jf_import::prescan(&db, &refresher, &sources_for_prescan)
        .await
        .unwrap();
    assert_eq!(pre[0], ("video".to_owned(), 2));
    assert!(db.item(movie).await.unwrap().is_some(), "scanned ahead");
    assert_eq!(db.user_count().await.unwrap(), 0);
    // Folders changed since the prescan: the import uses the current ones.
    let lib = db.library(movies_lib).await.unwrap().unwrap();
    db.update_library_paths(movies_lib, &["/nowhere".to_owned()])
        .await
        .unwrap();
    // Added after the prescan: the import's rescan finds it.
    touch(&media, "movies/Late (2026)/Late (2026).mkv", b"x");
    let late = JfId::for_item(
        ItemKind::Movie.type_full_name(),
        media
            .join("movies/Late (2026)/Late (2026).mkv")
            .to_str()
            .unwrap(),
        false,
    );
    let reports = import(
        &db,
        &refresher,
        &[
            Source {
                config_dir: cfg.clone(),
                config_prefix: "/config".into(),
                label: "video".into(),
                path_map: Vec::new(),
            },
            Source {
                config_dir: mcfg.clone(),
                config_prefix: "/config".into(),
                label: "music".into(),
                path_map: Vec::new(),
            },
        ],
        &Options {
            scan: true,
            image_dir: image_dir.clone(),
            trickplay_dir: Some(tmp.path().join("trickplay")),
            timezone: Some(chrono_tz::America::Los_Angeles),
            session_max_age_days: Some(90),
        },
    )
    .await
    .unwrap();
    let video = &reports[0].1;
    assert_eq!(video.users, 2);
    assert_eq!(video.user_images, 1, "alice's profile picture");
    let pic = db
        .user_by_id(alice)
        .await
        .unwrap()
        .unwrap()
        .image_path
        .unwrap();
    assert!(pic.starts_with(image_dir.to_str().unwrap()), "{pic}");
    assert_eq!(std::fs::read(&pic).unwrap(), b"png");
    assert_eq!(
        (video.sessions, video.api_keys, video.libraries),
        (1, 1, 0),
        "libraries came from the prescan"
    );
    assert_eq!(video.activity_log, 2);
    let (log, _) = db.activity(&jf_db::ActivityQuery::default()).await.unwrap();
    assert_eq!(log[0].severity, "Error");
    assert_eq!(log[0].user_id, None);
    assert_eq!(log[1].user_id, Some(alice));
    assert_eq!(
        log[1].short_overview.as_deref(),
        Some("IP address: 10.0.0.2")
    );
    assert_eq!(db.libraries().await.unwrap().len(), 2);
    assert_eq!(
        db.library(movies_lib).await.unwrap().unwrap().options,
        serde_json::json!({ "EnableLUFSScan": false }),
        "library settings come across"
    );
    assert!(
        db.item(late).await.unwrap().is_some(),
        "rescanned at import"
    );
    assert_eq!(
        db.library(movies_lib).await.unwrap().unwrap().paths,
        lib.paths,
        "library folders follow the source"
    );
    assert_eq!(video.images, 1);
    assert_eq!(video.library_images, 1, "the Movies tile picture");
    let tile = db.item_images(movies_lib).await.unwrap();
    assert_eq!(
        (
            tile[0].image_type.as_str(),
            tile[0].width,
            tile[0].source.as_str()
        ),
        ("Primary", Some(960), "imported")
    );
    assert!(std::path::Path::new(&tile[0].path).is_file());
    assert_eq!(
        video.sessions_stale, 1,
        "the unused dev client stays behind"
    );
    assert!(db.touch_session("staletoken").await.unwrap().is_none());
    assert_eq!(
        (video.media_info, video.media_info_stale),
        (1, 1),
        "the changed episode is left for the prober"
    );
    let m = db.item(movie).await.unwrap().unwrap();
    let info: jf_core::media::MediaInfo =
        serde_json::from_value(m.media_info.clone().unwrap()).unwrap();
    assert_eq!(info.streams.len(), 2, "the sidecar subtitle isn't stored");
    assert_eq!(info.streams[0].video_range_type.as_deref(), Some("HDR10"));
    assert_eq!(info.streams[1].channels, Some(6));
    // Jellyfin numbered the sidecar subtitle 0 and the file's streams from 1.
    assert_eq!(
        (info.streams[0].index, info.streams[1].index),
        (0, 1),
        "the file's streams keep ffmpeg's numbering"
    );
    assert_eq!(info.chapters[1].name.as_deref(), Some("Nostromo"));
    assert_eq!(m.container.as_deref(), Some("mkv"));
    let movies_needing_probe = db.items_needing_probe(movies_lib).await.unwrap();
    assert!(
        movies_needing_probe.iter().all(|t| t.id != movie.to_n()),
        "imported stream info isn't probed again"
    );
    let shows_needing_probe = db.items_needing_probe(shows_lib).await.unwrap();
    assert!(shows_needing_probe.iter().any(|t| t.id == episode.to_n()));
    assert_eq!(video.segments, 1);
    assert_eq!((video.trickplay, video.trickplay_missing), (1, 1));
    assert!(db.trickplay_info(movie, 640).await.unwrap().is_none());
    let tiles = jf_trickplay::set_dir(&tmp.path().join("trickplay"), movie, 320, 10, 10);
    assert_eq!(std::fs::read(tiles.join("1.jpg")).unwrap(), b"tile1");
    let tp = db.trickplay_info(movie, 320).await.unwrap().unwrap();
    assert_eq!(
        (tp.height, tp.thumbnail_count, tp.bandwidth),
        (134, 150, 4100)
    );
    assert_eq!(video.play_events, 1);
    assert_eq!(
        video.user_data_unattached, 1,
        "the deleted item's history is kept"
    );
    assert_eq!((video.user_data_recovered, video.user_data_dropped), (2, 1));
    assert_eq!((video.playlists, video.playlist_items), (1, 1));
    assert_eq!(video.playlist_entries_read, 1);
    let d = db.user_data(bob, &[episode]).await.unwrap();
    assert!(
        d[&episode].played && d[&episode].play_count == 3,
        "episode found by series TVDB id + S01E01"
    );
    assert_eq!((video.collections, video.collection_items), (1, 2));
    let members = db.collection_members(boxset).await.unwrap();
    assert_eq!(members, [movie, gone], "found by path; missing member kept");
    let c = db.item(boxset).await.unwrap().unwrap();
    assert_eq!(c.overview.as_deref(), Some("All the Alien films."));
    let hooks = db.config_document("webhook").await.unwrap().unwrap();
    let hooks: jf_webhook::WebhookConfig = serde_json::from_value(hooks).unwrap();
    assert_eq!(hooks.server_url, "https://jf.example");
    assert_eq!(
        hooks.discord_options.len(),
        2,
        "both servers' Discord hooks carried over"
    );
    assert_eq!(video.name_images, 1);
    let photo = db
        .name_images(jf_db::name_id(ItemKind::Person, "Sigourney Weaver"))
        .await
        .unwrap();
    assert_eq!(photo.len(), 1, "cast photo kept by the person's id");
    assert!(
        photo[0].path.starts_with(image_dir.to_str().unwrap()),
        "copied out of the old config folder"
    );
    let settings = db.server_settings("x").await.unwrap();
    assert_eq!(settings.server_id, server_id, "clients see the same server");
    assert_eq!(settings.server_name, "kenmore & co");
    assert_eq!(settings.preferred_metadata_language, "de");
    assert!(
        settings.startup_wizard_completed,
        "no setup wizard after import"
    );
    let music = &reports[1].1;
    assert_eq!((music.users, music.users_merged), (1, 1));
    assert_eq!(
        (
            music.playlists,
            music.playlists_merged,
            music.playlist_items
        ),
        (0, 1, 3),
        "same-named playlist merged into the video server's"
    );
    assert_eq!(
        (
            music.playlist_entries_read,
            music.playlist_entries_already,
            music.entries_unresolved
        ),
        (3, 0, 0)
    );
    let entries = db.playlist_entries(playlist).await.unwrap();
    assert_eq!(entries[0], (movie, movie), "from playlist.xml, by path");
    assert_eq!(entries[1], (song, song), "first entry id is the item id");
    assert_eq!(entries[2].1, song);
    assert_ne!(entries[2].0, song, "a repeat gets its own entry id");
    assert_eq!(
        entries[3].1,
        JfId::for_item(ItemKind::Audio.type_full_name(), "/nowhere/b.flac", false),
        "an unscanned path gets the id a track there will have"
    );
    let (owner, _) = db.playlist_access(playlist).await.unwrap();
    assert_eq!(owner, Some(alice), "owner from playlist.xml");
    let info = db.playlist_info(playlist).await.unwrap().unwrap();
    assert!(info.can_edit(bob), "the music server's owner keeps editing");
    assert!(info.can_edit(carol), "and its shares are kept");

    // Users keep ids, policies and settings; the old password works.
    let a = db.user_by_id(alice).await.unwrap().unwrap();
    assert_eq!(a.policy["IsAdministrator"], true);
    assert_eq!(a.configuration["SubtitleMode"], "Smart");
    assert_eq!(
        a.configuration["OrderedViews"],
        serde_json::json!([shows_lib.to_n(), movies_lib.to_n()])
    );
    assert!(
        a.password_hash
            .as_deref()
            .unwrap()
            .starts_with("$PBKDF2-SHA512$")
    );
    let b = db.user_by_id(bob).await.unwrap().unwrap();
    assert_eq!(b.policy["EnableAllFolders"], false);
    assert_eq!(
        b.policy["EnabledFolders"],
        serde_json::json!([movies_lib.to_n(), jf_db::collections_folder_id().to_n()]),
        "the old boxsets library becomes our collections folder"
    );
    assert!(db.user_by_id(carol).await.unwrap().is_some());

    // The TV stays logged in; the Seerr key still works.
    let s = db.touch_session("oldtoken").await.unwrap().unwrap();
    assert_eq!((s.user_id, s.device_name.as_str()), (alice, "Living room"));
    assert!(db.is_api_key("seerrkey").await.unwrap());

    // Libraries keep their ids; the movie kept its metadata and lock.
    let libs = db.libraries().await.unwrap();
    assert!(
        libs.iter()
            .any(|l| l.id == movies_lib && l.collection_type.as_deref() == Some("movies"))
    );
    let m = db.item(movie).await.unwrap().unwrap();
    assert_eq!(
        m.overview.as_deref(),
        Some("In space, no one can hear you scream.")
    );
    assert_eq!(m.official_rating.as_deref(), Some("R"));
    // Imported metadata is never replaced by automatic internet lookups.
    assert_eq!(
        db.remote_status(movie).await.unwrap().as_deref(),
        Some("imported")
    );
    assert_eq!(
        m.metadata["Genres"],
        serde_json::json!(["Horror", "Science Fiction"])
    );
    assert_eq!(m.metadata["ProviderIds"]["Tmdb"], "348");
    assert_eq!(m.metadata["People"][0]["Role"], "Ripley");
    assert_eq!(m.created_at.date_naive().to_string(), "2019-03-04");
    let imgs = db.item_images(movie).await.unwrap();
    assert_eq!(imgs.len(), 1);
    assert!(
        imgs[0].path.starts_with(image_dir.to_str().unwrap()),
        "copied out of the old config"
    );
    assert_eq!(
        (imgs[0].width, imgs[0].source.as_str()),
        (Some(1000), "imported")
    );

    // History: merged rows, per user; unattached history kept.
    let d = db.user_data(alice, &[movie, gone]).await.unwrap();
    assert!(d[&movie].played && d[&movie].is_favorite && d[&movie].play_count == 2);
    assert!(d[&gone].played);
    // Remembered tracks follow the renumbering: the audio was Jellyfin's 2,
    // the sidecar subtitle its 0.
    assert_eq!(
        (
            d[&movie].audio_stream_index,
            d[&movie].subtitle_stream_index
        ),
        (Some(1), Some(2))
    );
    let d = db.user_data(bob, &[movie, song]).await.unwrap();
    // The music server's older row for the movie doesn't erase the newer
    // resume point, but fills in the subtitle choice the video server lacked.
    assert_eq!(d[&movie].playback_position_ticks, 9_000_000_000);
    assert_eq!(d[&movie].subtitle_stream_index, Some(3));
    assert_eq!(
        d[&movie].last_played_at.unwrap().to_rfc3339(),
        "2026-11-02T21:00:00+00:00"
    );
    assert!(
        d[&movie].is_favorite,
        "detached row found its movie by IMDb id"
    );
    assert!(
        d[&song].is_favorite && d[&song].play_count == 12,
        "music history joins bob"
    );
    assert_eq!(db.play_event_count(alice).await.unwrap(), 1);

    // Home screen layout.
    let p = db
        .display_preferences(alice, "usersettings", "emby")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(p["CustomPrefs"]["homesection0"], "resume");
    assert_eq!(p["CustomPrefs"]["homesection1"], "nextup");
    assert_eq!(p["CustomPrefs"]["skipForwardLength"], "30000");

    let segs = db.media_segments(movie).await.unwrap();
    assert_eq!(segs[0].1, "Intro");

    // The scan found the show too.
    let (eps, _) = db
        .query_items(&ItemQuery {
            recursive: true,
            include_kinds: vec![ItemKind::Episode],
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(eps.len(), 1);

    // Importing twice is refused.
    assert!(
        import(&db, &refresher, &[], &Options::default())
            .await
            .is_err()
    );
}
