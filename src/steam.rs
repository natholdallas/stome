use crate::vdf::parse_loginusers;
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const SCRIPT_LIMIT: u64 = 64 * 1024;
const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const DEFAULT_DATA_DIRS: &str = "/usr/local/share:/usr/share";
const CLIENT_START_TIMEOUT: Duration = Duration::from_secs(30);
const CLIENT_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    pub root: PathBuf,
    pub home: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInfo {
    pub root: PathBuf,
    pub home: PathBuf,
    pub started: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Env {
    pub home: Option<PathBuf>,
    pub xdg_data_home: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub xdg_data_dirs: Option<OsString>,
    pub fakehome: Option<PathBuf>,
    pub path: Option<OsString>,
}

impl Env {
    pub fn from_env() -> Self {
        fn path_var(key: &str) -> Option<PathBuf> {
            let value = env::var_os(key)?;
            if value.is_empty() {
                None
            } else {
                Some(PathBuf::from(value))
            }
        }
        Self {
            home: path_var("HOME"),
            xdg_data_home: path_var("XDG_DATA_HOME"),
            xdg_config_home: path_var("XDG_CONFIG_HOME"),
            xdg_data_dirs: env::var_os("XDG_DATA_DIRS"),
            fakehome: path_var("FAKEHOME"),
            path: env::var_os("PATH"),
        }
    }
}

#[derive(Debug)]
pub enum SteamError {
    InvalidExplicitRoot(PathBuf),
    NotFound,
    HomeUnavailable(PathBuf),
    SpawnFailed { path: PathBuf, source: io::Error },
    StartTimeout,
}

impl fmt::Display for SteamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidExplicitRoot(path) => {
                write!(f, "invalid Steam root: {}", path.display())
            }
            Self::NotFound => f.write_str("no Steam installation found"),
            Self::HomeUnavailable(root) => {
                write!(
                    f,
                    "could not determine HOME for Steam installation '{}'",
                    root.display()
                )
            }
            Self::SpawnFailed { path, source } => {
                write!(f, "failed to launch '{}': {source}", path.display())
            }
            Self::StartTimeout => {
                f.write_str("Steam did not start in time; run 'stome login' first")
            }
        }
    }
}

impl std::error::Error for SteamError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SpawnFailed { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginOutcome {
    AlreadyRunning,
    Started,
}

pub fn validate_account(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        Err("Steam account name cannot be empty")
    } else if name.starts_with('-') {
        Err("Steam account name cannot start with '-'")
    } else if name.chars().any(char::is_control) {
        Err("Steam account name cannot contain control characters")
    } else {
        Ok(())
    }
}

pub fn discover(
    explicit: Option<&Path>,
    env: &Env,
    clients: &[ClientInfo],
) -> Result<Install, SteamError> {
    if let Some(path) = explicit {
        let (root, entry_home) =
            resolve_path_input(path).ok_or_else(|| SteamError::InvalidExplicitRoot(path.to_path_buf()))?;
        if let Some(home) = entry_home {
            return Ok(Install { root, home });
        }
        let candidate_homes = collect_candidate_homes(env);
        let home = determine_home(&root, env, clients, None, &candidate_homes)?;
        return Ok(Install { root, home });
    }

    // 1. A running Steam client, preferring the newest valid installation.
    if let Some((_, root, home)) = clients
        .iter()
        .filter_map(|client| {
            let root = canonical_valid_root(&client.root)?;
            Some((client.started, root, client.home.clone()))
        })
        .max_by_key(|(started, _, _)| *started)
    {
        return Ok(Install { root, home });
    }

    // 2. The current process environment.
    if let Some(fakehome) = nonempty_path(&env.fakehome) {
        if let Some(root) = resolve_home(fakehome) {
            return Ok(Install {
                root,
                home: fakehome.to_path_buf(),
            });
        }
    }
    if let Some(home) = nonempty_path(&env.home) {
        if let Some(root) = resolve_home(home) {
            return Ok(Install {
                root,
                home: home.to_path_buf(),
            });
        }
    }

    // 3. fakehome values statically recovered from desktop entries and PATH wrappers.
    let candidate_homes = collect_candidate_homes(env);
    for home in &candidate_homes {
        if let Some(root) = resolve_home(home) {
            return Ok(Install {
                root,
                home: home.clone(),
            });
        }
    }

    // 4. Conventional Steam roots and home directories.
    enum RootChoice {
        Direct(PathBuf),
        Home(PathBuf),
    }
    let mut choices: Vec<RootChoice> = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    let mut push_direct = |path: PathBuf, choices: &mut Vec<RootChoice>| {
        if seen_paths.insert(path.clone()) {
            choices.push(RootChoice::Direct(path));
        }
    };
    let env_home = nonempty_path(&env.home);
    if let Some(home) = env_home {
        push_direct(home.join(".steam/root"), &mut choices);
        push_direct(home.join(".steam/steam"), &mut choices);
        push_direct(home.join(".steam"), &mut choices);
    }
    if let Some(data_home) = xdg_data_home(env) {
        push_direct(data_home.join("Steam"), &mut choices);
    }
    if let Some(home) = env_home {
        push_direct(home.join(".local/share/Steam"), &mut choices);
        push_direct(
            home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
            &mut choices,
        );
        choices.push(RootChoice::Home(
            home.join(".var/app/com.valvesoftware.Steam/home"),
        ));
        push_direct(
            home.join("snap/steam/common/.local/share/Steam"),
            &mut choices,
        );
        choices.push(RootChoice::Home(home.join("snap/steam/common")));
    }

    for choice in choices {
        match choice {
            RootChoice::Direct(path) => {
                if let Some(root) = canonical_valid_root(&path) {
                    let home =
                        determine_home(&root, env, clients, None, &candidate_homes)?;
                    return Ok(Install { root, home });
                }
            }
            RootChoice::Home(home) => {
                if let Some(root) = resolve_home(&home) {
                    return Ok(Install { root, home });
                }
            }
        }
    }

    Err(SteamError::NotFound)
}

pub fn resolve_home(home: &Path) -> Option<PathBuf> {
    for link in ["root", "steam"] {
        let candidate = home.join(".steam").join(link);
        if let Some(root) = canonical_valid_root(&candidate) {
            return Some(root);
        }
    }
    None
}

fn resolve_path_input(path: &Path) -> Option<(PathBuf, Option<PathBuf>)> {
    // The path itself is an effective HOME.
    if let Some(root) = resolve_home(path) {
        return Some((root, Some(path.to_path_buf())));
    }
    // The path itself is the .steam directory.
    for link in ["root", "steam"] {
        let candidate = path.join(link);
        if let Some(root) = canonical_valid_root(&candidate) {
            let home = match path.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
                _ => PathBuf::from("."),
            };
            return Some((root, Some(home)));
        }
    }
    // The path itself is a Steam root.
    canonical_valid_root(path).map(|root| (root, None))
}

fn determine_home(
    root: &Path,
    env: &Env,
    clients: &[ClientInfo],
    entry_home: Option<&Path>,
    candidate_homes: &[PathBuf],
) -> Result<PathBuf, SteamError> {
    if let Some(home) = entry_home {
        return Ok(home.to_path_buf());
    }

    if let Some(client) = clients
        .iter()
        .filter(|client| {
            canonical_valid_root(&client.root)
                .is_some_and(|client_root| client_root == root)
        })
        .max_by_key(|client| client.started)
    {
        return Ok(client.home.clone());
    }

    for home in candidate_homes {
        if resolve_home(home).as_deref() == Some(root) {
            return Ok(home.clone());
        }
    }

    let nested_home = root.join("home");
    if resolve_home(&nested_home).as_deref() == Some(root) {
        return Ok(nested_home);
    }

    if let Some(home) = nonempty_path(&env.home) {
        return Ok(home.to_path_buf());
    }

    Err(SteamError::HomeUnavailable(root.to_path_buf()))
}

fn is_valid_root(root: &Path) -> bool {
    let steam_sh = root.join("steam.sh");
    let Ok(metadata) = fs::metadata(&steam_sh) else {
        return false;
    };
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return false;
    }
    fs::metadata(root.join("steamapps"))
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false)
}

fn canonical_valid_root(path: &Path) -> Option<PathBuf> {
    let canonical = fs::canonicalize(path).ok()?;
    is_valid_root(&canonical).then_some(canonical)
}

pub fn client_running(install: &Install, clients: &[ClientInfo]) -> bool {
    clients.iter().any(|client| {
        let root_matches = fs::canonicalize(&client.root)
            .map(|root| root == install.root)
            .unwrap_or_else(|_| client.root == install.root);
        root_matches && client.home == install.home
    })
}

pub fn login_request(
    install: &Install,
    account: Option<&str>,
    clients: &[ClientInfo],
) -> Result<LoginOutcome, SteamError> {
    if client_running(install, clients) {
        return Ok(LoginOutcome::AlreadyRunning);
    }
    let mut args: Vec<OsString> = Vec::with_capacity(3);
    args.push(OsString::from("-silent"));
    if let Some(account) = account {
        args.push(OsString::from("-login"));
        args.push(OsString::from(account));
    }
    spawn_client(install, &args)?;
    Ok(LoginOutcome::Started)
}

fn wait_for_client(
    install: &Install,
    timeout: Duration,
    poll_interval: Duration,
    mut scan: impl FnMut() -> Vec<ClientInfo>,
) -> Result<(), SteamError> {
    let deadline = Instant::now() + timeout;
    loop {
        if client_running(install, &scan()) {
            return Ok(());
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(SteamError::StartTimeout);
        }
        thread::sleep(poll_interval.min(deadline - now));
    }
}

pub fn launch_request(
    install: &Install,
    appid: u32,
    clients: &[ClientInfo],
) -> Result<(), SteamError> {
    if !client_running(install, clients) {
        spawn_client(install, &[OsString::from("-silent")])?;
        wait_for_client(
            install,
            CLIENT_START_TIMEOUT,
            CLIENT_POLL_INTERVAL,
            scan_clients,
        )?;
    }
    let args = [
        OsString::from("-applaunch"),
        OsString::from(appid.to_string()),
    ];
    spawn_client(install, &args)
}

pub fn spawn_client(install: &Install, args: &[OsString]) -> Result<(), SteamError> {
    let steam_sh = install.root.join("steam.sh");
    let mut command = Command::new(&steam_sh);
    command
        .args(args)
        .current_dir(&install.root)
        .env("HOME", &install.home);
    spawn_detached(command).map_err(|source| SteamError::SpawnFailed {
        path: steam_sh.clone(),
        source,
    })
}

pub(crate) fn spawn_detached(mut command: Command) -> io::Result<()> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = command.spawn()?;
    let _ = std::thread::Builder::new()
        .name("child-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

pub fn scan_clients() -> Vec<ClientInfo> {
    let current_home = env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut clients: HashMap<(PathBuf, PathBuf), u64> = HashMap::new();

    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let proc_dir = entry.path();
        let Ok(exe) = fs::read_link(proc_dir.join("exe")) else {
            continue;
        };
        let Some(exe) = clean_exe_path(exe) else {
            continue;
        };
        let Some(root) = find_client_root(&exe) else {
            continue;
        };
        let home = read_proc_home(&proc_dir)
            .or_else(|| current_home.clone())
            .unwrap_or_default();
        if home.as_os_str().is_empty() {
            continue;
        }
        let Ok(stat) = fs::read_to_string(proc_dir.join("stat")) else {
            continue;
        };
        let Some(started) = parse_start_time(&stat) else {
            continue;
        };
        let key = (root, home);
        clients
            .entry(key)
            .and_modify(|existing| {
                if started > *existing {
                    *existing = started;
                }
            })
            .or_insert(started);
        let _ = pid;
    }

    let mut result: Vec<ClientInfo> = clients
        .into_iter()
        .map(|((root, home), started)| ClientInfo {
            root,
            home,
            started,
        })
        .collect();
    result.sort_by(|a, b| {
        b.started
            .cmp(&a.started)
            .then_with(|| a.root.cmp(&b.root))
            .then_with(|| a.home.cmp(&b.home))
    });
    result
}

fn clean_exe_path(path: PathBuf) -> Option<PathBuf> {
    let bytes = path.as_os_str().as_bytes();
    let cleaned = bytes.strip_suffix(b" (deleted)").unwrap_or(bytes);
    let file_name = cleaned.rsplit(|byte| *byte == b'/').next().unwrap_or(cleaned);
    if file_name != b"steam" {
        return None;
    }
    if cleaned.len() == bytes.len() {
        Some(path)
    } else {
        Some(PathBuf::from(OsString::from_vec(cleaned.to_vec())))
    }
}

fn find_client_root(exe: &Path) -> Option<PathBuf> {
    let mut ancestor = exe.parent();
    for _ in 0..3 {
        let directory = ancestor?;
        if let Some(root) = canonical_valid_root(directory) {
            return Some(root);
        }
        ancestor = directory.parent();
    }
    None
}

fn read_proc_home(proc_dir: &Path) -> Option<PathBuf> {
    let bytes = fs::read(proc_dir.join("environ")).ok()?;
    for entry in bytes.split(|byte| *byte == 0) {
        if let Some(value) = entry.strip_prefix(b"HOME=") {
            if !value.is_empty() {
                return Some(PathBuf::from(OsString::from_vec(value.to_vec())));
            }
        }
    }
    None
}

fn parse_start_time(stat: &str) -> Option<u64> {
    let close = stat.rfind(')')?;
    let fields = stat.get(close + 1..)?.split_whitespace();
    fields.skip(19).next()?.parse::<u64>().ok()
}

pub fn last_user(root: &Path) -> Option<String> {
    let bytes = fs::read(root.join("config/loginusers.vdf")).ok()?;
    let users = parse_loginusers(&bytes).ok()?;
    let selected = users
        .iter()
        .filter(|user| user.most_recent)
        .max_by_key(|user| user.timestamp)
        .or_else(|| users.iter().max_by_key(|user| user.timestamp))?;
    let label = if !selected.persona_name.is_empty() {
        &selected.persona_name
    } else {
        &selected.account_name
    };
    (!label.is_empty()).then(|| label.clone())
}

fn nonempty_path(value: &Option<PathBuf>) -> Option<&Path> {
    value
        .as_deref()
        .filter(|path| !path.as_os_str().is_empty())
}

fn nonempty_os(value: &Option<OsString>) -> Option<&OsStr> {
    value.as_deref().filter(|value| !value.is_empty())
}

fn xdg_data_home(env: &Env) -> Option<PathBuf> {
    if let Some(path) = nonempty_path(&env.xdg_data_home) {
        Some(path.to_path_buf())
    } else {
        nonempty_path(&env.home).map(|home| home.join(".local/share"))
    }
}

fn xdg_config_home(env: &Env) -> Option<PathBuf> {
    if let Some(path) = nonempty_path(&env.xdg_config_home) {
        Some(path.to_path_buf())
    } else {
        nonempty_path(&env.home).map(|home| home.join(".config"))
    }
}

fn xdg_data_dirs(env: &Env) -> Vec<PathBuf> {
    let raw = nonempty_os(&env.xdg_data_dirs)
        .map(OsStr::to_os_string)
        .unwrap_or_else(|| OsString::from(DEFAULT_DATA_DIRS));
    env::split_paths(&raw)
        .filter(|path| !path.as_os_str().is_empty())
        .collect()
}

fn path_dirs(env: &Env) -> Vec<PathBuf> {
    let raw = nonempty_os(&env.path)
        .map(OsStr::to_os_string)
        .unwrap_or_else(|| OsString::from(DEFAULT_PATH));
    env::split_paths(&raw)
        .filter(|path| !path.as_os_str().is_empty())
        .collect()
}

fn desktop_entries(env: &Env) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Some(data_home) = xdg_data_home(env) {
        files.push(data_home.join("applications/steam.desktop"));
    }
    for dir in xdg_data_dirs(env) {
        files.push(dir.join("applications/steam.desktop"));
    }
    if let Some(config_home) = xdg_config_home(env) {
        files.push(config_home.join("autostart/steam.desktop"));
    }
    files
}

fn collect_candidate_homes(env: &Env) -> Vec<PathBuf> {
    let mut homes = Vec::new();
    let path_dirs = path_dirs(env);

    for desktop in desktop_entries(env) {
        let Ok(bytes) = fs::read(&desktop) else {
            continue;
        };
        let Some(exec) = desktop_exec(&bytes) else {
            continue;
        };
        let Some(tokens) = split_desktop_exec(&exec) else {
            continue;
        };
        inspect_exec_tokens(&tokens, env, &path_dirs, &mut homes);
    }

    for dir in &path_dirs {
        let candidate = dir.join("steam");
        if is_executable_file(&candidate) {
            scan_script_for_homes(&candidate, env, &mut homes);
            break;
        }
    }

    let mut seen = HashSet::new();
    homes.retain(|home| seen.insert(home.clone()));
    homes
}

fn desktop_exec(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut in_desktop_entry = false;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_desktop_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        if let Some(value) = line.strip_prefix("Exec=") {
            return Some(value.to_string());
        }
    }
    None
}

fn split_desktop_exec(input: &str) -> Option<Vec<String>> {
    let mut raw_tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars();

    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            Some('"') => match c {
                '"' => quote = None,
                '\\' => current.push(chars.next()?),
                _ => current.push(c),
            },
            Some(_) => return None,
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    in_token = true;
                }
                '\\' => {
                    current.push(chars.next()?);
                    in_token = true;
                }
                c if c.is_whitespace() => {
                    if in_token {
                        raw_tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                _ => {
                    current.push(c);
                    in_token = true;
                }
            },
        }
    }
    if quote.is_some() {
        return None;
    }
    if in_token {
        raw_tokens.push(current);
    }

    let mut tokens = Vec::new();
    for raw in raw_tokens {
        let cleaned = strip_field_codes(&raw);
        if cleaned.is_empty() && !raw.is_empty() {
            continue;
        }
        tokens.push(cleaned);
    }
    Some(tokens)
}

fn strip_field_codes(input: &str) -> String {
    let mut output = String::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            output.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('U' | 'u' | 'F' | 'f' | 'i' | 'c' | 'k') => {
                chars.next();
            }
            Some('%') => {
                chars.next();
                output.push('%');
            }
            _ => output.push('%'),
        }
    }
    output
}

fn inspect_exec_tokens(
    tokens: &[String],
    env: &Env,
    path_dirs: &[PathBuf],
    homes: &mut Vec<PathBuf>,
) {
    if tokens.is_empty() {
        return;
    }
    let mut index = 0;
    if is_env_command_name(&tokens[index]) {
        index += 1;
        while let Some(token) = tokens.get(index) {
            let Some((name, value)) = assignment_parts(token) else {
                break;
            };
            if matches!(name, "HOME" | "FAKEHOME") && !value.is_empty() {
                homes.push(PathBuf::from(value));
            }
            index += 1;
        }
    }
    let Some(command) = tokens.get(index) else {
        return;
    };
    if let Some(path) = resolve_command(command, path_dirs) {
        scan_script_for_homes(&path, env, homes);
    }
}

fn resolve_command(command: &str, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    if command.is_empty() {
        return None;
    }
    if command.contains('/') {
        let path = PathBuf::from(command);
        return fs::metadata(&path)
            .map(|metadata| metadata.is_file())
            .unwrap_or(false)
            .then_some(path);
    }
    for dir in path_dirs {
        let candidate = dir.join(command);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn scan_script_for_homes(path: &Path, env: &Env, homes: &mut Vec<PathBuf>) {
    let Ok(metadata) = fs::metadata(path) else {
        return;
    };
    if !metadata.is_file() || metadata.len() > SCRIPT_LIMIT {
        return;
    }
    let Ok(bytes) = fs::read(path) else {
        return;
    };
    if bytes.len() as u64 > SCRIPT_LIMIT || !bytes.starts_with(b"#!") {
        return;
    }
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        scan_shell_line(line, env, homes);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ShellToken {
    Word(String),
    Separator,
}

fn tokenize_shell_line(line: &str) -> Option<Vec<ShellToken>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                current.push(c);
                if c == '\'' {
                    quote = None;
                }
            }
            Some('"') => {
                current.push(c);
                if c == '"' {
                    quote = None;
                } else if c == '\\' {
                    let next = chars.next()?;
                    current.push(next);
                }
            }
            Some(_) => return None,
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    current.push(c);
                    in_word = true;
                }
                '\\' => {
                    current.push(c);
                    in_word = true;
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                c if c.is_whitespace() => {
                    if in_word {
                        tokens.push(ShellToken::Word(std::mem::take(&mut current)));
                        in_word = false;
                    }
                }
                ';' | '&' | '|' => {
                    if in_word {
                        tokens.push(ShellToken::Word(std::mem::take(&mut current)));
                        in_word = false;
                    }
                    while let Some(&next) = chars.peek() {
                        if matches!(next, ';' | '&' | '|') {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    tokens.push(ShellToken::Separator);
                }
                '#' if !in_word => break,
                _ => {
                    current.push(c);
                    in_word = true;
                }
            },
        }
    }
    if quote.is_some() {
        return None;
    }
    if in_word {
        tokens.push(ShellToken::Word(current));
    }
    Some(tokens)
}

fn scan_shell_line(line: &str, env: &Env, homes: &mut Vec<PathBuf>) {
    let Some(tokens) = tokenize_shell_line(line) else {
        return;
    };
    let mut index = 0;
    while index < tokens.len() {
        while matches!(tokens.get(index), Some(ShellToken::Separator)) {
            index += 1;
        }
        if index >= tokens.len() {
            break;
        }

        // `export NAME=VALUE ...` sets variables for the script's own environment.
        if matches!(tokens.get(index), Some(ShellToken::Word(word)) if word == "export") {
            index += 1;
            while let Some(ShellToken::Word(word)) = tokens.get(index) {
                let Some((name, value)) = assignment_parts(word) else {
                    break;
                };
                record_assignment(name, value, env, homes);
                index += 1;
            }
            while index < tokens.len() && !matches!(tokens[index], ShellToken::Separator) {
                index += 1;
            }
            continue;
        }

        // Leading assignments on this command.
        while let Some(ShellToken::Word(word)) = tokens.get(index) {
            let Some((name, value)) = assignment_parts(word) else {
                break;
            };
            record_assignment(name, value, env, homes);
            index += 1;
        }
        if index >= tokens.len() {
            break;
        }

        // Transparent prefixes around `env` are still statically recognizable.
        let mut command_index = index;
        while let Some(ShellToken::Word(word)) = tokens.get(command_index) {
            if matches!(word.as_str(), "exec" | "command") {
                command_index += 1;
            } else {
                break;
            }
        }

        // `env NAME=VALUE ...` scopes assignments to the invoked command.
        if let Some(ShellToken::Word(word)) = tokens.get(command_index) {
            if is_env_command_name(word) {
                let mut env_index = command_index + 1;
                while let Some(ShellToken::Word(assignment)) = tokens.get(env_index) {
                    let Some((name, value)) = assignment_parts(assignment) else {
                        break;
                    };
                    record_assignment(name, value, env, homes);
                    env_index += 1;
                }
            }
        }

        while index < tokens.len() && !matches!(tokens[index], ShellToken::Separator) {
            index += 1;
        }
    }
}

fn is_env_command_name(word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    Path::new(word)
        .file_name()
        .and_then(|name| name.to_str())
        == Some("env")
}

fn assignment_parts(word: &str) -> Option<(&str, &str)> {
    let equals = word.find('=')?;
    let name = &word[..equals];
    is_env_name(name).then_some((name, &word[equals + 1..]))
}

fn is_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn record_assignment(name: &str, raw_value: &str, env: &Env, homes: &mut Vec<PathBuf>) {
    if !matches!(name, "HOME" | "FAKEHOME") {
        return;
    }
    if let Some(value) = evaluate_shell_value(raw_value, env) {
        if !value.is_empty() {
            homes.push(PathBuf::from(value));
        }
    }
}

struct ExpansionContext {
    home: Option<String>,
    xdg_data_home: Option<String>,
}

impl ExpansionContext {
    fn new(env: &Env) -> Self {
        let home = nonempty_path(&env.home).map(|path| path.to_string_lossy().into_owned());
        let xdg_data_home = match nonempty_path(&env.xdg_data_home) {
            Some(path) => Some(path.to_string_lossy().into_owned()),
            None => home.as_ref().map(|home| {
                Path::new(home)
                    .join(".local/share")
                    .to_string_lossy()
                    .into_owned()
            }),
        };
        Self {
            home,
            xdg_data_home,
        }
    }

    fn lookup(&self, name: &str) -> Option<String> {
        match name {
            "HOME" => self.home.clone(),
            "XDG_DATA_HOME" => self.xdg_data_home.clone(),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellQuote {
    None,
    Single,
    Double,
}

fn evaluate_shell_value(raw: &str, env: &Env) -> Option<String> {
    let context = ExpansionContext::new(env);
    let chars: Vec<char> = raw.chars().collect();
    let mut output = String::new();
    let mut index = 0;
    let mut quote = ShellQuote::None;
    let mut at_start = true;

    while index < chars.len() {
        let c = chars[index];
        match quote {
            ShellQuote::Single => {
                if c == '\'' {
                    quote = ShellQuote::None;
                    index += 1;
                } else {
                    output.push(c);
                    index += 1;
                }
                at_start = false;
            }
            ShellQuote::Double => {
                match c {
                    '"' => {
                        quote = ShellQuote::None;
                        index += 1;
                    }
                    '\\' => {
                        let next = *chars.get(index + 1)?;
                        output.push(next);
                        index += 2;
                    }
                    '`' => return None,
                    '$' => {
                        let (expanded, next) = expand_dollar(&chars, index, &context)?;
                        output.push_str(&expanded);
                        index = next;
                    }
                    _ => {
                        output.push(c);
                        index += 1;
                    }
                }
                at_start = false;
            }
            ShellQuote::None => match c {
                '\'' => {
                    quote = ShellQuote::Single;
                    index += 1;
                    at_start = false;
                }
                '"' => {
                    quote = ShellQuote::Double;
                    index += 1;
                    at_start = false;
                }
                '\\' => {
                    let next = *chars.get(index + 1)?;
                    output.push(next);
                    index += 2;
                    at_start = false;
                }
                '`' => return None,
                '~' if at_start => {
                    match chars.get(index + 1) {
                        None => {
                            output.push_str(&context.home.clone()?);
                            index += 1;
                        }
                        Some('/') => {
                            output.push_str(&context.home.clone()?);
                            index += 1;
                        }
                        Some(_) => return None,
                    }
                    at_start = false;
                }
                '$' => {
                    let (expanded, next) = expand_dollar(&chars, index, &context)?;
                    output.push_str(&expanded);
                    index = next;
                    at_start = false;
                }
                _ => {
                    output.push(c);
                    index += 1;
                    at_start = false;
                }
            },
        }
    }
    if quote != ShellQuote::None {
        return None;
    }
    Some(output)
}

fn expand_dollar(
    chars: &[char],
    index: usize,
    context: &ExpansionContext,
) -> Option<(String, usize)> {
    let Some(&next) = chars.get(index + 1) else {
        return Some(("$".to_string(), index + 1));
    };
    if next == '(' {
        return None;
    }
    if next == '{' {
        let mut cursor = index + 2;
        let mut name = String::new();
        while cursor < chars.len() && chars[cursor] != '}' {
            name.push(chars[cursor]);
            cursor += 1;
        }
        if cursor >= chars.len() {
            return None;
        }
        let value = context.lookup(&name)?;
        return Some((value, cursor + 1));
    }
    if next.is_ascii_alphabetic() || next == '_' {
        let mut cursor = index + 1;
        let mut name = String::new();
        while cursor < chars.len()
            && (chars[cursor].is_ascii_alphanumeric() || chars[cursor] == '_')
        {
            name.push(chars[cursor]);
            cursor += 1;
        }
        let value = context.lookup(&name)?;
        return Some((value, cursor));
    }
    if next.is_ascii_digit() || matches!(next, '@' | '*' | '#' | '?' | '-' | '!' | '$') {
        return None;
    }
    Some(("$".to_string(), index + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "stome-steam-{label}-{}-{seq}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            let path = fs::canonicalize(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn make_root(base: &Path, name: &str) -> PathBuf {
        let root = fs::canonicalize(base).unwrap().join(name);
        fs::create_dir_all(root.join("steamapps/common")).unwrap();
        fs::write(root.join("steam.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(root.join("steam.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        root
    }

    fn attach_home(home: &Path, root: &Path) {
        fs::create_dir_all(home.join(".steam")).unwrap();
        symlink(root, home.join(".steam/root")).unwrap();
    }

    fn write_executable(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn isolated_env(base: &Path, home: &Path) -> Env {
        let data = base.join("xdg-data");
        let config = base.join("xdg-config");
        let data_dirs = base.join("xdg-data-dirs");
        let empty_bin = base.join("empty-bin");
        let normal_home = base.join("normal-home");
        for dir in [&data, &config, &data_dirs, &empty_bin, &normal_home] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::create_dir_all(home).unwrap();
        Env {
            home: Some(normal_home),
            xdg_data_home: Some(data),
            xdg_config_home: Some(config),
            xdg_data_dirs: Some(data_dirs.into_os_string()),
            fakehome: None,
            path: Some(empty_bin.into_os_string()),
        }
    }

    fn with_home(mut env: Env, home: PathBuf) -> Env {
        env.home = Some(home);
        env
    }

    #[test]
    fn desktop_wrapper_fakehome_is_found_without_executing_script() {
        let temp = TempDir::new("desktop");
        let root = make_root(temp.path(), "SteamRoot");
        let env = isolated_env(temp.path(), &temp.path().join("ignored-home"));
        let data_home = env.xdg_data_home.clone().unwrap();
        let custom_home = data_home.join("custom-home");
        attach_home(&custom_home, &root);

        let sentinel = temp.path().join("SENTINEL");
        let wrapper = temp.path().join("bin/steam-wrapper");
        write_executable(
            &wrapper,
            &format!(
                "#!/bin/sh\ntouch '{}'\nFAKEHOME=\"$XDG_DATA_HOME/custom-home\" exec /nonexistent/fakehome /usr/bin/steam \"$@\"\n",
                sentinel.display()
            ),
        );
        let desktop = data_home.join("applications/steam.desktop");
        fs::create_dir_all(desktop.parent().unwrap()).unwrap();
        fs::write(
            &desktop,
            format!(
                "[Desktop Entry]\nName=Steam\nExec={} %U\n\n[Desktop Action Store]\nExec=/should/not/be/read %U\n",
                wrapper.display()
            ),
        )
        .unwrap();

        let install = discover(None, &env, &[]).unwrap();
        assert_eq!(install.root, root);
        assert_eq!(install.home, custom_home);
        assert!(!sentinel.exists(), "wrapper script must not be executed");
        assert_ne!(install.home, root.join("home"));
    }

    #[test]
    fn active_client_takes_priority_over_current_home_installation() {
        let temp = TempDir::new("client-priority");
        let root_a = make_root(temp.path(), "RootA");
        let root_b = make_root(temp.path(), "RootB");
        let home_a = temp.path().join("home-a");
        attach_home(&home_a, &root_a);
        let env = with_home(isolated_env(temp.path(), &home_a), home_a.clone());
        let home_b = temp.path().join("client-b-home");
        fs::create_dir_all(&home_b).unwrap();
        let clients = vec![
            ClientInfo {
                root: root_a.clone(),
                home: home_a.clone(),
                started: 50,
            },
            ClientInfo {
                root: root_b.clone(),
                home: home_b.clone(),
                started: 100,
            },
        ];

        let install = discover(None, &env, &clients).unwrap();
        assert_eq!(install.root, root_b);
        assert_eq!(install.home, home_b);
    }

    #[test]
    fn explicit_paths_normalize_root_home_and_steam_directory() {
        let temp = TempDir::new("explicit");
        let root = make_root(temp.path(), "Root");
        let home = temp.path().join("fake-home");
        attach_home(&home, &root);
        let env = isolated_env(temp.path(), &temp.path().join("ignored-home"));
        let current_home = env.home.clone().unwrap();

        let from_home = discover(Some(&home), &env, &[]).unwrap();
        assert_eq!(from_home.root, root);
        assert_eq!(from_home.home, home);

        let from_steam_dir = discover(Some(&home.join(".steam")), &env, &[]).unwrap();
        assert_eq!(from_steam_dir.root, root);
        assert_eq!(from_steam_dir.home, home);

        let from_root = discover(Some(&root), &env, &[]).unwrap();
        assert_eq!(from_root.root, root);
        assert_eq!(from_root.home, current_home);

        let invalid = temp.path().join("not-steam");
        fs::create_dir_all(&invalid).unwrap();
        assert!(matches!(
            discover(Some(&invalid), &env, &[]),
            Err(SteamError::InvalidExplicitRoot(_))
        ));
    }

    #[test]
    fn current_environment_home_can_be_fakehome() {
        let temp = TempDir::new("current-home");
        let root = make_root(temp.path(), "Root");
        let home = temp.path().join("current-fakehome");
        attach_home(&home, &root);
        let env = with_home(isolated_env(temp.path(), &home), home.clone());

        let install = discover(None, &env, &[]).unwrap();
        assert_eq!(install.root, root);
        assert_eq!(install.home, home);
    }

    #[test]
    fn nested_root_home_is_used_when_it_resolves_to_root() {
        let temp = TempDir::new("nested-home");
        let root = make_root(temp.path(), "Root");
        let nested = root.join("home");
        attach_home(&nested, &root);
        let env = isolated_env(temp.path(), &temp.path().join("other-home"));

        let install = discover(Some(&root), &env, &[]).unwrap();
        assert_eq!(install.root, root);
        assert_eq!(install.home, nested);
    }

    #[test]
    fn path_steam_wrapper_is_scanned_without_execution() {
        let temp = TempDir::new("path-wrapper");
        let root = make_root(temp.path(), "Root");
        let mut env = isolated_env(temp.path(), &temp.path().join("normal-home"));
        let fakehome = env.xdg_data_home.clone().unwrap().join("steam-path-home");
        attach_home(&fakehome, &root);
        let bin = temp.path().join("path-bin");
        fs::create_dir_all(&bin).unwrap();
        let sentinel = temp.path().join("PATH-SENTINEL");
        write_executable(
            &bin.join("steam"),
            &format!(
                "#!/bin/sh\ntouch '{}'\nexport FAKEHOME=\"$XDG_DATA_HOME/steam-path-home\"\nexec /usr/bin/steam \"$@\"\n",
                sentinel.display()
            ),
        );
        env.path = Some(bin.into_os_string());

        let install = discover(None, &env, &[]).unwrap();
        assert_eq!(install.root, root);
        assert_eq!(install.home, fakehome);
        assert!(!sentinel.exists(), "PATH wrapper must not be executed");
    }

    #[test]
    fn last_user_prefers_most_recent_then_newest_timestamp() {
        let temp = TempDir::new("last-user");
        let root = temp.path().join("Root");
        fs::create_dir_all(root.join("config")).unwrap();
        let users = br#"
            "users"
            {
                "1"
                {
                    "AccountName" "old"
                    "PersonaName" "Old Name"
                    "timestamp" "500"
                }
                "2"
                {
                    "AccountName" "recent"
                    "PersonaName" "Recent Name"
                    "MostRecent" "1"
                    "timestamp" "100"
                }
            }
        "#;
        fs::write(root.join("config/loginusers.vdf"), users).unwrap();
        assert_eq!(last_user(&root).as_deref(), Some("Recent Name"));

        let users = br#"
            "users"
            {
                "1"
                {
                    "AccountName" "old"
                    "PersonaName" "Old Name"
                    "timestamp" "500"
                }
                "2"
                {
                    "AccountName" "newer"
                    "MostRecent" "0"
                    "timestamp" "900"
                }
            }
        "#;
        fs::write(root.join("config/loginusers.vdf"), users).unwrap();
        assert_eq!(last_user(&root).as_deref(), Some("newer"));
    }

    #[test]
    fn shell_assignments_expand_supported_variables_and_quotes() {
        let env = Env {
            home: Some(PathBuf::from("/home/me")),
            xdg_data_home: None,
            ..Env::default()
        };
        assert_eq!(
            evaluate_shell_value("\"$XDG_DATA_HOME/Steam/home\"", &env).as_deref(),
            Some("/home/me/.local/share/Steam/home")
        );
        assert_eq!(
            evaluate_shell_value("$HOME/x", &env).as_deref(),
            Some("/home/me/x")
        );
        assert_eq!(
            evaluate_shell_value("${HOME}/x", &env).as_deref(),
            Some("/home/me/x")
        );
        assert_eq!(
            evaluate_shell_value("'$HOME/x'", &env).as_deref(),
            Some("$HOME/x")
        );
        assert_eq!(
            evaluate_shell_value("~/a\\ b", &env).as_deref(),
            Some("/home/me/a b")
        );
        assert_eq!(evaluate_shell_value("~", &env).as_deref(), Some("/home/me"));
        assert!(evaluate_shell_value("$UNKNOWN/x", &env).is_none());
        assert!(evaluate_shell_value("$(echo /x)", &env).is_none());
        assert!(evaluate_shell_value("`echo /x`", &env).is_none());
        assert!(evaluate_shell_value("\"$(echo /x)\"", &env).is_none());
        assert_eq!(
            evaluate_shell_value("'$(echo /x)'", &env).as_deref(),
            Some("$(echo /x)")
        );

        let env = Env {
            home: Some(PathBuf::from("/home/me")),
            xdg_data_home: Some(PathBuf::from("/custom/xdg")),
            ..Env::default()
        };
        assert_eq!(
            evaluate_shell_value("$XDG_DATA_HOME/Steam/home", &env).as_deref(),
            Some("/custom/xdg/Steam/home")
        );
    }

    #[test]
    fn shell_line_scanner_reads_leading_and_env_assignments_only() {
        let env = Env {
            home: Some(PathBuf::from("/home/me")),
            xdg_data_home: Some(PathBuf::from("/data")),
            ..Env::default()
        };
        let mut homes = Vec::new();
        scan_shell_line(
            "FAKEHOME=\"$XDG_DATA_HOME/custom\" LANG=x fakehome /usr/bin/steam \"$@\"",
            &env,
            &mut homes,
        );
        assert_eq!(homes, vec![PathBuf::from("/data/custom")]);

        homes.clear();
        scan_shell_line(
            "echo HOME=/ignored; env HOME=/env-home FAKEHOME=/env-fake /usr/bin/steam",
            &env,
            &mut homes,
        );
        assert_eq!(
            homes,
            vec![
                PathBuf::from("/env-home"),
                PathBuf::from("/env-fake"),
            ]
        );

        homes.clear();
        scan_shell_line("export HOME=/exported", &env, &mut homes);
        scan_shell_line(
            "HOME=/leading exec env FAKEHOME=/after-env true",
            &env,
            &mut homes,
        );
        assert_eq!(
            homes,
            vec![
                PathBuf::from("/exported"),
                PathBuf::from("/leading"),
                PathBuf::from("/after-env"),
            ]
        );

        homes.clear();
        scan_shell_line("HOME=$(touch /tmp/nope) steam", &env, &mut homes);
        assert!(homes.is_empty());
    }

    #[test]
    fn desktop_exec_tokenization_removes_field_codes_and_respects_quotes() {
        assert_eq!(
            split_desktop_exec("env HOME=/tmp/a /path/steam %U").unwrap(),
            vec!["env", "HOME=/tmp/a", "/path/steam"]
        );
        assert_eq!(
            split_desktop_exec("'/path/with space/steam' --x=%f %F").unwrap(),
            vec!["/path/with space/steam", "--x="]
        );
        assert_eq!(split_desktop_exec("\"unterminated").is_none(), true);
    }

    #[test]
    fn start_time_uses_field_22_after_last_comm_parenthesis() {
        let mut stat = String::from("123 (steam (weird))");
        for field in 3..22u32 {
            stat.push(' ');
            stat.push_str(&field.to_string());
        }
        stat.push_str(" 987654 23");
        assert_eq!(parse_start_time(&stat), Some(987654));
    }

    #[test]
    fn clean_exe_path_handles_deleted_suffix_and_name() {
        assert_eq!(
            clean_exe_path(PathBuf::from("/root/steamrt64/steam (deleted)")),
            Some(PathBuf::from("/root/steamrt64/steam"))
        );
        assert_eq!(
            clean_exe_path(PathBuf::from("/root/steamrt64/steam")),
            Some(PathBuf::from("/root/steamrt64/steam"))
        );
        assert_eq!(
            clean_exe_path(PathBuf::from("/root/steamwebhelper")),
            None
        );
    }

    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn wait_for_client_accepts_client_from_scanner() {
        let install = Install {
            root: PathBuf::from("/steam-root"),
            home: PathBuf::from("/steam-home"),
        };
        let calls = std::cell::Cell::new(0u32);
        let result = wait_for_client(
            &install,
            Duration::from_secs(1),
            Duration::from_millis(1),
            || {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Vec::new()
                } else {
                    vec![ClientInfo {
                        root: PathBuf::from("/steam-root"),
                        home: PathBuf::from("/steam-home"),
                        started: 1,
                    }]
                }
            },
        );
        assert!(result.is_ok());
        assert!(calls.get() >= 2);
    }

    #[test]
    fn wait_for_client_times_out() {
        let install = Install {
            root: PathBuf::from("/steam-root"),
            home: PathBuf::from("/steam-home"),
        };
        let result = wait_for_client(
            &install,
            Duration::from_millis(5),
            Duration::from_millis(1),
            Vec::new,
        );
        assert!(matches!(result, Err(SteamError::StartTimeout)));
    }

    #[test]
    fn scan_clients_detects_running_fixture_client() {
        let temp = TempDir::new("proc-client");
        let root = make_root(temp.path(), "Root");
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let runtime = root.join("steamrt64");
        fs::create_dir_all(&runtime).unwrap();
        let fake = runtime.join("steam");
        fs::copy("/bin/sleep", &fake).unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let child = Command::new(&fake)
            .arg("30")
            .env_clear()
            .env("HOME", &home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let _guard = ChildGuard(child);

        let found = (0..200).any(|_| {
            if scan_clients()
                .iter()
                .any(|client| client.root == root && client.home == home)
            {
                true
            } else {
                std::thread::sleep(Duration::from_millis(10));
                false
            }
        });
        assert!(found, "fixture client should be visible in /proc scan");
    }
}
