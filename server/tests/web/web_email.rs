use std::sync::Arc;

use axum::http::StatusCode;
use common::MutationOutcome;
use common::ids::UserId;
use common::mailer::MailAvailability;
use common::test_support::parse_email;
use common::time::UtcInstant;
use common::token::RawToken;
use server_fn::ServerFn;
use storage::EmailVerified;

use crate::helpers::{
    assert_nothing_enqueued, create_user_and_session, enqueued, make_app, post_form,
};
use storage::mail_jobs::VerificationMail;
use storage::test_support::{
    Backend, JobWrite, SeedUser, TestEnv, backends, fail_job_writes, run_confirmed,
    write_scope_with_commit_acknowledgement_loss,
};

use rstest::*;
use rstest_reuse::*;

/// Mints a token that verifies `address` as the user's.
async fn mint(env: &TestEnv, user_id: UserId, address: &str) -> RawToken {
    let verifications = env.email_verifications();
    let address = parse_email(address);
    let expires_at: UtcInstant = "2099-01-02T03:04:05Z".parse().unwrap();
    run_confirmed(&env.write_scope(), "mint token", move |transaction| {
        Box::pin(async move {
            verifications
                .create_email_verification(transaction, user_id, &address, expires_at)
                .await
        })
    })
    .await
}

/// Whether the link that carries `token` would still work, which uses it up.
async fn verifies(env: &TestEnv, token: RawToken) -> bool {
    let verifications = env.email_verifications();
    env.write_scope()
        .run(move |transaction| {
            Box::pin(async move {
                verifications
                    .use_email_verification(transaction, &token)
                    .await
            })
        })
        .await
        .is_ok()
}

// request_email_verification enqueues the mail. The token is minted when
// the mail is sent, so the request stores none.
#[apply(backends)]
#[tokio::test]
async fn request_email_verification_enqueues_the_mail(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base; mail = MailAvailability::Available);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;

    let (status, _body) = post_form(
        app.clone(),
        <web::email::RequestVerification as ServerFn>::PATH,
        "email=alice%40example.com",
        Some(&session.cookie()),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    let tokens = "SELECT COUNT(*) FROM email_verifications";
    assert_eq!(env.base.pool().scalar_i64(tokens).await.unwrap(), 0);
    let mail = enqueued::<VerificationMail>(&env).await;
    assert_eq!(mail.len(), 1, "expected one verification mail");
    assert_eq!(mail[0].user_id, session.user_id);
    assert_eq!(mail[0].address, "alice@example.com");
}

// The mail may wait for hours, so its own token cannot be what stops an earlier link
// from verifying an address that the user has since replaced.
#[apply(backends)]
#[tokio::test]
async fn request_email_verification_expires_only_links_for_other_addresses(
    #[case] backend: Backend,
    #[values("alice@example.com", "replaced@example.com")] earlier: &str,
) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base; mail = MailAvailability::Available);
    let session = create_user_and_session(env.users(), env.sessions(), env.write_scope()).await;
    let token = mint(&env, session.user_id, earlier).await;
    let other = SeedUser::new().seed(env.users(), env.write_scope()).await;
    let of_another_user = mint(&env, other.user_id, "replaced@example.com").await;

    let (status, _body) = post_form(
        app,
        <web::email::RequestVerification as ServerFn>::PATH,
        "email=alice%40example.com",
        Some(&session.cookie()),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(verifies(&env, token).await, earlier == "alice@example.com");
    assert!(verifies(&env, of_another_user).await);
}

/// What fails a request for verification.
#[derive(Clone, Copy, Debug)]
enum Fault {
    Enqueue,
    NoMail,
    /// The verification email composes an absolute link, so the request fails
    /// rather than waiting for a base URL.
    NoBaseUrl,
}

#[apply(backends)]
#[tokio::test]
async fn request_email_verification_that_fails_enqueues_nothing_and_expires_no_link(
    #[case] backend: Backend,
    #[values(Fault::Enqueue, Fault::NoMail, Fault::NoBaseUrl)] fault: Fault,
) {
    let setup = backend.setup();
    let env = match fault {
        Fault::NoBaseUrl => setup.base_url(None).await,
        _ => setup.await,
    };
    // The default app cannot send mail.
    let app = if let Fault::NoMail = fault {
        make_app!(&env, &env.base)
    } else {
        make_app!(&env, &env.base; mail = MailAvailability::Available)
    };
    let session = create_user_and_session(env.users(), env.sessions(), env.write_scope()).await;
    let token = mint(&env, session.user_id, "replaced@example.com").await;
    if let Fault::Enqueue = fault {
        fail_job_writes(&env, JobWrite::Insert).await;
    }

    let (status, body) = post_form(
        app,
        <web::email::RequestVerification as ServerFn>::PATH,
        "email=alice%40example.com",
        Some(&session.cookie()),
    )
    .await;

    let expected = match fault {
        Fault::NoBaseUrl => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    assert_eq!(status, expected, "{body}");
    assert_nothing_enqueued(&env).await;
    assert!(verifies(&env, token).await);
}

#[apply(backends)]
#[tokio::test]
async fn request_email_verification_whose_commit_is_not_acknowledged_is_uncertain(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let write_scope = write_scope_with_commit_acknowledgement_loss(&env.write_scope());
    let app = make_app!(&env, &env.base; override_write_scope = write_scope, auth_write_scope = env.write_scope(), mail = MailAvailability::Available);
    let session = create_user_and_session(env.users(), env.sessions(), env.write_scope()).await;
    let token = mint(&env, session.user_id, "replaced@example.com").await;

    let (status, body) = post_form(
        app,
        <web::email::RequestVerification as ServerFn>::PATH,
        "email=alice%40example.com",
        Some(&session.cookie()),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<MutationOutcome<()>>(&body).expect("outcome"),
        MutationOutcome::CommitIndeterminate(())
    );
    assert_eq!(enqueued::<VerificationMail>(&env).await.len(), 1);
    assert!(!verifies(&env, token).await);
}

// verify_email with a valid token sets the email as verified.
#[apply(backends)]
#[tokio::test]
async fn verify_email_with_valid_token_sets_email_verified(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let user_id = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await
        .user_id;

    let email = parse_email("bob@example.com");
    let fixture_email = email.clone();
    let expires_at: UtcInstant = "2099-01-02T03:04:05.123456Z".parse().unwrap();
    let email_verifications = Arc::clone(&env.email_verifications());
    let outcome = env
        .write_scope()
        .run(move |transaction| {
            Box::pin(async move {
                email_verifications
                    .create_email_verification(transaction, user_id, &fixture_email, expires_at)
                    .await
            })
        })
        .await
        .unwrap();
    let raw_token =
        storage::test_support::confirmed_for(outcome, "email-verification fixture setup");

    let (status, _body) = post_form(
        app.clone(),
        <web::email::Verify as ServerFn>::PATH,
        format!("token={raw_token}"),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK);

    let user = env.users().get_user(user_id).await.unwrap().unwrap();
    assert_eq!(user.email, Some(email));
    assert_eq!(user.email_verified, EmailVerified::VERIFIED);
}

/// A later email update failure rolls back verification-token consumption.
#[apply(backends)]
#[tokio::test]
async fn verify_email_set_failure_rolls_back_token_consumption(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let user_id = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await
        .user_id;
    let email = parse_email("rollback@example.com");
    let email_for_token = email.clone();
    let expires_at: UtcInstant = "2099-01-02T03:04:05.123456Z".parse().unwrap();
    let verifications = Arc::clone(&env.email_verifications());
    let raw_token = storage::test_support::confirmed_for(
        env.write_scope()
            .run(move |transaction| {
                Box::pin(async move {
                    verifications
                        .create_email_verification(
                            transaction,
                            user_id,
                            &email_for_token,
                            expires_at,
                        )
                        .await
                })
            })
            .await
            .unwrap(),
        "fixture",
    );
    match backend {
        Backend::Sqlite => {
            env.base
                .pool()
                .execute(
                    "CREATE TRIGGER fail_email_update BEFORE UPDATE OF email ON users \
                     BEGIN SELECT RAISE(FAIL, 'blocked'); END",
                )
                .await
                .unwrap();
        }
        Backend::Postgres => {
            env.base
                .pool()
                .execute(
                    "CREATE FUNCTION fail_email_update() RETURNS trigger AS $$ \
                     BEGIN RAISE EXCEPTION 'blocked'; END; $$ LANGUAGE plpgsql",
                )
                .await
                .unwrap();
            env.base
                .pool()
                .execute(
                    "CREATE TRIGGER fail_email_update BEFORE UPDATE OF email ON users \
                     FOR EACH ROW EXECUTE FUNCTION fail_email_update()",
                )
                .await
                .unwrap();
        }
    }
    let (status, _) = post_form(
        app.clone(),
        <web::email::Verify as ServerFn>::PATH,
        format!("token={raw_token}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let user = env.users().get_user(user_id).await.unwrap().unwrap();
    assert!(user.email.is_none());

    match backend {
        Backend::Sqlite => env
            .base
            .pool()
            .execute("DROP TRIGGER fail_email_update")
            .await
            .unwrap(),
        Backend::Postgres => {
            env.base
                .pool()
                .execute("DROP TRIGGER fail_email_update ON users")
                .await
                .unwrap();
            env.base
                .pool()
                .execute("DROP FUNCTION fail_email_update()")
                .await
                .unwrap();
        }
    }
    let (status, _) = post_form(
        app.clone(),
        <web::email::Verify as ServerFn>::PATH,
        format!("token={raw_token}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let user = env.users().get_user(user_id).await.unwrap().unwrap();
    assert_eq!(user.email, Some(email));
    assert_eq!(user.email_verified, EmailVerified::VERIFIED);
}

// verify_email with an expired token returns an error.
#[apply(backends)]
#[tokio::test]
async fn verify_email_with_expired_token_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let user_id = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await
        .user_id;

    let email = "carol@example.com".parse().unwrap();
    let expires_at: UtcInstant = "2000-01-02T03:04:05.123456Z".parse().unwrap();
    let email_verifications = Arc::clone(&env.email_verifications());
    let outcome = env
        .write_scope()
        .run(|transaction| {
            Box::pin(async move {
                email_verifications
                    .create_email_verification(transaction, user_id, &email, expires_at)
                    .await
            })
        })
        .await
        .unwrap();
    let raw_token =
        storage::test_support::confirmed_for(outcome, "email-verification fixture setup");

    let (status, _body) = post_form(
        app.clone(),
        <web::email::Verify as ServerFn>::PATH,
        format!("token={raw_token}"),
        None,
    )
    .await;

    assert_ne!(status, StatusCode::OK);
}

// verify_email with an unknown token returns an error.
#[apply(backends)]
#[tokio::test]
async fn verify_email_with_unknown_token_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let (status, _body) = post_form(
        app.clone(),
        <web::email::Verify as ServerFn>::PATH,
        "token=this_token_does_not_exist",
        None,
    )
    .await;

    assert_ne!(status, StatusCode::OK);
}

#[apply(backends)]
#[tokio::test]
async fn verify_email_with_malformed_token_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    // `bad!token` is not valid base64url shape, so `RawToken` rejects it — in-body today,
    // at wire-decode once `token` is typed. Either way a non-OK response.
    let (status, _body) = post_form(
        app.clone(),
        <web::email::Verify as ServerFn>::PATH,
        "token=bad!token",
        None,
    )
    .await;

    assert_ne!(
        status,
        StatusCode::OK,
        "a malformed verification token must be rejected"
    );
}

#[apply(backends)]
#[tokio::test]
async fn request_email_verification_unauthorized_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base; mail = MailAvailability::Available);
    let (status, _) = post_form(
        app.clone(),
        <web::email::RequestVerification as ServerFn>::PATH,
        "email=alice@example.com",
        None,
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[apply(backends)]
#[tokio::test]
async fn request_email_verification_invalid_email_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base; mail = MailAvailability::Available);
    let cookie_header = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, _) = post_form(
        app.clone(),
        <web::email::RequestVerification as ServerFn>::PATH,
        "email=invalid",
        Some(&cookie_header),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
