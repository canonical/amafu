use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use amafu_domain::kinds::node::NodeRole;
use amafu_domain::kinds::node_invitation::{NodeInvitation, NodeInvitationSpecification};
use amafu_domain::{Change, NodeName, ObjectId, ObjectName, ObjectReference, ZoneName};
use amafu_interfaces::objects::{apply, get};
use amafu_interfaces::{Clock, Consistency, Store};
use amafu_joining::{JoinCode, new_code};
use tokio::task::JoinSet;

const CODE_LIFETIME: time::Duration = time::Duration::minutes(10);
const CHECK_INTERVAL: Duration = Duration::from_secs(5);
const RETRY_DELAY: Duration = Duration::from_secs(10);

pub struct ConsoleCodes {
    pub store: Arc<dyn Store>,
    pub clock: Arc<dyn Clock>,
    pub node: NodeName,
    pub zone: Option<ZoneName>,
}

fn reference(name: &ObjectName) -> ObjectReference {
    ObjectReference::of::<NodeInvitation>(None, name.clone())
}

impl ConsoleCodes {
    async fn offer(&self) -> anyhow::Result<(ObjectName, String)> {
        let code = new_code();
        let parsed: JoinCode = code.parse()?;
        let name = ObjectName::new(parsed.invitation())?;
        let specification = NodeInvitationSpecification {
            password_sha256: parsed.password_hexadecimal(),
            roles: BTreeSet::from([NodeRole::Compute]),
            zone: self.zone.clone(),
            expires_at: self.clock.now() + CODE_LIFETIME,
            uses: 1,
            shown_on: Some(self.node.clone()),
        };
        let change = Change::Create {
            id: ObjectId::from_uuid(uuid::Uuid::new_v4()),
            name: name.clone(),
            project: None,
            labels: BTreeMap::new(),
            specification,
        };
        apply::<NodeInvitation>(self.store.as_ref(), &reference(&name), change).await?;
        Ok((name, code))
    }

    async fn is_open(&self, name: &ObjectName) -> bool {
        match get::<NodeInvitation>(self.store.as_ref(), &reference(name), Consistency::Linearizable).await {
            Ok(Some(invitation)) => {
                !invitation.metadata.is_deleting && invitation.specification.is_usable_at(self.clock.now())
            }
            Ok(None) => false,
            Err(_) => true,
        }
    }

    async fn show(&self) -> anyhow::Result<()> {
        let (name, code) = self.offer().await?;
        let zone = self.zone.as_ref().map_or_else(String::new, |zone| format!(" in zone {zone}"));
        crate::screen::line("");
        crate::screen::line(format!("  Join code for a new compute machine{zone}:  {code}"));
        crate::screen::line("  It works for one machine, for 10 minutes; a new one appears after.");
        crate::screen::line("");
        while self.is_open(&name).await {
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
        let _ = apply::<NodeInvitation>(self.store.as_ref(), &reference(&name), Change::Delete).await;
        Ok(())
    }
}

pub fn console_codes_role(roles: &mut JoinSet<()>, codes: ConsoleCodes) {
    roles.spawn(async move {
        loop {
            if let Err(error) = codes.show().await {
                tracing::warn!(%error, "no join code can be shown on the console yet; trying again");
                tokio::time::sleep(RETRY_DELAY).await;
            }
        }
    });
}
