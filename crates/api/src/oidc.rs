use std::sync::Arc;

use amafu_domain::access::Role;
use amafu_domain::kinds::account_settings::{OidcClientSecret, OidcSettings};
use amafu_domain::kinds::user::{User, UserSource, UserSpecification};
use amafu_domain::{Object, ObjectName, ProjectName};
use amafu_interfaces::Consistency;
use amafu_interfaces::objects::get;
use amafu_token_issuer::{ExternalKeys, audiences, verify_external};
use axum::Json;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::accounts::{
    ADMIN_PROJECT, audit_sign_in, create, issue_for, reference_of, refused, settings, unavailable,
    user_subject,
};
use crate::https::https_client_trusting;
use crate::request_chain::RequestContext;
use crate::routes::ApiState;

const PROVIDER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const CLIENT_SECRET_NAME: &str = "oidc";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const LONGEST_USERNAME: usize = 63;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    #[serde(default)]
    pub device_authorization_endpoint: Option<String>,
}

#[async_trait::async_trait]
pub trait OidcProvider: Send + Sync {
    async fn discover(&self, oidc: &OidcSettings) -> Result<Discovery, String>;

    async fn post_form(
        &self,
        oidc: &OidcSettings,
        endpoint: &str,
        form: &[(&str, String)],
    ) -> Result<(StatusCode, Value), String>;

    async fn keys(&self, oidc: &OidcSettings, jwks_uri: &str) -> Result<ExternalKeys, String>;
}

#[derive(Default)]
pub struct HttpOidcProvider;

fn client_for(oidc: &OidcSettings) -> Result<reqwest::Client, String> {
    https_client_trusting(PROVIDER_TIMEOUT, oidc.certificate_authority.as_deref())
        .ok_or_else(|| String::from("no HTTPS client could be built; check the certificate authority"))
}

async fn json_document(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let response = client.get(url).send().await.map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("{url} answered {}", response.status()));
    }
    response.json().await.map_err(|error| format!("{url} is not JSON: {error}"))
}

#[must_use]
pub fn form_body(form: &[(&str, String)]) -> String {
    reqwest::Url::parse_with_params("https://form.invalid/", form)
        .ok()
        .and_then(|url| url.query().map(str::to_owned))
        .unwrap_or_default()
}

#[async_trait::async_trait]
impl OidcProvider for HttpOidcProvider {
    async fn discover(&self, oidc: &OidcSettings) -> Result<Discovery, String> {
        let url = format!("{}/.well-known/openid-configuration", oidc.issuer.trim_end_matches('/'));
        let document = json_document(&client_for(oidc)?, &url).await?;
        serde_json::from_value(document)
            .map_err(|error| format!("the discovery document is not valid: {error}"))
    }

    async fn post_form(
        &self,
        oidc: &OidcSettings,
        endpoint: &str,
        form: &[(&str, String)],
    ) -> Result<(StatusCode, Value), String> {
        let response = client_for(oidc)?
            .post(endpoint)
            .header(http::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(http::header::ACCEPT, "application/json")
            .body(form_body(form))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let body = response.json().await.unwrap_or(Value::Null);
        Ok((status, body))
    }

    async fn keys(&self, oidc: &OidcSettings, jwks_uri: &str) -> Result<ExternalKeys, String> {
        Ok(ExternalKeys::parse(&json_document(&client_for(oidc)?, jwks_uri).await?))
    }
}

#[derive(Debug, Deserialize)]
pub struct AuthorizationRequest {
    pub redirect_uri: String,
}

#[derive(Debug, Serialize)]
pub struct Authorization {
    pub url: String,
    pub state: String,
    pub verifier: String,
    pub nonce: String,
}

#[derive(Debug, Deserialize)]
pub struct CodeSignIn {
    pub code: String,
    pub verifier: String,
    pub redirect_uri: String,
    pub nonce: String,
}

#[derive(Debug, Deserialize)]
pub struct DeviceToken {
    pub device_code: String,
}

#[must_use]
pub fn code_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[must_use]
pub fn username_from(claim: &str) -> Option<ObjectName> {
    let mut name = String::new();
    for character in claim.to_ascii_lowercase().chars() {
        let kept = if character.is_ascii_alphanumeric() { character } else { '-' };
        if !(kept == '-' && name.ends_with('-')) {
            name.push(kept);
        }
    }
    let trimmed: String = name.trim_matches('-').chars().take(LONGEST_USERNAME).collect();
    ObjectName::new(trimmed.trim_end_matches('-')).ok()
}

fn random_text(state: &ApiState) -> String {
    format!("{}{}", state.identifiers.generate().simple(), state.identifiers.generate().simple())
}

fn boxed_refusal(status: StatusCode, message: &str) -> Box<Response> {
    Box::new(refused(status, message))
}

fn boxed_unavailable(error: &impl std::fmt::Display) -> Box<Response> {
    Box::new(unavailable(error))
}

async fn configured(state: &ApiState) -> Result<OidcSettings, Box<Response>> {
    match settings(state.store.as_ref()).await {
        Ok(settings) => settings
            .oidc
            .ok_or_else(|| boxed_refusal(StatusCode::NOT_FOUND, "no identity provider is configured")),
        Err(error) => Err(boxed_unavailable(&error)),
    }
}

async fn client_secret(state: &ApiState) -> Option<String> {
    let reference = reference_of::<OidcClientSecret>(ObjectName::new(CLIENT_SECRET_NAME).ok()?);
    get::<OidcClientSecret>(state.store.as_ref(), &reference, Consistency::Linearizable)
        .await
        .ok()?
        .map(|secret| secret.specification.client_secret)
}

async fn client_form(
    state: &ApiState,
    oidc: &OidcSettings,
    mut form: Vec<(&'static str, String)>,
) -> Vec<(&'static str, String)> {
    form.push(("client_id", oidc.client_id.clone()));
    if let Some(secret) = client_secret(state).await {
        form.push(("client_secret", secret));
    }
    form
}

pub async fn authorization(
    state: ApiState,
    provider: Arc<dyn OidcProvider>,
    request: AuthorizationRequest,
) -> Response {
    let oidc = match configured(&state).await {
        Ok(oidc) => oidc,
        Err(response) => return *response,
    };
    let discovery = match provider.discover(&oidc).await {
        Ok(discovery) => discovery,
        Err(error) => {
            return refused(
                StatusCode::BAD_GATEWAY,
                &format!("the identity provider cannot be reached: {error}"),
            );
        }
    };
    let (verifier, state_value, nonce) = (random_text(&state), random_text(&state), random_text(&state));
    let parameters = [
        ("response_type", String::from("code")),
        ("client_id", oidc.client_id.clone()),
        ("redirect_uri", request.redirect_uri),
        ("scope", oidc.scopes.join(" ")),
        ("state", state_value.clone()),
        ("nonce", nonce.clone()),
        ("code_challenge", code_challenge(&verifier)),
        ("code_challenge_method", String::from("S256")),
    ];
    match reqwest::Url::parse_with_params(&discovery.authorization_endpoint, &parameters) {
        Ok(url) => {
            Json(Authorization { url: url.to_string(), state: state_value, verifier, nonce }).into_response()
        }
        Err(error) => {
            refused(StatusCode::BAD_GATEWAY, &format!("the authorization endpoint is not a URL: {error}"))
        }
    }
}

struct Exchange<'context> {
    provider: &'context dyn OidcProvider,
    oidc: &'context OidcSettings,
    discovery: &'context Discovery,
}

async fn verified_claims(
    state: &ApiState,
    exchange: &Exchange<'_>,
    tokens: &Value,
    nonce: Option<&str>,
) -> Result<Value, String> {
    let oidc = exchange.oidc;
    let id_token = tokens["id_token"].as_str().ok_or("the identity provider returned no ID token")?;
    let keys = exchange.provider.keys(oidc, &exchange.discovery.jwks_uri).await?;
    let claims = verify_external(id_token, &keys, state.clock.now())
        .map_err(|error| format!("the ID token does not verify: {error}"))?;
    if claims["iss"].as_str().map(|issuer| issuer.trim_end_matches('/'))
        != Some(oidc.issuer.trim_end_matches('/'))
    {
        return Err(String::from("the ID token comes from another issuer"));
    }
    if !audiences(&claims).contains(&oidc.client_id) {
        return Err(String::from("the ID token is meant for another client"));
    }
    if nonce.is_some_and(|nonce| claims["nonce"].as_str() != Some(nonce)) {
        return Err(String::from("the ID token answers another sign-in"));
    }
    Ok(claims)
}

fn groups_of(claims: &Value, oidc: &OidcSettings) -> Vec<String> {
    claims[&oidc.groups_claim]
        .as_array()
        .map(|groups| groups.iter().filter_map(|group| group.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

async fn user_for(
    state: &ApiState,
    oidc: &OidcSettings,
    claims: &Value,
) -> Result<Object<User>, Box<Response>> {
    let claimed = claims[&oidc.name_claim].as_str().unwrap_or_default();
    let name = username_from(claimed).ok_or_else(|| {
        boxed_refusal(
            StatusCode::FORBIDDEN,
            &format!("the {} claim is not a usable username", oidc.name_claim),
        )
    })?;
    let reference = reference_of::<User>(name.clone());
    match get::<User>(state.store.as_ref(), &reference, Consistency::Linearizable).await {
        Ok(Some(user)) if user.specification.source == UserSource::Oidc => return Ok(user),
        Ok(Some(_)) => {
            return Err(boxed_refusal(
                StatusCode::CONFLICT,
                "a local user has this name; an administrator must rename one",
            ));
        }
        Ok(None) => {}
        Err(error) => return Err(boxed_unavailable(&error)),
    }
    let groups = groups_of(claims, oidc);
    let mapped = oidc.role_for(&groups);
    let project = mapped
        .map(|mapping| mapping.project.clone())
        .or_else(|| ProjectName::new(ADMIN_PROJECT).ok())
        .ok_or_else(|| {
            boxed_refusal(StatusCode::INTERNAL_SERVER_ERROR, "the default project name is invalid")
        })?;
    let display_name = claims["name"].as_str().map(str::to_owned);
    let specification = UserSpecification {
        source: UserSource::Oidc,
        is_enabled: true,
        role: mapped.map(|mapping| mapping.role),
        project,
        display_name,
    };
    tracing::info!(user = %name, role = ?specification.role, "a first sign-in through the identity provider created a user");
    create::<User>(state, name, specification).await.map_err(|error| boxed_unavailable(&error))
}

async fn signed_in(
    state: &ApiState,
    exchange: &Exchange<'_>,
    tokens: &Value,
    nonce: Option<&str>,
) -> Response {
    let oidc = exchange.oidc;
    let claims = match verified_claims(state, exchange, tokens, nonce).await {
        Ok(claims) => claims,
        Err(error) => {
            audit_sign_in(state, None, None, StatusCode::UNAUTHORIZED).await;
            return refused(StatusCode::UNAUTHORIZED, &error);
        }
    };
    let user = match user_for(state, oidc, &claims).await {
        Ok(user) => user,
        Err(response) => return *response,
    };
    if !user.specification.is_enabled {
        audit_sign_in(state, Some(user_subject(&user.metadata.name)), None, StatusCode::FORBIDDEN).await;
        return refused(StatusCode::FORBIDDEN, "this account is disabled");
    }
    let response = issue_for(state, &user).await;
    audit_sign_in(state, Some(user_subject(&user.metadata.name)), user.specification.role, response.status())
        .await;
    response
}

pub async fn sign_in_with_code(
    state: ApiState,
    provider: Arc<dyn OidcProvider>,
    request: CodeSignIn,
) -> Response {
    let oidc = match configured(&state).await {
        Ok(oidc) => oidc,
        Err(response) => return *response,
    };
    let discovery = match provider.discover(&oidc).await {
        Ok(discovery) => discovery,
        Err(error) => return refused(StatusCode::BAD_GATEWAY, &error),
    };
    let form = client_form(
        &state,
        &oidc,
        vec![
            ("grant_type", String::from("authorization_code")),
            ("code", request.code),
            ("redirect_uri", request.redirect_uri),
            ("code_verifier", request.verifier),
        ],
    )
    .await;
    match provider.post_form(&oidc, &discovery.token_endpoint, &form).await {
        Ok((status, tokens)) if status.is_success() => {
            let exchange = Exchange { provider: provider.as_ref(), oidc: &oidc, discovery: &discovery };
            signed_in(&state, &exchange, &tokens, Some(&request.nonce)).await
        }
        Ok((_, refusal)) => refused(
            StatusCode::UNAUTHORIZED,
            refusal["error_description"]
                .as_str()
                .or(refusal["error"].as_str())
                .unwrap_or("the identity provider refused the code"),
        ),
        Err(error) => refused(StatusCode::BAD_GATEWAY, &error),
    }
}

pub async fn start_device(state: ApiState, provider: Arc<dyn OidcProvider>) -> Response {
    let oidc = match configured(&state).await {
        Ok(oidc) => oidc,
        Err(response) => return *response,
    };
    let endpoint = match provider.discover(&oidc).await {
        Ok(Discovery { device_authorization_endpoint: Some(endpoint), .. }) => endpoint,
        Ok(_) => {
            return refused(StatusCode::NOT_IMPLEMENTED, "the identity provider offers no device sign-in");
        }
        Err(error) => return refused(StatusCode::BAD_GATEWAY, &error),
    };
    let form = client_form(&state, &oidc, vec![("scope", oidc.scopes.join(" "))]).await;
    match provider.post_form(&oidc, &endpoint, &form).await {
        Ok((status, answer)) if status.is_success() => Json(json!({
            "device_code": answer["device_code"],
            "user_code": answer["user_code"],
            "verification_uri": answer["verification_uri_complete"].as_str().or(answer["verification_uri"].as_str()),
            "interval": answer["interval"].as_u64().unwrap_or(5),
            "expires_in": answer["expires_in"],
        }))
        .into_response(),
        Ok((status, answer)) => (status, Json(answer)).into_response(),
        Err(error) => refused(StatusCode::BAD_GATEWAY, &error),
    }
}

pub async fn finish_device(
    state: ApiState,
    provider: Arc<dyn OidcProvider>,
    request: DeviceToken,
) -> Response {
    let oidc = match configured(&state).await {
        Ok(oidc) => oidc,
        Err(response) => return *response,
    };
    let discovery = match provider.discover(&oidc).await {
        Ok(discovery) => discovery,
        Err(error) => return refused(StatusCode::BAD_GATEWAY, &error),
    };
    let form = client_form(
        &state,
        &oidc,
        vec![("grant_type", String::from(DEVICE_GRANT)), ("device_code", request.device_code)],
    )
    .await;
    match provider.post_form(&oidc, &discovery.token_endpoint, &form).await {
        Ok((status, tokens)) if status.is_success() => {
            let exchange = Exchange { provider: provider.as_ref(), oidc: &oidc, discovery: &discovery };
            signed_in(&state, &exchange, &tokens, None).await
        }
        Ok((_, refusal)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": refusal["error"].as_str().unwrap_or("access_denied")})),
        )
            .into_response(),
        Err(error) => refused(StatusCode::BAD_GATEWAY, &error),
    }
}

pub async fn check(state: ApiState, provider: Arc<dyn OidcProvider>, context: RequestContext) -> Response {
    if context.principal.role != Role::Admin {
        return refused(StatusCode::FORBIDDEN, "only an administrator can check the identity provider");
    }
    let oidc = match configured(&state).await {
        Ok(oidc) => oidc,
        Err(response) => return *response,
    };
    let mut checks = Vec::new();
    match provider.discover(&oidc).await {
        Ok(discovery) => {
            checks.push(json!({"check": "the discovery document", "passed": true}));
            let same_issuer = discovery.issuer.trim_end_matches('/') == oidc.issuer.trim_end_matches('/');
            checks.push(
                json!({"check": "the issuer matches", "passed": same_issuer, "detail": discovery.issuer}),
            );
            let keys = provider.keys(&oidc, &discovery.jwks_uri).await;
            checks.push(json!({"check": "the signing keys", "passed": keys.is_ok(), "detail": keys.err()}));
            checks.push(json!({"check": "device sign-in for amafu login", "passed": discovery.device_authorization_endpoint.is_some()}));
        }
        Err(error) => {
            checks.push(json!({"check": "the discovery document", "passed": false, "detail": error}));
        }
    }
    checks
        .push(json!({"check": "a client secret is stored", "passed": client_secret(&state).await.is_some()}));
    Json(json!({"checks": checks})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_is_the_url_safe_sha256_of_the_verifier() {
        assert_eq!(
            code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn claimed_names_become_usernames() {
        assert_eq!(username_from("Alice.Smith@Example.com").unwrap().as_str(), "alice-smith-example-com");
        assert!(username_from("---").is_none());
        assert_eq!(
            form_body(&[("scope", String::from("openid profile")), ("code", String::from("a&b"))]),
            "scope=openid+profile&code=a%26b"
        );
    }
}
