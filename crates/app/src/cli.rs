use ab_platform::IpcCommand;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppAction {
    RunGui { start_minimized: bool },
    ProbeCameras { json: bool },
    ProbeDisplays { json: bool },
    SampleOnce { dry_run: bool },
    SendIpc(IpcCommand),
    ShowHelp,
}

#[derive(Debug, Clone)]
pub struct CliArgs {
    pub config_path: Option<PathBuf>,
    pub action: AppAction,
}

pub fn parse_args(args: impl IntoIterator<Item = String>) -> Result<CliArgs, String> {
    let mut iter = args.into_iter().skip(1);
    let mut config_path: Option<PathBuf> = None;
    let mut start_minimized = false;
    let mut json = false;
    let mut dry_run = false;
    let mut mode: Option<&'static str> = None;
    let mut ipc_cmd: Option<IpcCommand> = None;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                return Ok(CliArgs {
                    config_path,
                    action: AppAction::ShowHelp,
                });
            }
            "--config" => {
                let p = iter
                    .next()
                    .ok_or_else(|| "--config requires a file path".to_string())?;
                config_path = Some(PathBuf::from(p));
            }
            "--minimized" => start_minimized = true,
            "--json" => json = true,
            "--dry-run" => dry_run = true,
            "--probe-cameras" => mode = Some("probe_cameras"),
            "--probe-displays" => mode = Some("probe_displays"),
            "--sample-once" => mode = Some("sample_once"),
            "sample-now" => ipc_cmd = Some(IpcCommand::SampleNow),
            "toggle-pause" => ipc_cmd = Some(IpcCommand::TogglePause),
            "resume" => ipc_cmd = Some(IpcCommand::Resume),
            "show" => ipc_cmd = Some(IpcCommand::ShowSettings),
            "quit" => ipc_cmd = Some(IpcCommand::Quit),
            "pause" => {
                let mins = iter
                    .next()
                    .ok_or_else(|| "pause requires duration in minutes (e.g. pause 30)".to_string())?
                    .parse::<u64>()
                    .map_err(|_| "invalid minute count for pause".to_string())?;
                ipc_cmd = Some(IpcCommand::PauseMinutes(mins));
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let action = if let Some(cmd) = ipc_cmd {
        AppAction::SendIpc(cmd)
    } else {
        match mode {
            Some("probe_cameras") => AppAction::ProbeCameras { json },
            Some("probe_displays") => AppAction::ProbeDisplays { json },
            Some("sample_once") => AppAction::SampleOnce { dry_run },
            _ => AppAction::RunGui { start_minimized },
        }
    };

    Ok(CliArgs {
        config_path,
        action,
    })
}

pub fn print_help() {
    println!(
        "auto-brightness - Cross-platform webcam ambient brightness controller

USAGE:
  auto-brightness [OPTIONS] [COMMAND]

OPTIONS:
  --minimized             Start hidden in the system tray / menu bar
  --config <PATH>         Use a custom TOML configuration file
  --probe-cameras         List detected webcams and exposure controls, then exit
  --probe-displays        List detected displays, backlights, DDC/CI, and gamma support
  --sample-once           Capture one ambient burst and apply brightness, then exit
  --dry-run               With --sample-once, print target values without modifying displays
  --json                  Output probe results as JSON
  -h, --help              Print help

IPC COMMANDS (sent to running tray daemon):
  sample-now              Trigger an immediate webcam brightness sample
  toggle-pause            Pause or resume automatic brightness adjustment
  pause <MINUTES>         Pause automatic adjustment for N minutes
  resume                  Resume automatic adjustment
  show                    Show and focus the settings & calibration window
  quit                    Restore display color/gamma ramps and exit daemon"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_flags_and_ipc_commands() {
        let a1 = parse_args(["auto-brightness", "--probe-displays", "--json"].map(String::from))
            .unwrap();
        assert_eq!(a1.action, AppAction::ProbeDisplays { json: true });

        let a2 = parse_args(["auto-brightness", "pause", "45"].map(String::from)).unwrap();
        assert_eq!(
            a2.action,
            AppAction::SendIpc(IpcCommand::PauseMinutes(45))
        );

        let a3 =
            parse_args(["auto-brightness", "--sample-once", "--dry-run"].map(String::from))
                .unwrap();
        assert_eq!(a3.action, AppAction::SampleOnce { dry_run: true });
    }
}
