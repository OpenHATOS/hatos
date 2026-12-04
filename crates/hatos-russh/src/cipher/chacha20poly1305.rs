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

//! `chacha20-poly1305@openssh.com` on the RustCrypto `chacha20` and `poly1305`
//! crates, as specified in OpenSSH's PROTOCOL.chacha20poly1305.
//!
//! HATOS: upstream implements this with `ring` or `aws-lc-rs`, both of which
//! compile C or assembly. This file is replaced with a pure Rust version. See
//! `HATOS-CHANGES.md`.
//!
//! The 64-byte key holds `K_2` (the first 32 bytes, for the payload) and `K_1`
//! (the last 32 bytes, for the packet length). Each packet uses the 64-bit
//! sequence number as the ChaCha20 nonce. The one-time Poly1305 key is the first
//! 32 bytes of the `K_2` keystream (block counter 0), the payload is encrypted
//! from block counter 1, and the tag covers the encrypted length and payload.

use chacha20::{ChaCha20Legacy, LegacyNonce};
use cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
use poly1305::{Poly1305, universal_hash::{Key as PolyKey, KeyInit}};
use subtle::ConstantTimeEq;

use super::super::Error;
use crate::mac::MacAlgorithm;

const KEY_LEN: usize = 64;
const TAG_LEN: usize = 16;
const PACKET_LENGTH_LEN: usize = 4;
/// Bytes in one ChaCha20 block: the payload keystream starts at block 1.
const BLOCK_LEN: u64 = 64;

pub struct SshChacha20Poly1305Cipher {}

impl super::Cipher for SshChacha20Poly1305Cipher {
    fn key_len(&self) -> usize {
        KEY_LEN
    }

    fn make_opening_key(
        &self,
        k: &[u8],
        _: &[u8],
        _: &[u8],
        _: &dyn MacAlgorithm,
    ) -> Box<dyn super::OpeningKey + Send> {
        Box::new(OpeningKey(Keys::new(k)))
    }

    fn make_sealing_key(
        &self,
        k: &[u8],
        _: &[u8],
        _: &[u8],
        _: &dyn MacAlgorithm,
    ) -> Box<dyn super::SealingKey + Send> {
        Box::new(SealingKey(Keys::new(k)))
    }
}

struct Keys {
    /// `K_2`: payload encryption and the Poly1305 key
    main: [u8; 32],
    /// `K_1`: packet length encryption
    header: [u8; 32],
}

impl Keys {
    #[allow(clippy::unwrap_used, clippy::indexing_slicing)]
    fn new(key: &[u8]) -> Self {
        let key: &[u8; KEY_LEN] = key.try_into().unwrap();
        Self {
            main: key[..32].try_into().unwrap(),
            header: key[32..].try_into().unwrap(),
        }
    }

    fn nonce(sequence_number: u32) -> LegacyNonce {
        let mut nonce = [0u8; 8];
        #[allow(clippy::indexing_slicing)]
        nonce[4..].copy_from_slice(&sequence_number.to_be_bytes());
        nonce.into()
    }

    fn decrypt_packet_length(&self, sequence_number: u32, encrypted: [u8; 4]) -> [u8; 4] {
        let mut length = encrypted;
        let mut cipher = ChaCha20Legacy::new(&self.header.into(), &Self::nonce(sequence_number));
        cipher.apply_keystream(&mut length);
        length
    }

    /// The payload cipher, positioned at block 1, and the Poly1305 key.
    fn payload_cipher(&self, sequence_number: u32) -> (ChaCha20Legacy, Poly1305) {
        let mut cipher = ChaCha20Legacy::new(&self.main.into(), &Self::nonce(sequence_number));
        let mut poly_key = [0u8; 32];
        cipher.apply_keystream(&mut poly_key);
        cipher.seek(BLOCK_LEN);
        (cipher, Poly1305::new(&PolyKey::<Poly1305>::from(poly_key)))
    }
}

pub struct OpeningKey(Keys);

pub struct SealingKey(Keys);

impl super::OpeningKey for OpeningKey {
    // HATOS: AEAD aligns the encrypted body without the length field.
    fn packet_alignment(&self) -> (usize, usize) { (8, 0) }

    fn decrypt_packet_length(
        &self,
        sequence_number: u32,
        encrypted_packet_length: &[u8],
    ) -> [u8; 4] {
        self.0.decrypt_packet_length(
            sequence_number,
            #[allow(clippy::unwrap_used)]
            encrypted_packet_length.try_into().unwrap(),
        )
    }

    fn tag_len(&self) -> usize {
        TAG_LEN
    }

    fn open<'a>(
        &mut self,
        sequence_number: u32,
        ciphertext_and_tag: &'a mut [u8],
    ) -> Result<&'a [u8], Error> {
        if ciphertext_and_tag.len() < PACKET_LENGTH_LEN + TAG_LEN {
            return Err(Error::DecryptionError);
        }
        let ciphertext_len = ciphertext_and_tag.len() - TAG_LEN;
        let (encrypted, tag) = ciphertext_and_tag.split_at_mut(ciphertext_len);

        let (mut cipher, poly) = self.0.payload_cipher(sequence_number);
        // The tag covers the encrypted length and the encrypted payload
        let expected = poly.compute_unpadded(encrypted);
        if !bool::from(expected.as_slice().ct_eq(tag)) {
            return Err(Error::DecryptionError);
        }

        #[allow(clippy::indexing_slicing)] // length checked
        let payload = &mut encrypted[PACKET_LENGTH_LEN..];
        cipher.apply_keystream(payload);
        Ok(payload)
    }
}

impl super::SealingKey for SealingKey {
    fn padding_length(&self, payload: &[u8]) -> usize {
        let block_size = 8;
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

    // As explained in "SSH via CTR mode with stateful decryption" in
    // https://openvpn.net/papers/ssh-security.pdf, the padding doesn't need to
    // be random because we're doing stateful counter-mode encryption. Use
    // fixed padding to avoid PRNG overhead.
    fn fill_padding(&self, padding_out: &mut [u8]) {
        for padding_byte in padding_out {
            *padding_byte = 0;
        }
    }

    fn tag_len(&self) -> usize {
        TAG_LEN
    }

    fn seal(
        &mut self,
        sequence_number: u32,
        plaintext_in_ciphertext_out: &mut [u8],
        tag: &mut [u8],
    ) {
        let (mut cipher, poly) = self.0.payload_cipher(sequence_number);
        let mut header = ChaCha20Legacy::new(&self.0.header.into(), &Keys::nonce(sequence_number));

        let (length, payload) = plaintext_in_ciphertext_out.split_at_mut(PACKET_LENGTH_LEN);
        header.apply_keystream(length);
        cipher.apply_keystream(payload);

        let computed = poly.compute_unpadded(plaintext_in_ciphertext_out);
        tag.clone_from_slice(computed.as_slice());
    }
}

/// HATOS: these tests compare the pure Rust implementation with `ring`, which is
/// a dev-dependency only and is never linked into a release build.
#[cfg(test)]
mod tests {
    use ring::aead::chacha20_poly1305_openssh as ring_ssh;

    use super::super::{OpeningKey as _, SealingKey as _};
    use super::*;

    fn key(seed: u8) -> [u8; KEY_LEN] {
        std::array::from_fn(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
    }

    fn packet(len: usize) -> Vec<u8> {
        // packet_length (the payload length), then the payload
        let mut p = (len as u32).to_be_bytes().to_vec();
        p.extend((0..len).map(|i| (i * 7 + 3) as u8));
        p
    }

    // HATOS: Reject authenticated malformed transport frames before accounting.
    #[tokio::test]
    async fn read_rejects_short_frames_and_invalid_padding() {
        for (len, padding) in [(1usize, 0u8), (5, 4), (16, 3), (16, 16)] {
            let k = key(9);
            let mut plain = (len as u32).to_be_bytes().to_vec();
            plain.resize(4 + len, 0);
            plain[4] = padding;
            let mut tag = [0; TAG_LEN];
            SealingKey(Keys::new(&k)).seal(0, &mut plain, &mut tag);
            plain.extend_from_slice(&tag);
            let mut buffer = crate::sshbuffer::SSHBuffer::new();
            let result = super::super::read(&mut &plain[..], &mut buffer, &mut OpeningKey(Keys::new(&k))).await;
            assert!(result.is_err());
            assert_eq!(buffer.seqn.0, 0);
            assert_eq!(buffer.bytes, 0);
        }
    }

    #[test]
    fn seals_exactly_like_ring() {
        for seq in [0u32, 1, 255, 0x0102_0304, u32::MAX] {
            for len in [1usize, 15, 16, 17, 63, 64, 65, 100, 1000] {
                let k = key(len as u8);
                let mut ours = packet(len);
                let mut theirs = ours.clone();
                let mut our_tag = [0u8; TAG_LEN];
                let mut their_tag = [0u8; TAG_LEN];

                SealingKey(Keys::new(&k)).seal(seq, &mut ours, &mut our_tag);
                ring_ssh::SealingKey::new(&k).seal_in_place(seq, &mut theirs, &mut their_tag);

                assert_eq!(ours, theirs, "ciphertext differs for seq {seq}, len {len}");
                assert_eq!(our_tag, their_tag, "tag differs for seq {seq}, len {len}");
            }
        }
    }

    #[test]
    fn opens_what_ring_seals_and_decrypts_the_length() {
        for seq in [0u32, 7, u32::MAX] {
            for len in [1usize, 16, 100, 1000] {
                let k = key(9);
                let plain = packet(len);
                let mut sealed = plain.clone();
                let mut tag = [0u8; TAG_LEN];
                ring_ssh::SealingKey::new(&k).seal_in_place(seq, &mut sealed, &mut tag);

                let opening = OpeningKey(Keys::new(&k));
                let mut length = [0u8; 4];
                length.copy_from_slice(&sealed[..4]);
                assert_eq!(
                    opening.decrypt_packet_length(seq, &length),
                    ring_ssh::OpeningKey::new(&k).decrypt_packet_length(seq, length),
                );
                assert_eq!(opening.decrypt_packet_length(seq, &length), plain[..4]);

                let mut wire = sealed.clone();
                wire.extend_from_slice(&tag);
                let mut opening = OpeningKey(Keys::new(&k));
                assert_eq!(opening.open(seq, &mut wire).unwrap(), &plain[4..]);
            }
        }
    }

    #[test]
    fn rejects_tampering_and_short_packets() {
        let k = key(1);
        let mut sealed = packet(40);
        let mut tag = [0u8; TAG_LEN];
        SealingKey(Keys::new(&k)).seal(5, &mut sealed, &mut tag);
        sealed.extend_from_slice(&tag);

        for index in [0, 3, 4, 20, sealed.len() - 1] {
            let mut bad = sealed.clone();
            bad[index] ^= 1;
            assert!(
                OpeningKey(Keys::new(&k)).open(5, &mut bad).is_err(),
                "flipping byte {index} must fail"
            );
        }
        let mut wrong_seq = sealed.clone();
        assert!(OpeningKey(Keys::new(&k)).open(6, &mut wrong_seq).is_err());
        assert!(OpeningKey(Keys::new(&k)).open(5, &mut [0u8; 19]).is_err());
        assert!(OpeningKey(Keys::new(&k)).open(5, &mut sealed.clone()).is_ok());
    }
}
