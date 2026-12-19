mod support;

use std::{
    fs, io,
    path::PathBuf,
    process::{Command, Output},
};

use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use tempfile::TempDir;

struct Rack {
    directory: TempDir,
    store: PathBuf,
    api: PathBuf,
    trust: PathBuf,
}

impl Rack {
    fn new() -> io::Result<Self> {
        let directory = tempfile::tempdir()?;
        let store = directory.path().join("store");
        let api = directory.path().join("api");
        let trust = directory.path().join("trust.json");
        fs::write(&api, "1\n")?;
        let public = SigningKey::from_bytes(&[7; 32]).verifying_key().to_bytes();
        fs::write(
            &trust,
            json!({
                "repository": "test",
                "ed25519_public_key": hex::encode(public),
                "not_before_unix": 1,
            })
            .to_string(),
        )?;
        Ok(Self {
            directory,
            store,
            api,
            trust,
        })
    }

    fn write_trust(&self, trust: &Value) -> io::Result<()> {
        fs::write(&self.trust, trust.to_string())
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_rack"))
            .arg("--store")
            .arg(&self.store)
            .arg("--trust")
            .arg(&self.trust)
            .arg("--base-api-file")
            .arg(&self.api)
            .env("XDG_DATA_HOME", self.directory.path().join("data"))
            .args(args)
            .output()
            .expect("run Rack")
    }

    fn success(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("Rack output")
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.success(args)).expect("Rack JSON")
    }

    fn import(&self, revision: u64, version: &str) -> io::Result<()> {
        let key = SigningKey::from_bytes(&[7; 32]);
        let bundle = self.directory.path().join("bundle.tar");
        fs::write(
            &bundle,
            support::bundle(&key, revision, version, 253_402_300_799),
        )?;
        let path = bundle.to_str().expect("bundle path");
        if revision == 1 {
            let loaded = self.json(&["--json", "import", path]);
            assert_eq!(loaded["result"]["repository"], "test");
        } else {
            assert!(
                self.success(&["import", path])
                    .contains("catalog revision 2")
            );
        }
        Ok(())
    }
}

#[test]
fn signed_catalog_and_generation_round_trip_through_cli() -> io::Result<()> {
    let rack = Rack::new()?;
    rack.import(1, "1.0.0")?;
    assert_eq!(rack.success(&["search", "amp"]), "sample\n");
    assert_eq!(
        rack.json(&["--json", "search"])["result"]["ids"],
        json!(["sample"])
    );
    assert_eq!(
        rack.json(&["--json", "info", "sample"])["result"]["selected"],
        Value::Null
    );
    let first = rack.json(&["--json", "info", "sample"])["result"]["releases"].clone();
    assert_eq!(first[0]["version"], "1.0.0");
    let obsolete_archive = format!("archives/{}", first[0]["sha256"].as_str().expect("digest"));
    let plan = rack.directory.path().join("saved.json");
    fs::write(&plan, rack.success(&["--plan", "install", "sample"]))?;
    let saved = plan.to_str().expect("plan path");
    assert!(!rack.store.join("active.json").exists());
    rack.import(2, "1.1.0")?;
    assert_eq!(
        rack.run(&["--expect-plan", saved, "install", "sample"])
            .status
            .code(),
        Some(3)
    );
    fs::write(&plan, rack.success(&["--plan", "install", "sample"]))?;
    rack.success(&["--expect-plan", saved, "install", "sample"]);
    assert_eq!(rack.success(&["list"]), "sample 1.1.0-r0\n");
    let list = rack.json(&["--json", "list"]);
    assert_eq!(list["result"]["apps"][0]["release"]["id"], "sample");
    assert_eq!(
        rack.json(&["--json", "info", "sample"])["result"]["selected"]["release"]["version"],
        "1.1.0"
    );
    assert_eq!(rack.success(&["verify", "sample"]), "Verified sample\n");
    assert_eq!(
        rack.json(&["--json", "verify"])["result"]["verified"],
        json!(["sample"])
    );
    #[cfg(target_arch = "x86_64")]
    assert_eq!(rack.success(&["run", "sample"]), "");
    // The fixture app is an x86-64 ELF.
    #[cfg(target_arch = "x86_64")]
    assert_eq!(rack.success(&["launch", "sample"]), "");
    assert!(!rack.run(&["launch", "unknown"]).status.success());
    let before = rack.json(&["history"])["selection"]["effective"].clone();
    rack.success(&["upgrade"]);
    rack.success(&["remove", "sample"]);
    assert_eq!(rack.success(&["list"]), "");
    rack.success(&["rollback"]);
    let after = rack.json(&["history"])["selection"]["effective"].clone();
    assert_eq!(before, after);
    assert_eq!(
        rack.json(&["--json", "--plan", "gc"])["result"]["paths"],
        json!([obsolete_archive])
    );
    assert_eq!(rack.json(&["gc"]), json!([obsolete_archive]));
    assert_eq!(rack.json(&["--plan", "gc"]), json!([]));
    fs::write(&rack.api, "2\n")?;
    assert_eq!(rack.json(&["--json", "list"])["result"]["apps"], json!([]));
    assert!(String::from_utf8_lossy(&rack.run(&["list"]).stderr).contains("incompatible"));
    Ok(())
}

#[test]
fn info_prints_the_installed_version_and_the_package_date() -> io::Result<()> {
    let rack = Rack::new()?;
    let key = SigningKey::from_bytes(&[7; 32]);
    let bundle = rack.directory.path().join("dated.tar");
    let dated = support::Fixture {
        id: "sample",
        version: "1.0.0",
        revision: 1,
        max_base: 1,
        wayland: true,
        files: vec![(
            "share/licenses/packages.spdx".to_owned(),
            0o644,
            b"MIT\n".to_vec(),
        )],
        extra: json!({
            "license_files": ["share/licenses/packages.spdx"],
            "origin": {"kind": "third-party", "name": "Upstream", "version": "1.0",
                "source": "upstream archive", "built": 1_767_225_600_u64},
        }),
    };
    fs::write(&bundle, dated.bundle(&key))?;
    rack.success(&["import", bundle.to_str().expect("bundle path")]);
    assert_eq!(
        rack.success(&["info", "sample"]),
        "installed: no\navailable: 1.0.0-r0 (base API 1-1)\n"
    );
    rack.success(&["install", "sample"]);
    assert_eq!(
        rack.success(&["info", "sample"]),
        "installed: 1.0.0-r0, package date 2026-01-01\navailable: 1.0.0-r0 (base API 1-1)\n"
    );
    assert_eq!(
        rack.json(&["--json", "info", "sample"])["result"]["package_date"],
        "2026-01-01"
    );
    Ok(())
}

#[test]
fn invalid_invocations_fail_with_usage_or_a_diagnostic() -> io::Result<()> {
    let rack = Rack::new()?;
    assert!(rack.success(&["--help"]).starts_with("usage:"));
    for args in [
        &[][..],
        &["unknown"],
        &["install"],
        &["info"],
        &["list", "extra"],
        &["--plan", "--plan", "gc"],
        &["--expect-plan", "unused", "list"],
        &["--json", "run", "sample"],
        &["import"],
    ] {
        assert_eq!(rack.run(args).status.code(), Some(2), "{args:?}");
    }
    for args in [&["verify", "sample"][..], &["run", "sample"], &["search"]] {
        assert_eq!(rack.run(args).status.code(), Some(1), "{args:?}");
    }
    Ok(())
}

#[test]
fn a_p256_trust_file_imports_a_catalog_signed_by_the_piv_key() -> io::Result<()> {
    let rack = Rack::new()?;
    let key = p256::ecdsa::SigningKey::from_slice(&[9; 32]).map_err(io::Error::other)?;
    let public = hex::encode(key.verifying_key().to_sec1_point(false).as_bytes());
    rack.write_trust(&json!({
        "repository": "test",
        "p256_public_key": public,
        "not_before_unix": 1,
    }))?;
    let bundle = rack.directory.path().join("piv.tar");
    fs::write(
        &bundle,
        support::p256_bundle(&key, 1, "1.0.0", 253_402_300_799),
    )?;
    let path = bundle.to_str().expect("bundle path");
    assert_eq!(
        rack.json(&["--json", "import", path])["result"]["repository"],
        "test"
    );
    assert_eq!(rack.success(&["search", "amp"]), "sample\n");

    let other = p256::ecdsa::SigningKey::from_slice(&[10; 32]).map_err(io::Error::other)?;
    let other_public = hex::encode(other.verifying_key().to_sec1_point(false).as_bytes());
    rack.write_trust(&json!({
        "repository": "test",
        "p256_public_key": other_public,
        "not_before_unix": 1,
    }))?;
    let output = rack.run(&["import", path]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("catalog signature did not verify"));
    Ok(())
}

#[test]
fn a_trust_file_names_exactly_one_public_key() -> io::Result<()> {
    let rack = Rack::new()?;
    let key = p256::ecdsa::SigningKey::from_slice(&[9; 32]).map_err(io::Error::other)?;
    let p256_public = hex::encode(key.verifying_key().to_sec1_point(false).as_bytes());
    let ed25519_public = hex::encode(SigningKey::from_bytes(&[7; 32]).verifying_key().to_bytes());
    let bundle = rack.directory.path().join("bundle.tar");
    fs::write(
        &bundle,
        support::bundle(
            &SigningKey::from_bytes(&[7; 32]),
            1,
            "1.0.0",
            253_402_300_799,
        ),
    )?;
    let path = bundle.to_str().expect("bundle path");
    for trust in [
        json!({"repository": "test", "not_before_unix": 1}),
        json!({"repository": "test", "not_before_unix": 1,
            "ed25519_public_key": ed25519_public, "p256_public_key": p256_public}),
    ] {
        rack.write_trust(&trust)?;
        let output = rack.run(&["import", path]);
        assert_eq!(output.status.code(), Some(1), "{trust}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("exactly one public key"),
            "{trust}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

#[test]
fn a_p256_trust_file_refuses_a_point_off_the_curve() -> io::Result<()> {
    let rack = Rack::new()?;
    let key = p256::ecdsa::SigningKey::from_slice(&[9; 32]).map_err(io::Error::other)?;
    let mut point = key.verifying_key().to_sec1_point(false).as_bytes().to_vec();
    point[40] ^= 1;
    rack.write_trust(&json!({
        "repository": "test",
        "p256_public_key": hex::encode(point),
        "not_before_unix": 1,
    }))?;
    let bundle = rack.directory.path().join("piv.tar");
    fs::write(
        &bundle,
        support::p256_bundle(&key, 1, "1.0.0", 253_402_300_799),
    )?;
    let output = rack.run(&["import", bundle.to_str().expect("bundle path")]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid P-256 public key"));
    Ok(())
}
