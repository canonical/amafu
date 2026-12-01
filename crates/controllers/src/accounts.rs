use std::sync::Arc;

use amafu_domain::kinds::account_settings::{AccountSettings, AccountSetup, OidcClientSecret};
use amafu_domain::kinds::user::{User, UserPassword};
use amafu_domain::{Change, Object, ObjectReference, Resource};
use amafu_interfaces::objects::{apply, get, list, remove};
use amafu_interfaces::{ActionError, Consistency, Store};
use amafu_reconciler::{Controller, KeyMapping, WatchedKind};

use crate::retirement::{RetirementAction, RetirementObservation, plan_retirement};

pub struct AccountsController {
    store: Arc<dyn Store>,
}

impl AccountsController {
    #[must_use]
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self { store }
    }

    async fn references<R: Resource>(&self) -> Result<Vec<ObjectReference>, ActionError> {
        Ok(list::<R>(self.store.as_ref(), None, Consistency::Linearizable)
            .await?
            .iter()
            .map(Object::reference)
            .collect())
    }

    async fn is_deleting<R: Resource>(&self, key: &ObjectReference) -> Result<bool, ActionError> {
        Ok(get::<R>(self.store.as_ref(), key, Consistency::Linearizable)
            .await?
            .is_some_and(|object| object.metadata.is_deleting))
    }

    async fn forget_password(&self, user: &ObjectReference) -> Result<(), ActionError> {
        let store = self.store.as_ref();
        let password = ObjectReference::of::<UserPassword>(None, user.name.clone());
        match get::<UserPassword>(store, &password, Consistency::Linearizable).await? {
            None => Ok(()),
            Some(found) => {
                if !found.metadata.is_deleting {
                    apply::<UserPassword>(store, &password, Change::Delete).await?;
                }
                Ok(remove::<UserPassword>(store, &password).await?)
            }
        }
    }
}

impl Controller for AccountsController {
    type Key = ObjectReference;
    type Observation = RetirementObservation;
    type Action = RetirementAction;

    const NAME: &'static str = "accounts";
    const WATCHES: &'static [WatchedKind<ObjectReference>] = &[
        WatchedKind { kind: "User", mapping: KeyMapping::ObjectKey(|reference| Some(reference.clone())) },
        WatchedKind {
            kind: "UserPassword",
            mapping: KeyMapping::ObjectKey(|reference| Some(reference.clone())),
        },
        WatchedKind {
            kind: "AccountSettings",
            mapping: KeyMapping::ObjectKey(|reference| Some(reference.clone())),
        },
        WatchedKind {
            kind: "OidcClientSecret",
            mapping: KeyMapping::ObjectKey(|reference| Some(reference.clone())),
        },
        WatchedKind {
            kind: "AccountSetup",
            mapping: KeyMapping::ObjectKey(|reference| Some(reference.clone())),
        },
    ];

    async fn discover_keys(&self) -> Result<Vec<ObjectReference>, ActionError> {
        let mut keys = self.references::<User>().await?;
        keys.extend(self.references::<UserPassword>().await?);
        keys.extend(self.references::<AccountSettings>().await?);
        keys.extend(self.references::<OidcClientSecret>().await?);
        keys.extend(self.references::<AccountSetup>().await?);
        Ok(keys)
    }

    async fn observe(&self, key: &ObjectReference) -> Result<RetirementObservation, ActionError> {
        let is_deleting = match key.kind.as_str() {
            kind if kind == User::KIND => self.is_deleting::<User>(key).await?,
            kind if kind == UserPassword::KIND => self.is_deleting::<UserPassword>(key).await?,
            kind if kind == AccountSettings::KIND => self.is_deleting::<AccountSettings>(key).await?,
            kind if kind == OidcClientSecret::KIND => self.is_deleting::<OidcClientSecret>(key).await?,
            kind if kind == AccountSetup::KIND => self.is_deleting::<AccountSetup>(key).await?,
            _ => false,
        };
        Ok(RetirementObservation { is_deleting, is_in_use: false })
    }

    fn plan(&self, observation: &RetirementObservation) -> Vec<RetirementAction> {
        plan_retirement(observation)
    }

    async fn apply(&self, key: &ObjectReference, action: RetirementAction) -> Result<(), ActionError> {
        let RetirementAction::Remove = action;
        let store = self.store.as_ref();
        match key.kind.as_str() {
            kind if kind == User::KIND => {
                self.forget_password(key).await?;
                Ok(remove::<User>(store, key).await?)
            }
            kind if kind == UserPassword::KIND => Ok(remove::<UserPassword>(store, key).await?),
            kind if kind == AccountSettings::KIND => Ok(remove::<AccountSettings>(store, key).await?),
            kind if kind == OidcClientSecret::KIND => Ok(remove::<OidcClientSecret>(store, key).await?),
            _ => Ok(remove::<AccountSetup>(store, key).await?),
        }
    }
}
