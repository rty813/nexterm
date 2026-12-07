//! Node ID and the node's Ed25519 identity key (design 4.1).
//!
//! The node ID is 10 decimal digits, first digit 1-9, assigned by the relay and shown as
//! `123 456 7890`. It is only an address; the identity key proves ownership of it to the relay:
//!
//! ```text
//! relay -> node  {"t":"challenge","nonce":"<32 random bytes, base64url>"}
//! node  -> relay {"t":"auth","sig":"<base64url>"[,"pub":"<raw 32-byte key, base64url>"]}
//! sig = Ed25519(identity, "nexterm relay node v1" || nonce)       (nonce as raw bytes)
//! ```
//! (`relay/server.js`, `NODE_AUTH_CONTEXT`.)

use std::fmt;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Domain separation of the relay challenge signature; must equal `NODE_AUTH_CONTEXT` in relay/server.js.
pub const RELAY_AUTH_CONTEXT: &[u8] = b"nexterm relay node v1";
/// Domain separation of [`NodeId::from_public_key`].
const DERIVED_ID_CONTEXT: &[u8] = b"nexterm node id v1";
pub const PUBLIC_KEY_LEN: usize = 32;
pub const SIGNATURE_LEN: usize = 64;

/// A 10-digit node ID (first digit 1-9). Serialized as the bare digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId([u8; 10]);

impl NodeId {
    /// Accepts the digits with or without spaces (`1234567890`, `123 456 7890`).
    pub fn parse(input: &str) -> Result<Self, String> {
        let digits: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        if digits.len() != 10 || !digits.iter().all(u8::is_ascii_digit) {
            return Err("节点 ID 应为 10 位数字".into());
        }
        if digits[0] == b'0' {
            return Err("节点 ID 不能以 0 开头".into());
        }
        Ok(NodeId(digits.try_into().expect("10 digits")))
    }

    /// The bare digits, as used on the wire, in the relay URL and in key derivation.
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("ASCII digits")
    }

    /// The 3-3-4 display form, `123 456 7890`.
    pub fn display(&self) -> String {
        let s = self.as_str();
        format!("{} {} {}", &s[..3], &s[3..6], &s[6..])
    }

    /// The ID a node uses before a relay has assigned one (a node served only on the LAN):
    /// derived from its identity key, so it is stable across restarts and does not depend on
    /// who connects. The relay takes it as `?id=` when it is free, so the ID then stays.
    pub fn from_public_key(public_key: &[u8; PUBLIC_KEY_LEN]) -> NodeId {
        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        ctx.update(DERIVED_ID_CONTEXT);
        ctx.update(public_key);
        let digest = ctx.finish();
        let n = u64::from_be_bytes(digest.as_ref()[..8].try_into().expect("8 bytes")) % 9_000_000_000;
        let digits = format!("{:010}", 1_000_000_000 + n);
        NodeId(digits.into_bytes().try_into().expect("10 ASCII digits"))
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display())
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeId({})", self.as_str())
    }
}

impl std::str::FromStr for NodeId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        NodeId::parse(s)
    }
}

impl Serialize for NodeId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for NodeId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        NodeId::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// The node's Ed25519 identity. The private key never leaves the node; persist [`Identity::pkcs8`]
/// (protected with DPAPI / file permissions by the caller).
pub struct Identity {
    pair: Ed25519KeyPair,
    pkcs8: Vec<u8>,
}

/// ring's PKCS#8 v2 layout for Ed25519: prefix || seed || middle || public key.
const PKCS8_PREFIX: [u8; 16] = [0x30, 0x51, 0x02, 0x01, 0x01, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
const PKCS8_MIDDLE: [u8; 3] = [0x81, 0x21, 0x00];

impl Identity {
    pub fn generate() -> Result<Self, String> {
        let doc = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "生成身份密钥失败".to_string())?;
        Self::from_pkcs8(doc.as_ref())
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, String> {
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| "身份密钥格式无效".to_string())?;
        Ok(Identity { pair, pkcs8: pkcs8.to_vec() })
    }

    /// A deterministic identity from a 32-byte seed (test vectors, key import).
    pub fn from_seed(seed: &[u8; 32]) -> Result<Self, String> {
        let pair = Ed25519KeyPair::from_seed_unchecked(seed).map_err(|_| "身份密钥格式无效".to_string())?;
        let mut doc = Vec::with_capacity(83);
        doc.extend_from_slice(&PKCS8_PREFIX);
        doc.extend_from_slice(seed);
        doc.extend_from_slice(&PKCS8_MIDDLE);
        doc.extend_from_slice(pair.public_key().as_ref());
        Self::from_pkcs8(&doc)
    }

    /// PKCS#8 v2 document to store.
    pub fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    pub fn public_key(&self) -> [u8; PUBLIC_KEY_LEN] {
        self.pair.public_key().as_ref().try_into().expect("Ed25519 public key")
    }

    /// Raw public key, base64url without padding (the relay's `pub=`).
    pub fn public_key_b64url(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.public_key())
    }

    pub fn sign(&self, msg: &[u8]) -> [u8; SIGNATURE_LEN] {
        self.pair.sign(msg).as_ref().try_into().expect("Ed25519 signature")
    }

    /// Answer to the relay's challenge: Ed25519 over `"nexterm relay node v1" || nonce`.
    pub fn relay_signature(&self, nonce: &[u8]) -> [u8; SIGNATURE_LEN] {
        self.sign(&relay_auth_message(nonce))
    }

    /// [`Identity::relay_signature`] for a base64url nonce from the challenge frame, as base64url.
    pub fn relay_signature_b64url(&self, nonce_b64url: &str) -> Result<String, String> {
        let nonce = URL_SAFE_NO_PAD.decode(nonce_b64url.trim_end_matches('=')).map_err(|_| "中继挑战格式无效".to_string())?;
        Ok(URL_SAFE_NO_PAD.encode(self.relay_signature(&nonce)))
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity({})", self.public_key_b64url())
    }
}

/// The bytes the relay verifies: `"nexterm relay node v1" || nonce`.
pub fn relay_auth_message(nonce: &[u8]) -> Vec<u8> {
    [RELAY_AUTH_CONTEXT, nonce].concat()
}

/// Ed25519 verification against a raw 32-byte public key.
pub fn verify(public_key: &[u8; PUBLIC_KEY_LEN], msg: &[u8], sig: &[u8]) -> bool {
    UnparsedPublicKey::new(&ED25519, public_key).verify(msg, sig).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn parses_and_formats_ids() {
        let id = NodeId::parse("123 456 7890").unwrap();
        assert_eq!(id.as_str(), "1234567890");
        assert_eq!(id.to_string(), "123 456 7890");
        assert_eq!(NodeId::parse("1234567890").unwrap(), id);
        assert_eq!(NodeId::parse(" 12 34567 890 ").unwrap(), id);
        assert!(NodeId::parse("0234567890").is_err());
        assert!(NodeId::parse("123456789").is_err());
        assert!(NodeId::parse("12345678901").is_err());
        assert!(NodeId::parse("12345a7890").is_err());
        assert!(NodeId::parse("１２３４５６７８９０").is_err(), "full-width digits");
        assert!(NodeId::parse("").is_err());
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"1234567890\"");
        assert_eq!(serde_json::from_str::<NodeId>(&json).unwrap(), id);
        assert!(serde_json::from_str::<NodeId>("\"0000000000\"").is_err());
    }

    #[test]
    fn identity_round_trips_through_pkcs8() {
        let a = Identity::generate().unwrap();
        let b = Identity::from_pkcs8(a.pkcs8()).unwrap();
        assert_eq!(a.public_key(), b.public_key());
        let sig = b.sign(b"msg");
        assert!(verify(&a.public_key(), b"msg", &sig));
        assert!(!verify(&a.public_key(), b"msh", &sig));
        // Our seed-built document has ring's layout.
        assert_eq!(&a.pkcs8()[..16], &PKCS8_PREFIX);
        assert_eq!(&a.pkcs8()[48..51], &PKCS8_MIDDLE);
        let seed: [u8; 32] = a.pkcs8()[16..48].try_into().unwrap();
        assert_eq!(Identity::from_seed(&seed).unwrap().pkcs8(), a.pkcs8());
        assert!(Identity::from_pkcs8(b"junk").is_err());
    }

    /// Cross-checked with Node's `crypto.verify(null, msg, key, sig)` as relay/server.js does.
    #[test]
    fn relay_challenge_signature() {
        let id = Identity::from_seed(&[7u8; 32]).unwrap();
        let nonce: [u8; 32] = std::array::from_fn(|i| i as u8);
        assert_eq!(id.public_key_b64url(), RELAY_VECTOR_PUB);
        assert_eq!(hex(&id.relay_signature(&nonce)), RELAY_VECTOR_SIG);
        let b64 = URL_SAFE_NO_PAD.encode(nonce);
        let sig = URL_SAFE_NO_PAD.decode(id.relay_signature_b64url(&b64).unwrap()).unwrap();
        assert!(verify(&id.public_key(), &relay_auth_message(&nonce), &sig));
        assert_eq!(relay_auth_message(&[1, 2]), b"nexterm relay node v1\x01\x02");
    }

    #[test]
    fn derived_id_is_stable_and_valid() {
        let a = NodeId::from_public_key(&[7; PUBLIC_KEY_LEN]);
        let b = NodeId::from_public_key(&[7; PUBLIC_KEY_LEN]);
        assert_eq!(a, b);
        assert_ne!(a, NodeId::from_public_key(&[8; PUBLIC_KEY_LEN]));
        assert_eq!(a.as_str().len(), 10);
        assert_eq!(NodeId::parse(a.as_str()).unwrap(), a);
        assert_ne!(a.as_str().as_bytes()[0], b'0');
        // Spread over the range: 32 fixed keys mostly give different IDs.
        let ids: std::collections::HashSet<NodeId> =
            (0u8..32).map(|seed| NodeId::from_public_key(&Identity::from_seed(&[seed; 32]).unwrap().public_key())).collect();
        assert_eq!(ids.len(), 32);
    }

    const RELAY_VECTOR_PUB: &str = "6kpsY-KcUgq-9VB7Ey7F-ZVHdq6-vnuSQh7qaRRG0iw";
    const RELAY_VECTOR_SIG: &str = concat!(
        "babdec9bae73558326474884dc7c2ef34836d2e804dbb2dfdb19f9b2410fef32",
        "a2e1852f43aab6cf455a33f324bdc6922db2a7ac758b961acf8d8ca5e1c6af0a"
    );
}
