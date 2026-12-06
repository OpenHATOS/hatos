//! Pure-Rust `#![no_std]` Flattened Image Tree (FIT / `.itb`) parser and SHA-256 verifier.
//!
//! Reimplements U-Boot's `boot/image-fit.c` verified-boot path with zero C/OpenSSL
//! dependencies: parses `/configurations/<cfg>` and `/images/<name>` from an FDT
//! container and verifies `hash-1` (`algo = "sha256"`) digests using FIPS 180-4 SHA-256.

extern crate alloc;

use alloc::{format, vec::Vec};

use crate::fdt_edit::{FdtEditor, FdtError};

/// Errors returned while parsing or verifying a FIT (`.itb`) container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitError {
    /// Underlying FDT container could not be parsed.
    Fdt(FdtError),
    /// No configuration name was given and `/configurations/default` is absent.
    MissingConfig,
    /// Selected configuration does not specify a `kernel` image.
    MissingKernelRef,
    /// Referenced image node has no `data` property.
    MissingImageData,
    /// Required `hash-1` (`sha256`) node or 32-byte `value` is missing.
    MissingHash,
    /// Hash algorithm is not `"sha256"`.
    UnsupportedAlgo,
    /// Computed SHA-256 digest does not match the FIT `hash-1/value`.
    HashMismatch,
}

/// Verified payloads extracted from a FIT (`.itb`) image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedFit {
    /// Verified kernel `Image` bytes.
    pub kernel_data: Vec<u8>,
    /// Optional load address from `/images/<kernel>/load`.
    pub kernel_load: Option<u64>,
    /// Optional verified FDT bytes if the configuration specifies `fdt`.
    pub fdt_data: Option<Vec<u8>>,
    /// Verified SHA-256 digest of `kernel_data`.
    pub kernel_sha256: [u8; 32],
}

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

fn compress_block(state: &mut [u32; 8], chunk: &[u8; 64]) {
    let mut schedule = [0u32; 64];
    for (slot, word) in schedule[..16].iter_mut().zip(chunk.as_chunks::<4>().0) {
        *slot = u32::from_be_bytes(*word);
    }
    for i in 16..64 {
        let s0 = schedule[i - 15].rotate_right(7)
            ^ schedule[i - 15].rotate_right(18)
            ^ (schedule[i - 15] >> 3);
        let s1 = schedule[i - 2].rotate_right(17)
            ^ schedule[i - 2].rotate_right(19)
            ^ (schedule[i - 2] >> 10);
        schedule[i] = schedule[i - 16]
            .wrapping_add(s0)
            .wrapping_add(schedule[i - 7])
            .wrapping_add(s1);
    }

    let [
        mut r0,
        mut r1,
        mut r2,
        mut r3,
        mut r4,
        mut r5,
        mut r6,
        mut r7,
    ] = *state;
    for i in 0..64 {
        let s1 = r4.rotate_right(6) ^ r4.rotate_right(11) ^ r4.rotate_right(25);
        let ch = (r4 & r5) ^ ((!r4) & r6);
        let temp1 = r7
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(schedule[i]);
        let s0 = r0.rotate_right(2) ^ r0.rotate_right(13) ^ r0.rotate_right(22);
        let maj = (r0 & r1) ^ (r0 & r2) ^ (r1 & r2);
        let temp2 = s0.wrapping_add(maj);

        r7 = r6;
        r6 = r5;
        r5 = r4;
        r4 = r3.wrapping_add(temp1);
        r3 = r2;
        r2 = r1;
        r1 = r0;
        r0 = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(r0);
    state[1] = state[1].wrapping_add(r1);
    state[2] = state[2].wrapping_add(r2);
    state[3] = state[3].wrapping_add(r3);
    state[4] = state[4].wrapping_add(r4);
    state[5] = state[5].wrapping_add(r5);
    state[6] = state[6].wrapping_add(r6);
    state[7] = state[7].wrapping_add(r7);
}

/// Compute the FIPS 180-4 SHA-256 digest of `data`.
#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        compress_block(&mut state, chunk);
    }

    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn ct_eq_32(a: &[u8; 32], b: &[u8]) -> bool {
    if b.len() != 32 {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn prop_cstr<'a>(editor: &'a FdtEditor, path: &str, prop: &str) -> Option<&'a str> {
    let raw = editor.get_prop(path, prop)?;
    let trimmed = raw.strip_suffix(&[0]).unwrap_or(raw);
    core::str::from_utf8(trimmed).ok()
}

fn prop_u64_be(editor: &FdtEditor, path: &str, prop: &str) -> Option<u64> {
    let raw = editor.get_prop(path, prop)?;
    match raw.len() {
        4 => Some(u64::from(u32::from_be_bytes([
            raw[0], raw[1], raw[2], raw[3],
        ]))),
        8 => Some(u64::from_be_bytes([
            raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        ])),
        _ => None,
    }
}

struct VerifiedNode {
    data: Vec<u8>,
    load: Option<u64>,
    digest: [u8; 32],
}

fn verify_image_node(
    editor: &FdtEditor,
    image_name: &str,
    require_hash: bool,
) -> Result<VerifiedNode, FitError> {
    let img_path = format!("/images/{image_name}");
    let data = editor
        .get_prop(&img_path, "data")
        .ok_or(FitError::MissingImageData)?;
    let load = prop_u64_be(editor, &img_path, "load");
    let digest = sha256(data);

    let hash_path = format!("{img_path}/hash-1");
    if let Some(algo) = prop_cstr(editor, &hash_path, "algo") {
        if algo != "sha256" {
            return Err(FitError::UnsupportedAlgo);
        }
        let expected = editor
            .get_prop(&hash_path, "value")
            .ok_or(FitError::MissingHash)?;
        if !ct_eq_32(&digest, expected) {
            return Err(FitError::HashMismatch);
        }
    } else if require_hash {
        return Err(FitError::MissingHash);
    }

    Ok(VerifiedNode {
        data: data.to_vec(),
        load,
        digest,
    })
}

/// Parse and verify a FIT (`.itb`) container blob.
///
/// Selects `config_name` (or `/configurations/default` when `None`), verifies the
/// referenced kernel (and optional `fdt`) image `hash-1` SHA-256 digests, and
/// returns the verified payloads.
///
/// # Errors
///
/// Returns [`FitError`] if the container is malformed, missing a required hash,
/// or fails SHA-256 verification.
pub fn verify_fit_image(
    blob: &[u8],
    config_name: Option<&str>,
    require_hash: bool,
) -> Result<VerifiedFit, FitError> {
    let editor = FdtEditor::from_blob(blob).map_err(FitError::Fdt)?;
    let cfg_name = match config_name {
        Some(name) => name,
        None => prop_cstr(&editor, "/configurations", "default").ok_or(FitError::MissingConfig)?,
    };
    let cfg_path = format!("/configurations/{cfg_name}");
    let kernel_ref = prop_cstr(&editor, &cfg_path, "kernel").ok_or(FitError::MissingKernelRef)?;

    let kernel = verify_image_node(&editor, kernel_ref, require_hash)?;

    let fdt_data = if let Some(fdt_ref) = prop_cstr(&editor, &cfg_path, "fdt") {
        let fdt_node = verify_image_node(&editor, fdt_ref, require_hash)?;
        Some(fdt_node.data)
    } else {
        None
    };

    Ok(VerifiedFit {
        kernel_data: kernel.data,
        kernel_load: kernel.load,
        fdt_data,
        kernel_sha256: kernel.digest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn hex(bytes: &[u8]) -> alloc::string::String {
        let mut s = alloc::string::String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            use core::fmt::Write;
            let _ = write!(s, "{b:02x}");
        }
        s
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn verifies_real_dtc_fit_image_and_rejects_tampered_bytes() {
        let payload = b"HATOS-FIT-VERIFIED-KERNEL-IMAGE";
        let digest = sha256(payload);
        let hex_bytes = digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        let payload_hex = payload
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");

        let its = format!(
            r#"/dts-v1/;
/ {{
    description = "HATOS FIT test";
    #address-cells = <1>;
    images {{
        kernel-1 {{
            description = "HATOS kernel";
            data = [{payload_hex}];
            type = "kernel";
            arch = "arm64";
            load = <0x00080000>;
            hash-1 {{
                algo = "sha256";
                value = [{hex_bytes}];
            }};
        }};
    }};
    configurations {{
        default = "conf-1";
        conf-1 {{
            kernel = "kernel-1";
        }};
    }};
}};
"#
        );

        let tmp = std::env::temp_dir().join(format!("hatos-fit-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("mkdir");
        let its_path = tmp.join("test.its");
        let itb_path = tmp.join("test.itb");
        std::fs::write(&its_path, its).expect("write its");

        let status = Command::new("dtc")
            .args(["-q", "-I", "dts", "-O", "dtb", "-o"])
            .arg(&itb_path)
            .arg(&its_path)
            .status()
            .expect("run dtc");
        assert!(status.success(), "dtc failed on FIT .its");
        let mut itb = std::fs::read(&itb_path).expect("read itb");
        let _ = std::fs::remove_dir_all(&tmp);

        let verified = verify_fit_image(&itb, None, true).expect("valid FIT");
        assert_eq!(verified.kernel_data, payload);
        assert_eq!(verified.kernel_load, Some(0x0008_0000));
        assert_eq!(verified.kernel_sha256, digest);

        // Flip 1 bit inside the embedded kernel payload -> must fail with HashMismatch!
        let needle_pos = itb
            .windows(payload.len())
            .position(|w| w == payload)
            .expect("find payload in itb");
        itb[needle_pos + 3] ^= 0x01;
        assert_eq!(
            verify_fit_image(&itb, None, true),
            Err(FitError::HashMismatch)
        );
    }
}
