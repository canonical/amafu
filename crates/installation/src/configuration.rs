use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};

use amafu_api::TokenIdentity;
use amafu_authority::{CertificateAuthority, IssuanceError, TlsIdentity};
use amafu_domain::kinds::node::NodeRole;
use amafu_domain::{NodeName, ZoneName};
use amafu_network::UnderlayConfiguration;
use amafu_node_configuration::{
    ApiSection, ComputeSection, Directories, EnvironmentsSection, FencingSection, IdentitySection,
    NodeConfiguration, NodeSection, SUPPORTED_VERSION, SchedulingSection, StateSection, UpgradeSection,
};

pub const API_PORT: u16 = 7443;
pub const STATE_PORT: u16 = 7400;
const GIVE_UP_AFTER_CONFIRMATION_FACTOR: u64 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub node: NodeName,
    pub roles: BTreeSet<NodeRole>,
    pub zone: Option<ZoneName>,
    pub underlay: UnderlayConfiguration,
    pub management: Option<UnderlayConfiguration>,
    pub storage: Option<UnderlayConfiguration>,
}

impl Member {
    #[must_use]
    pub fn underlay_address(&self) -> Ipv4Addr {
        self.underlay.address.address
    }

    #[must_use]
    pub fn reachable_address(&self) -> Ipv4Addr {
        self.management.as_ref().map_or(self.underlay_address(), |management| management.address.address)
    }

    #[must_use]
    pub fn is_core(&self) -> bool {
        self.roles.contains(&NodeRole::Core)
    }

    #[must_use]
    pub fn state_address(&self) -> SocketAddr {
        SocketAddr::V4(SocketAddrV4::new(self.underlay_address(), STATE_PORT))
    }

    #[must_use]
    pub fn core_endpoint(&self) -> String {
        format!("https://{}:{API_PORT}", self.underlay_address())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterSettings {
    pub voters: Vec<SocketAddr>,
    pub core_members: Vec<String>,
    pub resolvers: Vec<Ipv4Addr>,
    pub image_keys: Vec<String>,
    pub confirm_after_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberCredentials {
    pub node: TlsIdentity,
    pub server: TlsIdentity,
    pub certificate_authority: String,
}

impl MemberCredentials {
    pub fn issue(authority: &CertificateAuthority, member: &Member) -> Result<Self, IssuanceError> {
        let roles: Vec<NodeRole> = member.roles.iter().copied().collect();
        let addresses: Vec<IpAddr> =
            BTreeSet::from([IpAddr::V4(member.underlay_address()), IpAddr::V4(member.reachable_address())])
                .into_iter()
                .collect();
        Ok(Self {
            node: authority.issue_node(&member.node, &roles)?,
            server: authority.issue_server(member.node.as_str(), &addresses)?,
            certificate_authority: authority.certificate_pem.clone(),
        })
    }
}

#[must_use]
pub fn node_configuration(
    member: &Member,
    cluster: &ClusterSettings,
    credentials: MemberCredentials,
    identities: Vec<TokenIdentity>,
) -> NodeConfiguration {
    let (voters, core_members) = if member.is_core() {
        (cluster.voters.clone(), Vec::new())
    } else {
        (Vec::new(), cluster.core_members.clone())
    };
    NodeConfiguration {
        version: SUPPORTED_VERSION,
        node: NodeSection {
            name: member.node.clone(),
            roles: member.roles.clone(),
            zone: member.zone.clone(),
        },
        network: Some(member.underlay.clone()),
        management: member.management.clone(),
        storage: member.storage.clone(),
        identity: Some(IdentitySection {
            certificate: credentials.node.certificate_pem,
            private_key: credentials.node.private_key_pem,
            certificate_authority: credentials.certificate_authority,
        }),
        api: ApiSection {
            listen: SocketAddr::from(([0, 0, 0, 0], API_PORT)),
            certificate: credentials.server.certificate_pem,
            private_key: credentials.server.private_key_pem,
            identities,
        },
        state: StateSection {
            listen: member.state_address(),
            voters,
            core_members,
            ..StateSection::default()
        },
        directories: Directories::default(),
        compute: ComputeSection { resolvers: cluster.resolvers.clone(), ..ComputeSection::default() },
        fencing: FencingSection::default(),
        scheduling: SchedulingSection::default(),
        environments: EnvironmentsSection::default(),
        upgrade: UpgradeSection {
            image_keys: cluster.image_keys.clone(),
            confirm_after_seconds: cluster.confirm_after_seconds,
            give_up_after_seconds: cluster.confirm_after_seconds * GIVE_UP_AFTER_CONFIRMATION_FACTOR,
        },
        diagnostics: None,
        bootstrap: None,
    }
}
