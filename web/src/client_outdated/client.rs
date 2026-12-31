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

use super::{build_header, is_outdated};

std::thread_local! {
    // Process-wide rather than Leptos context: the framework invokes `Client::send`
    // outside any component owner, and every tab has exactly one build.
    static OUTDATED: ArcRwSignal<bool> = ArcRwSignal::new(false);
}

/// Whether any server-function response has said this tab is outdated.
pub(super) fn outdated() -> ArcRwSignal<bool> {
    OUTDATED.with(Clone::clone)
}

/// Names on `req` the hashed WASM URL `csr/entry.js` booted this tab from. A
/// browser refusal fails the call with its source as text: `JsValue` is not
/// `Send`, and the framework requires the request future to be.
fn tag_build(req: &BrowserRequest) -> Result<(), String> {
    let booted = Reflect::get(&window(), &JsValue::from_str("__jaunderWasmUrl"))
        .map_err(|source| format!("could not read the booted build: {source:?}"))?
        .as_string();
    let Some((name, value)) = build_header(booted.as_deref()) else {
        return Ok(());
    };
    req.headers()
        .into_raw()
        .set(name, value)
        .map_err(|source| format!("could not name the client build: {source:?}"))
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
        // `E` becomes the error only inside the future: it need not be `Send`.
        let sent = tag_build(&req).map(|()| <BrowserClient as Client<E, I, O>>::send(req));
        async move {
            let sending = match sent {
                Ok(sending) => sending,
                Err(message) => return Err(ServerFnErrorErr::Request(message).into_app_error()),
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
