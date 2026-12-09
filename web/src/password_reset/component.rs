//! Password-reset vertical — wasm-only UI (ADR-0070): the forgot-password and
//! reset-password pages.

use super::api::{Confirm, ConfirmPasswordResetRequest, Request};
use crate::error::WebError;
use crate::forms::{self, Field, ValidatedInput};
use crate::topbar::Topbar;
use common::{
    MutationOutcome, password::PasswordShape, password_reset::PasswordResetIdentifier,
    token::RawToken,
};
use leptos::prelude::*;
use leptos_router::components::Redirect;

/// Username-or-email form for requesting a password reset.
///
/// On success renders a neutral confirmation message; accepted requests never
/// await or expose account-dependent delivery work.
#[component]
pub fn ForgotPasswordPage() -> impl IntoView {
    let request_action = ServerAction::<Request>::new();
    let identifier = Field::<PasswordResetIdentifier>::new();

    view! {
        <Topbar title="Forgot Password" sub="Recover access" />
        <div class="j-scroll">
            <div class="j-page">
                <ActionForm action=request_action>
                    <ValidatedInput<PasswordResetIdentifier>
                        label="Username or email"
                        name="identifier"
                        autocomplete="username"
                        field=identifier
                    />
                    <button
                        type="submit"
                        class="j-btn is-primary"
                        prop:disabled=move || !identifier.is_valid()
                    >
                        "Send reset link"
                    </button>
                </ActionForm>
                {move || {
                    request_action
                        .value()
                        .get()
                        .map(|result: Result<(), WebError>| match result {
                            Ok(()) => {
                                view! {
                                    <p>
                                        "If there is a verified email address on file, a reset link will be sent to it."
                                    </p>
                                }
                                    .into_any()
                            }
                            Err(error) => {
                                let message = error.to_string();
                                view! { <p class="error">{message}</p> }.into_any()
                            }
                        })
                }}
            </div>
        </div>
    }
}

/// Reads the `token` query parameter; shows a new-password form.
/// On success redirects to `/login`.
#[component]
pub fn ResetPasswordPage() -> impl IntoView {
    use leptos_router::hooks::use_query_map;

    // The reset token arrives in the URL (`?token=…`) from the emailed reset link,
    // not typed by hand. Read and parse it once at mount — a plain read is safe here
    // because the app is CSR (no SSR-hydration race; see the spec/#433).
    let token = use_query_map()
        .read()
        .get("token")
        .and_then(|value| value.parse::<RawToken>().ok());
    let confirm_action = ServerAction::<Confirm>::new();
    let new_password = Field::<PasswordShape>::new();
    let (disabled, submit) = forms::server_action_submit(confirm_action, move || {
        token
            .clone()
            .zip(new_password.value().parse().ok())
            .map(|(token, new_password)| Confirm {
                request: ConfirmPasswordResetRequest {
                    token,
                    new_password,
                },
            })
    });

    view! {
        <Topbar title="Reset Password" sub="Set a new password" />
        <div class="j-scroll">
            <div class="j-page">
                <form on:submit=submit>
                    <ValidatedInput<PasswordShape>
                        label="New password"
                        name="new_password"
                        input_type="password"
                        autocomplete="new-password"
                        field=new_password
                    />
                    <button
                        type="submit"
                        class="j-btn is-primary"
                        prop:disabled=move || disabled.get()
                    >
                        "Set new password"
                    </button>
                </form>
                {move || {
                    confirm_action
                        .value()
                        .get()
                        .map(|result: Result<MutationOutcome<()>, WebError>| {
                            match crate::mutation_feedback::classify(
                                result,
                                "Your password may have been reset, but its status could not be confirmed. Refresh to check.",
                            ) {
                                crate::mutation_feedback::MutationFeedback::Confirmed(()) => {
                                    view! { <Redirect path="/login" /> }.into_any()
                                }
                                crate::mutation_feedback::MutationFeedback::Error(message) => {
                                    view! { <p class="error">{message}</p> }.into_any()
                                }
                            }
                        })
                }}
            </div>
        </div>
    }
}
