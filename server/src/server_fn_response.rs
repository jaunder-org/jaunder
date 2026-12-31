//! Owns the HTTP policy for Leptos server-function requests and responses.
//!
//! Before any server function runs, a request naming a different WASM build than
//! this server serves is answered with HTTP 412 and `WebError::ClientOutdated`, so a
//! stale tab never applies a mutation whose response it cannot read
//! (`docs/adr/drafts/stale-web-client-build-handshake.md`).
//!
//! `server_fn` encodes every application error as HTTP 500. This adapter consumes
//! `WebError`'s classifications at the single `/api` seam: an error the caller caused,
//! or a busy service, gets its own HTTP status with the stable public error body, and
//! loses the redirect that Leptos adds to form posts (ADR-0017). It inspects only
//! exact-sized, already buffered framework error bodies; successful and streaming
//! responses pass through untouched.

use axum::{
    body::{self, Body, HttpBody},
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use leptos::server_fn::error::{self, FromServerFnError};
use web::{
    client_outdated::{BUILD_HEADER, OUTDATED_STATUS},
    error::WebError,
};

/// `served_build` is the hashed WASM URL this server serves, or `None` when it
/// was built without a CSR bundle and so has no build to compare.
pub(crate) async fn handle_with_context(
    served_build: Option<&'static str>,
    additional_context: impl Fn() + 'static + Clone + Send,
    request: Request,
) -> Response {
    if !admits(served_build, request.headers().get(BUILD_HEADER)) {
        return outdated();
    }
    normalize(leptos_axum::handle_server_fns_with_context(additional_context, request).await).await
}

/// Only a present header naming another build is rejected: callers that send
/// none (non-browser clients, tabs predating the handshake) keep today's behavior.
fn admits(served_build: Option<&str>, sent_build: Option<&HeaderValue>) -> bool {
    match (served_build, sent_build) {
        (Some(served), Some(sent)) => sent.as_bytes() == served.as_bytes(),
        _ => true,
    }
}

fn outdated() -> Response {
    let Ok(status) = StatusCode::from_u16(OUTDATED_STATUS) else {
        unreachable!("412 is a valid status code");
    };
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        WebError::ClientOutdated.ser(),
    )
        .into_response()
}

pub(crate) async fn normalize(response: impl IntoResponse) -> Response {
    let response = response.into_response();
    if !response
        .headers()
        .contains_key(error::SERVER_FN_ERROR_HEADER)
    {
        return response;
    }

    let Some(length) = response.body().size_hint().exact() else {
        return response;
    };
    let limit = usize::try_from(length).unwrap_or(usize::MAX);

    let (mut parts, body) = response.into_parts();
    let Ok(body) = body::to_bytes(body, limit).await else {
        unreachable!("server_fn constructs error responses from in-memory bytes");
    };
    let status = WebError::server_fn_error_status(&body);
    let body = WebError::normalize_server_fn_error_body(body.clone()).unwrap_or(body);
    let Some(status) = status else {
        return Response::from_parts(parts, Body::from(body));
    };

    parts.status = status;
    parts.headers.remove(header::LOCATION);
    Response::from_parts(parts, Body::from(body))
}

#[cfg(test)]
mod tests {
    use super::{admits, normalize, outdated};
    use std::convert::Infallible;

    use axum::{
        body::{Body, Bytes, to_bytes},
        http::{HeaderValue, StatusCode, header::LOCATION},
        response::Response,
    };

    #[test]
    fn only_a_present_mismatched_build_is_rejected() {
        let served = "/assets/csr_bg-new.wasm";
        let same = HeaderValue::from_static(served);
        let other = HeaderValue::from_static("/assets/csr_bg-old.wasm");

        assert!(admits(Some(served), Some(&same)));
        assert!(admits(Some(served), None));
        assert!(admits(None, Some(&other)));
        assert!(admits(None, None));
        assert!(!admits(Some(served), Some(&other)));
    }

    #[tokio::test]
    async fn outdated_response_is_412_with_the_client_outdated_body() {
        let response = outdated();

        assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(WebError::de(body), WebError::ClientOutdated);
    }
    use leptos::server_fn::error::{FromServerFnError, SERVER_FN_ERROR_HEADER, ServerFnErrorErr};
    use web::error::WebError;

    fn error_response(error: ServerFnErrorErr) -> Response {
        application_response(&WebError::from_server_fn_error(error))
    }

    #[tokio::test]
    async fn malformed_input_becomes_bad_request_without_changing_public_body() {
        for error in [
            ServerFnErrorErr::Args("bad argument".to_string()),
            ServerFnErrorErr::MissingArg("missing".to_string()),
            ServerFnErrorErr::Deserialization("bad input".to_string()),
        ] {
            let expected = WebError::server_function(error.to_string());
            let mut response = error_response(error);
            response
                .headers_mut()
                .insert(LOCATION, "/form".parse().unwrap());

            let response = normalize(response).await;

            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert!(!response.headers().contains_key(LOCATION));
            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert_eq!(WebError::de(body), expected);
        }
    }

    /// A framework response to a form post: the redirect replaces the 500, as
    /// `leptos_axum` does when the request accepts HTML and names a referrer.
    fn form_post_response(error: &WebError) -> Response {
        let mut response = application_response(error);
        *response.status_mut() = StatusCode::FOUND;
        response
            .headers_mut()
            .insert(LOCATION, "/form".parse().unwrap());
        response
    }

    fn application_response(error: &WebError) -> Response {
        Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header(SERVER_FN_ERROR_HEADER, "/api/test/error")
            .body(Body::from(error.ser()))
            .unwrap()
    }

    #[tokio::test]
    async fn classified_application_errors_get_their_status_without_rewriting_body() {
        for (expected, status) in [
            (WebError::validation("bad value"), StatusCode::BAD_REQUEST),
            (WebError::Unauthorized, StatusCode::UNAUTHORIZED),
            (WebError::forbidden("denied"), StatusCode::FORBIDDEN),
            (WebError::not_found("post"), StatusCode::NOT_FOUND),
            (WebError::conflict("taken"), StatusCode::CONFLICT),
            (
                WebError::Unavailable {
                    message: "busy".to_owned(),
                },
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        ] {
            for response in [
                application_response(&expected),
                form_post_response(&expected),
            ] {
                let response = normalize(response).await;

                assert_eq!(response.status(), status, "{expected:?}");
                assert!(!response.headers().contains_key(LOCATION), "{expected:?}");
                let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                assert_eq!(body, expected.ser());
            }
        }
    }

    #[tokio::test]
    async fn internal_application_errors_keep_the_framework_response() {
        for expected in [
            WebError::Storage {
                message: "storage operation failed".to_owned(),
            },
            WebError::server_message("server operation failed"),
            WebError::server_function("lost"),
        ] {
            let response = normalize(application_response(&expected)).await;

            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert_eq!(body, expected.ser());

            let response = normalize(form_post_response(&expected)).await;

            assert_eq!(response.status(), StatusCode::FOUND);
            assert_eq!(response.headers()[LOCATION], "/form");
        }
    }

    #[tokio::test]
    async fn streaming_error_body_passes_through() {
        let body = Body::from_stream(futures_util::stream::once(async {
            Ok::<_, Infallible>(Bytes::from_static(b"streaming"))
        }));
        let response = Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header(SERVER_FN_ERROR_HEADER, "/api/test/error")
            .header(LOCATION, "/form")
            .body(body)
            .unwrap();

        let response = normalize(response).await;

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response.headers()[LOCATION], "/form");
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body, "streaming");
    }

    #[tokio::test]
    async fn output_serialization_remains_an_internal_server_error() {
        let response = error_response(ServerFnErrorErr::Serialization("bad output".to_string()));

        let response = normalize(response).await;

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(
            WebError::de(body),
            WebError::server_function(
                ServerFnErrorErr::Serialization("bad output".to_string()).to_string()
            )
        );
    }
}
