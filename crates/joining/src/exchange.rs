use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use spake2::{Ed25519Group, Identity, Password, Spake2};

use crate::code::JoinCode;

const NODE_IDENTITY: &[u8] = b"amafu-node";
const CLUSTER_IDENTITY: &[u8] = b"amafu-cluster";
const SEALING_LABEL: &[u8] = b"amafu-join/1:seal";
const SEALING_DATA: &[u8] = b"amafu-join/1";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JoinError {
    #[error("the exchange message is malformed")]
    Malformed,
    #[error("the other side does not know the join code")]
    WrongCode,
    #[error("the sealed message cannot be opened")]
    Unsealable,
    #[error("no randomness is available")]
    Randomness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Node,
    Cluster,
}

impl Side {
    fn label(self) -> &'static [u8] {
        match self {
            Self::Node => b"amafu-join/1:node",
            Self::Cluster => b"amafu-join/1:cluster",
        }
    }
}

pub struct SharedKey {
    confirming: hmac::Key,
    sealing: LessSafeKey,
}

impl SharedKey {
    fn derive(secret: &[u8]) -> Result<Self, JoinError> {
        let master = hmac::Key::new(hmac::HMAC_SHA256, secret);
        let confirming_bytes = hmac::sign(&master, b"amafu-join/1:confirm");
        let sealing_bytes = hmac::sign(&master, SEALING_LABEL);
        let unbound =
            UnboundKey::new(&AES_256_GCM, sealing_bytes.as_ref()).map_err(|_| JoinError::Malformed)?;
        Ok(Self {
            confirming: hmac::Key::new(hmac::HMAC_SHA256, confirming_bytes.as_ref()),
            sealing: LessSafeKey::new(unbound),
        })
    }

    #[must_use]
    pub fn confirmation(&self, side: Side) -> String {
        STANDARD.encode(hmac::sign(&self.confirming, side.label()))
    }

    pub fn check_confirmation(&self, side: Side, confirmation: &str) -> Result<(), JoinError> {
        let tag = STANDARD.decode(confirmation).map_err(|_| JoinError::WrongCode)?;
        hmac::verify(&self.confirming, side.label(), &tag).map_err(|_| JoinError::WrongCode)
    }

    pub fn seal(&self, plaintext: &[u8]) -> Result<String, JoinError> {
        let mut nonce = [0_u8; NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).map_err(|_| JoinError::Randomness)?;
        let mut sealed = plaintext.to_vec();
        self.sealing
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(SEALING_DATA),
                &mut sealed,
            )
            .map_err(|_| JoinError::Unsealable)?;
        Ok(STANDARD.encode([nonce.as_slice(), &sealed].concat()))
    }

    pub fn open(&self, sealed: &str) -> Result<Vec<u8>, JoinError> {
        let bytes = STANDARD.decode(sealed).map_err(|_| JoinError::Unsealable)?;
        if bytes.len() <= NONCE_LEN {
            return Err(JoinError::Unsealable);
        }
        let (nonce, ciphertext) = bytes.split_at(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| JoinError::Unsealable)?;
        let mut opened = ciphertext.to_vec();
        let plaintext = self
            .sealing
            .open_in_place(nonce, Aad::from(SEALING_DATA), &mut opened)
            .map_err(|_| JoinError::Unsealable)?;
        Ok(plaintext.to_vec())
    }
}

pub struct NodeExchange {
    state: Spake2<Ed25519Group>,
}

impl NodeExchange {
    #[must_use]
    pub fn start(code: &JoinCode) -> (Self, String) {
        let (state, message) = Spake2::<Ed25519Group>::start_a(
            &Password::new(code.password()),
            &Identity::new(NODE_IDENTITY),
            &Identity::new(CLUSTER_IDENTITY),
        );
        (Self { state }, STANDARD.encode(message))
    }

    pub fn finish(self, cluster_message: &str) -> Result<SharedKey, JoinError> {
        let message = STANDARD.decode(cluster_message).map_err(|_| JoinError::Malformed)?;
        let secret = self.state.finish(&message).map_err(|_| JoinError::Malformed)?;
        SharedKey::derive(&secret)
    }
}

pub fn cluster_exchange(password: &[u8], node_message: &str) -> Result<(String, SharedKey), JoinError> {
    let message = STANDARD.decode(node_message).map_err(|_| JoinError::Malformed)?;
    let (state, reply) = Spake2::<Ed25519Group>::start_b(
        &Password::new(password),
        &Identity::new(NODE_IDENTITY),
        &Identity::new(CLUSTER_IDENTITY),
    );
    let secret = state.finish(&message).map_err(|_| JoinError::Malformed)?;
    Ok((STANDARD.encode(reply), SharedKey::derive(&secret)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_agree_only_when_they_share_the_code() {
        let code: JoinCode = "R7QK-M2TX-D9HF".parse().unwrap();
        let (node, request) = NodeExchange::start(&code);
        let (reply, cluster_key) = cluster_exchange(&code.password(), &request).unwrap();
        let node_key = node.finish(&reply).unwrap();
        assert!(node_key.check_confirmation(Side::Cluster, &cluster_key.confirmation(Side::Cluster)).is_ok());
        assert!(cluster_key.check_confirmation(Side::Node, &node_key.confirmation(Side::Node)).is_ok());
        assert!(node_key.check_confirmation(Side::Node, &cluster_key.confirmation(Side::Cluster)).is_err());
        let sealed = cluster_key.seal(b"node configuration").unwrap();
        assert_eq!(node_key.open(&sealed).unwrap(), b"node configuration");

        let wrong: JoinCode = "R7QK-M2TX-D9HG".parse().unwrap();
        let (guesser, guess) = NodeExchange::start(&wrong);
        let (reply, cluster_key) = cluster_exchange(&code.password(), &guess).unwrap();
        let guessed_key = guesser.finish(&reply).unwrap();
        assert_eq!(
            guessed_key.check_confirmation(Side::Cluster, &cluster_key.confirmation(Side::Cluster)),
            Err(JoinError::WrongCode)
        );
        assert_eq!(guessed_key.open(&cluster_key.seal(b"secret").unwrap()), Err(JoinError::Unsealable));
    }
}
