//! Owns the HTTP policy for Leptos server-function responses.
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
    http::header,
    response::{IntoResponse, Response},
};
use leptos::server_fn::error;
use web::error::WebError;
pub(crate) async fn handle_with_context(
    additional_context: impl Fn() + 'static + Clone + Send,
    request: Request,
) -> Response {
    normalize(leptos_axum::handle_server_fns_with_context(additional_context, request).await).await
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
    use super::normalize;
    use std::convert::Infallible;

    use axum::{
        body::{Body, Bytes, to_bytes},
        http::{StatusCode, header::LOCATION},
        response::Response,
    };
    use leptos::server_fn::error::{FromServerFnError, SERVER_FN_ERROR_HEADER, ServerFnErrorErr};
    use web::error::WebError;

    fn error_response(error: ServerFnErrorErr) -> Response {
        Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header(SERVER_FN_ERROR_HEADER, "/api/test/error")
            .body(Body::from(WebError::from_server_fn_error(error).ser()))
            .unwrap()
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
        Response::builder()
            .status(StatusCode::FOUND)
            .header(SERVER_FN_ERROR_HEADER, "/api/test/error")
            .header(LOCATION, "/form")
            .body(Body::from(error.ser()))
            .unwrap()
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
