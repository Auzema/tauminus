// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Proof that both ends of a connection know the session's secret.
//!
//! The socket's folder already keeps other accounts out. The secret keeps out
//! other programs of the same account: an agent in the next session must not
//! be able to type into this one.
//!
//! A proof names the process that holds the session, as each side knows it: a
//! program that put its own socket in place of the holder's and passes the
//! greeting on gets proofs of two different processes, and both ends close.
//! That holds on one computer. Over SSH the app cannot see the process at the
//! other end and takes the number it is told, so there a program of the same
//! account on the host can stand in between.

use std::fmt;

use sha2::{Digest, Sha256};

use super::HeldId;

/// 32 random bytes, new for each connection.
pub type Nonce = [u8; 32];

const BLOCK: usize = 64;

/// What a client that proved itself may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// See the screen.
    Watch,
    /// See it, and take control: type, resize, end the session.
    Control,
}

/// Who made a proof, so one side's proof cannot be sent back as the other's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Client,
    Holder,
}

/// What the two sides of one connection greeted each other with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Greeting {
    pub session: HeldId,
    pub client: Nonce,
    pub holder: Nonce,
    /// The process of the holder. The client reads it from its socket, never
    /// from what it is told. 0 from another machine, where it cannot be seen.
    pub process: u32,
}

/// The secret of one session, or the key a [`Role`] derives from it.
#[derive(Clone)]
pub struct Secret([u8; 32]);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.fill(0);
        // Keeps the write: without a reader it could be removed as dead.
        std::hint::black_box(&self.0);
    }
}

impl Secret {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The secret of `session` when `self` is a user's own key, which never
    /// leaves the app. One holder's secret says nothing about another's.
    #[must_use]
    pub fn of_session(&self, session: HeldId) -> Self {
        let label = b"tauminus hold v1 session secret";
        Self(hmac(&self.0, &[label, session.as_bytes()]))
    }

    /// The key of a role. Handing out the watch key gives no way back to the
    /// secret, so its owner cannot take control.
    #[must_use]
    pub fn key(&self, role: Role) -> Self {
        match role {
            Role::Control => self.clone(),
            Role::Watch => Self(hmac(&self.0, &[b"tauminus hold v1 watch key"])),
        }
    }

    /// The proof `side` sends in `role` after `greeting`.
    /// `self` is that role's [`key`](Self::key).
    pub fn proof(&self, side: Side, role: Role, greeting: &Greeting) -> [u8; 32] {
        let label: &[u8] = match side {
            Side::Client => b"tauminus hold v1 client",
            Side::Holder => b"tauminus hold v1 holder",
        };
        let role = [match role {
            Role::Watch => 1,
            Role::Control => 2,
        }];
        // Every part has a fixed length for its label, so no two inputs
        // produce the same bytes.
        hmac(
            &self.0,
            &[
                label,
                &role,
                greeting.session.as_bytes(),
                &greeting.client,
                &greeting.holder,
                &greeting.process.to_be_bytes(),
            ],
        )
    }

    /// Whether `proof` is the one [`proof`](Self::proof) makes, in a time that
    /// does not depend on where they differ.
    pub fn verify(&self, proof: &[u8; 32], side: Side, role: Role, greeting: &Greeting) -> bool {
        let expected = self.proof(side, role, greeting);
        let difference = expected
            .iter()
            .zip(proof)
            .fold(0, |all, (a, b)| all | (a ^ b));
        std::hint::black_box(difference) == 0
    }
}

/// HMAC-SHA256 (RFC 2104) with a 32-byte key.
fn hmac(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let pad = |fill: u8| {
        let mut block = [fill; BLOCK];
        for (byte, key) in block.iter_mut().zip(key) {
            *byte ^= key;
        }
        block
    };
    let mut inner = Sha256::new();
    inner.update(pad(0x36));
    for part in parts {
        inner.update(part);
    }
    let mut outer = Sha256::new();
    outer.update(pad(0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_the_published_vector() {
        // RFC 4231, case 1, whose 20-byte key is padded with zeros as HMAC
        // itself pads it.
        let mut key = [0; 32];
        key[..20].fill(0x0b);
        let expected = "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7";
        assert_eq!(
            data_encoding::HEXLOWER.encode(&hmac(&key, &[b"Hi ", b"There"])),
            expected
        );
    }

    #[test]
    fn a_proof_holds_only_for_its_side_role_and_greeting() {
        let secret = Secret::from_bytes([7; 32]);
        let greeting = Greeting {
            session: HeldId::from_bytes([1; 16]),
            client: [2; 32],
            holder: [3; 32],
            process: 4,
        };
        let proof = secret.proof(Side::Client, Role::Control, &greeting);
        let holds = |secret: &Secret, side, role, greeting: &Greeting| {
            secret.verify(&proof, side, role, greeting)
        };
        assert!(holds(&secret, Side::Client, Role::Control, &greeting));
        assert!(!holds(&secret, Side::Holder, Role::Control, &greeting));
        assert!(!holds(&secret, Side::Client, Role::Watch, &greeting));
        for other in [
            Greeting {
                session: HeldId::from_bytes([9; 16]),
                ..greeting
            },
            Greeting {
                client: greeting.holder,
                holder: greeting.client,
                ..greeting
            },
            Greeting {
                process: 5,
                ..greeting
            },
        ] {
            assert!(!holds(&secret, Side::Client, Role::Control, &other));
        }
        let watch = secret.key(Role::Watch);
        assert!(!holds(&watch, Side::Client, Role::Control, &greeting));
        let other = Secret::from_bytes([8; 32]);
        assert!(!holds(&other, Side::Client, Role::Control, &greeting));
    }

    #[test]
    fn every_session_has_its_own_secret() {
        let own = Secret::from_bytes([7; 32]);
        let secret = |n| *own.of_session(HeldId::from_bytes([n; 16])).as_bytes();
        assert_eq!(secret(1), secret(1));
        assert_ne!(secret(1), secret(2));
        assert_ne!(&secret(1), own.as_bytes());
    }

    #[test]
    fn a_secret_stays_out_of_debug_output() {
        assert_eq!(format!("{:?}", Secret::from_bytes([7; 32])), "Secret(..)");
    }
}
