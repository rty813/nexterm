//! One-time and permanent node passwords, the stored verifier and the brute-force lockout
//! (design 4.2 and 4.5).
//!
//! ```text
//! one-time   exactly 6 chars from "abcdefghjkmnpqrstuvwxyz23456789" (no 0/o, 1/l/i; ~29.6 bits)
//! permanent  at least 8 chars
//! w          = PBKDF2-HMAC-SHA256(password, salt = "nexterm node pw v1" || nodeId digits, 200 000, 32 bytes)
//! ```
//! The two formats never overlap, so the controller tells them apart by length and puts the
//! kind into HELLO_PW. The node stores `w` only; it is what SPAKE2 consumes.

use std::num::NonZeroU32;
use std::time::Duration;

use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use super::id::NodeId;

pub const ONE_TIME_LEN: usize = 6;
pub const PERMANENT_MIN_LEN: usize = 8;
/// Lowercase letters and digits without the easily confused 0/o and 1/l/i.
pub const ONE_TIME_ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
pub const PBKDF2_ITERATIONS: u32 = 200_000;
pub const PBKDF2_SALT_PREFIX: &[u8] = b"nexterm node pw v1";
pub const VERIFIER_LEN: usize = 32;
/// A one-time password is replaced after this many failures in a row.
pub const ONE_TIME_ROTATE_AFTER_FAILURES: u32 = 3;

/// Password kind, also its byte in HELLO_PW.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PasswordKind {
    OneTime = 1,
    Permanent = 2,
}

impl PasswordKind {
    pub fn byte(self) -> u8 {
        self as u8
    }

    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(PasswordKind::OneTime),
            2 => Some(PasswordKind::Permanent),
            _ => None,
        }
    }

    /// Which kind the user typed: exactly 6 characters is one-time, 8 or more is permanent.
    /// Lengths count characters, not bytes.
    pub fn detect(input: &str) -> Option<Self> {
        match input.chars().count() {
            ONE_TIME_LEN => Some(PasswordKind::OneTime),
            n if n >= PERMANENT_MIN_LEN => Some(PasswordKind::Permanent),
            _ => None,
        }
    }
}

/// A fresh one-time password (uniform over the alphabet, rejection sampling).
pub fn generate_one_time() -> String {
    let rng = SystemRandom::new();
    let limit = 256 - 256 % ONE_TIME_ALPHABET.len();
    let mut out = String::with_capacity(ONE_TIME_LEN);
    while out.len() < ONE_TIME_LEN {
        let mut b = [0u8; 16];
        rng.fill(&mut b).expect("system random");
        for x in b {
            if (x as usize) < limit && out.len() < ONE_TIME_LEN {
                out.push(ONE_TIME_ALPHABET[x as usize % ONE_TIME_ALPHABET.len()] as char);
            }
        }
    }
    out
}

/// Whether a string has the one-time password format (users may type it in upper case; callers
/// normalize with `to_ascii_lowercase` first).
pub fn is_one_time_format(s: &str) -> bool {
    s.len() == ONE_TIME_LEN && s.bytes().all(|b| ONE_TIME_ALPHABET.contains(&b))
}

/// Checks a new permanent password; the error is shown to the node owner.
pub fn validate_permanent(s: &str) -> Result<(), String> {
    if s.chars().count() < PERMANENT_MIN_LEN {
        return Err(format!("永久密码至少 {PERMANENT_MIN_LEN} 个字符"));
    }
    Ok(())
}

/// The stored verifier `w` for a password on this node.
pub fn verifier(password: &str, node_id: &NodeId) -> [u8; VERIFIER_LEN] {
    verifier_with_iterations(password, node_id, PBKDF2_ITERATIONS)
}

fn verifier_with_iterations(password: &str, node_id: &NodeId, iterations: u32) -> [u8; VERIFIER_LEN] {
    let salt = [PBKDF2_SALT_PREFIX, node_id.as_str().as_bytes()].concat();
    let mut out = [0u8; VERIFIER_LEN];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(iterations).expect("iterations > 0"),
        &salt,
        password.as_bytes(),
        &mut out,
    );
    out
}

/// When the one-time password changes (node setting `one_time`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RotationPolicy {
    /// After each successful password connection (default).
    AfterEach,
    /// Every N minutes, whether or not it was used.
    Interval { minutes: u32 },
    /// Only when the owner refreshes it.
    Manual,
    /// One-time passwords are disabled (permanent password / trusted devices only).
    Off,
}

impl Default for RotationPolicy {
    fn default() -> Self {
        RotationPolicy::AfterEach
    }
}

/// The node's current one-time password and when it should change. Time is passed in
/// (seconds since any fixed epoch), so it is testable.
#[derive(Debug, Clone)]
pub struct OneTimePassword {
    pub policy: RotationPolicy,
    code: Option<String>,
    issued_at: u64,
    failures: u32,
}

impl OneTimePassword {
    pub fn new(policy: RotationPolicy, now: u64) -> Self {
        let mut otp = OneTimePassword { policy, code: None, issued_at: now, failures: 0 };
        otp.rotate(now);
        otp
    }

    /// The current code, or `None` when one-time passwords are off.
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    pub fn rotate(&mut self, now: u64) {
        self.code = (self.policy != RotationPolicy::Off).then(generate_one_time);
        self.issued_at = now;
        self.failures = 0;
    }

    pub fn set_policy(&mut self, policy: RotationPolicy, now: u64) {
        let was_off = self.code.is_none();
        self.policy = policy;
        if policy == RotationPolicy::Off {
            self.code = None;
        } else if was_off {
            self.rotate(now);
        }
    }

    /// Rotates if an interval policy has expired; returns whether the code changed.
    pub fn tick(&mut self, now: u64) -> bool {
        if let RotationPolicy::Interval { minutes } = self.policy {
            if now.saturating_sub(self.issued_at) >= u64::from(minutes.max(1)) * 60 {
                self.rotate(now);
                return true;
            }
        }
        false
    }

    /// A successful login with the one-time password; returns whether the code changed.
    pub fn on_success(&mut self, now: u64) -> bool {
        self.failures = 0;
        if self.policy == RotationPolicy::AfterEach {
            self.rotate(now);
            return true;
        }
        false
    }

    /// A failed one-time password attempt; returns whether the code changed (3 in a row).
    pub fn on_failure(&mut self, now: u64) -> bool {
        if self.code.is_none() {
            return false;
        }
        self.failures += 1;
        if self.failures >= ONE_TIME_ROTATE_AFTER_FAILURES {
            self.rotate(now);
            return true;
        }
        false
    }
}

/// Failures allowed before the first lockout.
pub const LOCKOUT_FREE_FAILURES: u32 = 5;
pub const LOCKOUT_BASE: Duration = Duration::from_secs(30);
pub const LOCKOUT_MAX: Duration = Duration::from_secs(3600);

/// Global failure counter of one password kind (not per source: an attacker can open many relay
/// clients). 5 failures lock for 30 s, each further failure doubles it up to 1 h, a success resets.
/// `now` is a monotonic time in milliseconds supplied by the caller.
#[derive(Debug, Clone, Default)]
pub struct Lockout {
    failures: u32,
    locked_until: u64,
}

impl Lockout {
    /// Remaining lock time, or `None` when an attempt is allowed now.
    pub fn check(&self, now_ms: u64) -> Option<Duration> {
        (now_ms < self.locked_until).then(|| Duration::from_millis(self.locked_until - now_ms))
    }

    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// Records a failure and returns the lock it starts (if any).
    pub fn on_failure(&mut self, now_ms: u64) -> Option<Duration> {
        self.failures = self.failures.saturating_add(1);
        let lock = lock_for(self.failures)?;
        self.locked_until = now_ms + lock.as_millis() as u64;
        Some(lock)
    }

    pub fn on_success(&mut self) {
        *self = Lockout::default();
    }
}

/// Lock duration after the `failures`-th failure in a row.
pub fn lock_for(failures: u32) -> Option<Duration> {
    if failures < LOCKOUT_FREE_FAILURES {
        return None;
    }
    let doublings = (failures - LOCKOUT_FREE_FAILURES).min(16);
    Some((LOCKOUT_BASE * (1u32 << doublings)).min(LOCKOUT_MAX))
}

/// Both kinds' lockouts; trusted-device handshakes are never subject to these.
#[derive(Debug, Clone, Default)]
pub struct Lockouts {
    pub one_time: Lockout,
    pub permanent: Lockout,
}

impl Lockouts {
    pub fn get(&mut self, kind: PasswordKind) -> &mut Lockout {
        match kind {
            PasswordKind::OneTime => &mut self.one_time,
            PasswordKind::Permanent => &mut self.permanent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_time_passwords_use_the_alphabet() {
        assert_eq!(ONE_TIME_ALPHABET.len(), 31);
        for c in b"0o1li" {
            assert!(!ONE_TIME_ALPHABET.contains(c));
        }
        let mut seen = std::collections::HashSet::new();
        for _ in 0..500 {
            let p = generate_one_time();
            assert_eq!(p.len(), 6);
            assert!(is_one_time_format(&p), "{p}");
            seen.extend(p.bytes());
        }
        assert_eq!(seen.len(), ONE_TIME_ALPHABET.len(), "every character shows up");
        assert!(!is_one_time_format("abc10x"));
        assert!(!is_one_time_format("abcdefg"));
    }

    #[test]
    fn detects_kind_by_length() {
        assert_eq!(PasswordKind::detect("ab3d5f"), Some(PasswordKind::OneTime));
        assert_eq!(PasswordKind::detect("密码密码密码"), Some(PasswordKind::OneTime));
        assert_eq!(PasswordKind::detect("12345678"), Some(PasswordKind::Permanent));
        assert_eq!(PasswordKind::detect("a much longer passphrase"), Some(PasswordKind::Permanent));
        assert_eq!(PasswordKind::detect("1234567"), None);
        assert_eq!(PasswordKind::detect("12345"), None);
        assert_eq!(PasswordKind::detect(""), None);
        assert!(validate_permanent("1234567").is_err());
        assert!(validate_permanent("12345678").is_ok());
        assert_eq!(PasswordKind::from_byte(PasswordKind::Permanent.byte()), Some(PasswordKind::Permanent));
        assert_eq!(PasswordKind::from_byte(0), None);
        assert_eq!(PasswordKind::from_byte(3), None);
    }

    #[test]
    fn verifier_is_pbkdf2_with_the_node_salt() {
        let id = NodeId::parse("1234567890").unwrap();
        // Vectors from Node: crypto.pbkdf2Sync(password, salt, iterations, 32, "sha256").
        let w = verifier_with_iterations("password", &id, 1);
        assert_eq!(hex(&w), PBKDF2_VECTOR_1);
        let full = verifier("ab3d5f", &id);
        assert_eq!(hex(&full), PBKDF2_VECTOR_FULL);
        assert_ne!(verifier("ab3d5f", &NodeId::parse("1234567891").unwrap()), full);
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    const PBKDF2_VECTOR_1: &str = "5613eab62d3cc3c7c1a3ffb885f7a9cc7502f27dc74071a4af7a12f86ee51cec";
    const PBKDF2_VECTOR_FULL: &str = "86a8f99e4e335db3dcd2134aa09f321796f13e3849507fae89084ff71c127aad";

    #[test]
    fn rotation_policies() {
        let mut otp = OneTimePassword::new(RotationPolicy::AfterEach, 0);
        let first = otp.code().unwrap().to_string();
        assert!(otp.on_success(1));
        assert_ne!(otp.code().unwrap(), first, "rotated after a success (1 in 31^6 flake)");

        let mut otp = OneTimePassword::new(RotationPolicy::Manual, 0);
        let code = otp.code().unwrap().to_string();
        assert!(!otp.on_success(1));
        assert!(!otp.tick(1_000_000));
        assert!(!otp.on_failure(2));
        assert!(!otp.on_failure(3));
        assert!(otp.on_failure(4), "third failure in a row rotates");
        assert_ne!(otp.code().unwrap(), code);
        // The counter restarted, and a success resets it.
        assert!(!otp.on_failure(5));
        assert!(!otp.on_failure(6));
        otp.on_success(7);
        assert!(!otp.on_failure(8));

        let mut otp = OneTimePassword::new(RotationPolicy::Interval { minutes: 10 }, 100);
        assert!(!otp.tick(100 + 599));
        assert!(otp.tick(100 + 600));
        assert!(!otp.tick(100 + 601));
        assert!(!otp.on_success(800));

        let mut otp = OneTimePassword::new(RotationPolicy::Off, 0);
        assert_eq!(otp.code(), None);
        assert!(!otp.on_failure(1));
        otp.set_policy(RotationPolicy::Manual, 2);
        assert!(otp.code().is_some());
        otp.set_policy(RotationPolicy::Off, 3);
        assert_eq!(otp.code(), None);

        let json = serde_json::to_string(&RotationPolicy::Interval { minutes: 5 }).unwrap();
        assert_eq!(json, r#"{"mode":"interval","minutes":5}"#);
        assert_eq!(serde_json::to_string(&RotationPolicy::AfterEach).unwrap(), r#"{"mode":"after_each"}"#);
        assert_eq!(RotationPolicy::default(), RotationPolicy::AfterEach);
    }

    #[test]
    fn lockout_schedule() {
        let secs = |s: u64| Duration::from_secs(s);
        assert_eq!(lock_for(4), None);
        assert_eq!(lock_for(5), Some(secs(30)));
        assert_eq!(lock_for(6), Some(secs(60)));
        assert_eq!(lock_for(7), Some(secs(120)));
        assert_eq!(lock_for(11), Some(secs(1920)));
        assert_eq!(lock_for(12), Some(secs(3600)));
        assert_eq!(lock_for(u32::MAX), Some(secs(3600)));

        // Fake monotonic clock in milliseconds.
        let mut now = 1_000u64;
        let mut l = Lockout::default();
        for _ in 0..4 {
            assert_eq!(l.check(now), None);
            assert_eq!(l.on_failure(now), None);
            now += 10;
        }
        assert_eq!(l.on_failure(now), Some(secs(30)));
        assert_eq!(l.check(now + 1_000), Some(secs(29)));
        now += 30_000;
        assert_eq!(l.check(now), None);
        assert_eq!(l.on_failure(now), Some(secs(60)));
        assert!(l.check(now + 59_999).is_some());
        assert_eq!(l.check(now + 60_000), None);
        l.on_success();
        assert_eq!(l.failures(), 0);
        assert_eq!(l.check(now), None);
        assert_eq!(l.on_failure(now), None);

        let mut both = Lockouts::default();
        for _ in 0..5 {
            both.get(PasswordKind::OneTime).on_failure(0);
        }
        assert!(both.get(PasswordKind::OneTime).check(1).is_some());
        assert!(both.get(PasswordKind::Permanent).check(1).is_none(), "kinds are counted separately");
    }
}
