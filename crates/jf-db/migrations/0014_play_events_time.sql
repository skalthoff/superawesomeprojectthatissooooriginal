-- Playback Reporting's reports read every user's plays in a time range.
CREATE INDEX IF NOT EXISTS play_events_time ON play_events(occurred_at);
