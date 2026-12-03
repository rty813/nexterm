//! Trusted devices of a node (design 4.3). After a password login the controller may ask to be
//! trusted; the node issues `{deviceId 16B, deviceKey 32B}` and both keep it, so later connections
//! use the device handshake instead of a password.
//!
//! Only (de)serialization lives here; the caller protects the stored JSON (DPAPI / 0600).
//! Byte fields are base64url without padding in JSON.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::password::PasswordKind;
use crate::remote_crypto::random;

pub const DEVICE_ID_LEN: usize = 16;
pub const DEVICE_KEY_LEN: usize = 32;

pub type DeviceId = [u8; DEVICE_ID_LEN];
pub type DeviceKey = [u8; DEVICE_KEY_LEN];

mod b64 {
    use super::*;

    pub fn serialize<S: Serializer, const N: usize>(v: &[u8; N], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&URL_SAFE_NO_PAD.encode(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>, const N: usize>(d: D) -> Result<[u8; N], D::Error> {
        let s = String::deserialize(d)?;
        let bytes = URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).map_err(serde::de::Error::custom)?;
        bytes.try_into().map_err(|_| serde::de::Error::custom("wrong length"))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedDevice {
    #[serde(with = "b64")]
    pub device_id: DeviceId,
    #[serde(with = "b64")]
    pub key: DeviceKey,
    pub name: String,
    #[serde(default)]
    pub os: String,
    /// Unix milliseconds.
    pub created_at: u64,
    /// Unix milliseconds of the last successful handshake.
    pub last_seen: u64,
    /// Which password the device logged in with when it was trusted.
    pub auth_kind: PasswordKind,
    /// Per-device permissions (design 9.1), not interpreted yet.
    #[serde(default)]
    pub policy: serde_json::Value,
}

/// Lower-case hex of a device ID (logs, audit, UI keys).
pub fn device_id_hex(id: &DeviceId) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TrustedDevices {
    pub devices: Vec<TrustedDevice>,
}

impl TrustedDevices {
    /// Issues a new device with fresh random ID and key; returns a copy to send to the controller.
    pub fn add(&mut self, name: &str, os: &str, auth_kind: PasswordKind, now_ms: u64) -> TrustedDevice {
        let mut device_id: DeviceId = random();
        while self.get(&device_id).is_some() {
            device_id = random();
        }
        let device = TrustedDevice {
            device_id,
            key: random(),
            name: name.to_string(),
            os: os.to_string(),
            created_at: now_ms,
            last_seen: now_ms,
            auth_kind,
            policy: serde_json::Value::Null,
        };
        self.devices.push(device.clone());
        device
    }

    pub fn get(&self, id: &DeviceId) -> Option<&TrustedDevice> {
        self.devices.iter().find(|d| &d.device_id == id)
    }

    /// The key of a device, for the HELLO_DEV handshake.
    pub fn key_of(&self, id: &DeviceId) -> Option<DeviceKey> {
        self.get(id).map(|d| d.key)
    }

    /// Drops every device's own policy, so all devices follow `[default_policy]` (the upgrade to
    /// "all permissions"). Returns whether anything changed.
    pub fn reset_policies(&mut self) -> bool {
        let mut changed = false;
        for d in &mut self.devices {
            if !d.policy.is_null() {
                d.policy = serde_json::Value::Null;
                changed = true;
            }
        }
        changed
    }

    /// Removes a device; returns whether it existed (the caller then disconnects it).
    pub fn revoke(&mut self, id: &DeviceId) -> bool {
        let before = self.devices.len();
        self.devices.retain(|d| &d.device_id != id);
        self.devices.len() != before
    }

    pub fn revoke_all(&mut self) -> usize {
        std::mem::take(&mut self.devices).len()
    }

    /// Updates `last_seen` after a successful handshake.
    pub fn touch(&mut self, id: &DeviceId, now_ms: u64) -> bool {
        match self.devices.iter_mut().find(|d| &d.device_id == id) {
            Some(d) => {
                d.last_seen = now_ms;
                true
            }
            None => false,
        }
    }

    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(self).expect("serialize trusted devices")
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|e| format!("信任设备列表格式无效：{e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_policies_drops_every_device_policy() {
        let mut t = TrustedDevices::default();
        let a = t.add("a", "w", PasswordKind::OneTime, 1);
        let b = t.add("b", "w", PasswordKind::OneTime, 1);
        let old = super::super::policy::Policy::legacy_default();
        let custom = super::super::policy::Policy { max_streams: 3, ..old.clone() };
        t.devices[0].policy = serde_json::to_value(&old).unwrap();
        t.devices[1].policy = serde_json::to_value(&custom).unwrap();
        assert!(t.reset_policies());
        assert!(t.get(&a.device_id).unwrap().policy.is_null());
        assert!(t.get(&b.device_id).unwrap().policy.is_null());
        assert!(!t.reset_policies(), "nothing left to change");
    }

    #[test]
    fn add_lookup_touch_revoke() {
        let mut t = TrustedDevices::default();
        let a = t.add("laptop", "Windows 11", PasswordKind::OneTime, 100);
        let b = t.add("desk", "Windows 10", PasswordKind::Permanent, 200);
        assert_ne!(a.device_id, b.device_id);
        assert_ne!(a.key, b.key);
        assert_eq!(t.key_of(&a.device_id), Some(a.key));
        assert!(t.touch(&a.device_id, 500));
        assert_eq!(t.get(&a.device_id).unwrap().last_seen, 500);
        assert!(!t.touch(&[0; 16], 500));
        assert!(t.revoke(&a.device_id));
        assert!(!t.revoke(&a.device_id));
        assert_eq!(t.key_of(&a.device_id), None);
        assert_eq!(t.get(&b.device_id).unwrap().name, "desk");
        assert_eq!(t.revoke_all(), 1);
        assert!(t.devices.is_empty());
        assert_eq!(device_id_hex(&[0xab; 16]), "ab".repeat(16));
    }

    #[test]
    fn json_round_trip() {
        let mut t = TrustedDevices::default();
        let d = t.add("phone", "", PasswordKind::Permanent, 1);
        t.devices[0].policy = serde_json::json!({ "adb": true });
        let bytes = t.to_json();
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(text.contains(&URL_SAFE_NO_PAD.encode(d.device_id)));
        assert!(text.contains("\"authKind\": \"permanent\""));
        assert!(text.contains("\"lastSeen\""));
        assert_eq!(TrustedDevices::from_json(&bytes).unwrap(), t);
        // Missing optional fields default.
        let minimal = format!(
            r#"{{"devices":[{{"deviceId":"{}","key":"{}","name":"x","createdAt":1,"lastSeen":2,"authKind":"oneTime"}}]}}"#,
            URL_SAFE_NO_PAD.encode([1u8; 16]),
            URL_SAFE_NO_PAD.encode([2u8; 32])
        );
        let parsed = TrustedDevices::from_json(minimal.as_bytes()).unwrap();
        assert_eq!(parsed.devices[0].policy, serde_json::Value::Null);
        assert_eq!(parsed.devices[0].os, "");
        assert!(TrustedDevices::from_json(br#"{"devices":[{"deviceId":"AQ","key":"","name":"x","createdAt":1,"lastSeen":2,"authKind":"oneTime"}]}"#).is_err());
        assert!(TrustedDevices::from_json(b"nope").is_err());
    }
}
