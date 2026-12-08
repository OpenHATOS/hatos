//! Cross-tests proving `hatos_release::env` is byte-compatible with the boot
//! selector's `kernel/crates/hatos-boot/src/env.rs`, which is compiled here
//! unmodified as `kernel_env`.

#[allow(clippy::all, clippy::pedantic, dead_code, unused)]
#[path = "../../../kernel/crates/hatos-boot/src/env.rs"]
mod kernel_env;

use hatos_release::env as user_env;

const PAIRS: &[(&str, &str)] = &[
    ("hatos_confirmed_slot", "a"),
    ("hatos_trial_slot", "b"),
    ("hatos_trial_left", "1"),
    (
        "hatos_staged_digest",
        "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
    ),
    ("bootcmd", "run hatos_boot"),
];

fn kernel_env_with(pairs: &[(&str, &str)], flags_start: u8) -> kernel_env::EnvStore {
    let mut env = kernel_env::EnvStore::new();
    for (k, v) in pairs {
        env.set(k, v).unwrap();
    }
    // Reach the requested generation through real encodes.
    let mut scratch = vec![0_u8; 16 * 1024];
    for _ in 0..flags_start {
        env.encode(&mut scratch, true).unwrap();
    }
    env
}

fn user_env_with(pairs: &[(&str, &str)], flags_start: u8) -> user_env::EnvStore {
    let mut env = user_env::EnvStore::new();
    for (k, v) in pairs {
        env.set(k, v).unwrap();
    }
    let mut scratch = vec![0_u8; 16 * 1024];
    for _ in 0..flags_start {
        env.encode(&mut scratch, true).unwrap();
    }
    env
}

#[test]
fn encodings_are_byte_identical_for_both_block_kinds() {
    for redundant in [true, false] {
        for size in [192_usize, 256, 16 * 1024] {
            for start in [0_u8, 1, 254, 255] {
                let mut k = kernel_env_with(PAIRS, start);
                let mut u = user_env_with(PAIRS, start);
                let mut kb = vec![0xee_u8; size];
                let mut ub = vec![0x11_u8; size];
                k.encode(&mut kb, redundant).unwrap();
                u.encode(&mut ub, redundant).unwrap();
                assert_eq!(kb, ub, "size {size} redundant {redundant} start {start}");
                assert_eq!(k.flags(), u.flags());
            }
        }
    }
}

#[test]
fn both_decoders_agree_on_each_others_blocks() {
    let mut k = kernel_env_with(PAIRS, 3);
    let mut block = vec![0_u8; 16 * 1024];
    k.encode(&mut block, true).unwrap();
    let u = user_env::EnvStore::decode(&block, true).unwrap();
    let k2 = kernel_env::EnvStore::decode(&block, true).unwrap();
    assert_eq!(u.flags(), k2.flags());
    assert_eq!(u.len(), k2.len());
    for (key, val) in k2.iter() {
        assert_eq!(u.get(key), Some(val));
    }
}

#[test]
fn redundant_arbitration_matches_including_wraparound_and_torn_copies() {
    let mut base = user_env_with(&[("slot", "a")], 254);
    let mut older = vec![0_u8; 16 * 1024];
    base.encode(&mut older, true).unwrap(); // 255
    base.set("slot", "b").unwrap();
    let mut newer = vec![0_u8; 16 * 1024];
    base.encode(&mut newer, true).unwrap(); // 0 (wrapped)

    for (p, r) in [(&older, &newer), (&newer, &older), (&older, &older)] {
        let (ue, uw) = user_env::EnvStore::load_redundant(p, r).unwrap();
        let (ke, kw) = kernel_env::EnvStore::load_redundant(p, r).unwrap();
        assert_eq!(ue.get("slot"), ke.get("slot"));
        assert_eq!(
            matches!(uw, user_env::ActiveCopy::Primary),
            matches!(kw, kernel_env::ActiveCopy::Primary)
        );
    }

    let mut torn = newer.clone();
    torn[100] ^= 0xff;
    let (ue, _) = user_env::EnvStore::load_redundant(&torn, &older).unwrap();
    let (ke, _) = kernel_env::EnvStore::load_redundant(&torn, &older).unwrap();
    assert_eq!(ue.get("slot"), Some("a"));
    assert_eq!(ke.get("slot"), Some("a"));
    assert!(user_env::EnvStore::load_redundant(&torn, &torn).is_err());
    assert!(kernel_env::EnvStore::load_redundant(&torn, &torn).is_err());
}

#[test]
fn limits_match() {
    assert_eq!(user_env::MAX_ENV_ENTRIES, kernel_env::MAX_ENV_ENTRIES);
    assert_eq!(user_env::MAX_KEY_LEN, kernel_env::MAX_KEY_LEN);
    assert_eq!(user_env::MAX_VAL_LEN, kernel_env::MAX_VAL_LEN);
    let long_key = "k".repeat(33);
    let long_val = "v".repeat(193);
    assert!(user_env::EnvStore::new().set(&long_key, "x").is_err());
    assert!(kernel_env::EnvStore::new().set(&long_key, "x").is_err());
    assert!(user_env::EnvStore::new().set("k", &long_val).is_err());
    assert!(kernel_env::EnvStore::new().set("k", &long_val).is_err());
}

/// A fixed vector so a change to either implementation is caught even if both
/// drift together: one variable, redundant block, generation 1, 24 bytes.
#[test]
fn golden_vector() {
    let mut env = user_env::EnvStore::new();
    env.set("a", "b").unwrap();
    let mut block = [0_u8; 24];
    env.encode(&mut block, true).unwrap();
    let payload = &block[5..];
    assert_eq!(&payload[..4], b"a=b\0");
    assert!(payload[4..].iter().all(|b| *b == 0));
    assert_eq!(block[4], 1);
    let crc = user_env::crc32_ieee(payload);
    assert_eq!(&block[..4], &crc.to_le_bytes());
    // CRC of "a=b\0" followed by 15 zero bytes, computed independently with
    // zlib.crc32 (IEEE 802.3, init and final xor 0xffffffff).
    assert_eq!(crc, GOLDEN_CRC);
    let mut kernel = kernel_env::EnvStore::new();
    kernel.set("a", "b").unwrap();
    let mut kb = [0_u8; 24];
    kernel.encode(&mut kb, true).unwrap();
    assert_eq!(kb, block);
}

const GOLDEN_CRC: u32 = 0x41f1_3f01;
