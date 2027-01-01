-- A Copyright Declaration now carries the Post's publication year. Existing cache
-- bodies carry its creation year and must not be served after upgrade.
DELETE FROM feed_cache;
