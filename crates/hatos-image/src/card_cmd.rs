//! CLI entry points for a physical plan, flash, readback and recovery.

use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};

use crate::{
    card::{CardUse, InspectedCard},
    card_fingerprint::InitialFingerprint,
    card_image::CardImage,
    card_record::{Record, Store},
    card_sys,
    cli::Args,
};

pub(crate) fn run(command: &str, mut args: Args, out: &mut dyn Write) -> io::Result<()> {
    let device = args.required("--device")?;
    let image = args.required("--image")?;
    let allow_loop = args.flag("--allow-loop-fixture");
    let explicit = args.value_os("--state-dir")?.map(PathBuf::from);
    let recovering = command == "recover-card";
    let initial = if matches!(command, "verify-card" | "recover-card") {
        None
    } else {
        args.value("--initial-fingerprint")?
            .map(|text| text.parse())
            .transpose()?
    };
    let token = if matches!(command, "flash" | "recover-card") {
        args.value("--token")?
    } else {
        None
    };
    let full = command == "verify-card" && args.flag("--full");
    args.finish()?;

    let (name, loop_fixture) = card_sys::card_name(&device, allow_loop)?;
    let store = Store::new(name, explicit)?;
    let recorded = store.read()?;
    if recorded.is_some() && initial.is_some() {
        return Err(crate::invalid(
            "an initial fingerprint cannot override a recorded card",
        ));
    }
    if !recovering && recorded.is_none() && initial.is_none() {
        return Err(crate::invalid(format!(
            "no recorded or owner-approved fingerprint for {name}"
        )));
    }
    let options = Operation {
        device: &device,
        image: &image,
        allow_loop,
        store: &store,
        recorded: recorded.as_ref(),
        initial: initial.as_ref(),
    };
    match command {
        "flash" => flash(
            &options,
            token
                .as_deref()
                .ok_or_else(|| crate::invalid("--token is required"))?,
            loop_fixture,
            out,
        ),
        "flash-plan" => plan(&options, out),
        "recover-card" => recover(
            &options,
            token
                .as_deref()
                .ok_or_else(|| crate::invalid("--token is required"))?,
            loop_fixture,
            out,
        ),
        _ => verify(&options, full, out),
    }
}

struct Operation<'a> {
    device: &'a Path,
    image: &'a Path,
    allow_loop: bool,
    store: &'a Store,
    recorded: Option<&'a Record>,
    initial: Option<&'a InitialFingerprint>,
}

impl Operation<'_> {
    fn inspect(&self, file: &File) -> io::Result<InspectedCard> {
        let card = InspectedCard::inspect(self.device, file, self.allow_loop)?;
        if let Some(record) = self.recorded {
            self.store.matches(record, self.device, &card.fingerprint)?;
        } else if let Some(expected) = self.initial {
            expected.check(&card.fingerprint)?;
        }
        Ok(card)
    }
}

fn open_readonly(path: &Path, recipe: &str) -> io::Result<File> {
    File::open(path).map_err(|error| {
        if error.kind() == io::ErrorKind::PermissionDenied {
            return io::Error::new(
                error.kind(),
                format!(
                    "Cannot open {} for inspection. The owner can run sudo just {recipe} {}",
                    path.display(),
                    path.display()
                ),
            );
        }
        error
    })
}

fn plan(options: &Operation<'_>, out: &mut dyn Write) -> io::Result<()> {
    let fd = open_readonly(options.device, "sd-flash-plan")?;
    let card = options.inspect(&fd)?;
    writeln!(
        out,
        "Device: {} ({})",
        options.device.display(),
        card.block.device
    )?;
    writeln!(out, "Disk sequence: {}", card.block.disk_sequence)?;
    writeln!(
        out,
        "Bytes: {} ({} sectors of {} bytes)",
        card.block.size_bytes,
        card.block.size_bytes / u64::from(card.block.logical_block),
        card.block.logical_block
    )?;
    writeln!(
        out,
        "Removable: {}  Transport: {:?}",
        card.disk.removable, card.disk.transport
    )?;
    let [vendor, model, serial] = card_sys::device_description(&card.disk)?;
    writeln!(
        out,
        "Vendor: {}  Model: {}  Serial: {}",
        vendor.as_deref().unwrap_or("-"),
        model.as_deref().unwrap_or("-"),
        serial.as_deref().unwrap_or("-")
    )?;
    for (index, device) in &card.disk.partitions {
        let info = card
            .fingerprint
            .parts
            .iter()
            .find(|part| u32::from(part.index) == *index);
        writeln!(out, "Partition {index} ({device}): {info:?}")?;
    }
    let kind = if options.recorded.is_some() {
        "recorded"
    } else {
        "initial"
    };
    writeln!(out, "fingerprint: match ({kind})")?;
    card.check_unused()?;
    let image = CardImage::open(options.image)?;
    writeln!(out, "Image layout: {}", image.kind.name())?;
    writeln!(
        out,
        "This erases the first {} bytes of the device.",
        image.end()
    )?;
    writeln!(out, "token: {}", card.token())
}

fn flash(
    options: &Operation<'_>,
    token: &str,
    loop_fixture: bool,
    out: &mut dyn Write,
) -> io::Result<()> {
    let image = CardImage::open(options.image)?;
    CardImage::check_tools()?;
    let fd =
        card_sys::open_exclusive(options.device, true).map_err(|error| match error.kind() {
            io::ErrorKind::ResourceBusy => busy_diagnostic(options.device, loop_fixture),
            io::ErrorKind::PermissionDenied => io::Error::new(
                error.kind(),
                format!(
                    "Permission denied. The owner can run sudo just sd-flash {} {token}",
                    options.device.display()
                ),
            ),
            _ => error,
        })?;
    let card = options.inspect(&fd)?;
    check_card_for_token(&card, token)?;
    if !card_sys::can_refresh_partitions()? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "Refreshing the partition table requires CAP_SYS_ADMIN. The owner can run sudo just sd-flash {} {token}",
                options.device.display()
            ),
        ));
    }
    let pending = options.store.prepare()?;
    let disk_id = image.write(&fd, card.fingerprint.disk_id, loop_fixture, out)?;
    card_sys::refresh_partitions(&fd)?;
    let fingerprint = image.verify(&fd, card.block.size_bytes, disk_id, false)?;
    pending.publish(
        options.device.to_path_buf(),
        std::fs::canonicalize(options.image)?,
        image.generation,
        image.kind,
        fingerprint,
    )?;
    report_recorded(&card, out)
}

fn recover(
    options: &Operation<'_>,
    token: &str,
    loop_fixture: bool,
    out: &mut dyn Write,
) -> io::Result<()> {
    let fd = card_sys::open_exclusive(options.device, false).map_err(|error| {
        if error.kind() == io::ErrorKind::ResourceBusy {
            return busy_diagnostic(options.device, loop_fixture);
        }
        error
    })?;
    if options.store.read()?.is_some() {
        return Err(crate::invalid(
            "card already has a fingerprint record; use verify-card",
        ));
    }
    let card = options.inspect(&fd)?;
    check_card_for_token(&card, token)?;
    let disk_id = card
        .fingerprint
        .disk_id
        .filter(|id| *id != 0)
        .ok_or_else(|| crate::invalid("the card has no flash disk identifier"))?;
    let image = CardImage::open(options.image)?;
    CardImage::check_tools()?;
    writeln!(out, "Reading back {} bytes from the card.", image.end())?;
    out.flush()?;
    let fingerprint = image.verify(&fd, card.block.size_bytes, disk_id, true)?;
    options.store.prepare()?.publish(
        options.device.to_path_buf(),
        std::fs::canonicalize(options.image)?,
        image.generation,
        image.kind,
        fingerprint,
    )?;
    report_recorded(&card, out)
}

fn check_card_for_token(card: &InspectedCard, token: &str) -> io::Result<()> {
    if token != card.token() {
        return Err(crate::invalid(
            "the token does not match this disk attachment; use the token from its flash plan",
        ));
    }
    card.check_unused()
}

fn report_recorded(card: &InspectedCard, out: &mut dyn Write) -> io::Result<()> {
    writeln!(out, "Readback verified and card fingerprint recorded.")?;
    writeln!(
        out,
        "The owner can eject with: udisksctl power-off -b /dev/block/{}",
        card.block.device
    )
}

fn busy_diagnostic(path: &Path, loop_fixture: bool) -> io::Error {
    let diagnostic = (|| {
        let device = card_sys::path_device(path, loop_fixture)?;
        let disk = card_sys::sys_disk(device)?;
        let uses = crate::card::live_uses(device, &disk, &card_sys::mounts()?, &card_sys::swaps()?);
        let lines = uses.iter().map(CardUse::to_string).collect::<Vec<_>>();
        Ok::<_, io::Error>(if lines.is_empty() {
            "no mount or swap found".to_owned()
        } else {
            lines.join("\n")
        })
    })()
    .unwrap_or_else(|error| format!("unable to inspect busy device: {error}"));
    io::Error::new(
        io::ErrorKind::ResourceBusy,
        format!(
            "exclusive card open refused: device is busy\n{diagnostic}\nAsk the owner to release the listed mounts or swap before retrying."
        ),
    )
}

/// A card flashed with one layout is verified only against an image of that layout.
fn check_recorded_layout(record: &Record, image: crate::mbr::LayoutKind) -> io::Result<()> {
    let recorded = record.layout_kind()?;
    if recorded != image {
        return Err(crate::invalid(format!(
            "the card was flashed with the {} layout but the image is {}",
            recorded.name(),
            image.name()
        )));
    }
    Ok(())
}

fn verify(options: &Operation<'_>, full: bool, out: &mut dyn Write) -> io::Result<()> {
    let file = open_readonly(options.device, "sd-verify")?;
    let card = options.inspect(&file)?;
    card.check_unused()?;
    let record = options
        .recorded
        .ok_or_else(|| crate::invalid("no fingerprint record; flash the card first"))?;
    let disk_id = record
        .fingerprint
        .disk_id
        .ok_or_else(|| crate::invalid("the record has no disk identifier"))?;
    let image = CardImage::open(options.image)?;
    check_recorded_layout(record, image.kind)?;
    if image.generation != record.generation {
        return Err(crate::invalid(
            "image generation differs from the recorded card generation",
        ));
    }
    image.verify(&file, card.block.size_bytes, disk_id, full)?;
    writeln!(
        out,
        "Card verified against image generation {}.",
        image.generation
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card_fingerprint::CardFingerprint;

    #[test]
    fn rejects_unapproved_card_before_opening_and_never_emits_a_token() {
        let state = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        let error = run(
            "flash-plan",
            Args::new([
                "--device",
                "/dev/disk/by-id/test-nonexistent-device",
                "--image",
                "nonexistent.img",
                "--state-dir",
                state.path().to_str().unwrap(),
            ]),
            &mut out,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("no recorded or owner-approved fingerprint")
        );
        assert_eq!(out, [] as [u8; 0]);
    }

    #[test]
    fn initial_fingerprint_cannot_override_a_saved_record() {
        let state = tempfile::tempdir().unwrap();
        let device = "/dev/disk/by-id/test-nonexistent-device";
        Store::new("test-nonexistent-device", Some(state.path().into()))
            .unwrap()
            .prepare()
            .unwrap()
            .publish(
                device.into(),
                "test.img".into(),
                "test-generation".into(),
                crate::mbr::LayoutKind::Single,
                CardFingerprint {
                    size_bytes: 4096,
                    logical_block: 512,
                    disk_id: Some(31),
                    parts: Vec::new(),
                },
            )
            .unwrap();
        let mut out = Vec::new();
        let error = run(
            "flash",
            Args::new([
                "--device",
                device,
                "--image",
                "nonexistent.img",
                "--token",
                "test",
                "--state-dir",
                state.path().to_str().unwrap(),
                "--initial-fingerprint",
                "size=4096,sector=512,parts=0",
            ]),
            &mut out,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cannot override a recorded card")
        );
        assert_eq!(out, [] as [u8; 0]);
    }

    #[test]
    fn a_card_is_verified_only_against_its_recorded_layout() {
        use crate::mbr::LayoutKind::{Ab1, Single};
        let record = |layout: &str| Record {
            device: "d".into(),
            image: "i".into(),
            generation: "g".into(),
            layout: layout.into(),
            flashed_at_unix: 0,
            fingerprint: CardFingerprint {
                size_bytes: 0,
                logical_block: 512,
                disk_id: None,
                parts: Vec::new(),
            },
        };
        assert!(check_recorded_layout(&record("ab1"), Ab1).is_ok());
        assert!(check_recorded_layout(&record("single"), Single).is_ok());
        let error = check_recorded_layout(&record("single"), Ab1).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("single layout but the image is ab1")
        );
        assert!(check_recorded_layout(&record("ab1"), Single).is_err());
    }
}
