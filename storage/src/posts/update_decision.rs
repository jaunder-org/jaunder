//! Post update's decisions, made over the state read under the Post's write lock.
//!
//! The storage shell ([`super::update::update_post`]) reads the locked Post,
//! asks these functions what the update means, and performs only what the
//! returned plan names. Nothing here performs I/O or awaits, so every rule an
//! update applies (ownership, bookkeeping expectations, no-op detection, the
//! slug freeze and the publish transition) is testable without a database
//! (#1420).

use std::collections::BTreeSet;

use common::ids::{AudienceId, UserId};
use common::media::{
    ContentHash, Filename, MediaRef, MediaReference, MediaReferenceForm, MediaReferenceKind,
    MediaSource,
};
use common::post_search::post_search_projection;
use common::slug::Slug;
use common::time::{PublicationTimezone, UtcInstant};
use common::visibility::{AudienceTarget, TargetKind};
use host::etag;

use crate::posts::media::media_lock_set;
use crate::posts::models::{PostRecord, PublishUpdate, UpdatePostInput};
use crate::posts::search::StoredPostSearchText;
use crate::posts::tags::{PostTagDiff, post_tag_diff};
use crate::posts::visibility::{audience_target_from_row, audiences_are_equal};

/// One stored audience row: its target kind and, for a named audience, its id.
pub(crate) type AudienceRow = (TargetKind, Option<AudienceId>);

/// One stored current-subject media reference row.
pub(crate) type MediaRefRow = (
    MediaSource,
    ContentHash,
    Filename,
    MediaReferenceKind,
    MediaReferenceForm,
);

/// Why an update is refused before anything is written.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UpdateRejection {
    NotFound,
    Unauthorized,
    BookkeepingMismatch,
    StaleContent,
}

/// Decides from the locked owner and deletion columns alone whether `editor`
/// may update the Post, so a refused request reads nothing more.
pub(crate) fn check_editable(
    owner_and_deleted_at: Option<(UserId, Option<UtcInstant>)>,
    editor: UserId,
) -> Result<(), UpdateRejection> {
    match owner_and_deleted_at {
        None => Err(UpdateRejection::NotFound),
        Some((owner, deleted_at)) if owner != editor || deleted_at.is_some() => {
            Err(UpdateRejection::Unauthorized)
        }
        Some(_) => Ok(()),
    }
}

/// The Post as read under its write lock, before the update.
pub(crate) struct LockedPost<'a> {
    pub(crate) record: &'a PostRecord,
    pub(crate) audiences: &'a [AudienceRow],
    pub(crate) media: &'a [MediaRefRow],
}

impl LockedPost<'_> {
    pub(crate) fn has_public_audience(&self) -> bool {
        self.audiences
            .iter()
            .any(|(kind, _)| matches!(kind, TargetKind::Public))
    }
}

/// What an update does once it is allowed.
pub(crate) enum PostUpdateDecision<'a> {
    /// The request restates the stored Post; nothing is written.
    Unchanged,
    Apply(PostUpdatePlan<'a>),
}

/// Every value the update writes. A `None` keep means the column is not bound
/// at all, so its stored bytes survive exactly as they are.
pub(crate) struct PostUpdatePlan<'a> {
    /// `None` keeps the slug: a Post published or scheduled when the update
    /// starts keeps it, including the update that pulls it back to draft
    /// (ADR-0130).
    pub(crate) slug: Option<&'a Slug>,
    pub(crate) published_at: PublishedAtChange,
    /// `None` keeps the editing zone; a zone is set only when it differs.
    pub(crate) timezone: Option<&'a PublicationTimezone>,
    pub(crate) search_text: StoredPostSearchText,
    /// `None` keeps the stored audiences.
    pub(crate) audiences: Option<&'a [AudienceTarget]>,
    pub(crate) tags: PostTagDiff<'a>,
    /// Old and new references, so revision capture and the rewrite both
    /// serialize with media deletion and reclamation (ADR-0154).
    pub(crate) media_locks: BTreeSet<MediaRef>,
}

/// Whether an update writes `published_at`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PublishedAtChange {
    /// Leave the stored instant, and its stored bytes, untouched.
    Keep,
    /// Write this value; `None` makes the Post a draft.
    Write(Option<UtcInstant>),
}

/// The publication instant an update leaves, given the stored one.
fn published_at_after(
    current: Option<UtcInstant>,
    publish: PublishUpdate,
    request_clock: UtcInstant,
) -> Option<UtcInstant> {
    match publish {
        PublishUpdate::Unpublish => None,
        PublishUpdate::Publish { at: Some(at) } => Some(at),
        PublishUpdate::Publish { at: None } => current.or(Some(request_clock)),
    }
}

/// Decides what `input` does to the locked Post.
///
/// Bookkeeping expectations are checked first, so a stale or mismatched
/// request is refused even when it would otherwise be a no-op.
pub(crate) fn decide_post_update<'a>(
    locked: &LockedPost<'a>,
    input: &'a UpdatePostInput,
) -> Result<PostUpdateDecision<'a>, UpdateRejection> {
    let record = locked.record;
    let published_at = published_at_after(record.published_at, input.publish, input.request_clock);
    let slug = record.published_at.is_none().then_some(&input.slug);
    let final_slug = slug.unwrap_or(&record.slug);
    check_expectations(locked, input, final_slug, published_at)?;

    let tags = input
        .tags
        .as_deref()
        .map(|desired| post_tag_diff(&record.tags, desired))
        .unwrap_or_default();
    let timezone = input
        .timezone
        .as_ref()
        .filter(|zone| *zone != &record.timezone);
    let desired_media: BTreeSet<MediaRefRow> =
        input.rendered.media().iter().map(media_row).collect();
    let old_media: BTreeSet<MediaRefRow> = locked.media.iter().cloned().collect();
    let unchanged = timezone.is_none()
        && record.title.as_ref() == input.rendered.title()
        && slug.is_none_or(|slug| slug == &record.slug)
        && record.body == *input.rendered.body()
        && record.format == input.rendered.format()
        && record.rendered_title.as_ref() == input.rendered.rendered_title()
        && record.rendered_html.as_ref() == input.rendered.rendered_html().as_ref()
        && record.summary == input.summary
        && record.published_at == published_at
        && tags.to_add.is_empty()
        && tags.to_remove.is_empty()
        && input
            .audiences
            .as_deref()
            .is_none_or(|audiences| audiences_are_equal(locked.audiences, audiences))
        && old_media == desired_media;
    if unchanged {
        return Ok(PostUpdateDecision::Unchanged);
    }

    let mut media_locks = media_lock_set(input.rendered.media());
    media_locks.extend(
        old_media
            .into_iter()
            .map(|(source, sha256, filename, _, _)| MediaRef {
                source,
                sha256,
                filename,
            }),
    );
    Ok(PostUpdateDecision::Apply(PostUpdatePlan {
        slug,
        published_at: if published_at == record.published_at {
            PublishedAtChange::Keep
        } else {
            PublishedAtChange::Write(published_at)
        },
        timezone,
        search_text: post_search_projection(input.rendered.title(), final_slug).into(),
        audiences: input.audiences.as_deref(),
        tags,
        media_locks,
    }))
}

/// Compares the request's non-authoritative bookkeeping against the final
/// state the update would leave, then its content validator against the
/// locked content.
fn check_expectations(
    locked: &LockedPost<'_>,
    input: &UpdatePostInput,
    final_slug: &Slug,
    final_published_at: Option<UtcInstant>,
) -> Result<(), UpdateRejection> {
    let record = locked.record;
    let expected = &input.expectations;
    if expected
        .post_id
        .is_some_and(|post_id| post_id != record.post_id)
        || expected
            .slug
            .as_ref()
            .is_some_and(|slug| slug != final_slug)
        || expected
            .format
            .is_some_and(|format| format != input.rendered.format())
        || expected
            .published_at
            .is_some_and(|published_at| published_at != final_published_at)
    {
        return Err(UpdateRejection::BookkeepingMismatch);
    }
    let Some(expected_etag) = expected.content_etag.as_ref() else {
        return Ok(());
    };
    let current_etag = etag::PostContentEtag {
        timezone: &record.timezone,
        title: record.title.as_ref(),
        slug: &record.slug,
        body: &record.body,
        format: record.format,
        summary: record.summary.as_ref(),
        tags: record.tags.iter().map(|tag| &tag.tag_display).collect(),
        audiences: locked
            .audiences
            .iter()
            .filter_map(|(kind, audience_id)| audience_target_from_row(*kind, *audience_id))
            .collect(),
        draft: record.published_at.is_none(),
    }
    .etag();
    if expected_etag == &current_etag {
        Ok(())
    } else {
        Err(UpdateRejection::StaleContent)
    }
}

fn media_row(reference: &MediaReference) -> MediaRefRow {
    let media = reference.media();
    (
        media.source,
        media.sha256.clone(),
        media.filename.clone(),
        reference.kind(),
        reference.reference_form().clone(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::posts::models::PostBookkeepingExpectation;
    use crate::posts::tags::PostTag;
    use crate::test_support::media_url_for;
    use common::ids::{PostId, TagId};
    use common::render::PostFormat;
    use common::test_support::{
        parse_post_body, parse_post_summary, parse_post_title, parse_slug, parse_tag_label,
        parse_username, parse_utc_instant,
    };
    use host::render::{PostRenderOutput, render_post_scoped};

    const POST: i64 = 7;
    const OWNER: i64 = 1;
    const BODY: &str = "Hello, world.";

    fn clock() -> UtcInstant {
        parse_utc_instant("2026-12-09T12:00:00Z")
    }

    fn earlier() -> UtcInstant {
        parse_utc_instant("2026-12-01T12:00:00Z")
    }

    fn later() -> UtcInstant {
        parse_utc_instant("2026-12-31T12:00:00Z")
    }

    fn rendered(body: &str) -> PostRenderOutput {
        render_post_scoped(
            PostId::from(POST),
            None,
            parse_post_body(body),
            PostFormat::Markdown,
        )
        .unwrap()
    }

    fn image_body(name: &str) -> String {
        format!("![image]({})", media_url_for(name))
    }

    fn media_rows(body: &str) -> Vec<MediaRefRow> {
        rendered(body).media().iter().map(media_row).collect()
    }

    fn tag(label: &str) -> PostTag {
        let tag_display = parse_tag_label(label);
        PostTag {
            post_id: PostId::from(POST),
            tag_id: TagId::from(1),
            tag_slug: tag_display.slug(),
            tag_display,
        }
    }

    /// A stored Post holding exactly what [`input`] renders for the same body.
    fn stored(body: &str, published_at: Option<UtcInstant>) -> PostRecord {
        let output = rendered(body);
        PostRecord {
            timezone: PublicationTimezone::utc(),
            post_id: PostId::from(POST),
            user_id: UserId::from(OWNER),
            author_username: parse_username("alice"),
            author_display_name: None,
            title: output.title().cloned(),
            rendered_title: output.rendered_title().cloned(),
            slug: parse_slug("hello"),
            body: output.body().clone(),
            format: output.format(),
            rendered_html: output.rendered_html().clone(),
            created_at: earlier(),
            updated_at: earlier(),
            published_at,
            deleted_at: None,
            summary: None,
            tags: vec![tag("rust")],
        }
    }

    fn input(body: &str, publish: PublishUpdate) -> UpdatePostInput {
        UpdatePostInput {
            timezone: None,
            slug: parse_slug("hello"),
            rendered: rendered(body),
            publish,
            summary: None,
            audiences: None,
            tags: None,
            request_clock: clock(),
            expectations: PostBookkeepingExpectation::default(),
        }
    }

    const PUBLIC: &[AudienceRow] = &[(TargetKind::Public, None)];

    fn decide<'a>(
        record: &'a PostRecord,
        media: &'a [MediaRefRow],
        input: &'a UpdatePostInput,
    ) -> Result<PostUpdateDecision<'a>, UpdateRejection> {
        decide_post_update(
            &LockedPost {
                record,
                audiences: PUBLIC,
                media,
            },
            input,
        )
    }

    fn plan<'a>(
        record: &'a PostRecord,
        media: &'a [MediaRefRow],
        input: &'a UpdatePostInput,
    ) -> PostUpdatePlan<'a> {
        match decide(record, media, input) {
            Ok(PostUpdateDecision::Apply(plan)) => plan,
            Ok(PostUpdateDecision::Unchanged) => panic!("expected a write"),
            Err(rejection) => panic!("expected a write, got {rejection:?}"),
        }
    }

    fn is_unchanged(record: &PostRecord, media: &[MediaRefRow], input: &UpdatePostInput) -> bool {
        matches!(
            decide(record, media, input),
            Ok(PostUpdateDecision::Unchanged)
        )
    }

    #[test]
    fn only_the_live_owner_may_edit() {
        let owner = UserId::from(OWNER);
        assert_eq!(check_editable(None, owner), Err(UpdateRejection::NotFound));
        assert_eq!(
            check_editable(Some((UserId::from(2), None)), owner),
            Err(UpdateRejection::Unauthorized)
        );
        assert_eq!(
            check_editable(Some((owner, Some(earlier()))), owner),
            Err(UpdateRejection::Unauthorized)
        );
        assert_eq!(check_editable(Some((owner, None)), owner), Ok(()));
    }

    #[test]
    fn restating_the_stored_post_writes_nothing() {
        let published = stored(BODY, Some(earlier()));
        let draft = stored(BODY, None);
        let mut same_tags_and_audiences = input(BODY, PublishUpdate::Publish { at: None });
        same_tags_and_audiences.tags = Some(vec![parse_tag_label("rust")]);
        same_tags_and_audiences.audiences = Some(vec![AudienceTarget::Public]);
        same_tags_and_audiences.timezone = Some(PublicationTimezone::utc());

        assert!(is_unchanged(&published, &[], &same_tags_and_audiences));
        assert!(is_unchanged(
            &published,
            &[],
            &input(
                BODY,
                PublishUpdate::Publish {
                    at: Some(earlier())
                }
            )
        ));
        assert!(is_unchanged(
            &draft,
            &[],
            &input(BODY, PublishUpdate::Unpublish)
        ));
        let with_image = image_body("a.png");
        assert!(is_unchanged(
            &stored(&with_image, None),
            &media_rows(&with_image),
            &input(&with_image, PublishUpdate::Unpublish)
        ));
    }

    #[test]
    fn each_compared_change_is_written() {
        let draft = stored(BODY, None);
        let unpublish = || input(BODY, PublishUpdate::Unpublish);
        let body = input("Changed.", PublishUpdate::Unpublish);
        let mut summary = unpublish();
        summary.summary = Some(parse_post_summary("A summary."));
        let mut zone = unpublish();
        zone.timezone = Some("America/New_York".parse().unwrap());
        let mut slug = unpublish();
        slug.slug = parse_slug("renamed");
        let mut tags = unpublish();
        tags.tags = Some(Vec::new());
        let mut audiences = unpublish();
        audiences.audiences = Some(vec![AudienceTarget::Subscribers]);
        let publish = input(BODY, PublishUpdate::Publish { at: None });
        let mut title = unpublish();
        title.rendered = render_post_scoped(
            PostId::from(POST),
            Some(parse_post_title("A title")),
            parse_post_body(BODY),
            PostFormat::Markdown,
        )
        .unwrap();
        let mut format = unpublish();
        format.rendered = render_post_scoped(
            PostId::from(POST),
            None,
            parse_post_body(BODY),
            PostFormat::Org,
        )
        .unwrap();

        for (field, request) in [
            ("body", body),
            ("title", title),
            ("format", format),
            ("summary", summary),
            ("timezone", zone),
            ("slug", slug),
            ("tags", tags),
            ("audiences", audiences),
            ("publication", publish),
        ] {
            assert!(
                !is_unchanged(&draft, &[], &request),
                "{field} change ignored"
            );
        }
        assert!(
            !is_unchanged(&draft, &media_rows(&image_body("old.png")), &unpublish()),
            "media change ignored"
        );
    }

    #[test]
    fn timezone_is_set_only_when_it_differs() {
        let draft = stored(BODY, None);
        let mut same = input("Changed.", PublishUpdate::Unpublish);
        same.timezone = Some(PublicationTimezone::utc());
        assert_eq!(plan(&draft, &[], &same).timezone, None);

        let other: PublicationTimezone = "America/New_York".parse().unwrap();
        let mut changed = input("Changed.", PublishUpdate::Unpublish);
        changed.timezone = Some(other.clone());
        assert_eq!(plan(&draft, &[], &changed).timezone, Some(&other));
    }

    #[test]
    fn slug_follows_publication_state_at_the_start_of_the_update() {
        let mut renamed = input(BODY, PublishUpdate::Unpublish);
        renamed.slug = parse_slug("renamed");
        let mut renamed_publish = input(BODY, PublishUpdate::Publish { at: None });
        renamed_publish.slug = parse_slug("renamed");

        let draft = stored(BODY, None);
        let draft_plan = plan(&draft, &[], &renamed);
        assert_eq!(draft_plan.slug, Some(&parse_slug("renamed")));
        assert_eq!(draft_plan.search_text.as_str(), "renamed");
        assert_eq!(
            plan(&draft, &[], &renamed_publish).slug,
            Some(&parse_slug("renamed")),
            "publishing a draft freezes the slug it chooses"
        );

        for (state, published_at) in [("published", earlier()), ("scheduled", later())] {
            let record = stored(BODY, Some(published_at));
            let pulled_back = plan(&record, &[], &renamed);
            assert_eq!(pulled_back.slug, None, "{state} Post kept its slug");
            assert_eq!(pulled_back.search_text.as_str(), "hello");
            assert_eq!(pulled_back.published_at, PublishedAtChange::Write(None));
        }
    }

    #[test]
    fn publication_is_kept_set_or_cleared() {
        use PublishedAtChange::{Keep, Write};
        let draft = stored(BODY, None);
        let published = stored(BODY, Some(earlier()));
        for (record, publish, expected) in [
            (&draft, PublishUpdate::Unpublish, Keep),
            (
                &draft,
                PublishUpdate::Publish { at: None },
                Write(Some(clock())),
            ),
            (
                &draft,
                PublishUpdate::Publish { at: Some(later()) },
                Write(Some(later())),
            ),
            (&published, PublishUpdate::Unpublish, Write(None)),
            (&published, PublishUpdate::Publish { at: None }, Keep),
            (
                &published,
                PublishUpdate::Publish {
                    at: Some(earlier()),
                },
                Keep,
            ),
            (
                &published,
                PublishUpdate::Publish { at: Some(later()) },
                Write(Some(later())),
            ),
        ] {
            // A body change forces a write, so every row yields a plan.
            let request = input("Changed.", publish);
            assert_eq!(
                plan(record, &[], &request).published_at,
                expected,
                "{publish:?} from {:?}",
                record.published_at
            );
        }
    }

    #[test]
    fn tags_and_audiences_are_replaced_only_when_given() {
        let draft = stored(BODY, None);
        let kept = input("Changed.", PublishUpdate::Unpublish);
        let kept_plan = plan(&draft, &[], &kept);
        assert!(kept_plan.tags.to_add.is_empty());
        assert!(kept_plan.tags.to_remove.is_empty());
        assert_eq!(kept_plan.audiences, None);

        let mut replaced = input(BODY, PublishUpdate::Unpublish);
        replaced.tags = Some(vec![parse_tag_label("Go")]);
        replaced.audiences = Some(vec![AudienceTarget::Subscribers]);
        let replaced_plan = plan(&draft, &[], &replaced);
        assert_eq!(replaced_plan.tags.to_add, vec![&parse_tag_label("Go")]);
        assert_eq!(
            replaced_plan.tags.to_remove,
            vec![&parse_tag_label("rust").slug()]
        );
        assert_eq!(
            replaced_plan.audiences,
            Some([AudienceTarget::Subscribers].as_slice())
        );
    }

    #[test]
    fn media_locks_cover_old_and_new_references() {
        let old = image_body("old.png");
        let new = image_body("new.png");
        let record = stored(&old, None);
        let old_rows = media_rows(&old);
        let request = input(&new, PublishUpdate::Unpublish);
        let locks = plan(&record, &old_rows, &request).media_locks;
        let names: Vec<_> = locks
            .iter()
            .map(|media| media.filename.as_ref().to_owned())
            .collect();
        assert_eq!(names, ["new.png", "old.png"]);
    }

    #[test]
    fn bookkeeping_mismatch_is_refused_before_a_no_op() {
        let published = stored(BODY, Some(earlier()));
        let expecting = |expectations: PostBookkeepingExpectation| {
            let mut request = input(BODY, PublishUpdate::Publish { at: None });
            request.expectations = expectations;
            request
        };
        for (field, expectations) in [
            (
                "post id",
                PostBookkeepingExpectation {
                    post_id: Some(PostId::from(POST + 1)),
                    ..PostBookkeepingExpectation::default()
                },
            ),
            (
                "final slug",
                PostBookkeepingExpectation {
                    slug: Some(parse_slug("renamed")),
                    ..PostBookkeepingExpectation::default()
                },
            ),
            (
                "format",
                PostBookkeepingExpectation {
                    format: Some(PostFormat::Org),
                    ..PostBookkeepingExpectation::default()
                },
            ),
            (
                "final publication",
                PostBookkeepingExpectation {
                    published_at: Some(None),
                    ..PostBookkeepingExpectation::default()
                },
            ),
        ] {
            assert_eq!(
                decide(&published, &[], &expecting(expectations)).err(),
                Some(UpdateRejection::BookkeepingMismatch),
                "{field}"
            );
        }
        let matching = expecting(PostBookkeepingExpectation {
            post_id: Some(PostId::from(POST)),
            slug: Some(parse_slug("hello")),
            format: Some(PostFormat::Markdown),
            published_at: Some(Some(earlier())),
            content_etag: None,
        });
        assert!(is_unchanged(&published, &[], &matching));
    }

    #[test]
    fn a_stale_content_validator_is_refused() {
        let published = stored(BODY, Some(earlier()));
        let mut request = input("Changed.", PublishUpdate::Publish { at: None });
        request.expectations.content_etag = Some(etag::sha256_of(b"stale"));
        assert_eq!(
            decide(&published, &[], &request).err(),
            Some(UpdateRejection::StaleContent)
        );
    }
}
