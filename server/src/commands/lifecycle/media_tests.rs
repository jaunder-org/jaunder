//! A deleted Media Record's file, from the delete that enqueues its reclaim to
//! the job runner that the server composes, with only the clock replaced.

use std::path::PathBuf;

use common::media::MediaRef;
use rstest::*;
use rstest_reuse::*;
use storage::{
    ReclaimUnlinkGate, TryDeleteOutcome,
    job_queue::{FailureClass, JobAttempts, JobKind, Selection},
    media_jobs::MediaReclaim,
    test_support::{Backend, SeedUser, backends, confirmed, job_selection, seed_media},
};

use super::{job_world::World, *};

/// A Media Record whose file is stored, deleted by its owner.
async fn deleted_media(world: &World) -> (MediaRef, PathBuf) {
    let env = &world.jobs.env;
    let owner = SeedUser::new().seed(env.users(), env.write_scope()).await;
    let media = seed_media(
        env.media(),
        env.write_scope(),
        owner.user_id,
        "reclaimed.jpg",
    )
    .await;
    let path = file_path(world, &media);
    fs::create_dir_all(path.parent().expect("hash directory")).expect("hash directory");
    fs::write(&path, b"bytes").expect("stored file");
    let deleted = world
        .media_manager()
        .delete_media(owner.user_id, &media, false)
        .await
        .expect("delete");
    assert_eq!(confirmed(deleted.into_outcome()), TryDeleteOutcome::Deleted);
    assert!(path.exists(), "the delete leaves the unlink to its job");
    (media, path)
}

fn file_path(world: &World, media: &MediaRef) -> PathBuf {
    world.args.storage_path.join("media").join(media.path())
}

/// Runs one reclaim attempt through the server's runner as of `clock`.
async fn attempt(world: &World, clock: fn() -> UtcInstant) {
    let gate = Arc::new(ReclaimUnlinkGate::new());
    let manager = world
        .media_manager()
        .with_reclaim_unlink_gate_for_test(Arc::clone(&gate));
    let guard = world.start_without_mail(manager, clock);
    gate.wait_until_unlink().await;
    gate.release();
    guard.shutdown().await;
}

/// Puts a directory where the file is, so that it cannot be unlinked.
fn obstruct(path: &Path) {
    fs::remove_file(path).expect("remove file");
    fs::create_dir(path).expect("obstruct");
}

fn clear(path: &Path) {
    fs::remove_dir(path).expect("clear");
    fs::write(path, b"bytes").expect("stored file");
}

fn after_first_backoff() -> UtcInstant {
    UtcInstant::now()
        .checked_add(Duration::from_secs(31))
        .expect("instant")
}

/// Seven hours on, when the lease of each of the six attempts that the
/// dead-letter test claims an hour apart has lapsed, so the runner's attempt is
/// its seventh and last.
fn at_last_attempt() -> UtcInstant {
    UtcInstant::now()
        .checked_add(Duration::from_hours(7))
        .expect("instant")
}

async fn count(world: &World, query: &'static str) -> i64 {
    let pool = world.jobs.env.base.pool();
    pool.scalar_i64(query).await.expect("count jobs")
}

/// A stopped server leaves the reclaim pending, and the next one performs it,
/// whether or not the file is still there.
#[apply(backends)]
#[tokio::test]
async fn a_reclaim_left_by_a_stopped_server_removes_the_file(
    #[case] backend: Backend,
    #[values(false, true)] already_gone: bool,
) {
    let world = World::new(backend).await;
    let (_, path) = deleted_media(&world).await;
    assert_eq!(world.jobs.stored().await, 1);
    if already_gone {
        fs::remove_file(&path).expect("remove file");
    }

    attempt(&world, UtcInstant::now).await;

    assert!(!path.exists());
    assert_eq!(world.jobs.stored().await, 0);
}

#[apply(backends)]
#[tokio::test]
async fn a_file_that_cannot_be_removed_is_retried_until_it_can(#[case] backend: Backend) {
    let world = World::new(backend).await;
    let (_, path) = deleted_media(&world).await;
    obstruct(&path);

    attempt(&world, UtcInstant::now).await;
    let retried = "SELECT COUNT(*) FROM job_queue WHERE status = 'pending' \
                   AND failure = 'internal' AND attempts = 1";
    assert_eq!(count(&world, retried).await, 1);
    assert!(path.is_dir());

    clear(&path);
    attempt(&world, after_first_backoff).await;
    assert!(!path.exists());
    assert_eq!(world.jobs.stored().await, 0);
}

#[apply(backends)]
#[tokio::test]
async fn a_reclaim_out_of_attempts_is_a_dead_letter_naming_the_file_until_redriven(
    #[case] backend: Backend,
) {
    let world = World::new(backend).await;
    let (_, path) = deleted_media(&world).await;
    obstruct(&path);
    // Six attempts that the process did not survive, an hour apart.
    let selection = Selection {
        attempt_budget: JobAttempts::saturating(7),
        ..job_selection::<MediaReclaim>()
    };
    for hours in 1..=6 {
        let at = UtcInstant::now()
            .checked_add(Duration::from_hours(hours))
            .expect("instant");
        let claimed = world.jobs.claim(vec![selection.clone()], 1, at).await;
        assert_eq!(claimed.len(), 1);
    }

    attempt(&world, at_last_attempt).await;
    let dead = world.jobs.dead().await;
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].kind, JobKind::of::<MediaReclaim>());
    assert_eq!(dead[0].failure, Some(FailureClass::Internal));
    let diagnostic = dead[0].diagnostic.as_ref().expect("diagnosed").as_str();
    let named = path.display().to_string();
    assert!(diagnostic.contains(&named), "{diagnostic}");

    clear(&path);
    world.redrive(&[dead[0].id]).await.expect("redrive");
    attempt(&world, UtcInstant::now).await;
    assert!(!path.exists());
    assert_eq!(world.jobs.stored().await, 0);
}
