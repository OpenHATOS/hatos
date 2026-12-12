//! Interactive x86-64 Linux live installer. Never run against host disks.
mod cli;
mod device;
mod efi;
mod gpt;
mod install;
mod layout;
mod platform;
mod screen;

use anyhow::{Context, Result};
use screen::{Page, Screen};
use std::{fs, path::Path, thread, time::Duration};

fn main() -> Result<()> {
    platform::mount_virtual_filesystems()?;
    let mut screen = Screen::open().context("opening installer console")?;
    match run(&mut screen) {
        Ok(Some(number)) => {
            println!("HATOS installer: INSTALL OK Boot{number:04X}");
            screen.show(Page::Result(
                "Installation complete",
                "HATOS is first in the UEFI boot order. Start the computer from its NVMe disk.",
                false,
            ));
        }
        Ok(None) => {
            println!("HATOS installer: CANCELLED");
            screen.show(Page::Result(
                "Installation cancelled",
                "No changes were written to the disk.",
                false,
            ));
        }
        Err(e) => {
            eprintln!("HATOS installer: ERROR: {e:#}");
            screen.show(Page::Result(
                "Installation stopped",
                &format!("{e:#}"),
                true,
            ));
        }
    }
    while !matches!(screen.key()?, b'\r' | b'\n') {}
    Err(platform::power_off().into())
}

fn run(screen: &mut Screen) -> Result<Option<u16>> {
    let root = Path::new("/sys/block");
    // A PCI NVMe controller can complete namespace discovery after /init starts.
    let cmdline = fs::read_to_string("/proc/cmdline")?;
    let target = cli::target(&cmdline)?;
    let mut candidate = device::scan(root, target)?;
    for _ in 0..50 {
        if candidate.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
        candidate = device::scan(root, target)?;
    }
    let disk = candidate.with_context(|| {
        target.map_or_else(
            || "no NVMe disk found".to_owned(),
            |path| format!("selected NVMe disk {path} not found"),
        )
    })?;
    let layout = layout::Layout::from_disk_sectors(disk.sectors)?;
    let registration = efi::Registration::prepare(Path::new(platform::VARIABLES))?;
    let file = disk.open()?;
    let challenge = format!("erase {}", disk.name);
    let mut answer = String::new();
    screen.show(Page::Confirm(&disk, &challenge, &answer));
    println!("HATOS installer: CONFIRM {}", disk.path().display());
    loop {
        match cli::input(&mut answer, screen.key()?, &challenge) {
            cli::Action::Cancel => return Ok(None),
            cli::Action::Install => break,
            cli::Action::Edit => screen.show(Page::Confirm(&disk, &challenge, &answer)),
        }
    }
    screen.show(Page::Progress("Checking the installation images"));
    let images = install::Images::open(Path::new("/payload"))?;
    anyhow::ensure!(
        device::scan(root, target)?.as_ref() == Some(&disk),
        "target changed; refusing to install"
    );
    let esp = images
        .write(&file, &layout, |part| {
            println!("HATOS installer: writing {part}");
            screen.show(Page::Progress(&format!("Writing {part}")));
        })
        .context("disk write failed; installation is incomplete")?;
    screen.show(Page::Progress("Registering the UEFI boot entry"));
    registration
        .register(layout.partitions[0], esp)
        .context("disk written but UEFI registration failed")?;
    Ok(Some(registration.number))
}
