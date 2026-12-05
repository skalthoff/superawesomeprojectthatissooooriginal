use std::sync::Arc;
use std::time::Instant;

use jf_core::config::Config;
use jf_db::{Db, ServerSettings};
use jf_media::Prober;
use jf_service::{MusicOptions, Recommender, Refresher};
use tokio::sync::RwLock;

/// Shared state for request handlers. Cheap to clone.
#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub config: Arc<Config>,
    /// Cached copy of the runtime settings; written through to the database.
    pub settings: Arc<RwLock<ServerSettings>>,
    pub started: Instant,
    /// Library scans and metadata refreshes.
    pub refresher: Refresher,
    /// Subtitle tracks read from files and extracted from media.
    pub subtitles: jf_subtitles::extract::Extractor,
    /// OpenSubtitles.com search and download (off without an API key).
    pub opensubtitles: jf_subtitles::opensubtitles::OpenSubtitles,
    /// What each device is playing now.
    pub sessions: crate::live::LiveSessions,
    /// The recommendation model, rebuilt as plays come in.
    pub recommender: Recommender,
    /// Open `/socket` connections.
    pub hub: crate::hub::Hub,
    /// When people/genre/studio names were last re-read (epoch seconds).
    pub names_synced: Arc<std::sync::atomic::AtomicI64>,
    /// Video transcoding: encodes, the segment cache, the GPU.
    pub transcoder: jf_transcode::Transcoder,
    /// Small copies for phone downloads.
    pub downloads: crate::downloads::Downloads,
    /// Internet lyrics, unless turned off.
    pub lrclib: Option<jf_music::lrclib::LrcLib>,
    /// The local LRCLIB database dump, looked in before the website.
    pub lyrics_dump: crate::lyrics_dump::LyricsDump,
    /// Quick Connect codes waiting to be approved.
    pub quick_connect: crate::routes::quickconnect::Requests,
    /// Notifications to Discord, Slack and other webhooks.
    pub webhooks: jf_webhook::Webhooks,
    /// Seek-bar thumbnails: made in the background, served from disk.
    pub trickplay: jf_trickplay::Worker,
    /// Database backups.
    pub backups: crate::backup::Backups,
    /// Restart and shutdown (from the dashboard, or for a restore).
    pub lifecycle: crate::lifecycle::Lifecycle,
    /// Scheduled tasks: triggers, runs, last results.
    pub tasks: crate::tasks::Tasks,
    /// What the server is doing, for background work to wait its turn.
    pub background: jf_core::background::Monitor,
    /// Intro and credits detection's turn (the after-scan detector and the
    /// Media Segment Scan task share it).
    pub segments_turn: jf_core::background::Turn,
    /// Pinged when an activity log entry is added.
    pub activity_feed: tokio::sync::broadcast::Sender<()>,
    /// Spotify and Tidal: linked accounts and API access.
    pub streaming: jf_streaming::Streaming,
}

impl AppState {
    /// Load runtime settings and build the state.
    pub async fn new(db: Db, config: Config) -> Result<Self, jf_db::DbError> {
        let default_name = hostname();
        let settings = db.server_settings(&default_name).await?;
        let prober = Prober::new(&config.ffprobe, config.probe_concurrency);
        let providers = jf_providers::Providers::from_config(&config).unwrap_or_else(|e| {
            tracing::error!(error = %e, "internet metadata disabled");
            None
        });
        if let Some(p) = &providers
            && p.tmdb.is_none()
        {
            tracing::warn!(
                "no TMDB credentials set ([metadata] tmdb_read_token / tmdb_api_key, or \
                 JELLYFIN_RS_TMDB_READ_TOKEN / JELLYFIN_RS_TMDB_API_KEY); \
                     new movies and series get no internet metadata"
            );
        }
        let refresher = Refresher::new(db.clone(), prober)
            .with_providers(providers)
            .with_music(MusicOptions {
                art_dir: config.data_dir.join("metadata").join("music-art"),
                concurrency: config.music_scan_concurrency,
            });
        let hub = crate::hub::Hub::default();
        hub.follow_refreshes(&refresher);
        // Keep the name table current so new people resolve at once.
        let mut events = refresher.subscribe();
        let names_db = db.clone();
        tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match events.recv().await {
                    Ok(jf_service::RefreshEvent::Finished { .. }) | Err(RecvError::Lagged(_)) => {
                        if let Err(e) = names_db.sync_names().await {
                            tracing::warn!(error = %e, "recording names");
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        });
        let hw = jf_transcode::detect(&config.ffmpeg, &config.transcoding).await;
        for note in &hw.notes {
            tracing::info!(target: "transcode", "{note}");
        }
        let background = jf_core::background::Monitor::default();
        let trickplay = jf_trickplay::Worker::new(
            db.clone(),
            jf_trickplay::Generator::new(
                config.ffmpeg.clone(),
                config.trickplay_dir(),
                config.trickplay.clone(),
                &hw,
            ),
            config.trickplay.enabled,
        )
        .with_turn(background.turn(crate::tasks::GPU_DISK));
        let transcoder = jf_transcode::Transcoder::new(
            config.ffmpeg.clone(),
            config.cache_dir.join("transcode"),
            hw,
            config.transcoding.clone(),
        );
        let downloads = crate::downloads::Downloads::new(
            config.downloads.clone(),
            config.cache_dir.join("download-copies"),
            transcoder.clone(),
        );
        let lrclib = (!config.lrclib_url.is_empty())
            .then(|| jf_music::lrclib::LrcLib::new(&config.lrclib_url))
            .and_then(|r| {
                r.map_err(|e| tracing::warn!(error = %e, "LRCLIB client"))
                    .ok()
            });
        let lyrics_dump = crate::lyrics_dump::LyricsDump::open(&config).await;
        let webhooks = jf_webhook::Webhooks::new(load_webhooks(&db).await);
        let streaming = jf_streaming::Streaming::new(db.clone(), &config.streaming)
            .with_musicbrainz(config.metadata.musicbrainz.then(|| {
                config
                    .metadata
                    .musicbrainz_url
                    .clone()
                    .unwrap_or_else(|| "https://musicbrainz.org/ws/2".to_owned())
            }));
        let state = Self {
            trickplay,
            backups: crate::backup::Backups::new(&config),
            lifecycle: crate::lifecycle::Lifecycle::default(),
            tasks: crate::tasks::Tasks::load_tasks(&db).await,
            segments_turn: background.turn(crate::tasks::CPU_DISK),
            background,
            activity_feed: tokio::sync::broadcast::channel(16).0,
            webhooks,
            streaming,
            lrclib,
            lyrics_dump,
            quick_connect: crate::routes::quickconnect::Requests::default(),
            transcoder,
            downloads,
            refresher,
            recommender: Recommender::new(db.clone()),
            hub,
            names_synced: Arc::default(),
            sessions: crate::live::LiveSessions::default(),
            subtitles: jf_subtitles::extract::Extractor::new(&config.ffmpeg, &config.cache_dir),
            opensubtitles: jf_subtitles::opensubtitles::OpenSubtitles::new(
                config.opensubtitles.api_key.as_ref().map(|k| {
                    jf_subtitles::opensubtitles::Credentials {
                        api_key: k.expose().to_owned(),
                        username: config.opensubtitles.username.clone(),
                        password: config
                            .opensubtitles
                            .password
                            .as_ref()
                            .map(|p| p.expose().to_owned()),
                    }
                }),
            ),
            db,
            config: Arc::new(config),
            settings: Arc::new(RwLock::new(settings)),
            started: Instant::now(),
        };
        state.announce_added_items();
        state.follow_library_images();
        state.downloads.start();
        state.close_stale_playbacks();
        crate::background::spawn_monitor(&state);
        Ok(state)
    }

    /// Every minute, close playbacks whose player stopped reporting ten
    /// minutes ago.
    fn close_stale_playbacks(&self) {
        let state = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                tick.tick().await;
                crate::routes::playstate::close_stale_playbacks(
                    &state,
                    chrono::Duration::minutes(10),
                )
                .await;
            }
        });
    }

    /// Give library tiles a picture: at startup, and after each refresh
    /// (a new library's first scan brings the art to make one from).
    fn follow_library_images(&self) {
        let mut events = self.refresher.subscribe();
        let state = self.clone();
        tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            crate::library_images::fill_missing(&state).await;
            loop {
                match events.recv().await {
                    Ok(jf_service::RefreshEvent::Finished { .. }) | Err(RecvError::Lagged(_)) => {
                        crate::library_images::fill_missing(&state).await;
                    }
                    Ok(_) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }

    /// Send "item added" webhooks when a refresh finishes, so the items
    /// have their metadata.
    fn announce_added_items(&self) {
        let mut events = self.refresher.subscribe();
        let state = self.clone();
        tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match events.recv().await {
                    Ok(jf_service::RefreshEvent::Finished { added, .. }) => {
                        crate::events::items_added(&state, &added).await;
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }

    pub async fn settings(&self) -> ServerSettings {
        self.settings.read().await.clone()
    }

    /// Apply `f` to the settings and persist the result.
    pub async fn update_settings(
        &self,
        f: impl FnOnce(&mut ServerSettings),
    ) -> Result<(), jf_db::DbError> {
        let mut guard = self.settings.write().await;
        let mut next = guard.clone();
        f(&mut next);
        self.db.save_server_settings(&next).await?;
        *guard = next;
        Ok(())
    }
}

fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Jellyfin".to_owned())
}

/// The stored webhook settings (`/System/Configuration/webhook`).
pub(crate) async fn load_webhooks(db: &Db) -> jf_webhook::WebhookConfig {
    match db.config_document(crate::routes::WEBHOOK_CONFIG).await {
        Ok(Some(v)) => serde_json::from_value(v).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "webhook settings unreadable; none sent");
            jf_webhook::WebhookConfig::default()
        }),
        Ok(None) => jf_webhook::WebhookConfig::default(),
        Err(e) => {
            tracing::warn!(error = %e, "webhook settings");
            jf_webhook::WebhookConfig::default()
        }
    }
}
