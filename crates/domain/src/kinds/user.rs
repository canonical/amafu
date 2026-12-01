use std::fmt;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::access::{ClusterPolicy, Role};
use crate::name::ProjectName;
use crate::resource::{Resource, Scope};
use crate::validation::{Validate, ValidationError};

pub const MAXIMUM_DISPLAY_NAME_LENGTH: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User;

impl Resource for User {
    const KIND: &'static str = "User";
    const PLURAL_NAME: &'static str = "users";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Cluster;
    const CLUSTER_POLICY: ClusterPolicy = ClusterPolicy::AdminOnly;
    type Specification = UserSpecification;
    type Status = UserStatus;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UserSource {
    Local,
    Oidc,
}

const fn enabled() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserSpecification {
    pub source: UserSource,
    #[serde(default = "enabled")]
    pub is_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    pub project: ProjectName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

impl UserSpecification {
    #[must_use]
    pub fn is_local_admin(&self) -> bool {
        self.source == UserSource::Local && self.is_enabled && self.role == Some(Role::Admin)
    }
}

impl Validate for UserSpecification {
    fn validate(&self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        if let Some(display_name) = &self.display_name {
            error.check(
                display_name.chars().count() <= MAXIMUM_DISPLAY_NAME_LENGTH
                    && !display_name.chars().any(char::is_control),
                "specification.display_name",
                "must be at most 128 printable characters",
            );
        }
        error.into_result()
    }

    fn validate_update(&self, previous: &Self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(self.source == previous.source, "specification.source", "cannot change");
        error.into_result()?;
        self.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UserStatus {
    #[serde(default, with = "time::serde::rfc3339::option", skip_serializing_if = "Option::is_none")]
    pub last_signed_in_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserPassword;

impl Resource for UserPassword {
    const KIND: &'static str = "UserPassword";
    const PLURAL_NAME: &'static str = "user-passwords";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Cluster;
    const CLUSTER_POLICY: ClusterPolicy = ClusterPolicy::NodeSecret;
    type Specification = UserPasswordSpecification;
    type Status = UserStatus;
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserPasswordSpecification {
    pub hash: String,
}

impl fmt::Debug for UserPasswordSpecification {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("UserPasswordSpecification").finish_non_exhaustive()
    }
}

impl Validate for UserPasswordSpecification {
    fn validate(&self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(self.hash.starts_with("$argon2id$"), "specification.hash", "must be an Argon2id hash");
        error.into_result()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_admin_is_enabled_local_and_an_admin() {
        let admin = UserSpecification {
            source: UserSource::Local,
            is_enabled: true,
            role: Some(Role::Admin),
            project: ProjectName::new("default").unwrap(),
            display_name: None,
        };
        assert!(admin.is_local_admin());
        assert!(!UserSpecification { is_enabled: false, ..admin.clone() }.is_local_admin());
        assert!(!UserSpecification { source: UserSource::Oidc, ..admin.clone() }.is_local_admin());
        let oidc = UserSpecification { source: UserSource::Oidc, ..admin.clone() };
        assert!(oidc.validate_update(&admin).is_err());
        let hash = UserPasswordSpecification { hash: String::from("$argon2id$v=19$secret") };
        assert!(!format!("{hash:?}").contains("secret"));
    }
}
