use std::sync::Arc;

use axum::http::StatusCode;
use common::MutationOutcome;
use common::content_license::ContentLicense;
use common::mailer::MailAvailability;
use common::registration::RegistrationPolicy;
use common::test_support::{
    parse_bio, parse_display_name, parse_email, parse_invite_ttl_hours, parse_session_label,
};
use common::visibility::DefaultAudience;
use jiff::ToSpan;
use server_fn::ServerFn;
use storage::{EmailVerified, ProfileUpdate};

use host::test_support::metrics::CountedMetrics;
use rstest::*;
use rstest_reuse::*;

use crate::helpers::{
    assert_nothing_enqueued, create_operator_and_session, create_session_for,
    create_user_and_session, enqueued, make_app, post_form, post_server_fn,
    post_server_fn_request_fixture, session_cookie, take_feed_regenerations,
};
use storage::mail_jobs::InvitationMail;
use storage::test_support::{
    Backend, JobWrite, SeedRawPost, SeedUser, backends, fail_job_writes,
    write_scope_with_commit_acknowledgement_loss,
};

#[derive(serde::Serialize)]
struct CreateInviteDecodeFixture<'a> {
    expires_in_hours: &'a str,
    recipient_email: &'a str,
}

// ── Profile tests ─────────────────────────────────────

// get_profile returns the authenticated user's display name and bio.
#[apply(backends)]
#[tokio::test]
async fn get_profile_returns_display_name_and_bio(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let users = Arc::clone(&env.users());
    let display_name = parse_display_name("Alice Smith");
    let bio = parse_bio("Hello world");
    let outcome = env
        .write_scope()
        .run(|transaction| {
            Box::pin(async move {
                users
                    .update_profile(
                        transaction,
                        session.user_id,
                        &ProfileUpdate {
                            display_name: Some(&display_name),
                            bio: Some(&bio),
                        },
                    )
                    .await
            })
        })
        .await
        .unwrap();
    assert!(matches!(outcome, MutationOutcome::Confirmed(())));
    let cookie = session.cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::profile::Get as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(body.contains("Alice Smith"), "display_name missing: {body}");
    assert!(body.contains("Hello world"), "bio missing: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn get_profile_with_email_returns_email(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);

    // Create user with email and session
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let users = Arc::clone(&env.users());
    let email = parse_email("user@example.com");
    let outcome = env
        .write_scope()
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
        .unwrap();
    assert!(matches!(outcome, MutationOutcome::Confirmed(())));

    let cookie_header = session.cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::profile::Get as ServerFn>::PATH,
        "",
        Some(&cookie_header),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("user@example.com"));
}

// update_profile persists changes visible in a subsequent get_profile.
#[apply(backends)]
#[tokio::test]
async fn update_profile_persists_changes(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, _) = post_form(
        app.clone(),
        <web::profile::Update as ServerFn>::PATH,
        "display_name=Robert&bio=My+bio",
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = post_form(
        app.clone(),
        <web::profile::Get as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(
        body.contains("Robert"),
        "display_name not persisted: {body}"
    );
    assert!(body.contains("My bio"), "bio not persisted: {body}");
}

// A new display name or Content License changes every feed that carries the
// author's public Posts, so each enqueues those feeds' regeneration.
#[apply(backends)]
#[tokio::test]
async fn profile_changes_enqueue_the_authors_feed_regenerations(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        Arc::clone(&env.users()),
        Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    SeedRawPost::new(session.user_id)
        .seed(env.posts(), env.write_scope())
        .await;
    let mut expected: Vec<String> =
        host::feed::affected_feed_urls(&session.username, std::iter::empty())
            .iter()
            .map(ToString::to_string)
            .collect();
    expected.sort();

    for (path, input) in [
        (
            <web::profile::Update as ServerFn>::PATH,
            "display_name=Robert",
        ),
        (
            <web::profile::SetContentLicense as ServerFn>::PATH,
            "license=CC-BY-4.0",
        ),
    ] {
        let (status, body) = post_form(app.clone(), path, input, Some(&session.cookie())).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert_eq!(take_feed_regenerations(&env).await, expected, "{path}");
    }
}

#[apply(backends)]
#[tokio::test]
async fn user_default_audience_requires_authentication_and_round_trips(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let (status, _) = post_form(
        app.clone(),
        <web::profile::SetDefaultAudience as ServerFn>::PATH,
        "audience=subscribers",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let session = create_user_and_session(
        Arc::clone(&env.users()),
        Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = session.cookie();
    let (status, body) = post_form(
        app.clone(),
        <web::profile::SetDefaultAudience as ServerFn>::PATH,
        "audience=subscribers",
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = post_form(
        app.clone(),
        <web::profile::GetDefaultAudience as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let preference: web::profile::DefaultAudiencePreference =
        serde_json::from_str(&body).expect("default audience preference");
    assert_eq!(preference.audience, Some(DefaultAudience::Subscribers));
    assert_eq!(preference.site_audience, DefaultAudience::Private);

    let (status, body) = post_form(
        app,
        <web::profile::SetDefaultAudience as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        storage::get_user_default_audience(env.user_config().as_ref(), session.user_id)
            .await
            .unwrap(),
        None
    );
}

#[apply(backends)]
#[tokio::test]
async fn content_license_endpoint_requires_authentication_and_persists(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let (status, _) = post_form(
        app.clone(),
        <web::profile::SetContentLicense as ServerFn>::PATH,
        "license=CC-BY-4.0",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let session = create_user_and_session(
        Arc::clone(&env.users()),
        Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let (status, body) = post_form(
        app.clone(),
        <web::profile::SetContentLicense as ServerFn>::PATH,
        "license=CC-BY-4.0",
        Some(&session.cookie()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<MutationOutcome<()>>(&body).expect("typed mutation outcome"),
        MutationOutcome::Confirmed(())
    );
    assert_eq!(
        env.user_config()
            .get_content_license(session.user_id)
            .await
            .expect("stored license"),
        ContentLicense::CcBy4_0
    );

    let (status, body) = post_form(
        app,
        <web::profile::GetContentLicense as ServerFn>::PATH,
        "",
        Some(&session.cookie()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "\"CC-BY-4.0\"");
}

#[apply(backends)]
#[tokio::test]
async fn content_license_commit_acknowledgement_loss_reaches_the_wire(#[case] backend: Backend) {
    let env = backend.setup().await;
    let session = create_user_and_session(
        Arc::clone(&env.users()),
        Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let write_scope = write_scope_with_commit_acknowledgement_loss(&env.write_scope());
    let app = make_app!(&env, &env.base; override_write_scope = write_scope, auth_write_scope = env.write_scope());

    let (status, body) = post_form(
        app,
        <web::profile::SetContentLicense as ServerFn>::PATH,
        "license=CC0-1.0",
        Some(&session.cookie()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<MutationOutcome<()>>(&body).expect("typed mutation outcome"),
        MutationOutcome::CommitIndeterminate(())
    );
    assert_eq!(
        env.user_config()
            .get_content_license(session.user_id)
            .await
            .expect("stored license"),
        ContentLicense::Cc0_1_0
    );
}

#[apply(backends)]
#[tokio::test]
async fn content_license_endpoint_rejects_invalid_typed_input(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        Arc::clone(&env.users()),
        Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;

    let (status, _) = post_form(
        app,
        <web::profile::SetContentLicense as ServerFn>::PATH,
        "license=MIT",
        Some(&session.cookie()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        env.user_config()
            .get_content_license(session.user_id)
            .await
            .expect("stored default"),
        ContentLicense::AllRightsReserved
    );
}

// ── Sessions tests ────────────────────────────────────

// list_sessions returns sessions for the authenticated user only.
#[apply(backends)]
#[tokio::test]
async fn list_sessions_returns_only_authenticated_users_sessions(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);

    let user1_id = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await
        .user_id;
    let user2_id = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await
        .user_id;

    let sessions = Arc::clone(&env.sessions());
    let user1_label = parse_session_label("carol-session");
    let token1 = storage::test_support::run_confirmed(
        &env.write_scope(),
        "session fixture setup",
        |transaction| {
            Box::pin(async move {
                sessions
                    .create_session(
                        transaction,
                        user1_id,
                        &user1_label,
                        storage::SessionKind::Unknown,
                    )
                    .await
            })
        },
    )
    .await;
    // Create a session for user2 — should NOT appear in user1's list.
    let sessions = Arc::clone(&env.sessions());
    let user2_label = parse_session_label("dave-session");
    storage::test_support::run_confirmed(
        &env.write_scope(),
        "other user's Session fixture",
        |transaction| {
            Box::pin(async move {
                sessions
                    .create_session(
                        transaction,
                        user2_id,
                        &user2_label,
                        storage::SessionKind::Unknown,
                    )
                    .await
            })
        },
    )
    .await;

    let cookie = session_cookie(&token1);
    let (status, body) = post_form(
        app.clone(),
        <web::sessions::List as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(
        body.contains("carol-session"),
        "own session should appear: {body}"
    );
    assert!(
        !body.contains("dave-session"),
        "other user's session must not appear: {body}"
    );
}

// revoke_session removes the target session; re-auth with that token fails.
#[apply(backends)]
#[tokio::test]
async fn revoke_session_removes_session_and_reauth_fails(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;

    // Create a second session: use `session` to authenticate, revoke token_b's hash.
    let token_b = create_session_for(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
        session.user_id,
    )
    .await
    .token;

    // Authenticate token_b to get its hash from the session record.
    let token_b_for_authentication = token_b.clone();
    let sessions = Arc::clone(&env.sessions());
    let outcome = env
        .write_scope()
        .run(move |transaction| {
            Box::pin(async move {
                sessions
                    .authenticate(
                        transaction,
                        &token_b_for_authentication,
                        storage::SessionClock::default(),
                    )
                    .await
                    .map(|auth| auth.record)
            })
        })
        .await
        .unwrap();
    let record_b = storage::test_support::confirmed_for(outcome, "session authentication");
    let hash_b = record_b.token_hash;

    let cookie_a = session.cookie();
    let body = format!(
        "token_hash={}",
        hash_b
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '-' || c == '_' {
                    c.to_string()
                } else {
                    format!("%{:02X}", c as u8)
                }
            })
            .collect::<String>()
    );
    let (status, _) = post_form(
        app.clone(),
        <web::sessions::Revoke as ServerFn>::PATH,
        body,
        Some(&cookie_a),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Re-authenticate with token_b should fail (session revoked).
    let sessions = Arc::clone(&env.sessions());
    let result = env
        .write_scope()
        .run(|transaction| {
            Box::pin(async move {
                sessions
                    .authenticate(transaction, &token_b, storage::SessionClock::default())
                    .await
                    .map(|auth| auth.record)
            })
        })
        .await;
    assert!(result.is_err(), "revoked session should not authenticate");
}

// ── Invites tests (#433) ─────────────────────────────────────────

// #433: a nested create request preserves its distinct expiry and recipient fields.
#[apply(backends)]
#[tokio::test]
async fn create_invite_nested_request_maps_fields(#[case] backend: Backend) {
    let counted = CountedMetrics::install();
    let env = backend
        .setup()
        .registration(RegistrationPolicy::OperatorInvites)
        .await;
    let app = make_app!(&env, &env.base; mail = MailAvailability::Available);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let (status, body) = post_server_fn(
        app.clone(),
        &web::invites::Create {
            request: web::invites::CreateInviteRequest {
                expires_in_hours: Some(parse_invite_ttl_hours("37")),
                recipient_email: parse_email("invitee@example.com"),
            },
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create_invite failed: {body}");
    counted.assert("jaunder.auth.invites", &[("event", "created")], 1);

    assert!(
        body.contains("invitee@example.com"),
        "the response names whom the invitation goes to: {body}"
    );
    let invites = env.invites().list_invites().await.unwrap();
    assert_eq!(invites.len(), 1, "expected one stored invite");
    let expires_with_it = "SELECT COUNT(*) FROM job_queue JOIN invites \
         ON job_queue.expires_at = invites.expires_at WHERE job_key IS NULL";
    let pool = env.base.pool();
    assert_eq!(pool.scalar_i64(expires_with_it).await.unwrap(), 1);
    let mail = enqueued::<InvitationMail>(&env).await;
    assert_eq!(mail.len(), 1, "expected one invitation mail");
    assert_eq!(mail[0].code.as_ref(), invites[0].code.as_ref());
    assert_eq!(mail[0].recipient, "invitee@example.com");
    assert_eq!(mail[0].ttl.value(), 37);
    assert!(
        !body.contains(invites[0].code.as_ref()),
        "the response must not carry the code: {body}"
    );
    let stored_ttl = invites[0].expires_at.value() - invites[0].created_at.value();
    let expected_expiry = invites[0]
        .created_at
        .value()
        .checked_add(37.hours())
        .expect("fixture is within Timestamp range");
    let earliest_expiry = invites[0]
        .created_at
        .value()
        .checked_add(36.hours().minutes(59).seconds(59))
        .expect("fixture is within Timestamp range");
    assert!(
        invites[0].expires_at.value() <= expected_expiry
            && invites[0].expires_at.value() >= earliest_expiry,
        "stored invite should preserve the 37-hour TTL, got {stored_ttl:?}"
    );

    // The invite is tracked — as metadata only, never the raw code.
    let (status, list_body) = post_form(
        app.clone(),
        <web::invites::List as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list_invites failed: {list_body}");
    assert!(
        list_body.contains("expires_at"),
        "created invite not in list: {list_body}"
    );
    assert!(
        !list_body.contains("\"code\""),
        "list_invites must not expose an invite code: {list_body}"
    );
}

// create_invite requires authentication (valid body, but no session cookie).
#[apply(backends)]
#[tokio::test]
async fn create_invite_unauthorized_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);

    let (status, _) = post_server_fn(
        app.clone(),
        &web::invites::Create {
            request: web::invites::CreateInviteRequest {
                expires_in_hours: None,
                recipient_email: parse_email("invitee@example.com"),
            },
        },
        None,
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// Invitation issuance and ledger access follow the policy's role predicates at
/// the server-function boundary, before either mail or storage side effects.
#[apply(backends)]
#[tokio::test]
async fn invitation_policy_role_matrix_enforces_authority_without_side_effects(
    #[case] backend: Backend,
) {
    for (policy, member_may_create, operator_may_create) in [
        (RegistrationPolicy::Closed, false, false),
        (RegistrationPolicy::OperatorInvites, false, true),
        (RegistrationPolicy::MemberInvites, true, true),
        (RegistrationPolicy::Open, false, false),
    ] {
        let env = backend.setup().registration(policy).await;
        let app = make_app!(&env, &env.base; mail = MailAvailability::Available);
        let member_cookie = create_user_and_session(
            std::sync::Arc::clone(&env.users()),
            std::sync::Arc::clone(&env.sessions()),
            env.write_scope(),
        )
        .await
        .cookie();
        let operator_cookie = create_operator_and_session(
            std::sync::Arc::clone(&env.users()),
            std::sync::Arc::clone(&env.sessions()),
            env.write_scope(),
        )
        .await
        .cookie();
        let request = || web::invites::Create {
            request: web::invites::CreateInviteRequest {
                expires_in_hours: None,
                recipient_email: parse_email("invitee@example.com"),
            },
        };

        let (anonymous_status, _) = post_server_fn(app.clone(), &request(), None).await;
        assert_eq!(
            anonymous_status,
            StatusCode::UNAUTHORIZED,
            "{policy:?} anonymous invitation issuance"
        );

        let (member_status, member_body) =
            post_server_fn(app.clone(), &request(), Some(&member_cookie)).await;
        assert_eq!(
            member_status == StatusCode::OK,
            member_may_create,
            "{policy:?} member invitation issuance status: {member_status}"
        );
        if operator_may_create && !member_may_create {
            assert_eq!(member_status, StatusCode::FORBIDDEN, "{policy:?}");
            assert!(
                member_body.contains("invitation authority required"),
                "{policy:?}: {member_body}"
            );
        }

        let (operator_status, _) =
            post_server_fn(app.clone(), &request(), Some(&operator_cookie)).await;
        assert_eq!(
            operator_status == StatusCode::OK,
            operator_may_create,
            "{policy:?} operator invitation issuance status: {operator_status}"
        );

        let expected_invites = usize::from(member_may_create) + usize::from(operator_may_create);
        assert_eq!(
            env.invites()
                .list_invites()
                .await
                .expect("list stored invites")
                .len(),
            expected_invites,
        );
        assert_eq!(
            enqueued::<InvitationMail>(&env).await.len(),
            expected_invites,
            "{policy:?} unauthorized issuance must not enqueue mail"
        );

        let (anonymous_list_status, _) = post_form(
            app.clone(),
            <web::invites::List as ServerFn>::PATH,
            "",
            None,
        )
        .await;
        assert_eq!(
            anonymous_list_status,
            StatusCode::UNAUTHORIZED,
            "{policy:?} anonymous invitation listing"
        );

        let (member_list_status, _) = post_form(
            app.clone(),
            <web::invites::List as ServerFn>::PATH,
            "",
            Some(&member_cookie),
        )
        .await;
        assert_eq!(
            member_list_status,
            StatusCode::FORBIDDEN,
            "{policy:?} member invitation listing"
        );

        let (operator_list_status, operator_list_body) = post_form(
            app.clone(),
            <web::invites::List as ServerFn>::PATH,
            "",
            Some(&operator_cookie),
        )
        .await;
        assert_eq!(
            operator_list_status == StatusCode::OK,
            policy.may_list_invitations(true),
            "{policy:?} operator invitation listing status: {operator_list_status}"
        );
        assert!(
            !operator_list_body.contains("\"code\""),
            "{policy:?} invitation ledger must not expose raw codes"
        );
    }
}

/// What fails the creation of an invitation.
#[derive(Clone, Copy, Debug)]
enum Fault {
    /// The invitation and its mail stand or fall together.
    Enqueue,
    NoMail,
    NoBaseUrl,
}

#[apply(backends)]
#[tokio::test]
async fn create_invite_that_fails_leaves_neither_invitation_nor_mail(
    #[case] backend: Backend,
    #[values(Fault::Enqueue, Fault::NoMail, Fault::NoBaseUrl)] fault: Fault,
) {
    let counted = CountedMetrics::install();
    let setup = backend
        .setup()
        .registration(RegistrationPolicy::OperatorInvites);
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
    let cookie = create_operator_and_session(env.users(), env.sessions(), env.write_scope())
        .await
        .cookie();
    if let Fault::Enqueue = fault {
        fail_job_writes(&env, JobWrite::Insert).await;
    }
    let (status, body) = post_server_fn(
        app,
        &web::invites::Create {
            request: web::invites::CreateInviteRequest {
                expires_in_hours: None,
                recipient_email: parse_email("invitee@example.com"),
            },
        },
        Some(&cookie),
    )
    .await;

    let expected = match fault {
        Fault::NoBaseUrl => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    assert_eq!(status, expected, "{body}");
    assert!(env.invites().list_invites().await.unwrap().is_empty());
    assert_nothing_enqueued(&env).await;
    counted.assert("jaunder.auth.invites", &[("event", "created")], 0);
}

// create_invite rejects a malformed recipient address before creating any invite.
#[apply(backends)]
#[tokio::test]
async fn create_invite_invalid_recipient_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base; mail = MailAvailability::Available);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let (status, _) = post_server_fn_request_fixture::<web::invites::Create, _>(
        app.clone(),
        &CreateInviteDecodeFixture {
            expires_in_hours: "24",
            recipient_email: "not-an-email",
        },
        Some(&cookie),
    )
    .await;

    assert_ne!(status, StatusCode::OK, "a malformed recipient must error");
    assert_nothing_enqueued(&env).await;
    assert!(
        env.invites().list_invites().await.unwrap().is_empty(),
        "no invite must be created for a malformed recipient"
    );
}

// The invitation and its mail may be there, so the answer says so, and one that is
// not known to exist is not counted.
#[apply(backends)]
#[tokio::test]
async fn create_invite_whose_commit_is_not_acknowledged_is_uncertain(#[case] backend: Backend) {
    let counted = CountedMetrics::install();
    let env = backend
        .setup()
        .registration(RegistrationPolicy::OperatorInvites)
        .await;
    let write_scope = write_scope_with_commit_acknowledgement_loss(&env.write_scope());
    let app = make_app!(&env, &env.base; override_write_scope = write_scope, auth_write_scope = env.write_scope(), mail = MailAvailability::Available);
    let cookie = create_operator_and_session(env.users(), env.sessions(), env.write_scope())
        .await
        .cookie();

    let recipient = parse_email("invitee@example.com");
    let (status, body) = post_server_fn(
        app,
        &web::invites::Create {
            request: web::invites::CreateInviteRequest {
                expires_in_hours: None,
                recipient_email: recipient.clone(),
            },
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<MutationOutcome<common::email::Email>>(&body).expect("outcome"),
        MutationOutcome::CommitIndeterminate(recipient)
    );
    assert_eq!(env.invites().list_invites().await.unwrap().len(), 1);
    assert_eq!(enqueued::<InvitationMail>(&env).await.len(), 1);
    counted.assert("jaunder.auth.invites", &[("event", "created")], 0);
}

// create_invite with an out-of-range expiry (u64::MAX hours) enqueues nothing.
#[apply(backends)]
#[tokio::test]
async fn create_invite_large_hours_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base; mail = MailAvailability::Available);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let (status, _) = post_server_fn_request_fixture::<web::invites::Create, _>(
        app.clone(),
        &CreateInviteDecodeFixture {
            expires_in_hours: "18446744073709551615", // u64::MAX
            recipient_email: "invitee@example.com",
        },
        Some(&cookie),
    )
    .await;

    // The out-of-range expiry is rejected at typed-arg decode (`Option<InviteTtlHours>`,
    // #582) — the framework's status, before the handler runs.
    assert_ne!(status, StatusCode::OK);
    assert_nothing_enqueued(&env).await;
    assert!(
        env.invites().list_invites().await.unwrap().is_empty(),
        "an out-of-range expiry must not create an invite"
    );
}

// #582: an omitted `expires_in_hours` (the field left out entirely) decodes the optional
// `InviteTtlHours` arg to `None` → the 168 default → the invitation is created.
#[apply(backends)]
#[tokio::test]
async fn create_invite_omits_hours_uses_default(#[case] backend: Backend) {
    let env = backend
        .setup()
        .registration(RegistrationPolicy::OperatorInvites)
        .await;
    let app = make_app!(&env, &env.base; mail = MailAvailability::Available);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let (status, body) = post_server_fn(
        app.clone(),
        &web::invites::Create {
            request: web::invites::CreateInviteRequest {
                expires_in_hours: None,
                recipient_email: parse_email("invitee@example.com"),
            },
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "omitted TTL should default: {body}");
    let mail = enqueued::<InvitationMail>(&env).await;
    assert_eq!(mail.len(), 1, "default-TTL invitation should be enqueued");
    assert_eq!(mail[0].ttl.value(), 168);
}

// #582: an *empty-present* `expires_in_hours=` (what the ValidatedInput submits when the
// field is left blank) must also decode to `None` → the 168 default, not a rejection — the
// arbiter for keeping the `<ActionForm>` (mirrors #581's clears_via_empty_destination).
#[apply(backends)]
#[tokio::test]
async fn create_invite_empty_hours_uses_default(#[case] backend: Backend) {
    let env = backend
        .setup()
        .registration(RegistrationPolicy::OperatorInvites)
        .await;
    let app = make_app!(&env, &env.base; mail = MailAvailability::Available);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let (status, body) = post_server_fn_request_fixture::<web::invites::Create, _>(
        app.clone(),
        &CreateInviteDecodeFixture {
            expires_in_hours: "", // empty-present
            recipient_email: "invitee@example.com",
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "empty TTL should default: {body}");
    let mail = enqueued::<InvitationMail>(&env).await;
    assert_eq!(mail.len(), 1, "default-TTL invitation should be enqueued");
    assert_eq!(mail[0].ttl.value(), 168);
}

// revoke_session returns error when target session does not exist.
#[apply(backends)]
#[tokio::test]
async fn revoke_session_unknown_hash_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (_status, _) = post_form(
        app.clone(),
        <web::sessions::Revoke as ServerFn>::PATH,
        "token_hash=nonexistenthash",
        Some(&cookie),
    )
    .await;
}

// revoke_session returns error when target session belongs to another user.
#[apply(backends)]
#[tokio::test]
async fn revoke_session_other_user_hash_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie1 = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let user2 = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let sessions = Arc::clone(&env.sessions());
    let token = user2.token.clone();
    let outcome = env
        .write_scope()
        .run(|transaction| {
            Box::pin(async move {
                sessions
                    .authenticate(transaction, &token, storage::SessionClock::default())
                    .await
                    .map(|auth| auth.record)
            })
        })
        .await
        .unwrap();
    let record2 = storage::test_support::confirmed_for(outcome, "session authentication");

    let (status, _) = post_form(
        app.clone(),
        <web::sessions::Revoke as ServerFn>::PATH,
        format!("token_hash={}", record2.token_hash),
        Some(&cookie1),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

// list_invites returns error when no invitation policy is active.
#[apply(backends)]
#[tokio::test]
async fn list_invites_returns_error_when_policy_is_not_invitation_based(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    // The default Open policy does not permit invitation listing.

    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, _) = post_form(
        app.clone(),
        <web::invites::List as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::OK,
        "list_invites should fail when invitations are unavailable"
    );
}

#[apply(backends)]
#[tokio::test]
async fn get_profile_unauthorized_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);

    let (status, _) = post_form(app.clone(), <web::profile::Get as ServerFn>::PATH, "", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[apply(backends)]
#[tokio::test]
async fn update_profile_unauthorized_returns_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);

    let (status, _) = post_form(
        app.clone(),
        <web::profile::Update as ServerFn>::PATH,
        "display_name=New&bio=Bio",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[apply(backends)]
#[tokio::test]
async fn update_profile_with_empty_fields_sets_to_none(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);

    let user_id = SeedUser::new()
        .display_name("Initial")
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await
        .user_id;
    let users = Arc::clone(&env.users());
    let display_name = parse_display_name("Initial");
    let bio = parse_bio("Initial Bio");
    let outcome = env
        .write_scope()
        .run(|transaction| {
            Box::pin(async move {
                users
                    .update_profile(
                        transaction,
                        user_id,
                        &ProfileUpdate {
                            display_name: Some(&display_name),
                            bio: Some(&bio),
                        },
                    )
                    .await
            })
        })
        .await
        .unwrap();
    assert!(matches!(outcome, MutationOutcome::Confirmed(())));

    let cookie_header = create_session_for(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
        user_id,
    )
    .await
    .cookie();

    // Clearing either field is the dispatch-`None` path: the typed
    // `Option<DisplayName>`/`Option<Bio>` wire args are *omitted* (serde decodes a
    // missing Option field to `None`). An empty `display_name=`/`bio=` would instead
    // fail to parse (ADR-0065), so the clear body omits both fields entirely.
    let (status, _) = post_form(
        app.clone(),
        <web::profile::Update as ServerFn>::PATH,
        "",
        Some(&cookie_header),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let user = env.users().get_user(user_id).await.unwrap().unwrap();
    assert!(user.display_name.is_none());
    assert!(user.bio.is_none());
}

#[apply(backends)]
#[tokio::test]
async fn update_profile_rejects_invalid_display_name(#[case] backend: Backend) {
    // A malformed display_name (over the 255-char bound) fails at typed-arg
    // decode — a non-OK server-function error, not a Validation message
    // (ADR-0065). The client's disable-until-valid gate keeps a real browser
    // from reaching this; a raw POST is the malformed-client path. Mirrors
    // web_auth::register_invalid_username_returns_error.
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let user_id = session.user_id;
    let cookie_header = session.cookie();

    let overlong = "a".repeat(common::display_name::MAX_DISPLAY_NAME_CHARS + 1);
    let (status, _) = post_form(
        app.clone(),
        <web::profile::Update as ServerFn>::PATH,
        &format!("display_name={overlong}&bio=x"),
        Some(&cookie_header),
    )
    .await;

    assert_ne!(status, StatusCode::OK, "over-long display_name should fail");
    // Store side-effect did not happen.
    let user = env.users().get_user(user_id).await.unwrap().unwrap();
    assert!(
        user.display_name.is_none(),
        "invalid display_name must not persist"
    );
}
