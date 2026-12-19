//! The Windows implementation of fake-ds.

use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use hd2sm_core::console::{Keyword, Token, parse_hosting_line};
use hd2sm_core::management::{self as wire, ARG_LISTEN, ARG_TOKEN_FILE};
use hd2sm_core::text::encode_cp1252;
use hd2sm_query::responder::Responder;

use crate::rpc;
use hd2sm_query::{QueryPlayer, ServerStatus};
use hd2sm_win::PlayerLayout;
use serde_json::json;
use tokio::sync::watch;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG,
    PostQuitMessage, RegisterClassW, WM_CHAR, WM_KEYDOWN, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

const SLOTS: usize = 32;
const STRIDE: usize = 196;
const ID_OFFSET: usize = 0;
const IP_OFFSET: usize = 4;
/// Non-zero once the player is in the game, 0 while loading, like the real server's +0x3C.
const IN_GAME_OFFSET: usize = 0x3C;
const NAME_OFFSET: usize = 8;
const NAME_LEN: usize = 52;
const WINDOW_TITLE: &str = "HD2DS Fake Console";
const LOG_FILE: &str = "fake-ds.log";

/// Storage for the player records, laid out like the real server's.
static TABLE: Mutex<[u8; SLOTS * STRIDE]> = Mutex::new([0; SLOTS * STRIDE]);
/// The first-record and past-the-last-record pointers, like the real server's `std::vector`: both 0 until
/// it hosts (the real one then reserves all 32 records), then covering every record ever used (a freed
/// record stays, with id 0).
static TABLE_POINTERS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static FAKE: Mutex<Option<Fake>> = Mutex::new(None);

thread_local! {
    static LINE: RefCell<String> = const { RefCell::new(String::new()) };
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn layout() -> PlayerLayout {
    // SAFETY: a null name asks for this exe's own module handle, which stays valid for the process.
    let base = unsafe { GetModuleHandleW(null()) } as u64;
    let rva = |pointer: &AtomicU64| pointer as *const AtomicU64 as u64 - base;
    PlayerLayout {
        pointer_rva: rva(&TABLE_POINTERS[0]),
        end_pointer_rva: Some(rva(&TABLE_POINTERS[1])),
        pointer_size: 8,
        slots: SLOTS as u8,
        stride: STRIDE as u32,
        id_offset: Some(ID_OFFSET as u32),
        in_game_offset: Some(IN_GAME_OFFSET as u32),
        ip_offset: IP_OFFSET as u32,
        name_offset: NAME_OFFSET as u32,
        name_len: NAME_LEN as u32,
    }
}

pub(crate) enum After {
    Continue,
    Quit,
    Crash,
    Hang,
}

struct Fake {
    log: File,
    session: String,
    style: String,
    port: Option<u16>,
    maps: Vec<String>,
    map_index: usize,
    max_clients: u16,
    /// Every record ever used, in order: a slot is its index, `None` a freed record.
    players: Vec<Option<Player>>,
    next_id: u32,
    status: Option<watch::Sender<Option<ServerStatus>>>,
}

struct Player {
    id: u32,
    name: String,
    ip: Ipv4Addr,
    /// `false` while loading the map.
    in_game: bool,
}

impl Fake {
    fn log(&mut self, text: &str) {
        let _ = writeln!(self.log, "{text}");
        let _ = self.log.flush();
    }

    fn fake_command(&mut self, command: &str) -> After {
        let words: Vec<&str> = command.split_whitespace().collect();
        match words.as_slice() {
            [verb @ ("join" | "connect"), name, ip] => match ip.parse() {
                Ok(ip) => {
                    // Like the server: reuse the first freed record, else add one, up to 32.
                    // `join` puts the player straight into the game; `connect` leaves them loading.
                    let player = Player {
                        id: self.next_id,
                        name: (*name).to_owned(),
                        ip,
                        in_game: *verb == "join",
                    };
                    self.next_id += 1;
                    if let Some(free) = self.players.iter().position(Option::is_none) {
                        self.players[free] = Some(player);
                    } else if self.players.len() < SLOTS {
                        self.players.push(Some(player));
                    } else {
                        self.log("ERROR: server full");
                    }
                }
                Err(_) => self.log(&format!("ERROR: bad IP {ip}")),
            },
            ["leave", name] => self.remove_named(name),
            ["spawn", name] => {
                for player in self.players.iter_mut().flatten() {
                    if player.name == *name {
                        player.in_game = true;
                    }
                }
            }
            ["chat", name, text @ ..] if !text.is_empty() => {
                let chat = json!({ "name": name, "text": text.join(" "), "team_only": false });
                rpc::broadcast(wire::event::CHAT, chat);
            }
            ["round_end"] => {
                let teams = json!({ "teams": [
                    { "name": "Axis", "score": 2 },
                    { "name": "Allies", "score": 1 },
                ] });
                rpc::broadcast(wire::event::ROUND_ENDED, teams);
            }
            ["crash"] => return After::Crash,
            ["hang"] => return After::Hang,
            _ => self.log(&format!("ERROR: unknown fake command {command}")),
        }
        After::Continue
    }

    fn console_line(&mut self, line: &str) -> After {
        let commands = match parse_hosting_line(line) {
            Ok(commands) => commands,
            Err(error) => {
                self.log(&format!("ERROR: {error}"));
                return After::Continue;
            }
        };
        for command in commands {
            let arg = command.args.first();
            match command.keyword {
                Keyword::SESSION_NAME => {
                    if let Some(Token::Word(name)) = arg {
                        self.session = name.clone();
                    }
                }
                Keyword::STYLE => {
                    if let Some(Token::Keyword(style)) = arg {
                        self.style = style.name().to_owned();
                    }
                }
                Keyword::PORT => {
                    if let Some(&Token::Number(port)) = arg {
                        self.port = u16::try_from(port).ok();
                    }
                }
                Keyword::MAP_NAME => {
                    if let Some(Token::Word(map)) = arg {
                        self.maps.push(map.clone());
                    }
                }
                Keyword::MAX_CLIENTS => {
                    if let Some(&Token::Number(max)) = arg {
                        self.max_clients = u16::try_from(max).unwrap_or(0);
                    }
                }
                Keyword::SERVER => self.host(),
                Keyword::NEXT_MAP => match arg {
                    Some(Token::Word(map)) => {
                        if let Some(index) = self.maps.iter().position(|m| m == map) {
                            self.map_index = index;
                        }
                    }
                    _ if !self.maps.is_empty() => {
                        self.map_index = (self.map_index + 1) % self.maps.len();
                    }
                    _ => {}
                },
                Keyword::KICK_PLAYER => {
                    match arg {
                        Some(&Token::Number(slot)) => {
                            match usize::try_from(slot)
                            .ok()
                            .and_then(|slot| self.players.get_mut(slot))
                        {
                            // Like the real server: a kick while the player loads does nothing (and
                            // their client hung in the live check).
                            Some(Some(player)) if !player.in_game => {
                                let name = player.name.clone();
                                self.log(&format!("IGNORED: kickplayer {slot}: {name} is still loading"));
                            }
                            Some(entry) => *entry = None,
                            // The real server does not check: it reads past its records.
                            None => self.log(&format!(
                                "ERROR: kickplayer {slot} is past the last record; the real server \
                                 would read out of bounds"
                            )),
                        }
                        }
                        Some(Token::Word(name)) => self.remove_named(name),
                        _ => {}
                    }
                }
                Keyword::ASAY => {
                    let text = command.text.unwrap_or_default();
                    self.log(&format!("ADMIN:{text}"));
                }
                Keyword::QUIT => return After::Quit,
                _ => {}
            }
        }
        After::Continue
    }

    /// The server's kick by name: the first record whose name matches exactly (case-sensitive). Ignored
    /// while that player is still loading, as a kick by slot is.
    fn remove_named(&mut self, name: &str) {
        if let Some(slot) = self
            .players
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|p| p.name == name))
        {
            if slot.as_ref().is_some_and(|p| p.in_game) {
                *slot = None;
            } else {
                self.log(&format!("IGNORED: kick of {name}: still loading"));
            }
        }
    }

    /// Starts answering status queries on port + 3.
    fn host(&mut self) {
        if self.status.is_some() {
            return;
        }
        let Some(query_port) = self.port.unwrap_or(11001).checked_add(3) else {
            return;
        };
        let (sender, receiver) = watch::channel(None);
        self.status = Some(sender);
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            runtime.block_on(async move {
                let address = SocketAddr::from((Ipv4Addr::LOCALHOST, query_port));
                match Responder::bind(address).await {
                    Ok(responder) => {
                        let _ = responder.run(receiver).await;
                    }
                    Err(error) => eprintln!("fake-ds: cannot bind {address}: {error}"),
                }
            });
        });
        self.log(&format!("HOSTING on query port {query_port}"));
    }

    fn server_status(&self) -> ServerStatus {
        let players: Vec<QueryPlayer> = self
            .players
            .iter()
            .flatten()
            .map(|player| QueryPlayer {
                name: player.name.clone(),
                score: 0,
                deaths: 0,
                ping: 10,
                team: 0,
            })
            .collect();
        ServerStatus {
            hostname: self.session.clone(),
            version: "fake-ds".into(),
            map: self.maps.get(self.map_index).cloned().unwrap_or_default(),
            game_type: self.style.clone(),
            game_mode: "0".into(),
            num_players: u16::try_from(players.len()).unwrap_or(u16::MAX),
            max_players: self.max_clients,
            dedicated: true,
            players,
            ..ServerStatus::default()
        }
    }

    /// The players as the management protocol gives them.
    fn wire_players(&self) -> Vec<wire::Player> {
        self.players
            .iter()
            .enumerate()
            .filter_map(|(slot, entry)| {
                let player = entry.as_ref()?;
                Some(wire::Player {
                    name: player.name.clone(),
                    slot: u8::try_from(slot).ok(),
                    address: Some(player.ip.into()),
                    in_game: player.in_game,
                    team: Some(0),
                    score: 0,
                    deaths: 0,
                    ping: 10,
                })
            })
            .collect()
    }

    fn wire_status(&self) -> wire::Status {
        let status = self.server_status();
        wire::Status {
            hosting: self.status.is_some(),
            hostname: status.hostname,
            version: status.version,
            map: status.map,
            game_type: status.game_type,
            game_mode: status.game_mode,
            num_players: status.num_players,
            max_players: status.max_players,
            dedicated: true,
            players: self.wire_players(),
            ..wire::Status::default()
        }
    }

    fn map(&self) -> String {
        self.maps.get(self.map_index).cloned().unwrap_or_default()
    }

    fn publish(&self) {
        if let Some(sender) = &self.status {
            sender.send_replace(Some(self.server_status()));
        }
    }

    fn write_table(&self) {
        let mut table = lock(&TABLE);
        table.fill(0);
        for (slot, entry) in self.players.iter().enumerate() {
            let Some(player) = entry else { continue };
            let base = slot * STRIDE;
            table[base + ID_OFFSET..base + ID_OFFSET + 4].copy_from_slice(&player.id.to_le_bytes());
            table[base + IP_OFFSET..base + IP_OFFSET + 4].copy_from_slice(&player.ip.octets());
            if player.in_game {
                table[base + IN_GAME_OFFSET..base + IN_GAME_OFFSET + 4]
                    .copy_from_slice(&0x0100_0000u32.to_le_bytes());
            }
            let mut bytes = encode_cp1252(&player.name);
            bytes.truncate(NAME_LEN - 1);
            table[base + NAME_OFFSET..base + NAME_OFFSET + bytes.len()].copy_from_slice(&bytes);
        }
        let (begin, end) = if self.status.is_none() {
            (0, 0)
        } else {
            let begin = table.as_ptr() as u64;
            (begin, begin + (self.players.len() * STRIDE) as u64)
        };
        TABLE_POINTERS[0].store(begin, Ordering::SeqCst);
        TABLE_POINTERS[1].store(end, Ordering::SeqCst);
    }
}

/// Handles one complete line, from the start script, the window or a management request, and tells
/// management connections what it changed.
pub(crate) fn handle(line: &str) -> After {
    let mut guard = lock(&FAKE);
    let Some(fake) = guard.as_mut() else {
        return After::Continue;
    };
    fake.log(&format!("LINE: {line}"));
    let (players_before, map_before) = (fake.wire_players(), fake.map());
    let after = match line.strip_prefix("fake_") {
        Some(command) => fake.fake_command(command),
        None => fake.console_line(line),
    };
    fake.write_table();
    fake.publish();
    let (players, map) = (fake.wire_players(), fake.map());
    drop(guard);

    for player in &players {
        let before = players_before
            .iter()
            .find(|p| p.slot == player.slot && p.name == player.name);
        if before.is_none() {
            rpc::broadcast(wire::event::PLAYER_JOINED, json!({ "player": player }));
        }
        if player.in_game && !before.is_some_and(|p| p.in_game) {
            rpc::broadcast(wire::event::PLAYER_IN_GAME, json!({ "player": player }));
        }
    }
    for player in &players_before {
        if !players
            .iter()
            .any(|p| p.slot == player.slot && p.name == player.name)
        {
            let gone = json!({ "name": player.name, "slot": player.slot });
            rpc::broadcast(wire::event::PLAYER_LEFT, gone);
        }
    }
    if map != map_before {
        let changed = json!({ "from": map_before, "to": map });
        rpc::broadcast(wire::event::MAP_CHANGED, changed);
    }
    after
}

pub(crate) fn log(text: &str) {
    if let Some(fake) = lock(&FAKE).as_mut() {
        fake.log(text);
    }
}

pub(crate) fn status() -> wire::Status {
    lock(&FAKE)
        .as_ref()
        .map(Fake::wire_status)
        .unwrap_or_default()
}

pub(crate) fn players() -> Vec<wire::Player> {
    lock(&FAKE)
        .as_ref()
        .map(Fake::wire_players)
        .unwrap_or_default()
}

pub(crate) fn game_port() -> Option<u16> {
    lock(&FAKE).as_ref().and_then(|fake| fake.port)
}

/// Starts the management listener when the command line asks for one (`-rpc`, `-rpctokenfile`).
fn start_management(args: &[String]) {
    let after = |switch: &str| {
        args.iter()
            .position(|a| a.eq_ignore_ascii_case(switch))
            .and_then(|i| args.get(i + 1))
    };
    let Some(address) = after(ARG_LISTEN) else {
        return;
    };
    let token = after(ARG_TOKEN_FILE)
        .and_then(|file| std::fs::read_to_string(file).ok())
        .map(|text| text.lines().next().unwrap_or("").trim().to_owned())
        .filter(|token| wire::is_token(token));
    let started = match (address.parse(), token) {
        (Ok(address), Some(token)) => rpc::start(address, token).map_err(|e| e.to_string()),
        (Err(_), _) => Err(format!("bad address {address}")),
        (_, None) => Err("no token".to_owned()),
    };
    match started {
        Ok(()) => log(&format!("MANAGEMENT on {address}")),
        Err(error) => log(&format!("ERROR: not listening for management: {error}")),
    }
}

pub(crate) fn hang() -> ! {
    rpc::HUNG.store(true, Ordering::SeqCst);
    if let Some(fake) = lock(&FAKE).as_mut() {
        fake.log("HANG");
        if let Some(sender) = &fake.status {
            sender.send_replace(None);
        }
    }
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_CHAR => {
            if let Some(c) = u32::try_from(wparam).ok().and_then(char::from_u32) {
                LINE.with_borrow_mut(|line| line.push(c));
            }
            0
        }
        WM_KEYDOWN if wparam == usize::from(VK_RETURN) => {
            let line = LINE.with_borrow_mut(std::mem::take);
            match handle(&line) {
                After::Continue => {}
                // SAFETY: plain call; ends this thread's message loop.
                After::Quit => unsafe { PostQuitMessage(0) },
                After::Crash => std::process::exit(3),
                After::Hang => hang(),
            }
            0
        }
        // SAFETY: everything else goes to the default procedure with its original arguments.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn create_window() -> Option<HWND> {
    // The class name must outlive the class; it lives as long as the process.
    let class: &'static [u16] = Vec::leak(wide("Hd2smFakeDs"));
    let title = wide(WINDOW_TITLE);
    // SAFETY: a null name asks for this exe's own module handle.
    let instance = unsafe { GetModuleHandleW(null()) };
    let class_info = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        lpszClassName: class.as_ptr(),
        ..WNDCLASSW::default()
    };
    // SAFETY: `class_info` is fully initialised and its strings outlive the class.
    if unsafe { RegisterClassW(&class_info) } == 0 {
        return None;
    }
    // SAFETY: the class was registered above; the strings are NUL-terminated; no parent, menu or
    // creation data. The window is never shown, like the real server's once it hosts.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };
    (!hwnd.is_null()).then_some(hwnd)
}

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--layout") {
        println!(
            "{}",
            serde_json::to_string(&layout()).expect("layout serialises")
        );
        return ExitCode::SUCCESS;
    }

    let log = match OpenOptions::new().create(true).append(true).open(LOG_FILE) {
        Ok(log) => log,
        Err(error) => {
            eprintln!("fake-ds: cannot open {LOG_FILE}: {error}");
            return ExitCode::from(2);
        }
    };
    *lock(&FAKE) = Some(Fake {
        log,
        session: String::new(),
        style: String::new(),
        port: None,
        maps: Vec::new(),
        map_index: 0,
        max_clients: 0,
        players: Vec::new(),
        next_id: 0x0010_0001,
        status: None,
    });
    if create_window().is_none() {
        eprintln!("fake-ds: cannot create the console window");
        return ExitCode::from(2);
    }
    start_management(&args);

    let script = args
        .iter()
        .position(|a| a.eq_ignore_ascii_case("-exec"))
        .and_then(|i| args.get(i + 1));
    if let Some(script) = script {
        match std::fs::read_to_string(script) {
            Ok(text) => {
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    match handle(line) {
                        After::Continue => {}
                        After::Quit => return ExitCode::SUCCESS,
                        After::Crash => std::process::exit(3),
                        After::Hang => hang(),
                    }
                }
            }
            Err(error) => {
                if let Some(fake) = lock(&FAKE).as_mut() {
                    fake.log(&format!("ERROR: cannot read {script}: {error}"));
                }
            }
        }
    }

    let mut message = MSG::default();
    // SAFETY: `message` is a valid MSG to fill; a null window means every message of this thread.
    while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
        // SAFETY: `message` was just filled in by GetMessageW.
        unsafe { DispatchMessageW(&message) };
    }
    ExitCode::SUCCESS
}
