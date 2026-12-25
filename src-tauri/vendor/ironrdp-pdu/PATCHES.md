# Nexterm licensing patch

Upstream is the crates.io release of ironrdp-pdu 0.12.0 by Devolutions and Teleport.
The crate archive SHA-256 is 87b21a7b266a4a3cdba7c825cab6ee15376fc4c87d58bd15b2005d97c32ac7c3.
See LICENSE-MIT and LICENSE-APACHE.

- `src/crypto/rsa.rs` lowers the minimum RSA modulus from 512 to 511 significant bits. A 512-bit key is the product of two 256-bit primes and can have 511 significant bits, as in the licensing certificate of xrdp 0.9 and gateways like it.
- https://github.com/Devolutions/IronRDP/pull/2910 fixes the same connection failure by checking the declared width instead. That also accepts a short modulus padded with zeros in the Security Exchange, so it is not used here.
- The manifest omits development dependencies and lints. All other sources are unchanged.
- Regression coverage lives in the Nexterm RDP tests (`src/desktop/rdp.rs`).

Remove this copy once a release accepts 511-bit keys.
