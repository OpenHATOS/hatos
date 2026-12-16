//! Keep an offline wall-time floor across boots of an RTC-less guest.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

// Match PID 1's minimum seed and bound corrupt records to dates before 2100.
const VALID: std::ops::Range<u64> = 1_577_836_800..4_102_444_800;
const NAME: &str = "clock-unix";

fn saved(dir: &Path) -> io::Result<u64> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(NAME))
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(12).read_to_end(&mut bytes)?;
    Ok(std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| s.strip_suffix('\n'))
        .filter(|s| s.len() == 10)
        .and_then(|s| s.parse().ok())
        .filter(|s| VALID.contains(s))
        .unwrap_or_else(|| {
            eprintln!("Ignoring invalid clock checkpoint");
            0
        }))
}

fn checkpoint(dir: &Path, floor: &mut u64, now: u64) -> io::Result<()> {
    if now <= *floor || !VALID.contains(&now) {
        return Ok(());
    }
    let tmp = dir.join("clock-unix.new");
    match fs::remove_file(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    writeln!(file, "{now}")?;
    file.sync_all()?;
    fs::rename(tmp, dir.join(NAME))?;
    File::open(dir)?.sync_all()?;
    *floor = now;
    Ok(())
}

fn restore(
    dir: &Path,
    now: impl FnOnce() -> u64,
    set: impl FnOnce(u64) -> io::Result<()>,
) -> io::Result<u64> {
    let mut floor = saved(dir)?;
    let current = now();
    if current < floor {
        set(floor)?;
        println!("Restored offline clock to {floor}");
    } else {
        checkpoint(dir, &mut floor, current)?;
    }
    Ok(floor)
}

fn seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[expect(
    unsafe_code,
    reason = "Set guest CLOCK_REALTIME from a validated checkpoint"
)]
fn set_clock(seconds: u64) -> io::Result<()> {
    let time = libc::timespec {
        tv_sec: seconds.cast_signed(),
        tv_nsec: 0,
    };
    // SAFETY: time is an initialized timespec valid for the duration of the call.
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &raw const time) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn tick(
    dir: &Path,
    floor: &mut Option<u64>,
    now: impl FnOnce() -> u64,
    set: impl FnOnce(u64) -> io::Result<()>,
) -> io::Result<()> {
    if !dir.try_exists()? {
        *floor = None;
        return Ok(());
    }
    match floor {
        None => *floor = Some(restore(dir, now, set)?),
        Some(value) => checkpoint(dir, value, now())?,
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let dir = Path::new("/data/var/lib/hatos");
    let mut floor = None;
    let mut update = || {
        if let Err(error) = tick(dir, &mut floor, seconds, set_clock) {
            eprintln!("Clock checkpoint: {error}");
        }
    };
    update();
    hatos_service::ready()?;
    loop {
        std::thread::sleep(Duration::from_secs(300));
        update();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn untouched(_: u64) -> io::Result<()> {
        panic!("unexpected clock change")
    }

    #[test]
    fn checkpoints_only_move_forward_and_recover_from_interrupted_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut floor = None;
        fs::write(dir.join("clock-unix.new"), "partial").unwrap();
        for (now, expected) in [
            (0, 0),
            (VALID.start, VALID.start),
            (VALID.start + 300, VALID.start + 300),
            (VALID.start, VALID.start + 300),
            (VALID.end, VALID.start + 300),
        ] {
            tick(dir, &mut floor, || now, untouched).unwrap();
            assert_eq!(floor, Some(expected));
            assert_eq!(saved(dir).unwrap(), expected);
        }
    }

    #[test]
    fn restores_only_on_startup_and_retries_failed_set() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut floor = None;
        fs::write(dir.join(NAME), "1800000000\n").unwrap();
        assert!(
            tick(
                dir,
                &mut floor,
                || 0,
                |_| Err(io::Error::other("set failed"))
            )
            .is_err()
        );
        assert_eq!(floor, None);
        let mut applied = None;
        tick(
            dir,
            &mut floor,
            || VALID.start,
            |v| {
                applied = Some(v);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(applied, Some(1_800_000_000));
        tick(dir, &mut floor, || VALID.start, untouched).unwrap();
        assert_eq!(
            restore(dir, || 1_900_000_000, untouched).unwrap(),
            1_900_000_000
        );
    }

    #[test]
    fn invalid_records_do_not_set_time() {
        let tmp = tempfile::tempdir().unwrap();
        for data in [
            "",
            "1800000000",
            "1800000000\nextra",
            "1577836799\n",
            "4102444800\n",
            "xxxxxxxxxx\n",
        ] {
            fs::write(tmp.path().join(NAME), data).unwrap();
            assert_eq!(restore(tmp.path(), || 0, untouched).unwrap(), 0);
        }
    }

    #[test]
    fn missing_storage_and_failed_replacement_preserve_previous_record() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut floor = Some(VALID.start);
        tick(
            &dir.join("absent"),
            &mut floor,
            || unreachable!(),
            untouched,
        )
        .unwrap();
        assert_eq!(floor, None);
        fs::write(dir.join(NAME), "1800000000\n").unwrap();
        fs::create_dir(dir.join("clock-unix.new")).unwrap();
        assert!(tick(dir, &mut floor, || 1_900_000_000, untouched).is_err());
        assert_eq!(saved(dir).unwrap(), 1_800_000_000);
        fs::rename(dir.join(NAME), dir.join("alias")).unwrap();
        std::os::unix::fs::symlink(dir.join("alias"), dir.join(NAME)).unwrap();
        assert!(saved(dir).is_err());
    }
}
