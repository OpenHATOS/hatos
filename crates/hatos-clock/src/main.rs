//! Keep an offline wall-time floor across boots of an RTC-less guest.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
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

fn seed(cmdline: &str) -> u64 {
    cmdline
        .split_whitespace()
        .find_map(|arg| arg.strip_prefix("hatos.clock_unix="))
        .and_then(|value| value.parse().ok())
        .filter(|value| VALID.contains(value))
        .unwrap_or(0)
}

// Only the boot seed, stored record and monotonic elapsed time contribute
// to future boots. Realtime is sampled solely to avoid setting it back.
struct Clock {
    seconds: u64,
    since: Instant,
    saved: Option<u64>,
}

impl Clock {
    fn new(cmdline: &str, since: Instant) -> Self {
        Self {
            seconds: seed(cmdline),
            since,
            saved: None,
        }
    }

    fn tick(
        &mut self,
        dir: &Path,
        instant: Instant,
        realtime: impl FnOnce() -> u64,
        set: impl FnOnce(u64) -> io::Result<()>,
    ) -> io::Result<()> {
        if !dir.try_exists()? {
            self.saved = None;
            return Ok(());
        }
        let elapsed = instant.duration_since(self.since).as_secs();
        let mut estimate = if self.seconds == 0 {
            0
        } else {
            self.seconds.saturating_add(elapsed)
        };
        if self.saved.is_none() {
            let previous = saved(dir)?;
            estimate = previous.max(estimate);
            if estimate > realtime() {
                set(estimate)?;
                println!("Restored offline clock to {estimate}");
            }
            self.seconds = estimate;
            self.since = instant;
            self.saved = Some(previous);
        }
        if let Some(last) = &mut self.saved {
            checkpoint(dir, last, estimate)?;
        }
        Ok(())
    }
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

fn main() -> io::Result<()> {
    let dir = Path::new("/data/var/lib/hatos");
    let mut clock = Clock::new(&fs::read_to_string("/proc/cmdline")?, Instant::now());
    let mut update = || {
        if let Err(error) = clock.tick(dir, Instant::now(), seconds, set_clock) {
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
        let mut floor = 0;
        fs::write(dir.join("clock-unix.new"), "partial").unwrap();
        for (now, expected) in [
            (0, 0),
            (VALID.start, VALID.start),
            (VALID.start + 300, VALID.start + 300),
            (VALID.start, VALID.start + 300),
            (VALID.end, VALID.start + 300),
        ] {
            checkpoint(dir, &mut floor, now).unwrap();
            assert_eq!(floor, expected);
            assert_eq!(saved(dir).unwrap(), expected);
        }
    }

    #[test]
    fn ignores_runtime_wall_time_when_saving() {
        let tmp = tempfile::tempdir().unwrap();
        let start = Instant::now();
        let mut clock = Clock::new(
            "quiet hatos.clock_unix=1800000000 hatos.clock_unix=1900000000",
            start,
        );
        for seconds in [0, 300, 600] {
            clock
                .tick(
                    tmp.path(),
                    start + Duration::from_secs(seconds),
                    || 2_000_000_000,
                    untouched,
                )
                .unwrap();
            assert_eq!(saved(tmp.path()).unwrap(), 1_800_000_000 + seconds);
        }
    }

    #[test]
    fn restores_only_on_startup_and_retries_failed_set() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let start = Instant::now();
        let mut clock = Clock::new("hatos.clock_unix=1600000000", start);
        fs::write(dir.join(NAME), "1800000000\n").unwrap();
        assert!(
            clock
                .tick(dir, start, || 0, |_| Err(io::Error::other("set failed")))
                .is_err()
        );
        assert_eq!(clock.saved, None);
        let mut applied = None;
        clock
            .tick(
                dir,
                start,
                || VALID.start,
                |v| {
                    applied = Some(v);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(applied, Some(1_800_000_000));
        clock
            .tick(
                dir,
                start + Duration::from_secs(300),
                || VALID.start,
                untouched,
            )
            .unwrap();
        assert_eq!(saved(dir).unwrap(), 1_800_000_300);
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
            let start = Instant::now();
            let mut clock = Clock::new("hatos.clock_unix=1", start);
            clock.tick(tmp.path(), start, || 0, untouched).unwrap();
            assert_eq!(clock.saved, Some(0));
        }
    }

    #[test]
    fn missing_storage_and_failed_replacement_preserve_previous_record() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let start = Instant::now();
        let mut clock = Clock::new("hatos.clock_unix=1900000000", start);
        clock
            .tick(&dir.join("absent"), start, || unreachable!(), untouched)
            .unwrap();
        assert_eq!(clock.saved, None);
        fs::write(dir.join(NAME), "1800000000\n").unwrap();
        fs::create_dir(dir.join("clock-unix.new")).unwrap();
        assert!(clock.tick(dir, start, || 1_900_000_000, untouched).is_err());
        assert_eq!(saved(dir).unwrap(), 1_800_000_000);
        fs::rename(dir.join(NAME), dir.join("alias")).unwrap();
        std::os::unix::fs::symlink(dir.join("alias"), dir.join(NAME)).unwrap();
        assert!(saved(dir).is_err());
    }
}
