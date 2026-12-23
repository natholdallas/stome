use std::borrow::Cow;
use std::fmt;

const MAX_NESTING: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppManifest {
    pub appid: u32,
    pub name: String,
    pub state_flags: u32,
    pub install_dir: String,
    pub size_on_disk: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginUser {
    pub account_name: String,
    pub persona_name: String,
    pub most_recent: bool,
    pub timestamp: u64,
}

impl Default for LoginUser {
    fn default() -> Self {
        Self {
            account_name: String::new(),
            persona_name: String::new(),
            most_recent: false,
            timestamp: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VdfError {
    UnterminatedString,
    UnexpectedOpenBrace,
    UnexpectedCloseBrace,
    MissingValue,
    UnterminatedBlock,
    NestingTooDeep,
    MissingField(&'static str),
    InvalidField(&'static str),
}

impl fmt::Display for VdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnterminatedString => f.write_str("unterminated quoted string"),
            Self::UnexpectedOpenBrace => f.write_str("unexpected '{' where a key was expected"),
            Self::UnexpectedCloseBrace => f.write_str("unexpected '}'"),
            Self::MissingValue => f.write_str("missing value"),
            Self::UnterminatedBlock => f.write_str("unterminated block"),
            Self::NestingTooDeep => f.write_str("VDF nesting is too deep"),
            Self::MissingField(name) => write!(f, "missing required manifest field: {name}"),
            Self::InvalidField(name) => write!(f, "invalid manifest field: {name}"),
        }
    }
}

impl std::error::Error for VdfError {}

enum Token<'a> {
    Value(Cow<'a, [u8]>),
    OpenBrace,
    CloseBrace,
}

struct Lexer<'a> {
    input: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn new(input: &'a [u8]) -> Self {
        let pos = if input.starts_with(&[0xEF, 0xBB, 0xBF]) {
            3
        } else {
            0
        };
        Self { input, pos }
    }

    fn next_token(&mut self) -> Result<Option<Token<'a>>, VdfError> {
        loop {
            while self.pos < self.input.len() && self.input[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if self.pos >= self.input.len() {
                return Ok(None);
            }
            match self.input[self.pos] {
                b'{' => {
                    self.pos += 1;
                    return Ok(Some(Token::OpenBrace));
                }
                b'}' => {
                    self.pos += 1;
                    return Ok(Some(Token::CloseBrace));
                }
                b'"' => return self.quoted(),
                b'/' if self.input.get(self.pos + 1) == Some(&b'/') => {
                    while self.pos < self.input.len() && self.input[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                    continue;
                }
                _ => return self.unquoted(),
            }
        }
    }

    fn unquoted(&mut self) -> Result<Option<Token<'a>>, VdfError> {
        let start = self.pos;
        while self.pos < self.input.len() {
            let b = self.input[self.pos];
            if b.is_ascii_whitespace() || b == b'{' || b == b'}' {
                break;
            }
            if b == b'/' && self.input.get(self.pos + 1) == Some(&b'/') {
                break;
            }
            self.pos += 1;
        }
        if start == self.pos {
            return Err(VdfError::MissingValue);
        }
        Ok(Some(Token::Value(Cow::Borrowed(
            &self.input[start..self.pos],
        ))))
    }

    fn quoted(&mut self) -> Result<Option<Token<'a>>, VdfError> {
        self.pos += 1;
        let mut decoded: Option<Vec<u8>> = None;
        let mut segment_start = self.pos;
        loop {
            if self.pos >= self.input.len() {
                return Err(VdfError::UnterminatedString);
            }
            match self.input[self.pos] {
                b'"' => {
                    let value = match decoded {
                        Some(mut bytes) => {
                            bytes.extend_from_slice(&self.input[segment_start..self.pos]);
                            Cow::Owned(bytes)
                        }
                        None => Cow::Borrowed(&self.input[segment_start..self.pos]),
                    };
                    self.pos += 1;
                    return Ok(Some(Token::Value(value)));
                }
                b'\\' => {
                    let mut bytes = match decoded.take() {
                        Some(mut bytes) => {
                            bytes.extend_from_slice(&self.input[segment_start..self.pos]);
                            bytes
                        }
                        None => {
                            let mut bytes = Vec::with_capacity(self.pos - segment_start + 4);
                            bytes.extend_from_slice(&self.input[segment_start..self.pos]);
                            bytes
                        }
                    };
                    self.pos += 1;
                    if self.pos >= self.input.len() {
                        return Err(VdfError::UnterminatedString);
                    }
                    let escaped = self.input[self.pos];
                    self.pos += 1;
                    match escaped {
                        b'\\' => bytes.push(b'\\'),
                        b'"' => bytes.push(b'"'),
                        b'n' => bytes.push(b'\n'),
                        b't' => bytes.push(b'\t'),
                        other => {
                            bytes.push(b'\\');
                            bytes.push(other);
                        }
                    }
                    decoded = Some(bytes);
                    segment_start = self.pos;
                }
                _ => self.pos += 1,
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Frame {
    Root,
    Ignore,
    AppState,
    LibraryFolders,
    LibraryEntry { index: u64 },
    LoginUsers,
    LoginUser { index: usize },
}

#[derive(Default)]
struct ManifestBuilder {
    appid: Option<u32>,
    name: Option<String>,
    state_flags: Option<u32>,
    install_dir: Option<String>,
    size_on_disk: u64,
}

#[derive(Default)]
struct Sink {
    manifest: ManifestBuilder,
    library: Vec<(u64, String)>,
    login_users: Vec<LoginUser>,
}

struct Parser<'a> {
    lexer: Lexer<'a>,
}

impl<'a> Parser<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self {
            lexer: Lexer::new(input),
        }
    }

    fn parse_document(&mut self, sink: &mut Sink) -> Result<(), VdfError> {
        self.parse_pairs(Frame::Root, 0, sink)
    }

    fn parse_pairs(
        &mut self,
        frame: Frame,
        depth: usize,
        sink: &mut Sink,
    ) -> Result<(), VdfError> {
        if depth > MAX_NESTING {
            return Err(VdfError::NestingTooDeep);
        }
        loop {
            match self.lexer.next_token()? {
                None => {
                    if matches!(frame, Frame::Root) {
                        return Ok(());
                    }
                    return Err(VdfError::UnterminatedBlock);
                }
                Some(Token::CloseBrace) => {
                    if matches!(frame, Frame::Root) {
                        return Err(VdfError::UnexpectedCloseBrace);
                    }
                    return Ok(());
                }
                Some(Token::OpenBrace) => return Err(VdfError::UnexpectedOpenBrace),
                Some(Token::Value(key)) => match self.lexer.next_token()? {
                    None => return Err(VdfError::MissingValue),
                    Some(Token::CloseBrace) => return Err(VdfError::MissingValue),
                    Some(Token::OpenBrace) => {
                        let child = child_frame(frame, &key, sink);
                        self.parse_pairs(child, depth + 1, sink)?;
                    }
                    Some(Token::Value(value)) => {
                        handle_scalar(frame, &key, &value, sink)?;
                    }
                },
            }
        }
    }
}

fn eq_ascii_ignore_case(a: &[u8], b: &[u8]) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn parse_numeric_key(key: &[u8]) -> Option<u64> {
    if key.is_empty() || !key.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(key).ok()?.parse::<u64>().ok()
}

fn parse_u32(value: &[u8]) -> Option<u32> {
    std::str::from_utf8(value).ok()?.parse::<u32>().ok()
}

fn parse_u64(value: &[u8]) -> Option<u64> {
    std::str::from_utf8(value).ok()?.parse::<u64>().ok()
}

fn display_string(value: &[u8]) -> String {
    String::from_utf8_lossy(value).into_owned()
}

fn child_frame(frame: Frame, key: &[u8], sink: &mut Sink) -> Frame {
    match frame {
        Frame::Root => {
            if eq_ascii_ignore_case(key, b"AppState") {
                Frame::AppState
            } else if eq_ascii_ignore_case(key, b"libraryfolders") {
                Frame::LibraryFolders
            } else if eq_ascii_ignore_case(key, b"users") {
                Frame::LoginUsers
            } else {
                Frame::Ignore
            }
        }
        Frame::LibraryFolders => match parse_numeric_key(key) {
            Some(index) => Frame::LibraryEntry { index },
            None => Frame::Ignore,
        },
        Frame::LoginUsers => {
            let index = sink.login_users.len();
            sink.login_users.push(LoginUser::default());
            Frame::LoginUser { index }
        }
        _ => Frame::Ignore,
    }
}

fn handle_scalar(
    frame: Frame,
    key: &[u8],
    value: &[u8],
    sink: &mut Sink,
) -> Result<(), VdfError> {
    match frame {
        Frame::AppState => {
            if eq_ascii_ignore_case(key, b"appid") {
                sink.manifest.appid =
                    Some(parse_u32(value).ok_or(VdfError::InvalidField("appid"))?);
            } else if eq_ascii_ignore_case(key, b"name") {
                sink.manifest.name = Some(display_string(value));
            } else if eq_ascii_ignore_case(key, b"StateFlags") {
                sink.manifest.state_flags =
                    Some(parse_u32(value).ok_or(VdfError::InvalidField("StateFlags"))?);
            } else if eq_ascii_ignore_case(key, b"installdir") {
                sink.manifest.install_dir = Some(display_string(value));
            } else if eq_ascii_ignore_case(key, b"SizeOnDisk") {
                sink.manifest.size_on_disk = parse_u64(value).unwrap_or(0);
            }
        }
        Frame::LibraryFolders => {
            if let Some(index) = parse_numeric_key(key) {
                sink.library.push((index, display_string(value)));
            }
        }
        Frame::LibraryEntry { index } => {
            if eq_ascii_ignore_case(key, b"path") {
                sink.library.push((index, display_string(value)));
            }
        }
        Frame::LoginUser { index } => {
            let user = &mut sink.login_users[index];
            if eq_ascii_ignore_case(key, b"AccountName") {
                user.account_name = display_string(value);
            } else if eq_ascii_ignore_case(key, b"PersonaName") {
                user.persona_name = display_string(value);
            } else if eq_ascii_ignore_case(key, b"MostRecent") {
                user.most_recent = value == b"1";
            } else if eq_ascii_ignore_case(key, b"timestamp") {
                user.timestamp = parse_u64(value).unwrap_or(0);
            }
        }
        Frame::Root | Frame::Ignore | Frame::LoginUsers => {}
    }
    Ok(())
}

pub fn parse_appmanifest(bytes: &[u8]) -> Result<AppManifest, VdfError> {
    let mut sink = Sink::default();
    Parser::new(bytes).parse_document(&mut sink)?;
    let builder = sink.manifest;
    Ok(AppManifest {
        appid: builder
            .appid
            .ok_or(VdfError::MissingField("appid"))?,
        name: builder.name.ok_or(VdfError::MissingField("name"))?,
        state_flags: builder
            .state_flags
            .ok_or(VdfError::MissingField("StateFlags"))?,
        install_dir: builder
            .install_dir
            .ok_or(VdfError::MissingField("installdir"))?,
        size_on_disk: builder.size_on_disk,
    })
}

pub fn parse_libraryfolders(bytes: &[u8]) -> Result<Vec<(u64, String)>, VdfError> {
    let mut sink = Sink::default();
    Parser::new(bytes).parse_document(&mut sink)?;
    Ok(sink.library)
}

pub fn parse_loginusers(bytes: &[u8]) -> Result<Vec<LoginUser>, VdfError> {
    let mut sink = Sink::default();
    Parser::new(bytes).parse_document(&mut sink)?;
    Ok(sink.login_users)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_extracts_direct_fields_and_decodes_escapes() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(
            br#"
            // comment at top
            "AppState"
            {
                "APPID" "4242"
                "name" "A \"quoted\" \\ \n\t \x"
                "stateflags" "6"
                "installdir" "Game Dir"
                "SizeOnDisk" "12345"
                "InstalledDepots"
                {
                    "appid" "999"
                    "name" "Wrong"
                    "StateFlags" "2"
                    "installdir" "Wrong"
                    "SizeOnDisk" "999"
                    "nested" { "name" "Wrong again" }
                }
                "InstallScripts" { "name" "Wrong" }
                "unknown" "value"
            }
            "#,
        );
        let manifest = parse_appmanifest(&bytes).unwrap();
        assert_eq!(manifest.appid, 4242);
        assert_eq!(
            manifest.name,
            "A \"quoted\" \\ \n\t \\x"
        );
        assert_eq!(manifest.state_flags, 6);
        assert_eq!(manifest.install_dir, "Game Dir");
        assert_eq!(manifest.size_on_disk, 12345);
    }

    #[test]
    fn manifest_supports_unquoted_values_and_missing_size() {
        let bytes = br#"
            "AppState" {
                appid 7
                name UnquotedName
                StateFlags 4
                installdir UnquotedDir
            }
        "#;
        let manifest = parse_appmanifest(bytes).unwrap();
        assert_eq!(manifest.appid, 7);
        assert_eq!(manifest.name, "UnquotedName");
        assert_eq!(manifest.state_flags, 4);
        assert_eq!(manifest.install_dir, "UnquotedDir");
        assert_eq!(manifest.size_on_disk, 0);
    }

    #[test]
    fn invalid_size_falls_back_to_zero() {
        let bytes = br#"
            "AppState" {
                "appid" "7"
                "name" "Game"
                "StateFlags" "4"
                "installdir" "Dir"
                "SizeOnDisk" "not-a-number"
            }
        "#;
        assert_eq!(parse_appmanifest(bytes).unwrap().size_on_disk, 0);
    }

    #[test]
    fn manifest_missing_required_field_is_error() {
        let base_fields = [
            ("appid", "10"),
            ("name", "Game"),
            ("StateFlags", "4"),
            ("installdir", "Dir"),
        ];
        for omit in 0..base_fields.len() {
            let mut body = String::from("\"AppState\" {\n");
            for (i, (key, value)) in base_fields.iter().enumerate() {
                if i != omit {
                    body.push_str(&format!("\"{key}\" \"{value}\"\n"));
                }
            }
            body.push_str("}\n");
            assert!(
                matches!(
                    parse_appmanifest(body.as_bytes()),
                    Err(VdfError::MissingField(_))
                ),
                "omitting {} should fail",
                base_fields[omit].0
            );
        }
    }

    #[test]
    fn manifest_invalid_numbers_are_errors() {
        let appid_bad = br#"
            "AppState" { "appid" "x" "name" "G" "StateFlags" "4" "installdir" "D" }
        "#;
        assert!(parse_appmanifest(appid_bad).is_err());

        let flags_bad = br#"
            "AppState" { "appid" "1" "name" "G" "StateFlags" "x" "installdir" "D" }
        "#;
        assert!(parse_appmanifest(flags_bad).is_err());
    }

    #[test]
    fn non_utf8_display_bytes_use_replacement_characters() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\"AppState\" { \"appid\" \"1\" \"name\" \"bad");
        bytes.push(0xFF);
        bytes.extend_from_slice(b"name\" \"StateFlags\" \"4\" \"installdir\" \"Dir\" }");
        let manifest = parse_appmanifest(&bytes).unwrap();
        assert_eq!(manifest.name, "bad\u{FFFD}name");
    }

    #[test]
    fn corrupt_documents_are_errors() {
        let bad_documents: &[&[u8]] = &[
            b"\"AppState\" { \"appid\" \"1\" ",
            b"\"AppState\" { \"appid\" }",
            b"\"AppState\" { } }",
            b"{ \"appid\" \"1\" }",
            b"\"AppState\" { \"name\" \"unterminated }",
            b"\"AppState\" { \"appid\" \"1\" \"name\"",
            b"\"AppState\" { \"appid\" \"1\" } \"dangling\"",
        ];
        for document in bad_documents {
            assert!(
                parse_appmanifest(document).is_err(),
                "should reject {:?}",
                String::from_utf8_lossy(document)
            );
        }
        for document in [
            &b"\"libraryfolders\" {"[..],
            &b"\"users\" { \"1\" { \"AccountName\" \"a\" }"[..],
        ] {
            assert!(parse_libraryfolders(document).is_err());
            assert!(parse_loginusers(document).is_err());
        }
    }

    #[test]
    fn libraryfolders_supports_new_and_old_formats() {
        let new_format = br#"
            "libraryfolders"
            {
                "contentid" "ignored"
                "0"
                {
                    "path" "/first/library"
                    "label" ""
                    "apps" { "10" "123" "20" "456" }
                }
                "2"
                {
                    "path" "/second/library"
                    "apps" {}
                }
                "not-a-key" "/ignored"
            }
        "#;
        assert_eq!(
            parse_libraryfolders(new_format).unwrap(),
            vec![
                (0, "/first/library".to_string()),
                (2, "/second/library".to_string()),
            ]
        );

        let old_format = br#"
            "LibraryFolders"
            {
                "TimeNextStatsReport" "0"
                "ContentStatsID" "123"
                "1" "/old/one"
                "3" "/old/three"
                "bad" "/ignored"
            }
        "#;
        assert_eq!(
            parse_libraryfolders(old_format).unwrap(),
            vec![
                (1, "/old/one".to_string()),
                (3, "/old/three".to_string()),
            ]
        );
    }

    #[test]
    fn libraryfolders_entry_without_path_is_omitted() {
        let vdf = br#"
            "libraryfolders"
            {
                "1" { "apps" { "10" "0" } }
                "2" { "path" "/real/path" }
            }
        "#;
        assert_eq!(
            parse_libraryfolders(vdf).unwrap(),
            vec![(2, "/real/path".to_string())]
        );
    }

    #[test]
    fn loginusers_extracts_identity_fields_and_skips_credential_blocks() {
        let vdf = br#"
            "users"
            {
                "76561198000000001"
                {
                    "AccountName" "alice"
                    "PersonaName" "Alice"
                    "MostRecent" "1"
                    "timestamp" "100"
                    "ConnectCache" { "token" "secret" }
                }
                "76561198000000002"
                {
                    "AccountName" "bob"
                    "MostRecent" "0"
                    "timestamp" "500"
                }
            }
            "ConnectCache" { "secret" "ignored" }
        "#;
        let users = parse_loginusers(vdf).unwrap();
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].account_name, "alice");
        assert_eq!(users[0].persona_name, "Alice");
        assert!(users[0].most_recent);
        assert_eq!(users[0].timestamp, 100);
        assert_eq!(users[1].account_name, "bob");
        assert_eq!(users[1].persona_name, "");
        assert!(!users[1].most_recent);
        assert_eq!(users[1].timestamp, 500);
    }
}
