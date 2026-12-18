use std::sync::Arc;

use axum::http::StatusCode;
use common::MutationOutcome;
use common::password_reset::PasswordResetIdentifier;
use common::test_support::{parse_email, parse_username};
use common::time::UtcInstant;
use server_fn::ServerFn;
use storage::{
    EmailVerified, MockUserStorage, SessionStorage, UserStorage, WriteScope,
    mail_jobs::{PasswordResetMail, PasswordResetRequest},
    test_support::write_scope_with_commit_acknowledgement_loss,
};

use crate::helpers::{
    PasswordResetAnswer, SeededSession, assert_nothing_enqueued, create_session_for,
    create_user_and_session, enqueued, make_app, post_password_reset_form_with_dependencies,
    post_password_reset_request_with_dependencies, post_server_fn, post_server_fn_request_fixture,
};
use storage::test_support::{Backend, TestEnv, backends};

use rstest::*;
use rstest_reuse::*;

/// An app whose reset requests see `$users` and write through `$write_scope`.
macro_rules! password_reset_app {
    ($env:expr; $users:expr, $write_scope:expr) => {
        make_app!(
            @build &($env).base, &($env).base, ($env).write_scope(),
            storage::InstanceId::new(),
            common::mailer::MailAvailability::Unavailable,
            false,
            Arc::new(jaunder::media_ownership::LiveMediaReferenceOwnershipResolver::new());
            site_config = ($env).site_config(),
            passkeys = ($env).passkeys(),
            users = $users,
            sessions = ($env).sessions(),
            invites = ($env).invites(),
            email_verifications = ($env).email_verifications(),
            password_resets = ($env).password_resets(),
            jobs = ($env).job_queue(),
            posts = ($env).posts(),
            write_scope = $write_scope,
            subscriptions = ($env).subscriptions(),
            audiences = ($env).audiences(),
            media = ($env).media(),
            user_config = ($env).user_config(),
            themes = ($env).themes(),
            feed_cache = ($env).feed_cache(),
            publisher = ($env).publisher(),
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

const SIGNAL: &str = "password-reset-request";

async fn request(app: &axum::Router, identifier: PasswordResetIdentifier) -> PasswordResetAnswer {
    let request = web::password_reset::Request { identifier };
    post_password_reset_request_with_dependencies(app.clone(), &request).await
}

/// The identifiers of the pending reset requests, in order.
async fn requested(env: &TestEnv) -> Vec<String> {
    let mut identifiers: Vec<String> = enqueued::<PasswordResetRequest>(env)
        .await
        .into_iter()
        .map(|job| job.identifier.into())
        .collect();
    identifiers.sort();
    identifiers
}

// Users that panic when asked prove that the request reads no account. Mail is not
// configured here, and no base URL is set: neither is read.
#[apply(backends)]
#[tokio::test]
async fn a_reset_request_is_stored_and_answered_alike_whoever_it_names(#[case] backend: Backend) {
    let env = backend.setup().base_url(None).await;
    let session = create_user_with_verified_email(
        env.users(),
        env.sessions(),
        env.write_scope(),
        "alice@example.com",
    )
    .await;
    let app = password_reset_app!(env; Arc::new(MockUserStorage::new()), env.write_scope());
    let mut answers = Vec::new();
    for identifier in [
        PasswordResetIdentifier::Username(session.username.clone()),
        PasswordResetIdentifier::Username(parse_username("nobody")),
        PasswordResetIdentifier::Email(parse_email("alice@example.com")),
        PasswordResetIdentifier::Email(parse_email("nobody@example.com")),
        // A repeat waits as the one before it.
        PasswordResetIdentifier::Username(parse_username("nobody")),
    ] {
        answers.push(request(&app, identifier).await);
    }
    assert_eq!(answers[0].status, StatusCode::OK);
    assert_eq!(answers[0].signal.as_deref(), Some(SIGNAL));
    assert!(answers.iter().all(|answer| *answer == answers[0]));
    let username: String = session.username.into();
    let mut expected = vec![
        username,
        "nobody".to_owned(),
        "alice@example.com".to_owned(),
        "nobody@example.com".to_owned(),
    ];
    expected.sort();
    assert_eq!(requested(&env).await, expected);
    assert!(enqueued::<PasswordResetMail>(&env).await.is_empty());
}

#[apply(backends)]
#[tokio::test]
async fn a_reset_request_whose_write_fails_is_an_error_and_an_unacknowledged_one_is_not(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let alice = || PasswordResetIdentifier::Username(parse_username("alice"));
    let lossy = write_scope_with_commit_acknowledgement_loss(&env.write_scope());
    let app = password_reset_app!(env; env.users(), lossy);
    assert_eq!(request(&app, alice()).await.status, StatusCode::OK);
    assert_eq!(requested(&env).await, ["alice"]);

    env.execute_raw_sql("DROP TABLE job_queue").await;
    let app = password_reset_app!(env; env.users(), env.write_scope());
    let failed = request(&app, alice()).await;
    assert_eq!(
        failed.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        failed.body
    );
    assert_eq!(failed.signal.as_deref(), Some(SIGNAL));
}

// Every app has its own limit, so this one spends a fresh budget. Refill could
// only keep it open if the requests took more than 140 s.
#[apply(backends)]
#[tokio::test]
async fn reset_requests_past_the_limit_are_refused_without_a_write(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = password_reset_app!(env; env.users(), env.write_scope());
    // Distinct identifiers, so that each admitted request stores its own Job and a
    // refused one would show if it wrote.
    let mut admitted = Vec::new();
    let refused = async {
        for n in 0..100 {
            let name = format!("nobody{n:03}");
            let identifier = PasswordResetIdentifier::Username(parse_username(&name));
            let answer = request(&app, identifier).await;
            if answer.status != StatusCode::OK {
                return answer;
            }
            admitted.push(name);
        }
        panic!("the limit was never reached");
    }
    .await;
    assert_eq!(
        refused.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        refused.body
    );
    assert_eq!(refused.signal.as_deref(), Some(SIGNAL));
    assert!(refused.body.contains("Try again in a few minutes."));
    assert_eq!(requested(&env).await, admitted);
}

#[apply(backends)]
#[tokio::test]
async fn an_invalid_reset_identifier_is_rejected_before_it_is_stored(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = password_reset_app!(env; env.users(), env.write_scope());
    for identifier in ["invalid username", "invalid%40"] {
        let body = format!("identifier={identifier}");
        let answer = post_password_reset_form_with_dependencies(app.clone(), body).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST);
        // It never reached the endpoint, so it carries no signal.
        assert_eq!(answer.signal, None);
    }
    assert_nothing_enqueued(&env).await;
    let answer =
        post_password_reset_form_with_dependencies(app, "identifier=Alice%40Example.COM").await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(requested(&env).await, ["Alice@example.com"]);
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
