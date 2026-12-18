//! `hatos-image release keygen|build`: create update signing keys and signed
//! release bundles. A small, self-contained hook so the layout work in the
//! rest of this crate does not conflict with it. The format and signing code
//! live in the shared `hatos-release` crate.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use hatos_release::{
    SigningKey,
    bootenv::initial_image,
    bundle::{
        BuildParams, Manifest, UEFI_LAYOUT, build_bundle, build_firmware_bundle, build_uefi_bundle,
        parse_signing_key,
    },
    channel::Channel,
    env::EnvStore,
    hex, state,
    trust::{Policy, now_unix},
    update::verify_bundle,
};
use sha2::{Digest, Sha256};

use crate::{cli::Args, fat::check_firmware_role, mbr::BOOT_BANK_BYTES};

const KEYGEN_USAGE: &str = "usage: hatos-image release keygen [--out-dir DIR] [--name NAME]";

/// Default key directory, as provisioned into the image by the builder.
pub const DEFAULT_KEY_DIR: &str = "build/update-keys";

pub(crate) fn run(mut args: Args, out: &mut dyn Write) -> io::Result<()> {
    match args.word().as_deref() {
        Some("keygen") => keygen(args, out),
        Some("build") => build(args, out),
        Some("channel") => channel(args, out),
        Some("init-bootenv") => init_bootenv(args),
        Some("trust-policy") => trust_policy(args, out),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "release needs keygen, build, channel, init-bootenv or trust-policy",
        )),
    }
}

fn init_bootenv(mut args: Args) -> io::Result<()> {
    let dest = args.required("--out")?;
    args.finish()?;
    let mut env = EnvStore::new();
    env.set(state::KEY_CONFIRMED, "a")
        .map_err(|_| io::Error::other("could not initialize the confirmed slot"))?;
    let mut file = OpenOptions::new().write(true).create_new(true).open(dest)?;
    file.write_all(&initial_image(&env).map_err(io::Error::other)?)?;
    file.sync_all()
}

fn keygen(mut args: Args, out: &mut dyn Write) -> io::Result<()> {
    let dir = args
        .value_os("--out-dir")?
        .map_or_else(|| PathBuf::from(DEFAULT_KEY_DIR), PathBuf::from);
    let name = args.value("--name")?.unwrap_or_else(|| "update".into());
    args.finish()?;
    if name.is_empty() || name.contains('/') {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, KEYGEN_USAGE));
    }
    let mut seed = [0_u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut seed)?;
    let (key, public) = write_keypair(&dir, &name, &seed)?;
    writeln!(out, "wrote {} (private, mode 0600)", key.display())?;
    writeln!(
        out,
        "wrote {} (public, for /etc/local/update/trusted.pub)",
        public.display()
    )
}

/// Write `NAME.key` (hex seed, mode 0600) and `NAME.pub` (hex public key).
/// Never overwrites an existing key.
fn write_keypair(dir: &Path, name: &str, seed: &[u8; 32]) -> io::Result<(PathBuf, PathBuf)> {
    fs::create_dir_all(dir)?;
    let key_path = dir.join(format!("{name}.key"));
    let pub_path = dir.join(format!("{name}.pub"));
    let signing = SigningKey::from_bytes(seed);
    let mut key_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&key_path)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                io::Error::new(
                    e.kind(),
                    format!(
                        "{} exists; refusing to overwrite a signing key",
                        key_path.display()
                    ),
                )
            } else {
                e
            }
        })?;
    writeln!(key_file, "{}", hex::encode(seed))?;
    key_file.sync_all()?;
    fs::write(
        &pub_path,
        format!("{}\n", hex::encode(&signing.verifying_key().to_bytes())),
    )?;
    Ok((key_path, pub_path))
}

fn channel(mut args: Args, out: &mut dyn Write) -> io::Result<()> {
    let bundle = args.required("--bundle")?;
    let key = args.required("--key")?;
    let dest = args.required("--out")?;
    let expires_unix = number(&mut args, "--expires-unix")?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--expires-unix is required"))?;
    args.finish()?;
    let key = parse_signing_key(&fs::read_to_string(key)?).map_err(io::Error::other)?;
    let manifest =
        verify_bundle(File::open(&bundle)?, &key.verifying_key()).map_err(io::Error::other)?;
    let channel = Channel {
        layout: manifest.layout,
        version: manifest.version,
        generation: manifest.generation,
        bundle_len: fs::metadata(&bundle)?.len(),
        bundle_sha256: hex::encode(&file_sha256(&bundle)?),
        expires_unix,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    let signed = channel.sign(&key, now).map_err(io::Error::other)?;
    let mut output = OpenOptions::new().write(true).create_new(true).open(dest)?;
    output.write_all(&signed)?;
    output.sync_all()?;
    writeln!(out, "{}", channel.object_path())
}

fn trust_policy(mut args: Args, out: &mut dyn Write) -> io::Result<()> {
    let root = args.required("--key")?;
    let dest = args.required("--out")?;
    let epoch = number(&mut args, "--epoch")?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--epoch is required"))?;
    let expires_unix = number(&mut args, "--expires-unix")?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--expires-unix is required"))?;
    let revoke = args.flag("--revoke");
    let release_key = match (args.value_os("--release-key")?, revoke) {
        (Some(path), false) => Some(fs::read_to_string(path)?.trim().to_owned()),
        (None, true) => None,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "use either --release-key PUBLIC_KEY or --revoke",
            ));
        }
    };
    args.finish()?;
    let root = parse_signing_key(&fs::read_to_string(root)?).map_err(io::Error::other)?;
    let policy = Policy {
        epoch,
        expires_unix,
        release_key,
    };
    let document = policy
        .sign(&root, now_unix().map_err(io::Error::other)?)
        .map_err(io::Error::other)?;
    let mut file = OpenOptions::new().write(true).create_new(true).open(dest)?;
    file.write_all(&document)?;
    file.sync_all()?;
    writeln!(out, "signed trust policy epoch {epoch}")
}

fn number(args: &mut Args, flag: &str) -> io::Result<Option<u64>> {
    args.value(flag)?
        .map(|v| {
            v.parse().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{flag} wants a number"),
                )
            })
        })
        .transpose()
}

fn build(mut args: Args, out: &mut dyn Write) -> io::Result<()> {
    let image = args.required("--root-image")?;
    let kernel = args.required("--kernel")?;
    let key = args.required("--key")?;
    let dest = args.required("--out")?;
    let version = args
        .value("--version")?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--version is required"))?;
    let generation = number(&mut args, "--generation")?.unwrap_or(1);
    let min_slot_size = number(&mut args, "--min-slot-size")?;
    let raw = args.flag("--raw");
    let uefi = match args.value("--layout")?.as_deref() {
        None => false,
        Some(UEFI_LAYOUT) => true,
        Some(_) => return Err(crate::invalid("release --layout must be uefi-ab")),
    };
    let firmware = match (args.value_os("--boot-a")?, args.value_os("--boot-b")?) {
        (Some(a), Some(b)) => Some([PathBuf::from(a), PathBuf::from(b)]),
        (None, None) => None,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--boot-a and --boot-b must be supplied together",
            ));
        }
    };
    if uefi && firmware.is_none() {
        return Err(crate::invalid("uefi-ab requires both EFI banks"));
    }
    args.finish()?;
    let params = BuildParams {
        version,
        generation,
        min_slot_size,
        kernel_sha256: file_sha256(&kernel)?,
        sparse: !raw,
    };
    let signing = parse_signing_key(&fs::read_to_string(&key)?)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    let manifest = write_release(&image, firmware.as_ref(), &dest, &signing, &params, uefi)?;
    writeln!(
        out,
        "wrote {} (version {}, generation {}, {} image bytes, sha256 {})",
        dest.display(),
        manifest.version,
        manifest.generation,
        manifest.slot_image_len,
        manifest.slot_image_sha256
    )
}

/// Build the bundle next to `dest`, then rename it into place, so an
/// interrupted build never leaves a half-written release under its final name.
fn write_release(
    image: &Path,
    firmware: Option<&[PathBuf; 2]>,
    dest: &Path,
    key: &SigningKey,
    params: &BuildParams,
    uefi: bool,
) -> io::Result<Manifest> {
    let mut partial = dest.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let result = (|| {
        let mut file = File::create(&partial)?;
        let mut writer = io::BufWriter::new(&mut file);
        let mut root = File::open(image)?;
        let manifest = if let Some([a, b]) = firmware {
            let mut banks = [File::open(a)?, File::open(b)?];
            for (bank, role) in banks.iter().zip(["a", "b"]) {
                let size = bank.metadata()?.len();
                if size != BOOT_BANK_BYTES {
                    return Err(crate::invalid(format!(
                        "firmware bank {role} must be {BOOT_BANK_BYTES} bytes"
                    )));
                }
                if uefi {
                    crate::fat::check_uefi_bank(bank, size, &params.kernel_sha256)?;
                } else {
                    check_firmware_role(bank, 0, size, role).map_err(|error| {
                        crate::invalid(format!("firmware bank {role}: {error}"))
                    })?;
                }
            }
            if uefi {
                build_uefi_bundle(&mut writer, key, params, &mut root, &mut banks)?
            } else {
                build_firmware_bundle(&mut writer, key, params, &mut root, &mut banks)?
            }
        } else {
            build_bundle(&mut writer, key, params, &mut root)?
        };
        writer.flush()?;
        drop(writer);
        file.sync_all()?;
        Ok(manifest)
    })();
    match result {
        Ok(manifest) => {
            fs::rename(&partial, dest)?;
            Ok(manifest)
        }
        Err(e) => {
            let _ = fs::remove_file(&partial);
            Err(e)
        }
    }
}

fn file_sha256(path: &Path) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut file = File::open(path)?;
    let mut buf = vec![0_u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hasher.finalize().into());
        }
        hasher.update(&buf[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hatos_release::bundle::{VerifiedBundle, parse_public_key};
    use std::os::unix::fs::PermissionsExt;

    fn args(words: &[&str]) -> Args {
        Args::new(words.iter().map(|w| (*w).to_owned()))
    }

    #[test]
    fn keygen_writes_a_private_key_once_and_a_matching_public_key() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_str().unwrap();
        let mut out = Vec::new();
        run(args(&["keygen", "--out-dir", d, "--name", "t"]), &mut out).unwrap();
        let key = dir.path().join("t.key");
        let public = dir.path().join("t.pub");
        assert_eq!(
            fs::metadata(&key).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let signing = parse_signing_key(&fs::read_to_string(&key).unwrap()).unwrap();
        let verifying = parse_public_key(&fs::read_to_string(&public).unwrap()).unwrap();
        assert_eq!(signing.verifying_key(), verifying);
        let again = run(args(&["keygen", "--out-dir", d, "--name", "t"]), &mut out).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        assert!(run(args(&["keygen", "--out-dir", d, "--name", "a/b"]), &mut out).is_err());
    }

    fn build_args(d: &Path, extra: &[&str]) -> Args {
        let mut v: Vec<String> = [
            "build",
            "--root-image",
            d.join("root.ext4").to_str().unwrap(),
            "--kernel",
            d.join("Image").to_str().unwrap(),
            "--key",
            d.join("update.key").to_str().unwrap(),
            "--out",
            d.join("rel.hrel").to_str().unwrap(),
            "--version",
            "0.9",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        v.extend(extra.iter().map(|s| (*s).to_owned()));
        Args::new(v)
    }

    #[test]
    fn build_signs_a_bundle_the_guest_verifier_accepts() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut out = Vec::new();
        run(
            args(&["keygen", "--out-dir", d.to_str().unwrap()]),
            &mut out,
        )
        .unwrap();
        let mut image = vec![0_u8; 32 * 1024];
        image[..100].fill(7);
        fs::write(d.join("root.ext4"), &image).unwrap();
        fs::write(d.join("Image"), b"kernel").unwrap();
        run(
            build_args(d, &["--generation", "4", "--min-slot-size", "65536"]),
            &mut out,
        )
        .unwrap();
        assert!(!d.join("rel.hrel.partial").exists());
        let public = parse_public_key(&fs::read_to_string(d.join("update.pub")).unwrap()).unwrap();
        let sparse_len = fs::metadata(d.join("rel.hrel")).unwrap().len();
        let bundle =
            VerifiedBundle::open(File::open(d.join("rel.hrel")).unwrap(), &public).unwrap();
        let manifest = bundle.manifest().clone();
        assert_eq!((manifest.generation, manifest.min_slot_size), (4, 65536));
        assert_eq!(
            manifest.kernel_sha256,
            hex::encode(&Sha256::digest(b"kernel"))
        );
        let mut got = Vec::new();
        bundle
            .stream(|_, _, d| {
                got.extend_from_slice(d);
                Ok(())
            })
            .unwrap();
        assert_eq!(got, image);
        assert!(String::from_utf8(out).unwrap().contains("generation 4"));
        // --raw replaces the file with the larger, unencoded body.
        run(build_args(d, &["--raw"]), &mut Vec::new()).unwrap();
        assert!(fs::metadata(d.join("rel.hrel")).unwrap().len() > sparse_len);
    }

    #[test]
    fn release_build_accepts_both_firmware_bank_paths() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        run(
            args(&["keygen", "--out-dir", d.to_str().unwrap()]),
            &mut Vec::new(),
        )
        .unwrap();
        fs::write(d.join("root.ext4"), [0; 4096]).unwrap();
        fs::write(d.join("Image"), b"kernel").unwrap();
        let boot_a = d.join("a.fat");
        let boot_b = d.join("b.fat");
        let cmdline = d.join("cmdline.txt");
        for (bank, role) in [(&boot_a, "a"), (&boot_b, "b")] {
            fs::write(&cmdline, format!("hatos.firmware={role}\n")).unwrap();
            crate::fat::write_fat32(
                bank,
                BOOT_BANK_BYTES,
                "HATOS-TEST",
                &[("cmdline.txt".into(), cmdline.clone())],
            )
            .unwrap();
        }
        let a = boot_a.to_str().unwrap();
        let b = boot_b.to_str().unwrap();
        assert!(run(build_args(d, &["--boot-a", a]), &mut Vec::new()).is_err());
        let crossed = run(
            build_args(d, &["--boot-a", b, "--boot-b", a]),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(crossed.to_string().contains("expected firmware role a"));
        run(
            build_args(d, &["--boot-a", a, "--boot-b", b]),
            &mut Vec::new(),
        )
        .unwrap();
        let key = parse_public_key(&fs::read_to_string(d.join("update.pub")).unwrap()).unwrap();
        let manifest = verify_bundle(File::open(d.join("rel.hrel")).unwrap(), &key).unwrap();
        assert_eq!(manifest.layout, hatos_release::bundle::FIRMWARE_LAYOUT);
        assert!(manifest.firmware.is_some());
    }

    #[test]
    fn uefi_release_requires_both_banks_to_match_the_kernel() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        write_keypair(d, "update", &[13; 32]).unwrap();
        fs::write(d.join("root.ext4"), [0; 4096]).unwrap();
        let kernel = d.join("Image");
        fs::write(&kernel, b"MZ test kernel").unwrap();
        for name in ["a.fat", "b.fat"] {
            crate::fat::write_fat32(
                &d.join(name),
                BOOT_BANK_BYTES,
                "HATOS-TEST",
                &[("EFI/HATOS/KERNEL.EFI".into(), kernel.clone())],
            )
            .unwrap();
        }
        let a = d.join("a.fat");
        let b = d.join("b.fat");
        let paired = [
            "--layout",
            UEFI_LAYOUT,
            "--boot-a",
            a.to_str().unwrap(),
            "--boot-b",
            b.to_str().unwrap(),
        ];
        for layout in [UEFI_LAYOUT, "invalid"] {
            assert!(run(build_args(d, &["--layout", layout]), &mut Vec::new()).is_err());
        }
        run(build_args(d, &paired), &mut Vec::new()).unwrap();
        let key = parse_public_key(&fs::read_to_string(d.join("update.pub")).unwrap()).unwrap();
        let manifest = verify_bundle(File::open(d.join("rel.hrel")).unwrap(), &key).unwrap();
        assert_eq!(manifest.layout, UEFI_LAYOUT);
        assert_eq!(manifest.board, hatos_release::bundle::X86_BOARD);
        fs::write(&kernel, b"MZ different kernel").unwrap();
        let error = run(build_args(d, &paired), &mut Vec::new()).unwrap_err();
        assert!(error.to_string().contains("EFI bank kernel does not match"));
    }

    #[test]
    fn init_bootenv_creates_redundant_state_and_preserves_existing_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("env");
        let args = || args(&["init-bootenv", "--out", path.to_str().unwrap()]);
        run(args(), &mut Vec::new()).unwrap();
        let bytes = fs::read(&path).unwrap();
        let (primary, redundant) = bytes.split_at(hatos_release::bootenv::ENV_SIZE);
        for copy in [primary, redundant] {
            assert_eq!(
                EnvStore::decode(copy, true)
                    .unwrap()
                    .get(state::KEY_CONFIRMED),
                Some("a")
            );
        }
        assert_eq!(
            run(args(), &mut Vec::new()).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn build_reports_bad_input_and_leaves_no_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut out = Vec::new();
        assert!(run(args(&[]), &mut out).is_err());
        assert!(run(args(&["bogus"]), &mut out).is_err());
        let dest = d.join("x.hrel");
        let a = |extra: &[&str]| {
            let mut v: Vec<String> = [
                "build",
                "--root-image",
                "/nonexistent",
                "--kernel",
                "/nonexistent",
                "--key",
                "/nonexistent",
                "--out",
                dest.to_str().unwrap(),
            ]
            .into_iter()
            .map(str::to_owned)
            .collect();
            v.extend(extra.iter().map(|s| (*s).to_owned()));
            Args::new(v)
        };
        assert!(run(a(&[]), &mut out).is_err(), "--version is required");
        assert!(run(a(&["--version", "1"]), &mut out).is_err());
        assert!(run(a(&["--version", "1", "--generation", "x"]), &mut out).is_err());
        assert!(!dest.exists());
        assert!(!d.join("x.hrel.partial").exists());
    }
}
