use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use amafu_api::diagnostics::{BOOT_PATH, BootFacts};
use std::sync::Arc;

use amafu_api::{ApiClient, HttpTransport};
use amafu_domain::access::Role;
use amafu_domain::kinds::cluster_version::{
    ClusterVersion, ClusterVersionSpecification, cluster_version_name,
};
use amafu_domain::kinds::node::NodeRole;
use amafu_domain::kinds::storage_backend::{PluginBackend, PluginModule, StorageProviderSpecification};
use amafu_domain::{NodeName, ProjectName};
use amafu_network::{StaticAddress, UnderlayConfiguration};
use amafu_node_configuration::{
    ApiSection, ComputeSection, DiagnosticsSection, Directories, EnvironmentsSection, FencingSection,
    IdentitySection, NodeConfiguration, NodeSection, SUPPORTED_VERSION, SchedulingSection, StateSection,
    UpgradeSection,
};
use anyhow::{Context, bail};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;

use amafu_interfaces::ImageSigningKey;
use amafu_scenario::{CertificateAuthority, TlsIdentity};

use crate::credentials::{ClientTokens, ServerCredentials, client_tokens};
use crate::lxd::{LxdClient, LxdCredentials};
use crate::nfs::LabNfsServer;
use crate::node_images::{IMAGE_DIRECTORY, PreparedImages, SPDK_PLUGIN_FILE, plugin_module};
use crate::topology::{
    LabNode, LabSettings, LabTopology, MANAGEMENT_MTU, NODE_API_PORT, NODE_DIAGNOSTICS_PORT, node_listen,
};

const BOOT_TIMEOUT: Duration = Duration::from_secs(180);
const LAB_CPU_OVERCOMMIT_RATIO: u32 = 10;
const BOOT_POLL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LabState {
    pub settings: LabSettings,
    pub topology: LabTopology,
    pub authority: CertificateAuthority,
    pub server: ServerCredentials,
    pub tokens: ClientTokens,
    pub image_fingerprints: Vec<String>,
    #[serde(default)]
    pub nfs: Option<LabNfsServer>,
    #[serde(default)]
    pub block_backends: Vec<(String, StorageProviderSpecification)>,
    #[serde(default)]
    pub node_images: Option<amafu_scenario::NodeImages>,
    #[serde(default)]
    pub image_signing_key: String,
    #[serde(default)]
    pub spdk_plugin: Option<PluginModule>,
}

const LAB_CONFIRM_AFTER_SECONDS: u64 = 30;
const LAB_GIVE_UP_AFTER_SECONDS: u64 = 300;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NodeBoot {
    pub node: String,
    pub seconds_from_start_to_serving: f64,
    pub facts: BootFacts,
}

#[must_use]
pub fn state_file(repository: &Path) -> PathBuf {
    repository.join("target/rig/lab.json")
}

pub fn load_state(repository: &Path) -> anyhow::Result<LabState> {
    let path = state_file(repository);
    let contents =
        std::fs::read(&path).with_context(|| format!("no lab is up ({} is missing)", path.display()))?;
    Ok(serde_json::from_slice(&contents)?)
}

fn save_state(repository: &Path, state: &LabState) -> anyhow::Result<()> {
    let path = state_file(repository);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, serde_json::to_vec_pretty(state)?)?;
    Ok(())
}

pub fn lxd_client(settings: &LabSettings) -> anyhow::Result<LxdClient> {
    let credentials = LxdCredentials::from_snap_configuration(&settings.lxd_endpoint, &settings.lxd_remote)?;
    LxdClient::new(&credentials, &settings.project)
}

fn node_configuration(
    settings: &LabSettings,
    topology: &LabTopology,
    node: &LabNode,
    credentials: &NodeCredentials,
    identities: Vec<amafu_api::TokenIdentity>,
    image_key: &str,
) -> anyhow::Result<NodeConfiguration> {
    let machine = &node.machine;
    let mut roles = BTreeSet::from([NodeRole::Compute]);
    if node.is_core {
        roles.insert(NodeRole::Core);
    }
    let (voters, core_members) = if node.is_core {
        (topology.core_members().map(LabNode::state_address).collect(), Vec::new())
    } else {
        (Vec::new(), topology.core_members().map(LabNode::underlay_api_endpoint).collect())
    };
    Ok(NodeConfiguration {
        version: SUPPORTED_VERSION,
        node: NodeSection { name: NodeName::new(node.name())?, roles, zone: None },
        network: Some(UnderlayConfiguration {
            interface: None,
            mac: Some(machine.underlay_mac),
            address: StaticAddress {
                address: machine.underlay_address,
                prefix_length: settings.underlay.prefix_length(),
            },
            gateway: None,
            mtu: None,
            bond: None,
            vlan: None,
        }),
        management: Some(UnderlayConfiguration {
            interface: None,
            mac: Some(machine.management_mac),
            address: StaticAddress {
                address: machine.management_address,
                prefix_length: settings.prefix_length,
            },
            gateway: Some(settings.gateway),
            mtu: Some(MANAGEMENT_MTU),
            bond: None,
            vlan: None,
        }),
        storage: None,
        identity: Some(IdentitySection {
            certificate: credentials.identity.certificate_pem.clone(),
            private_key: credentials.identity.private_key_pem.clone(),
            certificate_authority: credentials.authority.clone(),
        }),
        api: ApiSection {
            listen: node_listen(NODE_API_PORT),
            certificate: credentials.server.certificate_pem.clone(),
            private_key: credentials.server.private_key_pem.clone(),
            identities,
        },
        state: StateSection { listen: node.state_address(), voters, core_members, ..StateSection::default() },
        directories: Directories::default(),
        compute: ComputeSection { resolvers: vec![settings.gateway], ..ComputeSection::default() },
        fencing: FencingSection::default(),
        scheduling: SchedulingSection {
            cpu_overcommit_ratio: LAB_CPU_OVERCOMMIT_RATIO,
            ..SchedulingSection::default()
        },
        environments: EnvironmentsSection::default(),
        upgrade: UpgradeSection {
            image_keys: vec![image_key.to_owned()],
            confirm_after_seconds: LAB_CONFIRM_AFTER_SECONDS,
            give_up_after_seconds: LAB_GIVE_UP_AFTER_SECONDS,
        },
        diagnostics: Some(DiagnosticsSection { listen: node_listen(NODE_DIAGNOSTICS_PORT) }),
        bootstrap: None,
    })
}

struct NodeCredentials {
    authority: String,
    identity: TlsIdentity,
    server: TlsIdentity,
}

fn issue_node_credentials(
    settings: &LabSettings,
    authority: &CertificateAuthority,
    node: &LabNode,
) -> anyhow::Result<NodeCredentials> {
    let machine = &node.machine;
    let roles: Vec<NodeRole> =
        if node.is_core { vec![NodeRole::Core, NodeRole::Compute] } else { vec![NodeRole::Compute] };
    let addresses = [
        IpAddr::V4(settings.host_address),
        IpAddr::V4(machine.management_address),
        IpAddr::V4(machine.underlay_address),
    ];
    Ok(NodeCredentials {
        authority: authority.certificate_pem.clone(),
        identity: authority.issue_node(&NodeName::new(node.name())?, &roles)?,
        server: authority.issue_server(node.name(), &addresses)?,
    })
}

struct InstalledImage<'a> {
    manifest: &'a Path,
    bundle: &'a Path,
}

fn assemble_disk(
    repository: &Path,
    image: &Path,
    configuration: &Path,
    output: &Path,
    installed: &InstalledImage<'_>,
) -> anyhow::Result<PathBuf> {
    let status = Command::new(repository.join("image/assemble-disk"))
        .arg(image)
        .arg(configuration)
        .arg(output)
        .arg(installed.manifest)
        .arg(installed.bundle)
        .status()
        .context("running image/assemble-disk")?;
    if !status.success() {
        bail!("image/assemble-disk failed with {status}");
    }
    Ok(output.join("lxd-image.tar"))
}

async fn ensure_project(lxd: &LxdClient, settings: &LabSettings) -> anyhow::Result<()> {
    let default = lxd.in_project("default");
    if default.exists(&format!("/1.0/projects/{}", settings.project)).await? {
        return Ok(());
    }
    let body = json!({
        "name": settings.project,
        "description": "Amafu virtual lab",
        "config": {
            "features.images": "false",
            "features.profiles": "true",
            "features.storage.volumes": "true",
            "limits.memory": "28GiB",
            "limits.cpu": "20",
        },
    });
    default.request(Method::POST, "/1.0/projects", Some(body)).await?;
    Ok(())
}

fn instance_definition(settings: &LabSettings, node: &LabNode, fingerprint: &str) -> serde_json::Value {
    let machine = &node.machine;
    let proxy = |listen_port: u16, node_port: u16| {
        json!({
            "type": "proxy",
            "listen": format!("tcp:{}:{listen_port}", settings.host_address),
            "connect": format!("tcp:{}:{node_port}", machine.management_address),
            "nat": "true",
        })
    };
    json!({
        "name": machine.name,
        "type": "virtual-machine",
        "source": { "type": "image", "fingerprint": fingerprint },
        "config": {
            "limits.cpu": node.cpu_count.to_string(),
            "limits.memory": format!("{}GiB", node.memory_gibibytes),
            "boot.mode": "uefi-secureboot",
        },
        "devices": {
            "root": {
                "type": "disk",
                "path": "/",
                "pool": settings.storage_pool,
                "size": format!("{}GiB", node.disk_gibibytes),
            },
            "eth0": {
                "type": "nic",
                "network": settings.network,
                "hwaddr": machine.management_mac.to_string(),
                "ipv4.address": machine.management_address.to_string(),
            },
            "eth1": { "type": "nic", "network": machine.port_network, "hwaddr": machine.underlay_mac.to_string() },
            "vtpm": { "type": "tpm", "path": "/dev/tpm0" },
            "api": proxy(node.api_port, NODE_API_PORT),
            "diagnostics": proxy(node.diagnostics_port, NODE_DIAGNOSTICS_PORT),
        },
    })
}

pub async fn wait_until_serving(settings: &LabSettings, node: &LabNode) -> anyhow::Result<NodeBoot> {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(2)).build()?;
    let url = format!("{}{BOOT_PATH}", node.diagnostics_endpoint(settings));
    let started = Instant::now();
    loop {
        if let Ok(response) = http.get(&url).send().await
            && response.status().is_success()
        {
            let facts: BootFacts = response.json().await?;
            if facts.seconds_from_kernel_start_to_serving.is_some() {
                return Ok(NodeBoot {
                    node: node.name().to_owned(),
                    seconds_from_start_to_serving: started.elapsed().as_secs_f64(),
                    facts,
                });
            }
        }
        if started.elapsed() >= BOOT_TIMEOUT {
            bail!("{} did not start serving within {} seconds", node.name(), BOOT_TIMEOUT.as_secs());
        }
        tokio::time::sleep(BOOT_POLL).await;
    }
}

fn generated_password() -> String {
    amafu_api::authentication::generate_token().chars().filter(char::is_ascii_alphanumeric).take(24).collect()
}

struct LabImages<'a> {
    prepared: &'a PreparedImages,
    public_key: &'a str,
}

async fn create_nodes(
    repository: &Path,
    lxd: &LxdClient,
    settings: &LabSettings,
    topology: &LabTopology,
    authority: &CertificateAuthority,
    identities: &[amafu_api::TokenIdentity],
    images: &LabImages<'_>,
) -> anyhow::Result<Vec<String>> {
    let image = repository.join(&settings.image_directory);
    let work = repository.join("target/rig/work");
    std::fs::create_dir_all(&work)?;
    let manifest = work.join("installed-image.json");
    std::fs::write(&manifest, serde_json::to_vec_pretty(&images.prepared.images.installed)?)?;
    let bundle = images
        .prepared
        .files
        .iter()
        .find(|(name, _)| name == "installed.tar")
        .map(|(_, path)| path.clone())
        .context("the installed image bundle was not prepared")?;
    let installed = InstalledImage { manifest: &manifest, bundle: &bundle };
    let mut fingerprints = Vec::new();
    for node in &topology.nodes {
        let credentials = issue_node_credentials(settings, authority, node)?;
        let configuration = node_configuration(
            settings,
            topology,
            node,
            &credentials,
            identities.to_vec(),
            images.public_key,
        )?;
        let configuration_path = work.join(format!("{}-configuration.yaml", node.name()));
        std::fs::write(&configuration_path, serde_yaml_ng::to_string(&configuration)?)?;
        let tarball =
            assemble_disk(repository, &image, &configuration_path, &work.join(node.name()), &installed)?;
        let fingerprint = lxd.upload_image(&tarball).await?;
        lxd.request(Method::POST, "/1.0/instances", Some(instance_definition(settings, node, &fingerprint)))
            .await?;
        std::fs::remove_dir_all(work.join(node.name()))?;
        fingerprints.push(fingerprint);
    }
    Ok(fingerprints)
}

pub async fn up(
    repository: &Path,
    settings: LabSettings,
    node_count: u8,
) -> anyhow::Result<(LabState, Vec<NodeBoot>)> {
    let image = repository.join(&settings.image_directory);
    if !image.join("esp").is_dir() {
        bail!("no built image in {}; run image/build test first", image.display());
    }
    let topology = LabTopology::standard(&settings, node_count);
    let lxd = lxd_client(&settings)?;
    ensure_project(&lxd, &settings).await?;
    crate::switch::create_port_networks(&lxd, &topology).await?;
    crate::switch::create(&lxd, &settings, &topology).await?;
    let nfs = crate::nfs::create(&lxd, &settings, &topology).await?;
    let nvme_password = generated_password();
    let nvme = crate::spdk::create(&lxd, &settings, &topology, &nvme_password).await?;
    let ceph_password = generated_password();
    let authority = CertificateAuthority::generate("Amafu lab certificate authority")?;
    crate::ceph::create(&lxd, &settings, &topology, &ceph_password, &authority).await?;
    let (tokens, identities) = client_tokens(OffsetDateTime::now_utc())?;
    let (signing_key, signing_document) = ImageSigningKey::generate()?;
    let prepared = crate::node_images::prepare(
        &image,
        &repository.join("target/rig/images"),
        topology.nfs_server.underlay_address,
        &signing_key,
    )?;
    let public_key = signing_key.public_key_hexadecimal();
    let lab_images = LabImages { prepared: &prepared, public_key: &public_key };
    let fingerprints =
        create_nodes(repository, &lxd, &settings, &topology, &authority, &identities, &lab_images).await?;
    let server = ServerCredentials {
        certificate_authority: authority.certificate_pem.clone(),
        certificate: String::new(),
        private_key: String::new(),
    };
    let mut state = LabState {
        settings,
        topology,
        authority,
        server,
        tokens,
        image_fingerprints: fingerprints,
        nfs: Some(nfs),
        block_backends: vec![(String::from("nvme-tcp"), nvme)],
        node_images: Some(prepared.images.clone()),
        image_signing_key: hex::encode(signing_document),
        spdk_plugin: None,
    };
    save_state(repository, &state)?;
    let waited = crate::switch::wait_until_ready(&lxd).await?;
    tracing::info!(seconds = waited.as_secs(), "the lab switch is ready");
    let starts = state.topology.nodes.iter().map(|node| lxd.change_state(node.name(), "start", false));
    futures::future::try_join_all(starts).await?;
    let mut boots = Vec::new();
    for node in &state.topology.nodes {
        boots.push(wait_until_serving(&state.settings, node).await?);
    }
    record_installed_image(&state).await?;
    let waited = crate::nfs::wait_until_serving(&lxd, &state.topology).await?;
    tracing::info!(seconds = waited.as_secs(), "the NFS server is serving");
    crate::node_images::publish(&lxd, &state.topology.nfs_server.name, &prepared).await?;
    let plugin = repository.join("plugins/target/wasm32-wasip2/release").join(SPDK_PLUGIN_FILE);
    let plugin_path = format!("{IMAGE_DIRECTORY}/{SPDK_PLUGIN_FILE}");
    lxd.push_file(&state.topology.nfs_server.name, &plugin_path, std::fs::read(&plugin)?).await?;
    state.spdk_plugin = Some(plugin_module(&plugin, state.topology.nfs_server.underlay_address)?);
    tracing::info!("the node images and the storage plugin are published");
    let waited = crate::spdk::wait_until_serving(&lxd, &state.topology).await?;
    tracing::info!(seconds = waited.as_secs(), "the NVMe/TCP target is serving");
    let ceph =
        crate::ceph::wait_until_serving(&lxd, &state.topology, &ceph_password, &state.authority).await?;
    tracing::info!("the Ceph cluster is serving");
    state.block_backends.push((String::from("ceph-rbd"), ceph));
    save_state(repository, &state)?;
    Ok((state, boots))
}

#[must_use]
pub fn contract_backends(state: &LabState) -> Vec<(String, StorageProviderSpecification)> {
    let mut backends = vec![(String::from("local-disk"), StorageProviderSpecification::LocalDisk)];
    if let Some(nfs) = &state.nfs {
        let (server, export) = (nfs.address.to_string(), nfs.export.clone());
        backends.push((String::from("nfs"), StorageProviderSpecification::Nfs { server, export }));
    }
    backends.extend(state.block_backends.iter().cloned());
    let target = state.block_backends.iter().find_map(|(_, backend)| match backend {
        StorageProviderSpecification::NvmeTcp {
            management,
            management_user,
            management_password,
            addresses,
            pool,
        } => Some((management, management_user, management_password, addresses, pool)),
        _ => None,
    });
    if let (Some(module), Some((management, user, password, addresses, pool))) = (&state.spdk_plugin, target)
    {
        let secrets = user.iter().map(|user| (String::from("user"), user.clone()));
        let secrets =
            secrets.chain(password.iter().map(|password| (String::from("password"), password.clone())));
        let addresses: Vec<String> = addresses.iter().map(ToString::to_string).collect();
        backends.push((
            String::from("spdk-plugin"),
            StorageProviderSpecification::Plugin(PluginBackend {
                module: module.clone(),
                configuration: json!({"management": management, "addresses": addresses, "pool": pool}),
                endpoints: vec![management.clone()],
                secrets: secrets.collect(),
            }),
        ));
    }
    backends
}

async fn record_installed_image(state: &LabState) -> anyhow::Result<()> {
    let installed =
        state.node_images.as_ref().map(|images| images.installed.clone()).context("the lab has no images")?;
    let core = state.topology.nodes.first().context("the lab has no node")?;
    let transport = HttpTransport::new(
        &core.api_endpoint(&state.settings),
        Some(state.server.certificate_authority.as_bytes()),
    )?;
    let project = ProjectName::new(crate::credentials::PROJECTS[0])?;
    let admin = ApiClient::new(Arc::new(transport), state.tokens.token(Role::Admin, &project));
    let started = Instant::now();
    loop {
        match admin
            .create::<ClusterVersion>(
                &cluster_version_name(),
                &ClusterVersionSpecification::installed(installed.clone()),
            )
            .await
        {
            Ok(_) => return Ok(()),
            Err(error) if error.is_conflict() => return Ok(()),
            Err(error) if started.elapsed() < BOOT_TIMEOUT => {
                tracing::info!(%error, "the cluster cannot record its image yet");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn last_path_segment(url: &str) -> &str {
    let path = url.split_once('?').map_or(url, |(path, _)| path);
    path.rsplit('/').next().unwrap_or_default()
}

async fn stop_instance(lxd: &LxdClient, name: &str) -> anyhow::Result<()> {
    let started = Instant::now();
    loop {
        let state = lxd.request(Method::GET, &format!("/1.0/instances/{name}/state"), None).await?;
        if state["status"].as_str() == Some("Stopped") {
            return Ok(());
        }
        if let Err(error) = lxd.change_state(name, "stop", true).await {
            tracing::info!(%error, instance = name, "stopping failed; retrying");
        }
        if started.elapsed() >= BOOT_TIMEOUT {
            bail!("{name} did not stop");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

pub async fn down(repository: &Path, settings: &LabSettings) -> anyhow::Result<()> {
    let lxd = lxd_client(settings)?;
    let default = lxd.in_project("default");
    let recorded = load_state(repository).ok();
    if default.exists(&format!("/1.0/projects/{}", settings.project)).await? {
        let instances = lxd.request(Method::GET, "/1.0/instances", None).await?;
        for url in instances.as_array().into_iter().flatten().filter_map(|value| value.as_str()) {
            let name = last_path_segment(url);
            stop_instance(&lxd, name).await?;
            lxd.request(Method::DELETE, &format!("/1.0/instances/{name}"), None).await?;
        }
        let profile = default.in_project(&settings.project);
        let _ = profile
            .request(Method::PUT, "/1.0/profiles/default", Some(json!({ "config": {}, "devices": {} })))
            .await;
        default.request(Method::DELETE, &format!("/1.0/projects/{}", settings.project), None).await?;
    }
    for fingerprint in recorded.iter().flat_map(|state| state.image_fingerprints.iter()) {
        let _ = default.request(Method::DELETE, &format!("/1.0/images/{fingerprint}"), None).await;
    }
    crate::switch::delete_port_networks(&lxd).await?;
    let _ = std::fs::remove_file(state_file(repository));
    let _ = std::fs::remove_dir_all(repository.join("target/rig/work"));
    Ok(())
}
