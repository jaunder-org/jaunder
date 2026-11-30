//! Fixtures shared by the feed worker's, operations' and status writer's tests.

use common::{feed::FeedFormat, test_support::parse_etag, time::UtcInstant};
use host::feed::{FeedPath, SyndicationFeedRepresentation};
use storage::FeedCacheRow;

pub(super) fn cache_row() -> FeedCacheRow {
    let path: FeedPath = "/feed.rss".parse().expect("valid feed path");

    let (_, format) = path.parts().expect("valid feed path");
    let now = UtcInstant::now();
    FeedCacheRow::new(
        path,
        SyndicationFeedRepresentation::try_from_stored(
            format,
            FeedFormat::Rss.content_type(),
            "<rss/>".to_owned(),
        )
        .expect("valid feed representation"),
        parse_etag("\"sha256-deadbeef\""),
        now,
        now,
        "0000000000000000000000000000000000000000000000000000000000000000"
            .parse()
            .expect("valid fingerprint"),
    )
    .expect("matching feed cache row")
}

pub(super) fn assert_context_once(trace: &str, context: &str) {
    assert_eq!(
        trace
            .matches(format!(r#""error.context":"{context}""#).as_str())
            .count(),
        1,
        "trace: {trace}"
    );
}
