use std::net::SocketAddr;
use std::sync::Arc;

use amafu_api::node_identity::NodeAuthenticator;
use amafu_api::server::{TlsIdentities, serve, tls_configuration};
use amafu_hypervisor::RuntimeDirectory;
use amafu_interfaces::{NODE_INSPECTION_PORT, NoNodeInspector, NodeInspector};
use amafu_node_configuration::NodeConfiguration;
use amafu_node_inspection::{
    HttpNodeInspector, InspectionState, InspectorIdentity, JOURNAL_DIRECTORY, Journal, inspection_router,
};
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use crate::roles::{Services, VM_DIRECTORY, supervise};

pub fn open_journal(configuration: &NodeConfiguration, name: &str) {
    let directory = configuration.directories.data.join(JOURNAL_DIRECTORY);
    if let Err(error) = Journal::global().open(&directory, name) {
        tracing::warn!(%error, directory = %directory.display(), "the node journal cannot be opened");
    }
}

#[must_use]
pub fn inspector_for(configuration: &NodeConfiguration) -> Arc<dyn NodeInspector> {
    match &configuration.identity {
        Some(identity) => Arc::new(HttpNodeInspector::new(InspectorIdentity {
            certificate_pem: identity.certificate.clone(),
            private_key_pem: identity.private_key.clone(),
            certificate_authority_pem: identity.certificate_authority.clone(),
        })),
        None => Arc::new(NoNodeInspector),
    }
}

pub fn serve_inspection(
    roles: &mut JoinSet<()>,
    configuration: &NodeConfiguration,
    services: &Services,
) -> anyhow::Result<()> {
    let (Some(identity), Some(network)) = (&configuration.identity, &configuration.network) else {
        return Ok(());
    };
    let listen = SocketAddr::from((network.address.address, NODE_INSPECTION_PORT));
    let tls: Arc<dyn TlsIdentities> =
        Arc::new(tls_configuration(identity.certificate.as_bytes(), identity.private_key.as_bytes())?);
    let runtime = RuntimeDirectory::new(configuration.directories.runtime.join(VM_DIRECTORY));
    let state = InspectionState {
        journal_directory: configuration.directories.data.join(JOURNAL_DIRECTORY),
        consoles: Arc::new(move |vm| runtime.vm(vm).serial_log()),
        authenticator: Arc::new(NodeAuthenticator::new(
            identity.certificate_authority.as_bytes(),
            Arc::clone(&services.store),
        )?),
    };
    let application = inspection_router(state);
    roles.spawn(supervise("node-inspection", move || {
        let (application, tls) = (application.clone(), Arc::clone(&tls));
        async move {
            match TcpListener::bind(listen).await {
                Ok(listener) => {
                    tracing::info!(%listen, "the node can be inspected");
                    serve(listener, Some(tls), application).await.to_string()
                }
                Err(error) => format!("binding {listen} failed: {error}"),
            }
        }
    }));
    Ok(())
}
