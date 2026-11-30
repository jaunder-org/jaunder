//! Fixtures shared by the feed worker's, session's and status writer's tests.

use std::sync::Arc;

use common::{feed::FeedFormat, test_support::parse_etag, time::UtcInstant};
use host::feed::{FeedPath, SyndicationFeedRepresentation};
use storage::FeedCacheRow;

#[derive(Clone)]
struct SharedWriter(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for SharedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("trace lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'writer> tracing_subscriber::fmt::MakeWriter<'writer> for SharedWriter {
    type Writer = Self;

    fn make_writer(&'writer self) -> Self::Writer {
        self.clone()
    }
}

pub(super) fn trace_capture() -> (
    tracing::subscriber::DefaultGuard,
    Arc<std::sync::Mutex<Vec<u8>>>,
) {
    let output = Arc::new(std::sync::Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_ansi(false)
        .with_writer(SharedWriter(output.clone()))
        .finish();
    (tracing::subscriber::set_default(subscriber), output)
}

pub(super) fn trace_text(output: &Arc<std::sync::Mutex<Vec<u8>>>) -> String {
    std::io::Write::flush(&mut SharedWriter(output.clone())).expect("flush trace");
    String::from_utf8(output.lock().expect("trace lock").clone()).expect("utf8 trace")
}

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
