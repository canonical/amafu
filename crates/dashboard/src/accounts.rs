use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde::Deserialize;

use crate::server::{DashboardState, public_request, refusal, start_session};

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

fn relayed_refusal(answer: &http::Response<Bytes>) -> Response {
    let message = serde_json::from_slice::<ApiRefusal>(answer.body())
        .map_or_else(|_| String::from("the cluster refused the sign-in"), |refused| refused.error);
    refusal(answer.status(), &message)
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
