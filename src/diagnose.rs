//! `powerlog diagnose`: inventory, guided test at the real button, result table.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Diagnostics::Debug::Beep;

use crate::analysis::{rank, Phase, Score, Source, Window};
use crate::record::{Msg, Recording};
use crate::win::*;
use crate::{etw, hid, inventory, record, syslog};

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
    out.line(format!("PowerLog Diagnose, {}", fmt_time(now())));

    out.line("\n1. Button-Geräte auf diesem PC");
    let found = inventory::buttons();
    if found.is_empty() {
        out.line("   keine gefunden");
    }
    for b in &found {
        out.line(format!("   {:<30} {}  [{}]", b.kind, b.name, b.instance));
    }
    let devs = hid::devices();
    out.line(format!("   Abhörbar als HID System Control (0x01/0x80): {}", devs.len()));
    for d in &devs {
        out.line(format!("     {}", d.label));
    }

    let set = inventory::power_button_setting();
    out.line("\n   Einstellung \"Beim Drücken des Netzschalters\"");
    out.line(format!("     Netzbetrieb: {}", inventory::action_name(set.ac)));
    out.line(format!("     Akkubetrieb: {}", inventory::action_name(set.dc)));
    if set.policy.is_some() {
        out.line(format!("     Gruppenrichtlinie: {}", inventory::action_name(set.policy)));
    }

    out.line("\n   Manifest von Microsoft-Windows-Kernel-Power auf diesem PC");
    let manifest = match etw::manifest() {
        Ok(m) => m,
        Err(e) => {
            out.line(format!("     nicht lesbar: {e}"));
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
    match crate::picture::save(&out.0, path) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Bild lässt sich nicht speichern: {e}");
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
        println!("\nSTOPP: Ein Druck auf den Power-Button bewirkt gerade \"{}\".", inventory::action_name(action));
        println!("Schon der erste Testdruck würde das auslösen, deshalb startet der Test so nicht.");
        println!("Dieses Programm ändert die Einstellung nicht. So stellst du sie selbst um:");
        println!("  1. Windows-Taste + R, \"control powercfg.cpl\" eingeben, Enter.");
        println!("  2. Links \"Auswählen, was beim Drücken des Netzschalters geschehen soll\".");
        println!("  3. Beim Netzschalter \"Nichts unternehmen\" wählen und speichern.");
        println!("Danach den Befehl erneut starten.");
        return 3;
    }
    if !is_elevated() {
        let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
        println!("\nDas Mithören braucht Administratorrechte. So geht es weiter:");
        println!("  1. Rechtsklick auf Start, \"Terminal (Administrator)\" wählen.");
        println!("  2. Diese Zeile einfügen und Enter drücken:\n");
        println!("     & \"{exe}\" diagnose\n");
        return 5;
    }

    catch_ctrl_c();
    let _console = NoQuickEdit::new();
    println!("\n2. Test vorbereiten");
    println!("   Dauer: etwa 6 Minuten. Abbrechen jederzeit mit Strg+C.");
    println!("   Offene Arbeit vorher speichern.");
    println!("   Den Power-Button immer nur KURZ antippen. Etwa 4 Sekunden Halten schaltet den PC hart aus.");
    if action.is_none() {
        println!("\n   ACHTUNG: Die Einstellung des Netzschalters ist nicht lesbar.");
        println!("   Steht sie nicht auf \"Nichts unternehmen\", kann der erste Druck den PC");
        println!("   schlafen legen oder herunterfahren. Bitte vorher in den Energieoptionen prüfen.");
        match ask("   Trotzdem starten? Dann \"ja\" eintippen: ") {
            Some(s) if s.eq_ignore_ascii_case("ja") => {}
            _ => {
                println!("   Nicht gestartet.");
                return 1;
            }
        }
    }

    let dir = out_dir.unwrap_or_else(|| {
        let base = std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
        PathBuf::from(base).join("PowerLog").join(format!("diagnose-{}", stamp_for_name(now())))
    });
    if let Err(e) = std::fs::create_dir_all(&dir) {
        println!("   Ordner {} lässt sich nicht anlegen: {e}", dir.display());
        return 1;
    }
    if let Err(e) = std::fs::write(dir.join("manifest.txt"), manifest_text(&manifest)) {
        println!("   manifest.txt lässt sich nicht schreiben: {e}");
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
    out.line(format!("     {} Event-Definitionen", m.len()));
    let mut ids: Vec<String> = Vec::new();
    for e in m.iter().filter(button) {
        let s = format!("{} ({})", e.id, e.task);
        if !ids.contains(&s) {
            ids.push(s);
        }
    }
    out.line(format!(
        "     mit \"Button\" in Name, Text oder Feld: {}",
        if ids.is_empty() { "keine".into() } else { ids.join(", ") }
    ));
    match m.iter().rev().find(|e| e.id == 528) {
        Some(e) => out.line(format!(
            "     ID 528: {}, Felder: {}, Kanal: {}",
            e.task,
            e.fields.join(", "),
            e.channel
        )),
        None => out.line("     ID 528: auf diesem PC nicht vorhanden"),
    }
    out.line("     Welche Meldung zum Taster gehört, zeigt erst der Test.");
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
        self.mark(format!("Fenster {phase:?} offen, {presses} erwartet"));
        let ok = pause(d);
        self.mark(format!("Fenster {phase:?} zu"));
        if !ok {
            return None; // an unfinished window would count as a missed press
        }
        self.windows.push(Window { phase, start, end: now(), presses });
        Some(())
    }

    fn confirm(&mut self, what: &str, planned: u32) -> Option<()> {
        loop {
            let a = ask(&format!(
                "   Wie oft hast du dabei wirklich gedrückt? [Enter = {planned}] "
            ))?;
            let n = if a.is_empty() { Some(planned) } else { a.parse::<u32>().ok() };
            match n {
                Some(n) => {
                    self.mark(format!("{what}: laut Angabe {n} Drücke, geplant {planned}"));
                    if n != planned {
                        self.deviations.push(format!("{what}: {n} statt {planned} Drücke"));
                    }
                    return Some(());
                }
                None => println!("   Bitte eine Zahl eingeben."),
            }
        }
    }

    fn run(&mut self) -> Option<()> {
        println!("\n   Teil A: {SINGLE_PRESSES} einzelne Drücke");
        println!("   Alle {} Sekunden kommt ein Ton und eine Zeile. Dann genau einmal kurz drücken.", SINGLE_SLOT.as_secs());
        ask("   Bereit? Enter drücken, dann Hand an den Power-Button. ")?;
        if !pause(Duration::from_secs(4)) {
            return None;
        }
        for i in 1..=SINGLE_PRESSES {
            println!("     Druck {i:>2} von {SINGLE_PRESSES}: JETZT einmal drücken");
            beep(880);
            self.window(Phase::Single, 1, SINGLE_SLOT)?;
        }
        println!("     Fertig, nicht mehr drücken.");
        self.confirm("Einzelne Drücke", SINGLE_PRESSES)?;

        println!("\n   Teil B: {FAST_PRESSES} schnelle Drücke hintereinander");
        ask("   Bereit? Enter drücken, dann Hand an den Power-Button. ")?;
        if !pause(Duration::from_secs(4)) {
            return None;
        }
        println!("     JETZT {FAST_PRESSES}-mal schnell hintereinander drücken, danach warten");
        beep(880);
        self.window(Phase::Fast, FAST_PRESSES, FAST_SLOT)?;
        println!("     Fertig, nicht mehr drücken.");
        self.confirm("Schnelle Drücke", FAST_PRESSES)?;

        println!("\n   Teil C: {LOCKED_PRESSES} Drücke bei gesperrtem Bildschirm");
        println!("     1. Mit Windows-Taste + L sperren.");
        println!("     2. Auf den Ton warten (ohne Lautsprecher: 5 Sekunden zählen).");
        println!("     3. {LOCKED_PRESSES}-mal kurz drücken, jeweils etwa 3 Sekunden Abstand.");
        println!("     4. Noch 5 Sekunden warten, dann wieder entsperren.");
        self.locked()?;
        self.confirm("Drücke bei gesperrtem Bildschirm", LOCKED_PRESSES)?;

        println!("\n   Teil D: Gegenprobe, {} Sekunden ohne Druck", QUIET.as_secs());
        println!("     Power-Button NICHT drücken. Maus und Tastatur ganz normal benutzen.");
        ask("   Bereit? Enter drücken. ")?;
        self.window(Phase::Quiet, 0, QUIET)?;
        beep(660);
        self.confirm("Gegenprobe", 0)
    }

    fn locked(&mut self) -> Option<()> {
        println!("     Warte auf das Sperren ...");
        let t = Instant::now();
        while session_locked() != Some(true) {
            if t.elapsed() > LOCK_WAIT {
                println!("     Kein gesperrter Bildschirm erkannt.");
                self.deviations.push("Teil C fehlt: Sperren wurde nicht erkannt".into());
                return None;
            }
            if !pause(Duration::from_millis(100)) {
                return None;
            }
        }
        let start = now();
        self.mark("Fenster Locked offen: Bildschirm gesperrt");
        if !pause(Duration::from_secs(4)) {
            return None;
        }
        beep(880);
        let t = Instant::now();
        while session_locked() != Some(false) {
            if t.elapsed() > LOCKED_MAX {
                self.deviations.push("Teil C: Entsperren wurde nicht erkannt".into());
                return None;
            }
            if !pause(Duration::from_millis(100)) {
                return None;
            }
        }
        self.mark("Fenster Locked zu: Bildschirm entsperrt");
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
    let raw = dir.join("rohdaten.jsonl");
    let raw2 = raw.clone();
    let recorder = std::thread::spawn(move || record::run(rx, &raw2));

    let session = match etw::Session::start(&etw::DIAGNOSE, etw_sink(tx.clone())) {
        Ok(s) => s,
        Err(e) => {
            println!("\n   ETW-Sitzung startet nicht: {e}");
            println!("   Der Test wurde nicht begonnen.");
            return 1;
        }
    };
    let sys = match syslog::Listener::start(tx.clone()) {
        Ok(s) => s,
        Err(e) => {
            println!("\n   Ereignisprotokoll \"System\" nicht abhörbar: {e}");
            println!("   Der Test wurde nicht begonnen.");
            return 1;
        }
    };
    let hid_l = hid::Listener::start(devs, tx.clone());
    let hid_open = hid_l.open;

    // Windows sends a snapshot of the current state first; it isn't part of the test.
    pause(Duration::from_secs(3));
    println!("\n   Mithören läuft:");
    println!("     ETW Kernel-Power: {} Events empfangen", session.seen());
    println!("     HID System Control: {hid_open} von {} Geräten offen", devs.len());
    for e in &hid_l.errors {
        println!("       {e}");
    }
    println!("     Ereignisprotokoll \"System\": abonniert");
    if session.seen() == 0 {
        println!("   Hinweis: ETW hat noch nichts geliefert. Das wird im Ergebnis sichtbar.");
    }

    let from = now();
    let mut test = Test { tx: tx.clone(), windows: Vec::new(), deviations: Vec::new() };
    test.mark("Test beginnt");
    let finished = test.run().is_some();
    let to = now();
    test.mark(if finished { "Test beendet" } else { "Test vorzeitig beendet" });

    println!("\n   Zuhörer werden beendet ...");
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
            println!("   Interner Fehler beim Speichern der Rohdaten. Kein Ergebnis.");
            return 1;
        }
    };

    let etw_loss = match &lost {
        Ok(l) => Loss {
            text: if l.any() {
                format!("{} Ev./{} Puffer", l.events.max(l.notes as u32), l.buffers)
            } else {
                "0".into()
            },
            clean: !l.any(),
        },
        Err(e) => {
            out.line(format!("   ETW: {e}"));
            Loss { text: "unbekannt".into(), clean: false }
        }
    };
    for e in &hid_errors {
        out.line(format!("   HID: {e}"));
    }
    if let Some(e) = &sys_error {
        out.line(format!("   Ereignisprotokoll: {e}"));
    }
    let hid_loss = if hid_open < devs.len() || !hid_errors.is_empty() {
        Loss { text: "Lesefehler".into(), clean: false }
    } else {
        Loss { text: "nicht messbar".into(), clean: true }
    };
    let sys_lost = rec.sys_missing + rec.sys_unreadable;
    let sys_loss = Loss {
        text: if sys_error.is_some() { "unbekannt".into() } else { sys_lost.to_string() },
        clean: sys_error.is_none() && sys_lost == 0,
    };

    let rows = [
        ("ETW Kernel-Power", Source::Etw, etw_loss),
        ("HID System Control", Source::Hid, hid_loss),
        ("Ereignisprot. System", Source::System, sys_loss),
    ];
    evaluate(out, &rec, &rows, &windows, &deviations, finished, from, to);

    if let Some(e) = &rec.write_error {
        out.line(format!("\nFEHLER: Rohdaten sind unvollständig: {e}"));
    }
    out.line(format!("\nRohdaten ({} Zeilen): {}", rec.lines, raw.display()));
    let report = dir.join("bericht.txt");
    println!("Bericht: {}", report.display());
    if let Err(e) = std::fs::write(&report, &out.0) {
        println!("FEHLER: Bericht lässt sich nicht speichern: {e}");
        return 1;
    }
    println!("\nBitte die Tabelle oder bericht.txt zurückmelden. Erst danach folgt Phase 2.");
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

    out.line("\n3. Ergebnis");
    out.line(format!(
        "   {:<21} {:>8} {:>8} {:>8} {:>8} {:>10}  {}",
        "Quelle", "einzeln", "schnell", "gesperrt", "erkannt", "Fehlalarme", "verlorene Events"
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

    out.line("\n   Beste Meldungsmuster je Quelle");
    for ((name, src, _), r) in rows.iter().zip(&ranked) {
        let events = rec.tally.events.get(src).copied().unwrap_or(0);
        out.line(format!("   {name}: {events} Meldungen insgesamt, {} Muster verglichen", r.len()));
        let mut shown = 0;
        for s in r.iter().filter(|s| s.useful()).take(8) {
            shown += 1;
            let extra = s.per_press.map(|k| format!(", {k} Meldungen pro Druck")).unwrap_or_default();
            out.line(format!(
                "     {:<52} {}/{expected} erkannt, {} Fehlalarme (Gegenprobe {}){extra}",
                s.pattern, s.detected, s.false_alarms, s.quiet
            ));
        }
        if shown == 0 {
            out.line("     kein Muster, das zu den Drücken passt");
        }
    }

    out.line("");
    let complete = finished && deviations.is_empty();
    if !finished {
        out.line("   UNGÜLTIG: Der Test wurde nicht zu Ende geführt. Bitte wiederholen.");
    }
    for d in deviations {
        out.line(format!("   UNGÜLTIG: {d}. Bitte wiederholen."));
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
        out.line("   Keine Quelle hat in diesem Test alle Drücke ohne Fehlalarm und ohne Verlust erkannt.");
    } else {
        out.line(format!(
            "   Alle {expected} Drücke ohne Fehlalarm in diesem Test: {}",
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
        let raw = dir.join("rohdaten.jsonl");
        let (tx, rx) = channel();
        let t0 = now();
        let at = |s: i64| t0 + s * SEC;
        tx.send(Msg::Mark { time: t0, text: "Rechentest \"ä\"".into() }).unwrap();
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
            ("Ereignisprot. System", Source::System, loss(true)),
        ];
        let mut out = Out(String::new());
        evaluate(&mut out, &rec, &rows, &[w(0, 10, 1), w(10, 20, 1)], deviations, finished, at(0), at(30));
        out.0
    }

    #[test]
    fn table_and_verdict() {
        let r = report("ok", &[], true);
        assert!(r.contains("in diesem Test: HID System Control\n"), "{r}");
    }

    #[test]
    fn incomplete_test_never_names_a_winner() {
        for r in [report("dev", &["Teil A: 9 statt 10".into()], true), report("abort", &[], false)] {
            assert!(r.contains("UNGÜLTIG") && !r.contains("in diesem Test:"), "{r}");
        }
    }
}
