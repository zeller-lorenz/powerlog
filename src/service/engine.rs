//! The work of the service, independent of whether it runs as a service or in a console:
//! keep the ETW session alive, write presses and everything else that matters to disk.

use std::io;
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use crate::etw::{self, json_fields, Decoder, Lost, RawEvent, Session, Signal};
use crate::service::journal::{self, Journal};
use crate::service::press;
use crate::win::{err_text, fmt_time, guid_eq, hex, js, now};

pub const PRESSES: &str = "events.jsonl";
pub const UNKNOWN: &str = "unknown.jsonl";
pub const SERVICE: &str = "service.jsonl";

const CHECK: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(30);

pub enum In {
    /// From the ETW session with this running number.
    Etw(u32, Signal),
    /// Finish, with the reason for the log.
    Stop(&'static str),
}

pub struct Writer {
    presses: Journal,
    unknown: Journal,
    service: Journal,
    number: u64,
    decoder: Decoder,
    failing: bool,
    /// Also show every line on the console.
    echo: bool,
}

impl Writer {
    pub fn open(dir: &Path, echo: bool) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let p = dir.join(PRESSES);
        // First the lock, then the number: nobody else can add a line in between.
        let presses = Journal::open(&p)?;
        let number = journal::last_number(&journal::lines(&p)?);
        Ok(Writer {
            presses,
            unknown: Journal::open(&dir.join(UNKNOWN))?,
            service: Journal::open(&dir.join(SERVICE))?,
            number,
            decoder: Decoder::default(),
            failing: false,
            echo,
        })
    }

    fn show(&self, file: &str, line: &str) {
        if self.echo {
            println!("{file:<16} {line}");
        }
    }

    /// Records the first error of a series; the lines themselves are kept and tried again.
    fn checked(&mut self, file: &str, r: io::Result<()>) {
        if let Err(e) = r {
            if !self.failing {
                self.failing = true;
                self.note("WRITE_ERROR", &format!(",\"file\":{},\"error\":{}", js(file), js(&e.to_string())));
            }
        }
    }

    /// Line about the service itself. `more` is empty or starts with a comma.
    pub fn note(&mut self, event: &str, more: &str) {
        let line = format!("{{\"time\":{},\"event\":{}{more}}}", js(&fmt_time(now())), js(event));
        self.show(SERVICE, &line);
        let r = self.service.append(line);
        self.checked(SERVICE, r);
    }

    pub fn event(&mut self, ev: &RawEvent) {
        let h = &ev.header;
        if !guid_eq(&h.ProviderId, &etw::KERNEL_POWER) || h.EventDescriptor.Id != press::EVENT_ID {
            return; // e.g. ETW's own notes about lost events, counted by the session
        }
        let d = self.decoder.decode(ev);
        let wrong = press::mismatches(h, &d);
        let time = js(&fmt_time(h.TimeStamp));
        if wrong.is_empty() {
            self.number += 1;
            let line = format!(
                "{{\"nr\":{},\"time\":{time},\"event\":\"POWER_BUTTON_PRESSED\"}}",
                self.number
            );
            self.show(PRESSES, &line);
            let r = self.presses.append(line);
            self.checked(PRESSES, r);
        } else {
            let e = &h.EventDescriptor;
            let wrong: Vec<String> = wrong.iter().map(|w| js(w)).collect();
            let line = format!(
                "{{\"time\":{time},\"id\":{},\"version\":{},\"level\":{},\"opcode\":{},\"task\":{},\"keyword\":\"0x{:016X}\",\"pid\":{},\"tid\":{},\"mismatch\":[{}],\"fields\":{},\"decoded\":{},\"data\":\"{}\"}}",
                e.Id, e.Version, e.Level, e.Opcode, e.Task, e.Keyword, h.ProcessId, h.ThreadId,
                wrong.join(","), json_fields(&d.fields), d.complete, hex(&ev.data)
            );
            self.show(UNKNOWN, &line);
            let r = self.unknown.append(line);
            self.checked(UNKNOWN, r);
        }
    }

    fn retry(&mut self) {
        if !self.failing {
            return;
        }
        let ok = [&mut self.presses, &mut self.unknown, &mut self.service]
            .into_iter()
            .fold(true, |ok, j| j.retry().is_ok() && ok);
        if ok {
            self.failing = false;
            self.note("WRITE_RECOVERED", "");
        }
    }

    fn unsaved(&self) -> usize {
        self.presses.waiting() + self.unknown.waiting() + self.service.waiting()
    }
}

/// How the previous run ended, judged by the last line of the service log.
fn previous_end(lines: &[String]) -> &'static str {
    match lines.last().map(|l| journal::value(l, "event")) {
        None => "none",
        Some(Some("SERVICE_STOPPED")) => "clean",
        Some(_) => "unexpected",
    }
}

/// Loss counters of one session: writes a line for every increase.
#[derive(Default)]
struct LossMeter(Lost);

impl LossMeter {
    fn update(&mut self, l: Lost, w: &mut Writer) {
        let d = Lost {
            events: l.events.saturating_sub(self.0.events),
            buffers: l.buffers.saturating_sub(self.0.buffers),
            notes: l.notes.saturating_sub(self.0.notes),
        };
        if d.any() {
            w.note(
                "EVENTS_LOST",
                &format!(",\"events\":{},\"buffers\":{},\"notes\":{}", d.events, d.buffers, d.notes),
            );
            self.0 = l;
        }
    }
}

fn wait_before_retry(failures: u32) -> Duration {
    Duration::from_secs(1 << failures.saturating_sub(1).min(5)).min(MAX_RETRY)
}

pub fn run(dir: &Path, mode: &str, tx: &Sender<In>, rx: &Receiver<In>, w: &mut Writer) {
    let before = journal::lines(&dir.join(SERVICE)).unwrap_or_default();
    w.note(
        "SERVICE_STARTED",
        &format!(
            ",\"mode\":{},\"previous_end\":\"{}\",\"version\":\"{}\",\"windows_build\":{}",
            js(mode),
            previous_end(&before),
            env!("CARGO_PKG_VERSION"),
            js(&crate::win::windows_build().unwrap_or_default())
        ),
    );

    let mut session: Option<Session> = None;
    let mut meter = LossMeter::default();
    let mut generation = 0u32;
    let mut failures = 0u32;
    let mut last_error = String::new();
    let mut retry_at = Instant::now();
    let mut check_at = Instant::now() + CHECK;
    let mut down_since: Option<i64> = None;
    let mut filter_reported = false;

    let reason = loop {
        if session.is_none() && Instant::now() >= retry_at {
            generation += 1;
            let (g, t) = (generation, tx.clone());
            match Session::start(&etw::SERVICE, Box::new(move |s| drop(t.send(In::Etw(g, s))))) {
                Ok(s) => {
                    if s.replaced_orphan {
                        w.note("ORPHAN_SESSION_REMOVED", "");
                    }
                    match down_since.take() {
                        None => w.note("SESSION_STARTED", ""),
                        // Presses in between could not be seen.
                        Some(t) => w.note(
                            "SESSION_REBUILT",
                            &format!(",\"gap_from\":{},\"gap_to\":{}", js(&fmt_time(t)), js(&fmt_time(now()))),
                        ),
                    }
                    (session, meter) = (Some(s), LossMeter::default());
                    (failures, filter_reported) = (0, false);
                    last_error.clear();
                }
                Err(e) => {
                    failures += 1;
                    down_since.get_or_insert_with(now);
                    if e != last_error {
                        w.note("SESSION_FAILED", &format!(",\"error\":{}", js(&e)));
                        last_error = e;
                    }
                    retry_at = Instant::now() + wait_before_retry(failures);
                }
            }
        }

        let mut until = check_at;
        if session.is_none() {
            until = until.min(retry_at);
        }
        let mut ended: Option<u32> = None;
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(In::Etw(_, Signal::Event(ev))) => w.event(&ev),
            Ok(In::Etw(g, Signal::Ended(code))) if g == generation && session.is_some() => {
                ended = Some(code)
            }
            Ok(In::Etw(..)) | Err(RecvTimeoutError::Timeout) => {}
            Ok(In::Stop(reason)) => break reason,
            Err(RecvTimeoutError::Disconnected) => break "internal",
        }

        if Instant::now() >= check_at {
            check_at = Instant::now() + CHECK;
            w.retry();
            if let Some(s) = &session {
                match s.lost() {
                    Ok(l) => meter.update(l, w),
                    Err(e) => ended = ended.or(Some(e)),
                }
                if s.foreign() > 0 && !filter_reported {
                    filter_reported = true;
                    w.note("FILTER_INEFFECTIVE", &format!(",\"foreign_events\":{}", s.foreign()));
                }
            }
        }

        if let Some(code) = ended {
            down_since = Some(now());
            let error = if code == 0 { String::new() } else { err_text(code) };
            w.note("SESSION_ENDED", &format!(",\"code\":{code},\"error\":{}", js(&error)));
            if let Some(Ok(l)) = session.take().map(Session::stop) {
                meter.update(l, w);
            }
            retry_at = Instant::now();
        }
    };

    // Stopping delivers what is still buffered; only then are the remaining events complete.
    let end = session.take().map(Session::stop);
    while let Ok(m) = rx.try_recv() {
        if let In::Etw(_, Signal::Event(ev)) = m {
            w.event(&ev);
        }
    }
    match end {
        Some(Ok(l)) => meter.update(l, w),
        Some(Err(e)) => w.note("SESSION_STOP_FAILED", &format!(",\"error\":{}", js(&e))),
        None => {}
    }
    w.retry();
    w.note("SERVICE_STOPPED", &format!(",\"reason\":{},\"unsaved_lines\":{}", js(reason), w.unsaved()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::etw::{Decoded, Field};
    use crate::service::journal::{last_number, lines, value};
    use crate::win::guid_str;
    use std::path::PathBuf;
    use windows_sys::Win32::System::Diagnostics::Etw::{EVENT_HEADER, EVENT_HEADER_FLAG_64_BIT_HEADER};

    /// All 17 events with ID 555 of the test at the real button, unchanged from the raw data.
    const REAL: &str = include_str!("../testdata/presses_555.jsonl");
    /// Three events of the noise that the ID filter must keep out, from the same file.
    const NOISE: &str = include_str!("../testdata/noise_557.jsonl");

    /// The press at the real button with the setting "shut down", from unknown.jsonl.
    const REAL_SHUTDOWN: &str = include_str!("../testdata/press_shutdown_555.jsonl");
    /// Two shutdowns that Windows itself carried out through winlogon.exe, from the same file.
    const NOT_THE_BUTTON: &str = include_str!("../testdata/start_menu_shutdown_555.jsonl");

    /// Presses in a Windows 10 VM: do nothing, shut down, turn off the display, sleep.
    const WIN10: &str = include_str!("../testdata/win10_presses_555.jsonl");
    /// What Windows 10 sends by itself about 4 s after the press that puts it to sleep.
    const WIN10_FOLLOWUP: &str = include_str!("../testdata/win10_sleep_followup_555.jsonl");

    fn raw(line: &str) -> RawEvent {
        let num = |k| value(line, k).unwrap().parse::<i64>().unwrap();
        let mut h: EVENT_HEADER = unsafe { std::mem::zeroed() };
        // unknown.jsonl holds only this provider and does not name it.
        assert_eq!(value(line, "provider").unwrap_or(&guid_str(&etw::KERNEL_POWER)), guid_str(&etw::KERNEL_POWER));
        h.ProviderId = etw::KERNEL_POWER;
        h.Flags = EVENT_HEADER_FLAG_64_BIT_HEADER as u16;
        h.TimeStamp = value(line, "filetime").map_or(0, |v| v.parse().unwrap());
        h.ProcessId = num("pid") as u32;
        h.ThreadId = num("tid") as u32;
        let e = &mut h.EventDescriptor;
        e.Id = num("id") as u16;
        e.Version = num("version") as u8;
        e.Level = num("level") as u8;
        e.Opcode = num("opcode") as u8;
        e.Task = num("task") as u16;
        e.Keyword = u64::from_str_radix(&value(line, "keyword").unwrap()[2..], 16).unwrap();
        let x = value(line, "data").unwrap();
        let data = (0..x.len()).step_by(2).map(|i| u8::from_str_radix(&x[i..i + 2], 16).unwrap()).collect();
        RawEvent { header: h, data }
    }

    /// The fields as text, straight from the recorded line.
    fn recorded(line: &str) -> Decoded {
        let f = line.split_once("\"fields\":{").unwrap().1.split_once('}').unwrap().0;
        let fields = f
            .split(',')
            .map(|p| {
                let (k, v) = p.split_once(':').unwrap();
                Field { name: k.trim_matches('"').into(), value: v.trim_matches('"').into(), number: true }
            })
            .collect();
        Decoded { task: String::new(), fields, complete: true }
    }

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("powerlog-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            Dir(d)
        }
        fn read(&self, f: &str) -> Vec<String> {
            lines(&self.0.join(f)).unwrap()
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn recorded_presses_fit_the_pattern() {
        assert_eq!(REAL.lines().count(), 17);
        for l in REAL.lines() {
            assert_eq!(press::mismatches(&raw(l).header, &recorded(l)), Vec::<String>::new());
        }
    }

    #[test]
    fn recorded_noise_does_not_fit() {
        for l in NOISE.lines() {
            let m = press::mismatches(&raw(l).header, &recorded(l));
            assert!(m.contains(&"ID".to_string()), "{m:?}");
        }
    }

    #[test]
    fn every_field_of_the_pattern_is_required() {
        let l = REAL.lines().next().unwrap();
        for (name, other) in [
            ("Reason", "1"),
            ("TriggerFlags", "0x82"),
            ("PowerAction", "2"),
            ("PowerAction", "3"), // what a shutdown from the start menu carries
            ("PowerActionFlags", "0x4"),
            ("MinState", "5"),
            ("RequesterName", "explorer.exe"),
        ] {
            let mut d = recorded(l);
            d.fields.iter_mut().find(|f| f.name == name).unwrap().value = other.into();
            assert_eq!(press::mismatches(&raw(l).header, &d), [name]);
            d.fields.retain(|f| f.name != name);
            assert_eq!(press::mismatches(&raw(l).header, &d), [name]);
        }
        let mut e = raw(l);
        e.header.EventDescriptor.Level = 5;
        e.header.EventDescriptor.Keyword = 0x4000_0000_0000_0000;
        assert_eq!(press::mismatches(&e.header, &recorded(l)), ["Level", "Keyword"]);
    }

    /// The recorded bytes through this PC's manifest, the filter and the file.
    #[test]
    fn recorded_bytes_become_numbered_lines_with_the_event_time() {
        let d = Dir::new("bytes");
        let mut w = Writer::open(&d.0, false).unwrap();
        for l in REAL.lines().chain(NOISE.lines()) {
            w.event(&raw(l));
        }
        let got = d.read(PRESSES);
        assert_eq!(got.len(), 17);
        for (i, (g, l)) in got.iter().zip(REAL.lines()).enumerate() {
            assert_eq!(
                *g,
                format!(
                    "{{\"nr\":{},\"time\":\"{}\",\"event\":\"POWER_BUTTON_PRESSED\"}}",
                    i + 1,
                    value(l, "time").unwrap()
                )
            );
        }
        // The three fast presses, about 0.3 s apart, are all there.
        assert_eq!(got.iter().filter(|g| g.contains("T12:33:21.")).count(), 3);
        assert!(d.read(UNKNOWN).is_empty());
    }

    /// One press with "shut down" is followed by a second event from winlogon.exe: one line, not two.
    #[test]
    fn press_that_shuts_down_counts_once_and_start_menu_does_not() {
        assert_eq!((REAL_SHUTDOWN.lines().count(), NOT_THE_BUTTON.lines().count()), (1, 2));
        let d = Dir::new("shutdown");
        let mut w = Writer::open(&d.0, false).unwrap();
        for l in REAL_SHUTDOWN.lines().chain(NOT_THE_BUTTON.lines()) {
            w.event(&raw(l));
        }
        assert_eq!(d.read(PRESSES).len(), 1);
        assert_eq!(d.read(UNKNOWN).len(), 2);
        assert!(d.read(UNKNOWN).iter().all(|l| l.contains("winlogon.exe")));
    }

    #[test]
    fn windows_10_presses_count_and_the_sleep_followup_does_not() {
        assert_eq!((WIN10.lines().count(), WIN10_FOLLOWUP.lines().count()), (4, 1));
        let d = Dir::new("win10");
        let mut w = Writer::open(&d.0, false).unwrap();
        for l in WIN10.lines().chain(WIN10_FOLLOWUP.lines()) {
            w.event(&raw(l));
        }
        assert_eq!(d.read(PRESSES).len(), 4);
        let u = d.read(UNKNOWN);
        assert_eq!(u.len(), 1);
        assert!(u[0].contains("\"mismatch\":[\"PowerActionFlags\"]"), "{}", u[0]);
    }

    #[test]
    fn every_field_of_the_windows_10_pattern_is_required() {
        let l = WIN10.lines().next().unwrap();
        for (name, other) in [
            ("Reason", "4"),
            ("TriggerFlags", "0xA3"),
            ("PowerAction", "3"),
            ("PowerActionFlags", "0xB"),
            ("MinState", "6"),
        ] {
            let mut d = recorded(l);
            d.fields.iter_mut().find(|f| f.name == name).unwrap().value = other.into();
            assert_eq!(press::mismatches(&raw(l).header, &d), [name]);
            d.fields.retain(|f| f.name != name);
            assert_eq!(press::mismatches(&raw(l).header, &d), [name]);
        }
        let mut e = raw(l);
        e.header.ProcessId = 5000;
        assert_eq!(press::mismatches(&e.header, &recorded(l)), ["ProcessId"]);
        // Version 1 still needs the requester.
        e = raw(l);
        e.header.EventDescriptor.Version = 1;
        assert!(press::mismatches(&e.header, &recorded(l)).contains(&"RequesterName".to_string()));
    }

    #[test]
    fn other_555_events_are_kept_but_not_counted() {
        let d = Dir::new("unknown");
        let mut w = Writer::open(&d.0, false).unwrap();
        let l = REAL.lines().next().unwrap();
        let mut e = raw(l);
        e.data[0] = 7; // Reason
        w.event(&e);
        let mut cut = raw(l);
        cut.data.truncate(10);
        w.event(&cut);
        w.event(&raw(l));
        assert_eq!(d.read(PRESSES).len(), 1);
        assert_eq!(value(&d.read(PRESSES)[0], "nr"), Some("1"));
        let u = d.read(UNKNOWN);
        assert_eq!(u.len(), 2);
        assert!(u[0].contains("\"mismatch\":[\"Reason\"]"), "{}", u[0]);
        for f in &recorded(l).fields {
            assert!(u[0].contains(&format!("\"{}\":", f.name)), "{} is missing", f.name);
        }
        assert!(u[1].contains("\"decoded\":false"));
        assert!(u[1].contains(&format!("\"data\":\"{}\"", hex(&cut.data))));
    }

    #[test]
    fn numbers_continue_after_restart_and_after_a_torn_line() {
        let d = Dir::new("numbers");
        let l = raw(REAL.lines().next().unwrap());
        let mut w = Writer::open(&d.0, false).unwrap();
        w.event(&l);
        w.event(&l);
        drop(w);
        let p = d.0.join(PRESSES);
        let mut b = std::fs::read(&p).unwrap();
        b.extend_from_slice(b"{\"nr\":3,\"time\":\"2026-");
        std::fs::write(&p, b).unwrap();
        let mut w = Writer::open(&d.0, false).unwrap();
        w.event(&l);
        let got = d.read(PRESSES);
        assert_eq!(got.len(), 4);
        assert_eq!(value(&got[3], "nr"), Some("4"));
        assert!(got[3].ends_with('}'));
        assert_eq!(last_number(&got), 4);
    }

    #[test]
    fn second_writer_is_refused_and_readers_are_not() {
        let d = Dir::new("lock");
        let w = Writer::open(&d.0, false).unwrap();
        assert!(Writer::open(&d.0, false).is_err());
        assert!(d.read(PRESSES).is_empty());
        drop(w);
        assert!(Writer::open(&d.0, false).is_ok());
    }

    #[test]
    fn losses_are_written_once_per_increase() {
        let d = Dir::new("loss");
        let mut w = Writer::open(&d.0, false).unwrap();
        let mut m = LossMeter::default();
        m.update(Lost::default(), &mut w);
        m.update(Lost { events: 3, buffers: 1, notes: 0 }, &mut w);
        m.update(Lost { events: 3, buffers: 1, notes: 0 }, &mut w);
        m.update(Lost { events: 5, buffers: 1, notes: 0 }, &mut w);
        let s = d.read(SERVICE);
        assert_eq!(s.len(), 2);
        assert_eq!(value(&s[0], "events"), Some("3"));
        assert_eq!((value(&s[1], "events"), value(&s[1], "buffers")), (Some("2"), Some("0")));
    }

    #[test]
    fn retry_wait_grows_and_is_limited() {
        let s: Vec<u64> = (1..8).map(|n| wait_before_retry(n).as_secs()).collect();
        assert_eq!(s, [1, 2, 4, 8, 16, 30, 30]);
    }

    /// Without administrator rights no session can start: the loop must say so, keep going
    /// and still stop cleanly.
    #[test]
    fn loop_without_session_logs_failure_and_stops() {
        if crate::win::is_elevated() {
            return;
        }
        let d = Dir::new("loop");
        let (tx, rx) = std::sync::mpsc::channel();
        let t = tx.clone();
        let stop = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            t.send(In::Stop("test")).unwrap();
        });
        for expected in ["none", "clean"] {
            let mut w = Writer::open(&d.0, false).unwrap();
            if expected == "clean" {
                tx.send(In::Stop("test")).unwrap();
            }
            run(&d.0, "test", &tx, &rx, &mut w);
            let s = d.read(SERVICE);
            let start = s.iter().rfind(|l| l.contains("SERVICE_STARTED")).unwrap();
            assert_eq!(value(start, "previous_end"), Some(expected));
            assert_eq!(value(s.last().unwrap(), "event"), Some("SERVICE_STOPPED"));
        }
        stop.join().unwrap();
        let s = d.read(SERVICE);
        // The same error is written once per run, although it was tried repeatedly.
        assert_eq!(s.iter().filter(|l| l.contains("SESSION_FAILED")).count(), 2, "{s:#?}");
        assert_eq!(previous_end(&s[..1]), "unexpected");
    }
}
