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
    bundle::{BuildParams, Manifest, Platform, build_bundle_for, parse_signing_key},
    channel::Channel,
    hex,
    trust::{Policy, now_unix},
    update::verify_bundle,
};
use sha2::{Digest, Sha256};

use crate::cli::Args;

const KEYGEN_USAGE: &str = "usage: hatos-image release keygen [--out-dir DIR] [--name NAME]";

/// Default key directory, as provisioned into the image by the builder.
pub const DEFAULT_KEY_DIR: &str = "build/update-keys";

pub(crate) fn run(mut args: Args, out: &mut dyn Write) -> io::Result<()> {
    match args.word().as_deref() {
        Some("keygen") => keygen(args, out),
        Some("build") => build(args, out),
        Some("channel") => channel(args, out),
        Some("trust-policy") => trust_policy(args, out),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "release needs keygen, build, channel or trust-policy",
        )),
    }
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
    let platform = platform(&mut args);
    args.finish()?;
    let key = parse_signing_key(&fs::read_to_string(key)?).map_err(io::Error::other)?;
    let manifest = verify_bundle(File::open(&bundle)?, &key.verifying_key(), platform)
        .map_err(io::Error::other)?;
    let channel = Channel {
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
    let signed = channel
        .sign(&key, now, platform)
        .map_err(io::Error::other)?;
    let mut output = OpenOptions::new().write(true).create_new(true).open(dest)?;
    output.write_all(&signed)?;
    output.sync_all()?;
    writeln!(out, "{}", channel.object_path(platform))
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

fn platform(args: &mut Args) -> Platform {
    if args.flag("--x86-installed") {
        Platform::Nvme
    } else {
        Platform::Pi
    }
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
    let platform = platform(&mut args);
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
    let manifest = write_release(&image, &dest, &signing, &params, platform)?;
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
    dest: &Path,
    key: &SigningKey,
    params: &BuildParams,
    platform: Platform,
) -> io::Result<Manifest> {
    let mut partial = dest.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let result = (|| {
        let mut file = File::create(&partial)?;
        let mut writer = io::BufWriter::new(&mut file);
        let manifest =
            build_bundle_for(&mut writer, key, params, &mut File::open(image)?, platform)?;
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
    use hatos_release::bundle::{VerifiedBundle, parse_public_key, stream_image};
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
        stream_image(bundle.into_image(), &manifest, |_, d| {
            got.extend_from_slice(d);
            Ok(())
        })
        .unwrap();
        assert_eq!(got, image);
        assert!(String::from_utf8(out).unwrap().contains("generation 4"));
        // --raw replaces the file with the larger, unencoded body.
        run(build_args(d, &["--raw"]), &mut Vec::new()).unwrap();
        assert!(fs::metadata(d.join("rel.hrel")).unwrap().len() > sparse_len);
        let signed = || File::open(d.join("rel.hrel")).unwrap();
        assert!(VerifiedBundle::open_for(signed(), &public, Platform::Nvme).is_err());
        run(build_args(d, &["--x86-installed"]), &mut Vec::new()).unwrap();
        assert!(VerifiedBundle::open(signed(), &public).is_err());
        let native = VerifiedBundle::open_for(signed(), &public, Platform::Nvme).unwrap();
        assert_eq!(native.manifest().layout, "nvme-ab1");
        let pointer = d.join("nvme-ab1.json");
        let bundle_path = d.join("rel.hrel");
        let key_path = d.join("update.key");
        let mut command = vec![
            "channel",
            "--bundle",
            bundle_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
            "--out",
            pointer.to_str().unwrap(),
            "--expires-unix",
            "9999999999",
        ];
        assert!(run(args(&command), &mut Vec::new()).is_err());
        command.push("--x86-installed");
        let mut path = Vec::new();
        run(args(&command), &mut path).unwrap();
        let document = fs::read(pointer).unwrap();
        let verified = Channel::verify(&document, &public, 1, Platform::Nvme).unwrap();
        assert_eq!(verified.bundle_len, signed().metadata().unwrap().len());
        assert_eq!(
            String::from_utf8(path).unwrap().trim(),
            format!(
                "/releases/x86-64/nvme-ab1/1/{}.hrel",
                verified.bundle_sha256
            )
        );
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
