// Copyright 2016 Pierre-Étienne Meunier
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.
//

//! AES-GCM for SSH (RFC 5647) on the RustCrypto `aes-gcm` crate.
//!
//! HATOS: upstream implements this on `ring` or `aws-lc-rs`, both of which
//! compile C or assembly. This file is replaced with a pure Rust version. See
//! `HATOS-CHANGES.md`.

use aes_gcm::{Aes128Gcm, Aes256Gcm, AeadInOut, KeyInit};
use rand_core::Rng;

use super::super::Error;
use crate::keys::key::safe_rng;
use crate::mac::MacAlgorithm;

const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

/// Which AES key size a [`GcmCipher`] uses.
#[derive(Clone, Copy)]
pub(crate) enum GcmAlgorithm {
    Aes128,
    Aes256,
}

impl GcmAlgorithm {
    fn key_len(self) -> usize {
        match self {
            Self::Aes128 => 16,
            Self::Aes256 => 32,
        }
    }
}

pub struct GcmCipher(pub(crate) &'static GcmAlgorithm);

enum Aead {
    Aes128(Box<Aes128Gcm>),
    Aes256(Box<Aes256Gcm>),
}

impl Aead {
    #[allow(clippy::unwrap_used)]
    fn new(algorithm: GcmAlgorithm, key: &[u8]) -> Self {
        match algorithm {
            GcmAlgorithm::Aes128 => Self::Aes128(Box::new(Aes128Gcm::new_from_slice(key).unwrap())),
            GcmAlgorithm::Aes256 => Self::Aes256(Box::new(Aes256Gcm::new_from_slice(key).unwrap())),
        }
    }

    fn seal(&self, nonce: &[u8; NONCE_LEN], aad: &[u8], buffer: &mut [u8]) -> [u8; TAG_LEN] {
        #[allow(clippy::unwrap_used)]
        let tag = match self {
            Self::Aes128(cipher) => cipher
                .encrypt_inout_detached(&(*nonce).into(), aad, buffer.into())
                .unwrap()
                .into(),
            Self::Aes256(cipher) => cipher
                .encrypt_inout_detached(&(*nonce).into(), aad, buffer.into())
                .unwrap()
                .into(),
        };
        tag
    }

    fn open(
        &self,
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        buffer: &mut [u8],
        tag: &[u8; TAG_LEN],
    ) -> Result<(), aes_gcm::Error> {
        match self {
            Self::Aes128(cipher) => {
                cipher.decrypt_inout_detached(&(*nonce).into(), aad, buffer.into(), &(*tag).into())
            }
            Self::Aes256(cipher) => {
                cipher.decrypt_inout_detached(&(*nonce).into(), aad, buffer.into(), &(*tag).into())
            }
        }
    }
}

/// The 12-byte GCM nonce: a fixed field followed by an invocation counter that
/// increments (as one big-endian number) after every packet.
struct Nonce([u8; NONCE_LEN]);

impl Nonce {
    fn advance(&mut self) -> [u8; NONCE_LEN] {
        let current = self.0;
        let mut carry = 1;
        #[allow(clippy::indexing_slicing)] // length checked
        for i in (0..NONCE_LEN).rev() {
            let n = self.0[i] as u16 + carry;
            self.0[i] = n as u8;
            carry = n >> 8;
        }
        current
    }
}

impl super::Cipher for GcmCipher {
    fn key_len(&self) -> usize {
        self.0.key_len()
    }

    fn nonce_len(&self) -> usize {
        NONCE_LEN
    }

    fn make_opening_key(
        &self,
        k: &[u8],
        n: &[u8],
        _: &[u8],
        _: &dyn MacAlgorithm,
    ) -> Box<dyn super::OpeningKey + Send> {
        #[allow(clippy::unwrap_used)]
        Box::new(OpeningKey {
            aead: Aead::new(*self.0, k),
            nonce: Nonce(n.try_into().unwrap()),
        })
    }

    fn make_sealing_key(
        &self,
        k: &[u8],
        n: &[u8],
        _: &[u8],
        _: &dyn MacAlgorithm,
    ) -> Box<dyn super::SealingKey + Send> {
        #[allow(clippy::unwrap_used)]
        Box::new(SealingKey {
            aead: Aead::new(*self.0, k),
            nonce: Nonce(n.try_into().unwrap()),
        })
    }
}

pub struct OpeningKey {
    aead: Aead,
    nonce: Nonce,
}

pub struct SealingKey {
    aead: Aead,
    nonce: Nonce,
}

impl super::OpeningKey for OpeningKey {
    // HATOS: AEAD aligns the encrypted body without the length field.
    fn packet_alignment(&self) -> (usize, usize) { (16, 0) }

    fn decrypt_packet_length(
        &self,
        _sequence_number: u32,
        encrypted_packet_length: &[u8],
    ) -> [u8; 4] {
        // Fine because of self.packet_length_to_read_for_block_length()
        #[allow(clippy::unwrap_used, clippy::indexing_slicing)]
        encrypted_packet_length.try_into().unwrap()
    }

    fn tag_len(&self) -> usize {
        TAG_LEN
    }

    fn open<'a>(
        &mut self,
        _sequence_number: u32,
        ciphertext_and_tag: &'a mut [u8],
    ) -> Result<&'a [u8], Error> {
        if ciphertext_and_tag.len() < super::PACKET_LENGTH_LEN + TAG_LEN {
            return Err(Error::DecryptionError);
        }
        // Packet length is sent unencrypted and authenticated as associated data
        let (packet_length, rest) = ciphertext_and_tag.split_at_mut(super::PACKET_LENGTH_LEN);
        let (ciphertext, tag) = rest.split_at_mut(rest.len() - TAG_LEN);
        #[allow(clippy::unwrap_used)] // length checked
        let tag: [u8; TAG_LEN] = (&*tag).try_into().unwrap();
        let nonce = self.nonce.advance();

        self.aead
            .open(&nonce, packet_length, ciphertext, &tag)
            .map_err(|_| Error::DecryptionError)?;

        Ok(ciphertext)
    }
}

impl super::SealingKey for SealingKey {
    fn padding_length(&self, payload: &[u8]) -> usize {
        let block_size = 16;
        let extra_len = super::PACKET_LENGTH_LEN + super::PADDING_LENGTH_LEN;
        let padding_len = if payload.len() + extra_len <= super::MINIMUM_PACKET_LEN {
            super::MINIMUM_PACKET_LEN - payload.len() - super::PADDING_LENGTH_LEN
        } else {
            block_size - ((super::PADDING_LENGTH_LEN + payload.len()) % block_size)
        };
        if padding_len < super::PACKET_LENGTH_LEN {
            padding_len + block_size
        } else {
            padding_len
        }
    }

    fn fill_padding(&self, padding_out: &mut [u8]) {
        safe_rng().fill_bytes(padding_out);
    }

    fn tag_len(&self) -> usize {
        TAG_LEN
    }

    fn seal(
        &mut self,
        _sequence_number: u32,
        plaintext_in_ciphertext_out: &mut [u8],
        tag: &mut [u8],
    ) {
        // Packet length is sent unencrypted and authenticated as associated data
        let (packet_length, payload) =
            plaintext_in_ciphertext_out.split_at_mut(super::PACKET_LENGTH_LEN);
        let nonce = self.nonce.advance();
        let tag_out = self.aead.seal(&nonce, packet_length, payload);
        tag.clone_from_slice(&tag_out);
    }
}

/// HATOS: these tests compare the pure Rust implementation with `ring`, which is
/// a dev-dependency only and is never linked into a release build.
#[cfg(test)]
mod tests {
    use ring::aead as ring_aead;
    use ring::aead::BoundKey as _;

    use super::super::{OpeningKey as _, SealingKey as _};
    use super::*;

    /// ring's nonce sequence, copied from upstream russh.
    struct RingNonce([u8; NONCE_LEN]);

    impl ring_aead::NonceSequence for RingNonce {
        fn advance(&mut self) -> Result<ring_aead::Nonce, ring::error::Unspecified> {
            let previous = self.0;
            let mut carry = 1;
            for i in (0..NONCE_LEN).rev() {
                let n = self.0[i] as u16 + carry;
                self.0[i] = n as u8;
                carry = n >> 8;
            }
            Ok(ring_aead::Nonce::assume_unique_for_key(previous))
        }
    }

    fn cases() -> [(GcmAlgorithm, &'static ring_aead::Algorithm, usize); 2] {
        [
            (GcmAlgorithm::Aes128, &ring_aead::AES_128_GCM, 16),
            (GcmAlgorithm::Aes256, &ring_aead::AES_256_GCM, 32),
        ]
    }

    fn packet(len: usize) -> Vec<u8> {
        let mut p = (len as u32).to_be_bytes().to_vec();
        p.extend((0..len).map(|i| (i * 5 + 1) as u8));
        p
    }

    #[test]
    fn seals_and_opens_like_ring_across_nonce_increments() {
        for (algorithm, ring_algorithm, key_len) in cases() {
            let key: Vec<u8> = (0..key_len).map(|i| (i * 13 + 5) as u8).collect();
            // A nonce whose counter will carry across bytes after a few packets
            let iv = [1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0xff, 0xfe];
            let mut ours = SealingKey { aead: Aead::new(algorithm, &key), nonce: Nonce(iv) };
            let mut theirs = ring_aead::SealingKey::new(
                ring_aead::UnboundKey::new(ring_algorithm, &key).unwrap(),
                RingNonce(iv),
            );
            let mut opener = OpeningKey { aead: Aead::new(algorithm, &key), nonce: Nonce(iv) };

            for len in [1usize, 16, 17, 64, 1000, 5, 100] {
                let mut mine = packet(len);
                let mut reference = mine.clone();
                let mut my_tag = [0u8; TAG_LEN];
                ours.seal(0, &mut mine, &mut my_tag);
                let aad = [reference[0], reference[1], reference[2], reference[3]];
                let their_tag = theirs
                    .seal_in_place_separate_tag(ring_aead::Aad::from(aad), &mut reference[4..])
                    .unwrap();

                assert_eq!(mine, reference, "ciphertext differs ({key_len}-byte key, len {len})");
                assert_eq!(&my_tag[..], their_tag.as_ref(), "tag differs ({key_len}-byte key)");

                let mut wire = mine.clone();
                wire.extend_from_slice(&my_tag);
                assert_eq!(opener.open(0, &mut wire).unwrap(), &packet(len)[4..]);
            }
        }
    }

    #[test]
    fn rejects_tampering_and_short_packets() {
        let key = [7u8; 16];
        let mut sealer = SealingKey { aead: Aead::new(GcmAlgorithm::Aes128, &key), nonce: Nonce([0; 12]) };
        let mut sealed = packet(40);
        let mut tag = [0u8; TAG_LEN];
        sealer.seal(0, &mut sealed, &mut tag);
        sealed.extend_from_slice(&tag);

        for index in [0, 3, 4, 20, sealed.len() - 1] {
            let mut bad = sealed.clone();
            bad[index] ^= 1;
            let mut opener = OpeningKey { aead: Aead::new(GcmAlgorithm::Aes128, &key), nonce: Nonce([0; 12]) };
            assert!(opener.open(0, &mut bad).is_err(), "flipping byte {index} must fail");
        }
        let mut opener = OpeningKey { aead: Aead::new(GcmAlgorithm::Aes128, &key), nonce: Nonce([0; 12]) };
        assert!(opener.open(0, &mut [0u8; 19]).is_err());
    }
}
