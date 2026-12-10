//! Wasm-only operator `WebSub` settings and recovery UI.

use crate::error::WebError;
use crate::forms::{self, Field, ValidatedBareInput};
use crate::mutation_feedback::{self, MutationFeedback};
use crate::topbar::Topbar;
use crate::websub::{
    self, DeadLetterCursor, DeadLetterPage, DeadLetterRow, RedriveDeadLetters, UpdateWebsubHub,
};
use common::MutationOutcome;
use common::ids::JobId;
use common::pagination::PageSize;
use common::tagged_url::HubUrl;
use leptos::prelude::*;

#[component]
pub fn WebsubPage() -> impl IntoView {
    let update = ServerAction::<UpdateWebsubHub>::new();
    let settings = Resource::new(
        move || update.version().get(),
        |_| websub::get_websub_settings(),
    );
    view! {
        <Topbar title="WebSub" sub="Operations" />
        <div class="j-scroll">
            <div class="j-settings">
                <Suspense fallback=|| {
                    view! { <p class="j-loading">"Loading\u{2026}"</p> }
                }>
                    {move || Suspend::new(async move {
                        match settings.await {
                            Ok(settings) => {
                                hub_form(settings.hub_url.as_deref().unwrap_or_default(), update)
                                    .into_any()
                            }
                            Err(error) => {
                                view! { <p class="error">{error.to_string()}</p> }.into_any()
                            }
                        }
                    })}
                </Suspense>
                {move || mutation_flash(update.value().get(), "WebSub hub saved.")}
                <div class="j-card j-websub-recovery-guidance" data-test="websub-recovery-guidance">
                    <p>
                        "Dead-lettered work is Syndication Feed work whose automatic processing stopped after retries were exhausted or publication encountered a terminal, non-retryable failure."
                    </p>
                    <p>"Dead-letter rows are retained for seven days."</p>
                </div>
                <DeadLetterList />
            </div>
        </div>
    }
}

fn hub_form(initial: &str, action: ServerAction<UpdateWebsubHub>) -> impl IntoView {
    let hub = Field::<HubUrl>::optional_prefilled(initial);
    let submit = move |_| {
        action.dispatch(UpdateWebsubHub {
            hub_url: hub.parsed(),
        });
    };
    view! {
        <div class="j-card">
            <div class="j-card-head">
                <div>
                    <h2>"WebSub hub"</h2>
                    <div class="j-sub">"Configure the hub used to announce regenerated feeds."</div>
                </div>
            </div>
            <div class="j-form-body">
                <label class="j-form-field">
                    <span class="j-form-label">"Hub URL"</span>
                    <ValidatedBareInput<HubUrl>
                        name="hub_url"
                        field=hub
                        placeholder=Some("https://hub.example/")
                        class=Some("j-form-input")
                    />
                </label>
                {forms::validated_error(
                    hub.error(),
                    Signal::derive(move || hub.is_touched()),
                    |message| view! { <p class="error">{message}</p> }.into_any(),
                )}
            </div>
            <div class="j-form-actions">
                <button
                    type="button"
                    class="j-btn is-primary"
                    prop:disabled=move || !hub.is_valid()
                    on:click=submit
                >
                    "Save WebSub Hub"
                </button>
            </div>
        </div>
    }
}

/// Both kinds of feed job in one newest-first list, each row naming its kind, so
/// that one keyset cursor pages them all.
#[component]
fn DeadLetterList() -> impl IntoView {
    let cursor = RwSignal::new(None::<DeadLetterCursor>);
    let selection = RwSignal::new(Vec::new());
    let redrive = ServerAction::<RedriveDeadLetters>::new();
    Effect::new(move |_| {
        if let Some(Ok(MutationOutcome::Confirmed(()))) = redrive.value().get() {
            cursor.set(None);
        }
    });
    let page = Resource::new(
        move || (cursor.get(), redrive.version().get()),
        move |(cursor, _)| websub::list_dead_letters(cursor, PageSize::default()),
    );
    // Every redrive refetches the page, whose rows render unchecked, so the
    // selection is spent when it is sent rather than when the outcome arrives:
    // a row checked after the refetch is never cleared by a late outcome.
    let submit = move |_| {
        redrive.dispatch(RedriveDeadLetters {
            ids: selection.get_untracked(),
        });
        selection.set(Vec::new());
    };
    view! {
        <div class="j-card" data-test="websub-dead-letters">
            <div class="j-card-head">
                <div>
                    <h2>"Dead letters"</h2>
                    <div class="j-sub">
                        <p>
                            "A feed.regenerate job could not rebuild its cached public Syndication Feed representation. Review the diagnostic and correct storage, site identity, or configuration problems before redriving."
                        </p>
                        <p>
                            "A feed.publish job could not send a WebSub Publish Ping after regeneration. Review the diagnostic and correct the WebSub Hub, network, HTTP, or redirect problem before redriving."
                        </p>
                    </div>
                </div>
            </div>
            <Suspense fallback=|| {
                view! { <p class="j-loading">"Loading\u{2026}"</p> }
            }>
                {move || Suspend::new(async move {
                    match page.await {
                        Ok(page) => dead_letter_table(page, selection, cursor).into_any(),
                        Err(error) => view! { <p class="error">{error.to_string()}</p> }.into_any(),
                    }
                })}
            </Suspense>
            <p class="j-websub-redrive-guidance">
                "Address the reported cause, then select rows to redrive. If any selected row is stale or no longer dead-lettered, none are redriven."
            </p>
            <div class="j-form-actions">
                <button
                    type="button"
                    class="j-btn is-primary"
                    data-test="websub-redrive"
                    prop:disabled=move || selection.get().is_empty()
                    on:click=submit
                >
                    "Redrive selected"
                </button>
            </div>
            {move || mutation_flash(
                redrive.value().get(),
                "Selected dead-letter jobs queued for redrive.",
            )}
        </div>
    }
}

fn dead_letter_table(
    page: DeadLetterPage,
    selection: RwSignal<Vec<JobId>>,
    cursor: RwSignal<Option<DeadLetterCursor>>,
) -> impl IntoView {
    if page.jobs.is_empty() {
        return view! { <p class="j-websub-empty">"No feed work is currently dead-lettered."</p> }
            .into_any();
    }
    let next = page.next_cursor;
    view! {
        <table class="j-table">
            <thead>
                <tr>
                    <th>"Select"</th>
                    <th>"Job"</th>
                    <th>"Kind"</th>
                    <th>"Feed"</th>
                    <th>"Attempts"</th>
                    <th>"Terminal time"</th>
                    <th>"Diagnostic"</th>
                </tr>
            </thead>
            <tbody>
                {page
                    .jobs
                    .into_iter()
                    .map(move |row| dead_letter_row(row, selection))
                    .collect_view()}
            </tbody>
        </table>
        {next
            .map(|next| {
                view! {
                    <button
                        type="button"
                        class="j-btn"
                        data-test="websub-next-page"
                        on:click=move |_| cursor.set(Some(next))
                    >
                        "Next page"
                    </button>
                }
            })}
    }
    .into_any()
}

fn dead_letter_row(row: DeadLetterRow, selection: RwSignal<Vec<JobId>>) -> impl IntoView {
    let id = row.id;
    view! {
        <tr>
            <td>
                <input
                    type="checkbox"
                    aria-label=format!("Select job {id}")
                    prop:checked=move || selection.with(|selected| selected.contains(&id))
                    on:change=move |event| {
                        selection
                            .update(|selected| {
                                if event_target_checked(&event) {
                                    selected.push(id);
                                } else {
                                    selected.retain(|selected_id| *selected_id != id);
                                }
                            });
                    }
                />
            </td>
            <td>{id.to_string()}</td>
            <td>{row.kind}</td>
            <td>{row.feed_path.unwrap_or_default()}</td>
            <td>{row.attempts}</td>
            <td>{row.terminal_at.to_string()}</td>
            <td>{row.diagnostic.unwrap_or_default()}</td>
        </tr>
    }
}

fn mutation_flash(
    result: Option<Result<MutationOutcome<()>, WebError>>,
    success: &'static str,
) -> Option<AnyView> {
    result.map(|result| {
        match mutation_feedback::classify(result, "The save outcome is unknown; reload to verify.")
        {
            MutationFeedback::Confirmed(()) => {
                view! { <p class="success">{success}</p> }.into_any()
            }
            MutationFeedback::Error(error) => view! { <p class="error">{error}</p> }.into_any(),
        }
    })
}
