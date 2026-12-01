use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const ALLOWED: &[(&str, &[&str])] = &[
    ("amafu-domain", &[]),
    ("amafu-interfaces", &["amafu-domain"]),
    ("amafu-reconciler", &["amafu-domain", "amafu-interfaces"]),
    ("amafu-scheduler", &["amafu-domain"]),
    ("amafu-token-issuer", &["amafu-domain", "amafu-interfaces"]),
    ("amafu-client-tls", &["amafu-interfaces"]),
    ("amafu-kubernetes-client", &["amafu-client-tls", "amafu-interfaces"]),
    ("amafu-juju-client", &["amafu-client-tls", "amafu-interfaces"]),
    ("amafu-lxd-client", &["amafu-client-tls", "amafu-domain", "amafu-interfaces"]),
    ("amafu-image-catalog", &["amafu-domain", "amafu-interfaces"]),
    ("amafu-ssh-key-pair", &[]),
    (
        "amafu-controllers",
        &[
            "amafu-blockstore",
            "amafu-domain",
            "amafu-interfaces",
            "amafu-reconciler",
            "amafu-scheduler",
            "amafu-token-issuer",
        ],
    ),
    ("amafu-state", &["amafu-domain", "amafu-interfaces", "amafu-system"]),
    ("amafu-hypervisor", &["amafu-domain", "amafu-guest-agent", "amafu-interfaces"]),
    ("amafu-network", &["amafu-domain", "amafu-interfaces"]),
    ("amafu-storage", &["amafu-domain", "amafu-interfaces", "amafu-system"]),
    ("amafu-guest-agent", &["amafu-domain", "amafu-interfaces", "amafu-network", "amafu-system"]),
    ("amafu-system", &[]),
    ("amafu-joining", &[]),
    ("amafu-website", &["amafu-dashboard"]),
    ("amafu-api", &["amafu-domain", "amafu-interfaces", "amafu-token-issuer"]),
    ("amafu-boot-slots", &["amafu-domain", "amafu-interfaces"]),
    ("amafu-cluster-address", &["amafu-domain"]),
    ("amafu-blockstore", &["amafu-domain"]),
    (
        "amafu-disk-service",
        &["amafu-api", "amafu-blockstore", "amafu-domain", "amafu-interfaces", "amafu-system"],
    ),
    ("amafu-node-inspection", &["amafu-api", "amafu-domain", "amafu-interfaces"]),
    ("amafu-audit-export", &["amafu-domain", "amafu-interfaces"]),
    ("amafu-authority", &["amafu-api", "amafu-domain"]),
    ("amafu-install-wizard", &["amafu-domain", "amafu-installation", "amafu-network"]),
    (
        "amafu-installation",
        &[
            "amafu-api",
            "amafu-authority",
            "amafu-boot-slots",
            "amafu-domain",
            "amafu-interfaces",
            "amafu-network",
            "amafu-node-configuration",
            "amafu-system",
        ],
    ),
    ("amafu-dashboard", &["amafu-api", "amafu-domain"]),
    (
        "amafu-installer",
        &[
            "amafu-api",
            "amafu-authority",
            "amafu-installation",
            "amafu-controllers",
            "amafu-domain",
            "amafu-interfaces",
            "amafu-network",
            "amafu-node-configuration",
            "amafu-reconciler",
        ],
    ),
    (
        "amafu-command-line",
        &[
            "amafu-api",
            "amafu-dashboard",
            "amafu-domain",
            "amafu-installer",
            "amafu-interfaces",
            "amafu-joining",
            "amafu-ssh-key-pair",
        ],
    ),
    (
        "amafu-node-configuration",
        &["amafu-api", "amafu-controllers", "amafu-domain", "amafu-interfaces", "amafu-network"],
    ),
    (
        "amafu-node",
        &[
            "amafu-api",
            "amafu-authority",
            "amafu-audit-export",
            "amafu-blockstore",
            "amafu-boot-slots",
            "amafu-client-tls",
            "amafu-cluster-address",
            "amafu-controllers",
            "amafu-dashboard",
            "amafu-disk-service",
            "amafu-domain",
            "amafu-hypervisor",
            "amafu-image-catalog",
            "amafu-install-wizard",
            "amafu-installation",
            "amafu-interfaces",
            "amafu-joining",
            "amafu-juju-client",
            "amafu-kubernetes-client",
            "amafu-lxd-client",
            "amafu-network",
            "amafu-node-configuration",
            "amafu-node-inspection",
            "amafu-reconciler",
            "amafu-state",
            "amafu-storage",
            "amafu-system",
            "amafu-token-issuer",
        ],
    ),
];

fn crates_directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates")
}

fn amafu_dependencies(manifest: &toml::Table) -> BTreeSet<String> {
    manifest
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .map(|dependencies| dependencies.keys().filter(|name| name.starts_with("amafu-")).cloned().collect())
        .unwrap_or_default()
}

fn product_crates() -> Result<BTreeMap<String, BTreeSet<String>>, Box<dyn std::error::Error>> {
    let mut crates = BTreeMap::new();
    for entry in std::fs::read_dir(crates_directory())? {
        let manifest_path = entry?.path().join("Cargo.toml");
        let Ok(contents) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        let manifest: toml::Table = contents.parse()?;
        let name = manifest["package"]["name"].as_str().ok_or("a package has no name")?.to_owned();
        crates.insert(name, amafu_dependencies(&manifest));
    }
    Ok(crates)
}

#[test]
fn every_product_crate_depends_only_on_the_layers_it_may_use() {
    let allowed: BTreeMap<&str, BTreeSet<String>> = ALLOWED
        .iter()
        .map(|(name, dependencies)| {
            (*name, dependencies.iter().map(|dependency| (*dependency).to_owned()).collect())
        })
        .collect();
    for (name, dependencies) in product_crates().unwrap() {
        let permitted = allowed.get(name.as_str()).unwrap_or_else(|| panic!("{name} has no layering rule"));
        let forbidden: Vec<&String> = dependencies.difference(permitted).collect();
        assert!(forbidden.is_empty(), "{name} must not depend on {forbidden:?}");
    }
}
