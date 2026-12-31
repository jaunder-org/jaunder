//! The browser server-function client every `#[macros::server]` fn uses.

use std::future::Future;

use futures_util::{Sink, Stream};
use js_sys::Reflect;
use leptos::prelude::*;
use leptos::server_fn::{
    Bytes,
    client::{Client, browser::BrowserClient},
    error::{FromServerFnError, IntoAppError, ServerFnErrorErr},
    request::browser::BrowserRequest,
    response::{ClientRes, browser::BrowserResponse},
};
use wasm_bindgen::JsValue;

use super::{BUILD_HEADER, is_outdated};

std::thread_local! {
    // Process-wide rather than Leptos context: the framework invokes `Client::send`
    // outside any component owner, and every tab has exactly one build.
    static OUTDATED: ArcRwSignal<bool> = ArcRwSignal::new(false);
}

/// Whether any server-function response has said this tab is outdated.
pub(super) fn outdated() -> ArcRwSignal<bool> {
    OUTDATED.with(Clone::clone)
}

/// The hashed WASM URL `csr/entry.js` booted this tab from. A page without it
/// (a browser test harness) sends no build header, which the server admits.
fn booted_build() -> Option<String> {
    Reflect::get(&window(), &JsValue::from_str("__jaunderWasmUrl"))
        .ok()?
        .as_string()
}

/// [`BrowserClient`] plus the build handshake.
pub struct BuildClient;

impl<E, I, O> Client<E, I, O> for BuildClient
where
    E: FromServerFnError,
    I: FromServerFnError,
    O: FromServerFnError,
{
    type Request = BrowserRequest;
    type Response = BrowserResponse;

    fn send(req: Self::Request) -> impl Future<Output = Result<Self::Response, E>> + Send {
        // The error stays a `()` until inside the future: `E` itself need not be
        // `Send`, and the framework requires the returned future to be.
        let tagged = booted_build().map_or(Ok(()), |build| {
            req.headers()
                .into_raw()
                .set(BUILD_HEADER, &build)
                .map_err(|_| ())
        });
        let sent = tagged.map(|()| <BrowserClient as Client<E, I, O>>::send(req));
        async move {
            let Ok(sending) = sent else {
                return Err(ServerFnErrorErr::Request(
                    "could not name the client build".to_owned(),
                )
                .into_app_error());
            };
            let response = sending.await?;
            if is_outdated(<BrowserResponse as ClientRes<E>>::status(&response)) {
                OUTDATED.with(|outdated| outdated.set(true));
            }
            Ok(response)
        }
    }

    fn open_websocket(
        path: &str,
    ) -> impl Future<
        Output = Result<
            (
                impl Stream<Item = Result<Bytes, Bytes>> + Send + 'static,
                impl Sink<Bytes> + Send + 'static,
            ),
            E,
        >,
    > + Send {
        <BrowserClient as Client<E, I, O>>::open_websocket(path)
    }

    fn spawn(future: impl Future<Output = ()> + Send + 'static) {
        <BrowserClient as Client<E, I, O>>::spawn(future);
    }
}
