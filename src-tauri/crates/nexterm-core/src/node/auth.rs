//! Controller ↔ node handshakes (design 4.4), as pure state machines over byte frames: the
//! caller moves the frames over the relay and keeps the timers, lockouts and audit log.
//! Both handshakes end in a [`Session`] (the `[DATA][seq u64][AES-256-GCM]` framing of remote access).
//!
//! ## Frames
//!
//! ```text
//! Password (SPAKE2 over the Ed25519 group, crate `spake2`):
//!   C → N  HELLO_PW   [0x10][kind u8: 1 one-time | 2 permanent][nc 16][pA 32]
//!   N → C  PW_REPLY   [0x11][nh 16][pB 32][confN 32][identityPub 32][sig 64]
//!   C → N  PW_DONE    [0x12][confC 32]
//!
//!   w      = password::verifier(password, nodeId)      (PBKDF2, the SPAKE2 password on both sides)
//!   idA    = "nexterm controller", idB = "nexterm node " || nodeId (10 ASCII digits)
//!   pA, pB = SPAKE2 messages without the crate's leading side byte ('A' / 'B')
//!   K      = SPAKE2 shared key (32 bytes)
//!   T      = nodeId || HELLO_PW frame || [0x11] || nh || pB || identityPub
//!   confN  = HMAC-SHA256(HKDF(K, salt "", info "nexterm node confirm N"), T)
//!   confC  = HMAC-SHA256(HKDF(K, salt "", info "nexterm node confirm C"), T)
//!   sig    = Ed25519(identity, "nexterm node v1" || T)
//!   keys   = HKDF-SHA256(K, salt = nc || nh, info = "nexterm node c2h" | "nexterm node h2c")
//!
//! Trusted device:
//!   C → N  HELLO_DEV  [0x20][deviceId 16][nc 16][eph_c 32]
//!   N → C  DEV_ACCEPT [0x21][nh 16][eph_n 32][sig 64]
//!   sig    = Ed25519(identity, "nexterm node v1" || deviceId || nc || nh || eph_c || eph_n)
//!   keys   = HKDF-SHA256(deviceKey || X25519(eph_c, eph_n), salt = nc || nh, info as above)
//!
//! Refusal (either handshake, node → controller, then the node kicks the client):
//!   N → C  AUTH_REJECT [0x2F][reason u8][retry after, seconds u32 BE]
//!
//! Waiting for the owner ("新连接需要确认", after the handshake, before the session starts):
//!   N → C  AUTH_PENDING [0x2E][seconds left u32 BE], repeated every few seconds while waiting;
//!   then the session starts (HELLO), or AUTH_REJECT Declined / ConfirmTimeout.
//! ```
//!
//! The two signed messages cannot be confused: the password transcript is 141 bytes, the device
//! one 112. A wrong password is detected by the controller at confN and by the node at confC; the
//! node must also count a password handshake that never sends PW_DONE as a failure. The device
//! handshake has no key confirmation from the controller: the node treats the device as
//! connected (and calls `TrustedDevices::touch`) only once its first DATA frame opens.

use curve25519_dalek::montgomery::MontgomeryPoint;
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use spake2::{Ed25519Group, Identity as SpakeIdentity, Password as SpakePassword, Spake2};

use super::devices::{DeviceId, DeviceKey, DEVICE_ID_LEN};
use super::id::{verify, Identity, NodeId, PUBLIC_KEY_LEN, SIGNATURE_LEN};
use super::password::{verifier, PasswordKind, VERIFIER_LEN};
use crate::remote_crypto::Session;

pub const HELLO_PW: u8 = 0x10;
pub const PW_REPLY: u8 = 0x11;
pub const PW_DONE: u8 = 0x12;
pub const HELLO_DEV: u8 = 0x20;
pub const DEV_ACCEPT: u8 = 0x21;
pub const AUTH_REJECT: u8 = 0x2F;
pub const AUTH_PENDING: u8 = 0x2E;

pub const NONCE_LEN: usize = 16;
const POINT_LEN: usize = 32;
const CONF_LEN: usize = 32;

pub const HELLO_PW_LEN: usize = 1 + 1 + NONCE_LEN + POINT_LEN;
pub const PW_REPLY_LEN: usize = 1 + NONCE_LEN + POINT_LEN + CONF_LEN + PUBLIC_KEY_LEN + SIGNATURE_LEN;
pub const PW_DONE_LEN: usize = 1 + CONF_LEN;
pub const HELLO_DEV_LEN: usize = 1 + DEVICE_ID_LEN + NONCE_LEN + POINT_LEN;
pub const DEV_ACCEPT_LEN: usize = 1 + NONCE_LEN + POINT_LEN + SIGNATURE_LEN;
pub const AUTH_REJECT_LEN: usize = 1 + 1 + 4;
pub const AUTH_PENDING_LEN: usize = 1 + 4;

const SIG_CONTEXT: &[u8] = b"nexterm node v1";
const SPAKE_ID_A: &[u8] = b"nexterm controller";
const SPAKE_ID_B_PREFIX: &[u8] = b"nexterm node ";
const INFO_C2H: &str = "nexterm node c2h";
const INFO_H2C: &str = "nexterm node h2c";
const INFO_CONFIRM_N: &str = "nexterm node confirm N";
const INFO_CONFIRM_C: &str = "nexterm node confirm C";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// Wrong type byte or length.
    Malformed,
    /// Key confirmation failed: the password (or `w`) differs between the two ends.
    BadPassword,
    /// The node's signature does not verify.
    BadSignature,
    /// The node proved a different identity than the pinned one.
    IdentityChanged { got: [u8; PUBLIC_KEY_LEN] },
    /// The node does not know this device (revoked or never trusted).
    UnknownDevice,
    /// A degenerate (low-order) X25519 point.
    BadKey,
    /// The node refused the handshake.
    Rejected { reason: RejectReason, retry_after_secs: u32 },
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::Malformed => f.write_str("握手消息格式无效"),
            AuthError::BadPassword => f.write_str("密码错误"),
            AuthError::BadSignature => f.write_str("节点身份签名无效"),
            AuthError::IdentityChanged { .. } => f.write_str("节点身份已改变，可能不是原来的节点"),
            AuthError::UnknownDevice => f.write_str("节点不信任此设备，请用密码重新连接"),
            AuthError::BadKey => f.write_str("握手密钥无效"),
            AuthError::Rejected { reason, retry_after_secs } => match reason {
                RejectReason::Locked => write!(f, "密码尝试次数过多，请 {retry_after_secs} 秒后再试"),
                other => f.write_str(other.message()),
            },
        }
    }
}

impl std::error::Error for AuthError {}

/// Why the node refused (AUTH_REJECT reason byte).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    BadPassword = 1,
    Locked = 2,
    UnknownDevice = 3,
    /// That password kind is disabled (one-time off, or no permanent password set).
    KindDisabled = 4,
    Malformed = 5,
    /// The node owner declined the connection (design 4.4 "confirm on node").
    Declined = 6,
    /// Nobody confirmed the connection in time.
    ConfirmTimeout = 7,
    Other = 255,
}

impl RejectReason {
    pub fn from_byte(b: u8) -> Self {
        match b {
            1 => RejectReason::BadPassword,
            2 => RejectReason::Locked,
            3 => RejectReason::UnknownDevice,
            4 => RejectReason::KindDisabled,
            5 => RejectReason::Malformed,
            6 => RejectReason::Declined,
            7 => RejectReason::ConfirmTimeout,
            _ => RejectReason::Other,
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            RejectReason::BadPassword => "密码错误",
            RejectReason::Locked => "密码尝试次数过多，请稍后再试",
            RejectReason::UnknownDevice => "节点不信任此设备，请用密码重新连接",
            RejectReason::KindDisabled => "节点未启用这种密码",
            RejectReason::Malformed => "握手消息格式无效",
            RejectReason::Declined => "对方拒绝了连接请求",
            RejectReason::ConfirmTimeout => "对方未在 30 秒内确认",
            RejectReason::Other => "节点拒绝了连接",
        }
    }
}

pub fn reject_frame(reason: RejectReason, retry_after_secs: u32) -> Vec<u8> {
    let mut f = vec![AUTH_REJECT, reason as u8];
    f.extend_from_slice(&retry_after_secs.to_be_bytes());
    f
}

/// "Still waiting for the owner", with the seconds left.
pub fn pending_frame(secs_left: u32) -> Vec<u8> {
    let mut f = vec![AUTH_PENDING];
    f.extend_from_slice(&secs_left.to_be_bytes());
    f
}

/// The seconds left when the frame is an AUTH_PENDING.
pub fn parse_pending(frame: &[u8]) -> Option<u32> {
    if frame.len() != AUTH_PENDING_LEN || frame[0] != AUTH_PENDING {
        return None;
    }
    Some(u32::from_be_bytes(frame[1..5].try_into().ok()?))
}

/// `Some(AuthError::Rejected)` when the frame is an AUTH_REJECT.
pub fn parse_reject(frame: &[u8]) -> Option<AuthError> {
    if frame.len() != AUTH_REJECT_LEN || frame[0] != AUTH_REJECT {
        return None;
    }
    Some(AuthError::Rejected {
        reason: RejectReason::from_byte(frame[1]),
        retry_after_secs: u32::from_be_bytes(frame[2..6].try_into().ok()?),
    })
}

/// Randomness for the handshakes; [`SystemRng`] in production, fixed bytes in test vectors.
pub trait AuthRng {
    fn fill(&mut self, out: &mut [u8]);
}

pub struct SystemRng;

impl AuthRng for SystemRng {
    fn fill(&mut self, out: &mut [u8]) {
        SystemRandom::new().fill(out).expect("system random");
    }
}

/// Bridges [`AuthRng`] to the `rand_core` traits `spake2` wants.
struct RandCore<'a>(&'a mut dyn AuthRng);

impl rand_core::RngCore for RandCore<'_> {
    fn next_u32(&mut self) -> u32 {
        rand_core::impls::next_u32_via_fill(self)
    }
    fn next_u64(&mut self) -> u64 {
        rand_core::impls::next_u64_via_fill(self)
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        self.0.fill(dest)
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.0.fill(dest);
        Ok(())
    }
}

impl rand_core::CryptoRng for RandCore<'_> {}

fn take<const N: usize>(rng: &mut dyn AuthRng) -> [u8; N] {
    let mut out = [0u8; N];
    rng.fill(&mut out);
    out
}

struct Len(usize);

impl KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

fn hkdf32(ikm: &[u8], salt: &[u8], info: &str) -> [u8; 32] {
    let info = [info.as_bytes()];
    let mut out = [0u8; 32];
    Salt::new(HKDF_SHA256, salt).extract(ikm).expand(&info, Len(32)).expect("HKDF").fill(&mut out).expect("HKDF");
    out
}

fn session_keys(ikm: &[u8], nc: &[u8], nh: &[u8]) -> ([u8; 32], [u8; 32]) {
    let salt = [nc, nh].concat();
    (hkdf32(ikm, &salt, INFO_C2H), hkdf32(ikm, &salt, INFO_H2C))
}

fn confirm_key(k: &[u8], info: &str) -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, &hkdf32(k, &[], info))
}

fn arr<const N: usize>(s: &[u8]) -> [u8; N] {
    s.try_into().expect("slice length checked")
}

fn spake_id_b(node_id: &NodeId) -> Vec<u8> {
    [SPAKE_ID_B_PREFIX, node_id.as_str().as_bytes()].concat()
}

fn pw_transcript(node_id: &NodeId, hello: &[u8], nh: &[u8], pb: &[u8], identity_pub: &[u8]) -> Vec<u8> {
    [node_id.as_str().as_bytes(), hello, &[PW_REPLY], nh, pb, identity_pub].concat()
}

fn signed(msg: &[u8]) -> Vec<u8> {
    [SIG_CONTEXT, msg].concat()
}

// ---------------------------------------------------------------------------------------------
// Password handshake

/// What the controller learns from a successful password handshake.
pub struct PwOutcome {
    /// PW_DONE, to send to the node.
    pub done: Vec<u8>,
    pub session: Session,
    /// The node's identity key, proven by the signature; pin it for later connections.
    pub identity_pub: [u8; PUBLIC_KEY_LEN],
}

/// Controller side of the password handshake.
pub struct PwController {
    spake: Spake2<Ed25519Group>,
    node_id: NodeId,
    hello: Vec<u8>,
    pinned: Option<[u8; PUBLIC_KEY_LEN]>,
}

impl PwController {
    /// Starts with the password the user typed; returns HELLO_PW. `pinned` is the identity key
    /// saved from an earlier connection, if any. Fails when the input is neither format.
    pub fn start(
        password: &str,
        node_id: &NodeId,
        pinned: Option<[u8; PUBLIC_KEY_LEN]>,
        rng: &mut dyn AuthRng,
    ) -> Result<(Self, Vec<u8>), String> {
        let kind = PasswordKind::detect(password).ok_or("一次性密码为 6 位，永久密码至少 8 位")?;
        let password = match kind {
            PasswordKind::OneTime => password.to_ascii_lowercase(),
            PasswordKind::Permanent => password.to_string(),
        };
        Ok(Self::start_with_verifier(kind, &verifier(&password, node_id), node_id, pinned, rng))
    }

    /// [`PwController::start`] with `w` already derived (tests, cached verifiers).
    pub fn start_with_verifier(
        kind: PasswordKind,
        w: &[u8; VERIFIER_LEN],
        node_id: &NodeId,
        pinned: Option<[u8; PUBLIC_KEY_LEN]>,
        rng: &mut dyn AuthRng,
    ) -> (Self, Vec<u8>) {
        let nc: [u8; NONCE_LEN] = take(rng);
        let (spake, msg) = Spake2::<Ed25519Group>::start_a_with_rng(
            &SpakePassword::new(w),
            &SpakeIdentity::new(SPAKE_ID_A),
            &SpakeIdentity::new(&spake_id_b(node_id)),
            RandCore(rng),
        );
        let mut hello = Vec::with_capacity(HELLO_PW_LEN);
        hello.extend_from_slice(&[HELLO_PW, kind.byte()]);
        hello.extend_from_slice(&nc);
        hello.extend_from_slice(&msg[1..]);
        (PwController { spake, node_id: *node_id, hello: hello.clone(), pinned }, hello)
    }

    /// Handles PW_REPLY (or AUTH_REJECT). On success send `done` to the node.
    pub fn on_reply(self, reply: &[u8]) -> Result<PwOutcome, AuthError> {
        if let Some(e) = parse_reject(reply) {
            return Err(e);
        }
        if reply.len() != PW_REPLY_LEN || reply[0] != PW_REPLY {
            return Err(AuthError::Malformed);
        }
        let nh = &reply[1..17];
        let pb = &reply[17..49];
        let conf_n = &reply[49..81];
        let identity_pub: [u8; PUBLIC_KEY_LEN] = arr(&reply[81..113]);
        let sig = &reply[113..177];
        let k = self.spake.finish(&[&[b'B'][..], pb].concat()).map_err(|_| AuthError::Malformed)?;
        let t = pw_transcript(&self.node_id, &self.hello, nh, pb, &identity_pub);
        hmac::verify(&confirm_key(&k, INFO_CONFIRM_N), &t, conf_n).map_err(|_| AuthError::BadPassword)?;
        if !verify(&identity_pub, &signed(&t), sig) {
            return Err(AuthError::BadSignature);
        }
        if let Some(pinned) = self.pinned {
            if pinned != identity_pub {
                return Err(AuthError::IdentityChanged { got: identity_pub });
            }
        }
        let mut done = Vec::with_capacity(PW_DONE_LEN);
        done.push(PW_DONE);
        done.extend_from_slice(hmac::sign(&confirm_key(&k, INFO_CONFIRM_C), &t).as_ref());
        let (c2h, h2c) = session_keys(&k, &self.hello[2..18], nh);
        Ok(PwOutcome { done, session: Session::controller_with_keys(&c2h, &h2c), identity_pub })
    }
}

/// The password kind a HELLO_PW asks for, so the node can check its lockout and settings and
/// pick the matching `w` before answering.
pub fn hello_pw_kind(hello: &[u8]) -> Result<PasswordKind, AuthError> {
    if hello.len() != HELLO_PW_LEN || hello[0] != HELLO_PW {
        return Err(AuthError::Malformed);
    }
    PasswordKind::from_byte(hello[1]).ok_or(AuthError::Malformed)
}

/// Node side of the password handshake, waiting for PW_DONE.
pub struct PwNode {
    kind: PasswordKind,
    confirm_c: hmac::Key,
    transcript: Vec<u8>,
    keys: ([u8; 32], [u8; 32]),
}

impl PwNode {
    /// Answers HELLO_PW with the stored verifier `w` of the kind [`hello_pw_kind`] returned.
    pub fn respond(
        hello: &[u8],
        w: &[u8; VERIFIER_LEN],
        node_id: &NodeId,
        identity: &Identity,
        rng: &mut dyn AuthRng,
    ) -> Result<(Self, Vec<u8>), AuthError> {
        let kind = hello_pw_kind(hello)?;
        let nc = &hello[2..18];
        let pa = &hello[18..50];
        let nh: [u8; NONCE_LEN] = take(rng);
        let (spake, msg) = Spake2::<Ed25519Group>::start_b_with_rng(
            &SpakePassword::new(w),
            &SpakeIdentity::new(SPAKE_ID_A),
            &SpakeIdentity::new(&spake_id_b(node_id)),
            RandCore(rng),
        );
        let pb = &msg[1..];
        let k = spake.finish(&[&[b'A'][..], pa].concat()).map_err(|_| AuthError::Malformed)?;
        let identity_pub = identity.public_key();
        let t = pw_transcript(node_id, hello, &nh, pb, &identity_pub);
        let mut reply = Vec::with_capacity(PW_REPLY_LEN);
        reply.push(PW_REPLY);
        reply.extend_from_slice(&nh);
        reply.extend_from_slice(pb);
        reply.extend_from_slice(hmac::sign(&confirm_key(&k, INFO_CONFIRM_N), &t).as_ref());
        reply.extend_from_slice(&identity_pub);
        reply.extend_from_slice(&identity.sign(&signed(&t)));
        let node = PwNode {
            kind,
            confirm_c: confirm_key(&k, INFO_CONFIRM_C),
            transcript: t,
            keys: session_keys(&k, nc, &nh),
        };
        Ok((node, reply))
    }

    pub fn kind(&self) -> PasswordKind {
        self.kind
    }

    /// Checks PW_DONE. `Err(BadPassword)` is a failed attempt for the lockout (as is a
    /// handshake that times out here).
    pub fn on_done(self, done: &[u8]) -> Result<Session, AuthError> {
        if done.len() != PW_DONE_LEN || done[0] != PW_DONE {
            return Err(AuthError::Malformed);
        }
        hmac::verify(&self.confirm_c, &self.transcript, &done[1..]).map_err(|_| AuthError::BadPassword)?;
        Ok(Session::with_keys(&self.keys.0, &self.keys.1))
    }
}

// ---------------------------------------------------------------------------------------------
// Trusted-device handshake

fn x25519(secret: &[u8; 32], public: &[u8; 32]) -> Result<[u8; 32], AuthError> {
    let shared = MontgomeryPoint(*public).mul_clamped(*secret).to_bytes();
    // A low-order peer point gives the all-zero output; refuse it as RFC 7748 suggests.
    if shared == [0u8; 32] {
        return Err(AuthError::BadKey);
    }
    Ok(shared)
}

fn x25519_public(secret: &[u8; 32]) -> [u8; 32] {
    MontgomeryPoint::mul_base_clamped(*secret).to_bytes()
}

fn device_signed(device_id: &[u8], nc: &[u8], nh: &[u8], eph_c: &[u8], eph_n: &[u8]) -> Vec<u8> {
    [SIG_CONTEXT, device_id, nc, nh, eph_c, eph_n].concat()
}

fn device_keys(device_key: &DeviceKey, dh: &[u8; 32], nc: &[u8], nh: &[u8]) -> ([u8; 32], [u8; 32]) {
    session_keys(&[&device_key[..], &dh[..]].concat(), nc, nh)
}

/// Controller side of the trusted-device handshake.
pub struct DevController {
    device_key: DeviceKey,
    pinned: [u8; PUBLIC_KEY_LEN],
    hello: Vec<u8>,
    eph_secret: [u8; 32],
}

impl DevController {
    /// Returns HELLO_DEV. `pinned` is the node identity saved after the password login.
    pub fn start(
        device_id: &DeviceId,
        device_key: &DeviceKey,
        pinned: &[u8; PUBLIC_KEY_LEN],
        rng: &mut dyn AuthRng,
    ) -> (Self, Vec<u8>) {
        let nc: [u8; NONCE_LEN] = take(rng);
        let eph_secret: [u8; 32] = take(rng);
        let mut hello = Vec::with_capacity(HELLO_DEV_LEN);
        hello.push(HELLO_DEV);
        hello.extend_from_slice(device_id);
        hello.extend_from_slice(&nc);
        hello.extend_from_slice(&x25519_public(&eph_secret));
        let c = DevController { device_key: *device_key, pinned: *pinned, hello: hello.clone(), eph_secret };
        (c, hello)
    }

    /// Handles DEV_ACCEPT (or AUTH_REJECT).
    pub fn on_accept(self, accept: &[u8]) -> Result<Session, AuthError> {
        if let Some(e) = parse_reject(accept) {
            return Err(e);
        }
        if accept.len() != DEV_ACCEPT_LEN || accept[0] != DEV_ACCEPT {
            return Err(AuthError::Malformed);
        }
        let nh = &accept[1..17];
        let eph_n: [u8; 32] = arr(&accept[17..49]);
        let sig = &accept[49..113];
        let (device_id, nc, eph_c) = (&self.hello[1..17], &self.hello[17..33], &self.hello[33..65]);
        if !verify(&self.pinned, &device_signed(device_id, nc, nh, eph_c, &eph_n), sig) {
            return Err(AuthError::BadSignature);
        }
        let dh = x25519(&self.eph_secret, &eph_n)?;
        let (c2h, h2c) = device_keys(&self.device_key, &dh, nc, nh);
        Ok(Session::controller_with_keys(&c2h, &h2c))
    }
}

/// The device a HELLO_DEV names, so the node can look up its key.
pub fn hello_dev_device(hello: &[u8]) -> Result<DeviceId, AuthError> {
    if hello.len() != HELLO_DEV_LEN || hello[0] != HELLO_DEV {
        return Err(AuthError::Malformed);
    }
    Ok(arr(&hello[1..17]))
}

/// Node side: answers HELLO_DEV with DEV_ACCEPT and the session. `lookup` returns the key of a
/// trusted device (`TrustedDevices::key_of`); `Err(UnknownDevice)` means reply with
/// `reject_frame(RejectReason::UnknownDevice, 0)`.
pub fn dev_respond(
    hello: &[u8],
    lookup: impl FnOnce(&DeviceId) -> Option<DeviceKey>,
    identity: &Identity,
    rng: &mut dyn AuthRng,
) -> Result<(Session, Vec<u8>), AuthError> {
    let device_id = hello_dev_device(hello)?;
    let device_key = lookup(&device_id).ok_or(AuthError::UnknownDevice)?;
    let nc = &hello[17..33];
    let eph_c: [u8; 32] = arr(&hello[33..65]);
    let nh: [u8; NONCE_LEN] = take(rng);
    let eph_secret: [u8; 32] = take(rng);
    let eph_n = x25519_public(&eph_secret);
    let dh = x25519(&eph_secret, &eph_c)?;
    let sig = identity.sign(&device_signed(&device_id, nc, &nh, &eph_c, &eph_n));
    let mut accept = Vec::with_capacity(DEV_ACCEPT_LEN);
    accept.push(DEV_ACCEPT);
    accept.extend_from_slice(&nh);
    accept.extend_from_slice(&eph_n);
    accept.extend_from_slice(&sig);
    let (c2h, h2c) = device_keys(&device_key, &dh, nc, &nh);
    Ok((Session::with_keys(&c2h, &h2c), accept))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic bytes: a counter stream, so test vectors stay fixed.
    struct FixedRng(u8);

    impl AuthRng for FixedRng {
        fn fill(&mut self, out: &mut [u8]) {
            for b in out {
                *b = self.0;
                self.0 = self.0.wrapping_add(1);
            }
        }
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn node_id() -> NodeId {
        NodeId::parse("123 456 7890").unwrap()
    }

    fn identity() -> Identity {
        Identity::from_seed(&[0x42; 32]).unwrap()
    }

    /// Cheap stand-in for PBKDF2 output in the handshake tests (PBKDF2 itself is tested in password.rs).
    fn w(p: &str) -> [u8; 32] {
        hkdf32(p.as_bytes(), b"test", "w")
    }

    fn interop(mut a: Session, mut b: Session) {
        let f = a.seal(b"ping");
        assert_eq!(b.open(&f).as_deref(), Some(&b"ping"[..]));
        let f = b.seal(b"pong");
        assert_eq!(a.open(&f).as_deref(), Some(&b"pong"[..]));
    }

    fn pw_run(controller_pw: &str, node_pw: &str, pinned: Option<[u8; 32]>) -> (Result<PwOutcome, AuthError>, PwNode) {
        let id = node_id();
        let (c, hello) =
            PwController::start_with_verifier(PasswordKind::Permanent, &w(controller_pw), &id, pinned, &mut SystemRng);
        assert_eq!(hello.len(), HELLO_PW_LEN);
        assert_eq!(hello_pw_kind(&hello), Ok(PasswordKind::Permanent));
        let (n, reply) = PwNode::respond(&hello, &w(node_pw), &id, &identity(), &mut SystemRng).unwrap();
        assert_eq!(reply.len(), PW_REPLY_LEN);
        (c.on_reply(&reply), n)
    }

    #[test]
    fn password_handshake_succeeds() {
        let (out, node) = pw_run("correct horse", "correct horse", None);
        let out = out.unwrap();
        assert_eq!(out.identity_pub, identity().public_key());
        assert_eq!(node.kind(), PasswordKind::Permanent);
        let node_session = node.on_done(&out.done).unwrap();
        interop(out.session, node_session);
        // Pinned to the right key also works.
        let (out, _) = pw_run("pw123456", "pw123456", Some(identity().public_key()));
        assert!(out.is_ok());
    }

    #[test]
    fn password_handshake_with_real_verifier() {
        let id = node_id();
        let (c, hello) = PwController::start("AB3D5F", &id, None, &mut SystemRng).unwrap();
        assert_eq!(hello_pw_kind(&hello), Ok(PasswordKind::OneTime));
        let w = verifier("ab3d5f", &id);
        let (n, reply) = PwNode::respond(&hello, &w, &id, &identity(), &mut SystemRng).unwrap();
        let out = c.on_reply(&reply).unwrap();
        interop(out.session, n.on_done(&out.done).unwrap());
        assert!(PwController::start("1234567", &id, None, &mut SystemRng).is_err());
    }

    #[test]
    fn wrong_password_fails_on_both_sides() {
        let (out, _node) = pw_run("password-a", "password-b", None);
        assert_eq!(out.err(), Some(AuthError::BadPassword));
        // A controller that skips its check and sends a PW_DONE anyway is still caught by the node.
        let id = node_id();
        let (c, hello) = PwController::start_with_verifier(PasswordKind::OneTime, &w("abcdef"), &id, None, &mut SystemRng);
        let (n, reply) = PwNode::respond(&hello, &w("abcdeg"), &id, &identity(), &mut SystemRng).unwrap();
        let mut forged = vec![PW_DONE];
        forged.extend_from_slice(&reply[49..81]); // reflecting confN does not help
        assert_eq!(n.on_done(&forged).err(), Some(AuthError::BadPassword));
        assert_eq!(c.on_reply(&reply).err(), Some(AuthError::BadPassword));
        // The node also refuses a PW_DONE built with the wrong password's keys.
        let (out, node) = pw_run("password-a", "password-a", None);
        let (other, _) = pw_run("password-c", "password-c", None);
        drop(out);
        assert_eq!(node.on_done(&other.unwrap().done).err(), Some(AuthError::BadPassword));
    }

    #[test]
    fn tampered_reply_and_bad_signature_rejected() {
        let id = node_id();
        let ident = identity();
        let make = || {
            let (c, hello) =
                PwController::start_with_verifier(PasswordKind::Permanent, &w("pw123456"), &id, None, &mut SystemRng);
            let (_n, reply) = PwNode::respond(&hello, &w("pw123456"), &id, &ident, &mut SystemRng).unwrap();
            (c, reply)
        };
        // Any changed byte of nh / pB / confN / identityPub breaks confirmation (they are in T).
        for at in [1, 20, 60, 90] {
            let (c, mut reply) = make();
            reply[at] ^= 1;
            assert!(matches!(c.on_reply(&reply), Err(AuthError::BadPassword | AuthError::Malformed)), "byte {at}");
        }
        let (c, mut reply) = make();
        reply[150] ^= 1;
        assert_eq!(c.on_reply(&reply).err(), Some(AuthError::BadSignature));
        // A signature by another key does not verify against the claimed key...
        let (c, mut reply) = make();
        let other = Identity::from_seed(&[1; 32]).unwrap();
        reply[113..177].copy_from_slice(&other.sign(b"anything"));
        assert_eq!(c.on_reply(&reply).err(), Some(AuthError::BadSignature));
        // ...and a genuine but different identity is refused when one is pinned.
        let (c, hello) = PwController::start_with_verifier(
            PasswordKind::Permanent,
            &w("pw123456"),
            &id,
            Some(ident.public_key()),
            &mut SystemRng,
        );
        let (_n, reply) = PwNode::respond(&hello, &w("pw123456"), &id, &other, &mut SystemRng).unwrap();
        assert_eq!(c.on_reply(&reply).err(), Some(AuthError::IdentityChanged { got: other.public_key() }));
        // Truncated / wrong type.
        let (c, reply) = make();
        assert_eq!(c.on_reply(&reply[..100]).err(), Some(AuthError::Malformed));
        let mut bad_hello = vec![HELLO_PW, 3];
        bad_hello.extend_from_slice(&[0; 48]);
        assert_eq!(hello_pw_kind(&bad_hello), Err(AuthError::Malformed));
        assert!(PwNode::respond(&bad_hello, &w("x"), &id, &ident, &mut SystemRng).is_err());
        // Another node ID (another SPAKE2 identity B) does not agree.
        let (c, hello) =
            PwController::start_with_verifier(PasswordKind::Permanent, &w("pw123456"), &id, None, &mut SystemRng);
        let other_id = NodeId::parse("1234567891").unwrap();
        let (_n, reply) = PwNode::respond(&hello, &w("pw123456"), &other_id, &ident, &mut SystemRng).unwrap();
        assert_eq!(c.on_reply(&reply).err(), Some(AuthError::BadPassword));
    }

    #[test]
    fn reject_frames() {
        let f = reject_frame(RejectReason::Locked, 60);
        assert_eq!(f, [AUTH_REJECT, 2, 0, 0, 0, 60]);
        let id = node_id();
        let (c, _) = PwController::start_with_verifier(PasswordKind::Permanent, &w("x"), &id, None, &mut SystemRng);
        let e = c.on_reply(&f).err().unwrap();
        assert_eq!(e, AuthError::Rejected { reason: RejectReason::Locked, retry_after_secs: 60 });
        assert!(e.to_string().contains("60"));
        let (d, _) = DevController::start(&[1; 16], &[2; 32], &[3; 32], &mut SystemRng);
        assert!(matches!(
            d.on_accept(&reject_frame(RejectReason::UnknownDevice, 0)),
            Err(AuthError::Rejected { reason: RejectReason::UnknownDevice, .. })
        ));
        assert_eq!(RejectReason::from_byte(99), RejectReason::Other);
        assert_eq!(RejectReason::from_byte(7), RejectReason::ConfirmTimeout);
        assert_eq!(RejectReason::Declined.message(), "对方拒绝了连接请求");
        assert_eq!(RejectReason::ConfirmTimeout.message(), "对方未在 30 秒内确认");
    }

    #[test]
    fn pending_frames() {
        let f = pending_frame(25);
        assert_eq!(f, [AUTH_PENDING, 0, 0, 0, 25]);
        assert_eq!(parse_pending(&f), Some(25));
        assert_eq!(parse_pending(&reject_frame(RejectReason::Declined, 0)), None);
        assert!(parse_reject(&f).is_none());
        assert_eq!(parse_pending(&[AUTH_PENDING, 0, 0]), None);
    }

    #[test]
    fn device_handshake() {
        let ident = identity();
        let (dev_id, dev_key) = ([7u8; 16], [9u8; 32]);
        let lookup = |id: &DeviceId| (id == &dev_id).then_some(dev_key);

        let (c, hello) = DevController::start(&dev_id, &dev_key, &ident.public_key(), &mut SystemRng);
        assert_eq!(hello.len(), HELLO_DEV_LEN);
        assert_eq!(hello_dev_device(&hello), Ok(dev_id));
        let (node_session, accept) = dev_respond(&hello, lookup, &ident, &mut SystemRng).unwrap();
        assert_eq!(accept.len(), DEV_ACCEPT_LEN);
        interop(c.on_accept(&accept).unwrap(), node_session);

        // Unknown device.
        let (_c, hello) = DevController::start(&[8; 16], &dev_key, &ident.public_key(), &mut SystemRng);
        assert_eq!(dev_respond(&hello, lookup, &ident, &mut SystemRng).err(), Some(AuthError::UnknownDevice));

        // Wrong pinned key: an impostor node (or a wrongly pinned key) fails verification.
        let other = Identity::from_seed(&[5; 32]).unwrap();
        let (c, hello) = DevController::start(&dev_id, &dev_key, &other.public_key(), &mut SystemRng);
        let (_s, accept) = dev_respond(&hello, lookup, &ident, &mut SystemRng).unwrap();
        assert_eq!(c.on_accept(&accept).err(), Some(AuthError::BadSignature));

        // Tampered accept.
        let (c, hello) = DevController::start(&dev_id, &dev_key, &ident.public_key(), &mut SystemRng);
        let (_s, mut accept) = dev_respond(&hello, lookup, &ident, &mut SystemRng).unwrap();
        accept[20] ^= 1;
        assert_eq!(c.on_accept(&accept).err(), Some(AuthError::BadSignature));

        // A node with another device key signs fine, but the sessions do not interoperate.
        let (c, hello) = DevController::start(&dev_id, &dev_key, &ident.public_key(), &mut SystemRng);
        let (mut ns, accept) = dev_respond(&hello, |_| Some([0u8; 32]), &ident, &mut SystemRng).unwrap();
        let mut cs = c.on_accept(&accept).unwrap();
        assert!(ns.open(&cs.seal(b"x")).is_none());

        // Low-order ephemeral key, malformed hello.
        let mut bad = hello.clone();
        bad[33..65].copy_from_slice(&[0; 32]);
        assert_eq!(dev_respond(&bad, lookup, &ident, &mut SystemRng).err(), Some(AuthError::BadKey));
        assert_eq!(dev_respond(&hello[..10], lookup, &ident, &mut SystemRng).err(), Some(AuthError::Malformed));
    }

    /// Fixed randoms and keys: if these change, old controllers and nodes stop interoperating.
    /// Cross-checked with an independent Node.js (node:crypto) implementation of the handshake.
    #[test]
    fn device_handshake_vectors() {
        let ident = identity();
        let (dev_id, dev_key) = ([0x11u8; 16], [0x22u8; 32]);
        let (c, hello) = DevController::start(&dev_id, &dev_key, &ident.public_key(), &mut FixedRng(0x00));
        let (mut ns, accept) = dev_respond(&hello, |_| Some(dev_key), &ident, &mut FixedRng(0x80)).unwrap();
        let mut cs = c.on_accept(&accept).unwrap();
        assert_eq!(hex(&ident.public_key()), DEV_VECTOR_IDENTITY);
        assert_eq!(hex(&hello), DEV_VECTOR_HELLO);
        assert_eq!(hex(&accept), DEV_VECTOR_ACCEPT);
        assert_eq!(hex(&cs.seal(b"hello")), DEV_VECTOR_C2H);
        assert_eq!(hex(&ns.seal(b"world")), DEV_VECTOR_H2C);
    }

    /// The password handshake is deterministic too given fixed randoms (the SPAKE2 scalars come
    /// from the rng), which also pins the `spake2` crate's group constants and hashing.
    #[test]
    fn password_handshake_vectors() {
        let id = node_id();
        let ident = identity();
        let (c, hello) =
            PwController::start_with_verifier(PasswordKind::OneTime, &[0x33; 32], &id, None, &mut FixedRng(0x00));
        let (n, reply) = PwNode::respond(&hello, &[0x33; 32], &id, &ident, &mut FixedRng(0x80)).unwrap();
        let out = c.on_reply(&reply).unwrap();
        let mut cs = out.session;
        let mut ns = n.on_done(&out.done).unwrap();
        assert_eq!(hex(&hello), PW_VECTOR_HELLO);
        assert_eq!(hex(&reply), PW_VECTOR_REPLY);
        assert_eq!(hex(&out.done), PW_VECTOR_DONE);
        assert_eq!(hex(&cs.seal(b"hello")), PW_VECTOR_C2H);
        assert_eq!(hex(&ns.seal(b"world")), PW_VECTOR_H2C);
    }

    const DEV_VECTOR_IDENTITY: &str = "2152f8d19b791d24453242e15f2eab6cb7cffa7b6a5ed30097960e069881db12";
    const DEV_VECTOR_HELLO: &str = "2011111111111111111111111111111111000102030405060708090a0b0c0d0e0fd89e3bad79437dbed9f843418304f460ff05c7fe81fe4a9577a804cb9367ff66";
    const DEV_VECTOR_ACCEPT: &str = concat!(
        "21808182838485868788898a8b8c8d8e8f9fd7ad6dcff4298dd3f96d5b1b2af910a0535b1488d7f8fabb349a982880b615f3",
        "e6dc154f324f5f5d4c41a8b1d4fa8c969214da5be251b77efd410662ad59a6cd14e97ddfd5f362955829d13d0cab2925f040",
        "ccd2b453d37637b0a20051de0b"
    );
    const DEV_VECTOR_C2H: &str = "03000000000000000127f7d7c37c7bbe8e1cc9e9f974491098f626c84dec";
    const DEV_VECTOR_H2C: &str = "030000000000000001fa6368c1c15c2fa6579fb42d2c584ce8a7d1b6d386";
    const PW_VECTOR_HELLO: &str = "1001000102030405060708090a0b0c0d0e0fea5b45ada99670b1c18ab23679dfa487b4ae3d6058fc1fe9476d9eb5e789cf76";
    const PW_VECTOR_REPLY: &str = concat!(
        "11808182838485868788898a8b8c8d8e8fc782033e2a75df9fc0008fc1d30afde9021544a770f7f0fc86d2b407f34f968f97",
        "eef244d7f4dff20c0b3dd0286e50ac103b498daf29bf27044119f41903bfda2152f8d19b791d24453242e15f2eab6cb7cffa",
        "7b6a5ed30097960e069881db12dfb5f36d96748e57cea9cfdbf3193baf99d68abf9ebea2261e685685460b4f972a3367e5e1",
        "fdf21b8ecb53bb949f53a487d032d8288068dac80eb22c7889ef08"
    );
    const PW_VECTOR_DONE: &str = "12987ef3caa7c089b29922ed07cb9a9912cc94cc9601364e62421fda902a334e5a";
    const PW_VECTOR_C2H: &str = "030000000000000001061cefb5ba68da54aebfb8feeccd4985fe11bb7903";
    const PW_VECTOR_H2C: &str = "030000000000000001bbf87716b730cf84469aebb7faa1603be6e02b3b7d";
}
