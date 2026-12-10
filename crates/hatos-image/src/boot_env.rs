//! The raw `hatos-boot` environment of an A/B (`ab1`) card.
//!
//! `hatos-boot` keeps two redundant 16 KiB U-Boot-style environment copies in
//! the raw sectors below p1, at byte offsets `0x20000` and `0x80000`
//! (`kernel/crates/hatos-boot/src/{env,mmc_env}.rs`). A copy is
//! `[crc32 LE][generation u8][key=value\0 ... \0\0]` zero padded to 16 KiB, with
//! an IEEE CRC32 over everything after the generation byte. This module writes
//! the initial pair (`hatos_confirmed_slot=a`, no trial) and reads the pair
//! back for verification. The tests encode the same blocks with the kernel's own
//! `env.rs` (included by path) and require byte-identical results.

use std::{
    fs::File,
    io::{self},
    os::unix::fs::FileExt,
};

use crate::invalid;

/// Size of each environment copy (16 KiB).
pub const ENV_SIZE: usize = 16 * 1024;
/// Byte offsets of the primary and redundant copies.
pub const ENV_OFFSETS: [u64; 2] = [0x0002_0000, 0x0008_0000];
/// Generation byte of both initial copies. Equal and valid, so the selector
/// reads the primary and its first save goes to the redundant copy.
pub const INITIAL_GENERATION: u8 = 1;
/// The confirmed-slot key.
pub const KEY_CONFIRMED: &str = "hatos_confirmed_slot";
/// The trial-slot key.
pub const KEY_TRIAL_SLOT: &str = "hatos_trial_slot";
/// The trial-attempts-left key.
pub const KEY_TRIAL_LEFT: &str = "hatos_trial_left";

const MAX_ENTRIES: usize = 48;
const MAX_KEY: usize = 32;
const MAX_VALUE: usize = 192;

/// The variables of a freshly provisioned card, in the order they are stored:
/// slot A confirmed, no trial, `hatos_autoboot=1` so a card without a
/// serial console boots unattended (the default `bootdelay` of 2 s still lets a
/// console user interrupt it and reach `hatos-boot>`).
#[must_use]
pub fn initial_vars() -> Vec<(String, String)> {
    [
        ("kernel_addr_r", "0x00080000"),
        (KEY_CONFIRMED, "a"),
        (KEY_TRIAL_LEFT, "0"),
        ("hatos_autoboot", "1"),
        // The single layout's cmdline.txt selects the GUI target; hatos-boot
        // replaces the firmware command line, so carry that choice here.
        ("hatos_bootargs_extra", "hatos.target=graphical.target"),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect()
}

/// A decoded environment copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvCopy {
    /// The generation counter.
    pub generation: u8,
    /// The variables in stored order.
    pub vars: Vec<(String, String)>,
}

impl EnvCopy {
    /// The value of `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// IEEE 802.3 CRC32, as U-Boot and `hatos-boot` compute it.
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// Encode one copy.
///
/// # Errors
/// A key or value the kernel's store would refuse, too many entries, or a
/// payload that does not fit 16 KiB.
pub fn encode(generation: u8, vars: &[(String, String)]) -> io::Result<Vec<u8>> {
    if vars.len() > MAX_ENTRIES {
        return Err(invalid("too many boot environment variables"));
    }
    let mut block = vec![0_u8; ENV_SIZE];
    let mut pos = 5;
    for (key, value) in vars {
        let (kb, vb) = (key.as_bytes(), value.as_bytes());
        if kb.is_empty()
            || kb.len() > MAX_KEY
            || kb.contains(&b'=')
            || kb.contains(&0)
            || vb.len() > MAX_VALUE
            || vb.contains(&0)
        {
            return Err(invalid(format!("bad boot environment variable {key:?}")));
        }
        // The key, '=', the value, a NUL, and the final terminator.
        if pos + kb.len() + 1 + vb.len() + 1 + 1 > ENV_SIZE {
            return Err(invalid("boot environment does not fit 16 KiB"));
        }
        block[pos..pos + kb.len()].copy_from_slice(kb);
        pos += kb.len();
        block[pos] = b'=';
        pos += 1;
        block[pos..pos + vb.len()].copy_from_slice(vb);
        pos += vb.len() + 1;
    }
    block[4] = generation;
    let crc = crc32(&block[5..]);
    block[..4].copy_from_slice(&crc.to_le_bytes());
    Ok(block)
}

/// Decode one copy; `None` when the length or CRC is wrong or an entry is malformed.
#[must_use]
pub fn decode(block: &[u8]) -> Option<EnvCopy> {
    if block.len() != ENV_SIZE {
        return None;
    }
    let stored = u32::from_le_bytes(block[..4].try_into().ok()?);
    if stored != crc32(&block[5..]) {
        return None;
    }
    let mut vars = Vec::new();
    let mut rest = &block[5..];
    while rest.first().is_some_and(|b| *b != 0) {
        let end = rest.iter().position(|b| *b == 0)?;
        let (key, value) = std::str::from_utf8(&rest[..end]).ok()?.split_once('=')?;
        vars.push((key.to_owned(), value.to_owned()));
        rest = &rest[end + 1..];
    }
    Some(EnvCopy {
        generation: block[4],
        vars,
    })
}

/// The newer of two copies under U-Boot's modular 8-bit counter order
/// (the primary on a tie), exactly as `EnvStore::load_redundant` picks.
#[must_use]
pub fn select(primary: Option<EnvCopy>, redundant: Option<EnvCopy>) -> Option<EnvCopy> {
    match (primary, redundant) {
        (Some(p), Some(r)) => {
            let diff = r.generation.wrapping_sub(p.generation);
            if diff != 0 && diff < 128 {
                Some(r)
            } else {
                Some(p)
            }
        }
        (one, other) => one.or(other),
    }
}

/// Write the initial pair into `file`.
///
/// # Errors
/// An I/O error.
pub fn write_initial(file: &File) -> io::Result<()> {
    write_vars(file, &initial_vars())
}

pub(crate) fn write_initial_ab2(file: &File) -> io::Result<()> {
    let mut vars = initial_vars();
    vars.push(("hatos_layout".into(), "ab2".into()));
    write_vars(file, &vars)
}

fn write_vars(file: &File, vars: &[(String, String)]) -> io::Result<()> {
    let block = encode(INITIAL_GENERATION, vars)?;
    for offset in ENV_OFFSETS {
        file.write_all_at(&block, offset)?;
    }
    Ok(())
}

/// Read both copies from `file` (a device or an image) and select one.
///
/// # Errors
/// An I/O error; unreadable or invalid copies are `None`, not errors.
pub fn read_selected(file: &File) -> io::Result<Option<EnvCopy>> {
    let mut copies = [None, None];
    for (copy, offset) in copies.iter_mut().zip(ENV_OFFSETS) {
        let mut block = vec![0_u8; ENV_SIZE];
        file.read_exact_at(&mut block, offset)?;
        *copy = decode(&block);
    }
    let [primary, redundant] = copies;
    Ok(select(primary, redundant))
}

/// Check that `file` holds a usable A/B environment: at least one valid copy
/// that names slot `a` or `b` as confirmed. The check does not require the
/// initial values, because the guest changes the environment during updates.
///
/// # Errors
/// An I/O error or the first problem found.
pub fn check_usable(file: &File) -> io::Result<EnvCopy> {
    let env = read_selected(file)?
        .ok_or_else(|| invalid("no valid hatos-boot environment copy at 0x20000 or 0x80000"))?;
    match env.get(KEY_CONFIRMED) {
        Some("a" | "b") => Ok(env),
        other => Err(invalid(format!(
            "hatos-boot environment {KEY_CONFIRMED} is {other:?}, not a or b"
        ))),
    }
}

/// The kernel's own store, compiled into the test binary so the tests can
/// compare encodings with it. Its own tests run too.
#[cfg(test)]
#[allow(
    dead_code,
    reason = "only the cross-tests use part of the kernel module"
)]
#[path = "../../../kernel/crates/hatos-boot/src/env.rs"]
mod kernel_env;

#[cfg(test)]
mod tests {
    use super::{kernel_env, *};

    fn pairs(vars: &[(&str, &str)]) -> Vec<(String, String)> {
        vars.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn crc_matches_the_standard_check_value_and_the_kernel() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b"123456789"), kernel_env::crc32_ieee(b"123456789"));
    }

    #[test]
    fn initial_block_is_byte_identical_to_the_kernel_encoding() {
        let vars = initial_vars();
        let mut store = kernel_env::EnvStore::new();
        for (k, v) in &vars {
            store.set(k, v).unwrap();
        }
        // The kernel increments the generation on encode: 0 -> 1.
        let mut kernel_block = vec![0_u8; ENV_SIZE];
        store.encode(&mut kernel_block, true).unwrap();
        assert_eq!(kernel_block[4], INITIAL_GENERATION);
        assert_eq!(encode(INITIAL_GENERATION, &vars).unwrap(), kernel_block);
    }

    #[test]
    fn blocks_the_kernel_writes_decode_here_and_the_reverse() {
        let mut store = kernel_env::EnvStore::new();
        store.set(KEY_CONFIRMED, "b").unwrap();
        store.set(KEY_TRIAL_SLOT, "a").unwrap();
        store.set(KEY_TRIAL_LEFT, "1").unwrap();
        let mut block = vec![0_u8; ENV_SIZE];
        store.encode(&mut block, true).unwrap();
        let copy = decode(&block).unwrap();
        assert_eq!(copy.generation, 1);
        assert_eq!(copy.get(KEY_CONFIRMED), Some("b"));
        assert_eq!(copy.get(KEY_TRIAL_SLOT), Some("a"));
        assert_eq!(copy.vars.len(), 3);

        let ours = encode(7, &initial_vars()).unwrap();
        let theirs = kernel_env::EnvStore::decode(&ours, true).unwrap();
        assert_eq!(theirs.flags(), 7);
        assert_eq!(theirs.get(KEY_CONFIRMED), Some("a"));
        assert_eq!(theirs.get("hatos_autoboot"), Some("1"));
    }

    #[test]
    fn the_kernel_selects_the_same_copy_this_module_does() {
        let older = encode(0xff, &pairs(&[(KEY_CONFIRMED, "a")])).unwrap();
        let newer = encode(0x00, &pairs(&[(KEY_CONFIRMED, "b")])).unwrap();
        let (kernel, which) = kernel_env::EnvStore::load_redundant(&older, &newer).unwrap();
        assert_eq!(which, kernel_env::ActiveCopy::Redundant);
        let ours = select(decode(&older), decode(&newer)).unwrap();
        assert_eq!(ours.get(KEY_CONFIRMED), kernel.get(KEY_CONFIRMED));
        // A tie picks the primary on both sides.
        let tie = select(decode(&older), decode(&older)).unwrap();
        assert_eq!(tie.generation, 0xff);
    }

    #[test]
    fn offsets_and_size_match_the_kernel_source() {
        let source = include_str!("../../../kernel/crates/hatos-boot/src/mmc_env.rs");
        for (name, value) in [
            ("ENV_PRIMARY_OFFSET: u64", "0x0002_0000"),
            ("ENV_REDUNDANT_OFFSET: u64", "0x0008_0000"),
            ("ENV_SIZE: usize", "16 * 1024"),
        ] {
            assert!(
                source.contains(&format!("pub const {name} = {value};")),
                "kernel constant {name} changed"
            );
        }
        assert_eq!(ENV_OFFSETS, [0x2_0000, 0x8_0000]);
        assert_eq!(ENV_SIZE, 16 * 1024);
    }

    #[test]
    fn keys_match_the_kernel_source() {
        let source = include_str!("../../../kernel/crates/hatos-boot/src/boot.rs");
        for (name, key) in [
            ("ENV_CONFIRMED_SLOT", KEY_CONFIRMED),
            ("ENV_TRIAL_SLOT", KEY_TRIAL_SLOT),
            ("ENV_TRIAL_LEFT", KEY_TRIAL_LEFT),
        ] {
            assert!(source.contains(&format!("pub const {name}: &str = \"{key}\";")));
        }
    }

    #[test]
    fn corruption_and_bad_input_are_rejected() {
        let mut block = encode(1, &initial_vars()).unwrap();
        assert!(decode(&block).is_some());
        block[20] ^= 1;
        assert!(decode(&block).is_none());
        assert!(decode(&block[..ENV_SIZE - 1]).is_none());
        assert!(encode(1, &pairs(&[("", "x")])).is_err());
        assert!(encode(1, &pairs(&[("a=b", "x")])).is_err());
        assert!(encode(1, &pairs(&[("k", "a\0b")])).is_err());
        assert!(encode(1, &pairs(&[("k", &"v".repeat(193))])).is_err());
        assert!(encode(1, &pairs(&[(&"k".repeat(33), "v")])).is_err());
        let many: Vec<_> = (0..49).map(|i| (format!("k{i}"), "v".to_owned())).collect();
        assert!(encode(1, &many).is_err());
    }

    #[test]
    fn writes_both_copies_and_reads_them_back() {
        let file = tempfile::tempfile().unwrap();
        file.set_len(1 << 20).unwrap();
        assert!(read_selected(&file).unwrap().is_none());
        write_initial(&file).unwrap();
        let env = check_usable(&file).unwrap();
        assert_eq!(env.generation, INITIAL_GENERATION);
        assert_eq!(env.get(KEY_CONFIRMED), Some("a"));
        assert_eq!(env.get(KEY_TRIAL_SLOT), None);
        assert_eq!(env.get(KEY_TRIAL_LEFT), Some("0"));
        // One torn copy still leaves a usable environment.
        file.write_all_at(&[0xff; 64], ENV_OFFSETS[0] + 8).unwrap();
        assert!(check_usable(&file).is_ok());
        file.write_all_at(&[0xff; 64], ENV_OFFSETS[1] + 8).unwrap();
        assert!(check_usable(&file).is_err());
    }

    #[test]
    fn an_unknown_confirmed_slot_is_not_usable() {
        let file = tempfile::tempfile().unwrap();
        file.set_len(1 << 20).unwrap();
        let block = encode(1, &pairs(&[(KEY_CONFIRMED, "c")])).unwrap();
        file.write_all_at(&block, ENV_OFFSETS[0]).unwrap();
        assert!(check_usable(&file).is_err());
    }
}
