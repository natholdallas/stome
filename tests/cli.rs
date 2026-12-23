use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
            "stome-cli-{label}-{}-{seq}-{nanos}",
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

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    second: PathBuf,
    log: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new("fixture");
        let base = temp.path();
        let root = base.join("Root");
        let second = base.join("Second");
        let log = base.join("launch.log");
        let missing = base.join("MissingLibrary");

        create_steam_root(&root, Some(&log));
        create_steam_root(&second, Some(&log));
        fs::create_dir_all(root.join("home/.steam")).unwrap();
        symlink(&root, root.join("home/.steam/root")).unwrap();

        let libraryfolders = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\" \"{}\"\n\t\t\"apps\" {{ \"10\" \"1\" }}\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\" \"{}\"\n\t\t\"apps\" {{ \"20\" \"1\" }}\n\t}}\n\t\"2\"\n\t{{\n\t\t\"path\" \"{}\"\n\t}}\n\t\"3\"\n\t{{\n\t\t\"path\" \"{}\"\n\t}}\n}}\n",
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
        write_manifest(&second, 10, 10, "Duplicate Alpha", 4, "DuplicateAlpha", 4096);
        make_game_dir(&second, "DuplicateAlpha");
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
            "EasyAntiCheat",
            500,
        );
        make_game_dir(&second, "EasyAntiCheat");
        write_manifest(
            &second,
            100,
            100,
            "Proton 9.0 (Beta)",
            4,
            "ProtonNine",
            500,
        );
        make_game_dir(&second, "ProtonNine");
        write_manifest(&second, 40, 40, "Partial", 2, "Partial", 500);
        make_game_dir(&second, "Partial");
        write_manifest(&second, 50, 50, "Missing Directory", 4, "MissingDirectory", 500);

        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(
            root.join("config/loginusers.vdf"),
            "\"users\"\n{\n\t\"76561198000000000\"\n\t{\n\t\t\"AccountName\" \"tester\"\n\t\t\"PersonaName\" \"Test User\"\n\t\t\"MostRecent\" \"1\"\n\t\t\"timestamp\" \"100\"\n\t}\n}\n",
        )
        .unwrap();

        let root = fs::canonicalize(root).unwrap();
        let second = fs::canonicalize(second).unwrap();
        Self {
            _temp: temp,
            root,
            second,
            log,
        }
    }
}

struct BasicFixture {
    _temp: TempDir,
    root: PathBuf,
}

impl BasicFixture {
    fn new(label: &str) -> Self {
        let temp = TempDir::new(label);
        let root = temp.path().join("Root");
        create_steam_root(&root, None);
        let root = fs::canonicalize(root).unwrap();
        Self {
            _temp: temp,
            root,
        }
    }
}

fn create_steam_root(path: &Path, log: Option<&Path>) {
    fs::create_dir_all(path.join("steamapps/common")).unwrap();
    let script = if let Some(log) = log {
        format!(
            "#!/bin/sh\n{{\n  printf '%s\\0' \"$HOME\"\n  for a in \"$@\"; do printf '%s\\0' \"$a\"; done\n}} >> '{}'\n",
            shell_quote(&log.to_string_lossy())
        )
    } else {
        "#!/bin/sh\nexit 0\n".to_string()
    };
    fs::write(path.join("steam.sh"), script).unwrap();
    fs::set_permissions(path.join("steam.sh"), fs::Permissions::from_mode(0o755)).unwrap();
}

fn write_manifest(
    library: &Path,
    file_appid: u32,
    appid: u32,
    name_vdf: &str,
    state_flags: u32,
    install_dir: &str,
    size_on_disk: u64,
) {
    let manifest = format!(
        "\"AppState\"\n{{\n\t\"appid\" \"{appid}\"\n\t\"name\" \"{name_vdf}\"\n\t\"StateFlags\" \"{state_flags}\"\n\t\"installdir\" \"{install_dir}\"\n\t\"SizeOnDisk\" \"{size_on_disk}\"\n}}\n"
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

fn write_script(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn tool() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_stome"));
    command
        .stdin(Stdio::null())
        .env_remove("STOME_ROOT");
    command
}

fn code(output: &Output) -> i32 {
    output.status.code().expect("process should exit normally")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn clear_log(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("failed to clear log: {error}"),
    }
}

fn log_bytes(path: &Path) -> Vec<u8> {
    match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("failed to read log: {error}"),
    }
}

fn parse_fields(bytes: &[u8]) -> Vec<Vec<u8>> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut fields: Vec<Vec<u8>> = bytes
        .split(|byte| *byte == 0)
        .map(|field| field.to_vec())
        .collect();
    if bytes.last() == Some(&0) {
        fields.pop();
    }
    fields
}

fn wait_for_log_fields(path: &Path, required: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let bytes = log_bytes(path);
        if bytes.last() == Some(&0) {
            let fields = parse_fields(&bytes);
            if required.iter().all(|wanted| fields.contains(wanted)) {
                return fields;
            }
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for log fields {:?}; got {:?}",
                required.iter().map(|field| text(field)).collect::<Vec<_>>(),
                parse_fields(&bytes)
                    .iter()
                    .map(|field| text(field))
                    .collect::<Vec<_>>()
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_log(path: &Path, expected: &[Vec<u8>]) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let bytes = log_bytes(path);
        if bytes.last() == Some(&0) && parse_fields(&bytes) == expected {
            return;
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for log {:?}; got {:?}",
                expected.iter().map(|field| text(field)).collect::<Vec<_>>(),
                parse_fields(&bytes)
                    .iter()
                    .map(|field| text(field))
                    .collect::<Vec<_>>()
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn expected_json(fx: &Fixture) -> String {
    format!(
        "{{\"root\":\"{}\",\"games\":[{{\"appid\":10,\"name\":\"Alpha Quest\",\"size_on_disk\":4096,\"library\":\"{}\"}},{{\"appid\":20,\"name\":\"βeta \\\"Quest\\\"\",\"size_on_disk\":8192,\"library\":\"{}\"}}]}}\n",
        fx.root.display(),
        fx.root.display(),
        fx.second.display()
    )
}

fn expected_human(root: &Path) -> String {
    format!(
        "root: {}\nID        SIZE       NAME\n10        4.0 KiB    Alpha Quest\n20        8.0 KiB    βeta \"Quest\"\n",
        root.display()
    )
}

#[test]
fn list_json_and_human_match_fixture() {
    let fx = Fixture::new();

    let json = tool()
        .args(["list", "--json", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&json), 0);
    assert!(json.stderr.is_empty(), "stderr: {}", text(&json.stderr));
    assert_eq!(text(&json.stdout), expected_json(&fx));

    let human = tool()
        .args(["list", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&human), 0);
    assert!(human.stderr.is_empty(), "stderr: {}", text(&human.stderr));
    assert_eq!(text(&human.stdout), expected_human(&fx.root));

    let before_subcommand = tool()
        .arg("--steam-root")
        .arg(&fx.root)
        .args(["list", "--json"])
        .output()
        .unwrap();
    assert_eq!(code(&before_subcommand), 0);
    assert_eq!(text(&before_subcommand.stdout), expected_json(&fx));
}

#[test]
fn empty_installation_prints_empty_list_and_exits_zero() {
    let fx = BasicFixture::new("empty-list");

    let human = tool()
        .args(["list", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&human), 0);
    assert_eq!(
        text(&human.stdout),
        format!(
            "root: {}\nID        SIZE       NAME\n",
            fx.root.display()
        )
    );
    assert_eq!(text(&human.stderr), "No installed games.\n");

    let json = tool()
        .args(["list", "--json", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&json), 0);
    assert_eq!(
        text(&json.stdout),
        format!("{{\"root\":\"{}\",\"games\":[]}}\n", fx.root.display())
    );
    assert!(json.stderr.is_empty());
}

#[test]
fn environment_root_is_a_fallback_and_cli_root_wins() {
    let fx = Fixture::new();
    let missing = fx._temp.path().join("missing-root");

    let from_env = tool()
        .env("STOME_ROOT", &fx.root)
        .args(["list", "--json"])
        .output()
        .unwrap();
    assert_eq!(code(&from_env), 0);
    assert_eq!(text(&from_env.stdout), expected_json(&fx));

    let cli_wins = tool()
        .env("STOME_ROOT", &missing)
        .args(["--steam-root"])
        .arg(&fx.root)
        .args(["list", "--json"])
        .output()
        .unwrap();
    assert_eq!(code(&cli_wins), 0);
    assert_eq!(text(&cli_wins.stdout), expected_json(&fx));

    let invalid_env = tool()
        .env("STOME_ROOT", &missing)
        .args(["list", "--json"])
        .output()
        .unwrap();
    assert_eq!(code(&invalid_env), 2);
    assert!(text(&invalid_env.stderr).starts_with("stome: invalid Steam root"));
}

#[test]
fn json_and_human_output_escape_quotes_backslashes_and_controls() {
    let fx = BasicFixture::new("escape");
    make_game_dir(&fx.root, "EscapeGame");
    let mut manifest = Vec::new();
    manifest.extend_from_slice(
        br#""AppState"
{
  "appid" "7"
  "name" "A\"B\\C\nD\tT"#,
    );
    manifest.push(0x01);
    manifest.extend_from_slice(b"E");
    manifest.push(0x7f);
    manifest.extend_from_slice(b"F");
    manifest.extend_from_slice(
        b"\"\n  \"StateFlags\" \"4\"\n  \"installdir\" \"EscapeGame\"\n  \"SizeOnDisk\" \"1\"\n}\n",
    );
    fs::write(fx.root.join("steamapps/appmanifest_7.acf"), manifest).unwrap();

    let json = tool()
        .args(["list", "--json", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&json), 0);
    let json_text = text(&json.stdout);
    let escaped_name = "A\\\"B\\\\C\\u000aD\\u0009T\\u0001E\\u007fF";
    assert_eq!(
        json_text,
        format!(
            "{{\"root\":\"{}\",\"games\":[{{\"appid\":7,\"name\":\"{}\",\"size_on_disk\":1,\"library\":\"{}\"}}]}}\n",
            fx.root.display(),
            escaped_name,
            fx.root.display()
        )
    );
    for byte in &json.stdout[..json.stdout.len() - 1] {
        assert!(
            *byte >= 0x20 && *byte != 0x7f,
            "raw control byte {byte:#x} in JSON"
        );
    }

    let human = tool()
        .args(["list", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&human), 0);
    let human_text = text(&human.stdout);
    assert!(human_text.contains("A\"B\\C D T E F\n"), "{human_text:?}");
    assert!(!human_text.as_bytes().contains(&0x01));
    assert!(!human_text.as_bytes().contains(&0x7f));
}

#[test]
fn cli_usage_errors_and_runtime_boundaries_use_documented_codes() {
    let fx = Fixture::new();
    let missing = fx._temp.path().join("no-such-root");

    let unknown = tool().arg("bogus").output().unwrap();
    assert_eq!(code(&unknown), 2);
    assert!(text(&unknown.stderr).contains("Usage:"));

    let wrong_option = tool()
        .args(["list", "--account", "x", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&wrong_option), 2);
    assert!(text(&wrong_option.stderr).contains("Usage:"));

    let login_json = tool()
        .args(["login", "--json", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&login_json), 2);
    assert!(text(&login_json.stderr).contains("Usage:"));

    for bad_appid in ["abc", "0", "4294967296"] {
        let output = tool()
            .args(["launch", bad_appid, "--steam-root"])
            .arg(&fx.root)
            .output()
            .unwrap();
        assert_eq!(code(&output), 2, "appid {bad_appid}");
        assert!(text(&output.stderr).contains("Usage:"));
        assert!(output.stdout.is_empty());
    }

    let missing_appid = tool()
        .args(["launch", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&missing_appid), 2);
    assert!(text(&missing_appid.stderr).contains("Usage:"));

    let not_installed = tool()
        .args(["launch", "999", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&not_installed), 1);
    assert!(text(&not_installed.stderr).starts_with("stome:"));
    assert!(clear_log_bytes(&fx.log).is_empty());

    let invalid_root = tool()
        .args(["list", "--steam-root"])
        .arg(&missing)
        .output()
        .unwrap();
    assert_eq!(code(&invalid_root), 2);
    assert!(text(&invalid_root.stderr).starts_with("stome: invalid Steam root"));

    let bare_root = tool()
        .arg("--steam-root")
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&bare_root), 2);
    assert!(text(&bare_root.stderr).contains("Usage:"));
    assert!(bare_root.stdout.is_empty());

    let non_tty = tool()
        .args(["tui", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&non_tty), 2);
    assert!(text(&non_tty.stderr).contains("use 'stome list'"));
    assert!(non_tty.stdout.is_empty());
}

fn clear_log_bytes(path: &Path) -> Vec<u8> {
    clear_log(path);
    log_bytes(path)
}

#[test]
fn help_and_version_write_stdout_and_exit_zero() {
    let help = tool().arg("--help").output().unwrap();
    assert_eq!(code(&help), 0);
    assert!(help.stderr.is_empty());
    let help_text = text(&help.stdout);
    assert!(help_text.contains("Usage:"));
    for command in ["tui", "login", "list", "launch", "--client", "--steam-root", "--version"] {
        assert!(help_text.contains(command), "help missing {command}");
    }

    let version = tool().arg("--version").output().unwrap();
    assert_eq!(code(&version), 0);
    assert!(version.stderr.is_empty());
    assert_eq!(text(&version.stdout), "stome 0.1.0\n");
}

#[test]
fn list_handles_pipe_closure_without_error_or_panic() {
    // Small fixture piped through head.
    let fx = Fixture::new();
    let shell = format!(
        "{} list --steam-root {} | head -1",
        shell_quote(env!("CARGO_BIN_EXE_stome")),
        shell_quote(&fx.root.to_string_lossy())
    );
    let piped = Command::new("bash")
        .args(["-o", "pipefail", "-c", &shell])
        .output()
        .unwrap();
    assert_eq!(code(&piped), 0);
    assert!(piped.stderr.is_empty(), "stderr: {}", text(&piped.stderr));
    assert!(text(&piped.stdout).starts_with("root: "));

    // Large output with a deterministically closed stdout pipe.
    let temp = TempDir::new("large-list");
    let root = temp.path().join("Root");
    create_steam_root(&root, None);
    make_game_dir(&root, "Shared");
    let long_name = "A".repeat(220);
    for appid in 1..=500u32 {
        write_manifest(
            &root,
            appid,
            appid,
            &format!("Game {appid:04} {long_name}"),
            4,
            "Shared",
            0,
        );
    }
    let mut child = tool()
        .args(["list", "--json", "--steam-root"])
        .arg(&root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut first_line = String::new();
    reader.read_line(&mut first_line).unwrap();
    assert!(first_line.starts_with("{\"root\":"));
    drop(reader);
    let output = child.wait_with_output().unwrap();
    assert_eq!(code(&output), 0);
    assert!(output.stderr.is_empty(), "stderr: {}", text(&output.stderr));
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for_proc_client(pid: u32, exe: &Path, home: &Path) {
    let exe = fs::canonicalize(exe).unwrap();
    let mut expected_home = b"HOME=".to_vec();
    expected_home.extend_from_slice(home.as_os_str().as_bytes());
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let actual_exe = fs::read_link(format!("/proc/{pid}/exe")).ok();
        let environ = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        let home_matches = environ
            .split(|byte| *byte == 0)
            .any(|entry| entry == expected_home.as_slice());
        if actual_exe.as_deref() == Some(exe.as_path()) && home_matches {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for fixture client process"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn login_and_launch_follow_running_client_state() {
    let fx = Fixture::new();
    let home = fx.root.join("home");
    let home_bytes = home.as_os_str().as_bytes().to_vec();

    // login without a running client starts the stub with HOME and no arguments.
    clear_log(&fx.log);
    let login = tool()
        .args(["login", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&login), 0, "stderr: {}", text(&login.stderr));
    let login_out = text(&login.stdout);
    assert!(login_out.contains(&format!("root: {}", fx.root.display())));
    assert!(login_out.contains(&format!("home: {}", home.display())));
    wait_for_log(&fx.log, &[home_bytes.clone()]);

    // login --account passes -login <name>.
    clear_log(&fx.log);
    let account_login = tool()
        .args(["login", "--account", "tester", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&account_login), 0, "stderr: {}", text(&account_login.stderr));
    wait_for_log(
        &fx.log,
        &[
            home_bytes.clone(),
            b"-login".to_vec(),
            b"tester".to_vec(),
        ],
    );

    // Password options are unknown, and invalid account names are usage errors.
    clear_log(&fx.log);
    let password = tool()
        .args(["login", "--password", "secret", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&password), 2);
    assert!(text(&password.stderr).contains("Usage:"));
    assert!(log_bytes(&fx.log).is_empty());

    let bad_account = tool()
        .args(["login", "--account", "-bad", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&bad_account), 2);
    assert!(text(&bad_account.stderr).contains("Usage:"));
    assert!(log_bytes(&fx.log).is_empty());

    // launch without a matching running client does not spawn anything.
    clear_log(&fx.log);
    let no_client_launch = tool()
        .args(["launch", "20", "--client", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&no_client_launch), 1);
    assert!(text(&no_client_launch.stderr).contains("stome login"));
    assert!(log_bytes(&fx.log).is_empty());

    let not_installed = tool()
        .args(["launch", "999", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&not_installed), 1);
    assert!(log_bytes(&fx.log).is_empty());

    // A fixture process named steam under <root>/steamrt64 is recognized as the client.
    let runtime = fx.root.join("steamrt64");
    fs::create_dir_all(&runtime).unwrap();
    let fake_client_path = runtime.join("steam");
    fs::copy("/bin/sleep", &fake_client_path).unwrap();
    fs::set_permissions(&fake_client_path, fs::Permissions::from_mode(0o755)).unwrap();
    let child = Command::new(&fake_client_path)
        .arg("30")
        .env_clear()
        .env("HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut guard = ChildGuard(child);
    wait_for_proc_client(pid, &fake_client_path, &home);

    // login sees the same (root, home) and does not spawn again.
    clear_log(&fx.log);
    let already_running = tool()
        .args(["login", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&already_running), 0);
    let already_out = text(&already_running.stdout);
    assert!(already_out.contains("Steam is already running."), "{already_out}");
    assert!(already_out.contains(&format!("home: {}", home.display())));
    assert!(already_out.contains("user: Test User"), "{already_out}");
    thread::sleep(Duration::from_millis(50));
    assert!(log_bytes(&fx.log).is_empty());

    // launch forwards -applaunch <appid> to the stub and leaves the client alive.
    clear_log(&fx.log);
    let launch = tool()
        .args(["launch", "20", "--client", "--steam-root"])
        .arg(&fx.root)
        .output()
        .unwrap();
    assert_eq!(code(&launch), 0, "stderr: {}", text(&launch.stderr));
    assert!(launch.stdout.is_empty());
    wait_for_log(
        &fx.log,
        &[
            home_bytes.clone(),
            b"-applaunch".to_vec(),
            b"20".to_vec(),
        ],
    );
    assert!(
        guard.0.try_wait().unwrap().is_none(),
        "fake Steam client should still be running"
    );

    drop(guard);
}

#[test]
fn unreadable_root_steamapps_is_a_runtime_error() {
    let temp = TempDir::new("unreadable-steamapps");
    let root = temp.path().join("Root");
    fs::create_dir_all(root.join("steamapps")).unwrap();
    fs::write(root.join("steam.sh"), "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(root.join("steam.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(root.join("steamapps"), fs::Permissions::from_mode(0o000)).unwrap();

    let output = tool()
        .args(["list", "--steam-root"])
        .arg(&root)
        .output()
        .unwrap();
    fs::set_permissions(root.join("steamapps"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(code(&output), 1);
    assert!(text(&output.stderr).starts_with("stome:"));
}

#[test]
fn direct_launch_native_runs_game_entry_without_client() {
    let temp = TempDir::new("direct-native");
    let root = temp.path().join("Root");
    let steam_log = temp.path().join("steam.log");
    create_steam_root(&root, Some(&steam_log));
    let root = fs::canonicalize(root).unwrap();
    write_manifest(&root, 60, 60, "NativeGame", 4, "NativeGame", 1024);
    make_game_dir(&root, "NativeGame");
    let game_dir = root.join("steamapps/common/NativeGame");
    let game_log = temp.path().join("native.log");
    let script = format!(
        "#!/bin/sh\n{{\n  printf 'CWD=%s\\0' \"$(pwd -P)\"\n  printf 'ARGC=%s\\0' \"$#\"\n  for a in \"$@\"; do printf 'ARG=%s\\0' \"$a\"; done\n}} > '{}'\n",
        shell_quote(&game_log.to_string_lossy())
    );
    write_script(&game_dir.join("start.sh"), &script);

    let output = tool()
        .args(["launch", "60", "--steam-root"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(code(&output), 0, "stderr: {}", text(&output.stderr));
    assert!(output.stdout.is_empty());

    wait_for_log(
        &game_log,
        &[
            format!("CWD={}", game_dir.display()).into_bytes(),
            b"ARGC=0".to_vec(),
        ],
    );
    thread::sleep(Duration::from_millis(50));
    assert!(
        log_bytes(&steam_log).is_empty(),
        "steam.sh should not be invoked for direct launch"
    );
}

#[test]
fn direct_launch_windows_uses_runtime_and_proton() {
    let temp = TempDir::new("direct-windows");
    let root = temp.path().join("Root");
    let steam_log = temp.path().join("steam.log");
    create_steam_root(&root, Some(&steam_log));
    let root = fs::canonicalize(root).unwrap();
    write_manifest(&root, 61, 61, "WinGame", 4, "WinGame", 1024);
    make_game_dir(&root, "WinGame");
    let exe = root.join("steamapps/common/WinGame/Game.exe");
    fs::write(&exe, b"MZ").unwrap();
    let runtime = root.join("steamapps/common/SteamLinuxRuntime_4/_v2-entry-point");
    let proton = root.join("steamapps/common/Proton - Experimental/proton");
    let argv_log = temp.path().join("runtime-argv.log");
    let env_log = temp.path().join("runtime-env.log");
    let runtime_script = format!(
        "#!/bin/sh\n{{\n  for a in \"$@\"; do printf '%s\\0' \"$a\"; done\n}} > '{}'\n{{\n  printf 'STEAM_COMPAT_CLIENT_INSTALL_PATH=%s\\0' \"${{STEAM_COMPAT_CLIENT_INSTALL_PATH-}}\"\n  printf 'STEAM_COMPAT_DATA_PATH=%s\\0' \"${{STEAM_COMPAT_DATA_PATH-}}\"\n  printf 'STEAM_COMPAT_APP_ID=%s\\0' \"${{STEAM_COMPAT_APP_ID-}}\"\n  printf 'SteamAppId=%s\\0' \"${{SteamAppId-}}\"\n  printf 'SteamGameId=%s\\0' \"${{SteamGameId-}}\"\n  printf 'STEAM_COMPAT_MOUNTS=%s\\0' \"${{STEAM_COMPAT_MOUNTS-}}\"\n}} > '{}'\n",
        shell_quote(&argv_log.to_string_lossy()),
        shell_quote(&env_log.to_string_lossy())
    );
    write_script(&runtime, &runtime_script);
    write_script(&proton, "#!/bin/sh\nexit 0\n");

    let output = tool()
        .args(["launch", "61", "--steam-root"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(code(&output), 0, "stderr: {}", text(&output.stderr));
    assert!(output.stdout.is_empty());

    wait_for_log(
        &argv_log,
        &[
            b"--verb=waitforexitandrun".to_vec(),
            b"--".to_vec(),
            proton.as_os_str().as_bytes().to_vec(),
            b"waitforexitandrun".to_vec(),
            exe.as_os_str().as_bytes().to_vec(),
        ],
    );
    let prefix = root.join("steamapps/compatdata/61");
    let fields = wait_for_log_fields(
        &env_log,
        &[
            format!("STEAM_COMPAT_CLIENT_INSTALL_PATH={}", root.display()).into_bytes(),
            format!("STEAM_COMPAT_DATA_PATH={}", prefix.display()).into_bytes(),
            b"STEAM_COMPAT_APP_ID=61".to_vec(),
            b"SteamAppId=61".to_vec(),
            b"SteamGameId=61".to_vec(),
        ],
    );
    let mounts = fields
        .iter()
        .find(|field| field.starts_with(b"STEAM_COMPAT_MOUNTS="))
        .expect("missing STEAM_COMPAT_MOUNTS");
    let mount_list = &mounts[b"STEAM_COMPAT_MOUNTS=".len()..];
    assert!(
        mount_list
            .split(|byte| *byte == b':')
            .any(|part| part == root.as_os_str().as_bytes()),
        "mounts should include root: {}",
        text(mounts)
    );
    assert!(prefix.is_dir(), "compatdata base directory should be created");
    thread::sleep(Duration::from_millis(50));
    assert!(
        log_bytes(&steam_log).is_empty(),
        "steam.sh should not be invoked for direct launch"
    );
}

#[test]
fn direct_launch_failures_and_client_placement() {
    let temp = TempDir::new("direct-failures");
    let root = temp.path().join("Root");
    let steam_log = temp.path().join("steam.log");
    create_steam_root(&root, Some(&steam_log));
    let root = fs::canonicalize(root).unwrap();

    // Missing game directory executables.
    write_manifest(&root, 63, 63, "EmptyGame", 4, "EmptyGame", 1024);
    make_game_dir(&root, "EmptyGame");
    let missing_exec = tool()
        .args(["launch", "63", "--steam-root"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(code(&missing_exec), 1);
    assert!(text(&missing_exec.stderr).starts_with("stome:"));
    assert!(text(&missing_exec.stderr).contains("no clientless launch target"));
    assert!(log_bytes(&steam_log).is_empty());

    // Windows game without runtime.
    write_manifest(&root, 62, 62, "WinNoRuntime", 4, "WinNoRuntime", 1024);
    make_game_dir(&root, "WinNoRuntime");
    fs::write(root.join("steamapps/common/WinNoRuntime/Game.exe"), b"MZ").unwrap();
    let no_runtime = tool()
        .args(["launch", "62", "--steam-root"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(code(&no_runtime), 1);
    assert!(text(&no_runtime.stderr).starts_with("stome:"));
    assert!(text(&no_runtime.stderr).contains("Steam Linux Runtime 4.0"));
    assert!(log_bytes(&steam_log).is_empty());

    // Windows game with runtime but without Proton.
    write_manifest(&root, 64, 64, "WinNoProton", 4, "WinNoProton", 1024);
    make_game_dir(&root, "WinNoProton");
    fs::write(root.join("steamapps/common/WinNoProton/Game.exe"), b"MZ").unwrap();
    write_script(
        &root.join("steamapps/common/SteamLinuxRuntime_4/_v2-entry-point"),
        "#!/bin/sh\nexit 0\n",
    );
    let no_proton = tool()
        .args(["launch", "64", "--steam-root"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(code(&no_proton), 1);
    assert!(text(&no_proton.stderr).starts_with("stome:"));
    assert!(text(&no_proton.stderr).contains("no installed Proton tool"));
    assert!(log_bytes(&steam_log).is_empty());

    for args in [
        vec!["--client", "launch", "63", "--steam-root"],
        vec!["tui", "--client", "--steam-root"],
        vec!["list", "--client", "--steam-root"],
        vec!["login", "--client", "--steam-root"],
    ] {
        let output = tool()
            .args(&args)
            .arg(&root)
            .output()
            .unwrap();
        assert_eq!(code(&output), 2, "args: {args:?}");
        assert!(text(&output.stderr).contains("Usage:"), "args: {args:?}");
        assert!(output.stdout.is_empty());
    }
    assert!(log_bytes(&steam_log).is_empty());
}
