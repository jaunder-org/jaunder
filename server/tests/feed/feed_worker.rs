use std::sync::Arc;

use common::{test_support::parse_etag, time::UtcInstant, visibility::AudienceTarget};
use jaunder::feed::worker::FeedWorker;
use jiff::{Span, Timestamp, ToSpan};
use rstest::*;
use rstest_reuse::*;
use storage::{
    feed_jobs::FeedRegeneration,
    test_support::{
        Backend, SeedFeedCache, SeedRawPost, SeedUser, TestEnv, backends, fp, pending_keys,
    },
};

fn fixed_instant(value: &str) -> UtcInstant {
    UtcInstant::try_from(value.parse::<Timestamp>().expect("fixed test instant"))
        .expect("test instant is within application bounds")
}

fn add(instant: UtcInstant, span: Span) -> UtcInstant {
    UtcInstant::try_from(
        instant
            .value()
            .checked_add(span)
            .expect("fixture is within Timestamp range"),
    )
    .expect("test instant is within application bounds")
}

fn worker(env: &TestEnv) -> FeedWorker {
    FeedWorker::new(env.posts(), env.jobs(), env.write_scope())
}

/// The feeds whose regeneration is pending.
async fn pending(env: &TestEnv) -> Vec<String> {
    pending_keys::<FeedRegeneration>(env).await
}

/// A site feed cached at `t0`, before the posts that go live after it.
async fn cache_site_feed(env: &TestEnv, t0: UtcInstant) {
    SeedFeedCache::new(fp("/feed.atom"))
        .body("stale".to_owned())
        .etag(parse_etag("\"etag\""))
        .representation_modified_at(t0)
        .generated_at(t0)
        .seed(env.feed_cache(), env.write_scope())
        .await;
}

/// Restart-straddle (the centerpiece): a future-dated post goes live while the
/// worker is down. On the worker's first `go_live_pass` (`last_tick` == None) the
/// startup catch-up must enqueue the regeneration of the cached feed whose
/// surface gained a live post newer than its `generated_at`.
#[apply(backends)]
#[tokio::test]
async fn startup_catchup_regenerates_feed_for_go_live_while_down(#[case] backend: Backend) {
    let env = backend.setup().await;
    let user = SeedUser::new()
        .seed(Arc::clone(&env.users()), env.write_scope())
        .await;
    let t0 = fixed_instant("2026-06-26T10:00:00Z");
    cache_site_feed(&env, t0).await;
    // A post that went live at t1 > t0 while the worker was "down".
    let t1 = add(t0, 1.hour());
    SeedRawPost::new(user.user_id)
        .published_at(t1)
        .seed(Arc::clone(&env.posts()), env.write_scope())
        .await;

    // Restart: first go-live pass at t2 > t1 (last_tick == None => catch-up).
    worker(&env)
        .go_live_pass(add(t1, 1.hour()))
        .await
        .expect("go-live pass");

    let pending = pending(&env).await;
    assert!(
        pending.iter().any(|path| path == "/feed.atom"),
        "startup catch-up must enqueue the stale site feed: {pending:?}"
    );
}

#[apply(backends)]
#[tokio::test]
async fn startup_catchup_ignores_nonpublic_posts(#[case] backend: Backend) {
    let env = backend.setup().await;
    let user = SeedUser::new()
        .seed(Arc::clone(&env.users()), env.write_scope())
        .await;
    let t0 = fixed_instant("2026-06-26T10:00:00Z");
    cache_site_feed(&env, t0).await;
    let go_live = add(t0, 1.hour());
    SeedRawPost::new(user.user_id)
        .published_at(go_live)
        .audiences(vec![AudienceTarget::Private])
        .seed(env.posts(), env.write_scope())
        .await;

    worker(&env)
        .go_live_pass(add(go_live, 1.hour()))
        .await
        .expect("go-live pass");

    let pending = pending(&env).await;
    assert!(
        pending.is_empty(),
        "restart catch-up must ignore non-Public Posts: {pending:?}"
    );
}

/// Steady state: once seeded, each pass enqueues the author's feed surfaces for
/// every post that crossed into "live" within the `(last_tick, now]` window.
#[apply(backends)]
#[tokio::test]
async fn steady_state_window_enqueues_newly_live_posts(#[case] backend: Backend) {
    let env = backend.setup().await;
    let worker = worker(&env);
    let user = SeedUser::new()
        .seed(Arc::clone(&env.users()), env.write_scope())
        .await;

    // First pass seeds last_tick = t0 (startup branch; nothing cached/live).
    let t0 = fixed_instant("2026-06-26T10:00:00Z");
    worker.go_live_pass(t0).await.expect("seed last_tick");

    // A post that goes live between t0 and t1.
    let go_live = add(t0, 30.minute());
    SeedRawPost::new(user.user_id)
        .published_at(go_live)
        .seed(Arc::clone(&env.posts()), env.write_scope())
        .await;
    let private_user = SeedUser::new()
        .seed(Arc::clone(&env.users()), env.write_scope())
        .await;
    SeedRawPost::new(private_user.user_id)
        .published_at(go_live)
        .audiences(vec![AudienceTarget::Private])
        .seed(env.posts(), env.write_scope())
        .await;

    worker
        .go_live_pass(add(t0, 1.hour()))
        .await
        .expect("window pass");

    let urls = pending(&env).await;
    assert!(
        urls.iter().any(|url| url.contains(&*user.username)),
        "the author's feeds must be enqueued on go-live: {urls:?}"
    );
    assert!(
        urls.iter().any(|url| url == "/feed.atom"),
        "the site feed must be enqueued on go-live: {urls:?}"
    );
    assert!(
        urls.iter()
            .all(|url| !url.contains(&*private_user.username)),
        "the non-Public author's feeds must not be enqueued: {urls:?}"
    );
}
