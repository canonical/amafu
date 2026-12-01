use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use amafu_api::accounts::{certificate_fingerprint, new_setup_code, setup_code_sha256, setup_name};
use amafu_domain::kinds::account_settings::{AccountSetup, AccountSetupSpecification};
use amafu_domain::kinds::cluster_address::{ClusterAddress, cluster_address_name};
use amafu_domain::kinds::cluster_authority::{ClusterAuthority, cluster_authority_name};
use amafu_domain::kinds::user::User;
use amafu_domain::{Change, ObjectId, ObjectReference};
use amafu_interfaces::objects::{apply, get, list};
use amafu_interfaces::{Consistency, Store};
use amafu_node_configuration::NodeConfiguration;
use tokio::task::JoinSet;

const RETRY_DELAY: Duration = Duration::from_secs(5);
const REMINDER_INTERVAL: Duration = Duration::from_secs(300);
const RECOVERY_WORD: &str = "recover";
const ADDRESS_WAIT_ATTEMPTS: u32 = 6;

fn is_first_core_member(configuration: &NodeConfiguration) -> bool {
    configuration.state.voters.iter().min() == Some(&configuration.state.listen)
}

async fn has_users(store: &dyn Store) -> anyhow::Result<bool> {
    Ok(!list::<User>(store, None, Consistency::Linearizable).await?.is_empty())
}

async fn published_digest(store: &dyn Store) -> Option<String> {
    let reference = ObjectReference::of::<AccountSetup>(None, setup_name());
    get::<AccountSetup>(store, &reference, Consistency::Linearizable)
        .await
        .ok()?
        .filter(|setup| !setup.metadata.is_deleting)
        .map(|setup| setup.specification.code_sha256)
}

async fn publish(store: &dyn Store, code: &str, allows_recovery: bool) -> anyhow::Result<()> {
    let reference = ObjectReference::of::<AccountSetup>(None, setup_name());
    let specification = AccountSetupSpecification { code_sha256: setup_code_sha256(code), allows_recovery };
    let change = match get::<AccountSetup>(store, &reference, Consistency::Linearizable).await? {
        Some(current) => Change::UpdateSpecification {
            expected_generation: Some(current.metadata.generation),
            specification,
        },
        None => Change::Create {
            id: ObjectId::from_uuid(uuid::Uuid::new_v4()),
            name: setup_name(),
            project: None,
            labels: BTreeMap::new(),
            specification,
        },
    };
    apply::<AccountSetup>(store, &reference, change).await?;
    Ok(())
}

async fn dashboard_address(store: &dyn Store) -> Option<String> {
    let reference = ObjectReference::of::<ClusterAddress>(None, cluster_address_name());
    let address = get::<ClusterAddress>(store, &reference, Consistency::Stale).await.ok()??;
    Some(format!("https://{}/", address.specification.address))
}

async fn authority_fingerprint(store: &dyn Store) -> Option<String> {
    let reference = ObjectReference::of::<ClusterAuthority>(None, cluster_authority_name());
    let authority = get::<ClusterAuthority>(store, &reference, Consistency::Stale).await.ok()??;
    certificate_fingerprint(&authority.specification.certificate_pem)
}

async fn announce(store: &dyn Store, code: &str) {
    let place = dashboard_address(store).await.unwrap_or_else(|| String::from("the dashboard"));
    crate::screen::line("");
    crate::screen::line("  No administrator account exists yet.");
    crate::screen::line(format!("  Open {place} and create it with the setup code  {code}"));
    if let Some(fingerprint) = authority_fingerprint(store).await {
        crate::screen::line("  The cluster's certificate authority has the SHA-256 fingerprint");
        crate::screen::line(format!("  {fingerprint}"));
    }
    crate::screen::line("");
}

async fn offer_setup_code(store: &dyn Store) -> anyhow::Result<()> {
    if has_users(store).await? {
        return Ok(());
    }
    let code = new_setup_code();
    publish(store, &code, false).await?;
    tracing::info!("a setup code for the first administrator was published");
    let digest = setup_code_sha256(&code);
    for _ in 0..ADDRESS_WAIT_ATTEMPTS {
        if dashboard_address(store).await.is_some() {
            break;
        }
        tokio::time::sleep(RETRY_DELAY).await;
    }
    while !has_users(store).await.unwrap_or(false) {
        if published_digest(store).await.is_some_and(|published| published != digest) {
            crate::screen::line(
                "  A setup code was issued elsewhere; the one shown on this console no longer works.",
            );
            return Ok(());
        }
        announce(store, &code).await;
        tokio::time::sleep(REMINDER_INTERVAL).await;
    }
    Ok(())
}

async fn recover(store: &dyn Store) {
    let code = new_setup_code();
    match publish(store, &code, true).await {
        Ok(()) => {
            tracing::warn!("a recovery setup code was issued from the console");
            let place = dashboard_address(store).await.unwrap_or_else(|| String::from("the dashboard"));
            crate::screen::line("");
            crate::screen::line(format!(
                "  Recovery: open {place} and set up an administrator with the code  {code}"
            ));
            crate::screen::line(
                "  It creates the account, or makes an existing local account an administrator with a new password.",
            );
            crate::screen::line("");
        }
        Err(error) => crate::screen::line(format!("  No recovery code could be issued: {error:#}")),
    }
}

fn console_lines() -> tokio::sync::mpsc::Receiver<String> {
    let (lines, received) = tokio::sync::mpsc::channel(4);
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if lines.blocking_send(line).is_err() {
                return;
            }
        }
    });
    received
}

pub fn recovery_role(roles: &mut JoinSet<()>, store: Arc<dyn Store>) {
    roles.spawn(async move {
        crate::screen::line(format!("  Type {RECOVERY_WORD} and press Enter on this console to get a setup code for a new administrator."));
        let mut lines = console_lines();
        while let Some(line) = lines.recv().await {
            if line.trim() == RECOVERY_WORD {
                recover(store.as_ref()).await;
            }
        }
    });
}

pub fn setup_code_role(roles: &mut JoinSet<()>, store: Arc<dyn Store>, configuration: &NodeConfiguration) {
    if !is_first_core_member(configuration) {
        return;
    }
    roles.spawn(async move {
        while let Err(error) = offer_setup_code(store.as_ref()).await {
            tracing::warn!(%error, "the setup code cannot be published yet; trying again");
            tokio::time::sleep(RETRY_DELAY).await;
        }
        std::future::pending::<()>().await;
    });
}
