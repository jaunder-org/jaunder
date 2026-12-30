use std::str::FromStr;

use macros::StrNewtype;
use thiserror::Error;

use common::{
    copyright_declaration::CopyrightDeclaration,
    feed::FeedSurface,
    ids::PostId,
    post_summary::PostSummary,
    render::{RenderedHtml, RenderedPostTitle},
    site::{SiteTagline, SiteTitle},
    tag::TagLabel,
    tagged_url::{CanonicalUrl, FeedUrl, HubUrl, PermalinkUrl},
    time::UtcInstant,
};

/// Human-readable title of a public Syndication Feed document.
#[derive(Clone, Debug, PartialEq, Eq, StrNewtype)]
pub struct FeedTitle(String);

/// Error returned for an empty [`FeedTitle`].
#[derive(Debug, Error)]
#[error("feed title cannot be empty")]
pub struct InvalidFeedTitle;

impl FromStr for FeedTitle {
    type Err = InvalidFeedTitle;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        if value.is_empty() {
            return Err(InvalidFeedTitle);
        }
        Ok(Self(value.to_owned()))
    }
}

impl FeedTitle {
    /// Composes the title for one Syndication Feed surface.
    #[must_use]
    pub fn for_surface(site_title: &SiteTitle, surface: &FeedSurface) -> Self {
        match surface {
            FeedSurface::Site => Self(site_title.to_string()),
            FeedSurface::SiteTag { tag } => Self(format!("{site_title} — #{tag}")),
            FeedSurface::User { username } => Self(format!("{site_title} — @{username}")),
            FeedSurface::UserTag { username, tag } => {
                Self(format!("{site_title} — @{username} #{tag}"))
            }
        }
    }
}

/// Optional nonblank descriptive text for a public Syndication Feed.
#[derive(Clone, Debug, PartialEq, Eq, StrNewtype)]
pub struct FeedDescription(String);

/// Error returned for an empty [`FeedDescription`].
#[derive(Debug, Error)]
#[error("feed description cannot be empty")]
pub struct InvalidFeedDescription;

impl FromStr for FeedDescription {
    type Err = InvalidFeedDescription;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        if value.is_empty() {
            return Err(InvalidFeedDescription);
        }
        Ok(Self(value.to_owned()))
    }
}

impl FeedDescription {
    /// Maps the optional Site Tagline onto the Syndication Feed surfaces it describes.
    #[must_use]
    pub fn from_site_tagline(tagline: Option<&SiteTagline>, surface: &FeedSurface) -> Option<Self> {
        match surface {
            FeedSurface::Site | FeedSurface::SiteTag { .. } => {
                tagline.map(|tagline| Self(tagline.to_string()))
            }
            FeedSurface::User { .. } | FeedSurface::UserTag { .. } => None,
        }
    }
}

/// Feed-level metadata: what a rendered feed document says about itself.
///
/// `canonical_url` (where the feed's subject lives) and `self_url` (where the feed
/// document itself lives) carry distinct roles, so transposing them is a compile error
/// rather than a feed that points at itself as its own subject (#875):
///
/// ```compile_fail
/// # use host::feed::metadata::FeedMetadata;
/// # fn f(a: FeedMetadata, b: FeedMetadata) -> FeedMetadata {
/// FeedMetadata { canonical_url: b.self_url, self_url: b.canonical_url, ..a }
/// # }
/// ```
///
/// The correct assignment compiles — same fixture, so the negative above can only be
/// failing for the transposition:
///
/// ```
/// # use host::feed::metadata::FeedMetadata;
/// # fn f(a: FeedMetadata, b: FeedMetadata) -> FeedMetadata {
/// FeedMetadata { canonical_url: b.canonical_url, self_url: b.self_url, ..a }
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct FeedMetadata {
    pub title: FeedTitle,
    pub description: Option<FeedDescription>,
    pub canonical_url: CanonicalUrl,
    pub self_url: FeedUrl,
    pub hub_url: Option<HubUrl>,
    /// Feed-level timestamp selected by cache identity comparison, not an item timestamp.
    pub representation_modified_at: UtcInstant,
}

#[derive(Debug, Clone)]
pub struct FeedItem {
    pub id: PostId,
    /// Current projection of the Post's public rights metadata.
    pub copyright_declaration: CopyrightDeclaration,
    /// Persisted inline HTML for Atom's `type="html"` title construct.
    pub rendered_title: Option<RenderedPostTitle>,
    /// Entity-decoded marker-free title for RSS and JSON Feed, omitted when empty.
    pub visible_title: Option<String>,
    pub permalink: PermalinkUrl,
    pub summary: Option<PostSummary>,
    pub content_html: RenderedHtml,
    pub published_at: UtcInstant,
    pub updated_at: UtcInstant,
    pub tags: Vec<TagLabel>,
}

impl crate::feed::window::HasPublishedAt for FeedItem {
    fn published_at(&self) -> UtcInstant {
        self.published_at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::{
        render_atom, render_json, render_rss,
        test_support::{feed_item, feed_metadata},
    };
    use common::etag::sha256_of;
    use common::feed::FeedSurface;
    use common::{
        site::{SiteTagline, SiteTitle},
        test_support::{parse_display_name, parse_url, parse_utc_instant, rendered_html},
        time::UtcInstant,
    };
    #[test]
    fn feed_title_parses_trims_and_rejects_blank() {
        assert_eq!("  A Feed  ".parse::<FeedTitle>().unwrap(), "A Feed");
        assert!("".parse::<FeedTitle>().is_err());
        assert!("   ".parse::<FeedTitle>().is_err());
    }

    #[test]
    fn feed_description_parses_trims_and_rejects_blank() {
        assert_eq!(
            "  Posts from Alice  ".parse::<FeedDescription>().unwrap(),
            "Posts from Alice"
        );
        assert!("".parse::<FeedDescription>().is_err());
        assert!("\t\n".parse::<FeedDescription>().is_err());
    }

    #[test]
    fn feed_description_maps_site_tagline_only_to_site_surfaces() {
        let tagline = "Local description".parse::<SiteTagline>().unwrap();
        let surfaces = [
            (FeedSurface::Site, true),
            (
                FeedSurface::SiteTag {
                    tag: "rust".parse().unwrap(),
                },
                true,
            ),
            (
                FeedSurface::User {
                    username: "alice".parse().unwrap(),
                },
                false,
            ),
            (
                FeedSurface::UserTag {
                    username: "alice".parse().unwrap(),
                    tag: "rust".parse().unwrap(),
                },
                false,
            ),
        ];

        for (surface, describes_site) in surfaces {
            assert_eq!(
                FeedDescription::from_site_tagline(Some(&tagline), &surface)
                    .as_ref()
                    .map(AsRef::as_ref),
                describes_site.then_some("Local description"),
                "{surface:?} description scope"
            );
            assert_eq!(
                FeedDescription::from_site_tagline(None, &surface),
                None,
                "{surface:?} has no description without a tagline"
            );
        }
    }

    #[test]
    fn feed_title_composes_every_surface() {
        let site = "Jaunder".parse::<SiteTitle>().unwrap();
        assert_eq!(FeedTitle::for_surface(&site, &FeedSurface::Site), "Jaunder");
        assert_eq!(
            FeedTitle::for_surface(
                &site,
                &FeedSurface::SiteTag {
                    tag: "rust".parse().unwrap(),
                },
            ),
            "Jaunder — #rust"
        );
        assert_eq!(
            FeedTitle::for_surface(
                &site,
                &FeedSurface::User {
                    username: "alice".parse().unwrap(),
                },
            ),
            "Jaunder — @alice"
        );
        assert_eq!(
            FeedTitle::for_surface(
                &site,
                &FeedSurface::UserTag {
                    username: "alice".parse().unwrap(),
                    tag: "rust".parse().unwrap(),
                },
            ),
            "Jaunder — @alice #rust"
        );
    }

    fn item(id: PostId, ts: UtcInstant) -> FeedItem {
        FeedItem {
            rendered_title: Some(common::render::sanitize_post_title("t")),
            visible_title: Some("t".to_owned()),
            ..feed_item(
                id,
                parse_url("https://ex.com/p"),
                rendered_html("<p>c</p>"),
                ts,
            )
        }
    }

    #[test]
    fn rights_feed_bytes_and_identity_match_pre_refactor_baseline() {
        use common::{
            content_license::ContentLicense, copyright_declaration::CopyrightAuthor,
            feed::FeedFormat,
        };

        let metadata = feed_metadata(parse_url("https://example.com/feed.atom"));
        let item = FeedItem {
            copyright_declaration: CopyrightDeclaration::from_resolved(
                2024,
                CopyrightAuthor::DisplayName(parse_display_name("Ada <&>")),
                ContentLicense::CcBy4_0,
            ),
            ..feed_item(
                PostId::from(7),
                parse_url("https://example.com/~ada/posts/7"),
                rendered_html("<p>Hi</p>"),
                parse_utc_instant("2026-01-02T03:04:05Z"),
            )
        };
        let items = [item];
        // The complete historical JSON golden reproduces its old body hash.
        // Only the two instant spellings may change: IDs, URLs, content and
        // rights must remain byte-identical, not just semantically equivalent.
        let old_json = r#"{"feed_url":"https://example.com/feed.atom","home_page_url":"https://example.com/","items":[{"_jaunder":{"copyright":"© 2024 Ada <&>","license":{"spdx_id":"CC-BY-4.0","url":"https://creativecommons.org/licenses/by/4.0/"},"rights":"CC BY 4.0"},"content_html":"<p>Hi</p>","date_modified":"2026-01-02T03:04:05Z","date_published":"2026-01-02T03:04:05Z","id":"https://example.com/~ada/posts/7","url":"https://example.com/~ada/posts/7"}],"title":"Site","version":"https://jsonfeed.org/version/1.1"}"#;
        assert_eq!(
            sha256_of(old_json),
            "\"sha256-bdcfd180c65e64b3b421102e7623ca8fea015e95f19bc752ad64ec2bd4900047\""
        );
        let json = render_json(&metadata, &items);
        let mut expected: serde_json::Value = serde_json::from_str(old_json).unwrap();
        for field in ["date_published", "date_modified"] {
            expected["items"][0][field] = "2026-01-02T03:04:05.000000000Z".into();
        }
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(json.body()).unwrap(),
            expected
        );
        assert_eq!(
            json.body(),
            old_json.replace("2026-01-02T03:04:05Z", "2026-01-02T03:04:05.000000000Z")
        );
        let bodies = [
            render_atom(&metadata, &items).unwrap(),
            render_rss(&metadata, &items),
            json,
        ];
        // Atom/RSS retain the complete pre-refactor golden bytes. JSON's new
        // golden is justified above solely by the approved canonical instants.
        assert_eq!(
            bodies.map(|body| sha256_of(body.body()).to_string()),
            [
                "\"sha256-59d4069d2ea71d9dc3c505459b8cb786827e859bdb5c344e1f0a1ff9000b554b\"",
                "\"sha256-7e762d0517527c413a05b41c8bbde5963ac1ce99172c402a36d76014d2c3bf75\"",
                "\"sha256-3617b6ee834e4b2f759b340d109bcd028f97f422ab1f3391232543edce9cf4e8\"",
            ]
        );
        assert_eq!(
            crate::etag::feed_semantic_fingerprint(FeedFormat::Atom, &metadata, &items).to_string(),
            "b546db8800b065733a060fcdf57eccbce4ceadf490670583a7200fe45ff479e9"
        );
    }

    #[test]
    fn feed_item_implements_has_published_at() {
        use crate::feed::window::{HasPublishedAt, HybridWindow};
        let now = parse_utc_instant("2026-01-01T00:00:00Z");
        let i = item(PostId::from(1), now);
        assert_eq!(<FeedItem as HasPublishedAt>::published_at(&i), now);
        // And exercise it through HybridWindow::select to confirm trait wiring.
        let items = [item(PostId::from(1), now)];
        let kept = HybridWindow::default().select(&items, now);
        assert_eq!(kept.len(), 1);
    }
}
