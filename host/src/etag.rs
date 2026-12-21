//! Host-side construction of HTTP `ETag` values.

use std::{fmt, str::FromStr};

use common::{
    etag::ETag, feed::FeedFormat, media::ContentHash, post_body::PostBody,
    post_summary::PostSummary, post_title::PostTitle, render::PostFormat, slug::Slug,
    tag::TagLabel, time::UtcInstant,
};
use serde::{Serialize, Serializer};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::feed::{FeedItem, FeedMetadata};

/// RSS serializer wire-layout revision. Increment when RSS bytes can change.
pub const RSS_SERIALIZER_REVISION: u16 = 3;
/// Atom serializer wire-layout revision. Increment when Atom bytes can change.
pub const ATOM_SERIALIZER_REVISION: u16 = 3;
/// JSON Feed serializer wire-layout revision. Increment when JSON Feed bytes can change.
// Fixed-nine UtcInstant output changes JSON dates, not Atom/RSS wire bytes.
pub const JSON_SERIALIZER_REVISION: u16 = 4;

/// A validated, persisted digest of a Syndication Feed's semantic serializer inputs.
///
/// This intentionally exposes no constituent fields: storage may compare and persist the
/// canonical digest, while only this module defines the complete identity tuple.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FeedSemanticFingerprint(ContentHash);

/// Error returned for a noncanonical persisted feed semantic fingerprint.
#[derive(Debug, Error)]
#[error("feed semantic fingerprint must be 64 lowercase hex characters ([0-9a-f]{{64}})")]
pub struct InvalidFeedSemanticFingerprint;

impl FeedSemanticFingerprint {
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_ref()
    }
}

impl fmt::Display for FeedSemanticFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FeedSemanticFingerprint {
    type Err = InvalidFeedSemanticFingerprint;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .parse()
            .map(Self)
            .map_err(|_| InvalidFeedSemanticFingerprint)
    }
}

/// Computes the `ETag` of `bytes`: `"sha256-<hex>"` over `Sha256::digest(bytes)`.
#[must_use]
pub fn sha256_of(bytes: impl AsRef<[u8]>) -> ETag {
    from_sha256(Sha256::digest(bytes.as_ref()).into())
}

/// Constructs the `ETag` of a precomputed 32-byte SHA-256 digest.
#[must_use]
pub fn from_sha256(digest: [u8; 32]) -> ETag {
    from_content_hash(&ContentHash::from_digest(digest))
}

/// Constructs the `ETag` of an already-validated content hash.
#[must_use]
pub fn from_content_hash(hash: &ContentHash) -> ETag {
    let hex = hash.as_ref();
    let mut value = String::with_capacity(hex.len() + "\"sha256-\"".len());
    value.push('"');
    value.push_str("sha256-");
    value.push_str(hex);
    value.push('"');
    match ETag::from_str(&value) {
        Ok(etag) => etag,
        Err(_) => unreachable!("canonical SHA-256 ETag is valid"),
    }
}

/// Computes the closed semantic identity used for cache replacement.
#[must_use]
pub fn feed_semantic_fingerprint(
    format: FeedFormat,
    metadata: &FeedMetadata,
    items: &[FeedItem],
) -> FeedSemanticFingerprint {
    semantic_fingerprint_with_revision(format, serializer_revision(format), metadata, items)
}

/// Computes a strong validator from a complete semantic identity and the selected
/// representation time.
///
/// `representation_modified_at` is deliberately absent from
/// [`feed_semantic_fingerprint`]: storage selects it after deciding whether that semantic
/// identity changed.
#[must_use]
pub fn feed_etag(
    fingerprint: &FeedSemanticFingerprint,
    representation_modified_at: UtcInstant,
) -> ETag {
    let mut hasher = Sha256::new();
    write_bytes(&mut hasher, b"jaunder.feed.etag.v1");
    write_bytes(&mut hasher, fingerprint.as_str().as_bytes());
    write_timestamp(&mut hasher, representation_modified_at);
    from_sha256(hasher.finalize().into())
}

fn semantic_fingerprint_with_revision(
    format: FeedFormat,
    revision: u16,
    metadata: &FeedMetadata,
    items: &[FeedItem],
) -> FeedSemanticFingerprint {
    let mut hasher = Sha256::new();
    write_bytes(&mut hasher, b"jaunder.feed.semantic-identity.v1");
    write_bytes(
        &mut hasher,
        match format {
            FeedFormat::Rss => b"rss",
            FeedFormat::Atom => b"atom",
            FeedFormat::Json => b"json",
        },
    );
    write_bytes(&mut hasher, &revision.to_be_bytes());
    write_string(&mut hasher, metadata.title.as_ref());
    write_optional_string(
        &mut hasher,
        metadata.description.as_ref().map(AsRef::as_ref),
    );
    write_string(&mut hasher, metadata.canonical_url.as_ref());
    write_string(&mut hasher, metadata.self_url.as_ref());
    write_optional_string(&mut hasher, metadata.hub_url.as_ref().map(AsRef::as_ref));
    write_bytes(&mut hasher, &(items.len() as u64).to_be_bytes());
    for item in items {
        write_bytes(&mut hasher, &i64::from(item.id).to_be_bytes());
        write_declaration_identity(&mut hasher, &item.copyright_declaration);
        write_optional_string(&mut hasher, item.rendered_title.as_ref().map(AsRef::as_ref));
        write_optional_string(&mut hasher, item.visible_title.as_deref());
        write_string(&mut hasher, item.permalink.as_ref());
        write_optional_string(&mut hasher, item.summary.as_ref().map(AsRef::as_ref));
        write_string(&mut hasher, item.content_html.as_ref());
        write_timestamp(&mut hasher, item.published_at);
        write_timestamp(&mut hasher, item.updated_at);
        write_bytes(&mut hasher, &(item.tags.len() as u64).to_be_bytes());
        for tag in &item.tags {
            write_string(&mut hasher, tag.as_ref());
        }
    }
    FeedSemanticFingerprint(ContentHash::from_digest(hasher.finalize().into()))
}

// Keep the existing length-prefixed year/name/license preimage in exactly this
// order: representation modification time depends on fingerprint equality.
fn write_declaration_identity(
    hasher: &mut impl sha2::digest::Update,
    declaration: &common::copyright_declaration::CopyrightDeclaration,
) {
    write_bytes(hasher, &declaration.year().to_be_bytes());
    write_bytes(hasher, declaration.author_name().as_bytes());
    write_bytes(hasher, declaration.license().as_ref().as_bytes());
}

fn write_optional_string(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        Some(value) => {
            hasher.update([1]);
            write_string(hasher, value);
        }
        None => hasher.update([0]),
    }
}

fn write_string(hasher: &mut Sha256, value: &str) {
    write_bytes(hasher, value.as_bytes());
}

fn write_timestamp(hasher: &mut Sha256, value: UtcInstant) {
    hasher.update(value.value().as_second().to_be_bytes());
    hasher.update(value.value().subsec_nanosecond().to_be_bytes());
}

fn write_bytes(hasher: &mut impl sha2::digest::Update, value: &[u8]) {
    hasher.update(&(value.len() as u64).to_be_bytes());
    hasher.update(value);
}

const fn serializer_revision(format: FeedFormat) -> u16 {
    match format {
        FeedFormat::Rss => RSS_SERIALIZER_REVISION,
        FeedFormat::Atom => ATOM_SERIALIZER_REVISION,
        FeedFormat::Json => JSON_SERIALIZER_REVISION,
    }
}

/// Complete serializer inputs for a Post's canonical strong validator.
#[derive(Serialize)]
pub struct PostContentEtag<'a> {
    pub timezone: &'a common::time::PublicationTimezone,
    pub title: Option<&'a PostTitle>,
    pub slug: &'a Slug,
    pub body: &'a PostBody,
    pub format: PostFormat,
    pub summary: Option<&'a PostSummary>,
    pub tags: Vec<&'a TagLabel>,
    #[serde(serialize_with = "serialize_canonical_audiences")]
    pub audiences: Vec<common::visibility::AudienceTarget>,
    pub draft: bool,
}

impl PostContentEtag<'_> {
    /// Computes the canonical strong validator from the complete content tuple.
    #[must_use]
    pub fn etag(&self) -> ETag {
        let bytes = serde_json::to_vec(self).unwrap_or_else(|_| Vec::new());
        sha256_of(bytes)
    }
}

fn serialize_canonical_audiences<S: Serializer>(
    audiences: &[common::visibility::AudienceTarget],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    crate::atompub::canonical_audience_values(audiences).serialize(serializer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::{FeedDescription, FeedTitle};
    use common::{
        ids::PostId,
        test_support::{
            parse_post_body, parse_post_summary, parse_post_title, parse_slug, parse_tag_label,
            parse_url, parse_utc_instant, rendered_html,
        },
        time::UtcInstant,
    };

    fn time(day: u32) -> UtcInstant {
        parse_utc_instant(&format!("2026-01-{day:02}T01:02:03Z"))
    }
    fn metadata() -> FeedMetadata {
        FeedMetadata {
            title: "Feed".parse::<FeedTitle>().unwrap(),
            description: Some("Description".parse::<FeedDescription>().unwrap()),
            canonical_url: parse_url("https://example.com/"),
            self_url: parse_url("https://example.com/feed.atom"),
            hub_url: Some(parse_url("https://hub.example.com/")),
            representation_modified_at: time(1),
        }
    }
    fn item(id: i64) -> FeedItem {
        FeedItem {
            id: PostId::from(id),
            copyright_declaration:
                common::copyright_declaration::CopyrightDeclaration::from_resolved(
                    2026,
                    common::copyright_declaration::CopyrightAuthor::DisplayName(
                        "Alice".parse().unwrap(),
                    ),
                    common::content_license::ContentLicense::default(),
                ),
            rendered_title: Some(common::render::sanitize_post_title("Title")),
            visible_title: Some("Title".to_owned()),
            permalink: parse_url(format!("https://example.com/{id}").as_str()),
            summary: Some(parse_post_summary("Summary")),
            content_html: rendered_html("<p>Content</p>"),
            published_at: time(1),
            updated_at: time(2),
            tags: vec!["one".parse().unwrap(), "two".parse().unwrap()],
        }
    }
    #[test]
    fn copyright_declaration_identity_preimage_matches_pre_refactor_encoding() {
        struct Capture(Vec<u8>);
        impl sha2::digest::Update for Capture {
            fn update(&mut self, data: &[u8]) {
                self.0.extend_from_slice(data);
            }
        }
        let mut captured = Capture(Vec::new());
        write_declaration_identity(&mut captured, &item(1).copyright_declaration);
        assert_eq!(
            captured.0,
            b"\x00\x00\x00\x00\x00\x00\x00\x02\x07\xea\x00\x00\x00\x00\x00\x00\x00\x05Alice\x00\x00\x00\x00\x00\x00\x00\x13all-rights-reserved"
        );
    }

    fn fingerprint(metadata: &FeedMetadata, items: &[FeedItem]) -> FeedSemanticFingerprint {
        feed_semantic_fingerprint(FeedFormat::Atom, metadata, items)
    }

    #[test]
    fn constructors_produce_canonical_sha256_etags() {
        assert_eq!(
            from_sha256([0; 32]),
            format!("\"sha256-{}\"", "0".repeat(64)).as_str()
        );
    }

    #[test]
    fn fingerprint_validates_its_persistent_representation() {
        let value = fingerprint(&metadata(), &[item(1)]);
        assert_eq!(
            value
                .to_string()
                .parse::<FeedSemanticFingerprint>()
                .unwrap(),
            value
        );
        assert!("A".repeat(64).parse::<FeedSemanticFingerprint>().is_err());
    }

    fn etag(
        format: FeedFormat,
        metadata: &FeedMetadata,
        items: &[FeedItem],
        representation_modified_at: UtcInstant,
    ) -> ETag {
        feed_etag(
            &feed_semantic_fingerprint(format, metadata, items),
            representation_modified_at,
        )
    }

    fn item_mutations() -> [fn(&mut FeedItem); 12] {
        [
            |item| item.id = PostId::from(9),
            |item| {
                item.copyright_declaration =
                    common::copyright_declaration::CopyrightDeclaration::from_resolved(
                        2025,
                        common::copyright_declaration::CopyrightAuthor::DisplayName(
                            "Alice".parse().unwrap(),
                        ),
                        item.copyright_declaration.license(),
                    );
            },
            |item| {
                item.copyright_declaration =
                    common::copyright_declaration::CopyrightDeclaration::from_resolved(
                        item.copyright_declaration.year(),
                        common::copyright_declaration::CopyrightAuthor::DisplayName(
                            "Bob".parse().unwrap(),
                        ),
                        item.copyright_declaration.license(),
                    );
            },
            |item| {
                item.copyright_declaration =
                    common::copyright_declaration::CopyrightDeclaration::from_resolved(
                        item.copyright_declaration.year(),
                        common::copyright_declaration::CopyrightAuthor::DisplayName(
                            "Alice".parse().unwrap(),
                        ),
                        common::content_license::ContentLicense::CcBy4_0,
                    );
            },
            |item| item.rendered_title = None,
            |item| item.visible_title = None,
            |item| item.permalink = parse_url("https://example.com/other"),
            |item| item.summary = None,
            |item| item.content_html = rendered_html("<p>Other</p>"),
            |item| item.published_at = time(3),
            |item| item.updated_at = time(3),
            |item| item.tags.reverse(),
        ]
    }

    #[test]
    fn feed_etag_covers_complete_inputs_for_each_format() {
        let metadata = metadata();
        let items = vec![item(1), item(2)];
        let formats = [FeedFormat::Rss, FeedFormat::Atom, FeedFormat::Json];
        let metadata_mutations: [fn(&mut FeedMetadata); 5] = [
            |metadata| metadata.title = "Other".parse().unwrap(),
            |metadata| metadata.description = None,
            |metadata| metadata.canonical_url = parse_url("https://other.example/"),
            |metadata| metadata.self_url = parse_url("https://example.com/other.atom"),
            |metadata| metadata.hub_url = None,
        ];

        for format in formats {
            let baseline = etag(format, &metadata, &items, time(1));
            assert_eq!(
                baseline,
                etag(format, &metadata, &items, time(1)),
                "{format:?} ETag is stable for identical complete inputs",
            );
            for mutate in metadata_mutations {
                let mut changed = metadata.clone();
                mutate(&mut changed);
                assert_ne!(
                    baseline,
                    etag(format, &changed, &items, time(1)),
                    "{format:?} ETag changes for metadata",
                );
            }
            for mutate in item_mutations() {
                let mut changed = items.clone();
                mutate(&mut changed[0]);
                assert_ne!(
                    baseline,
                    etag(format, &metadata, &changed, time(1)),
                    "{format:?} ETag changes for item data",
                );
            }
            let mut reordered = items.clone();
            reordered.reverse();
            assert_ne!(
                baseline,
                etag(format, &metadata, &reordered, time(1)),
                "{format:?} ETag changes for item order",
            );
            assert_ne!(
                baseline,
                etag(format, &metadata, &items, time(2)),
                "{format:?} ETag changes for representation modification time",
            );
            assert_ne!(
                baseline,
                feed_etag(
                    &semantic_fingerprint_with_revision(
                        format,
                        serializer_revision(format) + 1,
                        &metadata,
                        &items,
                    ),
                    time(1),
                ),
                "{format:?} ETag changes for its serializer revision",
            );
        }

        assert_ne!(
            etag(FeedFormat::Rss, &metadata, &items, time(1)),
            etag(FeedFormat::Atom, &metadata, &items, time(1)),
        );
        assert_ne!(
            etag(FeedFormat::Atom, &metadata, &items, time(1)),
            etag(FeedFormat::Json, &metadata, &items, time(1)),
        );
    }

    #[test]
    fn post_content_etag_includes_the_canonical_slug() {
        let title = parse_post_title("Title");
        let body = parse_post_body("Body");
        let format = common::render::PostFormat::Markdown;
        let summary = parse_post_summary("Summary");
        let tags = [parse_tag_label("tag")];
        let first_slug = parse_slug("first-canonical-slug");
        let second_slug = parse_slug("second-canonical-slug");

        let timezone = common::time::PublicationTimezone::utc();
        let content = |slug| PostContentEtag {
            timezone: &timezone,
            title: Some(&title),
            slug,
            body: &body,
            format,
            summary: Some(&summary),
            tags: tags.iter().collect(),
            audiences: vec![],
            draft: false,
        };
        let first = content(&first_slug).etag();
        let second = content(&second_slug).etag();

        assert_ne!(first, second);
    }

    /// Pins exact validator bytes: published `ETag`/`If-Match` values and Org
    /// sync markers persist across releases, so the canonical preimage
    /// (field order, audience projection and tokens) must never drift.
    #[test]
    fn post_content_etag_bytes_are_stable() {
        use common::ids::AudienceId;
        use common::visibility::AudienceTarget;
        let timezone: common::time::PublicationTimezone = "America/New_York".parse().unwrap();
        let title = parse_post_title("Title");
        let slug = parse_slug("a-slug");
        let body = parse_post_body("Body");
        let summary = parse_post_summary("Summary");
        let tags = [parse_tag_label("Rust"), parse_tag_label("go")];
        let full = PostContentEtag {
            timezone: &timezone,
            title: Some(&title),
            slug: &slug,
            body: &body,
            format: PostFormat::Org,
            summary: Some(&summary),
            tags: tags.iter().collect(),
            audiences: vec![
                AudienceTarget::Named(AudienceId::from(3)),
                AudienceTarget::Subscribers,
                AudienceTarget::Public,
            ],
            draft: false,
        };
        let utc = common::time::PublicationTimezone::utc();
        let draft = PostContentEtag {
            timezone: &utc,
            title: None,
            slug: &slug,
            body: &body,
            format: PostFormat::Markdown,
            summary: None,
            tags: vec![],
            audiences: vec![],
            draft: true,
        };
        assert_eq!(
            full.etag(),
            "\"sha256-564bcdaa595e80c02b084883e52d292d297676b0215e8aa0b1a5c0e94c1f86b6\""
        );
        assert_eq!(
            draft.etag(),
            "\"sha256-b78dc5b2e8c9f969aeccf6e8ce0211fdd1158b4d3c2b2b513fe4c18d09458185\""
        );
    }

    #[test]
    fn post_content_etag_preserves_format_wire_tokens() {
        for format in [PostFormat::Markdown, PostFormat::Org, PostFormat::Html] {
            assert_eq!(
                serde_json::to_value(format).unwrap(),
                serde_json::Value::String(format.to_string()),
            );
        }
    }

    #[test]
    fn semantic_fingerprint_excludes_representation_time() {
        let metadata = metadata();
        let mut changed = metadata.clone();
        changed.representation_modified_at = time(2);
        let items = vec![item(1)];

        assert_eq!(
            feed_semantic_fingerprint(FeedFormat::Atom, &metadata, &items),
            feed_semantic_fingerprint(FeedFormat::Atom, &changed, &items),
        );
    }
}
