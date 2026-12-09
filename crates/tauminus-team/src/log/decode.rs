// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The inverse of the canonical entry encoder. Reject lengths before allocating
//! and consume one complete record. Membership and signatures are verified by Log.

use super::{ENTRY, Entry, Op, Role, Rotation};
use crate::{DeviceCard, DeviceId, KeyKind, SealedKey, TeamError, UserId, VaultId, Wrap};

const INVALID: TeamError = TeamError::BadEntry("invalid membership entry encoding");

struct Decoder<'a>(&'a [u8]);

impl<'a> Decoder<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], TeamError> {
        let (field, rest) = self.0.split_at_checked(n).ok_or(INVALID)?;
        self.0 = rest;
        Ok(field)
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], TeamError> {
        self.take(N)?.try_into().map_err(|_| INVALID)
    }

    fn byte(&mut self) -> Result<u8, TeamError> {
        Ok(self.fixed::<1>()?[0])
    }

    fn flag(&mut self) -> Result<bool, TeamError> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(INVALID),
        }
    }

    fn len(&mut self) -> Result<usize, TeamError> {
        usize::try_from(u64::from_be_bytes(self.fixed()?)).map_err(|_| INVALID)
    }

    fn field(&mut self) -> Result<&'a [u8], TeamError> {
        let n = self.len()?;
        self.take(n)
    }

    fn user(&mut self) -> Result<UserId, TeamError> {
        let bytes = self.field()?;
        if bytes.len() > crate::keys::MAX_USER {
            return Err(TeamError::BadUser);
        }
        UserId::new(std::str::from_utf8(bytes).map_err(|_| TeamError::BadUser)?)
    }

    fn card(&mut self) -> Result<DeviceCard, TeamError> {
        Ok(DeviceCard {
            user: self.user()?,
            sign: self.fixed()?,
            seal: self.fixed()?,
        })
    }

    fn role(&mut self) -> Result<Role, TeamError> {
        match self.byte()? {
            1 => Ok(Role::View),
            2 => Ok(Role::Edit),
            3 => Ok(Role::Admin),
            4 => Ok(Role::Use),
            _ => Err(INVALID),
        }
    }

    fn sealed(&mut self) -> Result<Vec<u8>, TeamError> {
        let value = self.field()?;
        // A 32-byte epoch key plus the 16-byte authentication tag.
        if value.len() != 48 {
            return Err(INVALID);
        }
        Ok(value.to_vec())
    }

    fn wrap(&mut self) -> Result<Wrap, TeamError> {
        Ok(Wrap {
            device: DeviceId(self.fixed()?),
            kind: match self.byte()? {
                1 => KeyKind::Data,
                2 => KeyKind::Secrets,
                _ => return Err(INVALID),
            },
            epoch: u32::from_be_bytes(self.fixed()?),
            ephemeral: self.fixed()?,
            nonce: self.fixed()?,
            sealed: self.sealed()?,
        })
    }

    fn list<T>(
        &mut self,
        width: usize,
        read: fn(&mut Self) -> Result<T, TeamError>,
    ) -> Result<Vec<T>, TeamError> {
        let count = self.len()?;
        if count > self.0.len() / width {
            return Err(INVALID);
        }
        (0..count).map(|_| read(self)).collect()
    }

    fn wraps(&mut self) -> Result<Vec<Wrap>, TeamError> {
        self.list(133, Self::wrap)
    }

    fn sealed_key(&mut self) -> Result<SealedKey, TeamError> {
        Ok(SealedKey {
            nonce: self.fixed()?,
            sealed: self.sealed()?,
        })
    }

    fn rotation(&mut self) -> Result<Rotation, TeamError> {
        Ok(Rotation {
            epoch: u32::from_be_bytes(self.fixed()?),
            wraps: self.wraps()?,
            previous_data: self.sealed_key()?,
            previous_secrets: self.sealed_key()?,
        })
    }

    fn op(&mut self) -> Result<Op, TeamError> {
        Ok(match self.byte()? {
            1 => Op::Create {
                creator: self.card()?,
                wraps: self.wraps()?,
            },
            2 => Op::AddMember {
                card: self.card()?,
                role: self.role()?,
                credentials: self.flag()?,
                wraps: self.wraps()?,
            },
            3 => Op::AddDevice {
                card: self.card()?,
                wraps: self.wraps()?,
            },
            4 => Op::SetAccess {
                user: self.user()?,
                role: self.role()?,
                credentials: self.flag()?,
                wraps: self.wraps()?,
                rotation: if self.flag()? {
                    Some(self.rotation()?)
                } else {
                    None
                },
                kept: self.list(32, Self::fixed)?,
            },
            5 => Op::RemoveMember {
                user: self.user()?,
                rotation: self.rotation()?,
                kept: self.list(32, Self::fixed)?,
            },
            6 => Op::RemoveDevice {
                device: DeviceId(self.fixed()?),
                rotation: self.rotation()?,
                kept: self.list(32, Self::fixed)?,
            },
            _ => return Err(INVALID),
        })
    }
}

impl Entry {
    /// Decodes one signed record produced by [`Self::to_bytes`]. A decoded
    /// record must pass [`super::Log::join`] or [`super::Log::extend`] before use.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, TeamError> {
        let mut input = Decoder(bytes);
        if input.field()? != ENTRY {
            return Err(INVALID);
        }
        let entry = Self {
            vault: VaultId(input.fixed()?),
            seq: u64::from_be_bytes(input.fixed()?),
            prev: input.fixed()?,
            signer: DeviceId(input.fixed()?),
            op: input.op()?,
            signature: input.fixed()?,
        };
        if !input.0.is_empty() {
            return Err(INVALID);
        }
        Ok(entry)
    }
}
