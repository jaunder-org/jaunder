-- Feed regeneration and publication run as jobs. A feed whose feed_events work
-- is unfinished or dead-lettered may have a stale cache, and its dead letter
-- cannot be redriven once the table is gone, so that cache is deleted and the
-- feed renders again on its next read, without a ping. The rows are not
-- converted into jobs; dropping the table drops its indexes with it.
DELETE FROM feed_cache
WHERE feed_url IN (
    SELECT feed_url FROM feed_events WHERE status IN ('pending', 'claimed', 'failed')
);

DROP TABLE feed_events;
