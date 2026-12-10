//! `hatosctl update status|stage|trial|confirm|rollback`.
//!
//! The operations live in `hatos-release`; this module supplies the real host:
//! device nodes, the lock file, the watchdog, and the service manager socket
//! for the readiness check and reboot.
use crate::transport::Control;

mod network;
use hatos_release::VerifyingKey;
use hatos_release::{
    Error, Slot,
    bundle::{FIRMWARE_LAYOUT, LAYOUT, UEFI_LAYOUT},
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

const USAGE: &str = "usage: hatosctl update status | check | fetch | trust FILE | stage [FILE|-] | trial | confirm | rollback";

struct Live<'a> {
    paths: &'a Paths,
    runtime: &'a Path,
    timeout: Duration,
}

impl Live<'_> {
    fn boot_layout(&self) -> io::Result<&'static str> {
        let args = std::fs::read_to_string(&self.paths.cmdline)?;
        match args
            .split_whitespace()
            .find_map(|arg| arg.strip_prefix("hatos.layout="))
        {
            None | Some(LAYOUT) => Ok(LAYOUT),
            Some(FIRMWARE_LAYOUT) => Ok(FIRMWARE_LAYOUT),
            Some(UEFI_LAYOUT) if cfg!(target_arch = "x86_64") => Ok(UEFI_LAYOUT),
            Some(_) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "unsupported update layout",
            )),
        }
    }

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

    fn root_device(&self, slot: Slot) -> io::Result<&Path> {
        Ok(match (self.boot_layout()?, slot) {
            (FIRMWARE_LAYOUT, Slot::A) => Path::new("/dev/mmcblk0p5"),
            (FIRMWARE_LAYOUT, Slot::B) => Path::new("/dev/mmcblk0p6"),
            (UEFI_LAYOUT, Slot::A) => Path::new("/dev/vda5"),
            (UEFI_LAYOUT, Slot::B) => Path::new("/dev/vda6"),
            _ => self.paths.slot(slot),
        })
    }

    fn firmware_device(&self, slot: Slot) -> io::Result<&Path> {
        let path = match (self.boot_layout()?, slot) {
            (FIRMWARE_LAYOUT, _) => slot.device_path(),
            (UEFI_LAYOUT, Slot::A) => "/dev/vda2",
            (UEFI_LAYOUT, Slot::B) => "/dev/vda3",
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "no firmware banks",
                ));
            }
        };
        Ok(Path::new(path))
    }

    fn bootenv_device(&self) -> io::Result<&Path> {
        Ok(if self.boot_layout()? == UEFI_LAYOUT {
            Path::new("/dev/vda4")
        } else {
            &self.paths.bootenv
        })
    }
}

impl Host for Live<'_> {
    fn running_slot(&mut self) -> Result<Slot, Error> {
        self.paths.running_slot()
    }
    fn layout(&mut self) -> Result<&'static str, Error> {
        Ok(self.boot_layout()?)
    }
    fn open_slot(&mut self, slot: Slot, write: bool) -> io::Result<Box<dyn RawDevice>> {
        Paths::open_device(self.root_device(slot)?, write)
    }
    fn open_firmware(&mut self, slot: Slot, write: bool) -> io::Result<Box<dyn RawDevice>> {
        Paths::open_device(self.firmware_device(slot)?, write)
    }
    fn open_bootenv(&mut self) -> io::Result<Box<dyn RawDevice>> {
        Paths::open_device(self.bootenv_device()?, true)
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
        if let Some(key) = self.paths.managed_key()?
            && expected != Some(&hatos_release::hex::encode(&key.to_bytes()))
        {
            return Err(Error::Refused(
                "staged slot was not signed by the current release key".into(),
            ));
        }
        Ok(())
    }
    fn unready_units(&mut self) -> Result<Vec<String>, Error> {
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
    let paths = Paths::default();
    let mut host = Live {
        paths: &paths,
        runtime,
        timeout,
    };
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
        update::verify_bundle(open(file)?, &key)?;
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

    #[test]
    fn maps_each_update_layout_to_its_own_partitions() {
        let card = card("a", "a");
        let live = Live {
            paths: &card.paths,
            runtime: card.dir.path(),
            timeout: Duration::ZERO,
        };
        assert_eq!(live.root_device(Slot::A).unwrap(), card.paths.slot_a);
        assert_eq!(live.bootenv_device().unwrap(), card.paths.bootenv);
        assert!(live.firmware_device(Slot::A).is_err());

        for (layout, roots, firmware, bootenv) in [
            (
                FIRMWARE_LAYOUT,
                ["/dev/mmcblk0p5", "/dev/mmcblk0p6"],
                ["/dev/mmcblk0p2", "/dev/mmcblk0p3"],
                card.paths.bootenv.as_path(),
            ),
            (
                UEFI_LAYOUT,
                ["/dev/vda5", "/dev/vda6"],
                ["/dev/vda2", "/dev/vda3"],
                Path::new("/dev/vda4"),
            ),
        ] {
            std::fs::write(&card.paths.cmdline, format!("quiet hatos.layout={layout}")).unwrap();
            if layout == UEFI_LAYOUT && !cfg!(target_arch = "x86_64") {
                assert!(live.boot_layout().is_err());
                continue;
            }
            assert_eq!(live.bootenv_device().unwrap(), bootenv);
            for ((slot, root), bank) in [Slot::A, Slot::B].into_iter().zip(roots).zip(firmware) {
                assert_eq!(live.root_device(slot).unwrap(), Path::new(root));
                assert_eq!(live.firmware_device(slot).unwrap(), Path::new(bank));
            }
        }
        std::fs::write(&card.paths.cmdline, "hatos.layout=unknown").unwrap();
        assert!(live.bootenv_device().is_err());
    }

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
