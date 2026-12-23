mod launch;
mod library;
mod steam;
mod tui;
mod vdf;

use crate::library::{format_size, sanitize_controls, scan_games, Game};
use crate::steam::{
    ClientInfo, Env, Install, LoginOutcome, SteamError, launch_request, login_request, discover,
    last_user, scan_clients, validate_account,
};
use crate::tui::TuiError;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const USAGE: &str = "Usage:\n  stome tui [--steam-root <path>]\n  stome login [--account <name>] [--steam-root <path>]\n  stome list [--json] [--steam-root <path>]\n  stome launch <appid> [--client] [--steam-root <path>]\n  stome --help\n  stome --version\n";
const VERSION: &str = concat!("stome ", env!("CARGO_PKG_VERSION"), "\n");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subcommand {
    Tui,
    Login,
    List,
    Launch,
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Tui {
        steam_root: Option<PathBuf>,
    },
    Login {
        account: Option<OsString>,
        steam_root: Option<PathBuf>,
    },
    List {
        json: bool,
        steam_root: Option<PathBuf>,
    },
    Launch {
        appid: u32,
        client: bool,
        steam_root: Option<PathBuf>,
    },
    Help,
    Version,
}

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let raw: Vec<OsString> = env::args_os().skip(1).collect();
    let command = match parse_command(raw) {
        Ok(command) => command,
        Err(message) => return usage_error(&message),
    };

    match command {
        Command::Help => write_stdout(USAGE.as_bytes()),
        Command::Version => write_stdout(VERSION.as_bytes()),
        Command::List { json, steam_root } => run_list(json, steam_root),
        Command::Login {
            account,
            steam_root,
        } => run_login(account, steam_root),
        Command::Launch {
            appid,
            client,
            steam_root,
        } => run_launch(appid, client, steam_root),
        Command::Tui { steam_root } => run_tui_command(steam_root),
    }
}

fn parse_command(raw: Vec<OsString>) -> Result<Command, String> {
    if raw.is_empty() {
        return Err("missing command".to_string());
    }
    if raw.len() == 1 {
        if raw[0] == OsStr::new("--help") {
            return Ok(Command::Help);
        }
        if raw[0] == OsStr::new("--version") {
            return Ok(Command::Version);
        }
    }

    let mut steam_root: Option<PathBuf> = None;
    let mut subcommand: Option<Subcommand> = None;
    let mut account: Option<OsString> = None;
    let mut json = false;
    let mut client = false;
    let mut positional: Vec<OsString> = Vec::new();
    let mut index = 0;

    while index < raw.len() {
        let arg = &raw[index];
        if arg == OsStr::new("--steam-root") {
            let Some(value) = raw.get(index + 1) else {
                return Err("option --steam-root requires a value".to_string());
            };
            steam_root = Some(PathBuf::from(value));
            index += 2;
            continue;
        }

        match subcommand {
            None => {
                if arg == OsStr::new("tui") {
                    subcommand = Some(Subcommand::Tui);
                } else if arg == OsStr::new("login") {
                    subcommand = Some(Subcommand::Login);
                } else if arg == OsStr::new("list") {
                    subcommand = Some(Subcommand::List);
                } else if arg == OsStr::new("launch") {
                    subcommand = Some(Subcommand::Launch);
                } else {
                    return Err(format!(
                        "unknown argument: {}",
                        arg.to_string_lossy()
                    ));
                }
                index += 1;
            }
            Some(Subcommand::Tui) => {
                return Err(format!(
                    "unexpected argument for tui: {}",
                    arg.to_string_lossy()
                ));
            }
            Some(Subcommand::Login) => {
                if arg == OsStr::new("--account") {
                    let Some(value) = raw.get(index + 1) else {
                        return Err("option --account requires a value".to_string());
                    };
                    account = Some(value.clone());
                    index += 2;
                } else {
                    return Err(format!(
                        "unexpected argument for login: {}",
                        arg.to_string_lossy()
                    ));
                }
            }
            Some(Subcommand::List) => {
                if arg == OsStr::new("--json") {
                    json = true;
                    index += 1;
                } else {
                    return Err(format!(
                        "unexpected argument for list: {}",
                        arg.to_string_lossy()
                    ));
                }
            }
            Some(Subcommand::Launch) => {
                if arg == OsStr::new("--client") {
                    client = true;
                    index += 1;
                } else if arg.as_os_str().as_encoded_bytes().starts_with(b"-") {
                    return Err(format!(
                        "unknown option for launch: {}",
                        arg.to_string_lossy()
                    ));
                } else {
                    if !positional.is_empty() {
                        return Err(format!(
                            "too many arguments for launch: {}",
                            arg.to_string_lossy()
                        ));
                    }
                    positional.push(arg.clone());
                    index += 1;
                }
            }
        }
    }

    match subcommand {
        None => Err("missing command".to_string()),
        Some(Subcommand::Tui) => Ok(Command::Tui { steam_root }),
        Some(Subcommand::Login) => Ok(Command::Login {
            account,
            steam_root,
        }),
        Some(Subcommand::List) => Ok(Command::List { json, steam_root }),
        Some(Subcommand::Launch) => {
            let Some(raw_appid) = positional.first() else {
                return Err("launch requires <appid>".to_string());
            };
            let appid = parse_appid(raw_appid)?;
            Ok(Command::Launch {
                appid,
                client,
                steam_root,
            })
        }
    }
}

fn parse_appid(raw: &OsStr) -> Result<u32, String> {
    let Some(text) = raw.to_str() else {
        return Err("invalid app ID: not valid UTF-8".to_string());
    };
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("invalid app ID: {text}"));
    }
    let appid: u32 = text
        .parse()
        .map_err(|_| format!("invalid app ID: {text}"))?;
    if appid == 0 {
        return Err("invalid app ID: 0".to_string());
    }
    Ok(appid)
}

fn selected_explicit_root(cli_root: Option<PathBuf>) -> Option<PathBuf> {
    if cli_root.is_some() {
        return cli_root;
    }
    env::var_os("STOME_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn discover_with_clients(explicit: Option<&Path>) -> Result<(Install, Vec<ClientInfo>), SteamError> {
    let env = Env::from_env();
    let clients = scan_clients();
    let install = discover(explicit, &env, &clients)?;
    Ok((install, clients))
}

fn run_tui_command(steam_root: Option<PathBuf>) -> i32 {
    let explicit = selected_explicit_root(steam_root);
    let (install, _clients) = match discover_with_clients(explicit.as_deref()) {
        Ok(found) => found,
        Err(error) => return report_install_error(error),
    };
    match tui::run(install) {
        Ok(()) => 0,
        Err(TuiError::NotATty) => {
            report_error(&TuiError::NotATty.to_string());
            2
        }
        Err(error) => {
            report_error(&error.to_string());
            1
        }
    }
}

fn run_list(json: bool, steam_root: Option<PathBuf>) -> i32 {
    let explicit = selected_explicit_root(steam_root);
    let (install, _clients) = match discover_with_clients(explicit.as_deref()) {
        Ok(found) => found,
        Err(error) => return report_install_error(error),
    };
    let games = match scan_games(&install.root) {
        Ok(games) => games,
        Err(error) => {
            report_error(&error.to_string());
            return 1;
        }
    };

    let output = if json {
        format_json(&install, &games)
    } else {
        format_human(&install, &games)
    };
    let code = write_stdout(output.as_bytes());
    if !json && games.is_empty() {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "No installed games.");
    }
    code
}

fn run_login(account: Option<OsString>, steam_root: Option<PathBuf>) -> i32 {
    let account = match account {
        None => None,
        Some(raw) => match raw.into_string() {
            Ok(name) => match validate_account(&name) {
                Ok(()) => Some(name),
                Err(message) => return usage_error(message),
            },
            Err(_) => return usage_error("Steam account name must be valid UTF-8"),
        },
    };

    let explicit = selected_explicit_root(steam_root);
    let (install, clients) = match discover_with_clients(explicit.as_deref()) {
        Ok(found) => found,
        Err(error) => return report_install_error(error),
    };

    match login_request(&install, account.as_deref(), &clients) {
        Ok(LoginOutcome::AlreadyRunning) => {
            let mut output = String::new();
            output.push_str("Steam is already running.\n");
            output.push_str(&format!("root: {}\n", display_path(&install.root)));
            output.push_str(&format!("home: {}\n", display_path(&install.home)));
            if let Some(user) = last_user(&install.root) {
                output.push_str(&format!("user: {}\n", sanitize_controls(&user)));
            }
            write_stdout(output.as_bytes())
        }
        Ok(LoginOutcome::Started) => {
            let mut output = String::new();
            output.push_str("Steam start requested.\n");
            output.push_str(&format!("root: {}\n", display_path(&install.root)));
            output.push_str(&format!("home: {}\n", display_path(&install.home)));
            write_stdout(output.as_bytes())
        }
        Err(error) => {
            report_error(&error.to_string());
            1
        }
    }
}

fn run_launch(appid: u32, client: bool, steam_root: Option<PathBuf>) -> i32 {
    let explicit = selected_explicit_root(steam_root);
    let (install, _clients) = match discover_with_clients(explicit.as_deref()) {
        Ok(found) => found,
        Err(error) => return report_install_error(error),
    };
    let games = match scan_games(&install.root) {
        Ok(games) => games,
        Err(error) => {
            report_error(&error.to_string());
            return 1;
        }
    };
    let Some(game) = games.iter().find(|game| game.appid == appid) else {
        report_error(&format!("game {appid} is not installed"));
        return 1;
    };
    if !client {
        return match launch::launch_direct(&install, game) {
            Ok(()) => 0,
            Err(error) => {
                report_error(&error.to_string());
                1
            }
        };
    }
    let clients = scan_clients();
    match launch_request(&install, appid, &clients) {
        Ok(()) => 0,
        Err(error) => {
            report_error(&error.to_string());
            1
        }
    }
}

fn format_human(install: &Install, games: &[Game]) -> String {
    let mut output = String::new();
    output.push_str(&format!("root: {}\n", display_path(&install.root)));
    output.push_str(&format!("{:<9} {:<10} {}\n", "ID", "SIZE", "NAME"));
    for game in games {
        let size = format_size(game.size_on_disk);
        output.push_str(&format!(
            "{:<9} {:<10} {}\n",
            game.appid,
            size,
            sanitize_controls(&game.name)
        ));
    }
    output
}

fn format_json(install: &Install, games: &[Game]) -> String {
    let mut output = String::new();
    output.push_str("{\"root\":\"");
    push_json_string(&mut output, &install.root.to_string_lossy());
    output.push_str("\",\"games\":[");
    for (index, game) in games.iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        output.push_str("{\"appid\":");
        output.push_str(&game.appid.to_string());
        output.push_str(",\"name\":\"");
        push_json_string(&mut output, &game.name);
        output.push_str("\",\"size_on_disk\":");
        output.push_str(&game.size_on_disk.to_string());
        output.push_str(",\"library\":\"");
        push_json_string(&mut output, &game.library.to_string_lossy());
        output.push_str("\"}");
    }
    output.push_str("]}\n");
    output
}

fn push_json_string(output: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                let code = c as u32;
                output.push_str("\\u00");
                output.push(hex_digit((code >> 4) & 0x0f));
                output.push(hex_digit(code & 0x0f));
            }
            _ => output.push(c),
        }
    }
}

fn hex_digit(value: u32) -> char {
    char::from_digit(value, 16).unwrap_or('0')
}

fn display_path(path: &Path) -> String {
    sanitize_controls(&path.to_string_lossy())
}

fn write_stdout(bytes: &[u8]) -> i32 {
    let mut stdout = io::stdout().lock();
    match stdout.write_all(bytes).and_then(|_| stdout.flush()) {
        Ok(()) => 0,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            report_error(&format!("failed to write output: {error}"));
            1
        }
    }
}

fn report_error(message: &str) {
    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "stome: {}", sanitize_controls(message));
}

fn usage_error(message: &str) -> i32 {
    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "stome: {}", sanitize_controls(message));
    let _ = stderr.write_all(USAGE.as_bytes());
    2
}

fn report_install_error(error: SteamError) -> i32 {
    let code = match error {
        SteamError::InvalidExplicitRoot(_) => 2,
        _ => 1,
    };
    report_error(&error.to_string());
    code
}
