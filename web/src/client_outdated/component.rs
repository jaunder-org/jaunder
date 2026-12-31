use client::telemetry;
use common::client_telemetry::{ClientErrorContext, ClientSourceKind};
use leptos::prelude::*;

use super::client::outdated;

/// The shell's "Jaunder was updated" prompt. It sits outside the route
/// `<Outlet/>`, so showing it remounts nothing and unsaved text stays on screen.
#[component]
pub(crate) fn ClientOutdatedBanner() -> impl IntoView {
    let outdated = outdated();
    view! {
        <Show when=move || outdated.get()>
            <div class="j-warn-banner" role="alert" data-test="client-outdated">
                <span>
                    "Jaunder was updated. Reload to continue — copy any unsaved changes first; reloading discards them."
                </span>
                <div>
                    <button type="button" class="j-btn" on:click=move |_| reload()>
                        "Reload"
                    </button>
                </div>
            </div>
        </Show>
    }
}

// The one in-app document load ADR-0076 admits, and only on the author's click:
// the outdated bundle cannot keep talking to the new server.
fn reload() {
    if window().location().reload().is_err() {
        // The banner stays up, so the author can still reload from the browser.
        let source_kind = ClientSourceKind::LocationReload;
        telemetry::report_swallowed(
            telemetry::error_kind(source_kind),
            ClientErrorContext::ClientOutdatedReload,
            source_kind,
        );
    }
}
