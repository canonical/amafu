use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use amafu_domain::access::Role;
use amafu_domain::kinds::account_settings::{
    AccountSettings, AccountSettingsSpecification, AccountSetup, AccountSetupSpecification,
    account_settings_name,
};
use amafu_domain::kinds::cluster_authority::{ClusterAuthority, cluster_authority_name};
use amafu_domain::kinds::user::{
    User, UserPassword, UserPasswordSpecification, UserSource, UserSpecification,
};
use amafu_domain::{Change, Object, ObjectId, ObjectName, ObjectReference, ProjectName, Resource};
use amafu_interfaces::objects::{apply, get, list, update_status};
use amafu_interfaces::{AuditEntry, AuditOutcome, Consistency, ObjectStoreError, Store};
use axum::Json;
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use time::Duration;

use crate::passwords;
use crate::request_chain::RequestContext;
use crate::routes::ApiState;
use crate::service_accounts::issue_api_token;

pub const USER_SUBJECT_PREFIX: &str = "user:";
pub const ADMIN_PROJECT: &str = "default";
const USER_TOKEN_LIFETIME: Duration = Duration::hours(12);
const FAILURES_ALLOWED: u32 = 5;
const FAILURE_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
const WRONG_CREDENTIALS: &str = "the username or the password is wrong";

#[derive(Debug, Deserialize)]
pub struct SignIn {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Deserialize)]
pub struct Setup {
    pub code: String,
    pub username: String,
    pub password: String,
}

#[derive(Debug, Deserialize)]
pub struct NewPassword {
    pub password: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignInOptions {
    pub local: bool,
    pub needs_setup: bool,
    pub fallback: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oidc_issuer: Option<String>,
}

#[derive(Debug, Default)]
pub struct SignInGuard {
    failures: Mutex<HashMap<String, (u32, Instant)>>,
}

impl SignInGuard {
    fn is_locked(&self, username: &str) -> bool {
        let failures = self.failures.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        failures
            .get(username)
            .is_some_and(|(count, since)| *count >= FAILURES_ALLOWED && since.elapsed() < FAILURE_WINDOW)
    }

    fn failed(&self, username: &str) {
        let mut failures = self.failures.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = failures.entry(username.to_owned()).or_insert((0, Instant::now()));
        if entry.1.elapsed() >= FAILURE_WINDOW {
            *entry = (0, Instant::now());
        }
        entry.0 += 1;
    }

    fn succeeded(&self, username: &str) {
        self.failures.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(username);
    }
}

pub trait ProviderHealth: Send + Sync {
    fn is_unreachable(&self) -> bool;
}

#[must_use]
pub fn user_subject(name: &ObjectName) -> String {
    format!("{USER_SUBJECT_PREFIX}{name}")
}

pub(crate) fn refused(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

pub(crate) fn unavailable(error: &impl std::fmt::Display) -> Response {
    refused(StatusCode::SERVICE_UNAVAILABLE, &error.to_string())
}

pub(crate) fn reference_of<R: Resource>(name: ObjectName) -> ObjectReference {
    ObjectReference::of::<R>(None, name)
}

pub(crate) async fn settings(store: &dyn Store) -> Result<AccountSettingsSpecification, ObjectStoreError> {
    let reference = reference_of::<AccountSettings>(account_settings_name());
    Ok(get::<AccountSettings>(store, &reference, Consistency::Linearizable)
        .await?
        .map(|settings| settings.specification)
        .unwrap_or_default())
}

async fn has_users(store: &dyn Store) -> Result<bool, ObjectStoreError> {
    Ok(!list::<User>(store, None, Consistency::Linearizable).await?.is_empty())
}

async fn setup_in_force(store: &dyn Store) -> Result<Option<AccountSetupSpecification>, ObjectStoreError> {
    let reference = reference_of::<AccountSetup>(setup_name());
    Ok(get::<AccountSetup>(store, &reference, Consistency::Linearizable)
        .await?
        .filter(|setup| !setup.metadata.is_deleting)
        .map(|setup| setup.specification))
}

const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const CODE_GROUPS: usize = 3;
const GROUP_LENGTH: usize = 4;

#[must_use]
pub fn new_setup_code() -> String {
    let random = uuid::Uuid::new_v4();
    let characters: Vec<char> = random
        .as_bytes()
        .iter()
        .take(CODE_GROUPS * GROUP_LENGTH)
        .map(|byte| char::from(CODE_ALPHABET[usize::from(*byte) % CODE_ALPHABET.len()]))
        .collect();
    characters
        .chunks(GROUP_LENGTH)
        .map(|group| group.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

#[must_use]
pub fn setup_name() -> ObjectName {
    ObjectName::new("first-admin").unwrap_or_else(|_| unreachable!())
}

#[must_use]
pub fn setup_code_sha256(code: &str) -> String {
    let normalized: String = code
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| character.to_ascii_uppercase())
        .collect();
    hex::encode(Sha256::digest(normalized.as_bytes()))
}

fn may_sign_in_locally(
    settings: &AccountSettingsSpecification,
    health: &dyn ProviderHealth,
    user: &UserSpecification,
) -> bool {
    settings.local_sign_in
        || (settings.oidc.is_some() && health.is_unreachable() && user.role == Some(Role::Admin))
}

pub async fn options(state: ApiState, health: Arc<dyn ProviderHealth>) -> Response {
    let store = state.store.as_ref();
    let (settings, has_users) = match (settings(store).await, has_users(store).await) {
        (Ok(settings), Ok(has_users)) => (settings, has_users),
        (Err(error), _) | (_, Err(error)) => return unavailable(&error),
    };
    let fallback = settings.oidc.is_some() && !settings.local_sign_in && health.is_unreachable();
    Json(SignInOptions {
        local: settings.local_sign_in || fallback,
        needs_setup: !has_users,
        fallback,
        oidc_issuer: settings.oidc.map(|oidc| oidc.issuer),
    })
    .into_response()
}

async fn local_user(store: &dyn Store, username: &str) -> Option<(Object<User>, String)> {
    let name = ObjectName::new(username).ok()?;
    let user =
        get::<User>(store, &reference_of::<User>(name.clone()), Consistency::Linearizable).await.ok()??;
    let password = get::<UserPassword>(store, &reference_of::<UserPassword>(name), Consistency::Linearizable)
        .await
        .ok()??;
    Some((user, password.specification.hash))
}

pub(crate) async fn audit_sign_in(
    state: &ApiState,
    principal: Option<String>,
    role: Option<Role>,
    status: StatusCode,
) {
    let outcome = if status.is_success() {
        AuditOutcome::Succeeded { status: status.as_u16(), generation: None }
    } else {
        AuditOutcome::Rejected { status: status.as_u16() }
    };
    let entry = AuditEntry {
        request_id: state.identifiers.generate(),
        recorded_at: state.clock.now(),
        principal,
        role,
        verb: None,
        kind: Some(User::KIND.to_owned()),
        project: None,
        name: None,
        method: String::from("POST"),
        path: String::from("/v1/sign-in"),
        outcome,
    };
    if let Err(error) = state.audit.record(entry).await {
        tracing::error!(%error, "recording a sign-in in the audit log failed");
    }
}

pub(crate) async fn issue_for(state: &ApiState, user: &Object<User>) -> Response {
    let Some(role) = user.specification.role else {
        return refused(StatusCode::FORBIDDEN, "this account has no role yet; ask an administrator for one");
    };
    let reference = reference_of::<User>(user.metadata.name.clone());
    let now = state.clock.now();
    let _ = update_status::<User>(state.store.as_ref(), &reference, |current| {
        let mut status = current.status.clone();
        status.last_signed_in_at = Some(now);
        Some(status)
    })
    .await;
    let subject = user_subject(&user.metadata.name);
    match issue_api_token(state, &subject, role, &user.specification.project, USER_TOKEN_LIFETIME).await {
        Ok(token) => Json(token).into_response(),
        Err(error) => unavailable(&error),
    }
}

pub async fn sign_in(
    state: ApiState,
    guard: Arc<SignInGuard>,
    health: Arc<dyn ProviderHealth>,
    request: SignIn,
) -> Response {
    if guard.is_locked(&request.username) {
        audit_sign_in(&state, Some(request.username.clone()), None, StatusCode::TOO_MANY_REQUESTS).await;
        return refused(
            StatusCode::TOO_MANY_REQUESTS,
            "too many failed sign-ins for this account; wait a minute",
        );
    }
    let settings = match settings(state.store.as_ref()).await {
        Ok(settings) => settings,
        Err(error) => return unavailable(&error),
    };
    let found = local_user(state.store.as_ref(), &request.username).await;
    let password = request.password;
    let admitted = tokio::task::spawn_blocking(move || {
        found.filter(|(user, hash)| {
            user.specification.source == UserSource::Local
                && user.specification.is_enabled
                && passwords::verify(&password, hash)
        })
    })
    .await
    .ok()
    .flatten();
    let Some((user, _)) = admitted else {
        guard.failed(&request.username);
        audit_sign_in(&state, Some(request.username), None, StatusCode::UNAUTHORIZED).await;
        return refused(StatusCode::UNAUTHORIZED, WRONG_CREDENTIALS);
    };
    if !may_sign_in_locally(&settings, health.as_ref(), &user.specification) {
        audit_sign_in(
            &state,
            Some(user_subject(&user.metadata.name)),
            user.specification.role,
            StatusCode::FORBIDDEN,
        )
        .await;
        return refused(
            StatusCode::FORBIDDEN,
            "local sign-in is turned off; sign in through the identity provider",
        );
    }
    guard.succeeded(&request.username);
    let response = issue_for(&state, &user).await;
    audit_sign_in(
        &state,
        Some(user_subject(&user.metadata.name)),
        user.specification.role,
        response.status(),
    )
    .await;
    response
}

pub(crate) async fn create<R: Resource>(
    state: &ApiState,
    name: ObjectName,
    specification: R::Specification,
) -> Result<Object<R>, ObjectStoreError> {
    let change = Change::Create {
        id: ObjectId::from_uuid(state.identifiers.generate()),
        name: name.clone(),
        project: None,
        labels: BTreeMap::new(),
        specification,
    };
    apply::<R>(state.store.as_ref(), &reference_of::<R>(name), change).await
}

struct Refused(StatusCode, String);

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        refused(self.0, &self.1)
    }
}

fn store_unavailable(error: &impl std::fmt::Display) -> Refused {
    Refused(StatusCode::SERVICE_UNAVAILABLE, error.to_string())
}

async fn store_password(state: &ApiState, name: &ObjectName, password: String) -> Result<(), Refused> {
    let hash = tokio::task::spawn_blocking(move || passwords::hash(&password))
        .await
        .map_err(|error| store_unavailable(&error))?
        .map_err(|error| Refused(StatusCode::BAD_REQUEST, error.to_string()))?;
    let reference = reference_of::<UserPassword>(name.clone());
    let specification = UserPasswordSpecification { hash };
    let existing = get::<UserPassword>(state.store.as_ref(), &reference, Consistency::Linearizable)
        .await
        .map_err(|error| store_unavailable(&error))?;
    let outcome = match existing {
        Some(current) => {
            let change = Change::UpdateSpecification {
                expected_generation: Some(current.metadata.generation),
                specification,
            };
            apply::<UserPassword>(state.store.as_ref(), &reference, change).await
        }
        None => create::<UserPassword>(state, name.clone(), specification).await,
    };
    outcome.map(drop).map_err(|error| store_unavailable(&error))
}

async fn admin_named(state: &ApiState, name: ObjectName) -> Result<Object<User>, Refused> {
    let reference = reference_of::<User>(name.clone());
    let existing = get::<User>(state.store.as_ref(), &reference, Consistency::Linearizable)
        .await
        .map_err(|error| store_unavailable(&error))?;
    let project = ProjectName::new(ADMIN_PROJECT).map_err(|_| {
        Refused(StatusCode::INTERNAL_SERVER_ERROR, String::from("the admin project name is invalid"))
    })?;
    let outcome = match existing {
        Some(user) if user.specification.source != UserSource::Local => {
            return Err(Refused(
                StatusCode::CONFLICT,
                String::from("a user of the identity provider has this name; choose another"),
            ));
        }
        Some(user) => {
            let specification =
                UserSpecification { is_enabled: true, role: Some(Role::Admin), ..user.specification.clone() };
            let change = Change::UpdateSpecification {
                expected_generation: Some(user.metadata.generation),
                specification,
            };
            apply::<User>(state.store.as_ref(), &reference, change).await
        }
        None => {
            let specification = UserSpecification {
                source: UserSource::Local,
                is_enabled: true,
                role: Some(Role::Admin),
                project,
                display_name: None,
            };
            create::<User>(state, name, specification).await
        }
    };
    outcome.map_err(|error| store_unavailable(&error))
}

pub async fn set_up(state: ApiState, guard: Arc<SignInGuard>, request: Setup) -> Response {
    const SETUP: &str = "setup";
    if guard.is_locked(SETUP) {
        return refused(StatusCode::TOO_MANY_REQUESTS, "too many wrong setup codes; wait a minute");
    }
    let store = state.store.as_ref();
    let setup = match setup_in_force(store).await {
        Ok(Some(setup)) => setup,
        Ok(None) => {
            return refused(
                StatusCode::CONFLICT,
                "there is no setup code; look at a core member's console, or type recover there",
            );
        }
        Err(error) => return unavailable(&error),
    };
    match has_users(store).await {
        Ok(true) if !setup.allows_recovery => {
            return refused(StatusCode::CONFLICT, "the first account exists already; sign in instead");
        }
        Ok(_) => {}
        Err(error) => return unavailable(&error),
    }
    if !bool::from(setup_code_sha256(&request.code).as_bytes().ct_eq(setup.code_sha256.as_bytes())) {
        guard.failed(SETUP);
        audit_sign_in(&state, Some(request.username), None, StatusCode::UNAUTHORIZED).await;
        return refused(StatusCode::UNAUTHORIZED, "the setup code is wrong");
    }
    let Ok(name) = ObjectName::new(request.username.trim()) else {
        return refused(StatusCode::BAD_REQUEST, "a username is lowercase letters, digits and hyphens");
    };
    if let Err(error) = passwords::check(&request.password) {
        return refused(StatusCode::BAD_REQUEST, &error.to_string());
    }
    if let Err(refusal) = store_password(&state, &name, request.password).await {
        return refusal.into_response();
    }
    let user = match admin_named(&state, name).await {
        Ok(user) => user,
        Err(refusal) => return refusal.into_response(),
    };
    let _ = apply::<AccountSetup>(store, &reference_of::<AccountSetup>(setup_name()), Change::Delete).await;
    tracing::info!(user = %user.metadata.name, recovery = setup.allows_recovery, "an administrator was set up with a setup code");
    let response = issue_for(&state, &user).await;
    audit_sign_in(&state, Some(user_subject(&user.metadata.name)), Some(Role::Admin), response.status())
        .await;
    response
}

pub async fn set_password(
    state: ApiState,
    context: RequestContext,
    name: String,
    request: NewPassword,
) -> Response {
    let Ok(name) = ObjectName::new(name) else {
        return refused(StatusCode::NOT_FOUND, "there is no such user");
    };
    let principal = &context.principal;
    let is_self = principal.name == user_subject(&name);
    if !is_self && principal.role != Role::Admin {
        return refused(StatusCode::FORBIDDEN, "only an administrator can set another user's password");
    }
    match get::<User>(state.store.as_ref(), &reference_of::<User>(name.clone()), Consistency::Linearizable)
        .await
    {
        Ok(Some(user)) if user.specification.source == UserSource::Local => {}
        Ok(Some(_)) => {
            return refused(StatusCode::CONFLICT, "this user signs in through the identity provider");
        }
        Ok(None) => return refused(StatusCode::NOT_FOUND, "there is no such user"),
        Err(error) => return unavailable(&error),
    }
    match store_password(&state, &name, request.password).await {
        Ok(()) => (StatusCode::NO_CONTENT, ()).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

#[must_use]
pub fn certificate_fingerprint(certificate_pem: &str) -> Option<String> {
    use base64::Engine;
    let body: String = certificate_pem.lines().filter(|line| !line.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(body.trim()).ok()?;
    let digest = Sha256::digest(der);
    Some(digest.iter().map(|byte| format!("{byte:02X}")).collect::<Vec<_>>().join(":"))
}

pub async fn certificate_authority(state: ApiState) -> Response {
    let reference = ObjectReference::of::<ClusterAuthority>(None, cluster_authority_name());
    match get::<ClusterAuthority>(state.store.as_ref(), &reference, Consistency::Stale).await {
        Ok(Some(authority)) => (
            [(http::header::CONTENT_TYPE, "application/x-pem-file")],
            authority.specification.certificate_pem,
        )
            .into_response(),
        Ok(None) => refused(StatusCode::NOT_FOUND, "the cluster keeps no certificate authority yet"),
        Err(error) => unavailable(&error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Down(bool);

    impl ProviderHealth for Down {
        fn is_unreachable(&self) -> bool {
            self.0
        }
    }

    fn user(role: Role) -> UserSpecification {
        UserSpecification {
            source: UserSource::Local,
            is_enabled: true,
            role: Some(role),
            project: ProjectName::new("default").unwrap(),
            display_name: None,
        }
    }

    #[test]
    fn with_local_sign_in_off_only_admins_get_in_and_only_while_the_provider_is_down() {
        let oidc = amafu_domain::kinds::account_settings::OidcSettings {
            issuer: String::from("https://login.example.com"),
            client_id: String::from("amafu"),
            scopes: vec![String::from("openid")],
            name_claim: String::from("preferred_username"),
            groups_claim: String::from("groups"),
            group_roles: Vec::new(),
            certificate_authority: None,
        };
        let settings = AccountSettingsSpecification { local_sign_in: false, oidc: Some(oidc) };
        assert!(!may_sign_in_locally(&settings, &Down(false), &user(Role::Admin)));
        assert!(may_sign_in_locally(&settings, &Down(true), &user(Role::Admin)));
        assert!(!may_sign_in_locally(&settings, &Down(true), &user(Role::Operator)));
        let open = AccountSettingsSpecification::default();
        assert!(may_sign_in_locally(&open, &Down(false), &user(Role::Viewer)));
    }

    #[test]
    fn a_setup_code_is_three_groups_of_four_unambiguous_characters() {
        let code = new_setup_code();
        assert_eq!(code.split('-').count(), 3);
        assert_eq!(code.len(), 14);
        assert!(code.bytes().filter(|byte| *byte != b'-').all(|byte| CODE_ALPHABET.contains(&byte)));
        assert_ne!(new_setup_code(), code);
    }

    #[test]
    fn setup_codes_compare_without_dashes_or_case() {
        assert_eq!(setup_code_sha256("r7qk-m2tx-d9hf"), setup_code_sha256("R7QKM2TXD9HF"));
        assert_ne!(setup_code_sha256("R7QK-M2TX-D9HF"), setup_code_sha256("R7QK-M2TX-D9HG"));
    }

    #[test]
    fn five_failures_lock_an_account_for_a_minute() {
        let guard = SignInGuard::default();
        for _ in 0..4 {
            guard.failed("alice");
        }
        assert!(!guard.is_locked("alice"));
        guard.failed("alice");
        assert!(guard.is_locked("alice"));
        assert!(!guard.is_locked("bob"));
        guard.succeeded("alice");
        assert!(!guard.is_locked("alice"));
    }
}
