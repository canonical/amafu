use std::path::Path;

use amafu_api::authentication::generate_token;
use amafu_api::{Principal, TokenIdentity};
use amafu_domain::ProjectName;
use amafu_domain::access::Role;
use amafu_installation::configuration::{
    ClusterSettings, Member, MemberCredentials, node_configuration as installation_configuration,
};
use amafu_node_configuration::NodeConfiguration;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::description::{InstallDescription, MachineSection};
use amafu_authority::{CertificateAuthority, IssuanceError};

pub use amafu_installation::configuration::{API_PORT, STATE_PORT};

pub const ADMIN_PROJECT: &str = "default";
pub const INSTALL_TOKEN_LIFETIME: time::Duration = time::Duration::hours(6);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterCredentials {
    pub authority: CertificateAuthority,
    pub admin_token: String,
    #[serde(default, with = "time::serde::rfc3339::option", skip_serializing_if = "Option::is_none")]
    pub token_expires_at: Option<OffsetDateTime>,
}

#[derive(Debug, thiserror::Error)]
pub enum CredentialsError {
    #[error(transparent)]
    Issuance(#[from] IssuanceError),
    #[error("the cluster credentials cannot be kept: {0}")]
    Storage(#[from] std::io::Error),
    #[error("the cluster credentials are corrupt: {0}")]
    Corrupt(#[from] serde_json::Error),
    #[error("a name is invalid: {0}")]
    Name(#[from] amafu_domain::InvalidName),
}

impl ClusterCredentials {
    pub fn load(path: &Path) -> Result<Self, CredentialsError> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    pub fn load_or_create(path: &Path, cluster_name: &str) -> Result<Self, CredentialsError> {
        match std::fs::read(path) {
            Ok(bytes) => return Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            Err(_) => {}
        }
        let credentials = Self {
            authority: CertificateAuthority::generate(&format!("{cluster_name} cluster authority"))?,
            admin_token: generate_token(),
            token_expires_at: Some(OffsetDateTime::now_utc() + INSTALL_TOKEN_LIFETIME),
        };
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        std::io::Write::write_all(&mut options.open(path)?, &serde_json::to_vec_pretty(&credentials)?)?;
        Ok(credentials)
    }

    pub fn admin_identity(&self) -> Result<TokenIdentity, CredentialsError> {
        let principal = Principal {
            name: String::from("installer-admin"),
            role: Role::Admin,
            project: ProjectName::new(ADMIN_PROJECT)?,
        };
        Ok(TokenIdentity::for_token(principal, &self.admin_token, self.token_expires_at))
    }
}

#[must_use]
pub fn member_of(description: &InstallDescription, machine: &MachineSection) -> Member {
    Member {
        node: machine.node.clone(),
        roles: description.roles_of(machine),
        zone: machine.zone.clone(),
        underlay: machine.underlay.clone(),
        management: machine.management.clone(),
        storage: machine.storage.clone(),
    }
}

#[must_use]
pub fn api_endpoint(machine: &MachineSection) -> String {
    format!("https://{}:{API_PORT}", machine.reachable_address())
}

pub fn node_configuration(
    description: &InstallDescription,
    machine: &MachineSection,
    credentials: &ClusterCredentials,
) -> Result<NodeConfiguration, CredentialsError> {
    let member = member_of(description, machine);
    let core_members: Vec<Member> =
        description.core_members().map(|core| member_of(description, core)).collect();
    let cluster = ClusterSettings {
        voters: core_members.iter().map(Member::state_address).collect(),
        core_members: core_members.iter().map(Member::core_endpoint).collect(),
        resolvers: description.cluster.resolvers.clone(),
        image_keys: description.cluster.image_keys.clone(),
        confirm_after_seconds: description.cluster.confirm_after_seconds,
    };
    let issued = MemberCredentials::issue(&credentials.authority, &member)?;
    Ok(installation_configuration(&member, &cluster, issued, vec![credentials.admin_identity()?]))
}
