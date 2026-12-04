-- Videos that failed before the stream-mapping and keyframe fixes get
-- one more try; failures after this are remembered as before.
DELETE FROM trickplay_status WHERE error IS NOT NULL;
