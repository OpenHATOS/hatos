//! `hatosctl update status|stage|trial|confirm|rollback`.
//!
//! The operations live in `hatos-release`; this module supplies the real host:
//! device nodes, the lock file, the watchdog, and the service manager socket
//! for the readiness check and reboot.
use crate::transport::Control;

mod bench;
use hatos_release::bundle::Platform;
mod network;
use hatos_release::VerifyingKey;
use hatos_release::{
    Error, Slot,
    device::RawDevice,
    system::Paths,
    update::{self, Host},
};
use hatos_service::Request;
use std::{
    any::Any,
    error::Error as StdError,
    fs::File,
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};

const USAGE: &str = "usage: hatosctl update status | check | fetch | trust FILE | stage [FILE|-] | trial | confirm | rollback | bench | release";

struct Live<'a> {
    native: Option<Slot>,
    paths: &'a Paths,
    runtime: &'a Path,
    timeout: Duration,
}

impl Live<'_> {
    fn query(&self, command: &str) -> Result<hatos_service::Response, Error> {
        let control = Control::connect_with(self.runtime, self.timeout)
            .map_err(|e| Error::Refused(format!("service manager: {e}")))?;
        control
            .query(&Request {
                command: command.into(),
                unit: None,
                cursor: 0,
            })
            .map_err(|e| Error::Refused(format!("service manager: {e}")))
    }
}

impl Host for Live<'_> {
    fn platform(&self) -> Platform {
        if self.native.is_some() {
            Platform::Nvme
        } else {
            Platform::Pi
        }
    }
    fn running_slot(&mut self) -> Result<Slot, Error> {
        self.native.map_or_else(|| self.paths.running_slot(), Ok)
    }
    fn open_slot(&mut self, slot: Slot, write: bool) -> io::Result<Box<dyn RawDevice>> {
        Paths::open_device(self.paths.slot(slot), write)
    }
    fn open_bootenv(&mut self) -> io::Result<Box<dyn RawDevice>> {
        Paths::open_device(&self.paths.bootenv, true)
    }
    fn lock(&mut self) -> io::Result<Box<dyn Any>> {
        self.paths.lock()
    }
    fn recheck_release_key(&mut self, expected: &VerifyingKey) -> Result<(), Error> {
        if self.paths.trusted_key()? == *expected {
            return Ok(());
        }
        Err(Error::Refused(
            "release key changed while preparing the update".into(),
        ))
    }
    fn recheck_staged_key(&mut self, expected: Option<&str>) -> Result<(), Error> {
        let key = if self.native.is_some() {
            Some(self.paths.trusted_key()?)
        } else {
            self.paths.managed_key()?
        };
        if let Some(key) = key
            && expected != Some(&hatos_release::hex::encode(&key.to_bytes()))
        {
            return Err(Error::Refused(
                "staged slot was not signed by the current release key".into(),
            ));
        }
        Ok(())
    }
    fn unready_units(&mut self) -> Result<Vec<String>, Error> {
        if self.native.is_some() {
            return bench::unready_units();
        }
        let units = self.query("status")?.units;
        let required = ["network.service", "sshd.service", "storage.service"];
        let mut unready = Vec::new();
        for name in required {
            if !units
                .iter()
                .any(|unit| unit.name == name && unit.state == "active")
            {
                unready.push(name.to_owned());
            }
        }
        unready.extend(
            units
                .into_iter()
                .filter(|unit| unit.desired && unit.state != "active")
                .filter(|unit| !required.contains(&unit.name.as_str()))
                .map(|unit| unit.name),
        );
        Ok(unready)
    }
    fn disarm_watchdog(&mut self) -> io::Result<()> {
        self.paths.disarm_watchdog()
    }
    fn reboot(&mut self) -> Result<(), Error> {
        self.query("reboot").map(|_| ())
    }
}

/// Runs an update subcommand against the real device nodes.
pub fn run_system(
    args: &[String],
    runtime: &Path,
    timeout: Duration,
    out: &mut impl Write,
) -> Result<(), Box<dyn StdError>> {
    let mut paths = Paths::default();
    let source = match args {
        [verb] if verb == "bench" => Some(bench::Source::Bench),
        [verb] if verb == "release" => Some(bench::Source::Release),
        _ => None,
    };
    let native = if source.is_some() {
        paths.trusted_key = "/etc/hatos/update/trusted.pub".into();
        paths.slot_a = "/dev/hatos-system-a".into();
        paths.slot_b = "/dev/hatos-system-b".into();
        Some(bench::running(&std::fs::read_to_string(&paths.cmdline)?)?)
    } else {
        None
    };
    let mut host = Live {
        native,
        paths: &paths,
        runtime,
        timeout,
    };
    if let Some(source) = source {
        return bench::run(&mut host, out, Path::new("/run/hatos-update"), source)
            .map_err(Into::into);
    }
    match args {
        [verb, file] if verb == "trust" => {
            let mut document = Vec::new();
            File::open(file)?
                .take(hatos_release::trust::MAX_POLICY + 1)
                .read_to_end(&mut document)?;
            let installed = paths.install_policy(&document)?;
            writeln!(out, "installed signing policy epoch {}", installed.epoch)?;
            return Ok(());
        }
        [verb] if verb == "check" || verb == "fetch" => {
            return network::run(
                verb == "fetch",
                &mut host,
                &paths.trusted_key()?,
                Path::new("/data"),
                out,
            )
            .map_err(Into::into);
        }
        _ => {}
    }
    run(
        args,
        &mut host,
        &|| paths.trusted_key(),
        &|file| match file {
            None => Ok(Box::new(io::stdin().lock())),
            Some(name) => Ok(Box::new(File::open(name)?)),
        },
        out,
    )
    .map_err(Into::into)
}

type KeyFn<'a> = &'a dyn Fn() -> Result<VerifyingKey, Error>;
type OpenFn<'a> = &'a dyn Fn(Option<&str>) -> io::Result<Box<dyn Read>>;

fn run(
    args: &[String],
    host: &mut dyn Host,
    trusted: KeyFn<'_>,
    open: OpenFn<'_>,
    out: &mut impl Write,
) -> Result<(), Error> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["status"] => writeln!(out, "{}", update::status(host)?)?,
        ["stage"] | ["stage", "-"] => stage(host, trusted()?, None, open, out)?,
        ["stage", file] => stage(host, trusted()?, Some(file), open, out)?,
        ["trial"] => {
            let slot = update::trial(host)?;
            writeln!(out, "trial of slot {slot} requested; rebooting")?;
        }
        ["confirm"] => {
            let slot = update::confirm(host)?;
            writeln!(out, "slot {slot} confirmed; watchdog disarmed")?;
        }
        ["rollback"] => {
            let slot = update::rollback(host)?;
            writeln!(out, "rolled back; slot {slot} boots next; rebooting")?;
        }
        _ => return Err(Error::Refused(USAGE.into())),
    }
    Ok(())
}

fn stage(
    host: &mut dyn Host,
    key: VerifyingKey,
    file: Option<&str>,
    open: OpenFn<'_>,
    out: &mut impl Write,
) -> Result<(), Error> {
    if file.is_some() {
        // A named file can be read twice: check it completely before any write.
        update::verify_bundle(open(file)?, &key, host.platform())?;
    }
    let staged = update::stage(host, &key, open(file)?)?;
    writeln!(
        out,
        "staged release {} (generation {}) into slot {}; run `hatosctl update trial` to boot it",
        staged.manifest.version, staged.manifest.generation, staged.slot
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hatos_release::{
        bootenv::initial_image,
        bundle::{BuildParams, build_bundle},
        env::EnvStore,
        hex,
    };
    use std::{io::Cursor, os::unix::net::UnixDatagram, thread};

    const SLOT_LEN: usize = 128 * 1024;

    struct Card {
        dir: tempfile::TempDir,
        paths: Paths,
        key: hatos_release::SigningKey,
    }

    fn card(running: &str, confirmed: &str) -> Card {
        let dir = tempfile::tempdir().unwrap();
        let p = |n: &str| dir.path().join(n);
        let paths = Paths {
            cmdline: p("cmdline"),
            bootenv: p("bootenv"),
            slot_a: p("a"),
            slot_b: p("b"),
            watchdog: p("watchdog"),
            lock: p("lock"),
            trusted_key: p("trusted.pub"),
        };
        let key = hatos_release::SigningKey::from_bytes(&[5; 32]);
        std::fs::write(
            &paths.cmdline,
            format!("hatos.root=LABEL=hatos-root-{running}\n"),
        )
        .unwrap();
        let mut env = EnvStore::new();
        env.set("hatos_confirmed_slot", confirmed).unwrap();
        std::fs::write(&paths.bootenv, initial_image(&env).unwrap()).unwrap();
        for slot in [&paths.slot_a, &paths.slot_b] {
            let mut raw = vec![0_u8; SLOT_LEN];
            raw[1080..1082].copy_from_slice(&[0x53, 0xef]);
            std::fs::write(slot, raw).unwrap();
        }
        std::fs::write(&paths.watchdog, "").unwrap();
        std::fs::write(
            &paths.trusted_key,
            hex::encode(&key.verifying_key().to_bytes()),
        )
        .unwrap();
        Card { dir, paths, key }
    }

    fn release(card: &Card, name: &str, tamper: bool) -> String {
        let mut image = vec![0_u8; 64 * 1024];
        for (i, b) in image.iter_mut().enumerate().take(20_000) {
            *b = u8::try_from(i % 200).unwrap() + 1;
        }
        image[1080..1082].copy_from_slice(&[0x53, 0xef]);
        let params = BuildParams {
            version: "7.1".into(),
            generation: 3,
            min_slot_size: None,
            kernel_sha256: [2; 32],
            sparse: true,
        };
        let mut bytes = Vec::new();
        build_bundle(&mut bytes, &card.key, &params, &mut Cursor::new(image)).unwrap();
        if tamper {
            let n = bytes.len();
            // The body ends with a 9-byte zero-run record; flip the last data byte.
            bytes[n - 12] ^= 1;
        }
        let path = card.dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_str().unwrap().to_owned()
    }

    fn run_args(
        card: &Card,
        runtime: &Path,
        args: &[&str],
        stdin: Option<&[u8]>,
    ) -> Result<String, Error> {
        let mut host = Live {
            native: None,
            paths: &card.paths,
            runtime,
            timeout: Duration::from_secs(1),
        };
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut out = Vec::new();
        run(
            &args,
            &mut host,
            &|| card.paths.trusted_key(),
            &|file| match file {
                None => Ok(Box::new(Cursor::new(stdin.unwrap_or_default().to_vec()))),
                Some(name) => Ok(Box::new(File::open(name)?)),
            },
            &mut out,
        )?;
        Ok(String::from_utf8(out).unwrap())
    }

    fn fake_manager(runtime: &Path, units: &str) -> thread::JoinHandle<String> {
        let _ = std::fs::remove_file(runtime.join("control.sock"));
        let socket = UnixDatagram::bind(runtime.join("control.sock")).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let reply = format!(r#"{{"ok":true,"message":"ok","units":{units}}}"#);
        thread::spawn(move || {
            let mut buf = [0; 4096];
            let (len, peer) = socket.recv_from(&mut buf).unwrap();
            let request: Request = serde_json::from_slice(&buf[..len]).unwrap();
            socket
                .send_to(reply.as_bytes(), peer.as_pathname().unwrap())
                .unwrap();
            request.command
        })
    }

    fn slot_bytes(card: &Card, slot: &Path) -> Vec<u8> {
        let _ = card;
        std::fs::read(slot).unwrap()
    }

    fn native_release(card: &Card) -> (Vec<u8>, Vec<u8>) {
        let mut image = vec![0xa5; SLOT_LEN];
        image[1080..1082].copy_from_slice(&[0x53, 0xef]);
        let mut signed = Vec::new();
        hatos_release::bundle::build_bundle_for(
            &mut signed,
            &card.key,
            &BuildParams {
                version: "native".into(),
                generation: 7,
                min_slot_size: None,
                kernel_sha256: [1; 32],
                sparse: true,
            },
            &mut Cursor::new(&image),
            Platform::Nvme,
        )
        .unwrap();
        (image, signed)
    }

    #[test]
    fn native_channel_checks_encoded_bytes_before_committing_block_zero() {
        use hatos_release::channel::Channel;
        use sha2::{Digest, Sha256};
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        let card = card("a", "a");
        let mut host = Live {
            native: Some(Slot::A),
            paths: &card.paths,
            runtime: card.dir.path(),
            timeout: Duration::from_secs(1),
        };
        let (image, signed) = native_release(&card);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let repo = network::Repository::loopback(&origin);
        let mut channel = Channel {
            version: "native".into(),
            generation: 7,
            bundle_len: signed.len() as u64,
            bundle_sha256: hex::encode(&[0; 32]),
            expires_unix: u64::MAX,
        };
        let signing = card.key;
        let serving = thread::spawn(move || {
            let serve = |path: &str, bytes: &[u8]| {
                let (mut socket, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(&socket).lines();
                assert_eq!(
                    lines.next().unwrap().unwrap(),
                    format!("GET {path} HTTP/1.1")
                );
                for line in lines {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                )
                .unwrap();
                socket.write_all(bytes).unwrap();
            };
            for digest in [hex::encode(&[0; 32]), hex::encode(&Sha256::digest(&signed))] {
                channel.bundle_sha256 = digest;
                serve(
                    "/channels/demo/x86-64/nvme-ab1.json",
                    &channel.sign(&signing, 1, Platform::Nvme).unwrap(),
                );
                serve(
                    &format!("/releases/x86-64/nvme-ab1/7/{}.hrel", channel.bundle_sha256),
                    &signed,
                );
            }
        });
        let before = std::fs::read(&card.paths.slot_a).unwrap();
        let key = card.paths.trusted_key().unwrap();
        let err = repo
            .stage_nvme(&mut host, &key, &mut Vec::new())
            .unwrap_err();
        assert!(err.to_string().contains("signed size and digest"), "{err}");
        assert!(
            std::fs::read(&card.paths.slot_b).unwrap()[..4096]
                .iter()
                .all(|&b| b == 0)
        );
        assert!(
            update::status(&mut host)
                .unwrap()
                .contains("trial:      none")
        );
        let staged = repo.stage_nvme(&mut host, &key, &mut Vec::new()).unwrap();
        serving.join().unwrap();
        assert_eq!(update::arm_trial(&mut host, &staged).unwrap(), Slot::B);
        assert_eq!(std::fs::read(&card.paths.slot_b).unwrap(), image);
        assert_eq!(std::fs::read(&card.paths.slot_a).unwrap(), before);
    }

    #[test]
    fn installed_service_rejects_tampering_and_arms_only_a_verified_download() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        let card = card("a", "a");
        let report = card.dir.path().join("report");
        let mut host = Live {
            native: Some(Slot::A),
            paths: &card.paths,
            runtime: card.dir.path(),
            timeout: Duration::from_secs(1),
        };
        let before = std::fs::read(&card.paths.slot_a).unwrap();
        let (image, mut signed) = native_release(&card);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        std::fs::write(
            card.dir.path().join("bench-url"),
            format!("http://{}/release", listener.local_addr().unwrap()),
        )
        .unwrap();
        let serving = thread::spawn(move || {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&socket);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap() > 0 {
                    if line == "\r\n" {
                        break;
                    }
                    line.clear();
                }
                *signed.last_mut().unwrap() ^= 1;
                write!(
                    socket,
                    "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n",
                    signed.len()
                )
                .unwrap();
                socket.write_all(&signed).unwrap();
            }
        });
        let mut log = Vec::new();
        let error = bench::run(&mut host, &mut log, &report, bench::Source::Bench).unwrap_err();
        assert!(error.to_string().contains("SHA-256"));
        assert!(
            update::status(&mut host)
                .unwrap()
                .contains("trial:      none")
        );
        bench::run(&mut host, &mut log, &report, bench::Source::Bench).unwrap();
        serving.join().unwrap();
        assert_eq!(std::fs::read(&card.paths.slot_a).unwrap(), before);
        assert_eq!(std::fs::read(&card.paths.slot_b).unwrap(), image);
        assert!(
            std::fs::read_to_string(&report)
                .unwrap()
                .contains("verified generation 7")
        );
        bench::run(&mut host, &mut log, &report, bench::Source::Bench).unwrap();
        assert!(
            std::fs::read_to_string(&report)
                .unwrap()
                .contains("already armed")
        );
    }

    #[test]
    fn status_on_a_fresh_card() {
        let card = card("a", "a");
        let text = run_args(&card, card.dir.path(), &["status"], None).unwrap();
        assert!(text.contains("running:    a"), "{text}");
        assert!(text.contains("confirmed:  a"), "{text}");
        assert!(text.contains("staged:     none"), "{text}");
    }

    #[test]
    fn stage_from_a_file_and_from_stdin() {
        let card = card("a", "a");
        let a_before = slot_bytes(&card, &card.paths.slot_a);
        let file = release(&card, "good.hrel", false);
        let text = run_args(&card, card.dir.path(), &["stage", &file], None).unwrap();
        assert!(text.contains("staged release 7.1"), "{text}");
        assert!(text.contains("slot b"), "{text}");
        assert_eq!(slot_bytes(&card, &card.paths.slot_a), a_before);
        let staged = slot_bytes(&card, &card.paths.slot_b);
        assert_eq!(&staged[1080..1082], &[0x53, 0xef]);
        assert_eq!(staged[..8], [1, 2, 3, 4, 5, 6, 7, 8]);
        let status = run_args(&card, card.dir.path(), &["status"], None).unwrap();
        assert!(!status.contains("staged:     none"), "{status}");

        let bytes = std::fs::read(&file).unwrap();
        let text = run_args(&card, card.dir.path(), &["stage", "-"], Some(&bytes)).unwrap();
        assert!(text.contains("staged release 7.1"), "{text}");
    }

    #[test]
    fn a_tampered_file_is_rejected_before_any_write() {
        let card = card("a", "a");
        let b_before = slot_bytes(&card, &card.paths.slot_b);
        let env_before = std::fs::read(&card.paths.bootenv).unwrap();
        let file = release(&card, "bad.hrel", true);
        let err = run_args(&card, card.dir.path(), &["stage", &file], None).unwrap_err();
        assert!(err.to_string().contains("SHA-256"), "{err}");
        assert_eq!(slot_bytes(&card, &card.paths.slot_b), b_before);
        assert_eq!(std::fs::read(&card.paths.bootenv).unwrap(), env_before);
    }

    #[test]
    fn missing_trusted_key_and_bad_usage() {
        let card = card("a", "a");
        std::fs::remove_file(&card.paths.trusted_key).unwrap();
        let file = release(&card, "good.hrel", false);
        let err = run_args(&card, card.dir.path(), &["stage", &file], None).unwrap_err();
        assert!(err.to_string().contains("trusted key"), "{err}");
        for args in [&["bogus"][..], &[][..], &["stage", "a", "b"][..]] {
            let err = run_args(&card, card.dir.path(), args, None).unwrap_err();
            assert!(err.to_string().contains("usage"), "{err}");
        }
    }

    #[test]
    fn a_rotated_release_key_invalidates_an_unbooted_staged_slot() {
        let card = card("a", "a");
        let root = hatos_release::SigningKey::from_bytes(&[1; 32]);
        let next = hatos_release::SigningKey::from_bytes(&[2; 32]);
        std::fs::write(
            card.dir.path().join("root.pub"),
            hex::encode(&root.verifying_key().to_bytes()),
        )
        .unwrap();
        for (epoch, release_key) in [(1, card.key.verifying_key()), (2, next.verifying_key())] {
            let policy = hatos_release::trust::Policy {
                epoch,
                expires_unix: u64::MAX,
                release_key: Some(hex::encode(&release_key.to_bytes())),
            };
            card.paths
                .install_policy(&policy.sign(&root, 0).unwrap())
                .unwrap();
            if epoch == 1 {
                let file = release(&card, "before-rotation.hrel", false);
                run_args(&card, card.dir.path(), &["stage", &file], None).unwrap();
            }
        }
        let before = std::fs::read(&card.paths.bootenv).unwrap();
        let error = run_args(&card, card.dir.path(), &["trial"], None).unwrap_err();
        assert!(error.to_string().contains("current release key"), "{error}");
        assert_eq!(std::fs::read(&card.paths.bootenv).unwrap(), before);
    }

    #[test]
    fn trial_requests_a_reboot_through_the_service_manager() {
        let card = card("a", "a");
        let file = release(&card, "good.hrel", false);
        run_args(&card, card.dir.path(), &["stage", &file], None).unwrap();
        let manager = fake_manager(card.dir.path(), "[]");
        let text = run_args(&card, card.dir.path(), &["trial"], None).unwrap();
        assert!(text.contains("trial of slot b"), "{text}");
        assert_eq!(manager.join().unwrap(), "reboot");
        let status = run_args(&card, card.dir.path(), &["status"], None).unwrap();
        assert!(status.contains("b (pending"), "{status}");
    }

    #[test]
    fn confirm_checks_units_then_disarms_the_watchdog() {
        let card = card("a", "a");
        let file = release(&card, "good.hrel", false);
        run_args(&card, card.dir.path(), &["stage", &file], None).unwrap();
        let manager = fake_manager(card.dir.path(), "[]");
        run_args(&card, card.dir.path(), &["trial"], None).unwrap();
        manager.join().unwrap();
        // Simulate the selector consuming the trial and the reboot into slot b.
        let mut boot = {
            let mut dev = Paths::open_device(&card.paths.bootenv, true).unwrap();
            hatos_release::bootenv::BootEnv::load(&mut *dev).unwrap()
        };
        boot.env.set("hatos_trial_left", "0").unwrap();
        let mut dev = Paths::open_device(&card.paths.bootenv, true).unwrap();
        boot.save(&mut *dev).unwrap();
        std::fs::write(&card.paths.cmdline, "hatos.root=LABEL=hatos-root-b\n").unwrap();

        let unit = r#"[{"name":"sshd.service","description":"","state":"failed","desired":true,"pid":null,"starts":1,"detail":""}]"#;
        let manager = fake_manager(card.dir.path(), unit);
        let err = run_args(&card, card.dir.path(), &["confirm"], None).unwrap_err();
        manager.join().unwrap();
        assert!(err.to_string().contains("sshd.service"), "{err}");
        assert_eq!(std::fs::read(&card.paths.watchdog).unwrap(), b"");

        let manager = fake_manager(card.dir.path(), "[]");
        let err = run_args(&card, card.dir.path(), &["confirm"], None).unwrap_err();
        manager.join().unwrap();
        assert!(err.to_string().contains("storage.service"), "{err}");

        let ready = ["network.service", "sshd.service", "storage.service"].map(|name| {
            serde_json::json!({
                "name": name, "description": "", "state": "active",
                "desired": true, "pid": null, "starts": 1, "detail": ""
            })
        });
        let manager = fake_manager(card.dir.path(), &serde_json::to_string(&ready).unwrap());
        let text = run_args(&card, card.dir.path(), &["confirm"], None).unwrap();
        manager.join().unwrap();
        assert!(text.contains("slot b confirmed"), "{text}");
        assert_eq!(std::fs::read(&card.paths.watchdog).unwrap(), b"V");
        let status = run_args(&card, card.dir.path(), &["status"], None).unwrap();
        assert!(status.contains("confirmed:  b"), "{status}");
        let manager = fake_manager(card.dir.path(), "[]");
        let text = run_args(&card, card.dir.path(), &["rollback"], None).unwrap();
        manager.join().unwrap();
        assert!(text.contains("slot a boots next"), "{text}");
    }

    #[test]
    fn confirm_from_the_wrong_slot_and_rollback() {
        let card = card("a", "a");
        let err = run_args(&card, card.dir.path(), &["confirm"], None).unwrap_err();
        assert!(err.to_string().contains("already confirmed"), "{err}");
        assert_eq!(std::fs::read(&card.paths.watchdog).unwrap(), b"");
        let err = run_args(&card, card.dir.path(), &["rollback"], None).unwrap_err();
        assert!(err.to_string().contains("no previous confirmed"), "{err}");
    }
}
