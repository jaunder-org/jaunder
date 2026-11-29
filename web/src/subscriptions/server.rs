//! Host-only support for the subscription endpoints: author resolution + tests.

use crate::error::InternalError;
use common::ids::UserId;
use common::username::Username;
use storage::UserStorage;

/// Resolves an author `user_id` from a validated username, rejecting the
/// caller's own username (self-subscribe) and an unknown username.
///
/// Takes the `users` handle as a parameter rather than reading it from context,
/// keeping it a pure helper its callers wire up.
pub(crate) async fn resolve_author(
    users: &dyn UserStorage,
    author_username: &Username,
    viewer_user_id: UserId,
) -> Result<UserId, InternalError> {
    let author = users
        .get_user_by_username(author_username)
        .await?
        .ok_or_else(|| InternalError::not_found("user"))?;
    if author.user_id == viewer_user_id {
        return Err(InternalError::validation("cannot subscribe to yourself"));
    }
    Ok(author.user_id)
}

#[cfg(test)]
mod tests {
    use super::super::is_subscribed;
    use crate::error::WebError;
    use crate::test_support::auth_parts;
    use common::ids::UserId;
    use common::test_support::parse_username;
    use common::time::UtcInstant;
    use common::visibility::ViewerIdentity;
    use leptos::prelude::provide_context;
    use leptos::reactive::owner::Owner;
    use std::sync::Arc;
    use storage::{
        EmailVerified, MockSubscriptionStorage, MockUserStorage, OperatorStatus,
        SubscriptionStorage, UserRecord, UserStorage,
    };

    fn user(user_id: UserId, username: &str) -> UserRecord {
        UserRecord {
            user_id,
            username: parse_username(username),
            display_name: None,
            bio: None,
            created_at: UtcInstant::now(),
            last_authenticated_at: None,
            email: None,
            email_verified: EmailVerified::UNVERIFIED,
            is_operator: OperatorStatus::STANDARD,
        }
    }

    // guard:no-backend — mock store
    #[tokio::test]
    async fn is_subscribed_propagates_an_author_lookup_failure() {
        let owner = Owner::new();
        owner.set();
        provide_context(auth_parts(UserId::from(1), "alice"));
        let mut users = MockUserStorage::new();
        users
            .expect_get_user_by_username()
            .returning(|_username| Err(sqlx::Error::PoolClosed));
        provide_context(Arc::new(users) as Arc<dyn UserStorage>);
        provide_context(Arc::new(MockSubscriptionStorage::new()) as Arc<dyn SubscriptionStorage>);

        let result = is_subscribed(parse_username("bob")).await;
        drop(owner);
        assert!(matches!(result, Err(WebError::Storage { .. })));
    }

    // guard:no-backend — mock store
    #[tokio::test]
    async fn is_subscribed_returns_false_when_viewing_own_profile() {
        let owner = Owner::new();
        owner.set();
        provide_context(auth_parts(UserId::from(1), "alice"));
        let mut users = MockUserStorage::new();
        users
            .expect_get_user_by_username()
            .returning(|_username| Ok(Some(user(UserId::from(1), "alice"))));
        provide_context(Arc::new(users) as Arc<dyn UserStorage>);
        let mut subscriptions = MockSubscriptionStorage::new();
        subscriptions
            .expect_is_subscriber()
            .withf(|author, viewer| {
                *author == UserId::from(1) && *viewer == ViewerIdentity::local(UserId::from(1))
            })
            .times(1)
            .returning(|_author, _viewer| Ok(false));
        provide_context(Arc::new(subscriptions) as Arc<dyn SubscriptionStorage>);

        let result = is_subscribed(parse_username("alice")).await;
        drop(owner);
        assert!(!result.unwrap());
    }
}
