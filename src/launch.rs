use crate::library::{library_roots, Game, ScanError};
use crate::steam::{spawn_detached, Install};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const EXCLUDED_EXES: [&str; 12] = [
    "unitycrashhandler32.exe",
    "unitycrashhandler64.exe",
    "crashreport.exe",
    "installermessage.exe",
    "install.exe",
    "uninstall.exe",
    "setup.exe",
    "dxsetup.exe",
    "vcredist_x64.exe",
    "vcredist_x86.exe",
    "easyanticheat_setup.exe",
    "easyanticheat_eos_setup.exe",
];

const NATIVE_RUNTIMES: [&str; 3] = [
    "SteamLinuxRuntime_sniper",
    "SteamLinuxRuntime_soldier",
    "SteamLinuxRuntime_4",
];

#[derive(Debug)]
pub enum LaunchError {
    Libraries(ScanError),
    GameDirectoryMissing {
        path: PathBuf,
    },
    NoExecutable {
        appid: u32,
        path: PathBuf,
    },
    MissingRuntime {
        appid: u32,
        name: &'static str,
    },
    MissingProton {
        appid: u32,
    },
    PrefixCreate {
        path: PathBuf,
        source: io::Error,
    },
    MountPaths,
    Spawn {
        program: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Libraries(error) => error.fmt(f),
            Self::GameDirectoryMissing { path } => {
                write!(f, "game directory not found: {}", path.display())
            }
            Self::NoExecutable { appid, path } => {
                write!(
                    f,
                    "no clientless launch target found for app {appid} in {}",
                    path.display()
                )
            }
            Self::MissingRuntime { appid, name } => {
                write!(f, "{name} entry point not found for app {appid}")
            }
            Self::MissingProton { appid } => {
                write!(f, "no installed Proton tool found for app {appid}")
            }
            Self::PrefixCreate { path, source } => {
                write!(
                    f,
                    "cannot prepare Proton prefix '{}': {source}",
                    path.display()
                )
            }
            Self::MountPaths => f.write_str("cannot build STEAM_COMPAT_MOUNTS"),
            Self::Spawn { program, source } => {
                write!(f, "failed to launch '{}': {source}", program.display())
            }
        }
    }
}

impl std::error::Error for LaunchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Libraries(error) => Some(error),
            Self::PrefixCreate { source, .. } | Self::Spawn { source, .. } => Some(source),
            _ => None,
        }
    }
}

enum Target {
    Native(PathBuf),
    Windows(PathBuf),
}

struct FileEntry {
    name: OsString,
    path: PathBuf,
    len: u64,
    executable: bool,
}

pub fn launch_direct(install: &Install, game: &Game) -> Result<(), LaunchError> {
    let game_dir = game
        .library
        .join("steamapps")
        .join("common")
        .join(&game.install_dir);
    if !game_dir.is_dir() {
        return Err(LaunchError::GameDirectoryMissing { path: game_dir });
    }

    let target = resolve_target(game, &game_dir)?;
    let libraries = library_roots(&install.root).map_err(LaunchError::Libraries)?;
    let (program, command) = match target {
        Target::Native(target) => build_native_command(install, game, &game_dir, &libraries, target)?,
        Target::Windows(target) => {
            build_windows_command(install, game, &game_dir, &libraries, target)?
        }
    };
    spawn_detached(command).map_err(|source| LaunchError::Spawn { program, source })
}

fn resolve_target(game: &Game, game_dir: &Path) -> Result<Target, LaunchError> {
    let top_level = direct_files(game_dir);

    let mut scripts: Vec<&FileEntry> = top_level
        .iter()
        .filter(|entry| {
            entry.executable
                && Path::new(&entry.name).extension() == Some(OsStr::new("sh"))
                && has_magic(&entry.path, b"#!")
        })
        .collect();
    if !scripts.is_empty() {
        scripts.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
        return Ok(Target::Native(scripts[0].path.clone()));
    }

    let mut elfs: Vec<&FileEntry> = top_level
        .iter()
        .filter(|entry| entry.executable && has_magic(&entry.path, b"\x7fELF"))
        .collect();
    if !elfs.is_empty() {
        elfs.sort_by(|a, b| {
            b.len
                .cmp(&a.len)
                .then_with(|| a.name.as_bytes().cmp(b.name.as_bytes()))
        });
        return Ok(Target::Native(elfs[0].path.clone()));
    }

    let install_norm = normalize(&game.install_dir);
    let name_norm = normalize(&game.name);
    let mut exe_candidates: Vec<(&FileEntry, u8)> = Vec::new();
    for entry in &top_level {
        if !is_exe_name(&entry.name) {
            continue;
        }
        let basename_lower = entry.name.to_string_lossy().to_lowercase();
        if EXCLUDED_EXES.contains(&basename_lower.as_str()) {
            continue;
        }
        let stem = Path::new(&entry.name)
            .file_stem()
            .unwrap_or(entry.name.as_os_str());
        let stem_norm = normalize(&stem.to_string_lossy());
        let rank = if basename_lower == "start_protected_game.exe" {
            0
        } else if basename_lower == "launch.exe" {
            1
        } else if !stem_norm.is_empty()
            && (stem_norm == install_norm || stem_norm == name_norm)
        {
            2
        } else if stem_is_affix(&stem_norm, &install_norm)
            || stem_is_affix(&stem_norm, &name_norm)
            || (!install_norm.is_empty() && stem_norm.starts_with(&install_norm))
        {
            3
        } else {
            4
        };
        exe_candidates.push((entry, rank));
    }
    if let Some((entry, _)) = exe_candidates.iter().min_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.0.name.as_bytes().cmp(b.0.name.as_bytes()))
    }) {
        return Ok(Target::Windows(entry.path.clone()));
    }

    let bin_files = direct_files(&game_dir.join("bin"));
    let mut bin_elfs: Vec<&FileEntry> = bin_files
        .iter()
        .filter(|entry| entry.executable && has_magic(&entry.path, b"\x7fELF"))
        .collect();
    if !bin_elfs.is_empty() {
        bin_elfs.sort_by(|a, b| {
            b.len
                .cmp(&a.len)
                .then_with(|| a.name.as_bytes().cmp(b.name.as_bytes()))
        });
        return Ok(Target::Native(bin_elfs[0].path.clone()));
    }

    Err(LaunchError::NoExecutable {
        appid: game.appid,
        path: game_dir.to_path_buf(),
    })
}

fn build_native_command(
    install: &Install,
    game: &Game,
    game_dir: &Path,
    libraries: &[PathBuf],
    target: PathBuf,
) -> Result<(PathBuf, Command), LaunchError> {
    let mut runtime = None;
    'runtimes: for library in libraries {
        for name in NATIVE_RUNTIMES {
            let candidate = library
                .join("steamapps")
                .join("common")
                .join(name)
                .join("_v2-entry-point");
            if is_executable_file(&candidate) {
                runtime = Some(candidate);
                break 'runtimes;
            }
        }
    }

    let (program, mut command) = match runtime {
        Some(runtime) => {
            let mut command = Command::new(&runtime);
            command
                .arg("--verb=waitforexitandrun")
                .arg("--")
                .arg(&target);
            (runtime, command)
        }
        None => {
            let command = Command::new(&target);
            (target, command)
        }
    };
    command.current_dir(game_dir);
    apply_direct_environment(&mut command, install, game, libraries.iter().cloned())?;
    Ok((program, command))
}

fn build_windows_command(
    install: &Install,
    game: &Game,
    game_dir: &Path,
    libraries: &[PathBuf],
    target: PathBuf,
) -> Result<(PathBuf, Command), LaunchError> {
    let runtime = libraries
        .iter()
        .map(|library| {
            library
                .join("steamapps")
                .join("common")
                .join("SteamLinuxRuntime_4")
                .join("_v2-entry-point")
        })
        .find(|candidate| is_executable_file(candidate))
        .ok_or(LaunchError::MissingRuntime {
            appid: game.appid,
            name: "Steam Linux Runtime 4.0",
        })?;

    let proton = find_proton(install, libraries).ok_or(LaunchError::MissingProton {
        appid: game.appid,
    })?;

    let mut prefix = None;
    for library in libraries {
        let base = library
            .join("steamapps")
            .join("compatdata")
            .join(game.appid.to_string());
        if base.join("pfx").is_dir() {
            prefix = Some(base);
            break;
        }
    }
    let prefix = match prefix {
        Some(prefix) => prefix,
        None => {
            let base = game
                .library
                .join("steamapps")
                .join("compatdata")
                .join(game.appid.to_string());
            fs::create_dir_all(&base).map_err(|source| LaunchError::PrefixCreate {
                path: base.clone(),
                source,
            })?;
            base
        }
    };

    let mut mounts: Vec<PathBuf> = libraries.to_vec();
    if let Some(parent) = proton.parent() {
        if let Ok(canonical) = fs::canonicalize(parent) {
            mounts.push(canonical);
        }
    }
    let mounts = env::join_paths(mounts).map_err(|_| LaunchError::MountPaths)?;

    let mut command = Command::new(&runtime);
    command
        .arg("--verb=waitforexitandrun")
        .arg("--")
        .arg(&proton)
        .arg("waitforexitandrun")
        .arg(&target)
        .current_dir(game_dir);
    command
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", &install.root)
        .env("STEAM_COMPAT_DATA_PATH", &prefix)
        .env("STEAM_COMPAT_APP_ID", game.appid.to_string())
        .env("SteamAppId", game.appid.to_string())
        .env("SteamGameId", game.appid.to_string())
        .env("STEAM_COMPAT_MOUNTS", mounts);
    Ok((runtime, command))
}

fn apply_direct_environment<I>(
    command: &mut Command,
    install: &Install,
    game: &Game,
    libraries: I,
) -> Result<(), LaunchError>
where
    I: IntoIterator<Item = PathBuf>,
{
    let mounts = env::join_paths(libraries).map_err(|_| LaunchError::MountPaths)?;
    command
        .env("SteamAppId", game.appid.to_string())
        .env("SteamGameId", game.appid.to_string())
        .env("STEAM_COMPAT_APP_ID", game.appid.to_string())
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", &install.root)
        .env("STEAM_COMPAT_MOUNTS", mounts);
    Ok(())
}

fn find_proton(install: &Install, libraries: &[PathBuf]) -> Option<PathBuf> {
    for name in ["Proton - Experimental", "Proton Hotfix"] {
        for library in libraries {
            let candidate = library
                .join("steamapps")
                .join("common")
                .join(name)
                .join("proton");
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    let custom = install
        .root
        .join("compatibilitytools.d")
        .join("proton-ge-custom")
        .join("proton");
    if is_executable_file(&custom) {
        return Some(custom);
    }

    let mut candidates = Vec::new();
    for library in libraries {
        let common = library.join("steamapps").join("common");
        let Ok(entries) = fs::read_dir(&common) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_name().as_bytes().starts_with(b"Proton") {
                continue;
            }
            let candidate = entry.path().join("proton");
            if is_executable_file(&candidate) {
                candidates.push(candidate);
            }
        }
    }
    candidates.sort_by(|a, b| a.as_os_str().as_bytes().cmp(b.as_os_str().as_bytes()));
    candidates.into_iter().next()
}

fn direct_files(dir: &Path) -> Vec<FileEntry> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let executable = metadata.permissions().mode() & 0o111 != 0;
        files.push(FileEntry {
            name: entry.file_name(),
            path,
            len: metadata.len(),
            executable,
        });
    }
    files
}

fn has_magic(path: &Path, expected: &[u8]) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut buffer = [0u8; 4];
    let len = expected.len();
    if len > buffer.len() {
        return false;
    }
    let mut read = 0;
    while read < len {
        match file.read(&mut buffer[read..len]) {
            Ok(0) => return false,
            Ok(count) => read += count,
            Err(_) => return false,
        }
    }
    &buffer[..len] == expected
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn is_exe_name(name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe")
}

fn normalize(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn stem_is_affix(stem: &str, candidate: &str) -> bool {
    !stem.is_empty() && (candidate.starts_with(stem) || candidate.ends_with(stem))
}
