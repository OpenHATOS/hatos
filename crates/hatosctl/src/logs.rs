use crate::timespec::TimeArg;
use hatos_service::{JournalEntry, JournalPage};
use regex::{Regex, RegexBuilder};
use std::{
    collections::VecDeque,
    error::Error,
    io::Write,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[derive(Debug, Default)]
pub struct LogOptions {
    pub unit: Option<String>,
    pub follow: bool,
    pub lines: Option<u64>,
    pub grep: Option<String>,
    pub ignore_case: bool,
    pub streams: Option<Vec<String>>,
    pub since: Option<TimeArg>,
    pub until: Option<TimeArg>,
}
pub struct Filter {
    streams: Option<Vec<String>>,
    since: u64,
    until: u64,
    regex: Option<Regex>,
}
impl Filter {
    pub fn new(options: &LogOptions, now: u64) -> Result<Self, String> {
        let since = options.since.as_ref().map_or(0, |t| t.resolve(now));
        let until = options.until.as_ref().map_or(u64::MAX, |t| t.resolve(now));
        if since > until {
            return Err("--since is later than --until".into());
        }
        let regex = options
            .grep
            .as_ref()
            .map(|p| {
                RegexBuilder::new(p)
                    .case_insensitive(options.ignore_case)
                    .build()
            })
            .transpose()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            streams: options.streams.clone(),
            since,
            until,
            regex,
        })
    }
    pub fn matches(&self, entry: &JournalEntry) -> bool {
        self.streams
            .as_ref()
            .is_none_or(|s| s.contains(&entry.stream))
            && (self.since..=self.until).contains(&entry.unix_ms)
            && self
                .regex
                .as_ref()
                .is_none_or(|r| r.is_match(&entry.message))
    }
}
pub trait JournalSource {
    fn page(&mut self, cursor: u64, unit: Option<&str>) -> Result<JournalPage, Box<dyn Error>>;
}
pub trait Clock {
    fn now_ms(&mut self) -> u64;
    fn sleep(&mut self);
}
pub struct SystemClock;
pub fn system_now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}
impl Clock for SystemClock {
    fn now_ms(&mut self) -> u64 {
        system_now_ms()
    }
    fn sleep(&mut self) {
        std::thread::sleep(Duration::from_millis(250));
    }
}
fn render(entry: &JournalEntry, out: &mut impl Write) -> std::io::Result<()> {
    let mut message = String::new();
    for ch in entry.message.chars() {
        if ch.is_control() {
            message.extend(ch.escape_default());
        } else {
            message.push(ch);
        }
    }
    let suffix = if entry.truncated { " [truncated]" } else { "" };
    writeln!(
        out,
        "{}.{:03} {}[{}] {}: {message}{suffix}",
        entry.unix_ms / 1000,
        entry.unix_ms % 1000,
        entry.unit,
        entry.pid,
        entry.stream
    )
}
pub fn run(
    src: &mut impl JournalSource,
    clock: &mut impl Clock,
    options: &LogOptions,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(), Box<dyn Error>> {
    let filter = Filter::new(options, clock.now_ms())?;
    let mut cursor = 0;
    let mut end = None;
    let mut buffered = VecDeque::new();
    loop {
        let page = src.page(cursor, options.unit.as_deref())?;
        let snapshot = *end.get_or_insert(page.latest);
        if page.skipped {
            writeln!(err, "hatosctl: journal entries expired while reading")?;
        }
        for entry in page
            .entries
            .iter()
            .filter(|e| (options.follow || e.sequence <= snapshot) && filter.matches(e))
        {
            if let Some(limit) = options.lines {
                if limit > 0 {
                    if u64::try_from(buffered.len()).unwrap_or(u64::MAX) >= limit {
                        buffered.pop_front();
                    }
                    buffered.push_back(entry.clone());
                }
            } else {
                render(entry, out)?;
            }
        }
        out.flush()?;
        cursor = page.cursor;
        if cursor >= snapshot {
            break;
        }
    }
    for entry in &buffered {
        render(entry, out)?;
    }
    out.flush()?;
    if !options.follow {
        return Ok(());
    }
    loop {
        let deadline_passed = options.until.is_some() && clock.now_ms() > filter.until;
        let page = src.page(cursor, options.unit.as_deref())?;
        if page.skipped {
            writeln!(err, "hatosctl: journal entries expired while reading")?;
        }
        for entry in page.entries.iter().filter(|e| filter.matches(e)) {
            render(entry, out)?;
        }
        out.flush()?;
        cursor = page.cursor;
        if cursor == page.latest {
            if deadline_passed {
                return Ok(());
            }
            clock.sleep();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Fake {
        entries: Vec<JournalEntry>,
        calls: Vec<u64>,
        evict_at: Option<usize>,
        append_at: Option<(usize, JournalEntry)>,
    }
    // Mirrors the paging semantics in crates/hatos-init/src/journal.rs.
    impl JournalSource for Fake {
        fn page(&mut self, cursor: u64, unit: Option<&str>) -> Result<JournalPage, Box<dyn Error>> {
            self.calls.push(cursor);
            if self.evict_at == Some(self.calls.len()) {
                self.entries.drain(..10);
            }
            if self
                .append_at
                .as_ref()
                .is_some_and(|(n, _)| *n == self.calls.len())
            {
                let (_, e) = self.append_at.take().unwrap();
                self.entries.push(e);
            }
            let latest = self.entries.last().map_or(0, |e| e.sequence);
            let oldest = self.entries.first().map_or(1, |e| e.sequence);
            let entries: Vec<_> = self
                .entries
                .iter()
                .filter(|e| e.sequence > cursor && unit.is_none_or(|u| u == e.unit))
                .take(8)
                .cloned()
                .collect();
            let next = if entries.len() == 8 {
                entries.last().unwrap().sequence
            } else {
                latest
            };
            Ok(JournalPage {
                entries,
                cursor: next,
                latest,
                skipped: cursor != 0 && cursor < oldest - 1,
            })
        }
    }
    struct TestClock {
        now: u64,
    }
    impl Clock for TestClock {
        fn now_ms(&mut self) -> u64 {
            self.now
        }
        fn sleep(&mut self) {
            self.now += 1;
        }
    }
    fn entry(n: u64) -> JournalEntry {
        JournalEntry {
            sequence: n,
            unix_ms: n * 1000,
            unit: if n.is_multiple_of(2) { "a" } else { "b" }.into(),
            pid: 1,
            stream: if n.is_multiple_of(2) {
                "stderr"
            } else {
                "stdout"
            }
            .into(),
            message: format!("entry {n}"),
            truncated: false,
        }
    }
    fn execute(src: &mut Fake, options: &LogOptions, now: u64) -> (String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        run(src, &mut TestClock { now }, options, &mut out, &mut err).unwrap();
        (
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }
    #[test]
    fn history_oracle() {
        let entries: Vec<_> = (1..=30).map(entry).collect();
        for limit in [0, 1, 7, 8, 9, 30, 40] {
            for unit in [None, Some("a".to_owned())] {
                let options = LogOptions {
                    lines: Some(limit),
                    unit,
                    grep: Some("entry (1|2)".into()),
                    streams: Some(vec!["stderr".into()]),
                    since: Some(TimeArg::AbsoluteMs(5000)),
                    until: Some(TimeArg::AbsoluteMs(28000)),
                    ..LogOptions::default()
                };
                let filter = Filter::new(&options, 0).unwrap();
                let mut expected: Vec<_> = entries
                    .iter()
                    .filter(|e| {
                        options.unit.as_ref().is_none_or(|u| u == &e.unit) && filter.matches(e)
                    })
                    .collect();
                let start = expected
                    .len()
                    .saturating_sub(usize::try_from(limit).unwrap());
                expected.drain(..start);
                let mut oracle = Vec::new();
                for e in expected {
                    render(e, &mut oracle).unwrap();
                }
                let (actual, _) = execute(
                    &mut Fake {
                        entries: entries.clone(),
                        ..Fake::default()
                    },
                    &options,
                    0,
                );
                assert_eq!(actual.as_bytes(), oracle);
            }
        }
        assert_eq!(
            execute(&mut Fake::default(), &LogOptions::default(), 0).0,
            ""
        );
    }
    #[test]
    fn expiry_and_follow_handoff() {
        for lines in [None, Some(30)] {
            let mut src = Fake {
                entries: (1..=20).map(entry).collect(),
                evict_at: Some(2),
                ..Fake::default()
            };
            let (out, err) = execute(
                &mut src,
                &LogOptions {
                    lines,
                    ..LogOptions::default()
                },
                0,
            );
            assert!(err.contains("expired"));
            assert_eq!(out.lines().count(), 18);
        }
        let mut src = Fake {
            entries: (1..=10).map(entry).collect(),
            append_at: Some((3, entry(11))),
            ..Fake::default()
        };
        let options = LogOptions {
            lines: Some(2),
            follow: true,
            until: Some(TimeArg::AbsoluteMs(11000)),
            ..LogOptions::default()
        };
        let (out, _) = execute(&mut src, &options, 12000);
        assert_eq!(out.lines().count(), 3);
        assert!(out.contains("entry 9\n"));
        assert!(out.contains("entry 10\n"));
        assert!(out.contains("entry 11\n"));
        assert_eq!(src.calls, [0, 8, 10]);
    }
    #[test]
    fn raw_regex_and_inclusive_bounds() {
        let mut e = entry(1);
        e.message = "É\t".into();
        e.truncated = true;
        let o = LogOptions {
            grep: Some("é\\t".into()),
            ignore_case: true,
            since: Some(TimeArg::AbsoluteMs(1000)),
            until: Some(TimeArg::AbsoluteMs(1000)),
            ..LogOptions::default()
        };
        assert!(Filter::new(&o, 0).unwrap().matches(&e));
        let o = LogOptions {
            grep: Some("truncated".into()),
            ..LogOptions::default()
        };
        assert!(!Filter::new(&o, 0).unwrap().matches(&e));
    }
    #[test]
    fn deadline_sampled_before_live_request() {
        use std::{cell::Cell, rc::Rc};
        struct SharedClock(Rc<Cell<u64>>);
        impl Clock for SharedClock {
            fn now_ms(&mut self) -> u64 {
                self.0.get()
            }
            fn sleep(&mut self) {}
        }
        struct Script {
            now: Rc<Cell<u64>>,
            calls: usize,
        }
        impl JournalSource for Script {
            fn page(
                &mut self,
                _cursor: u64,
                _: Option<&str>,
            ) -> Result<JournalPage, Box<dyn Error>> {
                self.calls += 1;
                match self.calls {
                    1 => Ok(JournalPage {
                        entries: vec![],
                        cursor: 0,
                        latest: 0,
                        skipped: false,
                    }),
                    2 => {
                        self.now.set(11);
                        Ok(JournalPage {
                            entries: vec![],
                            cursor: 0,
                            latest: 0,
                            skipped: false,
                        })
                    }
                    3 => {
                        let mut e = entry(1);
                        e.unix_ms = 10;
                        Ok(JournalPage {
                            entries: vec![e],
                            cursor: 1,
                            latest: 2,
                            skipped: false,
                        })
                    }
                    4 => Ok(JournalPage {
                        entries: vec![],
                        cursor: 2,
                        latest: 2,
                        skipped: false,
                    }),
                    _ => panic!("unexpected request"),
                }
            }
        }
        let now = Rc::new(Cell::new(9));
        let mut src = Script {
            now: now.clone(),
            calls: 0,
        };
        let options = LogOptions {
            follow: true,
            until: Some(TimeArg::AbsoluteMs(10)),
            ..LogOptions::default()
        };
        let mut out = Vec::new();
        run(
            &mut src,
            &mut SharedClock(now),
            &options,
            &mut out,
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(src.calls, 4);
        assert_eq!(String::from_utf8(out).unwrap().lines().count(), 1);
    }
}
