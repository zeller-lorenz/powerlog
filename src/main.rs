mod analysis;
mod diagnose;
mod engine;
mod etw;
mod hid;
mod inventory;
mod journal;
mod list;
mod picture;
mod press;
mod record;
mod selftest;
mod service;
mod status;
mod syslog;
mod version;
mod win;

const HELP: &str = "PowerLog

  powerlog install                Install or update the service and start it (administrator)
  powerlog uninstall              Remove the service, keep the logs (administrator)
  powerlog status                 State of the service, last press, warnings
  powerlog list [COUNT]           List all presses, or only the last COUNT
  powerlog version                Version of this EXE and of the installed service
  powerlog run                    Same as the service, but visible in the console (administrator)

  powerlog diagnose               Show devices and start the guided test at the power button
                                  (administrator)
  powerlog diagnose --list        Only show devices, setting and manifest
  powerlog diagnose --out FOLDER  Save the results in this folder
  powerlog --screenshot FILE.png  Save the output of diagnose --list as a picture (no window)
  powerlog --self-test FILE.json  Check the parts that need no press and no administrator

Logs: %ProgramData%\\PowerLog\\events.jsonl (presses), unknown.jsonl, service.jsonl";

fn main() {
    win::only_system_dlls();
    win::english_messages();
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
                        eprintln!("Unknown argument: {other}\n\n{HELP}");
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
        Some("list") if args.len() == 1 => list::run(None),
        Some("list") if args.len() == 2 => match args[1].parse::<usize>() {
            Ok(n) if n > 0 => list::run(Some(n)),
            _ => {
                eprintln!("Not a valid count: {}. Example: powerlog list 10", args[1]);
                2
            }
        },
        Some("version" | "--version" | "-V") if args.len() == 1 => version::run(),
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
        Some(
            known @ ("install" | "uninstall" | "status" | "list" | "version" | "run"
            | "--screenshot" | "--self-test"),
        ) => {
            eprintln!("Wrong number of arguments for \"{known}\"\n\n{HELP}");
            2
        }
        Some(other) => {
            eprintln!("Unknown command: {other}\n\n{HELP}");
            2
        }
    });
}
