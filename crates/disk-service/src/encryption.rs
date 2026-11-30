use std::collections::BTreeMap;

use aes::Aes256;
use aes::cipher::KeyInit;
use amafu_domain::kinds::volume::{VOLUME_KEYRING_NAME, VolumeKeyring, VolumeKeyringSpecification};
use amafu_domain::{Change, ChangeError, ObjectId, ObjectName, ObjectReference};
use amafu_interfaces::objects::{ObjectStoreError, apply, get};
use amafu_interfaces::{ActionError, Consistency, Store};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use xts_mode::{Xts128, get_tweak_default};

const VOLUME_KEY_BYTES: usize = 64;
const KEY_ENCRYPTION_KEY_BYTES: usize = 32;
const BLOCK_BYTES: usize = 4096;

pub struct VolumeKey([u8; VOLUME_KEY_BYTES]);

impl std::fmt::Debug for VolumeKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("VolumeKey").finish_non_exhaustive()
    }
}

impl Drop for VolumeKey {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

impl VolumeKey {
    pub fn generate() -> Result<Self, String> {
        let mut key = [0_u8; VOLUME_KEY_BYTES];
        SystemRandom::new().fill(&mut key).map_err(|_| String::from("no randomness for a volume key"))?;
        Ok(Self(key))
    }

    #[must_use]
    pub fn hexadecimal(&self) -> String {
        hex::encode(self.0)
    }

    pub fn from_hexadecimal(text: &str) -> Result<Self, String> {
        let bytes = hex::decode(text).map_err(|error| error.to_string())?;
        let key: [u8; VOLUME_KEY_BYTES] =
            bytes.try_into().map_err(|_| String::from("a volume key has 64 bytes"))?;
        Ok(Self(key))
    }
}

pub struct KeyEncryptionKey(LessSafeKey);

impl KeyEncryptionKey {
    pub fn from_hexadecimal(text: &str) -> Result<Self, String> {
        let bytes = hex::decode(text).map_err(|error| error.to_string())?;
        let key = UnboundKey::new(&AES_256_GCM, &bytes)
            .map_err(|_| String::from("the key-encryption key is malformed"))?;
        Ok(Self(LessSafeKey::new(key)))
    }

    pub fn wrap(&self, volume: &str, key: &VolumeKey) -> Result<String, String> {
        let mut nonce = [0_u8; NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).map_err(|_| String::from("no randomness for a nonce"))?;
        let mut sealed = key.0.to_vec();
        self.0
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(volume.as_bytes()),
                &mut sealed,
            )
            .map_err(|_| String::from("the volume key could not be wrapped"))?;
        Ok(format!("{}{}", hex::encode(nonce), hex::encode(sealed)))
    }

    pub fn unwrap(&self, volume: &str, wrapped: &str) -> Result<VolumeKey, String> {
        let bytes = hex::decode(wrapped).map_err(|error| error.to_string())?;
        if bytes.len() < NONCE_LEN {
            return Err(String::from("the wrapped key is too short"));
        }
        let (nonce, sealed) = bytes.split_at(NONCE_LEN);
        let nonce =
            Nonce::try_assume_unique_for_key(nonce).map_err(|_| String::from("the nonce is malformed"))?;
        let mut sealed = sealed.to_vec();
        let opened = self
            .0
            .open_in_place(nonce, Aad::from(volume.as_bytes()), &mut sealed)
            .map_err(|_| String::from("the volume key does not open with this cluster's key"))?;
        let key: [u8; VOLUME_KEY_BYTES] =
            opened.try_into().map_err(|_| String::from("an unwrapped volume key has 64 bytes"))?;
        Ok(VolumeKey(key))
    }
}

pub struct BlockCipher(Xts128<Aes256>);

fn is_never_written(block: &[u8]) -> bool {
    block.iter().all(|byte| *byte == 0)
}

impl BlockCipher {
    #[must_use]
    pub fn new(key: &VolumeKey) -> Self {
        let (data, tweak) = key.0.split_at(VOLUME_KEY_BYTES / 2);
        Self(Xts128::new(Aes256::new(data.into()), Aes256::new(tweak.into())))
    }

    pub fn encrypt(&self, data: &mut [u8], offset: u64) {
        let first = u128::from(offset / BLOCK_BYTES as u64);
        for (index, block) in (first..).zip(data.chunks_mut(BLOCK_BYTES)) {
            self.0.encrypt_sector(block, get_tweak_default(index));
        }
    }

    pub fn decrypt(&self, data: &mut [u8], offset: u64) {
        let first = u128::from(offset / BLOCK_BYTES as u64);
        for (index, block) in (first..).zip(data.chunks_mut(BLOCK_BYTES)) {
            if !is_never_written(block) {
                self.0.decrypt_sector(block, get_tweak_default(index));
            }
        }
    }
}

fn keyring_reference() -> Result<ObjectReference, ActionError> {
    let name = ObjectName::new(VOLUME_KEYRING_NAME).map_err(ActionError::fatal)?;
    Ok(ObjectReference::of::<VolumeKeyring>(None, name))
}

pub async fn key_encryption_key(store: &dyn Store) -> Result<KeyEncryptionKey, ActionError> {
    let keyring = get::<VolumeKeyring>(store, &keyring_reference()?, Consistency::Linearizable)
        .await?
        .ok_or_else(|| ActionError::retryable("the cluster has no volume keyring yet"))?;
    KeyEncryptionKey::from_hexadecimal(&keyring.specification.key_encryption_key_hexadecimal)
        .map_err(ActionError::fatal)
}

pub async fn ensure_keyring(store: &dyn Store) -> Result<KeyEncryptionKey, ActionError> {
    let reference = keyring_reference()?;
    if get::<VolumeKeyring>(store, &reference, Consistency::Linearizable).await?.is_none() {
        let mut key = [0_u8; KEY_ENCRYPTION_KEY_BYTES];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| ActionError::retryable("no randomness for a cluster key"))?;
        let change = Change::Create {
            id: ObjectId::from_uuid(uuid::Uuid::new_v4()),
            name: reference.name.clone(),
            project: None,
            labels: BTreeMap::new(),
            specification: VolumeKeyringSpecification { key_encryption_key_hexadecimal: hex::encode(key) },
        };
        key.fill(0);
        match apply::<VolumeKeyring>(store, &reference, change).await {
            Ok(_) => tracing::info!("created the key that wraps every volume key"),
            Err(ObjectStoreError::Change(ChangeError::AlreadyExists)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    key_encryption_key(store).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_encryption_key() -> KeyEncryptionKey {
        KeyEncryptionKey::from_hexadecimal(&"42".repeat(32)).unwrap()
    }

    #[test]
    fn a_wrapped_key_opens_only_for_its_own_volume() {
        let key = VolumeKey::generate().unwrap();
        let wrapped = key_encryption_key().wrap("volume-a", &key).unwrap();
        assert_eq!(key_encryption_key().unwrap("volume-a", &wrapped).unwrap().0, key.0);
        assert!(key_encryption_key().unwrap("volume-b", &wrapped).is_err());
        let other = KeyEncryptionKey::from_hexadecimal(&"43".repeat(32)).unwrap();
        assert!(other.unwrap("volume-a", &wrapped).is_err());
    }

    #[test]
    fn blocks_round_trip_differ_by_position_and_unwritten_blocks_read_as_zeros() {
        let cipher = BlockCipher::new(&VolumeKey::generate().unwrap());
        let plain = vec![7_u8; 2 * BLOCK_BYTES];
        let mut sealed = plain.clone();
        cipher.encrypt(&mut sealed, 8192);
        assert_ne!(sealed, plain);
        assert_ne!(sealed[..BLOCK_BYTES], sealed[BLOCK_BYTES..]);
        cipher.decrypt(&mut sealed, 8192);
        assert_eq!(sealed, plain);
        let mut unwritten = vec![0_u8; BLOCK_BYTES];
        cipher.decrypt(&mut unwritten, 0);
        assert_eq!(unwritten, vec![0_u8; BLOCK_BYTES]);
    }

    #[test]
    fn a_volume_key_never_shows_in_debug_output() {
        let key = VolumeKey::from_hexadecimal(&"ab".repeat(64)).unwrap();
        assert!(!format!("{key:?}").contains("ab"));
    }
}
