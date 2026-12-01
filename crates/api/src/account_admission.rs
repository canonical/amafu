use amafu_domain::kinds::user::{User, UserSpecification};
use amafu_domain::{ObjectReference, Resource};
use amafu_interfaces::objects::list;
use amafu_interfaces::{Consistency, Store};

use crate::store_admission::Refusal;

pub async fn protect_last_local_admin(
    store: &dyn Store,
    reference: &ObjectReference,
    replacement: Option<&UserSpecification>,
) -> Result<(), Refusal> {
    if reference.kind != User::KIND || replacement.is_some_and(UserSpecification::is_local_admin) {
        return Ok(());
    }
    let users = list::<User>(store, None, Consistency::Linearizable).await?;
    let is_local_admin = |name: &str| {
        users.iter().any(|user| user.metadata.name.as_str() == name && user.specification.is_local_admin())
    };
    if !is_local_admin(reference.name.as_str()) {
        return Ok(());
    }
    let others = users
        .iter()
        .filter(|user| user.metadata.name != reference.name && user.specification.is_local_admin())
        .count();
    if others > 0 {
        return Ok(());
    }
    Err(Refusal::InUse(format!(
        "{} is the last enabled local administrator; make another one first, so the cluster stays reachable when the identity provider is not",
        reference.name
    )))
}
