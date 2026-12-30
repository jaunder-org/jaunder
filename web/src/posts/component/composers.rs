use leptos::prelude::*;

use crate::auth;
use crate::error::{WebError, WebResult};
use crate::forms::{Field, ValidatedInput, ValidatedTextarea};
use crate::icon::{IconButtonContent, Icons};
use crate::media::MediaUpload;
use crate::posts;
use crate::posts::{
    ClassifiedSavedPost, ComposeState, ComposerMediaState, Create, CreatePublication,
    InvalidSchedule, NamedAudienceState, PublicationTimeEditState,
};
use crate::tags::TagInput;
use crate::topbar::Topbar;
use common::MutationOutcome;
use common::post_body::PostBody;
use common::post_summary::PostSummary;
use common::post_update::{PublicationState, slug_is_frozen};
use common::render::PostFormat;
use common::slug::Slug;
use common::time::{self, UtcInstant};

use super::audience::AudiencePickerWithState;
use super::{audience, support};

/// The Markdown/Org format group shared by every post editor. Renders one button per
/// user-selectable `PostFormat` — those carrying a `strum` editor message; `Html` has none
/// (renderer-internal, #445), so it is filtered out. Adding a format is a one-attribute change
/// on `PostFormat`, not new markup here.
#[component]
fn FormatToggle(
    format: RwSignal<PostFormat>,
    on_change: Callback<PostFormat>,
    #[prop(default = Signal::derive(|| true))] ready: Signal<bool>,
) -> impl IntoView {
    use strum::{EnumMessage, VariantArray};
    view! {
        <fieldset class="j-form-field j-composer-group">
            <legend class="j-form-label">"Format"</legend>
            <div class="j-seg">
                {PostFormat::VARIANTS
                    .iter()
                    .copied()
                    .filter_map(|f| f.get_message().map(|label| (f, label)))
                    .map(|(f, label)| {
                        view! {
                            <button
                                type="button"
                                class=move || {
                                    if ready.get() && format.get() == f {
                                        "j-btn is-selected"
                                    } else {
                                        "j-btn"
                                    }
                                }
                                aria-pressed=move || {
                                    if ready.get() && format.get() == f { "true" } else { "false" }
                                }
                                prop:disabled=move || !ready.get()
                                on:click=move |_| on_change.run(f)
                            >
                                {label}
                            </button>
                        }
                    })
                    .collect_view()}
            </div>
        </fieldset>
    }
}

/// Shared body + format fields used by all post editors.
///
/// Renders a `name="body"` textarea through [`ValidatedTextarea`], so a body that is
/// not a `PostBody` shows the newtype's own message once touched — the same treatment
/// the summary and slug already get (#860). When `show_seg` is true (default), also
/// renders the `.j-seg` format toggle.
///
/// Neither `field_class` nor `textarea_class` has a default, on purpose: `ValidatedTextarea`
/// wraps the control in a `<label>`, which changes what the surrounding flex column lays
/// out, so each caller must name the classes that suit its own layout rather than
/// inheriting a default that only one of the three sites actually wanted.
#[component]
pub fn ComposerFields(
    body: Field<PostBody>,
    format: RwSignal<PostFormat>,
    field_class: &'static str,
    #[prop(default = "Write something\u{2026}")] placeholder: &'static str,
    #[prop(default = 16u32)] rows: u32,
    textarea_class: &'static str,
    /// When false, the `.j-seg` format toggle is not rendered (caller places it elsewhere).
    #[prop(default = true)]
    show_seg: bool,
    /// Optional callback fired on every body input event (e.g. to clear a flash message).
    /// `optional_no_strip`, so a caller holding its own `Option` forwards it as-is rather
    /// than unwrapping it into a do-nothing callback.
    #[prop(optional_no_strip)]
    on_input: Option<Callback<()>>,
) -> impl IntoView {
    view! {
        <ValidatedTextarea<PostBody>
            label="Body"
            name="body"
            field=body
            rows=rows
            placeholder=placeholder
            field_class=field_class
            class=textarea_class
            on_input=on_input
        />
        {show_seg
            .then(move || {
                view! {
                    <FormatToggle format=format on_change=Callback::new(move |f| format.set(f)) />
                }
            })}
    }
}

/// The publication-specific controls rendered in the shared editor toolbar.
#[derive(Clone, Copy)]
pub(super) enum ComposerActions {
    Save {
        publication: PublicationState,
        scheduled: RwSignal<bool>,
        disabled: Signal<bool>,
        unpublish_disabled: Signal<bool>,
        on_save: Callback<bool>,
    },
    Create {
        publish_at: RwSignal<String>,
        scheduled: RwSignal<bool>,
        disabled: Signal<bool>,
        on_save: Callback<bool>,
    },
}

/// The shared body-to-actions flow that identifies every post editor.
#[component]
pub(super) fn ComposerCore(
    state: ComposeState,
    actions: ComposerActions,
    rows: u32,
    placeholder: &'static str,
    textarea_class: &'static str,
    #[prop(optional_no_strip)] on_input: Option<Callback<()>>,
) -> impl IntoView {
    view! {
        <ComposerFields
            body=state.body
            format=state.format
            rows=rows
            placeholder=placeholder
            field_class="j-composer-field"
            textarea_class=textarea_class
            show_seg=false
            on_input=on_input
        />
        <div class="j-composer-toolbar">
            {match actions {
                ComposerActions::Save {
                    publication,
                    scheduled,
                    disabled,
                    unpublish_disabled,
                    on_save,
                } => {
                    view! {
                        <PostSaveActions
                            publication=publication
                            scheduled=scheduled
                            disabled=disabled
                            unpublish_disabled=unpublish_disabled
                            on_save=on_save
                        />
                    }
                        .into_any()
                }
                ComposerActions::Create { publish_at, scheduled, disabled, on_save } => {
                    view! {
                        <CreationPostActions
                            publish_at=publish_at
                            scheduled=scheduled
                            disabled=disabled
                            on_save=on_save
                        />
                    }
                        .into_any()
                }
            }}
        </div>
    }
}

/// One compact composer control whose body stays mounted beneath its own summary.
#[component]
fn ComposerDisclosure(
    control: posts::ComposerControl,
    label: &'static str,
    value: Signal<String>,
    disclosures: posts::ComposerDisclosureState,
    body_id: &'static str,
    #[prop(optional)] wide: bool,
    children: Children,
) -> impl IntoView {
    view! {
        <section class="j-composer-control" class:is-wide=wide>
            <button
                class="j-composer-control-summary"
                type="button"
                aria-expanded=move || {
                    if disclosures.is_open(control) { "true" } else { "false" }
                }
                aria-controls=body_id
                on:click=move |_| disclosures.toggle(control)
            >
                <span class="j-composer-control-label">{label}</span>
                <span class="j-composer-control-value">{move || value.get()}</span>
                <span class="j-composer-control-chevron" aria-hidden="true">
                    "⌄"
                </span>
            </button>
            <div
                id=body_id
                class="j-composer-control-body"
                hidden=move || !disclosures.is_open(control)
            >
                {children()}
            </div>
        </section>
    }
}

/// The always-visible controls shared by every Post composer.
#[component]
pub(super) fn ComposerDetails(state: ComposeState) -> impl IntoView {
    view! {
        <div class="j-composer-details">
            <TagInput tags=state.tags on_change=state.tag_input_changed() />
            <ValidatedTextarea<PostSummary>
                label="Summary"
                name="summary"
                field=state.summary_field
                rows=1
                field_class="j-form-field j-composer-summary"
                placeholder="Optional summary or excerpt"
            />
        </div>
    }
}

/// The uploads-enabled flag that decides whether [`ComposerControlRail`] shows Media.
///
/// Create it once per page, outside any closure that rebuilds the rail. A rail
/// rebuilt with a fresh, unresolved resource suspends the enclosing `<Suspense>`,
/// which blanks the whole editor and moves its save summary under the pointer (#2113).
pub(super) fn load_uploads_enabled() -> Resource<WebResult<bool>> {
    Resource::new(|| (), |()| crate::media::get_uploads_enabled())
}

/// The Media disclosure and its temporary rows for one composer session.
#[component]
fn ComposerMediaDisclosure(
    disclosures: posts::ComposerDisclosureState,
    uploads_enabled: Resource<WebResult<bool>>,
) -> impl IntoView {
    let state = ComposerMediaState::new();
    let summary = Signal::derive(move || state.summary());
    view! {
        {move || match crate::media::upload_presentation(uploads_enabled.get()) {
            crate::media::UploadPresentation::Enabled => {
                view! {
                    <ComposerDisclosure
                        control=posts::ComposerControl::Media
                        label="Media"
                        value=summary
                        disclosures=disclosures
                        body_id="composer-media-control"
                        wide=true
                    >
                        <ComposerMediaField state disclosures />
                    </ComposerDisclosure>
                }
                    .into_any()
            }
            crate::media::UploadPresentation::Error(message) => {
                view! { <p class="error j-composer-control is-wide">{message}</p> }.into_any()
            }
            crate::media::UploadPresentation::Disabled
            | crate::media::UploadPresentation::Loading => ().into_any(),
        }}
    }
}

#[component]
fn ComposerMediaField(
    state: ComposerMediaState,
    disclosures: posts::ComposerDisclosureState,
) -> impl IntoView {
    let add_media = Callback::new(move |url| {
        posts::record_media_upload(state, disclosures, url);
    });
    let report_error = Callback::new(move |message| {
        state.record_error(message);
        disclosures.open(posts::ComposerControl::Media);
    });
    view! {
        <div class="j-composer-media">
            <MediaUpload
                on_uploaded=add_media
                on_error=report_error
                on_uploading=Callback::new(move |active| state.set_uploading(active))
            />
            <div class="j-composer-media-rows">
                {move || {
                    state
                        .rows()
                        .into_iter()
                        .enumerate()
                        .map(|(index, item)| {
                            let image_url = String::from(item.url.clone());
                            let copy_url = image_url.clone();
                            let filename = item.display_filename().into_owned();
                            view! {
                                <div class="j-composer-media-row">
                                    <img class="j-composer-media-thumbnail" src=image_url alt="" />
                                    <span class="j-composer-media-filename">{filename}</span>
                                    <button
                                        class="j-btn is-icon"
                                        type="button"
                                        aria-label="Copy media URL"
                                        on:click=move |_| copy_media_url(copy_url.clone(), state)
                                    >
                                        <IconButtonContent
                                            path=Icons::COPY
                                            tooltip="Copy media URL"
                                        />
                                    </button>
                                    <button
                                        class="j-btn is-icon"
                                        type="button"
                                        aria-label="Dismiss media"
                                        on:click=move |_| state.dismiss(index)
                                    >
                                        <IconButtonContent
                                            path=Icons::MINUS
                                            tooltip="Dismiss media"
                                        />
                                    </button>
                                </div>
                            }
                        })
                        .collect_view()
                }}
            </div>
            {move || state.error().map(|message| view! { <p class="error">{message}</p> })}
        </div>
    }
}

/// Copy a temporary Media URL while keeping clipboard failures visible in the composer.
fn copy_media_url(url: String, state: ComposerMediaState) {
    use leptos::task::spawn_local;

    spawn_local(async move {
        state.settle_copy(client::clipboard::write_text(&url).await.is_ok());
    });
}

/// Provisional publication-time inputs for the full new-Post composer.
///
/// The committed wire value remains on [`ComposeState`]; these fields exist only while
/// the author is choosing a replacement, so neither an incomplete selection nor a
/// cancelled change can leak into a create request.
#[derive(Clone, Copy)]
pub(super) struct CreationSchedule {
    disclosed: RwSignal<bool>,
    date: RwSignal<String>,
    time: RwSignal<String>,
    scheduled: RwSignal<bool>,
    error: RwSignal<Option<String>>,
}

impl CreationSchedule {
    pub(super) fn new() -> Self {
        Self {
            disclosed: RwSignal::new(false),
            date: RwSignal::new(String::new()),
            time: RwSignal::new(String::new()),
            scheduled: RwSignal::new(false),
            error: RwSignal::new(None),
        }
    }

    pub(super) fn restore_committed(self, committed: &str) {
        let (date, time) = committed.split_once('T').unwrap_or(("", ""));
        self.date.set(date.to_owned());
        self.time.set(time.to_owned());
        self.scheduled.set(
            time::strict_utc_instant_from_local(committed)
                .is_some_and(|instant| instant.value() > UtcInstant::now().value()),
        );
        self.error.set(None);
    }

    pub(super) fn is_editing(self) -> bool {
        self.disclosed.get()
    }

    pub(super) fn scheduled(self) -> RwSignal<bool> {
        self.scheduled
    }
}

/// The new-post composer. Renders in one of two shapes over a single
/// [`ComposeState`]: a compact inline row, or the full compose page.
///
/// This component owns only what both shapes share — the state bundle, the
/// async default-audience seed, and the post-create hand-off — so the shape
/// choice is the one branch it carries.
#[component]
pub fn PostCreateForm(
    compact: bool,
    #[prop(into)] on_success: Callback<ClassifiedSavedPost>,
    #[prop(optional)] on_mutation: Option<Callback<bool>>,
    #[prop(default = 6)] rows: u32,
    #[prop(default = "What\u{2019}s on your mind?")] placeholder: &'static str,
    /// Called on every textarea input event (compact mode only).
    #[prop(optional)]
    on_input: Option<Callback<()>>,
    /// Reports whether current creation inputs differ from their initialized values.
    #[prop(optional)]
    on_dirty_change: Option<Callback<bool>>,
) -> impl IntoView {
    let create_action = ServerAction::<Create>::new();
    let state = ComposeState::new();
    let slug_field = Field::<Slug>::optional();
    let schedule = CreationSchedule::new();
    let baseline = RwSignal::new(posts::CreationComposerSnapshot::capture(
        state,
        slug_field,
        schedule.date.get(),
        schedule.time.get(),
    ));

    if let Some(on_dirty_change) = on_dirty_change {
        Effect::new(move |_| {
            on_dirty_change.run(
                posts::CreationComposerSnapshot::capture(
                    state,
                    slug_field,
                    schedule.date.get(),
                    schedule.time.get(),
                ) != baseline.get(),
            );
        });
    }

    let initial_format = RwSignal::new(Ok(posts::InitialFormatState::default()));
    let load_format = Callback::new(move |()| {
        initial_format.set(Ok(posts::InitialFormatState::Loading));
        leptos::task::spawn_local(async move {
            posts::settle_default_format(
                crate::profile::get_default_post_format().await,
                initial_format,
                state,
                baseline,
            );
        });
    });
    load_format.run(());

    let initial_audience = RwSignal::new(posts::InitialAudienceState::default());
    // The composer must paint and accept edits while this request is pending.
    // A tracked Resource would suspend the containing page until it settles.
    leptos::task::spawn_local(async move {
        settle_default_audience(
            posts::get_default_audience_selection().await,
            initial_audience,
            state,
            baseline,
        );
    });

    // Revalidate parent state after either outcome, but reserve success UI and
    // form reset for a confirmed create.
    support::on_settled_ok(
        move || create_action.value().get(),
        move |outcome| {
            if posts::notify_create_settlement(outcome, on_mutation, on_success) {
                state.reset();
                baseline.set(untrack(|| {
                    posts::CreationComposerSnapshot::capture(
                        state,
                        slug_field,
                        schedule.date.get(),
                        schedule.time.get(),
                    )
                }));
            }
        },
    );

    let presentation = posts::creation_composer_presentation(compact);
    view! {
        <CreationComposer
            state=state
            slug_field=slug_field
            schedule=schedule
            create_action=create_action
            initial_audience
            initial_format
            load_format
            rows=rows
            placeholder=placeholder
            layout_class=presentation.layout_class
            textarea_class=presentation.textarea_class
            on_input=on_input
        />
    }
}

/// Apply the host-tested initialization decision to the editor and its dirty baseline.
fn settle_default_audience(
    result: Result<common::visibility::AudienceSelection, WebError>,
    initial_audience: RwSignal<posts::InitialAudienceState>,
    state: ComposeState,
    baseline: RwSignal<posts::CreationComposerSnapshot>,
) {
    let (next, should_seed) = initial_audience.get_untracked().settle(result.is_ok());
    initial_audience.set(next);
    if let Ok(default) = result {
        if should_seed {
            state.audience.set(default.clone());
        }
        baseline.set(baseline.get_untracked().with_audience(default));
    }
}

/// The one creation composer used in both Home and the dedicated writing workspace.
/// Only its outer layout and textarea classes vary with the surrounding page context.
#[component]
fn CreationComposer(
    state: ComposeState,
    slug_field: Field<Slug>,
    schedule: CreationSchedule,
    create_action: ServerAction<Create>,
    initial_audience: RwSignal<posts::InitialAudienceState>,
    initial_format: RwSignal<WebResult<posts::InitialFormatState>>,
    load_format: Callback<()>,
    rows: u32,
    placeholder: &'static str,
    layout_class: &'static str,
    textarea_class: &'static str,
    on_input: Option<Callback<()>>,
) -> impl IntoView {
    let named = audience::load_named_audiences();
    let uploads_enabled = load_uploads_enabled();
    let (submit_disabled, dispatch) = posts::submit_gate(
        state.body,
        Signal::derive(move || {
            !initial_audience.get().can_submit()
                || !initial_format.with(posts::initial_format_ready)
                || !slug_field.is_valid()
                || !state.summary_field.is_valid()
                || schedule.is_editing()
                || state.audience.with(|selection| {
                    named.with(|state| state.selection_for_submit(selection).is_none())
                })
        }),
        Callback::new(move |(body, publish): (PostBody, bool)| {
            let publication = posts::publication_from_local(publish, &state.publish_at.get());
            if initial_audience.get_untracked().can_submit()
                && state.audience.with(|selection| {
                    named.with(|state| state.selection_for_submit(selection).is_some())
                })
            {
                let mut post = state.inputs(body, publication, slug_field.parsed());
                post.timezone = Some(expect_context::<posts::EditingTimezoneNotice>().capture());
                create_action.dispatch(Create { post });
            }
        }),
    );
    view! {
        <CreationFormatStatus initial_format load_format />
        <Show when=move || initial_audience.get().failed()>
            <p class="error">"Could not load the Default Audience. Reload before saving a Post."</p>
        </Show>
        <div class=layout_class>
            <div class="j-compose-body">
                <ComposerCore
                    state=state
                    actions=ComposerActions::Create {
                        publish_at: state.publish_at,
                        scheduled: schedule.scheduled,
                        disabled: submit_disabled,
                        on_save: dispatch,
                    }
                    rows=rows
                    placeholder=placeholder
                    textarea_class=textarea_class
                    on_input=on_input
                />
            </div>
            <aside class="j-compose-aside">
                <ComposerControlRail
                    state=state
                    slug_field=slug_field
                    publication=PublicationState::Draft
                    publication_time=None
                    schedule_error=Signal::derive(|| None::<InvalidSchedule>)
                    creation_schedule=Some(schedule)
                    named=named
                    uploads_enabled=uploads_enabled
                    format_ready=Signal::derive(move || {
                        initial_format.with(posts::initial_format_ready)
                    })
                    on_audience_edit=Callback::new(move |()| {
                        initial_audience.update(|status| *status = status.edited());
                    })
                />
            </aside>
        </div>
        <CreateErrorFlash action=create_action />
    }
}

/// Preference loading does not hide entered content or invent a default format.
#[component]
fn CreationFormatStatus(
    initial_format: RwSignal<WebResult<posts::InitialFormatState>>,
    load_format: Callback<()>,
) -> impl IntoView {
    view! {
        {move || match initial_format.get() {
            Ok(posts::InitialFormatState::Loading) => {
                view! { <p role="status">"Loading Default Post Format…"</p> }.into_any()
            }
            Ok(posts::InitialFormatState::Ready) => ().into_any(),
            Err(error) => {
                view! {
                    <div role="alert">
                        <p class="error">
                            "Could not load the Default Post Format. "{error.to_string()}
                        </p>
                        <button type="button" class="j-btn" on:click=move |_| load_format.run(())>
                            "Retry Default Post Format"
                        </button>
                    </div>
                }
                    .into_any()
            }
        }}
    }
}

/// The create action's error flash shared by both creation surfaces.
#[component]
fn CreateErrorFlash(action: ServerAction<Create>) -> impl IntoView {
    view! {
        {move || {
            action
                .value()
                .get()
                .and_then(|result: Result<MutationOutcome<ClassifiedSavedPost>, WebError>| match result {
                    Ok(MutationOutcome::Confirmed(_)) => None,
                    Ok(MutationOutcome::CommitIndeterminate(_)) => {
                        Some(
                            view! {
                                <p class="error">
                                    "The post may have been saved, but its status could not be confirmed. Refresh to check."
                                </p>
                            }
                                .into_any(),
                        )
                    }
                    Err(error) => {
                        Some(view! { <p class="error">{error.to_string()}</p> }.into_any())
                    }
                })
        }}
    }
}

fn home_scroll_offset() -> f64 {
    leptos::web_sys::window()
        .and_then(|window| window.scroll_y().ok())
        .unwrap_or_default()
}

fn focus_home_composer_toggle(id: &'static str) {
    use leptos::leptos_dom::helpers::request_animation_frame;
    use wasm_bindgen::JsCast;

    request_animation_frame(move || {
        let button = leptos::web_sys::window()
            .and_then(|window| window.document())
            .and_then(|document| document.get_element_by_id(id))
            .and_then(|element| element.dyn_into::<leptos::web_sys::HtmlElement>().ok());
        if let Some(button) = button {
            let _ = button.focus();
        }
    });
}

#[component]
fn HomeComposerToggle(
    collapsed: RwSignal<bool>,
    on_collapse: Callback<()>,
    on_expand: Callback<()>,
) -> impl IntoView {
    let presentation =
        Memo::new(move |_| posts::home_composer_toggle_presentation(collapsed.get()));
    view! {
        <div class="j-home-composer-toggle">
            <strong>"New post"</strong>
            <button
                id=move || presentation.get().id
                class="j-btn"
                type="button"
                aria-expanded=move || presentation.get().expanded
                aria-controls="home-composer-body"
                on:click=move |_| match presentation.get().action {
                    posts::HomeComposerToggleAction::Collapse => on_collapse.run(()),
                    posts::HomeComposerToggleAction::Expand => on_expand.run(()),
                }
            >
                {move || presentation.get().label}
            </button>
        </div>
    }
}

#[component]
pub fn InlineComposer(on_publish: Callback<()>) -> impl IntoView {
    use leptos::ev;
    use leptos::leptos_dom::helpers::window_event_listener;

    let flash: RwSignal<Option<(String, String)>> = RwSignal::new(None);
    let collapsed = RwSignal::new(false);
    let dirty = RwSignal::new(false);
    let focus_within = RwSignal::new(false);
    let auto_collapse_armed = RwSignal::new(true);
    let previous_scroll_y = RwSignal::new(home_scroll_offset());

    let scroll_listener = window_event_listener(ev::scroll, move |_| {
        let scroll_y = home_scroll_offset();
        let decision = posts::home_composer_scroll_decision(
            scroll_y,
            previous_scroll_y.get_untracked(),
            auto_collapse_armed.get_untracked(),
            !collapsed.get_untracked() && !dirty.get_untracked() && !focus_within.get_untracked(),
        );
        auto_collapse_armed.set(decision.armed);
        if decision.collapse {
            collapsed.set(true);
            focus_home_composer_toggle("home-composer-expand");
        }
        previous_scroll_y.set(scroll_y);
    });
    on_cleanup(move || scroll_listener.remove());

    let collapse = Callback::new(move |()| {
        auto_collapse_armed.set(false);
        collapsed.set(true);
        focus_home_composer_toggle("home-composer-expand");
    });
    let expand = Callback::new(move |()| {
        auto_collapse_armed.set(posts::home_composer_armed_after_expansion(
            home_scroll_offset(),
        ));
        collapsed.set(false);
        focus_home_composer_toggle("home-composer-collapse");
    });

    let on_success = Callback::new(move |created: ClassifiedSavedPost| {
        use leptos_dom::helpers::set_timeout;
        use std::time::Duration;
        let url = created.post.permalink.to_string();
        let msg = posts::creation_success_message(created.publication).to_owned();
        flash.set(Some((url, msg)));
        set_timeout(move || flash.set(None), Duration::from_secs(30));
    });
    let on_mutation = Callback::new(move |published: bool| {
        if published {
            on_publish.run(());
        }
    });

    view! {
        <section class="j-home-composer" aria-label="New post">
            <HomeComposerToggle collapsed on_collapse=collapse on_expand=expand />
            <div
                id="home-composer-body"
                hidden=move || collapsed.get()
                on:focusin=move |_| focus_within.set(true)
                on:focusout=move |_| focus_within.set(false)
            >
                <div class="j-composer">
                    <PostCreateForm
                        compact=true
                        on_success=on_success
                        on_mutation=on_mutation
                        rows=6
                        placeholder="What\u{2019}s on your mind?"
                        on_input=Callback::new(move |()| flash.set(None))
                        on_dirty_change=Callback::new(move |is_dirty| dirty.set(is_dirty))
                    />
                    {move || {
                        flash
                            .get()
                            .map(|(url, msg)| {
                                view! {
                                    <p class="success">
                                        <a href=url>{msg}</a>
                                    </p>
                                }
                            })
                    }}
                </div>
            </div>
        </section>
    }
}

// ---------------------------------------------------------------------------
// Routed page components (#323).
// ---------------------------------------------------------------------------

#[component]
pub fn CreatePostPage() -> impl IntoView {
    // Server-confirmed gate: await the shared session reconcile (an expired cookie
    // must not show the create form) (#591).
    let session = auth::use_session();
    let last_result: RwSignal<Option<ClassifiedSavedPost>> = RwSignal::new(None);

    view! {
        <Topbar title="New post" sub="Long-form" />
        <Suspense fallback=|| {
            view! { <p class="j-loading">"Loading\u{2026}"</p> }
        }>
            {move || Suspend::new(async move {
                match session.reconcile.await {
                    Ok(Some(_)) => {
                        view! {
                            <PostCreateForm
                                compact=false
                                rows=16
                                placeholder="Write something\u{2026}"
                                on_success=Callback::new(move |created| {
                                    last_result.set(Some(created));
                                })
                            />
                            <CreateResultSummary result=last_result />
                        }
                            .into_any()
                    }
                    Ok(None) => {
                        view! {
                            <div style="padding:32px">
                                <p>"You must be logged in to create a post."</p>
                                <p>
                                    <a href="/login" class="j-btn is-primary">
                                        "Sign in"
                                    </a>
                                </p>
                            </div>
                        }
                            .into_any()
                    }
                    Err(err) => view! { <p class="error">{err.to_string()}</p> }.into_any(),
                }
            })}
        </Suspense>
    }
}

/// The confirmed create result shown below the routed full composer.
///
/// This is intentionally separate from [`CreatePostPage`]: it owns the publication
/// outcome wording and the stable post-navigation test hooks, while the page owns
/// authentication reconciliation and form presentation.
#[component]
fn CreateResultSummary(result: RwSignal<Option<ClassifiedSavedPost>>) -> impl IntoView {
    view! {
        {move || {
            result
                .get()
                .map(|created| {
                    let message = match created.publication {
                        CreatePublication::Scheduled => "Post scheduled.",
                        CreatePublication::Published => "Post published.",
                        CreatePublication::Draft => "Draft saved.",
                    };
                    let slug_value = created.post.slug.to_string();
                    let slug_for_attr = slug_value.clone();
                    view! {
                        <div class="j-save-summary">
                            <p class="success">{message}</p>
                            <p data-test="slug-value" data-slug=slug_for_attr>
                                "Slug: "
                                {slug_value}
                            </p>
                            <a data-test="permalink-link" href=created.post.permalink.to_string()>
                                "View post"
                            </a>
                        </div>
                    }
                })
        }}
    }
}

/// The icon-only secondary action used to save a Draft without publishing it.
#[component]
fn DraftSaveButton(disabled: Signal<bool>, on_save: Callback<bool>) -> impl IntoView {
    view! {
        <button
            class="j-btn"
            type="button"
            name="publish"
            value="false"
            prop:disabled=move || disabled.get()
            on:click=move |_| on_save.run(false)
        >
            "Save draft"
        </button>
    }
}

/// Shared creation and editor save controls: "Save draft" + "Publish" for a Draft,
/// and Save + Unpublish for a Scheduled or live Post.
///
/// The callers retain their layout wrappers; this component owns only the stable
/// publication branch and button contract. `on_save` is a plain data callback (the
/// `publish` flag), not a view closure — ADR-0083 §3 rules out passing markup as a prop.
#[component]
pub(super) fn PostSaveActions(
    /// Publication state that selects the Draft or published controls.
    publication: PublicationState,
    /// Whether a Draft's committed optional time is in the future.
    scheduled: RwSignal<bool>,
    /// Whether Save is blocked by invalid form or publication-time state.
    disabled: Signal<bool>,
    /// Whether Unpublish is blocked by invalid persisted fields. Publication-time
    /// validity deliberately does not participate.
    unpublish_disabled: Signal<bool>,
    /// Dispatches the save; `false` is the explicit Unpublish intent for a
    /// Scheduled or live Post.
    on_save: Callback<bool>,
) -> impl IntoView {
    view! {
        {if matches!(publication, PublicationState::Draft) {
            view! {
                <DraftSaveButton disabled=disabled on_save=on_save />
                <button
                    class="j-btn is-primary"
                    type="button"
                    name="publish"
                    value="true"
                    prop:disabled=move || disabled.get()
                    on:click=move |_| on_save.run(true)
                >
                    {move || posts::draft_primary_action_label(scheduled.get())}
                </button>
            }
                .into_any()
        } else {
            view! {
                <button
                    class="j-btn is-primary"
                    type="button"
                    name="publish"
                    value="true"
                    prop:disabled=move || disabled.get()
                    on:click=move |_| on_save.run(true)
                >
                    "Save"
                </button>
                <button
                    class="j-btn"
                    type="button"
                    name="publish"
                    value="false"
                    prop:disabled=move || unpublish_disabled.get()
                    on:click=move |_| on_save.run(false)
                >
                    "Unpublish"
                </button>
            }
                .into_any()
        }}
    }
}

/// Full-composer creation controls, whose primary action reflects a committed schedule.
#[component]
fn CreationPostActions(
    /// The committed value distinguishes Draft from either publication state; reset clears it.
    publish_at: RwSignal<String>,
    /// Future-versus-already-due classification fixed when the value was applied.
    scheduled: RwSignal<bool>,
    disabled: Signal<bool>,
    on_save: Callback<bool>,
) -> impl IntoView {
    view! {
        <DraftSaveButton disabled=disabled on_save=on_save />
        <button
            class="j-btn is-primary"
            type="button"
            name="publish"
            value="true"
            prop:disabled=move || disabled.get()
            on:click=move |_| on_save.run(true)
        >
            {move || {
                posts::draft_primary_action_label(!publish_at.get().is_empty() && scheduled.get())
            }}
        </button>
    }
}

/// Draft-only slug override control shared by the full composer and editor.
///
/// It keeps the optional `Field<Slug>` binding, validation, and direct submit-state
/// ownership local while using the shared stacked field chrome.
#[component]
pub(super) fn SlugOverrideInput(slug_field: Field<Slug>) -> impl IntoView {
    view! {
        <ValidatedInput<Slug>
            label="Slug"
            name="slug_override"
            field=slug_field
            placeholder="auto"
        />
    }
}

/// The complete compact control rail shared by full-page creation and editing.
#[component]
pub(super) fn ComposerControlRail(
    state: ComposeState,
    slug_field: Field<Slug>,
    publication: PublicationState,
    publication_time: Option<PublicationTimeEditState>,
    schedule_error: Signal<Option<InvalidSchedule>>,
    creation_schedule: Option<CreationSchedule>,
    named: RwSignal<NamedAudienceState>,
    /// From [`load_uploads_enabled`], created where it outlives rebuilds of this rail.
    uploads_enabled: Resource<WebResult<bool>>,
    #[prop(optional)] on_audience_edit: Option<Callback<()>>,
    #[prop(default = Signal::derive(|| true))] format_ready: Signal<bool>,
) -> impl IntoView {
    let disclosures = posts::ComposerDisclosureState::new();
    let format_value =
        Signal::derive(move || posts::format_control_value(state.format.get(), format_ready.get()));
    view! {
        <ComposerDetails state />
        <div class="j-composer-controls">
            <ComposerMediaDisclosure disclosures uploads_enabled />
            <ComposerDisclosure
                control=posts::ComposerControl::Format
                label="Format"
                value=format_value
                disclosures=disclosures
                body_id="composer-format-control"
            >
                <FormatToggle
                    format=state.format
                    ready=format_ready
                    on_change=Callback::new(move |format| state.switch_format(format))
                />
            </ComposerDisclosure>
            <ComposeOptions
                state
                slug_field
                publication
                publication_time
                schedule_error
                creation_schedule
                named
                disclosures
                on_audience_edit
            />
        </div>
    }
}

/// The defaulted publication controls rendered into the shared disclosure grid.
#[component]
pub(super) fn ComposeOptions(
    state: ComposeState,
    slug_field: Field<Slug>,
    publication: PublicationState,
    publication_time: Option<PublicationTimeEditState>,
    schedule_error: Signal<Option<InvalidSchedule>>,
    creation_schedule: Option<CreationSchedule>,
    named: RwSignal<NamedAudienceState>,
    disclosures: posts::ComposerDisclosureState,
    on_audience_edit: Option<Callback<()>>,
) -> impl IntoView {
    let slug_value = Signal::derive(move || posts::slug_disclosure_value(&slug_field.value()));
    let publish_value = Signal::derive(move || {
        let value =
            publication_time.map_or_else(|| state.publish_at.get(), |edit| edit.value.get());
        posts::publish_disclosure_value(&value)
    });
    let audience_value =
        Signal::derive(move || posts::audience_disclosure_value(&state.audience.get()));
    view! {
        <div class="j-compose-options">
            {(!slug_is_frozen(publication.published_at()))
                .then(|| {
                    view! {
                        <ComposerDisclosure
                            control=posts::ComposerControl::Slug
                            label="Slug"
                            value=slug_value
                            disclosures=disclosures
                            body_id="composer-slug-control"
                        >
                            <SlugOverrideInput slug_field=slug_field />
                        </ComposerDisclosure>
                    }
                })}
            <ComposerDisclosure
                control=posts::ComposerControl::Publish
                label="Publish"
                value=publish_value
                disclosures=disclosures
                body_id="composer-publish-control"
            >
                {match publication {
                    PublicationState::Draft => {
                        match creation_schedule {
                            Some(schedule) => {
                                view! { <CreationScheduleControl state=state schedule=schedule /> }
                                    .into_any()
                            }
                            None => {
                                view! {
                                    <ScheduleControl
                                        state=state
                                        publication_time=None
                                        schedule_error=schedule_error
                                    />
                                }
                                    .into_any()
                            }
                        }
                    }
                    PublicationState::Scheduled(_) | PublicationState::Published(_) => {
                        view! {
                            <ScheduleControl
                                state=state
                                publication_time=publication_time
                                schedule_error=schedule_error
                            />
                        }
                            .into_any()
                    }
                }}
            </ComposerDisclosure>
            <ComposerDisclosure
                control=posts::ComposerControl::Audience
                label="Share with"
                value=audience_value
                disclosures=disclosures
                body_id="composer-audience-control"
                wide=true
            >
                <AudiencePickerWithState
                    selection=state.audience
                    named=named
                    on_user_change=on_audience_edit
                />
            </ComposerDisclosure>
        </div>
    }
}

/// The inline schedule disclosure used only by the full new-Post composer.
#[component]
fn CreationScheduleControl(state: ComposeState, schedule: CreationSchedule) -> impl IntoView {
    let open = move |_| {
        schedule.restore_committed(&state.publish_at.get());
        schedule.disclosed.set(true);
    };
    let clear = move |_| {
        state.publish_at.set(String::new());
        schedule.scheduled.set(false);
        schedule.error.set(None);
    };
    view! {
        <div
            class="j-form-field j-creation-schedule"
            role="group"
            aria-labelledby="publish-at-label"
        >
            <span id="publish-at-label" class="j-form-label">
                "Publish at (optional)"
            </span>
            {move || {
                if schedule.disclosed.get() {
                    view! { <CreationScheduleEditor state=state schedule=schedule /> }.into_any()
                } else if state.publish_at.get().is_empty() {
                    view! {
                        <button class="j-btn" type="button" on:click=open>
                            "Set publication time…"
                        </button>
                    }
                        .into_any()
                } else {
                    let value = state.publish_at.get().replace('T', " ");
                    view! {
                        <div class="j-publication-time">
                            <span>{format!("{value} local time")}</span>
                            <button
                                class="j-btn is-icon"
                                type="button"
                                aria-label="Edit publication time"
                                on:click=open
                            >
                                <IconButtonContent
                                    path=Icons::EDIT
                                    tooltip="Edit publication time"
                                />
                            </button>
                            <button
                                class="j-btn is-icon"
                                type="button"
                                aria-label="Clear publication time"
                                on:click=clear
                            >
                                <IconButtonContent
                                    path=Icons::MINUS
                                    tooltip="Clear publication time"
                                />
                            </button>
                        </div>
                    }
                        .into_any()
                }
            }}
        </div>
    }
}

/// The provisional date/time editor for a new Post's creation-only schedule.
#[component]
fn CreationScheduleEditor(state: ComposeState, schedule: CreationSchedule) -> impl IntoView {
    let cancel = move |_| {
        schedule.restore_committed(&state.publish_at.get());
        schedule.disclosed.set(false);
    };
    let apply = move |_| {
        let value = format!("{}T{}", schedule.date.get(), schedule.time.get());
        if let Some(at) = time::strict_utc_instant_from_local(&value) {
            schedule
                .scheduled
                .set(at.value() > UtcInstant::now().value());
            state.publish_at.set(value);
            schedule.error.set(None);
            schedule.disclosed.set(false);
        } else {
            schedule
                .error
                .set(Some("Enter a valid local date and time.".to_owned()));
        }
    };
    view! {
        <div class="j-creation-schedule-editor">
            <p class="j-form-help">"Publication time uses your browser's local timezone."</p>
            <label class="j-form-field">
                <span class="j-form-label">"Date"</span>
                <input
                    type="date"
                    name="publish_date"
                    class="j-form-input"
                    prop:value=schedule.date
                    on:input=move |ev| {
                        let date = event_target_value(&ev);
                        schedule.date.set(date.clone());
                        if !date.is_empty() && schedule.time.get().is_empty() {
                            schedule.time.set("00:00".to_owned());
                        }
                        schedule.error.set(None);
                    }
                />
            </label>
            <label class="j-form-field">
                <span class="j-form-label">"Time"</span>
                <input
                    type="time"
                    name="publish_time"
                    class="j-form-input"
                    prop:value=schedule.time
                    on:input=move |ev| {
                        schedule.time.set(event_target_value(&ev));
                        schedule.error.set(None);
                    }
                />
            </label>
            {move || schedule.error.get().map(|error| view! { <p class="error">{error}</p> })}
            <button class="j-btn" type="button" on:click=apply>
                "Apply"
            </button>
            <button class="j-btn" type="button" on:click=cancel>
                "Cancel"
            </button>
        </div>
    }
}

/// The Draft/published publication-time control.
///
/// A published editor writes through [`PublicationTimeEditState`] so changing
/// display text marks the exact loaded instant as replaced. A Draft writes the
/// composer's ordinary optional schedule field.
#[component]
pub(super) fn ScheduleControl(
    state: ComposeState,
    publication_time: Option<PublicationTimeEditState>,
    schedule_error: Signal<Option<InvalidSchedule>>,
) -> impl IntoView {
    let editing = RwSignal::new(false);
    view! {
        {match publication_time {
            Some(publication_time) => {
                view! {
                    <div class="j-form-field">
                        <span class="j-form-label">"Publication time (local)"</span>
                        {move || {
                            if editing.get() {
                                view! {
                                    <input
                                        type="datetime-local"
                                        name="publish_at"
                                        class="j-form-input"
                                        prop:value=publication_time.value
                                        on:input=move |ev| {
                                            publication_time.set_input(event_target_value(&ev));
                                        }
                                    />
                                }
                                    .into_any()
                            } else {
                                let value = publication_time.value.get().replace('T', " ");
                                view! {
                                    <div class="j-publication-time">
                                        <span>{format!("{value} local time")}</span>
                                        <button
                                            class="j-btn is-icon"
                                            type="button"
                                            aria-label="Edit publication time"
                                            on:click=move |_| editing.set(true)
                                        >
                                            <IconButtonContent
                                                path=Icons::EDIT
                                                tooltip="Edit publication time"
                                            />
                                        </button>
                                    </div>
                                }
                                    .into_any()
                            }
                        }}
                        {move || {
                            schedule_error
                                .get()
                                .map(|err| view! { <span class="error">{err.to_string()}</span> })
                        }}
                    </div>
                }
                    .into_any()
            }
            None => {
                view! {
                    <label class="j-form-field">
                        <span class="j-form-label">"Publish at (optional)"</span>
                        <input
                            type="datetime-local"
                            name="publish_at"
                            class="j-form-input"
                            prop:value=state.publish_at
                            on:input=move |ev| state.publish_at.set(event_target_value(&ev))
                        />
                    </label>
                }
                    .into_any()
            }
        }}
    }
}
