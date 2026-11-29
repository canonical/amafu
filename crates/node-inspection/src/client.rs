use std::collections::BTreeMap;
use std::net::{SocketAddr, SocketAddrV4};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use amafu_api::server::{crypto_provider, parse_certificates};
use amafu_domain::{NodeName, ObjectId};
use amafu_interfaces::{
    ActionError, LogQuery, NODE_INSPECTION_PORT, NodeEndpoint, NodeInspector, NodeLog, VmConsole,
};
use rustls::pki_types::PrivateKeyDer;
use rustls::pki_types::pem::PemObject;
use serde::de::DeserializeOwned;
use time::format_description::well_known::Rfc3339;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct InspectorIdentity {
    pub certificate_pem: String,
    pub private_key_pem: String,
    pub certificate_authority_pem: String,
}

pub struct HttpNodeInspector {
    identity: InspectorIdentity,
    clients: Mutex<BTreeMap<NodeName, (SocketAddrV4, reqwest::Client)>>,
}

fn unreachable(error: impl std::fmt::Display) -> ActionError {
    ActionError::retryable(error.to_string())
}

impl HttpNodeInspector {
    #[must_use]
    pub fn new(identity: InspectorIdentity) -> Self {
        Self { identity, clients: Mutex::default() }
    }

    fn tls(&self) -> Result<rustls::ClientConfig, ActionError> {
        let mut roots = rustls::RootCertStore::empty();
        for certificate in parse_certificates(self.identity.certificate_authority_pem.as_bytes())
            .map_err(ActionError::fatal)?
        {
            roots.add(certificate).map_err(ActionError::fatal)?;
        }
        let chain =
            parse_certificates(self.identity.certificate_pem.as_bytes()).map_err(ActionError::fatal)?;
        let key = PrivateKeyDer::from_pem_slice(self.identity.private_key_pem.as_bytes())
            .map_err(ActionError::fatal)?;
        let mut tls = rustls::ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(ActionError::fatal)?
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, key)
            .map_err(ActionError::fatal)?;
        tls.alpn_protocols = vec![b"h2".to_vec()];
        Ok(tls)
    }

    fn client_for(&self, node: &NodeEndpoint) -> Result<reqwest::Client, ActionError> {
        let address = SocketAddrV4::new(node.address, NODE_INSPECTION_PORT);
        let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((known, client)) = clients.get(&node.name)
            && *known == address
        {
            return Ok(client.clone());
        }
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(self.tls()?)
            .resolve(node.name.as_str(), SocketAddr::V4(address))
            .http2_prior_knowledge()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(ActionError::fatal)?;
        clients.insert(node.name.clone(), (address, client.clone()));
        Ok(client)
    }

    async fn fetch<T: DeserializeOwned>(
        &self,
        node: &NodeEndpoint,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, ActionError> {
        let url = format!("https://{}:{NODE_INSPECTION_PORT}{path}", node.name);
        let response = self.client_for(node)?.get(url).query(query).send().await.map_err(unreachable)?;
        let status = response.status();
        if !status.is_success() {
            let reason = response.text().await.unwrap_or_default();
            return Err(ActionError::retryable(format!("{} answered {status}: {reason}", node.name)));
        }
        response.json().await.map_err(unreachable)
    }
}

#[async_trait::async_trait]
impl NodeInspector for HttpNodeInspector {
    async fn log(&self, node: &NodeEndpoint, query: &LogQuery) -> Result<NodeLog, ActionError> {
        let mut parameters = vec![("lines", query.lines.to_string())];
        if let Some(since) = query.since {
            parameters.push(("since", since.format(&Rfc3339).map_err(ActionError::fatal)?));
        }
        self.fetch(node, crate::server::LOG_PATH, &parameters).await
    }

    async fn console(&self, node: &NodeEndpoint, vm: ObjectId, bytes: u64) -> Result<VmConsole, ActionError> {
        let path = crate::server::CONSOLE_PATH.replace("{vm}", &vm.to_string());
        self.fetch(node, &path, &[("bytes", bytes.to_string())]).await
    }
}
