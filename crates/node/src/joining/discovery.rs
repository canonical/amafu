use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;

use amafu_domain::ObjectReference;
use amafu_domain::kinds::cluster_authority::{ClusterAuthority, cluster_authority_name};
use amafu_interfaces::objects::get;
use amafu_interfaces::{Consistency, Store};

use amafu_installation::configuration::API_PORT;
use amafu_joining::wire::{DISCOVERY_PORT, DISCOVERY_QUESTION, DiscoveryAnswer};
use tokio::net::UdpSocket;
use tokio::task::JoinSet;

async fn cluster_name(store: &dyn Store) -> String {
    let reference = ObjectReference::of::<ClusterAuthority>(None, cluster_authority_name());
    get::<ClusterAuthority>(store, &reference, Consistency::Stale)
        .await
        .ok()
        .flatten()
        .map(|authority| authority.specification.cluster_name)
        .unwrap_or_default()
}

async fn answer_questions(store: Arc<dyn Store>, address: Ipv4Addr) -> std::io::Result<()> {
    let socket = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT)).await?;
    let mut question = [0_u8; 128];
    loop {
        let (length, asker) = socket.recv_from(&mut question).await?;
        if question[..length] != *DISCOVERY_QUESTION {
            continue;
        }
        let answer = DiscoveryAnswer {
            cluster: cluster_name(store.as_ref()).await,
            api: format!("https://{address}:{API_PORT}"),
        };
        socket.send_to(&serde_json::to_vec(&answer).map_err(std::io::Error::other)?, asker).await?;
    }
}

pub fn discovery_role(roles: &mut JoinSet<()>, store: Arc<dyn Store>, address: Ipv4Addr) {
    roles.spawn(crate::roles::supervise("join-discovery", move || {
        let store = Arc::clone(&store);
        async move {
            match answer_questions(store, address).await {
                Ok(()) => String::from("discovery stopped"),
                Err(error) => error.to_string(),
            }
        }
    }));
}
