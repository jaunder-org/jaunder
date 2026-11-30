//! One claimed feed group's effects, performed for the application core.
//!
//! The session keeps what cannot be plain data: the publisher snapshot, the
//! rendered row and the publisher gate's guard. Dropping it releases the gate.

use std::{collections::VecDeque, sync::Arc, time::Duration};

use application::{
    Application, Core, Effect, Event, Progress,
    feed_publication::{Fence, Group, Phase, Publisher, Row, Status},
};
use common::{
    tagged_url::{self, FeedUrl, HubUrl},
    time::UtcInstant,
};
use host::feed::FeedPath;
use rstest::*;
use rstest_reuse::*;
use storage::{
    CacheCommitOutcome, FeedCacheRow, PublisherSnapshot,
    test_support::{Backend, TestEnv, backends, fp, run_confirmed},
};
use tokio::{sync::Notify, time};

use super::regenerate;
use crate::{
    publisher::{PublisherFinalizationGuard, PublisherService},
    websub::{WebSubClient, WebSubError},
};

struct Session<'env> {
    env: &'env TestEnv,
    publisher: Arc<PublisherService>,
    websub: Arc<dyn WebSubClient>,
    path: FeedPath,
    snapshot: Option<PublisherSnapshot>,
    row: Option<FeedCacheRow>,
    guard: Option<PublisherFinalizationGuard>,
}

impl Session<'_> {
    async fn run(mut self, group: Group) -> Progress {
        let core = Core::<Application>::new();
        let mut queue: VecDeque<Effect> = core
            .process_event(Event::PublishFeedGroup(group))
            .into_iter()
            .collect();
        while let Some(effect) = queue.pop_front() {
            queue.extend(self.perform(&core, effect).await);
        }
        core.view()
    }

    fn snapshot(&self) -> &PublisherSnapshot {
        self.snapshot.as_ref().expect("snapshot is read first")
    }

    async fn perform(&mut self, core: &Core<Application>, effect: Effect) -> Vec<Effect> {
        let answered = match effect {
            Effect::ReadPublisher(mut request) => {
                let snapshot = self.publisher.snapshot().await.expect("snapshot");
                let publisher = Publisher {
                    has_hub: snapshot.feeds.websub_hub_url.is_some(),
                    has_base_url: snapshot.identity.base_url.is_some(),
                };
                self.snapshot = Some(snapshot);
                core.resolve(&mut request, Ok(publisher))
            }
            Effect::RenderFeed(mut request) => {
                let posts = self.env.posts();
                let row =
                    regenerate::render(self.snapshot(), posts.as_ref(), self.path.clone()).await;
                self.row = Some(row.expect("render"));
                core.resolve(&mut request, Ok(()))
            }
            Effect::AcquireGate(mut request) => {
                self.guard = Some(self.publisher.finalization_guard().await.expect("gate"));
                core.resolve(&mut request, Ok(()))
            }
            Effect::CommitCache(mut request) => {
                let generation = self.snapshot().generation;
                let row = self.row.take().expect("row is rendered before the commit");
                let guard = self.guard.as_ref().expect("gate is held for the commit");
                let outcome = guard.commit_cache(generation, row).await.expect("commit");
                assert!(matches!(outcome, CacheCommitOutcome::Committed(_)));
                core.resolve(&mut request, Ok(Fence::Current))
            }
            Effect::Ping(mut request) => {
                let snapshot = self.snapshot();
                let hub = snapshot.feeds.websub_hub_url.as_ref().expect("hub");
                let base = snapshot.identity.base_url.as_ref().expect("base URL");
                let feed: FeedUrl = tagged_url::compose(base, &self.path);
                self.websub.send_publish(hub, &feed).await.expect("ping");
                core.resolve(&mut request, Ok(()))
            }
            Effect::Record(_) => return Vec::new(),
            Effect::WriteStatus(mut request) => {
                let events = self.env.feed_events();
                let scope = self.env.write_scope();
                match &request.operation.0 {
                    Status::Regenerated(ids) => {
                        let ids = ids.clone();
                        run_confirmed(&scope, "mark regenerated", move |tx| {
                            Box::pin(async move { events.mark_regenerated(tx, &ids).await })
                        })
                        .await;
                    }
                    Status::Pinged(ids) => {
                        let (ids, now) = (ids.clone(), UtcInstant::now());
                        run_confirmed(&scope, "mark pinged", move |tx| {
                            Box::pin(async move { events.mark_pinged(tx, &ids, now).await })
                        })
                        .await;
                    }
                    _ => unreachable!("a successful group is regenerated, then pinged"),
                }
                core.resolve(&mut request, Ok(()))
            }
            Effect::ReadCachedFeed(_) | Effect::CheckGeneration(_) => {
                unreachable!("a regenerating group renders and commits")
            }
        };
        answered.expect("answered once").into_iter().collect()
    }
}

/// Holds each ping open until released.
#[derive(Default)]
struct HeldWebSubClient {
    started: Notify,
    release: Notify,
}

#[async_trait::async_trait]
impl WebSubClient for HeldWebSubClient {
    async fn send_publish(&self, _hub: &HubUrl, _feed: &FeedUrl) -> Result<(), WebSubError> {
        self.started.notify_one();
        self.release.notified().await;
        Ok(())
    }
}

#[apply(backends)]
#[tokio::test]
async fn hub_change_waits_for_the_ping_of_a_core_driven_group(#[case] backend: Backend) {
    let env = backend.setup().await;
    let publisher = Arc::new(PublisherService::new(
        env.base.path().to_path_buf(),
        env.publisher(),
        env.write_scope(),
    ));
    let hub: HubUrl = "https://hub.example.test/".parse().expect("valid hub URL");
    publisher.mutate_hub(Some(&hub)).await.expect("set hub");
    let path = fp("/feed.rss");
    let (events, queued) = (env.feed_events(), path.clone());
    let id = run_confirmed(&env.write_scope(), "enqueue", move |tx| {
        Box::pin(async move { events.enqueue(tx, &queued).await })
    })
    .await;
    let websub = Arc::new(HeldWebSubClient::default());
    let session = Session {
        env: &env,
        publisher: Arc::clone(&publisher),
        websub: Arc::clone(&websub) as Arc<dyn WebSubClient>,
        path: path.clone(),
        snapshot: None,
        row: None,
        guard: None,
    };

    let group = Group {
        rows: vec![Row {
            id,
            phase: Phase::Regeneration,
            regeneration_attempts: 0,
            publication_attempts: 0,
        }],
    };
    let during_ping = async {
        websub.started.notified().await;
        assert!(
            env.feed_cache().get(&path).await.expect("read").is_some(),
            "the cache is committed before the ping"
        );
        let changer = Arc::clone(&publisher);
        let mut change = tokio::spawn(async move { changer.mutate_hub(None).await });
        assert!(
            time::timeout(Duration::from_millis(200), &mut change)
                .await
                .is_err(),
            "the hub change waits while the ping is open"
        );
        websub.release.notify_one();
        change
            .await
            .expect("join")
            .expect("hub change succeeds after the ping");
    };
    let (progress, ()) = tokio::join!(session.run(group), during_ping);
    assert_eq!(progress, Progress::Finished);
    assert!(
        publisher
            .snapshot()
            .await
            .expect("snapshot")
            .feeds
            .websub_hub_url
            .is_none()
    );
}
