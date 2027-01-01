//! The pure post-render twins (ADR-0070 extra host-compiled leaf).
//!
//! These non-reactive, plain-string HTML builders are shared by BOTH the
//! server-side projector (`crate::app::render`, via `render_shell`) and
//! the reactive `PostDisplay` component (`crate::posts::component`): both call the SAME
//! function on the SAME data, so the projector's server-painted post markup and
//! the client's reactive first paint coincide byte-for-byte (flash-free, #181 /
//! ADR-0044). There is deliberately NO leptos reactivity here — plain string
//! building only, like the discovery-link helpers.
//!
//! This leaf is ungated and host-compiled (an "extra leaf" beside
//! `mod`/`api`/`server`/`component`, ADR-0070), so the twins stay host-tested and
//! coverage-measured; the `#[cfg(test)] mod tests` below are the coincidence
//! tests that protect the byte-identical output.

use crate::html::Markup;
use crate::local::render;
use crate::taglist::TagCtx;
use crate::{avatar, taglist, topbar};
use common::display_name::DisplayName;
use common::ids::PostId;
use common::post_summary::PostSummary;
use common::render::{RenderedHtml, RenderedPostTitle};
use common::root_relative_url::RootRelativeUrl;
use common::seed::{PageSeed, RenderedPost, TagSummary};
use common::time::UtcInstant;
use common::username::Username;
use maud::html;

/// Formats a [`UtcInstant`] as `"YYYY-MM-DD HH:MM"` (UTC wall-clock). Shared with
/// the reactive components so the projected post time and the reactive re-render
/// coincide.
#[must_use]
pub(crate) fn format_post_time(ts: UtcInstant) -> String {
    ts.value().strftime("%Y-%m-%d %H:%M").to_string()
}

/// Public and reactive Post timestamps share this decision: only publication
/// uses the saved zone; an unpublished draft's creation fallback stays UTC.
pub(crate) fn post_time_label(post: &RenderedPost) -> String {
    post.published_at.map_or_else(
        || format_post_time(post.created_at),
        |at| common::time::format_publication_time(at, &post.timezone),
    )
}

/// Builds the known-valid edit route for a typed post identifier.
///
/// The literal route shape begins at the site root and `PostId`'s display form
/// is a path-safe integer, so validation cannot fail.
#[must_use]
pub fn edit_post_url(post_id: PostId) -> RootRelativeUrl {
    let Ok(url) = RootRelativeUrl::try_from(format!("/posts/{post_id}/edit")) else {
        unreachable!("post edit route is root-relative by construction");
    };
    url
}

/// The shared visible and baseline-probe label for trusted Post Actions.
pub(crate) const POST_ACTIONS_LABEL: &str = "Actions";

/// Names the CSS anchor reserved for a Post's trusted Actions control.
///
/// This is shared by the projected markup and the wasm enhancement so a
/// control can associate with its viewer-independent slot without a second
/// Post-identity convention.
#[must_use]
pub fn post_action_anchor_name(post_id: PostId) -> String {
    format!("--j-post-actions-{post_id}")
}

/// The `<main class="j-main">` inner content for a route — mirrors each reactive
/// page's markup (Topbar + wrappers + posts + load-more) so the seeded first paint
/// coincides. Split from [`crate::app::render_shell`] so the permalink Suspense
/// fallback can reuse just [`permalink_article`].
#[cfg(test)]
pub(crate) fn body(seed: &PageSeed) -> Markup {
    body_with_logo(seed, &Markup::empty(), &Markup::empty())
}

pub(crate) fn body_with_logo(seed: &PageSeed, logo: &Markup, header: &Markup) -> Markup {
    match seed {
        PageSeed::FeedDiscovery(surface) => {
            crate::feed_discovery::render::body(surface, logo, header)
        }
        PageSeed::Permalink(authored) => Markup::new(html! {
            (crate::app::render_theme_hero(
                &topbar::render("Jaunder", &format!("Post by {}", authored.post.username), None, &Markup::empty(), logo),
                header,
            ))
            div class="j-scroll" { div class="j-page" { (permalink_article(&authored.post)) } }
        }),
        PageSeed::SiteTimeline {
            identity,
            registration_policy,
            order,
            page,
        } => render_timeline_page(
            &render::masthead(identity, Some(*registration_policy), logo, *order),
            header,
            &page.posts,
            page.has_more,
            &TagCtx::SiteWide,
            "No posts yet.",
        ),
        PageSeed::Profile {
            username,
            order,
            page,
        } => render_timeline_page(
            &topbar::render(
                "Jaunder",
                &format!("Posts by {username}"),
                Some("User timeline"),
                &crate::timeline::render::order_control(*order),
                logo,
            ),
            header,
            &page.posts,
            page.has_more,
            &TagCtx::ForUser(username.clone()),
            "No posts yet.",
        ),
        PageSeed::SiteTag { tag, order, page } => render_timeline_page(
            &topbar::render(
                "Jaunder",
                &format!("#{tag}"),
                Some("Posts on this instance"),
                &crate::timeline::render::order_control(*order),
                logo,
            ),
            header,
            &page.posts,
            page.has_more,
            &TagCtx::SiteWide,
            "No posts with this tag yet.",
        ),
        PageSeed::UserTag {
            username,
            tag,
            order,
            page,
        } => render_timeline_page(
            &topbar::render(
                "Jaunder",
                &format!("#{tag}"),
                Some(&format!("Posts by ~{username}")),
                &crate::timeline::render::order_control(*order),
                logo,
            ),
            header,
            &page.posts,
            page.has_more,
            &TagCtx::ForUser(username.clone()),
            "No posts with this tag yet.",
        ),
    }
}

/// One permalink post as an `<article>`. Shared by the projector's permalink page
/// and the reactive `PostPage`'s Suspense fallback so they coincide. Takes the
/// rendered half of an `AuthoredPost` so it builds the very same `PostView` as
/// [`render_posts`] — the coincidence is structural, not a copied body.
#[must_use]
pub(crate) fn permalink_article(post: &RenderedPost) -> Markup {
    let ctx = TagCtx::ForUser(post.username.clone());
    render_post_article(&PostView {
        post_id: post.post_id,
        username: &post.username,
        display_name: post.display_name.as_ref(),
        content_license: post.content_license,
        published_at: post.published_at,
        rendered_title: post.rendered_title.as_ref(),
        banner: None,
        summary: post.summary.as_ref(),
        rendered_html: &post.rendered_html,
        time: &post_time_label(post),
        permalink: post.permalink.as_ref(),
        tags: &post.tags,
        tag_ctx: &ctx,
    })
}

/// Concatenated `<article>`s for a list of timeline posts (anonymous, so no action
/// column), each coincident with the reactive `PostCard`/`PostDisplay` output.
#[must_use]
fn render_posts(posts: &[RenderedPost], tag_ctx: &TagCtx) -> Markup {
    Markup::new(html! {
        @for post in posts {
            @let time = post_time_label(post);
            (render_post_article(&PostView {
                post_id: post.post_id,
                username: &post.username,
                display_name: post.display_name.as_ref(),
                content_license: post.content_license,
                published_at: post.published_at,
                rendered_title: post.rendered_title.as_ref(),
                banner: None,
                summary: post.summary.as_ref(),
                rendered_html: &post.rendered_html,
                time: &time,
                permalink: post.permalink.as_ref(),
                tags: &post.tags,
                tag_ctx,
            }))
        }
    })
}

/// The fields needed to render one post, borrowed from a `RenderedPost`. `time`
/// is already formatted (see [`format_post_time`]).
pub(crate) struct PostView<'a> {
    pub post_id: PostId,
    pub username: &'a Username,
    pub display_name: Option<&'a DisplayName>,
    pub content_license: Option<common::content_license::ContentLicense>,
    pub published_at: Option<common::time::UtcInstant>,
    pub rendered_title: Option<&'a RenderedPostTitle>,
    pub banner: Option<&'a str>,
    pub summary: Option<&'a PostSummary>,
    pub rendered_html: &'a RenderedHtml,
    pub time: &'a str,
    pub permalink: Option<&'a RootRelativeUrl>,
    pub tags: &'a [TagSummary],
    pub tag_ctx: &'a TagCtx,
}

/// One post as a full `<article class="j-post">…</article>` — the projector's
/// coincident unit. The reactive `PostDisplay` renders the SAME inner HTML (via
/// [`post_inner`] / [`post_content`]) so a seeded first paint and
/// the reactive re-render are byte-identical.
#[must_use]
pub(crate) fn render_post_article(view: &PostView) -> Markup {
    Markup::new(html! {
        article class="j-post" data-jaunder-part="post" { (post_inner(view)) }
    })
}

/// The inner HTML of `<article class="j-post">`: avatar + the content column.
/// It includes the viewer-independent Actions footprint in the shared header,
/// so anonymous and owner markup reserve the same geometry.
#[must_use]
pub(crate) fn post_inner(view: &PostView) -> Markup {
    Markup::new(html! {
        (avatar::render(view.username, 38))
        div class="j-post-layout" {
            div class="j-post-content" { (post_content(view)) }
        }
    })
}

/// The inner HTML of the post's content column (`<div class="j-post-content">`):
/// header, title, optional draft banner, summary, body, footer, and the protected
/// viewer-independent Actions footprint. `PostDisplay` injects this unchanged
/// into its article, so the projected paint and reactive re-render stay
/// byte-identical (ADR-0044).
#[must_use]
pub(crate) fn post_content(view: &PostView) -> Markup {
    Markup::new(html! {
        header class="j-post-head" data-jaunder-part="post-header" {
            @if let Some(display_name) = view.display_name {
                span class="j-post-name" data-jaunder-part="author-name" { (display_name) }
            } @else {
                span class="j-post-name" data-jaunder-part="author-name" hidden aria-hidden="true" {}
            }
            span class="j-post-handle" data-jaunder-part="author-handle" { "@" (view.username) }
            span class="j-spacer" {}
            span class="j-post-action-group" {
                time class="j-post-time" data-jaunder-part="published-time" { (view.time) }
                (post_action_slot(view.post_id))
            }
        }
        (post_heading(view.rendered_title, view.permalink))
        @if let Some(banner) = view.banner {
            p class="draft-banner" { (banner) }
        }
        @if let Some(summary) = view.summary {
            p class="j-post-summary" data-jaunder-part="post-summary" { (summary) }
        }
        // The one place trusted HTML enters the markup layer. `rendered_html` is a
        // `RenderedHtml`, so the door is the only way to spell this.
        div class="j-post-body" data-jaunder-part="post-body" { (Markup::from_rendered_html(view.rendered_html)) }
        footer class="j-post-foot" data-jaunder-part="post-footer" {
            (taglist::render(view.tags, view.tag_ctx))
            @if let (Some(published_at), Some(license)) = (view.published_at, view.content_license) {
                (copyright_declaration(&common::copyright_declaration::CopyrightDeclaration::for_post(
                    published_at, view.display_name, view.username, license,
                )))
            }
            span class="j-spacer" {}
        }
    })
}

fn copyright_declaration(
    declaration: &common::copyright_declaration::CopyrightDeclaration,
) -> Markup {
    let license = declaration.license();
    Markup::new(html! {
        span {
            (declaration.copyright()) " · "
            @if let Some(url) = license.canonical_url() {
                a href=(url) rel="license" { (license.label()) }
            } @else {
                (license.label())
            }
        }
    })
}

/// Paints a persisted inline Rendered Title inside the existing permalink shape.
/// Without a visible title, a `#` link keeps an existing permalink discoverable.
#[must_use]
pub(crate) fn post_heading(
    rendered_title: Option<&RenderedPostTitle>,
    permalink: Option<&RootRelativeUrl>,
) -> Markup {
    let title = rendered_title
        .filter(|title| !title.as_ref().is_empty())
        .map(Markup::from_rendered_post_title);
    if title.is_none() && permalink.is_none() {
        return Markup::empty();
    }
    Markup::new(html! {
        h2 class="j-post-title" data-jaunder-part="post-title" {
            @if let Some(title) = title {
                @if let Some(permalink) = permalink {
                    a href=(&**permalink) { (title) }
                } @else {
                    (title)
                }
            } @else if let Some(permalink) = permalink {
                a href=(&**permalink) aria-label="Permalink" { "#" }
            }
        }
    })
}

/// The viewer-independent, in-flow footprint for a trusted Post Actions control.
///
/// Theme Package CSS is scoped below the article, so its broad descendant rules
/// could otherwise remove or resize this association. Inline important
/// declarations keep the slot's box and CSS anchor Jaunder-owned while still
/// letting a theme arrange the surrounding header.
fn post_action_slot(post_id: PostId) -> Markup {
    let anchor_name = post_action_anchor_name(post_id);
    let style = format!(
        "all:initial!important;display:block!important;box-sizing:border-box!important;position:static!important;flex:0 0 72px!important;min-width:72px!important;max-width:72px!important;width:72px!important;min-height:32px!important;max-height:32px!important;height:32px!important;overflow:hidden!important;color:transparent!important;text-shadow:none!important;text-indent:-9999px!important;pointer-events:none!important;user-select:none!important;font-family:Inter,system-ui,-apple-system,sans-serif!important;font-size:14px!important;font-style:normal!important;font-weight:400!important;line-height:1.55!important;letter-spacing:normal!important;white-space:nowrap!important;padding:7px 14px!important;border:1px solid transparent!important;anchor-name:{anchor_name}!important"
    );
    Markup::new(html! {
        span
            class="j-post-actions-slot"
            style=(style)
            aria-hidden="true"
        { (POST_ACTIONS_LABEL) }
    })
}

/// A timeline page's `<main>` content: the given leading `chrome` (a `Topbar`, or
/// Local's masthead) with its sort action, then a bare `j-scroll` holding the
/// empty placeholder or post list and load-more button — the same structure
/// the shared `TimelineRows` renders, so projector
/// paint and the reactive `LocalPage` / `UserTimelinePage` / `SiteTagPage` /
/// `UserTagPage` coincide (the anonymous `SubscribeButton` renders nothing).
#[must_use]
fn render_timeline_page(
    chrome: &Markup,
    header: &Markup,
    posts: &[RenderedPost],
    has_more: bool,
    tag_ctx: &TagCtx,
    empty_text: &str,
) -> Markup {
    Markup::new(html! {
        (crate::app::render_theme_hero(chrome, header))
        div class="j-scroll" {
            div data-jaunder-part="post-list" {
                @if posts.is_empty() {
                    p { (empty_text) }
                } @else {
                    (render_posts(posts, tag_ctx))
                    (crate::timeline::render::load_more(has_more))
                }
            }
        }
    })
}

/// Shared coincidence-test fixtures. Both this module's tests and the projector's
/// tests in `crate::app::render` build their expectations from these SAME values, so the
/// projector↔reactive byte-coincidence is checked against one definition (a divergent
/// copy would silently make the two suites assert on different posts).
#[cfg(test)]
pub(crate) mod test_fixtures {
    use super::*;
    use common::ids::PostId;
    use common::render::PostFormat;
    use common::seed::{AuthoredPost, Page};
    use common::test_support::{
        parse_post_body, parse_post_summary, parse_root_relative_url, parse_username,
        parse_utc_instant,
    };

    pub(crate) fn sample_post() -> AuthoredPost {
        AuthoredPost {
            post: RenderedPost {
                timezone: common::time::PublicationTimezone::utc(),
                post_id: PostId::from(7),
                username: parse_username("alice"),
                display_name: None,
                content_license: None,
                rendered_title: Some(common::test_support::rendered_post_title(
                    "Hello &amp; &lt;World&gt;",
                )),
                summary: None,
                slug: "hello".parse().unwrap(),
                rendered_html: common::test_support::rendered_html("<p>Hi <em>there</em></p>"),
                created_at: parse_utc_instant("2026-01-02T03:04:05Z"),
                published_at: Some(parse_utc_instant("2026-01-02T03:04:05Z")),
                permalink: Some(parse_root_relative_url("/~alice/2026/01/02/hello")),
                is_author: false,
                tags: vec![TagSummary {
                    slug: "rust".parse().unwrap(),
                    display: "Rust".parse().unwrap(),
                }],
            },
            title: Some(common::test_support::parse_post_title("Hello & <World>")),
            body: parse_post_body("raw"),
            format: PostFormat::Markdown,
            permalink_description: None,
        }
    }

    pub(crate) fn sample_summary() -> RenderedPost {
        RenderedPost {
            timezone: common::time::PublicationTimezone::utc(),
            post_id: PostId::from(1),
            username: parse_username("bob"),
            display_name: None,
            content_license: None,
            rendered_title: Some(common::test_support::rendered_post_title("First")),
            summary: Some(parse_post_summary("An excerpt")),
            slug: "first".parse().unwrap(),
            rendered_html: common::test_support::rendered_html("<p>body</p>"),
            created_at: parse_utc_instant("2026-01-01T00:00:00Z"),
            published_at: Some(parse_utc_instant("2026-01-01T00:00:00Z")),
            permalink: Some(parse_root_relative_url("/~bob/2026/01/01/first")),
            is_author: false,
            tags: vec![],
        }
    }
    pub(crate) fn one_post_page() -> Page<RenderedPost, common::seed::TimelineCursor> {
        Page {
            posts: vec![sample_summary()],
            next_cursor: None,
            has_more: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_fixtures::{one_post_page, sample_post, sample_summary};
    use super::*;
    use common::test_support::{
        parse_display_name, parse_post_summary, parse_root_relative_url, parse_username,
        parse_utc_instant,
    };
    use common::{seed::Page, site::SiteIdentity};

    fn site_identity() -> SiteIdentity {
        SiteIdentity {
            title: "Jaunder".parse().unwrap(),
            tagline: None,
            base_url: None,
        }
    }

    #[test]
    fn format_post_time_includes_time_portion() {
        let ts = parse_utc_instant("2026-04-23T10:30:00+00:00");
        assert_eq!(format_post_time(ts), "2026-04-23 10:30");
    }

    #[test]
    fn edit_post_url_composes_known_route() {
        let edit_url = edit_post_url(PostId::from(7));
        let edit_url: &str = &edit_url;
        assert_eq!(edit_url, "/posts/7/edit");
    }

    #[test]
    fn post_action_anchor_name_is_stable_and_unique_per_post() {
        assert_eq!(
            post_action_anchor_name(PostId::from(7)),
            "--j-post-actions-7"
        );
        assert_ne!(
            post_action_anchor_name(PostId::from(7)),
            post_action_anchor_name(PostId::from(8))
        );
    }

    #[test]
    fn format_post_time_canonicalizes_offset_to_utc() {
        // A non-UTC offset is canonicalized to UTC before formatting: 15:45-05:00
        // is 20:45Z.
        let ts = parse_utc_instant("2026-04-23T15:45:00-05:00");
        assert_eq!(format_post_time(ts), "2026-04-23 20:45");
    }

    #[test]
    fn format_post_time_handles_utc_z_suffix() {
        let ts = parse_utc_instant("2026-04-23T10:30:00Z");
        assert_eq!(format_post_time(ts), "2026-04-23 10:30");
    }

    #[test]
    fn author_content_column_coincides_with_the_anonymous_paint() {
        // #181, ADR-0044 D4/D8: the authed own-post PostDisplay injects
        // post_content into the same content <div> the projector's anonymous
        // post_inner wraps. post_content is viewer-independent, so the
        // authed re-render cannot diverge from the paint — no localized flash.
        let ctx = TagCtx::ForUser(parse_username("alice"));
        let title: RenderedPostTitle = common::test_support::rendered_post_title("T");
        let author = parse_username("alice");
        let display_name = parse_display_name("Ada Lovelace");
        let body = common::test_support::rendered_html("<p>b</p>");
        let view = PostView {
            post_id: PostId::from(7),
            username: &author,
            display_name: Some(&display_name),
            content_license: None,
            published_at: Some(parse_utc_instant("2026-01-01T00:00:00Z")),
            rendered_title: Some(&title),
            banner: None,
            summary: None,
            rendered_html: &body,
            time: "2026-01-01 00:00",
            permalink: Some(&parse_root_relative_url("/~alice/x")),
            tags: &[],
            tag_ctx: &ctx,
        };
        let content = post_content(&view).into_string();
        // The timestamp stays in the header — the specific divergence #181 fixed. The
        // projector painted it anonymously, so the authed content column must too.
        assert!(
            content.contains(
                "<time class=\"j-post-time\" data-jaunder-part=\"published-time\">2026-01-01 00:00</time>"
            ),
            "content column must keep the header time to coincide: {content}"
        );
        // The anonymous inner the projector paints embeds that exact content column
        // verbatim — the authed Some arm injects the identical string.
        assert!(
            post_inner(&view).as_str().contains(&content),
            "anonymous inner must embed the identical content column: {content}"
        );
    }

    #[test]
    fn post_header_renders_display_name_before_canonical_handle() {
        let mut authored = sample_post();
        authored.post.display_name = Some(parse_display_name("Ada Lovelace"));

        let html = permalink_article(&authored.post).into_string();
        assert!(
            html.contains(
                "<span class=\"j-post-name\" data-jaunder-part=\"author-name\">Ada Lovelace</span><span class=\"j-post-handle\" data-jaunder-part=\"author-handle\">@alice</span>"
            ),
            "display name must precede the canonical handle: {html}"
        );
        assert_eq!(
            html.matches("data-jaunder-part=\"author-name\"").count(),
            1,
            "Post header must expose exactly one author-name hook: {html}"
        );
        assert_eq!(
            html.matches("data-jaunder-part=\"author-handle\"").count(),
            1,
            "Post header must expose exactly one author-handle hook: {html}"
        );
    }

    #[test]
    fn post_header_hides_empty_name_and_keeps_handle_visible() {
        let html = permalink_article(&sample_post().post).into_string();
        assert!(
            html.contains(
                "<span class=\"j-post-name\" data-jaunder-part=\"author-name\" hidden aria-hidden=\"true\"></span><span class=\"j-post-handle\" data-jaunder-part=\"author-handle\">@alice</span>"
            ),
            "missing display name must leave one hidden empty hook before the handle: {html}"
        );
        assert_eq!(
            html.matches("data-jaunder-part=\"author-name\"").count(),
            1,
            "Post header must expose exactly one author-name hook: {html}"
        );
        assert_eq!(
            html.matches("data-jaunder-part=\"author-handle\"").count(),
            1,
            "Post header must expose exactly one author-handle hook: {html}"
        );
    }

    #[test]
    fn permalink_body_injects_rendered_title_and_html_raw() {
        let html = body(&PageSeed::Permalink(Box::new(sample_post()))).into_string();
        assert!(
            html.contains("Hello &amp; &lt;World&gt;"),
            "canonical Rendered Title bytes must reach the trusted heading: {html}"
        );
        assert!(
            html.contains("<p>Hi <em>there</em></p>"),
            "rendered_html must be injected raw: {html}"
        );
        assert!(
            html.contains("<article class=\"j-post\""),
            "expected article: {html}"
        );
        assert!(
            html.contains("/~alice/2026/01/02/hello"),
            "expected permalink: {html}"
        );
        assert!(html.contains("Rust"), "expected tag display: {html}");
    }

    #[test]
    fn timeline_renders_each_post_and_heading() {
        let page = Page {
            posts: vec![sample_summary()],
            next_cursor: None,
            has_more: false,
        };
        let html = body(&PageSeed::Profile {
            username: parse_username("bob"),
            order: common::seed::TimelineOrder::Newest,
            page,
        })
        .into_string();
        assert!(html.contains("Posts by bob"), "expected heading: {html}");
        assert!(
            html.contains("class=\"j-topbar-right\"><div class=\"j-timeline-order\""),
            "User timeline order control belongs in the masthead: {html}"
        );
        assert!(html.contains("First"), "expected post title: {html}");
        assert!(html.contains("<p>body</p>"), "expected body: {html}");
    }

    #[test]
    fn empty_timeline_renders_placeholder() {
        let page = Page {
            posts: vec![],
            next_cursor: None,
            has_more: false,
        };
        let html = body(&PageSeed::SiteTimeline {
            identity: site_identity(),
            registration_policy: common::registration::RegistrationPolicy::Open,
            order: common::seed::TimelineOrder::Newest,
            page,
        })
        .into_string();
        assert!(html.contains("No posts yet."), "{html}");
    }

    #[test]
    fn body_covers_tag_page_headings() {
        let site = body(&PageSeed::SiteTag {
            tag: "rust".parse().unwrap(),
            order: common::seed::TimelineOrder::Newest,
            page: one_post_page(),
        })
        .into_string();
        assert!(site.contains("<h1>#rust</h1>"), "{site}");
        assert!(site.contains("Posts on this instance"), "{site}");
        assert!(
            site.contains("class=\"j-topbar-right\"><div class=\"j-timeline-order\""),
            "site-tag order control belongs in the masthead: {site}"
        );
        assert!(
            site.contains("<div class=\"j-scroll\"><div data-jaunder-part=\"post-list\""),
            "the timeline begins with posts, not a separate order row: {site}"
        );
        assert!(
            site.contains("aria-label=\"Newest first; show oldest first\""),
            "{site}"
        );
        assert!(site.contains("First"), "expected post rendered: {site}");

        let user = body(&PageSeed::UserTag {
            username: parse_username("bob"),
            tag: "rust".parse().unwrap(),
            order: common::seed::TimelineOrder::Newest,
            page: one_post_page(),
        })
        .into_string();
        assert!(user.contains("<h1>#rust</h1>"), "{user}");
        assert!(user.contains("Posts by ~bob"), "{user}");
        assert!(
            user.contains("class=\"j-topbar-right\"><div class=\"j-timeline-order\""),
            "user-tag order control belongs in the masthead: {user}"
        );
    }

    #[test]
    fn post_header_has_one_protected_viewer_independent_action_slot() {
        let html = body(&PageSeed::SiteTimeline {
            identity: site_identity(),
            registration_policy: common::registration::RegistrationPolicy::Open,
            order: common::seed::TimelineOrder::Newest,
            page: one_post_page(),
        })
        .into_string();
        assert_eq!(
            html.matches("class=\"j-post-actions-slot\"").count(),
            1,
            "{html}"
        );
        assert!(
            html.contains(
                "class=\"j-post-actions-slot\" style=\"all:initial!important;display:block!important;box-sizing:border-box!important;position:static!important;flex:0 0 72px!important;min-width:72px!important;max-width:72px!important;width:72px!important;min-height:32px!important;max-height:32px!important;height:32px!important;overflow:hidden!important;color:transparent!important;text-shadow:none!important;text-indent:-9999px!important;pointer-events:none!important;user-select:none!important;font-family:Inter,system-ui,-apple-system,sans-serif!important;font-size:14px!important;font-style:normal!important;font-weight:400!important;line-height:1.55!important;letter-spacing:normal!important;white-space:nowrap!important;padding:7px 14px!important;border:1px solid transparent!important;anchor-name:--j-post-actions-1!important\" aria-hidden=\"true\">Actions</span>"
            ),
            "the shared header must reserve the protected Actions footprint: {html}"
        );
    }

    #[test]
    fn local_body_has_semantic_hero_topbar_signin_and_posts() {
        let html = body(&PageSeed::SiteTimeline {
            identity: site_identity(),
            registration_policy: common::registration::RegistrationPolicy::Open,
            order: common::seed::TimelineOrder::Newest,
            page: one_post_page(),
        })
        .into_string();
        assert!(html.contains("<h1>Jaunder</h1>"), "{html}");
        assert!(
            html.contains("<a href=\"/login\" class=\"j-btn j-anon-only\">Sign in</a>"),
            "{html}"
        );
        assert!(
            html.contains(
                "<a href=\"/register\" class=\"j-btn is-primary j-anon-only\">Register</a>"
            ),
            "{html}"
        );
        assert_eq!(
            html.matches("data-jaunder-part=\"hero\"").count(),
            1,
            "{html}"
        );
        let signin = html.find("href=\"/login\"").expect("sign in action");
        let register = html.find("href=\"/register\"").expect("register action");
        let control = html
            .find("data-jaunder-part=\"timeline-order\"")
            .expect("order control");
        let end_masthead = html.find("</header>").expect("masthead close");
        assert!(
            signin < register && register < control && control < end_masthead,
            "Local actions and order control stay together in masthead order: {html}"
        );
        assert!(
            html.contains("<div class=\"j-scroll\"><div data-jaunder-part=\"post-list\""),
            "the timeline begins with posts, not a separate order row: {html}"
        );
        assert!(
            html.contains("aria-label=\"Newest first; show oldest first\""),
            "{html}"
        );
    }

    #[test]
    fn load_more_button_rendered_only_when_has_more() {
        let mut page = one_post_page();
        page.has_more = true;
        let with = body(&PageSeed::SiteTimeline {
            identity: site_identity(),
            registration_policy: common::registration::RegistrationPolicy::Open,
            order: common::seed::TimelineOrder::Newest,
            page,
        })
        .into_string();
        assert!(
            with.contains("<button data-jaunder-part=\"continuation\">Load more</button>"),
            "{with}"
        );

        let without = body(&PageSeed::SiteTimeline {
            identity: site_identity(),
            registration_policy: common::registration::RegistrationPolicy::Open,
            order: common::seed::TimelineOrder::Newest,
            page: one_post_page(),
        })
        .into_string();
        assert!(!without.contains("Load more"), "{without}");
    }

    #[test]
    fn style_contract_hooks_preserve_route_presence_and_post_landmarks() {
        let timeline = body(&PageSeed::SiteTimeline {
            identity: site_identity(),
            registration_policy: common::registration::RegistrationPolicy::Open,
            order: common::seed::TimelineOrder::Newest,
            page: one_post_page(),
        })
        .into_string();
        for hook in [
            "masthead",
            "site-title",
            "timeline-order",
            "post",
            "post-header",
            "author-name",
            "author-handle",
            "published-time",
            "post-title",
            "post-summary",
            "post-body",
            "post-footer",
        ] {
            assert!(
                timeline.contains(&format!("data-jaunder-part=\"{hook}\"")),
                "missing {hook}: {timeline}"
            );
        }
        assert_eq!(
            timeline.matches("data-jaunder-part=\"post-list\"").count(),
            1
        );
        assert!(
            !timeline.contains("style=\"min-width:0;display:flex;gap:8px;align-items:flex-start\"")
                && !timeline.contains("style=\"flex:1;min-width:0\""),
            "post layout must be CSS-owned: {timeline}"
        );

        let permalink = body(&PageSeed::Permalink(Box::new(sample_post()))).into_string();
        assert!(
            !permalink.contains("data-jaunder-part=\"post-list\""),
            "{permalink}"
        );
        assert_eq!(
            permalink.matches("data-jaunder-part=\"masthead\"").count(),
            1
        );
        assert_eq!(
            permalink
                .matches("data-jaunder-part=\"site-title\"")
                .count(),
            1
        );
        assert!(permalink.contains("<article class=\"j-post\" data-jaunder-part=\"post\">"));
    }

    #[test]
    fn timeline_page_empty_states_differ_by_route() {
        let empty = Page {
            posts: vec![],
            next_cursor: None,
            has_more: false,
        };
        let profile = body(&PageSeed::Profile {
            username: parse_username("bob"),
            order: common::seed::TimelineOrder::Newest,
            page: empty.clone(),
        })
        .into_string();
        assert!(profile.contains("<p>No posts yet.</p>"), "{profile}");
        let tag = body(&PageSeed::SiteTag {
            tag: "rust".parse().unwrap(),
            order: common::seed::TimelineOrder::Newest,
            page: empty,
        })
        .into_string();
        assert!(tag.contains("<p>No posts with this tag yet.</p>"), "{tag}");
    }

    #[test]
    fn permalink_body_has_masthead_and_wraps_article_in_page() {
        let html = body(&PageSeed::Permalink(Box::new(sample_post()))).into_string();
        assert!(
            html.contains("j-topbar"),
            "permalink needs masthead: {html}"
        );
        assert!(
            html.contains(
                "<div class=\"j-scroll\"><div class=\"j-page\"><article class=\"j-post\" data-jaunder-part=\"post\">"
            ),
            "{html}"
        );
    }

    #[test]
    fn body_permalink_falls_back_to_created_at_when_unpublished() {
        let mut post = sample_post();
        post.post.published_at = None;
        post.post.permalink = None;
        let html = body(&PageSeed::Permalink(Box::new(post))).into_string();
        // The time is formatted (mirroring the reactive `format_post_time`), not raw.
        assert!(html.contains("2026-01-02 03:04"), "{html}");
    }

    #[test]
    fn public_post_footer_renders_exact_escaped_declaration_and_links_only_cc_label() {
        let mut post = sample_post();
        post.post.display_name = Some(parse_display_name("Ada <&>"));
        post.post.content_license = Some(common::content_license::ContentLicense::CcBy4_0);
        let html = permalink_article(&post.post).into_string();

        let declaration = copyright_declaration(
            &common::copyright_declaration::CopyrightDeclaration::for_post(
                post.post.published_at.unwrap(),
                post.post.display_name.as_ref(),
                &post.post.username,
                post.post.content_license.unwrap(),
            ),
        )
        .into_string();
        assert_eq!(
            declaration,
            "<span>© 2026 Ada &lt;&amp;&gt; · <a href=\"https://creativecommons.org/licenses/by/4.0/\" rel=\"license\">CC BY 4.0</a></span>"
        );
        assert!(html.contains(&declaration), "{html}");
        let tags = html
            .find("data-jaunder-part=\"tag-list\"")
            .expect("tag list");
        let declaration = html.find("© 2026 Ada").expect("declaration");
        assert!(
            tags < declaration,
            "tags must retain footer source order: {html}"
        );
        assert_eq!(html.matches("rel=\"license\"").count(), 1, "{html}");
    }

    #[test]
    fn public_post_footer_falls_back_to_username_and_does_not_link_rights_statement() {
        let mut post = sample_post();
        post.post.content_license =
            Some(common::content_license::ContentLicense::AllRightsReserved);
        let html = permalink_article(&post.post).into_string();

        assert!(
            html.contains("© 2026 alice · All Rights Reserved"),
            "{html}"
        );
        assert!(!html.contains("rel=\"license\""), "{html}");
    }

    #[test]
    fn public_post_footer_uses_publication_year_not_creation_year() {
        let mut post = sample_post();
        post.post.published_at = Some(parse_utc_instant("2017-05-16T15:41:00Z"));
        post.post.content_license =
            Some(common::content_license::ContentLicense::AllRightsReserved);
        let html = permalink_article(&post.post).into_string();

        assert!(
            html.contains("© 2017 alice · All Rights Reserved"),
            "{html}"
        );
        assert!(!html.contains("© 2026"), "{html}");
    }

    #[test]
    fn author_only_draft_omits_the_public_declaration() {
        let mut post = sample_post();
        post.post.published_at = None;
        post.post.permalink = None;
        assert!(post.post.content_license.is_none());
        let html = permalink_article(&post.post).into_string();
        assert!(!html.contains("© "), "{html}");
    }

    #[test]
    fn public_declaration_coincides_between_projector_and_reactive_content() {
        let mut post = sample_post();
        post.post.content_license = Some(common::content_license::ContentLicense::CcBySa4_0);
        let ctx = TagCtx::ForUser(post.post.username.clone());
        let view = PostView {
            post_id: post.post.post_id,
            username: &post.post.username,
            display_name: post.post.display_name.as_ref(),
            content_license: post.post.content_license,
            published_at: post.post.published_at,
            rendered_title: post.post.rendered_title.as_ref(),
            banner: None,
            summary: post.post.summary.as_ref(),
            rendered_html: &post.post.rendered_html,
            time: "2026-01-02 03:04",
            permalink: post.post.permalink.as_ref(),
            tags: &post.post.tags,
            tag_ctx: &ctx,
        };
        let content = post_content(&view).into_string();
        assert!(
            post_inner(&view).as_str().contains(&content),
            "projector and reactive content must share declaration markup: {content}"
        );
    }

    #[test]
    fn post_content_always_shows_the_header_time() {
        // Viewer-independent (#181, ADR-0044 D4): the timestamp stays in the header
        // for every viewer, so the owner's own Post content coincides with the
        // projector's anonymous paint (the Actions disclosure is purely additive).
        let ctx = TagCtx::SiteWide;
        let author = parse_username("bob");
        let body = common::test_support::rendered_html("<p>b</p>");
        let view = PostView {
            post_id: PostId::from(7),
            username: &author,
            display_name: None,
            content_license: None,
            published_at: Some(parse_utc_instant("2026-01-01T00:00:00Z")),
            rendered_title: None,
            banner: None,
            summary: None,
            rendered_html: &body,
            time: "2026-01-01 00:00",
            permalink: None,
            tags: &[],
            tag_ctx: &ctx,
        };
        assert!(
            post_content(&view)
                .as_str()
                .contains("<time class=\"j-post-time\" data-jaunder-part=\"published-time\">2026-01-01 00:00</time>")
        );
    }

    #[test]
    fn post_content_renders_persisted_title_without_permalink() {
        let ctx = TagCtx::SiteWide;
        let author = parse_username("bob");
        let body = common::test_support::rendered_html("<p>b</p>");
        let title: RenderedPostTitle = common::test_support::rendered_post_title("Draft title");
        let view = PostView {
            post_id: PostId::from(7),
            username: &author,
            display_name: None,
            content_license: None,
            published_at: Some(parse_utc_instant("2026-01-01T00:00:00Z")),
            rendered_title: Some(&title),
            banner: None,
            summary: None,
            rendered_html: &body,
            time: "2026-01-01 00:00",
            permalink: None,
            tags: &[],
            tag_ctx: &ctx,
        };
        let html = post_content(&view).into_string();
        assert!(
            html.contains(
                "<h2 class=\"j-post-title\" data-jaunder-part=\"post-title\">Draft title</h2>"
            ),
            "{html}"
        );
        assert!(
            !html.contains("<h2 class=\"j-post-title\" data-jaunder-part=\"post-title\"><a "),
            "{html}"
        );
    }

    #[test]
    fn post_heading_emits_trusted_server_markup_inside_permalink() {
        let title: RenderedPostTitle = common::test_support::rendered_post_title(
            "<strong>Bold</strong> &amp; <em>emphasis</em><br><code>code</code>",
        );
        assert_eq!(
            post_heading(Some(&title), Some(&parse_root_relative_url("/~bob/x"))).into_string(),
            "<h2 class=\"j-post-title\" data-jaunder-part=\"post-title\"><a href=\"/~bob/x\"><strong>Bold</strong> &amp; <em>emphasis</em><br><code>code</code></a></h2>"
        );
    }

    #[test]
    fn post_heading_omits_empty_and_titleless_fragments() {
        let empty: RenderedPostTitle = common::test_support::rendered_post_title("");
        assert_eq!(post_heading(Some(&empty), None), "");
        assert_eq!(post_heading(None, None), "");
    }

    #[test]
    fn post_heading_links_titleless_posts_to_their_permalink() {
        assert_eq!(
            post_heading(None, Some(&parse_root_relative_url("/~bob/x"))).into_string(),
            "<h2 class=\"j-post-title\" data-jaunder-part=\"post-title\"><a href=\"/~bob/x\" aria-label=\"Permalink\">#</a></h2>"
        );
    }

    #[test]
    fn content_free_authored_title_links_to_its_permalink() {
        let authored: common::post_title::PostTitle = "<br>".parse().unwrap();
        let rendered = host::render::render_title(&authored, &common::render::PostFormat::Html);
        assert_eq!(rendered.as_ref(), "");
        assert_eq!(
            post_heading(Some(&rendered), Some(&parse_root_relative_url("/~bob/x"))).into_string(),
            "<h2 class=\"j-post-title\" data-jaunder-part=\"post-title\"><a href=\"/~bob/x\" aria-label=\"Permalink\">#</a></h2>"
        );
    }

    #[test]
    fn post_content_renders_draft_banner_when_present() {
        let ctx = TagCtx::SiteWide;
        let author = parse_username("bob");
        let body = common::test_support::rendered_html("<p>b</p>");
        let summary = parse_post_summary("An excerpt");
        let view = PostView {
            post_id: PostId::from(7),
            username: &author,
            display_name: None,
            content_license: None,
            published_at: Some(parse_utc_instant("2026-01-01T00:00:00Z")),
            rendered_title: None,
            banner: Some("Draft - visible only to you"),
            summary: Some(&summary),
            rendered_html: &body,
            time: "2026-01-01 00:00",
            permalink: None,
            tags: &[],
            tag_ctx: &ctx,
        };
        let html = post_content(&view).into_string();
        assert!(
            html.contains("<p class=\"draft-banner\">Draft - visible only to you</p>"),
            "{html}"
        );
        assert!(
            html.contains(
                "<p class=\"j-post-summary\" data-jaunder-part=\"post-summary\">An excerpt</p>"
            ),
            "{html}"
        );
    }

    #[test]
    fn post_article_wraps_inner_in_j_post_article() {
        let ctx = TagCtx::SiteWide;
        let author = parse_username("bob");
        let body = common::test_support::rendered_html("<p>b</p>");
        let title: RenderedPostTitle = common::test_support::rendered_post_title("T");
        let view = PostView {
            post_id: PostId::from(7),
            username: &author,
            display_name: None,
            content_license: None,
            published_at: Some(parse_utc_instant("2026-01-01T00:00:00Z")),
            rendered_title: Some(&title),
            banner: None,
            summary: None,
            rendered_html: &body,
            time: "2026-01-01 00:00",
            permalink: Some(&parse_root_relative_url("/~bob/x")),
            tags: &[],
            tag_ctx: &ctx,
        };
        let html = render_post_article(&view).into_string();
        assert!(
            html.starts_with("<article class=\"j-post\" data-jaunder-part=\"post\">"),
            "{html}"
        );
        assert!(html.ends_with("</article>"), "{html}");
        // Title links to the permalink, mirroring `PostDisplay`.
        assert!(
            html.contains("<h2 class=\"j-post-title\" data-jaunder-part=\"post-title\"><a href=\"/~bob/x\">T</a></h2>"),
            "{html}"
        );
        assert!(
            html.contains("<time class=\"j-post-time\" data-jaunder-part=\"published-time\">2026-01-01 00:00</time>"),
            "{html}"
        );
    }
}
