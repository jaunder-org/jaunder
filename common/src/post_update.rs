//! The pure rules a Post update applies, shared by the server's update decision
//! and the web editor so neither re-implements them (#2315).
//!
//! Storage keeps what needs rows or locks: ownership, the tag diff, media locks
//! and the search projection. Everything here is a function of domain values.

use crate::time::UtcInstant;

/// The author's publication choice for a create or update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicationIntent {
    /// Leave the Post a draft, clearing any stored instant (unschedule or
    /// unpublish).
    Draft,
    /// Publish without naming an instant: an update keeps the stored instant,
    /// and only a draft is stamped with the request clock.
    Publish,
    /// Publish at exactly this instant: a future one schedules, a past one
    /// backdates.
    PublishAt(UtcInstant),
}

impl PublicationIntent {
    /// The publication instant an update leaves, given the stored one and the
    /// single request clock.
    #[must_use]
    pub fn published_at_after(
        self,
        current: Option<UtcInstant>,
        request_clock: UtcInstant,
    ) -> Option<UtcInstant> {
        match self {
            Self::Draft => None,
            Self::PublishAt(at) => Some(at),
            Self::Publish => current.or(Some(request_clock)),
        }
    }

    /// Decodes the server functions' `(publish, publish_at)` fields. A draft
    /// ignores `publish_at`, as the server always has.
    #[must_use]
    pub const fn from_wire(publish: bool, publish_at: Option<UtcInstant>) -> Self {
        match (publish, publish_at) {
            (false, _) => Self::Draft,
            (true, None) => Self::Publish,
            (true, Some(at)) => Self::PublishAt(at),
        }
    }

    /// Encodes this intent as the server functions' `(publish, publish_at)`
    /// fields; the inverse of [`Self::from_wire`].
    #[must_use]
    pub const fn wire(self) -> (bool, Option<UtcInstant>) {
        match self {
            Self::Draft => (false, None),
            Self::Publish => (true, None),
            Self::PublishAt(at) => (true, Some(at)),
        }
    }
}

impl From<PublicationState> for PublicationIntent {
    fn from(state: PublicationState) -> Self {
        match state {
            PublicationState::Draft => Self::Draft,
            PublicationState::Scheduled(at) | PublicationState::Published(at) => {
                Self::PublishAt(at)
            }
        }
    }
}

/// A Post's publication state relative to one clock reading.
///
/// It serves both as an ingress's present lifecycle (Org headers, `AtomPub`
/// controls) and as the editor's classification of the Post it loaded. The
/// editor classifies once, against the server's fetch snapshot, so a Scheduled
/// Post that becomes due while the page is open stays a scheduled edit. That
/// avoids a browser-clock race in both its controls and its payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicationState {
    Draft,
    Scheduled(UtcInstant),
    Published(UtcInstant),
}

impl PublicationState {
    /// Classifies a stored publication instant against `clock`: an instant
    /// strictly after it is Scheduled, so one equal to it is already Published.
    #[must_use]
    pub fn at(published_at: Option<UtcInstant>, clock: UtcInstant) -> Self {
        match published_at {
            None => Self::Draft,
            Some(at) if at.value() > clock.value() => Self::Scheduled(at),
            Some(at) => Self::Published(at),
        }
    }

    /// The scheduled instant, when this state is Scheduled.
    #[must_use]
    pub const fn scheduled_at(self) -> Option<UtcInstant> {
        match self {
            Self::Scheduled(at) => Some(at),
            Self::Draft | Self::Published(_) => None,
        }
    }

    /// Return the persistence timestamp represented by this present lifecycle state.
    #[must_use]
    pub const fn published_at(self) -> Option<UtcInstant> {
        match self {
            Self::Draft => None,
            Self::Scheduled(at) | Self::Published(at) => Some(at),
        }
    }
}

/// Whether an update keeps the stored slug (ADR-0130): it does while the Post
/// is published or scheduled at the start of the update, including the update
/// that pulls it back to draft.
#[must_use]
pub const fn slug_is_frozen(published_at: Option<UtcInstant>) -> bool {
    published_at.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::parse_utc_instant;

    fn clock() -> UtcInstant {
        parse_utc_instant("2026-12-09T12:00:00Z")
    }

    fn earlier() -> UtcInstant {
        parse_utc_instant("2026-12-01T12:00:00Z")
    }

    fn later() -> UtcInstant {
        parse_utc_instant("2026-12-31T12:00:00Z")
    }

    #[test]
    fn publication_outcome_keeps_sets_or_clears() {
        use PublicationIntent::{Draft, Publish, PublishAt};
        for (current, intent, expected) in [
            (None, Draft, None),
            (Some(earlier()), Draft, None),
            (None, Publish, Some(clock())),
            (Some(earlier()), Publish, Some(earlier())),
            (Some(later()), Publish, Some(later())),
            (None, PublishAt(later()), Some(later())),
            (Some(earlier()), PublishAt(later()), Some(later())),
        ] {
            assert_eq!(
                intent.published_at_after(current, clock()),
                expected,
                "{intent:?} from {current:?}"
            );
        }
    }

    #[test]
    fn wire_fields_round_trip_and_a_draft_ignores_its_instant() {
        for intent in [
            PublicationIntent::Draft,
            PublicationIntent::Publish,
            PublicationIntent::PublishAt(later()),
        ] {
            let (publish, publish_at) = intent.wire();
            assert_eq!(PublicationIntent::from_wire(publish, publish_at), intent);
        }
        assert_eq!(
            PublicationIntent::from_wire(false, Some(later())),
            PublicationIntent::Draft
        );
    }

    #[test]
    fn classification_treats_the_clock_instant_as_published() {
        assert_eq!(PublicationState::at(None, clock()), PublicationState::Draft);
        assert_eq!(
            PublicationState::at(Some(later()), clock()),
            PublicationState::Scheduled(later())
        );
        assert_eq!(
            PublicationState::at(Some(clock()), clock()),
            PublicationState::Published(clock())
        );
        assert_eq!(
            PublicationState::at(Some(earlier()), clock()),
            PublicationState::Published(earlier())
        );
    }

    #[test]
    fn only_a_scheduled_state_has_a_scheduled_instant() {
        assert_eq!(PublicationState::Draft.scheduled_at(), None);
        assert_eq!(PublicationState::Published(earlier()).scheduled_at(), None);
        assert_eq!(
            PublicationState::Scheduled(later()).scheduled_at(),
            Some(later())
        );
    }

    #[test]
    fn a_present_state_becomes_an_exact_instant_intent() {
        assert_eq!(
            PublicationIntent::from(PublicationState::Draft),
            PublicationIntent::Draft
        );
        assert_eq!(
            PublicationIntent::from(PublicationState::Scheduled(later())),
            PublicationIntent::PublishAt(later())
        );
        assert_eq!(
            PublicationIntent::from(PublicationState::Published(earlier())),
            PublicationIntent::PublishAt(earlier())
        );
    }

    #[test]
    fn only_a_draft_slug_follows_the_request() {
        assert!(!slug_is_frozen(None));
        assert!(slug_is_frozen(Some(earlier())), "published");
        assert!(slug_is_frozen(Some(later())), "scheduled");
    }
}
