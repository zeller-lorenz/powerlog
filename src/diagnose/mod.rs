//! `powerlog diagnose`: inventory, guided test at the real button, result table.

mod analysis;
mod hid;
mod picture;
mod record;
pub mod selftest;
mod syslog;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Diagnostics::Debug::Beep;

use analysis::{rank, Phase, Score, Source, Window};
use record::{Msg, Recording};
use crate::win::*;
use crate::{etw, inventory};

const SINGLE_PRESSES: u32 = 10;
const SINGLE_SLOT: Duration = Duration::from_secs(6);
const FAST_PRESSES: u32 = 3;
const FAST_SLOT: Duration = Duration::from_secs(12);
const LOCKED_PRESSES: u32 = 3;
const LOCK_WAIT: Duration = Duration::from_secs(180);
const LOCKED_MAX: Duration = Duration::from_secs(300);
const QUIET: Duration = Duration::from_secs(120);

fn etw_sink(tx: Sender<Msg>) -> etw::Sink {
    Box::new(move |s| {
        if let etw::Signal::Event(e) = s {
            let _ = tx.send(Msg::Etw(e));
        }
    })
}

/// Prints a line and keeps it for the report file.
struct Out(String);

impl Out {
    fn line(&mut self, s: impl AsRef<str>) {
        println!("{}", s.as_ref());
        self.0.push_str(s.as_ref());
        self.0.push('\n');
    }
}

fn beep(hz: u32) {
    unsafe { Beep(hz, 180) };
}

/// Step 1, read-only: devices, current setting and event manifest.
fn show_inventory(out: &mut Out) -> (Vec<hid::Device>, inventory::Setting, Vec<etw::EventDef>) {
    out.line(format!("PowerLog diagnose, {}", fmt_time(now())));

    out.line("\n1. Button devices on this PC");
    let found = inventory::buttons();
    if found.is_empty() {
        out.line("   none found");
    }
    for b in &found {
        out.line(format!("   {:<30} {}  [{}]", b.kind, b.name, b.instance));
    }
    let devs = hid::devices();
    out.line(format!("   Can be listened to as HID System Control (0x01/0x80): {}", devs.len()));
    for d in &devs {
        out.line(format!("     {}", d.label));
    }

    let set = inventory::power_button_setting();
    out.line("\n   Setting \"When I press the power button\"");
    out.line(format!("     Plugged in:   {}", inventory::action_name(set.ac)));
    out.line(format!("     On battery:   {}", inventory::action_name(set.dc)));
    if set.policy.is_some() {
        out.line(format!("     Group policy: {}", inventory::action_name(set.policy)));
    }

    out.line("\n   Manifest of Microsoft-Windows-Kernel-Power on this PC");
    let manifest = match etw::manifest() {
        Ok(m) => m,
        Err(e) => {
            out.line(format!("     not readable: {e}"));
            Vec::new()
        }
    };
    print_manifest(out, &manifest);
    (devs, set, manifest)
}

/// Saves the output of `diagnose --list` as a picture, without a window.
pub fn screenshot(path: &Path) -> i32 {
    let mut out = Out(String::new());
    show_inventory(&mut out);
    match picture::save(&out.0, path) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Cannot save the picture: {e}");
            1
        }
    }
}

pub fn run(list_only: bool, out_dir: Option<PathBuf>) -> i32 {
    let mut out = Out(String::new());
    let (devs, set, manifest) = show_inventory(&mut out);

    if list_only {
        return 0;
    }
    let action = set.active();
    if action.is_some_and(|a| a != 0) {
        println!("\nSTOP: Pressing the power button currently does this: \"{}\".", inventory::action_name(action));
        println!("The first test press would trigger it, so the test does not start.");
        println!("This program does not change the setting. To change it yourself:");
        println!("  1. Press Windows key + R, type \"control powercfg.cpl\", press Enter.");
        println!("  2. On the left: \"Choose what the power buttons do\".");
        println!("  3. Set the power button to \"Do nothing\" and save.");
        println!("Then run the command again.");
        return 3;
    }
    if !is_elevated() {
        let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
        println!("\nListening needs administrator rights. To continue:");
        println!("  1. Right-click Start and choose \"Terminal (Admin)\".");
        println!("  2. Paste this line and press Enter:\n");
        println!("     & \"{exe}\" diagnose\n");
        return 5;
    }

    catch_ctrl_c();
    let _console = NoQuickEdit::new();
    println!("\n2. Prepare the test");
    println!("   Takes about 6 minutes. Cancel at any time with Ctrl+C.");
    println!("   Save open work first.");
    println!("   Only TAP the power button. Holding it for about 4 seconds cuts the power.");
    if action.is_none() {
        println!("\n   WARNING: The power button setting is not readable.");
        println!("   Unless it is \"Do nothing\", the first press can put the PC to sleep");
        println!("   or shut it down. Please check it in the power options first.");
        match ask("   Start anyway? Then type \"yes\": ") {
            Some(s) if s.eq_ignore_ascii_case("yes") => {}
            _ => {
                println!("   Not started.");
                return 1;
            }
        }
    }

    let dir = match out_dir {
        Some(d) => d,
        None => match crate::service::secure_data_dir() {
            Ok(d) => d.join(format!("diagnose-{}", stamp_for_name(now()))),
            Err(e) => {
                println!("   {e}");
                return 1;
            }
        },
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        println!("   Cannot create folder {}: {e}", dir.display());
        return 1;
    }
    if let Err(e) = std::fs::write(dir.join("manifest.txt"), manifest_text(&manifest)) {
        println!("   Cannot write manifest.txt: {e}");
        return 1;
    }
    let code = listen_and_test(&mut out, &devs, &dir);
    mark_clean();
    code
}

fn print_manifest(out: &mut Out, m: &[etw::EventDef]) {
    let button = |e: &&etw::EventDef| {
        let hit = |s: &str| s.to_lowercase().contains("button");
        hit(&e.task) || hit(&e.message) || e.fields.iter().any(|f| hit(f))
    };
    out.line(format!("     {} event definitions", m.len()));
    let mut ids: Vec<String> = Vec::new();
    for e in m.iter().filter(button) {
        let s = format!("{} ({})", e.id, e.task);
        if !ids.contains(&s) {
            ids.push(s);
        }
    }
    out.line(format!(
        "     with \"button\" in name, text or field: {}",
        if ids.is_empty() { "none".into() } else { ids.join(", ") }
    ));
    match m.iter().rev().find(|e| e.id == 528) {
        Some(e) => out.line(format!(
            "     ID 528: {}, fields: {}, channel: {}",
            e.task,
            e.fields.join(", "),
            e.channel
        )),
        None => out.line("     ID 528: does not exist on this PC"),
    }
    out.line("     Only the test shows which event belongs to the button.");
}

fn manifest_text(m: &[etw::EventDef]) -> String {
    let mut s = String::from("id\tversion\tlevel\tkeyword\ttask\tchannel\tfields\n");
    for e in m {
        let _ = writeln!(
            s,
            "{}\t{}\t{}\t0x{:016X}\t{}\t{}\t{}",
            e.id, e.version, e.level, e.keyword, e.task, e.channel, e.fields.join(", ")
        );
    }
    s
}

// ---------------------------------------------------------------- guided test

struct Test {
    tx: Sender<Msg>,
    windows: Vec<Window>,
    /// What the person says about presses that differ from the plan.
    deviations: Vec<String>,
}

impl Test {
    fn mark(&self, text: impl Into<String>) {
        let _ = self.tx.send(Msg::Mark { time: now(), text: text.into() });
    }

    /// Keeps a window open for `d`; `None` when aborted.
    fn window(&mut self, phase: Phase, presses: u32, d: Duration) -> Option<()> {
        let start = now();
        self.mark(format!("Window {phase:?} open, {presses} expected"));
        let ok = pause(d);
        self.mark(format!("Window {phase:?} closed"));
        if !ok {
            return None; // an unfinished window would count as a missed press
        }
        self.windows.push(Window { phase, start, end: now(), presses });
        Some(())
    }

    fn confirm(&mut self, what: &str, planned: u32) -> Option<()> {
        loop {
            let a = ask(&format!(
                "   How often did you really press? [Enter = {planned}] "
            ))?;
            let n = if a.is_empty() { Some(planned) } else { a.parse::<u32>().ok() };
            match n {
                Some(n) => {
                    self.mark(format!("{what}: {n} presses reported, {planned} planned"));
                    if n != planned {
                        self.deviations.push(format!("{what}: {n} instead of {planned} presses"));
                    }
                    return Some(());
                }
                None => println!("   Please enter a number."),
            }
        }
    }

    fn run(&mut self) -> Option<()> {
        println!("\n   Part A: {SINGLE_PRESSES} single presses");
        println!("   Every {} seconds you get a beep and a line. Then tap exactly once.", SINGLE_SLOT.as_secs());
        ask("   Ready? Press Enter, then put your hand on the power button. ")?;
        if !pause(Duration::from_secs(4)) {
            return None;
        }
        for i in 1..=SINGLE_PRESSES {
            println!("     Press {i:>2} of {SINGLE_PRESSES}: tap once NOW");
            beep(880);
            self.window(Phase::Single, 1, SINGLE_SLOT)?;
        }
        println!("     Done, stop pressing.");
        self.confirm("Single presses", SINGLE_PRESSES)?;

        println!("\n   Part B: {FAST_PRESSES} fast presses in a row");
        ask("   Ready? Press Enter, then put your hand on the power button. ")?;
        if !pause(Duration::from_secs(4)) {
            return None;
        }
        println!("     Tap {FAST_PRESSES} times quickly NOW, then wait");
        beep(880);
        self.window(Phase::Fast, FAST_PRESSES, FAST_SLOT)?;
        println!("     Done, stop pressing.");
        self.confirm("Fast presses", FAST_PRESSES)?;

        println!("\n   Part C: {LOCKED_PRESSES} presses while the screen is locked");
        println!("     1. Lock with Windows key + L.");
        println!("     2. Wait for the beep (without speakers: count to 5).");
        println!("     3. Tap {LOCKED_PRESSES} times, about 3 seconds apart.");
        println!("     4. Wait another 5 seconds, then unlock.");
        self.locked()?;
        self.confirm("Presses while locked", LOCKED_PRESSES)?;

        println!("\n   Part D: control, {} seconds without a press", QUIET.as_secs());
        println!("     Do NOT press the power button. Use mouse and keyboard as usual.");
        ask("   Ready? Press Enter. ")?;
        self.window(Phase::Quiet, 0, QUIET)?;
        beep(660);
        self.confirm("Control", 0)
    }

    fn locked(&mut self) -> Option<()> {
        println!("     Waiting for the lock ...");
        let t = Instant::now();
        while session_locked() != Some(true) {
            if t.elapsed() > LOCK_WAIT {
                println!("     No locked screen detected.");
                self.deviations.push("Part C is missing: locking was not detected".into());
                return None;
            }
            if !pause(Duration::from_millis(100)) {
                return None;
            }
        }
        let start = now();
        self.mark("Window Locked open: screen locked");
        if !pause(Duration::from_secs(4)) {
            return None;
        }
        beep(880);
        let t = Instant::now();
        while session_locked() != Some(false) {
            if t.elapsed() > LOCKED_MAX {
                self.deviations.push("Part C: unlocking was not detected".into());
                return None;
            }
            if !pause(Duration::from_millis(100)) {
                return None;
            }
        }
        self.mark("Window Locked closed: screen unlocked");
        self.windows.push(Window {
            phase: Phase::Locked,
            start,
            end: now(),
            presses: LOCKED_PRESSES,
        });
        Some(())
    }
}

/// What a source could not deliver.
struct Loss {
    text: String,
    clean: bool,
}

fn listen_and_test(out: &mut Out, devs: &[hid::Device], dir: &Path) -> i32 {
    let (tx, rx) = channel::<Msg>();
    let raw = dir.join("raw.jsonl");
    let raw2 = raw.clone();
    let recorder = std::thread::spawn(move || record::run(rx, &raw2));

    let session = match etw::Session::start(&etw::DIAGNOSE, etw_sink(tx.clone())) {
        Ok(s) => s,
        Err(e) => {
            println!("\n   The ETW session does not start: {e}");
            println!("   The test was not started.");
            return 1;
        }
    };
    let sys = match syslog::Listener::start(tx.clone()) {
        Ok(s) => s,
        Err(e) => {
            println!("\n   Cannot listen to the event log \"System\": {e}");
            println!("   The test was not started.");
            return 1;
        }
    };
    let hid_l = hid::Listener::start(devs, tx.clone());
    let hid_open = hid_l.open;

    // Windows sends a snapshot of the current state first; it isn't part of the test.
    pause(Duration::from_secs(3));
    println!("\n   Listening:");
    println!("     ETW Kernel-Power: {} events received", session.seen());
    println!("     HID System Control: {hid_open} of {} devices open", devs.len());
    for e in &hid_l.errors {
        println!("       {e}");
    }
    println!("     Event log \"System\": subscribed");
    if session.seen() == 0 {
        println!("   Note: ETW has not delivered anything yet. The result will show that.");
    }

    let from = now();
    let mut test = Test { tx: tx.clone(), windows: Vec::new(), deviations: Vec::new() };
    test.mark("Test starts");
    let finished = test.run().is_some();
    let to = now();
    test.mark(if finished { "Test finished" } else { "Test cancelled" });

    println!("\n   Stopping the listeners ...");
    if finished {
        // Let the event log deliver entries that were written at the very end.
        pause(Duration::from_secs(3));
    }
    let hid_errors = hid_l.stop();
    let sys_error = sys.stop();
    let lost = session.stop();
    let (windows, deviations) = (std::mem::take(&mut test.windows), std::mem::take(&mut test.deviations));
    drop(test);
    drop(tx);
    let rec = match recorder.join() {
        Ok(r) => r,
        Err(_) => {
            println!("   Internal error while saving the raw data. No result.");
            return 1;
        }
    };

    let etw_loss = match &lost {
        Ok(l) => Loss {
            text: if l.any() {
                format!("{} ev./{} buffers", l.events.max(l.notes as u32), l.buffers)
            } else {
                "0".into()
            },
            clean: !l.any(),
        },
        Err(e) => {
            out.line(format!("   ETW: {e}"));
            Loss { text: "unknown".into(), clean: false }
        }
    };
    for e in &hid_errors {
        out.line(format!("   HID: {e}"));
    }
    if let Some(e) = &sys_error {
        out.line(format!("   Event log: {e}"));
    }
    let hid_loss = if hid_open < devs.len() || !hid_errors.is_empty() {
        Loss { text: "read error".into(), clean: false }
    } else {
        Loss { text: "not measurable".into(), clean: true }
    };
    let sys_lost = rec.sys_missing + rec.sys_unreadable;
    let sys_loss = Loss {
        text: if sys_error.is_some() { "unknown".into() } else { sys_lost.to_string() },
        clean: sys_error.is_none() && sys_lost == 0,
    };

    let rows = [
        ("ETW Kernel-Power", Source::Etw, etw_loss),
        ("HID System Control", Source::Hid, hid_loss),
        ("Event log System", Source::System, sys_loss),
    ];
    evaluate(out, &rec, &rows, &windows, &deviations, finished, from, to);

    if let Some(e) = &rec.write_error {
        out.line(format!("\nERROR: Raw data is incomplete: {e}"));
    }
    out.line(format!("\nRaw data ({} lines): {}", rec.lines, raw.display()));
    let report = dir.join("report.txt");
    println!("Report: {}", report.display());
    if let Err(e) = std::fs::write(&report, &out.0) {
        println!("ERROR: Cannot save the report: {e}");
        return 1;
    }
    i32::from(!finished)
}

#[allow(clippy::too_many_arguments)]
fn evaluate(
    out: &mut Out,
    rec: &Recording,
    rows: &[(&str, Source, Loss)],
    windows: &[Window],
    deviations: &[String],
    finished: bool,
    from: i64,
    to: i64,
) {
    let expected: u32 = windows.iter().map(|w| w.presses).sum();
    let sum = |p: Phase| windows.iter().filter(|w| w.phase == p).map(|w| w.presses).sum::<u32>();
    let (e1, e2, e3) = (sum(Phase::Single), sum(Phase::Fast), sum(Phase::Locked));
    let ranked: Vec<Vec<Score>> =
        rows.iter().map(|(_, s, _)| rank(&rec.tally, *s, windows, from, to)).collect();

    out.line("\n3. Result");
    out.line(format!(
        "   {:<21} {:>8} {:>8} {:>8} {:>8} {:>10}  {}",
        "Source", "single", "fast", "locked", "detected", "false al.", "lost events"
    ));
    for ((name, _, loss), r) in rows.iter().zip(&ranked) {
        let none = Score::default();
        let best = r.first().filter(|s| s.useful());
        let s = best.unwrap_or(&none);
        out.line(format!(
            "   {:<21} {:>8} {:>8} {:>8} {:>8} {:>10}  {}",
            name,
            format!("{}/{e1}", s.single),
            format!("{}/{e2}", s.fast),
            format!("{}/{e3}", s.locked),
            format!("{}/{expected}", s.detected),
            if best.is_some() { s.false_alarms.to_string() } else { "-".into() },
            loss.text
        ));
    }

    out.line("\n   Best event patterns per source");
    for ((name, src, _), r) in rows.iter().zip(&ranked) {
        let events = rec.tally.events.get(src).copied().unwrap_or(0);
        out.line(format!("   {name}: {events} events in total, {} patterns compared", r.len()));
        let mut shown = 0;
        for s in r.iter().filter(|s| s.useful()).take(8) {
            shown += 1;
            let extra = s.per_press.map(|k| format!(", {k} events per press")).unwrap_or_default();
            out.line(format!(
                "     {:<52} {}/{expected} detected, {} false alarms (control {}){extra}",
                s.pattern, s.detected, s.false_alarms, s.quiet
            ));
        }
        if shown == 0 {
            out.line("     no pattern that fits the presses");
        }
    }

    out.line("");
    let complete = finished && deviations.is_empty();
    if !finished {
        out.line("   INVALID: The test was not completed. Please repeat it.");
    }
    for d in deviations {
        out.line(format!("   INVALID: {d}. Please repeat the test."));
    }
    if !complete {
        return;
    }
    let good: Vec<&str> = rows
        .iter()
        .zip(&ranked)
        .filter(|((_, _, loss), r)| loss.clean && r.first().is_some_and(|s| s.perfect(expected)))
        .map(|((n, _, _), _)| *n)
        .collect();
    if good.is_empty() {
        out.line("   No source detected all presses in this test without a false alarm and without losses.");
    } else {
        out.line(format!(
            "   All {expected} presses without a false alarm in this test: {}",
            good.join(", ")
        ));
    }
}

/// Checks files, table and verdict without any listener and without pressing anything.
/// The times are made-up numbers for the counting; they are not a detection result.
#[cfg(test)]
mod tests {
    use super::*;

    fn report(name: &str, deviations: &[String], finished: bool) -> String {
        let dir = std::env::temp_dir().join(format!("powerlog-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("raw.jsonl");
        let (tx, rx) = channel();
        let t0 = now();
        let at = |s: i64| t0 + s * SEC;
        tx.send(Msg::Mark { time: t0, text: "Counting test \"\u{e4}\"".into() }).unwrap();
        for s in [1, 11] {
            let m = Msg::Hid { time: at(s), device: "X".into(), report: vec![1, 2], pressed: vec![0x81] };
            tx.send(m).unwrap();
        }
        drop(tx);
        let rec = record::run(rx, &raw);
        assert_eq!((rec.lines, rec.write_error.clone()), (3, None));
        let text = std::fs::read_to_string(&raw).unwrap();
        assert_eq!(text.lines().count(), 3);
        assert!(text.contains("\"pressed\":[129],\"data\":\"0102\""));
        std::fs::remove_dir_all(&dir).unwrap();

        let w = |a, b, presses| Window { phase: Phase::Single, start: at(a), end: at(b), presses };
        let loss = |c| Loss { text: "0".into(), clean: c };
        let rows = [
            ("ETW Kernel-Power", Source::Etw, loss(true)),
            ("HID System Control", Source::Hid, loss(true)),
            ("Event log System", Source::System, loss(true)),
        ];
        let mut out = Out(String::new());
        evaluate(&mut out, &rec, &rows, &[w(0, 10, 1), w(10, 20, 1)], deviations, finished, at(0), at(30));
        out.0
    }

    #[test]
    fn table_and_verdict() {
        let r = report("ok", &[], true);
        assert!(r.contains("in this test: HID System Control\n"), "{r}");
    }

    #[test]
    fn incomplete_test_never_names_a_winner() {
        for r in [report("dev", &["Part A: 9 instead of 10".into()], true), report("abort", &[], false)] {
            assert!(r.contains("INVALID") && !r.contains("in this test:"), "{r}");
        }
    }
}
