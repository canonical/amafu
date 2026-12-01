use std::fmt;

use serde::{Deserialize, Serialize};

use crate::access::{ClusterPolicy, Role};
use crate::name::{ObjectName, ProjectName};
use crate::resource::{Resource, Scope};
use crate::validation::{Validate, ValidationError};

pub const ACCOUNT_SETTINGS_NAME: &str = "accounts";
pub const MAXIMUM_GROUP_ROLES: usize = 64;

#[must_use]
pub fn account_settings_name() -> ObjectName {
    ObjectName::new(ACCOUNT_SETTINGS_NAME).unwrap_or_else(|_| unreachable!())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSettings;

impl Resource for AccountSettings {
    const KIND: &'static str = "AccountSettings";
    const PLURAL_NAME: &'static str = "account-settings";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Cluster;
    const CLUSTER_POLICY: ClusterPolicy = ClusterPolicy::AdminOnly;
    type Specification = AccountSettingsSpecification;
    type Status = AccountSettingsStatus;
}

const fn enabled() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountSettingsSpecification {
    #[serde(default = "enabled")]
    pub local_sign_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc: Option<OidcSettings>,
}

impl Default for AccountSettingsSpecification {
    fn default() -> Self {
        Self { local_sign_in: true, oidc: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcSettings {
    pub issuer: String,
    pub client_id: String,
    #[serde(default = "default_scopes")]
    pub scopes: Vec<String>,
    #[serde(default = "default_name_claim")]
    pub name_claim: String,
    #[serde(default = "default_groups_claim")]
    pub groups_claim: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_roles: Vec<GroupRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_authority: Option<String>,
}

fn default_scopes() -> Vec<String> {
    ["openid", "profile", "email", "groups"].map(String::from).to_vec()
}

fn default_name_claim() -> String {
    String::from("preferred_username")
}

fn default_groups_claim() -> String {
    String::from("groups")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupRole {
    pub group: String,
    pub role: Role,
    pub project: ProjectName,
}

impl OidcSettings {
    #[must_use]
    pub fn role_for(&self, groups: &[String]) -> Option<&GroupRole> {
        Role::ALL.iter().find_map(|role| {
            self.group_roles.iter().find(|mapping| mapping.role == *role && groups.contains(&mapping.group))
        })
    }
}

impl Validate for AccountSettingsSpecification {
    fn validate(&self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        if let Some(oidc) = &self.oidc {
            error.check(
                oidc.issuer.starts_with("https://"),
                "specification.oidc.issuer",
                "must be an https URL",
            );
            error.check(!oidc.client_id.is_empty(), "specification.oidc.client_id", "must not be empty");
            error.check(
                oidc.scopes.iter().any(|scope| scope == "openid"),
                "specification.oidc.scopes",
                "must include openid",
            );
            error.check(
                oidc.certificate_authority.as_ref().is_none_or(|pem| pem.contains("BEGIN CERTIFICATE")),
                "specification.oidc.certificate_authority",
                "must hold PEM certificates",
            );
            error.check(
                oidc.group_roles.len() <= MAXIMUM_GROUP_ROLES,
                "specification.oidc.group_roles",
                "must be at most 64",
            );
        }
        error.check(
            self.local_sign_in || self.oidc.is_some(),
            "specification.local_sign_in",
            "cannot be turned off while no identity provider is configured",
        );
        error.into_result()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AccountSettingsStatus {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcClientSecret;

impl Resource for OidcClientSecret {
    const KIND: &'static str = "OidcClientSecret";
    const PLURAL_NAME: &'static str = "oidc-client-secrets";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Cluster;
    const CLUSTER_POLICY: ClusterPolicy = ClusterPolicy::NodeSecret;
    type Specification = OidcClientSecretSpecification;
    type Status = AccountSettingsStatus;
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcClientSecretSpecification {
    pub client_secret: String,
}

impl fmt::Debug for OidcClientSecretSpecification {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("OidcClientSecretSpecification").finish_non_exhaustive()
    }
}

impl Validate for OidcClientSecretSpecification {
    fn validate(&self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(!self.client_secret.is_empty(), "specification.client_secret", "must not be empty");
        error.into_result()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSetup;

impl Resource for AccountSetup {
    const KIND: &'static str = "AccountSetup";
    const PLURAL_NAME: &'static str = "account-setups";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Cluster;
    const CLUSTER_POLICY: ClusterPolicy = ClusterPolicy::NodeSecret;
    type Specification = AccountSetupSpecification;
    type Status = AccountSettingsStatus;
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountSetupSpecification {
    pub code_sha256: String,
    #[serde(default)]
    pub allows_recovery: bool,
}

impl fmt::Debug for AccountSetupSpecification {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("AccountSetupSpecification").finish_non_exhaustive()
    }
}

impl Validate for AccountSetupSpecification {
    fn validate(&self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(
            self.code_sha256.len() == 64 && self.code_sha256.chars().all(|digit| digit.is_ascii_hexdigit()),
            "specification.code_sha256",
            "must be a SHA-256 digest in hexadecimal",
        );
        error.into_result()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oidc() -> OidcSettings {
        OidcSettings {
            issuer: String::from("https://login.example.com"),
            client_id: String::from("amafu"),
            scopes: default_scopes(),
            name_claim: default_name_claim(),
            groups_claim: default_groups_claim(),
            certificate_authority: None,
            group_roles: vec![
                GroupRole {
                    group: String::from("staff"),
                    role: Role::Viewer,
                    project: ProjectName::new("default").unwrap(),
                },
                GroupRole {
                    group: String::from("ops"),
                    role: Role::Admin,
                    project: ProjectName::new("default").unwrap(),
                },
            ],
        }
    }

    #[test]
    fn the_strongest_mapped_group_decides_the_role_and_unmapped_groups_get_none() {
        let settings = oidc();
        let both = [String::from("staff"), String::from("ops")];
        assert_eq!(settings.role_for(&both).map(|mapping| mapping.role), Some(Role::Admin));
        assert_eq!(
            settings.role_for(&[String::from("staff")]).map(|mapping| mapping.role),
            Some(Role::Viewer)
        );
        assert!(settings.role_for(&[String::from("visitors")]).is_none());
    }

    #[test]
    fn local_sign_in_stays_on_until_an_identity_provider_is_configured() {
        let mut settings = AccountSettingsSpecification { local_sign_in: false, oidc: None };
        assert!(settings.validate().is_err());
        settings.oidc = Some(oidc());
        assert!(settings.validate().is_ok());
        settings.oidc.as_mut().unwrap().issuer = String::from("http://login.example.com");
        assert!(settings.validate().is_err());
    }
}
