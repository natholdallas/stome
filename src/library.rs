use crate::vdf::{parse_appmanifest, parse_libraryfolders};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const EXCLUDED_APPIDS: [u32; 9] = [
    228980, 1070560, 1391110, 1628350, 4183110, 1161040, 1826330, 2180100, 1493710,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    pub appid: u32,
    pub name: String,
    pub search_name: String,
    pub library: PathBuf,
    pub install_dir: String,
    pub size_on_disk: u64,
}

#[derive(Debug)]
pub enum ScanError {
    RootUnresolvable {
        path: PathBuf,
        source: io::Error,
    },
    SteamAppsUnreadable {
        path: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RootUnresolvable { path, source } => {
                write!(f, "cannot resolve Steam root '{}': {source}", path.display())
            }
            Self::SteamAppsUnreadable { path, source } => {
                write!(f, "cannot read '{}': {source}", path.display())
            }
        }
    }
}

impl std::error::Error for ScanError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RootUnresolvable { source, .. }
            | Self::SteamAppsUnreadable { source, .. } => Some(source),
        }
    }
}

pub fn scan_games(root: &Path) -> Result<Vec<Game>, ScanError> {
    let root = fs::canonicalize(root).map_err(|source| ScanError::RootUnresolvable {
        path: root.to_path_buf(),
        source,
    })?;
    let root_steamapps = root.join("steamapps");
    let root_entries = fs::read_dir(&root_steamapps).map_err(|source| {
        ScanError::SteamAppsUnreadable {
            path: root_steamapps.clone(),
            source,
        }
    })?;
    let root_manifests = collect_manifests(root_entries).map_err(|source| {
        ScanError::SteamAppsUnreadable {
            path: root_steamapps.clone(),
            source,
        }
    })?;

    let extra_libraries = extra_library_roots(&root, &root_steamapps);
    let mut seen_appids = HashSet::new();
    let mut games = Vec::new();

    for manifest in &root_manifests {
        consider_manifest(manifest, &root, &mut seen_appids, &mut games);
    }
    for library in extra_libraries {
        let Ok(entries) = fs::read_dir(library.join("steamapps")) else {
            continue;
        };
        let manifests = collect_manifests(entries).unwrap_or_default();
        for manifest in &manifests {
            consider_manifest(manifest, &library, &mut seen_appids, &mut games);
        }
    }

    games.sort_by(|a, b| {
        a.search_name
            .cmp(&b.search_name)
            .then_with(|| a.appid.cmp(&b.appid))
    });
    Ok(games)
}

pub fn library_roots(root: &Path) -> Result<Vec<PathBuf>, ScanError> {
    let root = fs::canonicalize(root).map_err(|source| ScanError::RootUnresolvable {
        path: root.to_path_buf(),
        source,
    })?;
    let root_steamapps = root.join("steamapps");
    fs::read_dir(&root_steamapps).map_err(|source| ScanError::SteamAppsUnreadable {
        path: root_steamapps.clone(),
        source,
    })?;
    let mut roots = vec![root.clone()];
    roots.extend(extra_library_roots(&root, &root_steamapps));
    Ok(roots)
}

fn extra_library_roots(root: &Path, root_steamapps: &Path) -> Vec<PathBuf> {
    let folders = fs::read(root_steamapps.join("libraryfolders.vdf"))
        .ok()
        .and_then(|bytes| parse_libraryfolders(&bytes).ok())
        .unwrap_or_default();
    let mut folders = folders;
    folders.sort_by_key(|(index, _)| *index);

    let mut seen_libraries = HashSet::new();
    seen_libraries.insert(root.to_path_buf());
    let mut roots = Vec::new();
    for (_, folder) in folders {
        let folder_path = Path::new(&folder);
        if !folder_path.is_absolute() {
            continue;
        }
        let Ok(canonical) = fs::canonicalize(folder_path) else {
            continue;
        };
        if !canonical.is_dir() || !seen_libraries.insert(canonical.clone()) {
            continue;
        }
        let steamapps = canonical.join("steamapps");
        if fs::read_dir(&steamapps).is_err() {
            continue;
        }
        roots.push(canonical);
    }
    roots
}

fn collect_manifests(entries: fs::ReadDir) -> io::Result<Vec<PathBuf>> {
    let mut manifests = Vec::new();
    for entry in entries {
        let entry = entry?;
        if is_manifest_file_name(entry.file_name().as_os_str()) {
            manifests.push(entry.path());
        }
    }
    manifests.sort();
    Ok(manifests)
}

fn is_manifest_file_name(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let Some(middle) = name
        .strip_prefix("appmanifest_")
        .and_then(|rest| rest.strip_suffix(".acf"))
    else {
        return false;
    };
    !middle.is_empty()
        && middle.bytes().all(|b| b.is_ascii_digit())
        && middle.parse::<u32>().is_ok()
}

fn consider_manifest(
    manifest_path: &Path,
    library: &Path,
    seen_appids: &mut HashSet<u32>,
    games: &mut Vec<Game>,
) {
    let Ok(bytes) = fs::read(manifest_path) else {
        return;
    };
    let Ok(manifest) = parse_appmanifest(&bytes) else {
        return;
    };
    if manifest.appid == 0 || manifest.state_flags & 4 == 0 {
        return;
    }
    if !is_single_install_dir(&manifest.install_dir) {
        return;
    }
    let install_path = library
        .join("steamapps")
        .join("common")
        .join(&manifest.install_dir);
    if !install_path.is_dir() {
        return;
    }
    if is_excluded_tool(manifest.appid, &manifest.name) {
        return;
    }
    if !seen_appids.insert(manifest.appid) {
        return;
    }
    let search_name = manifest.name.to_lowercase();
    games.push(Game {
        appid: manifest.appid,
        name: manifest.name,
        search_name,
        library: library.to_path_buf(),
        install_dir: manifest.install_dir,
        size_on_disk: manifest.size_on_disk,
    });
}

fn is_single_install_dir(install_dir: &str) -> bool {
    !install_dir.is_empty()
        && install_dir != "."
        && install_dir != ".."
        && !install_dir.contains('/')
        && !install_dir.contains('\0')
        && !Path::new(install_dir).is_absolute()
}

fn is_excluded_tool(appid: u32, name: &str) -> bool {
    if EXCLUDED_APPIDS.contains(&appid) {
        return true;
    }
    let lower = name.to_lowercase();
    if lower.starts_with("steam linux runtime") {
        return true;
    }
    if matches!(
        lower.as_str(),
        "steamworks common redistributables"
            | "proton experimental"
            | "proton hotfix"
            | "proton next"
            | "proton bleeding edge"
    ) {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("proton ") {
        if rest
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_digit())
        {
            return true;
        }
    }
    lower.ends_with("easyanticheat runtime") || lower.ends_with("battleye runtime")
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while unit + 1 < UNITS.len() && value >= 1024.0 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

pub fn sanitize_controls(input: &str) -> String {
    input
        .chars()
        .map(|c| {
            if c == '\u{7f}' || ('\u{0}'..='\u{1f}').contains(&c) {
                ' '
            } else {
                c
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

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
                "stome-lib-{label}-{}-{seq}-{nanos}",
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

    fn make_steam_root(path: &Path) {
        fs::create_dir_all(path.join("steamapps/common")).unwrap();
        fs::write(path.join("steam.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(path.join("steam.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn write_manifest(
        library: &Path,
        file_appid: u32,
        appid: u32,
        name: &str,
        state_flags: u32,
        install_dir: &str,
        size_on_disk: u64,
    ) {
        let manifest = format!(
            "\"AppState\"\n{{\n\t\"appid\" \"{appid}\"\n\t\"name\" \"{name}\"\n\t\"StateFlags\" \"{state_flags}\"\n\t\"installdir\" \"{install_dir}\"\n\t\"SizeOnDisk\" \"{size_on_disk}\"\n}}\n"
        );
        fs::write(
            library
                .join("steamapps")
                .join(format!("appmanifest_{file_appid}.acf")),
            manifest,
        )
        .unwrap();
    }

    fn make_game_dir(library: &Path, install_dir: &str) {
        fs::create_dir_all(library.join("steamapps/common").join(install_dir)).unwrap();
    }

    #[test]
    fn scans_configured_libraries_and_filters_tools_and_invalid_entries() {
        let temp = TempDir::new("fixture");
        let root = temp.path().join("Root");
        let second = temp.path().join("Second");
        make_steam_root(&root);
        make_steam_root(&second);

        let missing = temp.path().join("does-not-exist");
        let libraryfolders = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\" \"{}\"\n\t\t\"label\" \"\"\n\t\t\"apps\" {{ \"228980\" \"1\" }}\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\" \"{}\"\n\t\t\"apps\" {{ \"20\" \"2\" }}\n\t}}\n\t\"2\"\n\t{{\n\t\t\"path\" \"{}\"\n\t}}\n\t\"3\"\n\t{{\n\t\t\"path\" \"{}\"\n\t}}\n}}\n",
            root.display(),
            second.display(),
            missing.display(),
            second.display()
        );
        fs::write(root.join("steamapps/libraryfolders.vdf"), libraryfolders).unwrap();

        write_manifest(&root, 10, 10, "Alpha Quest", 4, "AlphaQuest", 4096);
        make_game_dir(&root, "AlphaQuest");
        write_manifest(
            &root,
            228980,
            228980,
            "Steamworks Common Redistributables",
            4,
            "Steamworks Shared",
            4096,
        );
        make_game_dir(&root, "Steamworks Shared");

        write_manifest(&second, 20, 20, r#"βeta \"Quest\""#, 4, "BetaQuest", 8192);
        make_game_dir(&second, "BetaQuest");
        write_manifest(&second, 10, 10, "Duplicate Alpha", 4, "DupAlpha", 4096);
        make_game_dir(&second, "DupAlpha");
        write_manifest(
            &second,
            1628350,
            1628350,
            "Steam Linux Runtime 4.0",
            4,
            "Runtime",
            500,
        );
        make_game_dir(&second, "Runtime");
        write_manifest(
            &second,
            1493710,
            1493710,
            "Proton EasyAntiCheat Runtime",
            4,
            "Eac",
            500,
        );
        make_game_dir(&second, "Eac");
        write_manifest(&second, 100, 100, "Proton 9.0 (Beta)", 4, "ProtonNine", 500);
        make_game_dir(&second, "ProtonNine");
        write_manifest(&second, 40, 40, "Partial", 2, "Partial", 500);
        make_game_dir(&second, "Partial");
        write_manifest(&second, 50, 50, "Missing Dir", 4, "MissingDir", 500);
        write_manifest(&second, 51, 51, "Bad Dir", 4, "../escape", 500);

        let games = scan_games(&root).unwrap();
        assert_eq!(games.len(), 2);
        assert_eq!(games[0].appid, 10);
        assert_eq!(games[0].name, "Alpha Quest");
        assert_eq!(games[0].search_name, "alpha quest");
        assert_eq!(games[0].library, root);
        assert_eq!(games[0].install_dir, "AlphaQuest");
        assert_eq!(games[0].size_on_disk, 4096);
        assert_eq!(games[1].appid, 20);
        assert_eq!(games[1].name, "βeta \"Quest\"");
        assert_eq!(games[1].search_name, "βeta \"quest\"");
        assert_eq!(games[1].library, second);
        assert_eq!(games[1].install_dir, "BetaQuest");
        assert_eq!(games[1].size_on_disk, 8192);
    }

    #[test]
    fn corrupt_or_missing_libraryfolders_still_scans_root() {
        let temp = TempDir::new("corrupt-lib");
        let root = temp.path().join("Root");
        make_steam_root(&root);
        write_manifest(&root, 10, 10, "Root Game", 4, "RootGame", 1024);
        make_game_dir(&root, "RootGame");

        let games = scan_games(&root).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].appid, 10);

        fs::write(root.join("steamapps/libraryfolders.vdf"), b"\"libraryfolders\" {").unwrap();
        let games = scan_games(&root).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].appid, 10);
    }

    #[test]
    fn unreadable_root_steamapps_is_an_error() {
        let temp = TempDir::new("missing-steamapps");
        let root = temp.path().join("Root");
        fs::create_dir_all(&root).unwrap();
        assert!(matches!(
            scan_games(&root),
            Err(ScanError::SteamAppsUnreadable { .. })
        ));
        assert!(scan_games(&temp.path().join("Nope")).is_err());
    }

    #[test]
    fn empty_installation_is_ok() {
        let temp = TempDir::new("empty");
        let root = temp.path().join("Root");
        make_steam_root(&root);
        assert!(scan_games(&root).unwrap().is_empty());
    }

    #[test]
    fn invalid_earlier_appid_entry_does_not_block_later_valid_entry() {
        let temp = TempDir::new("dedup-invalid");
        let root = temp.path().join("Root");
        let second = temp.path().join("Second");
        make_steam_root(&root);
        make_steam_root(&second);
        fs::write(
            root.join("steamapps/libraryfolders.vdf"),
            format!(
                "\"libraryfolders\" {{ \"1\" {{ \"path\" \"{}\" }} }}\n",
                second.display()
            ),
        )
        .unwrap();
        write_manifest(&root, 10, 10, "Root Partial", 2, "RootPartial", 100);
        make_game_dir(&root, "RootPartial");
        write_manifest(&second, 10, 10, "Second Valid", 4, "SecondValid", 200);
        make_game_dir(&second, "SecondValid");

        let games = scan_games(&root).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].name, "Second Valid");
        assert_eq!(games[0].library, second);
    }

    #[test]
    fn libraries_are_scanned_in_ascending_index_order() {
        let temp = TempDir::new("index-order");
        let root = temp.path().join("Root");
        let low = temp.path().join("Low");
        let high = temp.path().join("High");
        for path in [&root, &low, &high] {
            make_steam_root(path);
        }
        fs::write(
            root.join("steamapps/libraryfolders.vdf"),
            format!(
                "\"libraryfolders\" {{\n \"9\" {{ \"path\" \"{}\" }}\n \"2\" {{ \"path\" \"{}\" }} }}\n",
                high.display(),
                low.display()
            ),
        )
        .unwrap();
        write_manifest(&low, 20, 20, "Same Game Low Index", 4, "LowDir", 100);
        make_game_dir(&low, "LowDir");
        write_manifest(&high, 20, 20, "Same Game High Index", 4, "HighDir", 100);
        make_game_dir(&high, "HighDir");

        let games = scan_games(&root).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].name, "Same Game Low Index");
        assert_eq!(games[0].library, low);
    }

    #[test]
    fn tool_name_rules_are_narrow() {
        assert!(is_excluded_tool(228980, "Anything"));
        assert!(is_excluded_tool(1, "Steam Linux Runtime 3.0"));
        assert!(is_excluded_tool(1, "Steam Linux Runtime Sniper"));
        assert!(is_excluded_tool(1, "Steamworks Common Redistributables"));
        assert!(is_excluded_tool(1, "Proton Experimental"));
        assert!(is_excluded_tool(1, "Proton Hotfix"));
        assert!(is_excluded_tool(1, "Proton Next"));
        assert!(is_excluded_tool(1, "Proton Bleeding Edge"));
        assert!(is_excluded_tool(1, "Proton 9.0 (Beta)"));
        assert!(is_excluded_tool(1, "Some Game EasyAntiCheat Runtime"));
        assert!(is_excluded_tool(1, "Some Game BattlEye Runtime"));
        assert!(!is_excluded_tool(1, "Proton Squad"));
        assert!(!is_excluded_tool(1, "Proton"));
        assert!(!is_excluded_tool(1, "My Proton Game"));
        assert!(!is_excluded_tool(1, "ProtonX"));
        assert!(!is_excluded_tool(1, "Normal Game"));
    }

    #[test]
    fn install_dir_must_be_one_normal_component() {
        assert!(is_single_install_dir("Game"));
        assert!(is_single_install_dir("Game Dir"));
        assert!(!is_single_install_dir(""));
        assert!(!is_single_install_dir("."));
        assert!(!is_single_install_dir(".."));
        assert!(!is_single_install_dir("a/b"));
        assert!(!is_single_install_dir("/abs"));
        assert!(!is_single_install_dir("Game/"));
        assert!(!is_single_install_dir("bad\0name"));
    }

    #[test]
    fn format_size_uses_binary_units() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1024), "1.0 KiB");
        assert_eq!(format_size(4096), "4.0 KiB");
        assert_eq!(format_size(8192), "8.0 KiB");
        assert_eq!(format_size(2050650 * 1024), "2.0 GiB");
    }

    #[test]
    fn control_characters_are_replaced() {
        assert_eq!(
            sanitize_controls("a\nb\tc\u{1b}[31m\u{7f}d"),
            "a b c [31m d"
        );
    }
}
