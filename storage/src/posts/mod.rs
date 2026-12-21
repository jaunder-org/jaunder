//! Content storage for posts, revisions, and tagging.

pub(crate) mod bulk;
pub(crate) mod cursors;
pub(crate) mod errors;
pub(crate) mod lifecycle;
pub(crate) mod management;
pub(crate) mod media;
pub(crate) mod models;
pub(crate) mod public_presentation;
pub(crate) mod refresh;
pub(crate) mod search;
pub(crate) mod store;
pub(crate) mod syndication;
pub(crate) mod tags;
pub(crate) mod update;
pub(crate) mod update_decision;
pub(crate) mod visibility;

pub use bulk::BulkPostMutationEvidence;
pub use cursors::{
    CollectionCursor, DraftPostCursor, PostCursor, PostRevisionCursor, PublishedPageRequest,
    ScheduledPostCursor, keyset_cursor, scheduled_keyset_cursor, timeline_keyset_cursor,
    to_post_cursor, to_scheduled_post_cursor, wire_cursor, wire_scheduled_cursor,
};
pub use errors::{CreatePostError, ListByTagError, TaggingError, UpdatePostError};
pub use management::{
    BulkPostMutationError, BulkPostMutationResult, BulkPostOperation, BulkSelectionTarget,
    ManagedPostRecord, ManagementSelectionSnapshot, PostManagementAudienceFilter,
    PostManagementPage, PostManagementRequest, PostManagementStateFilter, PostSelectionIntent,
    ResolvePostSelectionError,
};
pub use media::{
    MAX_MEDIA_REFERENCE_SNAPSHOT, MediaReferenceEvidence, MediaReferenceSnapshot,
    PersistedMediaReference, PersistedMediaSubject, ProvenForeignReference,
};
pub use models::PermalinkDate;
pub use models::{
    ConflictingContentEtag, CreatePostInput, CreatedPost, CurrentPostRevisionSummary,
    InvalidPostFormat, PostBookkeepingExpectation, PostFormat, PostLifecycle, PostMutation,
    PostRecord, PostRevisionDetail, PostRevisionMetadata, PostRevisionPage, PostRevisionRecord,
    PostRevisionTag, PostUpdateMutation, PublishUpdate, RenderedHtml, UpdatePostInput,
};
pub use public_presentation::PublicPresentationPostRecord;
pub use refresh::PostProjectionRefreshError;
pub use search::PostMutationVersion;
#[cfg(any(test, feature = "test-utils"))]
pub use store::MockPostStorage;
pub use store::{
    PostDialect, PostPermalinkAliasMatch, PostStorage, PostStore, fetch_post_record,
    list_by_tag_rows,
};
pub use syndication::{FeedAffectingPostTags, GoLivePost, SyndicationPostRecord};
pub use tags::{PostTag, TagRecord};
