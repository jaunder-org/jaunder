use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use common::{
    feed::{FeedFormat, FeedSurface},
    tagged_url::{self, BaseUrl, CanonicalUrl, FeedUrl, Permalink},
    time::UtcInstant,
    visibility::ViewerIdentity,
};
use host::etag;
use host::feed::{
    self, FeedDescription, FeedItem, FeedMetadata, FeedPath, FeedTitle, HybridWindow,
};
use storage::{
    CacheCommitOutcome, FeedCacheRow, PostStorage, PublisherSnapshot, SyndicationPostRecord,
};
use thiserror::Error;

use crate::publisher::{PublisherFinalizationGuard, PublisherService};

#[derive(Debug, Error)]
pub enum RegenerateError {
    #[error("unparseable feed_url: {0}")]
    BadUrl(String),
    #[error("site.base_url must be configured to regenerate feeds")]
    BaseUrlRequired,
    #[error("storage error: {0}")]
    Storage(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("publisher operation failed: {0}")]
    Publisher(#[source] anyhow::Error),
}

/// Renders a feed from one coherent publisher snapshot.
///
/// # Errors
///
/// Returns a rendering or post-storage error. Callers own generation-fenced
/// cache finalization; this function never writes the cache.
pub async fn render(
    snapshot: &PublisherSnapshot,
    posts: &dyn PostStorage,
    feed_path: FeedPath,
) -> Result<FeedCacheRow, RegenerateError> {
    // `FeedPath` construction and parsing are deliberately separate contracts.
    // Treat future grammar drift as a rendering error rather than a process panic.
    let (surface, format) = feed_path
        .parts()
        .ok_or_else(|| RegenerateError::BadUrl(feed_path.to_string()))?; // cov:ignore: FeedPath construction/parse grammar drift cannot be synthesized through its validating public constructors.

    let window = HybridWindow {
        min_items: snapshot.feeds.min_items,
        min_days: snapshot.feeds.min_days,
    };
    let generated_at = UtcInstant::now();
    let representation_modified_at = UtcInstant::try_from(
        jiff::Timestamp::from_second(generated_at.value().as_second())
            .map_err(|error| RegenerateError::Publisher(error.into()))?,
    )
    .map_err(|error| RegenerateError::Publisher(error.into()))?;
    let published = posts
        .list_published_in_window(&surface, &window, generated_at, &ViewerIdentity::Anonymous)
        .await
        .map_err(storage_err)?;

    let base = snapshot
        .identity
        .base_url
        .as_ref()
        .ok_or(RegenerateError::BaseUrlRequired)?;
    let items = build_feed_items(base, &published);
    let self_url: FeedUrl = tagged_url::compose(base, &feed_path);
    let canonical_path = match &surface {
        FeedSurface::Site => "/".to_owned(),
        FeedSurface::SiteTag { tag } => format!("/tags/{}/", urlencoding::encode(tag.as_ref())),
        FeedSurface::User { username } => format!("/~{username}/"),
        FeedSurface::UserTag { username, tag } => {
            format!("/~{username}/tags/{}/", urlencoding::encode(tag.as_ref()))
        }
    };
    let canonical_url: CanonicalUrl = tagged_url::compose(base, &canonical_path);
    let meta = FeedMetadata {
        title: FeedTitle::for_surface(&snapshot.identity.title, &surface),
        description: FeedDescription::from_site_tagline(
            snapshot.identity.tagline.as_ref(),
            &surface,
        ),
        canonical_url,
        self_url,
        hub_url: snapshot.feeds.websub_hub_url.clone(),
        representation_modified_at,
    };
    let body = match format {
        FeedFormat::Rss => feed::render_rss(&meta, &items),
        FeedFormat::Atom => feed::render_atom(&meta, &items)
            .map_err(|error| RegenerateError::Publisher(error.into()))?,
        FeedFormat::Json => feed::render_json(&meta, &items),
    };
    let fingerprint = etag::feed_semantic_fingerprint(format, &meta, &items);
    let etag = etag::feed_etag(&fingerprint, representation_modified_at);
    FeedCacheRow::new(
        feed_path,
        body,
        etag,
        representation_modified_at,
        generated_at,
        fingerprint,
    )
    .map_err(|error| RegenerateError::BadUrl(error.to_string()))
}

/// Which step of [`regenerate_current`] failed. A commit step's failure is its
/// own.
#[derive(Debug)]
pub enum RegenerationFailed<E> {
    Snapshot(anyhow::Error),
    Render(RegenerateError),
    Gate(anyhow::Error),
    Commit(E),
}

/// A feed that [`regenerate_current`] committed.
#[derive(Debug)]
pub struct Regenerated {
    /// The row that took effect.
    pub row: FeedCacheRow,
    /// How long the render that committed took, without any gate wait or commit.
    pub render_time: Duration,
}

/// Renders the feed at `feed_path` from a publisher snapshot, then has `commit`
/// write it under the gate, fenced by that snapshot's generation.
///
/// The render runs with neither the gate nor a transaction held, and the gate is
/// taken before `commit` opens any transaction (ADR-0173). A publisher that
/// changed since the snapshot leaves the render stale, so it is rendered again
/// from a fresh one. `commit` owns the guard it is given, so none is held across
/// that retry.
///
/// # Errors
///
/// Returns the step that failed.
pub async fn regenerate_current<E, Commit, Committing>(
    publisher: &PublisherService,
    posts: &dyn PostStorage,
    feed_path: &FeedPath,
    mut commit: Commit,
) -> Result<Regenerated, RegenerationFailed<E>>
where
    Commit: FnMut(Arc<PublisherFinalizationGuard>, PublisherSnapshot, FeedCacheRow) -> Committing,
    Committing: Future<Output = Result<CacheCommitOutcome, E>>,
{
    loop {
        let snapshot = publisher
            .snapshot()
            .await
            .map_err(RegenerationFailed::Snapshot)?;
        let started = Instant::now();
        let row = render(&snapshot, posts, feed_path.clone())
            .await
            .map_err(RegenerationFailed::Render)?;
        let render_time = started.elapsed();
        let guard = publisher
            .finalization_guard()
            .await
            .map_err(RegenerationFailed::Gate)?;
        match commit(Arc::new(guard), snapshot, row)
            .await
            .map_err(RegenerationFailed::Commit)?
        {
            CacheCommitOutcome::Committed(row) => return Ok(Regenerated { row, render_time }),
            CacheCommitOutcome::StaleGeneration => {}
        }
    }
}

fn storage_err<E: std::error::Error + Send + Sync + 'static>(e: E) -> RegenerateError {
    RegenerateError::Storage(Box::new(e))
}

/// Builds the feed's items from the records the listing query already returned.
///
/// Tags come from [`PostRecord::tags`], which `list_published_in_window` populates
/// from the same query that loaded the rest of the row, slug-ordered (#772) — so
/// this performs **no** storage access at all. That is why it takes no
/// `PostStorage`, is not `async`, and cannot fail: a per-post tag read cannot be
/// reintroduced here without changing the signature.
fn build_feed_items(base: &BaseUrl, records: &[SyndicationPostRecord]) -> Vec<FeedItem> {
    records
        .iter()
        .map(|p| {
            // list_published_in_window guarantees published_at IS NOT NULL,
            // but we fall back to created_at rather than panic if the
            // invariant is ever violated (matches PostRecord::permalink).
            let published_at = p.published_at.unwrap_or(p.created_at);
            FeedItem {
                id: p.post_id,
                copyright_declaration:
                    common::copyright_declaration::CopyrightDeclaration::for_post(
                        p.created_at,
                        p.author_display_name.as_ref(),
                        &p.author_username,
                        p.content_license,
                    ),
                // Feed readers consume persisted Rendered Title projections only; they
                // never parse authored Markdown, Org, or HTML source.
                rendered_title: p.rendered_title.clone(),
                visible_title: p
                    .rendered_title
                    .as_ref()
                    .map(host::render::rendered_title_visible_text)
                    .filter(|title| !title.is_empty()),
                // Compose the root-relative permalink to an absolute per-item feed URL
                // (atom Entry.id/link, RSS link/guid, JSON item url) — no relative atom:id
                // (#560, D1). `base` is the required site origin.
                // A struct-literal field cannot be ascribed, so the role is spelled as a
                // turbofish on the tag — the alias rule's stated exception.
                permalink: tagged_url::compose::<Permalink>(base, &p.permalink()),
                // Preserve authored summary bytes when present; otherwise the host-owned
                // rendered-body boundary supplies Atom/JSON Feed metadata.
                summary: p
                    .summary
                    .clone()
                    .or_else(|| host::render::summarize_rendered_html(&p.rendered_html)),
                // FeedItem carries the post's RenderedHtml unflattened (#470); the value
                // is already rendered — no from_trusted rebuild, just propagate it.
                content_html: p.rendered_html.clone(),
                published_at,
                updated_at: p.updated_at,
                tags: p.tags.iter().map(|t| t.tag_display.clone()).collect(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Error as SqlxError;

    #[test]
    fn build_feed_items_keeps_present_empty_rendered_title_but_omits_visible_title() {
        use common::{
            ids::{PostId, UserId},
            test_support::{
                parse_post_body, parse_slug, parse_username, parse_utc_instant, rendered_html,
            },
        };
        use storage::{PostFormat, PostRecord, SyndicationPostRecord};

        let at = parse_utc_instant("2026-09-19T12:00:00Z");
        let record = PostRecord {
            timezone: common::time::PublicationTimezone::utc(),
            post_id: PostId::from(1),
            user_id: UserId::from(2),
            author_username: parse_username("alice"),
            author_display_name: None,
            title: Some("content-free source".parse().unwrap()),
            rendered_title: Some(common::render::RenderedPostTitle::empty()),
            slug: parse_slug("empty-rendered-title"),
            body: parse_post_body("body"),
            format: PostFormat::Markdown,
            rendered_html: rendered_html("<p>body</p>"),
            created_at: at,
            updated_at: at,
            published_at: Some(at),
            deleted_at: None,
            summary: None,
            tags: vec![],
        };
        let base: BaseUrl = "https://example.com/".parse().unwrap();
        let items = build_feed_items(
            &base,
            &[SyndicationPostRecord {
                post: record,
                content_license: common::content_license::ContentLicense::default(),
            }],
        );
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].rendered_title,
            Some(common::render::RenderedPostTitle::empty())
        );
        assert_eq!(items[0].visible_title, None);
    }

    #[test]
    fn regenerate_error_storage_preserves_sqlx_source() {
        // §3.1a: storage_err boxes the originating error as a typed source
        // (downcastable for classification) instead of stringifying it.
        let err = storage_err(SqlxError::RowNotFound);
        let source = std::error::Error::source(&err).expect("Storage should expose a source");
        assert!(source.downcast_ref::<SqlxError>().is_some());
    }
}
