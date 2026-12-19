use std::io::Write;

use ed25519_dalek::{Signer, SigningKey};
use flate2::{Compression, write::GzEncoder};
use p256::ecdsa::signature::Signer as P256Signer;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const TARGET: &str = "x86_64-unknown-linux-musl";
const SIGNATURE_PREFIX: &[u8] = b"HATOS-RACK-CATALOG\0";

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn append(archive: &mut Vec<u8>, name: &str, contents: &[u8]) {
    append_mode(archive, name, contents, 0o644);
}

fn append_mode(archive: &mut Vec<u8>, name: &str, contents: &[u8], mode: u32) {
    let mut header = [0; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..107].copy_from_slice(format!("{mode:07o}").as_bytes());
    header[124..135].copy_from_slice(format!("{:011o}", contents.len()).as_bytes());
    header[148..156].fill(b' ');
    header[156] = b'0';
    header[257..265].copy_from_slice(b"ustar\0\x30\x30");
    let checksum = header.iter().map(|value| u32::from(*value)).sum::<u32>();
    header[148..154].copy_from_slice(format!("{checksum:06o}").as_bytes());
    header[154] = 0;
    archive.extend_from_slice(&header);
    archive.extend_from_slice(contents);
    archive.resize(archive.len().next_multiple_of(512), 0);
}

/// A minimal static x86-64 ELF executable that exits with status 0.
pub fn sample_executable() -> Vec<u8> {
    let mut app = [0; 132];
    app[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    app[16] = 2;
    app[18] = 62;
    app[20] = 1;
    app[24..32].copy_from_slice(&0x0040_0078_u64.to_le_bytes());
    app[32] = 64;
    app[52] = 64;
    app[54] = 56;
    app[56] = 1;
    app[64] = 1;
    app[68] = 5;
    let size = u64::try_from(app.len())
        .expect("fixture size")
        .to_le_bytes();
    app[80..88].copy_from_slice(&0x0040_0000_u64.to_le_bytes());
    app[96..104].copy_from_slice(&size);
    app[104..112].copy_from_slice(&size);
    app[112..120].copy_from_slice(&4096_u64.to_le_bytes());
    // Linux x86-64 exit(0).
    app[120..132].copy_from_slice(&[0xb8, 60, 0, 0, 0, 0xbf, 0, 0, 0, 0, 0x0f, 0x05]);
    app.to_vec()
}

pub fn bundle(key: &SigningKey, revision: u64, version: &str, expires: u64) -> Vec<u8> {
    bundle_with_base(key, revision, version, expires, 1)
}

pub fn bundle_with_base(
    key: &SigningKey,
    revision: u64,
    version: &str,
    expires: u64,
    max_base: u32,
) -> Vec<u8> {
    bundle_signed_by(
        &|message| key.sign(message).to_bytes().to_vec(),
        revision,
        version,
        expires,
        max_base,
    )
}

/// The raw 64-byte `r || s` NIST P-256 ECDSA signature of `message` with SHA-256.
pub fn p256_signature(key: &p256::ecdsa::SigningKey, message: &[u8]) -> Vec<u8> {
    let signature: p256::ecdsa::Signature = P256Signer::sign(key, message);
    signature.to_bytes().to_vec()
}

/// A bundle whose `catalog.sig` is a NIST P-256 ECDSA (SHA-256) signature over the prefixed catalog.
pub fn p256_bundle(
    key: &p256::ecdsa::SigningKey,
    revision: u64,
    version: &str,
    expires: u64,
) -> Vec<u8> {
    bundle_signed_by(
        &|message| p256_signature(key, message),
        revision,
        version,
        expires,
        1,
    )
}

/// A bundle whose `catalog.sig` is whatever `sign` returns for the prefixed catalog bytes.
///
/// Tests use this to build bad signatures (wrong message, truncated, wrong key).
pub fn bundle_signed_by(
    sign: &dyn Fn(&[u8]) -> Vec<u8>,
    revision: u64,
    version: &str,
    expires: u64,
    max_base: u32,
) -> Vec<u8> {
    let mut tar = Vec::new();
    let app = sample_executable();
    let manifest = serde_json::json!({
        "schema_version": 1, "id": "sample", "version": version, "revision": 0,
        "target": TARGET, "base_api": {"min": 1, "max": max_base},
        "files": [{"path": "sample", "sha256": digest(&app), "size": app.len(), "mode": "0755"}],
        "entry_points": {"cli": [{"name": "sample", "executable": "sample"}],
            "wayland": {"name": "Sample", "executable": "sample"}},
        "source_revision": "test", "licenses": "MIT"
    });
    append(&mut tar, "manifest.json", manifest.to_string().as_bytes());
    let payload_header = tar.len();
    append(&mut tar, "payload/sample", &app);
    let header = &mut tar[payload_header..payload_header + 512];
    header[100..107].copy_from_slice(b"0000755");
    header[148..156].fill(b' ');
    let sum = header.iter().map(|byte| u32::from(*byte)).sum::<u32>();
    header[148..154].copy_from_slice(format!("{sum:06o}").as_bytes());
    header[154] = 0;
    tar.resize(tar.len() + 1024, 0);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&tar).expect("fixture package bytes");
    let payload = encoder.finish().expect("finish fixture package");
    let package_digest = digest(&payload);
    let catalog = serde_json::json!({
        "schema_version": 1, "repository": "test", "revision": revision, "expires_unix": expires,
        "releases": [{
            "id": "sample", "version": version, "revision": 0, "target": TARGET,
            "base_api": {"min": 1, "max": max_base}, "size": payload.len(), "sha256": package_digest
        }]
    })
    .to_string();
    let signature = sign(&[SIGNATURE_PREFIX, catalog.as_bytes()].concat());
    let mut outer = Vec::new();
    append(&mut outer, "catalog.json", catalog.as_bytes());
    append(&mut outer, "catalog.sig", &signature);
    append(
        &mut outer,
        &format!("packages/{package_digest}.tar.gz"),
        &payload,
    );
    outer.resize(outer.len() + 1024, 0);
    outer
}

/// A signed offline bundle for one app with chosen payload files and manifest fields.
///
/// The app executable is always `payload/<id>` (mode 0755). `files` adds payload files;
/// `extra` is merged into the top level of the manifest (for example `origin`).
pub struct Fixture<'a> {
    pub id: &'a str,
    pub version: &'a str,
    pub revision: u64,
    pub max_base: u32,
    pub wayland: bool,
    pub files: Vec<(String, u32, Vec<u8>)>,
    pub extra: Value,
}

impl Fixture<'_> {
    /// Build the bundle, signed with `key`.
    pub fn bundle(&self, key: &SigningKey) -> Vec<u8> {
        let app = sample_executable();
        let mut payload = vec![(self.id.to_owned(), 0o755, app)];
        payload.extend(self.files.iter().cloned());
        let records: Vec<Value> = payload
            .iter()
            .map(|(path, mode, bytes)| {
                json!({
                    "path": path, "sha256": digest(bytes), "size": bytes.len(),
                    "mode": format!("{mode:04o}"),
                })
            })
            .collect();
        let wayland = if self.wayland {
            json!({"name": "Sample", "executable": self.id})
        } else {
            Value::Null
        };
        let mut manifest = json!({
            "schema_version": 1, "id": self.id, "version": self.version, "revision": 0,
            "target": TARGET, "base_api": {"min": 1, "max": self.max_base},
            "files": records,
            "entry_points": {"cli": [{"name": self.id, "executable": self.id}], "wayland": wayland},
            "source_revision": "test", "licenses": "MIT"
        });
        if let (Value::Object(base), Value::Object(extra)) = (&mut manifest, self.extra.clone()) {
            base.extend(extra);
        }
        let mut tar = Vec::new();
        append(&mut tar, "manifest.json", manifest.to_string().as_bytes());
        for (path, mode, bytes) in &payload {
            append_mode(&mut tar, &format!("payload/{path}"), bytes, *mode);
        }
        tar.resize(tar.len() + 1024, 0);
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar).expect("fixture package bytes");
        let package = encoder.finish().expect("finish fixture package");
        let package_digest = digest(&package);
        let catalog = json!({
            "schema_version": 1, "repository": "test", "revision": self.revision,
            "expires_unix": 253_402_300_799_u64,
            "releases": [{
                "id": self.id, "version": self.version, "revision": 0, "target": TARGET,
                "base_api": {"min": 1, "max": self.max_base},
                "size": package.len(), "sha256": package_digest
            }]
        })
        .to_string();
        let signature = key.sign(&[SIGNATURE_PREFIX, catalog.as_bytes()].concat());
        let mut outer = Vec::new();
        append(&mut outer, "catalog.json", catalog.as_bytes());
        append(&mut outer, "catalog.sig", &signature.to_bytes());
        append(
            &mut outer,
            &format!("packages/{package_digest}.tar.gz"),
            &package,
        );
        outer.resize(outer.len() + 1024, 0);
        outer
    }
}
