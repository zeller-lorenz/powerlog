mod analysis;
mod diagnose;
mod engine;
mod etw;
mod hid;
mod inventory;
mod journal;
mod picture;
mod press;
mod record;
mod selftest;
mod service;
mod status;
mod syslog;
mod win;

const HELP: &str = "PowerLog

  powerlog install                Dienst installieren oder aktualisieren und starten (Administrator)
  powerlog uninstall              Dienst entfernen, Protokolle bleiben erhalten (Administrator)
  powerlog status                 Zustand des Dienstes, letzter Druck, Warnungen
  powerlog run                    Dasselbe wie der Dienst, aber sichtbar in der Konsole (Administrator)

  powerlog diagnose               Geräte zeigen und den geführten Test am Power-Button starten
                                  (braucht Administratorrechte)
  powerlog diagnose --list        Nur Geräte, Einstellung und Manifest zeigen (ohne Administrator)
  powerlog diagnose --out ORDNER  Ergebnisse in diesem Ordner speichern
  powerlog --screenshot BILD.png  Ausgabe von diagnose --list als Bild speichern (ohne Fenster)
  powerlog --self-test DATEI.json Teile prüfen, die ohne Tastendruck und Administrator gehen

Protokolle: %ProgramData%\\PowerLog\\events.jsonl (Drücke), unbekannt.jsonl, dienst.jsonl";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(match args.first().map(String::as_str) {
        Some("diagnose") => {
            let (mut list, mut out, mut i) = (false, None, 1);
            while i < args.len() {
                match args[i].as_str() {
                    "--list" => list = true,
                    "--out" if i + 1 < args.len() => {
                        i += 1;
                        out = Some(std::path::PathBuf::from(&args[i]));
                    }
                    other => {
                        eprintln!("Unbekannte Angabe: {other}\n\n{HELP}");
                        std::process::exit(2);
                    }
                }
                i += 1;
            }
            diagnose::run(list, out)
        }
        Some("install") if args.len() == 1 => service::install(),
        Some("uninstall") if args.len() == 1 => service::uninstall(),
        Some("status") if args.len() == 1 => status::run(),
        Some("run") if args.len() == 1 => service::run_console(),
        // Only for the Windows service manager.
        Some(service::ARG) if args.len() == 1 => service::run_as_service(),
        Some("--screenshot") if args.len() == 2 => {
            diagnose::screenshot(std::path::Path::new(&args[1]))
        }
        Some("--self-test") if args.len() == 2 => selftest::run(std::path::Path::new(&args[1])),
        None | Some("--help" | "-h" | "help") => {
            println!("{HELP}");
            0
        }
        Some(other) => {
            eprintln!("Unbekannter Befehl: {other}\n\n{HELP}");
            2
        }
    });
}
