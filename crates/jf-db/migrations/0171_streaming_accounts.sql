-- Spotify and Tidal accounts linked by Jellyfin users, one per service.
-- Tokens are what the service issued; they never leave the server.
CREATE TABLE streaming_accounts (
    user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider      TEXT NOT NULL,
    external_id   TEXT,
    display_name  TEXT,
    access_token  TEXT NOT NULL,
    refresh_token TEXT,
    expires_at    TEXT NOT NULL,
    scopes        TEXT NOT NULL DEFAULT '',
    linked_at     TEXT NOT NULL,
    updated_at    TEXT NOT NULL,
    PRIMARY KEY (user_id, provider)
);

-- Sign-ins in progress: the OAuth state handed to the service, who asked,
-- the PKCE verifier and the exact redirect URL used.
CREATE TABLE streaming_link_requests (
    state        TEXT PRIMARY KEY NOT NULL,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider     TEXT NOT NULL,
    verifier     TEXT NOT NULL,
    redirect_uri TEXT NOT NULL,
    created_at   TEXT NOT NULL
);
