use std::collections::BTreeMap;
use std::net::{SocketAddr, SocketAddrV4};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use amafu_api::server::{crypto_provider, parse_certificates};
use amafu_blockstore::protocol::{
    DISK_SERVICE_PORT, PROTOCOL_HEADER, PROTOCOL_VERSION, REQUEST_HEADER, paths, port_for,
};
use amafu_domain::NodeName;
use amafu_domain::kinds::block_device::DiskId;
use bytes::Bytes;
use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use serde::Serialize;

use crate::placement::PeerError;

pub const DISK_HEADER: &str = "x-amafu-disk";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const PING_TIMEOUT: Duration = Duration::from_secs(1);
const REPLICATION_TIMEOUT: Duration = Duration::from_secs(3);
const CLIENT_TIMEOUT: Duration = Duration::from_secs(6);

#[must_use]
pub fn timeout_for(path: &str) -> Duration {
    match path {
        paths::PING => PING_TIMEOUT,
        paths::REPLICATE => REPLICATION_TIMEOUT,
        paths::CLIENT_READ | paths::CLIENT_WRITE | paths::CLIENT_DISCARD => CLIENT_TIMEOUT,
        _ => REQUEST_TIMEOUT,
    }
}
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const LIVENESS_PING_INTERVAL: Duration = Duration::from_millis(500);
const LIVENESS_PING_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NodeIdentity {
    pub certificate_pem: String,
    pub private_key_pem: String,
    pub certificate_authority_pem: String,
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

pub struct StorageTransport {
    identity: NodeIdentity,
    clients: Mutex<BTreeMap<NodeName, (SocketAddrV4, reqwest::Client)>>,
}

fn invalid(error: impl std::fmt::Display) -> PeerError {
    PeerError(error.to_string())
}

impl StorageTransport {
    #[must_use]
    pub fn new(identity: NodeIdentity) -> Self {
        Self { identity, clients: Mutex::default() }
    }

    fn tls(&self) -> Result<rustls::ClientConfig, PeerError> {
        let mut roots = rustls::RootCertStore::empty();
        for certificate in
            parse_certificates(self.identity.certificate_authority_pem.as_bytes()).map_err(invalid)?
        {
            roots.add(certificate).map_err(invalid)?;
        }
        let chain = parse_certificates(self.identity.certificate_pem.as_bytes()).map_err(invalid)?;
        let key = rustls_pem_key(&self.identity.private_key_pem)?;
        let mut tls = rustls::ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(invalid)?
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, key)
            .map_err(invalid)?;
        tls.alpn_protocols = vec![b"h2".to_vec()];
        Ok(tls)
    }

    fn client_for(&self, node: &NodeName, address: SocketAddrV4) -> Result<reqwest::Client, PeerError> {
        let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((known, client)) = clients.get(node)
            && *known == address
        {
            return Ok(client.clone());
        }
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(self.tls()?)
            .resolve(node.as_str(), SocketAddr::V4(address))
            .http2_prior_knowledge()
            .connect_timeout(CONNECT_TIMEOUT)
            .http2_keep_alive_interval(LIVENESS_PING_INTERVAL)
            .http2_keep_alive_timeout(LIVENESS_PING_TIMEOUT)
            .http2_keep_alive_while_idle(true)
            .build()
            .map_err(invalid)?;
        clients.insert(node.clone(), (address, client.clone()));
        Ok(client)
    }

    pub async fn send(
        &self,
        node: &NodeName,
        address: SocketAddrV4,
        path: &str,
        disk: Option<DiskId>,
        request: &impl Serialize,
        body: Bytes,
    ) -> Result<Reply, PeerError> {
        let client = self.client_for(node, address)?;
        let header = serde_json::to_string(request).map_err(invalid)?;
        let call = |port: u16, body: Bytes| {
            let mut call = client
                .post(format!("https://{node}:{port}{path}"))
                .header(REQUEST_HEADER, header.clone())
                .header(PROTOCOL_HEADER, PROTOCOL_VERSION.to_string())
                .timeout(timeout_for(path))
                .body(body);
            if let Some(disk) = disk {
                call = call.header(DISK_HEADER, disk.to_string());
            }
            call.send()
        };
        let port = port_for(path);
        let response = match call(port, body.clone()).await {
            Err(error) if error.is_connect() && port != DISK_SERVICE_PORT => {
                call(DISK_SERVICE_PORT, body).await
            }
            sent => sent,
        }
        .map_err(|error| PeerError(format!("{node}: {error}")))?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.bytes().await.map_err(invalid)?;
        Ok(Reply { status, headers, body })
    }
}

fn rustls_pem_key(pem: &str) -> Result<rustls::pki_types::PrivateKeyDer<'static>, PeerError> {
    use rustls::pki_types::pem::PemObject;
    rustls::pki_types::PrivateKeyDer::from_pem_slice(pem.as_bytes()).map_err(invalid)
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    #[test]
    fn a_client_outwaits_the_replication_its_primary_waits_for() {
        assert!(timeout_for(paths::CLIENT_WRITE) > timeout_for(paths::REPLICATE));
        assert!(timeout_for(paths::PING) < timeout_for(paths::REPLICATE));
        assert_eq!(timeout_for(paths::WHOLE_EXTENT), REQUEST_TIMEOUT);
    }
}
