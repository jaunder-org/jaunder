//! The **posts** vertical (ADR-0070, amended #530).
//!
//! This module is **wiring only**: module declarations and re-exports, no items
//! of its own. The single-post lifecycle `#[server]` endpoints and wire types
//! live in [`api`]; host-only marshalling for the `#[server]` bodies lives in
//! the `server` leaf. The cursor-paginated listing surface is its own vertical
//! (`crate::timeline`). Re-exports keep the stable `crate::posts::…` paths
//! external call sites and the server-fn registrar depend on.

mod api;
mod manage;
mod manage_state;

#[cfg(feature = "server")]
mod server;

// The `#[component]` UI and browser-bound code — wasm-only by its `mod`
// declaration (ADR-0070), so the file carries no cfg gates of its own.
#[cfg(target_arch = "wasm32")]
mod component;

#[cfg(target_arch = "wasm32")]
mod editing_timezone;
#[cfg(target_arch = "wasm32")]
pub(crate) use editing_timezone::{EditingTimezoneBanner, EditingTimezoneNotice};

#[cfg(target_arch = "wasm32")]
mod history_component;
#[cfg(target_arch = "wasm32")]
mod manage_component;

// The pure post-render twins (host-compiled leaf, ADR-0070): plain-string HTML
// builders shared by the projector (`crate::app::render`) and the reactive
// `PostDisplay`, reachable crate-wide as `crate::posts::render::…`.
pub(crate) mod render;

// Pure, host-tested parsing/formatting logic (ADR-0070 §6, ADR-0055): the
// router-specific permalink adapter and draft-row display computation, extracted
// out of the wasm-only components so they stay host-compiled and coverage-measured.
mod parse;

// The listing pages' and the editor's host-tested decision folds (#306, ADR-0083):
// seed adoption, the route-param guards, the editor's publish redirect / post-id
// short-circuit, and `PostCard`'s parent-callback plumbing, extracted out of the
// wasm-only components so the branches are assertable and coverage-measured.
mod page_state;

// The new-post composer's shared signal bundle and its dispatch payload, extracted
// so the payload is host-tested and so each composer shape can be its own
// `#[component]` over one prop rather than seven (#301, ADR-0070 §6).
mod compose_state;
mod composer_collapse;
mod composer_disclosure;
mod composer_format;
mod composer_media;
mod composer_presentation;
mod edit_state;

// Re-exported at the public `crate::posts::…` path so the host build keeps the
// wasm-only component's router adapter reachable.
pub use parse::{DraftRowDisplay, draft_row_display, parse_permalink_route};

// Same reason as `parse` above: `page_state`'s only caller is the wasm-only
// `component`, so without these the host build sees every one of them as `dead_code`.
pub use page_state::{
    AuthenticatedHistoryState, DraftListPaint, DraftListState, DraftLoadMoreClaim,
    DraftLoadMorePaint, EditSaveFeedback, HistoryCollectionDisplay, HistoryDisplayRow,
    HistoryListState, InitialAudienceState, ListingRoute, NamedAudienceState,
    ValidatedListingRoute, authenticated_history_state, current_history_rows, edit_save_feedback,
    load_authenticated_history, notify, notify_create_settlement, notify_with_fallback,
    permalink_destination, public_destination, publish_redirect,
    refetch_unpublished_post_if_needed, revision_collection_displays, revision_history_rows,
    settle_listing_mutation, settle_unpublish_mutation, with_post_id,
};

// Same reason again: the composer and editor state seams are consumed by the
// wasm-only component.
pub use compose_state::{
    ComposeState, CreationComposerSnapshot, PublicationIntent, publication_from_local, submit_gate,
};
pub use composer_collapse::{
    HomeComposerScrollDecision, HomeComposerToggleAction, HomeComposerTogglePresentation,
    home_composer_armed_after_expansion, home_composer_scroll_decision,
    home_composer_toggle_presentation,
};
pub use composer_disclosure::{
    ComposerControl, ComposerDisclosureState, audience_disclosure_value, publish_disclosure_value,
    record_media_upload, slug_disclosure_value,
};
pub use composer_format::{
    InitialFormatState, format_control_value, initial_format_ready, settle_default_format,
};
pub use composer_media::{ComposerMedia, ComposerMediaState};
pub use composer_presentation::{
    CreationComposerPresentation, creation_composer_presentation, creation_success_message,
    draft_primary_action_label,
};
pub use edit_state::{
    EditLifecycleState, EditPublicationState, InvalidSchedule, LoadedPublication,
    PublicationTimeEditState, edit_delete_destination, edit_submit_gate, loaded_publication,
    scheduled_publication_at,
};

// The typed edit-route constructor is pure and host-tested in `render`, but
// public here so server and wasm consumers share one stable vertical seam.
pub use render::edit_post_url;

// The API surface — re-exported so external call sites and the server-fn
// registrar keep the stable `crate::posts::…` paths despite living in `api.rs`.
pub use api::{
    AuthoredPostSnapshot, ClassifiedSavedPost, Create, CreatePublication, CurrentPostHistory,
    Delete, ExecuteManagementOperation, Get, GetDefaultAudienceSelection, GetPostHistory,
    GetPreview, GetRevisionHistoryDetail, ListDrafts, ListHistory, ListManagedPosts, ListScheduled,
    PostEditorSnapshot, PostInputs, PostRevisionHistory, Publish, ResolveManagementSelection,
    RevisionHistoryCursor, RevisionHistoryMetadata, RevisionHistoryPage, RevisionLifecycle,
    SavedPost, Unpublish, UnpublishedPost, UnpublishedPostLabel, Update, UpdatedPost, create,
    delete, execute_management_operation, get, get_default_audience_selection, get_post_history,
    get_preview, get_revision_history_detail, list_drafts, list_history, list_managed_posts,
    list_scheduled, publish, resolve_management_selection, unpublish, update,
};
pub use manage::{
    BulkManageOperation, BulkManageResult, BulkSelectionTarget, ManageAudienceFilter,
    ManagePostsCursor, ManagePostsPage, ManagePublicationState, ManageSelectionIntent,
    ManagedAudienceTarget, ManagedPost, ManagedPostLifecycle, ManagementSelectionSnapshot,
};
pub use manage_state::{
    ManageConfirmationKind, ManagePageState, ManageSelectionState, bulk_result_message,
    delete_count_matches, delete_requires_count,
};

// Re-exported for the `server` crate's public projector, which maps the fetched
// record the same way this vertical does (one projection, no drift), and for
// `crate::timeline`, whose listing queries project their rows through the same
// summary builder. `authored_post` is a wire-type builder that stays in `web`;
// the projector imports the effectful `fetch_post_record` straight from `storage`.
#[cfg(feature = "server")]
pub use server::{authored_post, public_authored_post, rendered_home_post, rendered_post};

// The wasm-only reactive UI (ADR-0070): the post widgets and the routed page
// components (#323). Re-exported so the `pages/` router keeps
// the stable `crate::posts::…` paths; the private helpers (`marker_matches`,
// `audience_checkbox`, `permalink_first_paint`, the `render_draft_row` builder) and the
// private `DraftList` subcomponent stay unexported.
#[cfg(target_arch = "wasm32")]
pub use component::{
    AudiencePicker, ComposerFields, CreatePostPage, DraftsPage, EditPostPage, InlineComposer,
    PostCard, PostCreateForm, PostDisplay, PostPage, ScheduledPage, SiteTagPage, UserTagPage,
    UserTimelinePage,
};
#[cfg(target_arch = "wasm32")]
pub use history_component::{HistoryPage, PostHistoryPage, RevisionHistoryDetailPage};
#[cfg(target_arch = "wasm32")]
pub use manage_component::ManagePostsPage;
