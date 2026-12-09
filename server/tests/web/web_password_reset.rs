use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
    mpsc::{Receiver, Sender, channel},
};

use axum::http::StatusCode;
use common::MutationOutcome;
use common::password_reset::PasswordResetIdentifier;
use common::test_support::{parse_email, parse_username};
use common::time::UtcInstant;
use jaunder::password_reset::PasswordResetAdmissions;
use server_fn::ServerFn;
use storage::{
    EmailVerified, MockUserStorage, SessionStorage, UserStorage, WriteScope,
    mail_jobs::PasswordResetMail,
};

use crate::helpers::{
    SeededSession, assert_nothing_enqueued, create_session_for, create_user_and_session, enqueued,
    make_app, post_password_reset_form_with_dependencies,
    post_password_reset_request_with_dependencies, post_server_fn, post_server_fn_request_fixture,
};
use storage::test_support::{Backend, SeedUser, TestEnv, backends};

use rstest::*;
use rstest_reuse::*;

/// An app whose reset requests go to `$admission`, which the test can wait for.
macro_rules! password_reset_app {
    ($env:expr; $admission:expr) => {
        make_app!(
            @build &($env).base, &($env).base, ($env).write_scope(),
            storage::InstanceId::new(),
            common::mailer::MailAvailability::Unavailable,
            false,
            Arc::new(jaunder::media_ownership::LiveMediaReferenceOwnershipResolver::new());
            site_config = ($env).site_config(),
            passkeys = ($env).passkeys(),
            users = ($env).users(),
            sessions = ($env).sessions(),
            invites = ($env).invites(),
            email_verifications = ($env).email_verifications(),
            password_resets = ($env).password_resets(),
            jobs = ($env).job_queue(),
            posts = ($env).posts(),
            write_scope = ($env).write_scope(),
            subscriptions = ($env).subscriptions(),
            audiences = ($env).audiences(),
            media = ($env).media(),
            user_config = ($env).user_config(),
            themes = ($env).themes(),
            feed_cache = ($env).feed_cache(),
            feed_events = ($env).feed_events(),
            publisher = ($env).publisher(),
            password_reset_admission = $admission.clone(),
        )
    };
}

#[derive(serde::Serialize)]
struct ConfirmPasswordResetDecodeFixture<'a> {
    token: &'a str,
    new_password: &'a str,
}

#[test]
fn password_reset_request_keeps_its_route() {
    assert_eq!(
        <web::password_reset::Request as ServerFn>::PATH,
        "/api/password_reset/request"
    );
}

/// Creates a user with a verified email address and an authenticated session.
async fn create_user_with_verified_email(
    users: Arc<dyn UserStorage>,
    sessions: Arc<dyn SessionStorage>,
    write_scope: WriteScope,
    email: &str,
) -> SeededSession {
    let session = create_user_and_session(Arc::clone(&users), sessions, write_scope.clone()).await;
    let email = parse_email(email);
    let outcome = write_scope
        .run(|transaction| {
            Box::pin(async move {
                users
                    .set_email(
                        transaction,
                        session.user_id,
                        Some(&email),
                        EmailVerified::VERIFIED,
                    )
                    .await
            })
        })
        .await
        .expect("set verified email");
    assert!(matches!(outcome, MutationOutcome::Confirmed(())));
    session
}

fn admissions(env: &TestEnv, users: Arc<dyn UserStorage>) -> Arc<PasswordResetAdmissions> {
    Arc::new(PasswordResetAdmissions::new(
        users,
        env.job_queue(),
        env.write_scope(),
    ))
}

async fn request(app: &axum::Router, identifier: PasswordResetIdentifier) -> (StatusCode, String) {
    let request = web::password_reset::Request { identifier };
    post_password_reset_request_with_dependencies(app.clone(), &request).await
}

// The held lookup proves that the request answers before any account-dependent work,
// and the answers prove that it answers alike. Mail is not configured here, and no
// base URL is set: neither is read.
#[apply(backends)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reset_request_answers_alike_before_its_lookup_whoever_it_names(
    #[case] backend: Backend,
) {
    let env = backend.setup().base_url(None).await;
    let session = create_user_with_verified_email(
        env.users(),
        env.sessions(),
        env.write_scope(),
        "alice@example.com",
    )
    .await;
    let existing = env
        .users()
        .get_user(session.user_id)
        .await
        .expect("load seeded user");
    let mut answers = Vec::new();
    for (identifier, found) in [
        (session.username.clone(), existing),
        (parse_username("nobody"), None),
    ] {
        let (entered_tx, entered_rx) = channel();
        let (release_tx, release_rx): (Sender<()>, Receiver<()>) = channel();
        let release_rx = Mutex::new(release_rx);
        let exists = found.is_some();
        let mut users = MockUserStorage::new();
        users.expect_get_user_by_username().return_once(move |_| {
            entered_tx.send(()).expect("the lookup is entered");
            release_rx
                .lock()
                .expect("release mutex")
                .recv()
                .expect("the test releases the lookup");
            Ok(found)
        });
        let admissions = admissions(&env, Arc::new(users));
        let app = password_reset_app!(env; admissions);

        answers.push(request(&app, PasswordResetIdentifier::Username(identifier)).await);
        entered_rx.recv().expect("the lookup follows the answer");
        assert_nothing_enqueued(&env).await;
        release_tx.send(()).expect("release the lookup");
        admissions.shutdown().await;
        if exists {
            let mail = enqueued::<PasswordResetMail>(&env).await;
            assert_eq!(mail.len(), 1);
            assert_eq!(mail[0].user_id, session.user_id);
            env.execute_raw_sql("DELETE FROM job_queue").await;
        } else {
            assert_nothing_enqueued(&env).await;
        }
    }
    assert_eq!(answers[0].0, StatusCode::OK);
    assert_eq!(answers[0], answers[1]);
}

// Email lookup deliberately fans out to every verified exact match; an unverified
// duplicate is excluded without suppressing either eligible User.
#[apply(backends)]
#[tokio::test]
async fn a_reset_request_for_a_shared_address_enqueues_mail_for_each_verified_user(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let mut verified = Vec::new();
    for _ in 0..2 {
        let session = create_user_with_verified_email(
            env.users(),
            env.sessions(),
            env.write_scope(),
            "shared@example.com",
        )
        .await;
        verified.push(session.user_id);
    }
    SeedUser::new()
        .email("shared@example.com", EmailVerified::UNVERIFIED)
        .seed(env.users(), env.write_scope())
        .await;
    let admissions = admissions(&env, env.users());
    let app = password_reset_app!(env; admissions);

    let (status, _) =
        post_password_reset_form_with_dependencies(app, "identifier=shared%40example.com").await;
    assert_eq!(status, StatusCode::OK);
    admissions.shutdown().await;
    let mut mailed: Vec<_> = enqueued::<PasswordResetMail>(&env)
        .await
        .iter()
        .map(|mail| mail.user_id)
        .collect();
    mailed.sort();
    assert_eq!(mailed, verified);
}

#[apply(backends)]
#[tokio::test]
async fn a_reset_request_for_nobody_verified_writes_nothing(#[case] backend: Backend) {
    let env = backend.setup().await;
    let unverified = SeedUser::new()
        .email("alice@example.com", EmailVerified::UNVERIFIED)
        .seed(env.users(), env.write_scope())
        .await;
    let without = SeedUser::new().seed(env.users(), env.write_scope()).await;
    let admissions = admissions(&env, env.users());
    let app = password_reset_app!(env; admissions);
    for identifier in [
        PasswordResetIdentifier::Username(unverified.username),
        PasswordResetIdentifier::Username(without.username),
        PasswordResetIdentifier::Username(parse_username("nobody")),
        PasswordResetIdentifier::Email(parse_email("alice@example.com")),
        PasswordResetIdentifier::Email(parse_email("nobody@example.com")),
    ] {
        let (status, _) = request(&app, identifier).await;
        assert_eq!(status, StatusCode::OK);
    }
    admissions.shutdown().await;
    assert_nothing_enqueued(&env).await;
}

#[derive(Default)]
struct CountingAdmission(AtomicUsize);

impl web::password_reset::PasswordResetAdmission for CountingAdmission {
    fn admit(&self, _identifier: PasswordResetIdentifier) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[apply(backends)]
#[tokio::test]
async fn an_invalid_reset_identifier_is_rejected_before_admission(#[case] backend: Backend) {
    let env = backend.setup().await;
    let admissions = Arc::new(CountingAdmission::default());
    let app = password_reset_app!(env; admissions);
    for identifier in ["invalid username", "invalid%40"] {
        let body = format!("identifier={identifier}");
        let (status, _) = post_password_reset_form_with_dependencies(app.clone(), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    assert_eq!(admissions.0.load(Ordering::SeqCst), 0);
    let valid = PasswordResetIdentifier::Username(parse_username("alice"));
    assert_eq!(request(&app, valid).await.0, StatusCode::OK);
    assert_eq!(admissions.0.load(Ordering::SeqCst), 1);
}

// The nested request maps its token and password exactly, applies the
// password, consumes the token, and revokes every existing session.
#[apply(backends)]
#[tokio::test]
async fn confirm_nested_request_maps_token_and_password(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);

    let session = create_user_with_verified_email(
        Arc::clone(&env.users()),
        Arc::clone(&env.sessions()),
        env.write_scope(),
        "carol@example.com",
    )
    .await;
    let user_id = session.user_id;
    // Create a second session to ensure all are revoked
    create_session_for(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
        user_id,
    )
    .await;

    let expires_at: UtcInstant = "2099-01-02T03:04:05.123456Z".parse().unwrap();
    let password_resets = Arc::clone(&env.password_resets());
    let outcome = env
        .write_scope()
        .run(|transaction| {
            Box::pin(async move {
                password_resets
                    .create_password_reset(transaction, user_id, expires_at)
                    .await
            })
        })
        .await
        .unwrap();
    let raw_token = storage::test_support::confirmed_for(outcome, "password-reset fixture setup");

    let (status, _body) = post_server_fn(
        app.clone(),
        &web::password_reset::Confirm {
            request: web::password_reset::ConfirmPasswordResetRequest {
                token: raw_token,
                new_password: "newpassword456".parse().unwrap(),
            },
        },
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK);

    // Old password should fail authentication
    let users = Arc::clone(&env.users());
    let username = session.username.clone();
    let password = "password123".parse().unwrap();
    let old_auth = users.prepare_authentication(&username, &password).await;
    assert!(old_auth.is_err(), "old password should no longer work");

    // New password should succeed
    let users = Arc::clone(&env.users());
    let username = session.username.clone();
    let password = "newpassword456".parse().unwrap();
    let authentication = users
        .prepare_authentication(&username, &password)
        .await
        .unwrap();
    let outcome = env
        .write_scope()
        .run(|transaction| {
            Box::pin(async move { users.authenticate(transaction, authentication).await })
        })
        .await
        .unwrap();
    assert!(matches!(outcome, MutationOutcome::Confirmed(_)));

    // All sessions should be revoked
    let sessions = env.sessions().list_sessions(user_id).await.unwrap();
    assert!(sessions.is_empty(), "all sessions should be revoked");
}

// confirm_password_reset with an expired token returns an error.
#[apply(backends)]
#[tokio::test]
async fn confirm_password_reset_with_expired_token_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);

    let user_id = create_user_with_verified_email(
        Arc::clone(&env.users()),
        Arc::clone(&env.sessions()),
        env.write_scope(),
        "dave@example.com",
    )
    .await
    .user_id;

    let expires_at: UtcInstant = "2000-01-02T03:04:05.123456Z".parse().unwrap();
    let password_resets = Arc::clone(&env.password_resets());
    let outcome = env
        .write_scope()
        .run(|transaction| {
            Box::pin(async move {
                password_resets
                    .create_password_reset(transaction, user_id, expires_at)
                    .await
            })
        })
        .await
        .unwrap();
    let raw_token = storage::test_support::confirmed_for(outcome, "password-reset fixture setup");

    let (status, response_body) = post_server_fn(
        app.clone(),
        &web::password_reset::Confirm {
            request: web::password_reset::ConfirmPasswordResetRequest {
                token: raw_token,
                new_password: "newpassword456".parse().unwrap(),
            },
        },
        None,
    )
    .await;

    assert_ne!(status, StatusCode::OK);
    assert!(
        response_body.contains("\"validation\""),
        "expected a validation-class password-reset error; body: {response_body}"
    );
}

// confirm_password_reset with an invalid token returns an error.
#[apply(backends)]
#[tokio::test]
async fn confirm_password_reset_with_invalid_token_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let (status, response_body) =
        post_server_fn_request_fixture::<web::password_reset::Confirm, _>(
            app.clone(),
            &ConfirmPasswordResetDecodeFixture {
                token: "not-a-real-token",
                new_password: "newpassword456",
            },
            None,
        )
        .await;

    assert_ne!(status, StatusCode::OK);
    assert!(
        response_body.contains("\"validation\""),
        "expected a validation-class password-reset error; body: {response_body}"
    );
}

#[apply(backends)]
#[tokio::test]
async fn confirm_nested_request_rejects_malformed_token_before_handler(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_with_verified_email(
        Arc::clone(&env.users()),
        Arc::clone(&env.sessions()),
        env.write_scope(),
        "malformed@example.com",
    )
    .await;

    // `bad!token` is outside base64url, so `RawToken` rejects it (at wire-decode once
    // `token` is typed). `new_password` is valid-length, so the failure isolates to the
    // token.
    let (status, response_body) =
        post_server_fn_request_fixture::<web::password_reset::Confirm, _>(
            app.clone(),
            &ConfirmPasswordResetDecodeFixture {
                token: "bad!token",
                new_password: "newpassword456",
            },
            None,
        )
        .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        response_body.contains("server_function"),
        "expected a server-fn decode rejection; body: {response_body}"
    );
    let users = Arc::clone(&env.users());
    let username = session.username.clone();
    let password = "password123".parse().unwrap();
    let authentication = users
        .prepare_authentication(&username, &password)
        .await
        .unwrap();
    let outcome = env
        .write_scope()
        .run(|transaction| {
            Box::pin(async move { users.authenticate(transaction, authentication).await })
        })
        .await
        .unwrap();
    assert!(
        matches!(outcome, MutationOutcome::Confirmed(_)),
        "a malformed token must not change the password"
    );
    assert_eq!(
        env.sessions()
            .list_sessions(session.user_id)
            .await
            .unwrap()
            .len(),
        1,
        "a malformed token must not revoke sessions"
    );
}

// confirm_password_reset with an already-used token returns an error.
#[apply(backends)]
#[tokio::test]
async fn confirm_password_reset_with_used_token_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);

    let user_id = create_user_with_verified_email(
        Arc::clone(&env.users()),
        Arc::clone(&env.sessions()),
        env.write_scope(),
        "eve@example.com",
    )
    .await
    .user_id;

    let expires_at: UtcInstant = "2099-01-02T03:04:05.123456Z".parse().unwrap();
    let password_resets = Arc::clone(&env.password_resets());
    let outcome = env
        .write_scope()
        .run(|transaction| {
            Box::pin(async move {
                password_resets
                    .create_password_reset(transaction, user_id, expires_at)
                    .await
            })
        })
        .await
        .unwrap();
    let raw_token = storage::test_support::confirmed_for(outcome, "password-reset fixture setup");

    let request = web::password_reset::Confirm {
        request: web::password_reset::ConfirmPasswordResetRequest {
            token: raw_token,
            new_password: "newpassword456".parse().unwrap(),
        },
    };

    // Use it once — should succeed
    let (status, _) = post_server_fn(app.clone(), &request, None).await;
    assert_eq!(status, StatusCode::OK);

    // Use it again — should fail
    let (status, response_body) = post_server_fn(app.clone(), &request, None).await;
    assert_ne!(status, StatusCode::OK);
    assert!(
        response_body.contains("\"validation\""),
        "expected a validation-class password-reset error; body: {response_body}"
    );
}

// A too-short `new_password` is rejected while decoding the nested request before
// the reset is applied.
#[apply(backends)]
#[tokio::test]
async fn confirm_nested_request_rejects_short_password_before_handler(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);

    let session = create_user_with_verified_email(
        Arc::clone(&env.users()),
        Arc::clone(&env.sessions()),
        env.write_scope(),
        "frank@example.com",
    )
    .await;

    let password_resets = Arc::clone(&env.password_resets());
    let expires_at: UtcInstant = "2099-01-02T03:04:05.123456Z".parse().unwrap();
    let outcome = env
        .write_scope()
        .run(|transaction| {
            Box::pin(async move {
                password_resets
                    .create_password_reset(transaction, session.user_id, expires_at)
                    .await
            })
        })
        .await
        .unwrap();
    let raw_token = storage::test_support::confirmed_for(outcome, "password-reset fixture setup");

    let (status, response_body) =
        post_server_fn_request_fixture::<web::password_reset::Confirm, _>(
            app.clone(),
            &ConfirmPasswordResetDecodeFixture {
                token: raw_token.as_ref(),
                new_password: "short",
            },
            None,
        )
        .await;

    // A decode rejection is HTTP 400 with a body tagged `server_function` —
    // distinct from an in-body failure, which projects to
    // `validation`/`unauthorized`/etc. (`WebError` is externally tagged,
    // snake_case.) This is the wire contract the decode-telemetry path in
    // `web::error` sits behind (#822).
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        response_body.contains("server_function"),
        "expected a server-fn decode rejection; body: {response_body}"
    );

    // The reset must not have been applied: the original password still authenticates.
    let users = Arc::clone(&env.users());
    let username = session.username.clone();
    let password = "password123".parse().unwrap();
    let authentication = users
        .prepare_authentication(&username, &password)
        .await
        .unwrap();
    let outcome = env
        .write_scope()
        .run(|transaction| {
            Box::pin(async move { users.authenticate(transaction, authentication).await })
        })
        .await
        .unwrap();
    assert!(
        matches!(outcome, MutationOutcome::Confirmed(_)),
        "a too-short new password must be rejected without applying the reset"
    );
    assert_eq!(
        env.sessions()
            .list_sessions(session.user_id)
            .await
            .unwrap()
            .len(),
        1,
        "a too-short new password must not revoke sessions"
    );
}
