use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use common::{
    media::MediaSource,
    test_support::{parse_content_hash, parse_filename},
    time::UtcInstant,
};
use rstest::*;
use rstest_reuse::*;
use sqlx::Error::PoolClosed;
use storage::{
    ReclaimUnlinkGate, TryDeleteOutcome,
    job_queue::{JobKind, Selection},
    test_support::{
        Backend, SeedUser, backends, confirmed, job_queue::Fixture, job_selection, seed_media,
    },
};

use super::*;
use crate::job_queue::{
    Registration,
    test_support::{media_manager, redrive, start},
};

const MEDIA_PATH: &str =
    "upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/photo.jpg";

#[test]
fn a_reclaim_is_retried_for_about_nine_hours() {
    let schedule = MediaReclaimHandler::SCHEDULE;
    let seconds = |wait: Duration| wait.as_secs();
    assert_eq!(seconds(schedule.first), 30);
    let rest: Vec<_> = schedule.rest.iter().copied().map(seconds).collect();
    assert_eq!(rest, [120, 600, 1800, 7200, 21600]);
}

#[test]
fn each_reclaim_result_ends_its_job_as_agreed() {
    let media = MediaRef {
        source: MediaSource::Upload,
        sha256: parse_content_hash(
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        filename: parse_filename("photo.jpg"),
    };
    let attempt_result = |reclaimed| attempt_result(&media, reclaimed);
    for done in [
        MediaReclaimOutcome::Unlinked,
        MediaReclaimOutcome::AlreadyGone,
        MediaReclaimOutcome::Kept,
    ] {
        assert_eq!(attempt_result(Ok(done)), Ok(()));
    }
    let unresolved = attempt_result(Ok(MediaReclaimOutcome::Unresolved)).expect_err("retried");
    assert_eq!(unresolved.class, FailureClass::Transient);
    assert!(!unresolved.is_terminal());
    assert!(
        unresolved
            .diagnostic
            .expect("diagnosed")
            .as_str()
            .contains(MEDIA_PATH)
    );

    let blocked = MediaReclaimError::Io {
        path: PathBuf::from("/srv/media").join(MEDIA_PATH),
        source: io::Error::from(io::ErrorKind::IsADirectory),
    };
    let failure = attempt_result(Err(blocked)).expect_err("retried");
    assert_eq!(failure.class, FailureClass::Internal);
    assert!(!failure.is_terminal());
    let diagnostic = failure.diagnostic.expect("diagnosed");
    assert!(diagnostic.as_str().contains(MEDIA_PATH));
    assert!(
        diagnostic
            .as_str()
            .contains(&io::Error::from(io::ErrorKind::IsADirectory).to_string())
    );

    let failure = attempt_result(Err(MediaReclaimError::Storage(PoolClosed))).expect_err("retried");
    assert_eq!(failure.class, FailureClass::Storage);
    assert!(!failure.is_terminal());
    let diagnostic = failure.diagnostic.expect("diagnosed");
    assert!(diagnostic.as_str().contains(MEDIA_PATH));
    assert!(diagnostic.as_str().contains(&PoolClosed.to_string()));
}

/// A Media Record whose file is stored, deleted by its owner.
async fn deleted_media(jobs: &Fixture) -> PathBuf {
    let env = &jobs.env;
    let owner = SeedUser::new().seed(env.users(), env.write_scope()).await;
    let media = seed_media(
        env.media(),
        env.write_scope(),
        owner.user_id,
        "reclaimed.jpg",
    )
    .await;
    let path = env.base.path().join("media").join(media.path());
    fs::create_dir_all(path.parent().expect("hash directory")).expect("hash directory");
    fs::write(&path, b"bytes").expect("stored file");
    let deleted = media_manager(env)
        .delete_media(owner.user_id, &media, false)
        .await
        .expect("delete");
    assert_eq!(confirmed(deleted.into_outcome()), TryDeleteOutcome::Deleted);
    assert!(path.exists(), "the delete leaves the unlink to its job");
    path
}

/// Runs one reclaim attempt through a runner as of `clock`.
async fn attempt(jobs: &Fixture, clock: fn() -> UtcInstant) {
    let gate = Arc::new(ReclaimUnlinkGate::new());
    let manager = media_manager(&jobs.env).with_reclaim_unlink_gate_for_test(Arc::clone(&gate));
    let handler = MediaReclaimHandler::new(Arc::new(manager));
    let guard = start(jobs, vec![Registration::new(Arc::new(handler))], clock);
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
    let wait = MediaReclaimHandler::SCHEDULE.first + Duration::from_secs(1);
    UtcInstant::now().checked_add(wait).expect("instant")
}

/// The reclaim's attempt budget, as a count of attempts.
fn budget() -> u64 {
    let budget = MediaReclaimHandler::SCHEDULE.attempt_budget().value();
    u64::try_from(budget).expect("a positive budget")
}

/// `hours` hours on. Attempts claimed an hour apart each find the one before
/// it lapsed.
fn hours_on(hours: u64) -> UtcInstant {
    let wait = Duration::from_hours(hours);
    UtcInstant::now().checked_add(wait).expect("instant")
}

/// When the runner's attempt is the last of the budget, after the dead-letter
/// test has claimed the others an hour apart.
fn at_last_attempt() -> UtcInstant {
    hours_on(budget())
}

async fn count(jobs: &Fixture, query: &'static str) -> i64 {
    let pool = jobs.env.base.pool();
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
    let jobs = Fixture::new(backend).await;
    let path = deleted_media(&jobs).await;
    assert_eq!(jobs.stored().await, 1);
    if already_gone {
        fs::remove_file(&path).expect("remove file");
    }

    attempt(&jobs, UtcInstant::now).await;

    assert!(!path.exists());
    assert_eq!(jobs.stored().await, 0);
}

#[apply(backends)]
#[tokio::test]
async fn a_file_that_cannot_be_removed_is_retried_until_it_can(#[case] backend: Backend) {
    let jobs = Fixture::new(backend).await;
    let path = deleted_media(&jobs).await;
    obstruct(&path);

    attempt(&jobs, UtcInstant::now).await;
    let retried = "SELECT COUNT(*) FROM job_queue WHERE status = 'pending' \
                   AND failure = 'internal' AND attempts = 1";
    assert_eq!(count(&jobs, retried).await, 1);
    assert!(path.is_dir());

    clear(&path);
    attempt(&jobs, after_first_backoff).await;
    assert!(!path.exists());
    assert_eq!(jobs.stored().await, 0);
}

#[apply(backends)]
#[tokio::test]
async fn a_reclaim_out_of_attempts_is_a_dead_letter_naming_the_file_until_redriven(
    #[case] backend: Backend,
) {
    let jobs = Fixture::new(backend).await;
    let path = deleted_media(&jobs).await;
    obstruct(&path);
    // Every attempt but the last, which the process did not survive, an hour
    // apart.
    let selection = Selection {
        attempt_budget: MediaReclaimHandler::SCHEDULE.attempt_budget(),
        ..job_selection::<MediaReclaim>()
    };
    for hours in 1..budget() {
        let claimed = jobs
            .claim(vec![selection.clone()], 1, hours_on(hours))
            .await;
        assert_eq!(claimed.jobs.len(), 1);
    }

    attempt(&jobs, at_last_attempt).await;
    let dead = jobs.dead().await;
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].kind, JobKind::of::<MediaReclaim>());
    assert_eq!(dead[0].failure, Some(FailureClass::Internal));
    let diagnostic = dead[0].diagnostic.as_ref().expect("diagnosed").as_str();
    let named = path.display().to_string();
    assert!(diagnostic.contains(&named), "{diagnostic}");

    clear(&path);
    redrive(&jobs.env, vec![dead[0].id]).await;
    attempt(&jobs, UtcInstant::now).await;
    assert!(!path.exists());
    assert_eq!(jobs.stored().await, 0);
}
