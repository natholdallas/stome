use crate::library::{format_size, scan_games, Game, ScanError};
use crate::steam::{
    Install, LoginOutcome, client_running, last_user, launch_request, login_request,
    scan_clients,
};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, size};
use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use unicode_width::UnicodeWidthChar;

const ENTER_SCREEN: &str = "\x1b[?1049h\x1b[?25l\x1b[2J";
const RESTORE_SCREEN: &str = "\x1b[0m\x1b[?25h\x1b[?1049l";
const DEFAULT_HINT: &str = "↑/↓ move  / filter  Enter launch  r reload  l login  q quit";

static PANIC_HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);

#[derive(Debug)]
pub enum TuiError {
    NotATty,
    Io(io::Error),
    Scan(ScanError),
}

impl fmt::Display for TuiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotATty => {
                f.write_str("TUI requires a terminal; use 'stome list' instead")
            }
            Self::Io(error) => write!(f, "terminal error: {error}"),
            Self::Scan(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for TuiError {}

impl From<io::Error> for TuiError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ScanError> for TuiError {
    fn from(error: ScanError) -> Self {
        Self::Scan(error)
    }
}

struct TerminalGuard {
    active: bool,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let result = {
            let mut stdout = io::stdout().lock();
            stdout
                .write_all(ENTER_SCREEN.as_bytes())
                .and_then(|_| stdout.flush())
        };
        if let Err(error) = result {
            let _ = disable_raw_mode();
            return Err(error);
        }
        Ok(Self { active: true })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            restore_terminal();
            self.active = false;
        }
    }
}

fn restore_terminal() {
    {
        let mut stdout = io::stdout().lock();
        let _ = stdout.write_all(RESTORE_SCREEN.as_bytes());
        let _ = stdout.flush();
    }
    let _ = disable_raw_mode();
}

fn install_panic_hook() {
    if PANIC_HOOK_INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}

struct App {
    install: Install,
    games: Vec<Game>,
    visible: Vec<usize>,
    query: String,
    editing: bool,
    selected_appid: Option<u32>,
    offset: usize,
    page_rows: usize,
    running: bool,
    last_user: Option<String>,
    message: Option<String>,
    frame_buf: Vec<u8>,
}

impl App {
    fn load(install: Install) -> Result<Self, TuiError> {
        let games = scan_games(&install.root)?;
        let clients = scan_clients();
        let running = client_running(&install, &clients);
        let last_user = last_user(&install.root);
        let mut app = Self {
            install,
            games,
            visible: Vec::new(),
            query: String::new(),
            editing: false,
            selected_appid: None,
            offset: 0,
            page_rows: 0,
            running,
            last_user,
            message: None,
            frame_buf: Vec::with_capacity(4096),
        };
        app.apply_filter();
        Ok(app)
    }

    fn event_loop(&mut self) -> Result<(), TuiError> {
        self.draw()?;
        loop {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if self.handle_key(key) {
                        return Ok(());
                    }
                    self.draw()?;
                }
                Event::Resize(_, _) => self.draw()?,
                _ => {}
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> bool {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if is_ctrl_c(key.code, control) {
            return true;
        }
        if !self.editing && key.code == KeyCode::Char('q') && !control && !alt {
            return true;
        }
        if self.editing {
            self.handle_filter_key(key, control, alt);
            false
        } else {
            self.handle_normal_key(key, control, alt)
        }
    }

    fn handle_filter_key(&mut self, key: KeyEvent, control: bool, alt: bool) {
        if control || alt {
            return;
        }
        match key.code {
            KeyCode::Char(c) if !c.is_control() => {
                for lower in c.to_lowercase() {
                    self.query.push(lower);
                }
                self.message = None;
                self.apply_filter();
            }
            KeyCode::Backspace => {
                if self.query.pop().is_some() {
                    self.message = None;
                    self.apply_filter();
                }
            }
            KeyCode::Enter => {
                self.editing = false;
            }
            KeyCode::Esc => {
                self.editing = false;
                if !self.query.is_empty() {
                    self.query.clear();
                    self.apply_filter();
                }
                self.message = None;
            }
            _ => {}
        }
    }

    fn handle_normal_key(&mut self, key: KeyEvent, control: bool, alt: bool) -> bool {
        if control || alt {
            return false;
        }
        match key.code {
            KeyCode::Char('q') => return true,
            KeyCode::Up | KeyCode::Char('k') => {
                self.message = None;
                self.move_selection(-1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.message = None;
                self.move_selection(1);
            }
            KeyCode::PageUp => {
                self.message = None;
                if self.page_rows > 0 {
                    self.move_selection(-(self.page_rows as isize));
                }
            }
            KeyCode::PageDown => {
                self.message = None;
                if self.page_rows > 0 {
                    self.move_selection(self.page_rows as isize);
                }
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.message = None;
                if !self.visible.is_empty() {
                    self.select_visible_index(0);
                }
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.message = None;
                if !self.visible.is_empty() {
                    self.select_visible_index(self.visible.len() - 1);
                }
            }
            KeyCode::Enter => self.launch_selected(),
            KeyCode::Char('/') => {
                self.editing = true;
                self.message = None;
            }
            KeyCode::Esc => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.apply_filter();
                    self.message = None;
                }
            }
            KeyCode::Char('r') => self.reload(),
            KeyCode::Char('l') => self.login_action(),
            _ => {}
        }
        false
    }

    fn apply_filter(&mut self) {
        let previous = self.selected_appid;
        self.visible.clear();
        for (index, game) in self.games.iter().enumerate() {
            if matches_query(game, &self.query) {
                self.visible.push(index);
            }
        }
        if let Some(previous_appid) = previous {
            if self
                .visible
                .iter()
                .any(|&index| self.games[index].appid == previous_appid)
            {
                self.selected_appid = Some(previous_appid);
            } else {
                self.selected_appid = self
                    .visible
                    .first()
                    .map(|&index| self.games[index].appid);
            }
        } else {
            self.selected_appid = self
                .visible
                .first()
                .map(|&index| self.games[index].appid);
        }
        self.clamp_scroll();
    }

    fn selected_visible_index(&self) -> Option<usize> {
        let selected = self.selected_appid?;
        self.visible
            .iter()
            .position(|&index| self.games[index].appid == selected)
    }

    fn move_selection(&mut self, delta: isize) {
        let count = self.visible.len();
        if count == 0 {
            self.selected_appid = None;
            return;
        }
        let current = self.selected_visible_index().unwrap_or(0);
        let target = (current as isize + delta).clamp(0, count as isize - 1) as usize;
        self.select_visible_index(target);
    }

    fn select_visible_index(&mut self, index: usize) {
        if let Some(&game_index) = self.visible.get(index) {
            self.selected_appid = Some(self.games[game_index].appid);
            self.clamp_scroll();
        }
    }

    fn clamp_scroll(&mut self) {
        let count = self.visible.len();
        if count == 0 || self.page_rows == 0 {
            self.offset = 0;
            return;
        }
        let max_offset = count.saturating_sub(self.page_rows);
        if self.offset > max_offset {
            self.offset = max_offset;
        }
        if let Some(selected) = self.selected_visible_index() {
            if selected < self.offset {
                self.offset = selected;
            } else if selected >= self.offset + self.page_rows {
                self.offset = selected + 1 - self.page_rows;
                if self.offset > max_offset {
                    self.offset = max_offset;
                }
            }
        }
    }

    fn selected_game(&self) -> Option<&Game> {
        let visible_index = self.selected_visible_index()?;
        let game_index = *self.visible.get(visible_index)?;
        self.games.get(game_index)
    }

    fn reload(&mut self) {
        let clients = scan_clients();
        self.running = client_running(&self.install, &clients);
        self.last_user = last_user(&self.install.root);
        match scan_games(&self.install.root) {
            Ok(games) => {
                self.games = games;
                self.apply_filter();
                self.message = None;
            }
            Err(error) => {
                self.message = Some(format!("Reload failed: {error}"));
            }
        }
    }

    fn login_action(&mut self) {
        let clients = scan_clients();
        self.running = client_running(&self.install, &clients);
        match login_request(&self.install, None, &clients) {
            Ok(LoginOutcome::AlreadyRunning) => {
                self.message = Some("Steam is already running.".to_string());
            }
            Ok(LoginOutcome::Started) => {
                self.message = Some("Steam start requested.".to_string());
            }
            Err(error) => {
                self.message = Some(format!("Login failed: {error}"));
            }
        }
    }

    fn launch_selected(&mut self) {
        let Some(game) = self.selected_game().cloned() else {
            self.message = Some("No game selected.".to_string());
            return;
        };
        let clients = scan_clients();
        self.running = client_running(&self.install, &clients);
        match launch_request(&self.install, game.appid, &clients) {
            Ok(()) => {
                self.running = true;
                self.message =
                    Some(format!("Launch requested: {} ({}).", game.name, game.appid));
            }
            Err(error) => {
                self.message = Some(format!("Launch failed: {error}"));
            }
        }
    }

    fn draw(&mut self) -> Result<(), TuiError> {
        let (columns, rows) = size()?;
        let width = columns as usize;
        let height = rows as usize;
        self.page_rows = if height >= 4 { height - 4 } else { 0 };
        self.clamp_scroll();

        self.frame_buf.clear();
        if width == 0 || height == 0 {
            return Ok(());
        }

        let header = self.header_line(width);
        let footer = self.footer_line(width);

        if height < 4 {
            append_row(&mut self.frame_buf, 0, &header, false);
            for row in 1..height.saturating_sub(1) {
                append_clear(&mut self.frame_buf, row);
            }
            if height > 1 {
                append_row(&mut self.frame_buf, height - 1, &footer, false);
            }
        } else {
            let filter = self.filter_line(width);
            let columns_line = render_columns_header(width);
            append_row(&mut self.frame_buf, 0, &header, false);
            append_row(&mut self.frame_buf, 1, &filter, false);
            append_row(&mut self.frame_buf, 2, &columns_line, false);

            let list_rows = height - 4;
            let mut list_index = 0;
            if self.games.is_empty() {
                let message = render_fit("No installed games", width);
                append_row(&mut self.frame_buf, 3, &message, false);
                list_index = 1;
            } else if self.visible.is_empty() {
                let message = render_fit("No matches", width);
                append_row(&mut self.frame_buf, 3, &message, false);
                list_index = 1;
            } else {
                while list_index < list_rows {
                    let visible_index = self.offset + list_index;
                    let Some(&game_index) = self.visible.get(visible_index) else {
                        break;
                    };
                    let game = &self.games[game_index];
                    let selected = self.selected_appid == Some(game.appid);
                    let line = render_game_line(game, width);
                    append_row(
                        &mut self.frame_buf,
                        3 + list_index,
                        &line,
                        selected,
                    );
                    list_index += 1;
                }
            }
            for row in list_index..list_rows {
                append_clear(&mut self.frame_buf, 3 + row);
            }
            append_row(&mut self.frame_buf, height - 1, &footer, false);
        }

        let mut stdout = io::stdout().lock();
        stdout.write_all(&self.frame_buf)?;
        stdout.flush()?;
        Ok(())
    }

    fn header_line(&self, width: usize) -> String {
        let mut line = String::from("stome  root=");
        line.push_str(&self.install.root.to_string_lossy());
        line.push_str("  steam=");
        line.push_str(if self.running { "running" } else { "stopped" });
        if let Some(user) = &self.last_user {
            line.push_str("  [last user=");
            line.push_str(user);
            line.push(']');
        }
        line.push_str(&format!(
            "  shown={}/{}",
            self.visible.len(),
            self.games.len()
        ));
        render_fit(&line, width)
    }

    fn filter_line(&self, width: usize) -> String {
        let mut line = String::from("filter: ");
        line.push_str(&self.query);
        if self.editing {
            line.push('_');
        }
        render_fit(&line, width)
    }

    fn footer_line(&self, width: usize) -> String {
        let text = self.message.as_deref().unwrap_or(DEFAULT_HINT);
        render_fit(text, width)
    }
}

fn matches_query(game: &Game, query: &str) -> bool {
    if game.search_name.contains(query) {
        return true;
    }
    if !query.bytes().all(|byte| byte.is_ascii()) {
        return false;
    }
    let mut folded = String::with_capacity(game.search_name.len());
    for c in game.search_name.chars() {
        if c == 'β' {
            folded.push('b');
        } else {
            folded.push(c);
        }
    }
    folded.contains(query)
}

fn is_ctrl_c(code: KeyCode, control: bool) -> bool {
    code == KeyCode::Char('\u{3}')
        || (control && matches!(code, KeyCode::Char('c' | 'C')))
}

fn clean_char(c: char) -> char {
    if c == '\u{7f}' || ('\u{0}'..='\u{1f}').contains(&c) {
        ' '
    } else {
        c
    }
}

fn truncate_display(text: &str, max_width: usize) -> (String, usize) {
    let mut output = String::new();
    if max_width == 0 {
        return (output, 0);
    }
    let mut used = 0;
    for c in text.chars() {
        let c = clean_char(c);
        let char_width = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + char_width > max_width {
            break;
        }
        output.push(c);
        used += char_width;
    }
    (output, used)
}

fn render_fit(text: &str, width: usize) -> String {
    let (mut output, used) = truncate_display(text, width);
    output.extend(std::iter::repeat_n(' ', width.saturating_sub(used)));
    output
}

fn render_right(text: &str, width: usize) -> String {
    let (text, used) = truncate_display(text, width);
    let mut output = String::new();
    output.extend(std::iter::repeat_n(' ', width.saturating_sub(used)));
    output.push_str(&text);
    output
}

fn render_columns_header(width: usize) -> String {
    if width >= 36 {
        let name_width = width - 24;
        let mut line = render_fit("NAME", name_width);
        line.push_str("  ");
        line.push_str(&render_right("ID", 10));
        line.push_str("  ");
        line.push_str(&render_right("SIZE", 10));
        line
    } else if width >= 16 {
        let name_width = width - 12;
        let mut line = render_fit("NAME", name_width);
        line.push_str("  ");
        line.push_str(&render_right("ID", 10));
        line
    } else {
        render_fit("NAME", width)
    }
}

fn render_game_line(game: &Game, width: usize) -> String {
    if width >= 36 {
        let name_width = width - 24;
        let mut line = render_fit(&game.name, name_width);
        line.push_str("  ");
        line.push_str(&render_right(&game.appid.to_string(), 10));
        line.push_str("  ");
        line.push_str(&render_right(&format_size(game.size_on_disk), 10));
        line
    } else if width >= 16 {
        let name_width = width - 12;
        let mut line = render_fit(&game.name, name_width);
        line.push_str("  ");
        line.push_str(&render_right(&game.appid.to_string(), 10));
        line
    } else {
        render_fit(&game.name, width)
    }
}

fn append_row(buffer: &mut Vec<u8>, row: usize, content: &str, selected: bool) {
    let _ = write!(buffer, "\x1b[{};1H", row + 1);
    if selected {
        buffer.extend_from_slice(b"\x1b[7m");
        buffer.extend_from_slice(content.as_bytes());
        buffer.extend_from_slice(b"\x1b[0m");
    } else {
        buffer.extend_from_slice(content.as_bytes());
    }
}

fn append_clear(buffer: &mut Vec<u8>, row: usize) {
    let _ = write!(buffer, "\x1b[{};1H\x1b[2K", row + 1);
}

pub fn run(install: Install) -> Result<(), TuiError> {
    let mut app = App::load(install)?;
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(TuiError::NotATty);
    }
    let guard = TerminalGuard::enter()?;
    install_panic_hook();
    let result = app.event_loop();
    drop(guard);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn game(appid: u32, name: &str) -> Game {
        Game {
            appid,
            name: name.to_string(),
            search_name: name.to_lowercase(),
            library: PathBuf::from("/library"),
            install_dir: name.to_string(),
            size_on_disk: 4096,
        }
    }

    fn test_app(games: Vec<Game>) -> App {
        let mut app = App {
            install: Install {
                root: PathBuf::from("/steam"),
                home: PathBuf::from("/steam/home"),
            },
            games,
            visible: Vec::new(),
            query: String::new(),
            editing: false,
            selected_appid: None,
            offset: 0,
            page_rows: 0,
            running: false,
            last_user: None,
            message: None,
            frame_buf: Vec::new(),
        };
        app.apply_filter();
        app
    }

    #[test]
    fn unicode_width_and_controls_are_safe_in_rows() {
        assert_eq!(render_fit("ab\ncd", 6), "ab cd ");
        assert_eq!(render_fit("日本語", 4), "日本");
        assert_eq!(render_right("ID", 4), "  ID");
        assert_eq!(render_game_line(&game(20, "βeta \"Quest\""), 36).chars().count(), 36);
    }

    #[test]
    fn filtering_preserves_selection_when_possible_else_selects_first() {
        let mut app = test_app(vec![
            game(10, "Alpha Quest"),
            game(20, "βeta Quest"),
            game(30, "Gamma"),
        ]);
        assert_eq!(app.selected_appid, Some(10));

        app.query = "b".to_string();
        app.apply_filter();
        assert_eq!(app.visible.len(), 1);
        assert_eq!(app.selected_appid, Some(20));

        app.query = "zeta".to_string();
        app.apply_filter();
        assert!(app.visible.is_empty());
        assert_eq!(app.selected_appid, None);

        app.query = "a".to_string();
        app.apply_filter();
        assert_eq!(app.selected_appid, Some(10));
        assert_eq!(app.selected_game().unwrap().appid, 10);
    }

    #[test]
    fn selector_moves_clamp_at_ends_and_scroll_stays_in_bounds() {
        let mut app = test_app(vec![
            game(1, "A"),
            game(2, "B"),
            game(3, "C"),
            game(4, "D"),
            game(5, "E"),
        ]);
        app.page_rows = 2;
        app.clamp_scroll();
        assert_eq!(app.selected_appid, Some(1));
        app.move_selection(-1);
        assert_eq!(app.selected_appid, Some(1));
        app.move_selection(1);
        app.move_selection(1);
        assert_eq!(app.selected_appid, Some(3));
        assert_eq!(app.offset, 1);
        app.select_visible_index(app.visible.len() - 1);
        assert_eq!(app.selected_appid, Some(5));
        assert_eq!(app.offset, 3);
        app.move_selection(1);
        assert_eq!(app.selected_appid, Some(5));
    }

    #[test]
    fn launch_selected_reports_failure_without_exiting() {
        let mut app = test_app(vec![game(60, "NativeGame")]);
        app.launch_selected();
        let message = app.message.as_deref().expect("launch message");
        assert!(message.starts_with("Launch failed:"), "{message}");
        assert_eq!(app.selected_appid, Some(60));
    }
}
