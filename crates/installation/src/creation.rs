use std::collections::BTreeSet;

use amafu_authority::{CertificateAuthority, IssuanceError};
use amafu_domain::kinds::cluster_address::ClusterAddressSpecification;
use amafu_domain::kinds::node::NodeRole;
use amafu_network::StaticAddress;
use amafu_node_configuration::{BootstrapSection, NodeConfiguration, UpgradeSection};

use crate::answers::{Answers, ClusterAnswer};
use crate::configuration::{ClusterSettings, Member, MemberCredentials, node_configuration};

#[derive(Debug, thiserror::Error)]
pub enum CreationError {
    #[error("these answers join a cluster rather than create one")]
    NotACreation,
    #[error(transparent)]
    Issuance(#[from] IssuanceError),
}

fn first_member(answers: &Answers) -> Member {
    let mut roles = answers.node.roles.clone();
    roles.extend([NodeRole::Core, NodeRole::Dashboard]);
    Member {
        node: answers.node.name.clone(),
        roles,
        zone: answers.node.zone.clone(),
        underlay: answers.network.underlay(),
        management: None,
        storage: None,
    }
}

fn cluster_address(address: StaticAddress, interface: &str) -> ClusterAddressSpecification {
    ClusterAddressSpecification {
        address: address.address,
        prefix_length: address.prefix_length,
        interface: Some(interface.to_owned()),
    }
}

pub fn first_member_configuration(
    answers: &Answers,
    image_keys: &[String],
) -> Result<NodeConfiguration, CreationError> {
    let ClusterAnswer::Create { name, address } = &answers.cluster else {
        return Err(CreationError::NotACreation);
    };
    let authority = CertificateAuthority::generate(&format!("{name} cluster authority"))?;
    let member = first_member(answers);
    let cluster = ClusterSettings {
        voters: vec![member.state_address()],
        core_members: vec![member.core_endpoint()],
        resolvers: answers.network.resolvers.clone(),
        image_keys: image_keys.to_vec(),
        confirm_after_seconds: UpgradeSection::default().confirm_after_seconds,
    };
    let credentials = MemberCredentials::issue(&authority, &member)?;
    let mut configuration = node_configuration(&member, &cluster, credentials, Vec::new());
    configuration.bootstrap = Some(BootstrapSection {
        cluster_name: name.clone(),
        cluster_address: address.map(|address| cluster_address(address, &answers.network.interface_name())),
        authority_certificate: authority.certificate_pem,
        authority_private_key: authority.private_key_pem,
    });
    Ok(configuration)
}

#[must_use]
pub fn first_member_roles(answers: &Answers) -> BTreeSet<NodeRole> {
    first_member(answers).roles
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWERS: &str = "
version: 1
cluster:
  create:
    name: prod-east
    address: 10.0.0.50/24
network:
  interface: eno1
  address: 10.0.0.11/24
  gateway: 10.0.0.1
  resolvers: [10.0.0.2]
disk:
  device: nvme0n1
node:
  name: node-1
  roles: [core]
";

    #[test]
    fn the_first_member_is_the_only_voter_and_carries_what_the_cluster_needs_at_first_start() {
        let answers = Answers::parse(ANSWERS).unwrap();
        let configuration = first_member_configuration(&answers, &[String::from("ab")]).unwrap();
        assert_eq!(configuration.state.voters, vec!["10.0.0.11:7400".parse().unwrap()]);
        assert!(configuration.node.roles.contains(&NodeRole::Dashboard));
        assert_eq!(configuration.upgrade.image_keys, vec![String::from("ab")]);
        assert_eq!(configuration.api.identities.len(), 0);
        let bootstrap = configuration.bootstrap.unwrap();
        assert_eq!(bootstrap.cluster_name, "prod-east");
        assert_eq!(
            bootstrap.cluster_address.unwrap().address,
            "10.0.0.50".parse::<std::net::Ipv4Addr>().unwrap()
        );
        let identity = configuration.identity.unwrap();
        assert_eq!(identity.certificate_authority, bootstrap.authority_certificate);
    }
}
