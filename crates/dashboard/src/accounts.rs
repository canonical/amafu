use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::header::{CONTENT_TYPE, HOST, LOCATION, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::server::{DashboardState, cookie_value, public_request, refusal, start_session};

const OIDC_COOKIE: &str = "amafu-oidc";
const OIDC_LIFETIME_SECONDS: i64 = 600;
const CALLBACK_PATH: &str = "/session/oidc/callback";

#[derive(Deserialize)]
struct Authorization {
    url: String,
    state: String,
    verifier: String,
    nonce: String,
}

#[derive(Serialize, Deserialize)]
struct PendingSignIn {
    state: String,
    verifier: String,
    nonce: String,
    redirect_uri: String,
    expires_at: i64,
}

#[derive(Deserialize)]
pub(crate) struct Callback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct IssuedToken {
    access_token: String,
    expires_in: u64,
}

#[derive(Deserialize)]
struct ApiRefusal {
    error: String,
}

async fn forward_public(
    state: &DashboardState,
    method: Method,
    path: &str,
    body: Bytes,
) -> Result<http::Response<Bytes>, (StatusCode, String)> {
    let request = public_request(method, path, body)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, String::from("the request cannot be forwarded")))?;
    state.forward(request).await.map_err(|error| (StatusCode::BAD_GATEWAY, error.to_string()))
}

fn relayed_message(answer: &http::Response<Bytes>) -> String {
    serde_json::from_slice::<ApiRefusal>(answer.body())
        .map_or_else(|_| String::from("the cluster refused the sign-in"), |refused| refused.error)
}

fn relayed_refusal(answer: &http::Response<Bytes>) -> Response {
    refusal(answer.status(), &relayed_message(answer))
}

async fn session_from(state: &DashboardState, path: &str, body: Bytes) -> Response {
    let answer = match forward_public(state, Method::POST, path, body).await {
        Ok(answer) => answer,
        Err((status, message)) => return refusal(status, &message),
    };
    if !answer.status().is_success() {
        return relayed_refusal(&answer);
    }
    match serde_json::from_slice::<IssuedToken>(answer.body()) {
        Ok(issued) => {
            let lifetime = state.session_lifetime.min(Duration::from_secs(issued.expires_in));
            start_session(state, issued.access_token, None, lifetime)
        }
        Err(error) => refusal(StatusCode::BAD_GATEWAY, &error.to_string()),
    }
}

pub(crate) async fn options(State(state): State<DashboardState>) -> Response {
    match forward_public(&state, Method::GET, "/v1/sign-in", Bytes::new()).await {
        Ok(answer) if answer.status().is_success() => {
            let options: serde_json::Value = serde_json::from_slice(answer.body()).unwrap_or_default();
            Json(options).into_response()
        }
        Ok(answer) => relayed_refusal(&answer),
        Err((status, message)) => refusal(status, &message),
    }
}

pub(crate) async fn sign_in_with_password(State(state): State<DashboardState>, body: Bytes) -> Response {
    session_from(&state, "/v1/sign-in", body).await
}

pub(crate) async fn set_up(State(state): State<DashboardState>, body: Bytes) -> Response {
    session_from(&state, "/v1/setup", body).await
}

fn percent_encoded(text: &str) -> String {
    text.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn oidc_cookie(value: &str, max_age: i64) -> String {
    format!("{OIDC_COOKIE}={value}; Path=/session/oidc; HttpOnly; Secure; SameSite=Lax; Max-Age={max_age}")
}

fn page_going_to(target: &str, mut response: Response) -> Response {
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><meta http-equiv=\"refresh\" content=\"0;url={target}\"><title>Amafu</title><p>Signing in…</p>"
    );
    *response.body_mut() = axum::body::Body::from(body);
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    if let Ok(cleared) = HeaderValue::from_str(&oidc_cookie("", 0)) {
        response.headers_mut().append(SET_COOKIE, cleared);
    }
    response
}

fn failed_sign_in(message: &str) -> Response {
    page_going_to(&format!("/?sign-in-error={}", percent_encoded(message)), Response::default())
}

pub(crate) async fn start_oidc(
    State(state): State<DashboardState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let host = uri
        .authority()
        .map(ToString::to_string)
        .or_else(|| headers.get(HOST).and_then(|host| host.to_str().ok()).map(str::to_owned));
    let Some(host) = host else {
        return refusal(StatusCode::BAD_REQUEST, "the request names no host");
    };
    let redirect_uri = format!("https://{host}{CALLBACK_PATH}");
    let path = format!("/v1/sign-in/oidc?redirect_uri={}", percent_encoded(&redirect_uri));
    let answer = match forward_public(&state, Method::GET, &path, Bytes::new()).await {
        Ok(answer) if answer.status().is_success() => answer,
        Ok(answer) => return failed_sign_in(&relayed_message(&answer)),
        Err((_, message)) => return failed_sign_in(&message),
    };
    let Ok(authorization) = serde_json::from_slice::<Authorization>(answer.body()) else {
        return failed_sign_in("the cluster's answer cannot be read");
    };
    let pending = PendingSignIn {
        state: authorization.state,
        verifier: authorization.verifier,
        nonce: authorization.nonce,
        redirect_uri,
        expires_at: OffsetDateTime::now_utc().unix_timestamp() + OIDC_LIFETIME_SECONDS,
    };
    let Ok(sealed) = state.key.seal_value(&pending) else {
        return failed_sign_in("the sign-in cannot be started");
    };
    let mut response = StatusCode::SEE_OTHER.into_response();
    if let (Ok(location), Ok(cookie)) = (
        HeaderValue::from_str(&authorization.url),
        HeaderValue::from_str(&oidc_cookie(&sealed, OIDC_LIFETIME_SECONDS)),
    ) {
        response.headers_mut().insert(LOCATION, location);
        response.headers_mut().insert(SET_COOKIE, cookie);
    }
    response
}

pub(crate) async fn finish_oidc(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    Query(callback): Query<Callback>,
) -> Response {
    if let Some(error) = callback.error {
        return failed_sign_in(&callback.error_description.unwrap_or(error));
    }
    let pending = cookie_value(&headers, OIDC_COOKIE)
        .and_then(|cookie| state.key.open_value::<PendingSignIn>(cookie).ok())
        .filter(|pending| pending.expires_at > OffsetDateTime::now_utc().unix_timestamp());
    let (Some(pending), Some(code), Some(returned_state)) = (pending, callback.code, callback.state) else {
        return failed_sign_in("the sign-in expired or was started elsewhere; start again");
    };
    if returned_state != pending.state {
        return failed_sign_in("the sign-in answer does not match the one started here");
    }
    let body = serde_json::json!({
        "code": code,
        "verifier": pending.verifier,
        "redirect_uri": pending.redirect_uri,
        "nonce": pending.nonce,
    });
    let response = session_from(&state, "/v1/sign-in/oidc", Bytes::from(body.to_string())).await;
    if response.status().is_success() {
        page_going_to("/", response)
    } else {
        let message = String::from_utf8_lossy(
            &axum::body::to_bytes(response.into_body(), 64 * 1024).await.unwrap_or_default(),
        )
        .into_owned();
        let message = serde_json::from_str::<serde_json::Value>(&message)
            .ok()
            .and_then(|value| value["message"].as_str().map(str::to_owned))
            .unwrap_or(message);
        failed_sign_in(&message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_addresses_are_percent_encoded() {
        assert_eq!(
            percent_encoded("https://10.0.0.50/session/oidc/callback"),
            "https%3A%2F%2F10.0.0.50%2Fsession%2Foidc%2Fcallback"
        );
    }
}
