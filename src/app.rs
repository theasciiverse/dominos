//! The program's state between frames: the menu, finding and hosting
//! tables, the game being played (here or on another machine), and what
//! the person has picked.

use crate::ai::Strength;
use crate::board::Arm;
use crate::draw::named;
use crate::game::{Action, Event};
use crate::net::{self, Connection, Finder, Lobby, ToGuest, ToHost};
use crate::rules::Drawing;
use crate::table::{self, HostLobby, Settings, Sitter, Table, Update};
use crate::tile::Tile;
use crate::view::View;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Screen {
    Menu,
    /// Looking for a table on the network.
    Join,
    /// Seated at a network table, before the deal.
    Lobby,
    Table,
}

/// The menu's rows.
pub const MENU_ROWS: usize = 9;
pub const ROW_PEOPLE: usize = 3;
pub const ROW_NAME: usize = 5;
pub const ROW_PLAY: usize = 6;
pub const ROW_HOST: usize = 7;
pub const ROW_JOIN: usize = 8;

/// Where the game is.
pub enum Session {
    None,
    /// Run here: alone with the computer, or hosting.
    Here(Table),
    Hosting(HostLobby),
    /// Run by a host on the network.
    Guest(Guest),
}

pub struct Guest {
    pub conn: Connection,
    pub host: String,
    pub seat: Option<usize>,
    pub lobby: Option<Lobby>,
    pub view: Option<View>,
}

/// Something on the screen that does one thing when tapped or clicked.
/// Every choice in the game has one, so it plays on a touch screen: a tap
/// is a left click, and nothing needs a right click, a drag or hovering.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    /// A menu row's value, one step down or up.
    Change(usize, i32),
    Quit,
    /// Back a step: stop typing an address, or leave the Join screen or a
    /// lobby.
    Back,
    TypeAddress,
    JoinTyped,
    Deal,
    /// Pick a seat in the host's lobby.
    Seat(usize),
    /// Move whoever sits at a seat one seat on (1) or back (-1).
    Move(usize, i32),
    Draw,
    Help,
    /// Back to the menu from the table.
    Menu,
    /// Ready for the next hand or game.
    Next,
    /// Put the tile back instead of choosing an end for it.
    CancelEnd,
    /// The person called to the screen takes it.
    Reveal,
}

/// The places to click, from the last frame drawn.
#[derive(Clone, Debug, Default)]
pub struct Hits {
    pub hand: Vec<(i32, i32, i32, i32, usize)>,
    pub ends: Vec<(i32, i32, i32, i32, Arm)>,
    pub boneyard: Option<(i32, i32, i32, i32)>,
    pub rows: Vec<(i32, i32, i32, i32, usize)>,
    /// Checked before everything else; the first that holds the point wins.
    pub buttons: Vec<(i32, i32, i32, i32, Button)>,
}

fn inside(x: i32, y: i32, r: (i32, i32, i32, i32)) -> bool {
    x >= r.0 && x < r.0 + r.2 && y >= r.1 && y < r.1 + r.3
}

pub struct App {
    pub screen: Screen,
    pub session: Session,
    pub settings: Settings,
    pub name: String,
    pub menu_row: usize,
    pub finder: Option<Finder>,
    pub join_row: usize,
    /// The seat picked in the host's lobby, to move whoever sits there.
    pub lobby_seat: usize,
    /// An address being typed on the Join screen.
    pub typing: Option<String>,
    /// A word for the person on the menu or Join screen.
    pub notice: Option<String>,
    pub demo: bool,
    /// The tile picked in the hand.
    pub cursor: usize,
    /// Choosing between ends for the picked tile: the ends, and which one.
    pub choosing: Option<(Vec<Arm>, usize)>,
    pub log: Vec<String>,
    pub last: Option<Tile>,
    pub help: bool,
    pub hits: Hits,
    pub quit: bool,
    /// The seat whose hand is shown: always 0, except with several people
    /// at this keyboard, when it is whoever last took the screen.
    pub viewer: usize,
    /// With several people at this keyboard: the seat called to the
    /// screen. Every hand is face down until they take it.
    pub curtain: Option<usize>,
    /// Several people take turns at this keyboard (hot seat).
    pub hot: bool,
    seed: u64,
    snapshot_at: Instant,
}

impl App {
    pub fn new(seed: u64, rules: usize, demo: bool) -> App {
        let name = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .map(|n| table::clean(&n))
            .unwrap_or_else(|_| "Guest".into());
        let mut app = App {
            screen: Screen::Menu,
            session: Session::None,
            settings: Settings {
                rules,
                players: if demo { 4 } else { 2 },
                teams: false,
                strength: Strength::Normal,
                people: 1,
            },
            name,
            menu_row: ROW_PLAY,
            finder: None,
            join_row: 0,
            lobby_seat: 1,
            typing: None,
            notice: None,
            demo,
            cursor: 0,
            choosing: None,
            log: Vec::new(),
            last: None,
            help: false,
            hits: Hits::default(),
            quit: false,
            viewer: 0,
            curtain: None,
            hot: false,
            seed,
            snapshot_at: Instant::now(),
        };
        if demo {
            app.play_here();
        }
        app
    }

    /// The game as this seat sees it.
    pub fn view(&self) -> Option<View> {
        match &self.session {
            Session::Here(table) => Some(table.view(self.viewer)),
            Session::Guest(guest) => guest.view.clone(),
            _ => None,
        }
    }

    /// Whether "you" means one person: not in the demo, and not with
    /// several people taking turns here, who go by their names.
    pub fn solo(&self) -> bool {
        !self.demo && !self.hot
    }

    /// The name for `seat`: "You" here, people by their names, computer
    /// players by where they sit.
    pub fn name(&self, view: &View, seat: usize) -> String {
        let place = view.place(seat);
        if place == 0 && self.solo() {
            return "You".into();
        }
        if let Some(name) = &view.names[seat] {
            return name.clone();
        }
        let compass: &[&str] = match view.players {
            2 => &["South", "North"],
            3 => &["South", "West", "East"],
            _ => &["South", "West", "North", "East"],
        };
        compass[place].into()
    }

    /// The name for a side: a seat's, or a pair of partners'.
    pub fn side_name(&self, view: &View, side: usize) -> String {
        if !view.teams {
            return self.name(view, side);
        }
        let (a, b) = (side, side + 2);
        // put "You" first
        let (a, b) = if view.place(b) == 0 { (b, a) } else { (a, b) };
        format!("{} and {}", self.name(view, a), self.name(view, b))
    }

    fn reset_table(&mut self) {
        self.log.clear();
        self.last = None;
        self.cursor = 0;
        self.choosing = None;
        self.help = false;
        self.viewer = 0;
        self.curtain = None;
        self.hot = false;
    }

    /// A game here: the people at this keyboard in the first seats, the
    /// computer in the rest.
    fn play_here(&mut self) {
        let players = self.settings.players;
        let people = if self.demo { 0 } else { self.settings.people() };
        let sitters = (0..players)
            .map(|seat| {
                if seat < people {
                    Sitter::Here
                } else if self.demo {
                    Sitter::Computer(Strength::Hard)
                } else {
                    Sitter::Computer(self.settings.strength)
                }
            })
            .collect();
        // several people go by their names: the menu's for the first, then
        // Player 2 and on
        let names = (0..players)
            .map(|seat| match seat {
                0 if people > 1 => Some(self.name.clone()),
                _ if seat < people => Some(format!("Player {}", seat + 1)),
                _ => None,
            })
            .collect();
        let (table, update) = Table::new(
            self.settings,
            sitters,
            names,
            None,
            self.next_seed(),
            self.demo,
        );
        self.reset_table();
        self.hot = people > 1;
        log::info!("play here: {players} players, {people} at this keyboard");
        self.session = Session::Here(table);
        self.screen = Screen::Table;
        self.absorb(update);
    }

    /// With several people here: call the next of them to the screen when
    /// the turn comes round to them, hiding every hand until they take it.
    /// A new deal always calls someone, so nobody sees the next hand early.
    fn follow_turn(&mut self, dealt: bool) {
        if !self.hot {
            return;
        }
        let Session::Here(table) = &self.session else {
            return;
        };
        let call = match table.next_here() {
            // between hands every hand is shown in the box anyway
            None => None,
            Some(due) if dealt || self.curtain.is_some() || due != self.viewer => Some(due),
            Some(_) => None,
        };
        if call != self.curtain {
            log::info!("curtain: {:?} (was {:?}, viewer {})", call, self.curtain, self.viewer);
            self.curtain = call;
            self.choosing = None;
        }
    }

    /// The person called to the screen takes it: their hand is shown.
    fn reveal(&mut self) {
        if let Some(seat) = self.curtain.take() {
            log::info!("seat {seat} takes the screen");
            self.viewer = seat;
            self.choosing = None;
            self.cursor = 0;
            if let Some(view) = self.view()
                && let Some(m) = view.must_play
            {
                self.cursor = view.hand.iter().position(|&t| t == m).unwrap_or(0);
            }
        }
    }

    fn next_seed(&mut self) -> u64 {
        let seed = self.seed;
        self.seed = self.seed.wrapping_add(1000);
        seed
    }

    fn host(&mut self) {
        match HostLobby::open(self.settings, &self.name) {
            Ok(lobby) => {
                self.reset_table();
                self.lobby_seat = 1;
                if !lobby.server.findable {
                    self.log.push(
                        "Another table on this machine answers searches: players type the address."
                            .into(),
                    );
                }
                self.session = Session::Hosting(lobby);
                self.screen = Screen::Lobby;
            }
            Err(e) => self.notice = Some(format!("Could not open a table: {e}")),
        }
    }

    fn join_screen(&mut self) {
        self.finder = Some(Finder::new());
        self.join_row = 0;
        self.typing = None;
        self.notice = None;
        self.screen = Screen::Join;
    }

    fn connect(&mut self, addr: std::net::SocketAddr, host: String) {
        match Connection::connect(addr, &self.name) {
            Ok(conn) => {
                self.reset_table();
                self.session = Session::Guest(Guest {
                    conn,
                    host,
                    seat: None,
                    lobby: None,
                    view: None,
                });
                self.finder = None;
                self.notice = None;
                self.screen = Screen::Lobby;
            }
            Err(e) => self.notice = Some(format!("Could not reach {addr}: {e}")),
        }
    }

    /// Back to the menu, closing or leaving any table.
    fn leave(&mut self, notice: Option<String>) {
        match &mut self.session {
            Session::Here(table) => table.close("The host closed the table."),
            Session::Hosting(lobby) => lobby.close("The host closed the table."),
            _ => {}
        }
        self.session = Session::None;
        self.hot = false;
        self.curtain = None;
        self.viewer = 0;
        self.finder = None;
        self.typing = None;
        self.notice = notice;
        self.screen = Screen::Menu;
    }

    /// Whether the person is to move now.
    pub fn your_turn(&self, view: &View) -> bool {
        self.screen == Screen::Table
            && !self.demo
            && !self.help
            && self.curtain.is_none()
            && view.my_turn()
    }

    /// The tile under the cursor and where it can go, if it can be played.
    pub fn picked(&self, view: &View) -> Option<(Tile, Vec<Arm>)> {
        let tile = *view.hand.get(self.cursor)?;
        if !self.your_turn(view) {
            return None;
        }
        let places: Vec<Arm> = view
            .legal()
            .into_iter()
            .filter_map(|a| match a {
                Action::Play(t, arm) if t == tile => Some(arm),
                _ => None,
            })
            .collect();
        (!places.is_empty()).then_some((tile, places))
    }

    /// The tiles to show where they could go: the picked tile at each end
    /// it fits, and which of them is chosen.
    pub fn ghosts(&self, view: &View) -> (Vec<(Arm, Tile)>, Option<Arm>) {
        let Some((tile, places)) = self.picked(view) else {
            return (Vec::new(), None);
        };
        let chosen = self.choosing.as_ref().map(|(ends, i)| ends[*i]);
        let chosen = chosen.or_else(|| (places.len() == 1).then(|| places[0]));
        (places.iter().map(|&a| (a, tile)).collect(), chosen)
    }

    fn act(&mut self, action: Action) {
        self.choosing = None;
        match &mut self.session {
            Session::Here(table) => match table.act(self.viewer, action) {
                Ok(update) => self.absorb(update),
                Err(e) => log::warn!("{e}"),
            },
            Session::Guest(guest) => {
                if let Err(e) = guest.conn.send(&ToHost::Act(action)) {
                    log::warn!("{e}");
                }
                // what the host says comes back as the new view; until
                // then, nothing more to play
                if let Some(view) = &mut guest.view {
                    view.turn = usize::MAX;
                }
            }
            _ => {}
        }
    }

    /// Ready for the next hand or game.
    fn ready(&mut self) {
        match &mut self.session {
            Session::Here(table) => {
                // one press is ready for everyone at this keyboard
                let updates: Vec<Update> =
                    table.here().into_iter().map(|seat| table.ready(seat)).collect();
                for update in updates {
                    self.absorb(update);
                }
            }
            Session::Guest(guest) => {
                let _ = guest.conn.send(&ToHost::Ready);
            }
            _ => {}
        }
    }

    /// Take in what changed: messages for the log, the last tile played.
    fn absorb(&mut self, update: Update) {
        let Some(view) = self.view() else { return };
        let solo = self.solo();
        let you = |seat: usize| view.place(seat) == 0 && solo;
        let mut dealt = false;
        for e in &update.events {
            log::debug!("{e:?}");
            let msg = match e {
                Event::Dealt { who, by_lot } => {
                    dealt = true;
                    self.last = None;
                    self.choosing = None;
                    let leads = if you(*who) { "lead" } else { "leads" };
                    let who = self.name(&view, *who);
                    if *by_lot {
                        format!(
                            "Hand {}. The lot falls on {who}: {who} {leads}.",
                            view.hand_no
                        )
                    } else {
                        format!("Hand {}. {who} {leads}.", view.hand_no)
                    }
                }
                Event::Played {
                    who,
                    tile,
                    arm,
                    scored,
                } => {
                    self.last = Some(*tile);
                    let verb = if you(*who) { "play" } else { "plays" };
                    let at = if view.board.len() == 1 {
                        String::new()
                    } else {
                        format!(" on the {}", arm.name())
                    };
                    let score = if *scored > 0 {
                        format!("  ✦ {scored} points")
                    } else {
                        String::new()
                    };
                    format!(
                        "{} {verb} {}{at}.{score}",
                        self.name(&view, *who),
                        named(*tile)
                    )
                }
                Event::Drew { who, tile } => match tile {
                    Some(t) if you(*who) => format!("You draw {}.", named(*t)),
                    _ => format!("{} draws.", self.name(&view, *who)),
                },
                Event::Passed { who } => {
                    if you(*who) {
                        "You pass.".into()
                    } else {
                        format!("{} passes.", self.name(&view, *who))
                    }
                }
                Event::HandOver(result) => match (result.dominoed, result.winner) {
                    (Some(w), _) => format!("{} played out.", self.name(&view, w)),
                    (None, Some(side)) => {
                        let who = self.side_name(&view, side);
                        let have = if view.teams || who == "You" {
                            "have"
                        } else {
                            "has"
                        };
                        format!("Blocked. {who} {have} the fewest pips.")
                    }
                    (None, None) => "Blocked, and a tie for the fewest pips.".into(),
                },
                Event::GameOver { winner } => {
                    format!("{} won the game.", self.side_name(&view, *winner))
                }
            };
            self.log.push(msg);
        }
        self.log.extend(update.notes);
        if self.log.len() > 50 {
            self.log.drain(..self.log.len() - 50);
        }
        self.follow_turn(dealt);
        let Some(view) = self.view() else { return };
        let only_pass = view.legal() == vec![Action::Pass];
        if !update.events.is_empty() && self.your_turn(&view) && only_pass {
            let line = if self.solo() {
                "You cannot play.".to_string()
            } else {
                format!("{} cannot play.", self.name(&view, view.seat))
            };
            self.log.push(line);
        }
        if !view.my_turn() {
            self.choosing = None;
        }
        self.cursor = self.cursor.min(view.hand.len().saturating_sub(1));
        if let Some(m) = view.must_play {
            self.cursor = view.hand.iter().position(|&t| t == m).unwrap_or(0);
        }
    }

    /// Time passes: the table moves on, the network brings news.
    pub fn tick(&mut self, now: Instant) {
        if now >= self.snapshot_at {
            self.snapshot_at = now + std::time::Duration::from_secs(1);
            self.snapshot();
        }
        if let Some(finder) = &mut self.finder {
            finder.poll(now);
            self.join_row = self.join_row.min(finder.found.len());
        }
        match &mut self.session {
            Session::Here(table) => {
                let update = table.tick(now);
                self.absorb(update);
            }
            Session::Hosting(lobby) => {
                let notes = lobby.poll();
                self.log.extend(notes);
            }
            Session::Guest(guest) => {
                let messages = guest.conn.poll();
                for msg in messages {
                    self.hear(msg);
                }
            }
            Session::None => {}
        }
    }

    /// The state once a second in the session log, to follow a game from
    /// the log alone.
    fn snapshot(&self) {
        if !log::log_enabled!(log::Level::Debug) {
            return;
        }
        let game = self.view().map(|v| {
            format!(
                "seat {} turn {} hand {} phase {:?} cards {:?} scores {:?}",
                v.seat,
                v.turn,
                v.hand_no,
                std::mem::discriminant(&v.phase),
                v.counts,
                v.scores
            )
        });
        log::debug!(
            "state: screen {:?} menu_row {} cursor {} choosing {} help {} hot {} viewer {} curtain {:?} {}",
            self.screen,
            self.menu_row,
            self.cursor,
            self.choosing.is_some(),
            self.help,
            self.hot,
            self.viewer,
            self.curtain,
            game.unwrap_or_default()
        );
    }

    fn hear(&mut self, msg: Option<ToGuest>) {
        let Session::Guest(guest) = &mut self.session else {
            return;
        };
        match msg {
            Some(ToGuest::Welcome { seat }) => guest.seat = Some(seat),
            Some(ToGuest::Lobby(lobby)) => guest.lobby = Some(lobby),
            Some(ToGuest::State {
                view,
                events,
                notes,
            }) => {
                guest.view = Some(*view);
                self.screen = Screen::Table;
                self.absorb(Update { events, notes });
            }
            Some(ToGuest::Refused(why)) => {
                if guest.view.is_some() {
                    self.log.push(why);
                } else {
                    self.leave(Some(why));
                }
            }
            Some(ToGuest::Closed(why)) => self.leave(Some(why)),
            None => {
                let why = format!("Lost the connection to {}.", guest.host);
                self.leave(Some(why));
            }
        }
    }

    pub fn key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.leave(None);
            self.quit = true;
            return;
        }
        match self.screen {
            Screen::Menu => self.menu_key(key.code),
            Screen::Join => self.join_key(key.code),
            Screen::Lobby => self.lobby_key(key.code),
            Screen::Table => self.table_key(key.code),
        }
    }

    fn change(&mut self, step: i32) {
        let s = &mut self.settings;
        match self.menu_row {
            0 => s.rules = (s.rules as i32 + step).rem_euclid(3) as usize,
            1 => s.players = ((s.players as i32 - 2 + step).rem_euclid(3) + 2) as usize,
            2 if s.players == 4 => s.teams = !s.teams,
            ROW_PEOPLE => {
                let n = s.players as i32;
                s.people = ((s.people() as i32 - 1 + step).rem_euclid(n) + 1) as usize;
            }
            4 => {
                let i = Strength::ALL
                    .iter()
                    .position(|&x| x == s.strength)
                    .unwrap_or(1);
                s.strength = Strength::ALL[(i as i32 + step).rem_euclid(3) as usize];
            }
            _ => {}
        }
        s.people = s.people();
    }

    fn menu_key(&mut self, code: KeyCode) {
        if self.menu_row == ROW_NAME {
            match code {
                KeyCode::Char(c) if !c.is_control() => {
                    if self.name.chars().count() < 12 {
                        self.name.push(c);
                    }
                    return;
                }
                KeyCode::Backspace => {
                    self.name.pop();
                    return;
                }
                KeyCode::Esc | KeyCode::Enter => {
                    self.name = table::clean(&self.name);
                    self.menu_row += 1;
                    return;
                }
                _ => self.name = table::clean(&self.name),
            }
        }
        self.notice = None;
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.menu_row = (self.menu_row + MENU_ROWS - 1) % MENU_ROWS
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                self.menu_row = (self.menu_row + 1) % MENU_ROWS
            }
            KeyCode::Left | KeyCode::Char('h') => self.change(-1),
            KeyCode::Right | KeyCode::Char('l') => self.change(1),
            KeyCode::Enter | KeyCode::Char(' ') => match self.menu_row {
                ROW_HOST => self.host(),
                ROW_JOIN => self.join_screen(),
                _ => self.play_here(),
            },
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            _ => {}
        }
    }

    fn join_key(&mut self, code: KeyCode) {
        let found = self.finder.as_ref().map_or(0, |f| f.found.len());
        if let Some(text) = &mut self.typing {
            match code {
                KeyCode::Char(c) if !c.is_control() && text.len() < 64 => text.push(c),
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Esc => self.typing = None,
                KeyCode::Enter => {
                    let text = text.trim().to_string();
                    match net::resolve(&text) {
                        Ok(addr) => self.connect(addr, text),
                        Err(e) => self.notice = Some(format!("{text}: {e}")),
                    }
                }
                _ => {}
            }
            return;
        }
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.join_row = (self.join_row + found) % (found + 1)
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                self.join_row = (self.join_row + 1) % (found + 1)
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let pick = self
                    .finder
                    .as_ref()
                    .and_then(|f| f.found.get(self.join_row))
                    .map(|f| (f.addr, f.advert.host.clone()));
                match pick {
                    Some((addr, host)) => self.connect(addr, host),
                    None => self.typing = Some(String::new()),
                }
            }
            KeyCode::Char('a') => self.typing = Some(String::new()),
            KeyCode::Char('q') | KeyCode::Esc => self.leave(None),
            _ => {}
        }
    }

    fn lobby_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Enter | KeyCode::Char(' ') => {
                if !matches!(self.session, Session::Hosting(_)) {
                    return;
                }
                let Session::Hosting(lobby) = std::mem::replace(&mut self.session, Session::None)
                else {
                    unreachable!()
                };
                let (table, update) = lobby.start(self.next_seed());
                self.session = Session::Here(table);
                self.screen = Screen::Table;
                self.absorb(update);
            }
            KeyCode::Char('q') | KeyCode::Esc => self.leave(None),
            _ => self.seat_key(code),
        }
    }

    /// The host picks a seat and moves whoever sits there; seat 0 is the
    /// host's own.
    fn seat_key(&mut self, code: KeyCode) {
        let Session::Hosting(lobby) = &mut self.session else {
            return;
        };
        let others = lobby.names.len() - 1;
        if others < 2 {
            return;
        }
        let along = |seat: usize, by: usize| (seat - 1 + by) % others + 1;
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.lobby_seat = along(self.lobby_seat, others - 1)
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                self.lobby_seat = along(self.lobby_seat, 1)
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Right | KeyCode::Char('l') => {
                let by = if matches!(code, KeyCode::Left | KeyCode::Char('h')) {
                    others - 1
                } else {
                    1
                };
                let to = along(self.lobby_seat, by);
                lobby.swap(self.lobby_seat, to);
                self.lobby_seat = to;
            }
            _ => {}
        }
    }

    fn table_key(&mut self, code: KeyCode) {
        if self.help {
            self.help = false;
            return;
        }
        if self.curtain.is_some() {
            match code {
                KeyCode::Enter | KeyCode::Char(' ') => self.reveal(),
                KeyCode::Char('q') | KeyCode::Esc => self.quit_table(),
                KeyCode::Char('?') | KeyCode::F(1) => self.help = true,
                _ => {}
            }
            return;
        }
        let Some(view) = self.view() else { return };
        if !view.playing() {
            match code {
                KeyCode::Enter | KeyCode::Char(' ') if !self.demo => self.ready(),
                KeyCode::Char('q') | KeyCode::Esc => self.quit_table(),
                KeyCode::Char('?') | KeyCode::F(1) => self.help = true,
                _ => {}
            }
            return;
        }
        match code {
            KeyCode::Char('?') | KeyCode::F(1) => self.help = true,
            KeyCode::Esc if self.choosing.is_some() => self.choosing = None,
            KeyCode::Char('q') | KeyCode::Esc => self.quit_table(),
            _ if !self.your_turn(&view) => {}
            KeyCode::Left | KeyCode::Char('h') => self.step(&view, -1),
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => self.step(&view, 1),
            KeyCode::Up | KeyCode::Down => self.step(&view, 1),
            KeyCode::Enter | KeyCode::Char(' ') => self.confirm(&view),
            KeyCode::Char('d') => self.draw(&view),
            _ => {}
        }
    }

    fn quit_table(&mut self) {
        self.leave(None);
        if self.demo {
            self.quit = true;
        }
    }

    /// Move along the hand, or between ends while choosing one.
    fn step(&mut self, view: &View, by: i32) {
        if let Some((ends, i)) = &mut self.choosing {
            *i = (*i as i32 + by).rem_euclid(ends.len() as i32) as usize;
            return;
        }
        let n = view.hand.len() as i32;
        if n > 0 && view.must_play.is_none() {
            self.cursor = (self.cursor as i32 + by).rem_euclid(n) as usize;
        }
    }

    fn confirm(&mut self, view: &View) {
        if let Some((ends, i)) = self.choosing.take() {
            if let Some((tile, _)) = self.picked(view) {
                self.act(Action::Play(tile, ends[i]));
            }
            return;
        }
        match self.picked(view) {
            Some((tile, places)) if places.len() == 1 => self.act(Action::Play(tile, places[0])),
            Some((_, places)) => self.choosing = Some((places, 0)),
            None => {
                if view.legal() == vec![Action::Draw] {
                    self.draw(view);
                } else if self.your_turn(view) {
                    self.log.push("That tile does not fit.".into());
                }
            }
        }
    }

    fn draw(&mut self, view: &View) {
        if view.legal().contains(&Action::Draw) {
            self.act(Action::Draw);
            return;
        }
        let why = match view.rules().drawing {
            Drawing::None => "There is no drawing in the Block game.",
            Drawing::Free { .. } => "The last two tiles in the boneyard stay there.",
            Drawing::Forced if view.boneyard == 0 => "The boneyard is empty.",
            Drawing::Forced => "You can play, so you may not draw.",
        };
        self.log.push(why.into());
    }

    pub fn mouse(&mut self, m: MouseEvent) {
        if m.kind != MouseEventKind::Down(MouseButton::Left) {
            return;
        }
        let (x, y) = (m.column as i32, m.row as i32);
        let button = self
            .hits
            .buttons
            .iter()
            .find(|r| inside(x, y, (r.0, r.1, r.2, r.3)))
            .map(|r| r.4);
        log::debug!("tap at {x},{y} on {:?}: {button:?}", self.screen);
        if let Some(button) = button {
            self.press(button);
            return;
        }
        let row = self
            .hits
            .rows
            .iter()
            .find(|r| inside(x, y, (r.0, r.1, r.2, r.3)))
            .map(|r| r.4);
        match self.screen {
            Screen::Menu => {
                let Some(row) = row else { return };
                self.pick_menu_row(row);
                if row >= ROW_PLAY {
                    self.menu_key(KeyCode::Enter);
                }
                return;
            }
            Screen::Join => {
                if let Some(row) = row {
                    self.join_row = row;
                    self.join_key(KeyCode::Enter);
                }
                return;
            }
            Screen::Lobby => {
                if let Some(seat) = row {
                    self.press(Button::Seat(seat));
                }
                return;
            }
            Screen::Table => {}
        }
        if self.curtain.is_some() {
            self.reveal();
            return;
        }
        let Some(view) = self.view() else { return };
        if self.help || !view.playing() {
            self.table_key(KeyCode::Enter);
            return;
        }
        if !self.your_turn(&view) {
            return;
        }
        let end = self
            .hits
            .ends
            .iter()
            .find(|r| inside(x, y, (r.0, r.1, r.2, r.3)));
        if let Some(&(.., arm)) = end {
            if let Some((tile, _)) = self.picked(&view) {
                self.act(Action::Play(tile, arm));
            }
            return;
        }
        let tile = self
            .hits
            .hand
            .iter()
            .find(|r| inside(x, y, (r.0, r.1, r.2, r.3)));
        if let Some(&(.., i)) = tile {
            if view.must_play.is_some() && self.cursor != i {
                return;
            }
            if self.cursor == i {
                self.confirm(&view);
            } else {
                self.cursor = i;
                self.choosing = None;
            }
            return;
        }
        if self.hits.boneyard.is_some_and(|r| inside(x, y, r)) {
            self.draw(&view);
        }
    }

    /// A menu row picked by a tap, leaving the name row tidy.
    fn pick_menu_row(&mut self, row: usize) {
        if self.menu_row == ROW_NAME && row != ROW_NAME {
            self.name = table::clean(&self.name);
        }
        self.menu_row = row;
        self.notice = None;
    }

    /// A button tapped or clicked.
    pub fn press(&mut self, button: Button) {
        log::info!("press {button:?}");
        match button {
            Button::Change(row, step) => {
                self.pick_menu_row(row);
                self.change(step);
            }
            Button::Quit => self.quit = true,
            Button::Back => match self.screen {
                Screen::Join if self.typing.is_some() => self.typing = None,
                Screen::Join | Screen::Lobby => self.leave(None),
                _ => {}
            },
            Button::TypeAddress => {
                self.notice = None;
                self.typing = Some(String::new());
            }
            Button::JoinTyped => self.join_key(KeyCode::Enter),
            Button::Deal => self.lobby_key(KeyCode::Enter),
            Button::Seat(seat) => {
                if seat > 0 && matches!(self.session, Session::Hosting(_)) {
                    self.lobby_seat = seat;
                }
            }
            Button::Move(seat, by) => {
                self.press(Button::Seat(seat));
                if self.lobby_seat == seat {
                    let code = if by < 0 { KeyCode::Left } else { KeyCode::Right };
                    self.seat_key(code);
                }
            }
            Button::Draw => {
                if let Some(view) = self.view()
                    && self.your_turn(&view)
                {
                    self.draw(&view);
                }
            }
            Button::Help => self.help = true,
            Button::Menu => self.quit_table(),
            Button::Next => {
                if !self.demo {
                    self.help = false;
                    self.ready();
                }
            }
            Button::CancelEnd => self.choosing = None,
            Button::Reveal => self.reveal(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai;
    use crate::game::Phase;
    use crate::rng::Rng;
    use crate::ui;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use std::time::Duration;

    /// Draw a frame at 100x30, as the program does, keeping its tap targets.
    fn frame(app: &mut App) {
        frame_at(app, 100, 30);
    }

    fn frame_at(app: &mut App, w: u16, h: u16) {
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        app.hits = ui::render(app, &mut buf);
    }

    fn tap_at(app: &mut App, x: i32, y: i32) {
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x as u16,
            row: y as u16,
            modifiers: KeyModifiers::NONE,
        });
    }

    /// Tap the middle of a button on the screen as drawn now.
    fn tap(app: &mut App, button: Button) {
        frame(app);
        let r = *app
            .hits
            .buttons
            .iter()
            .find(|r| r.4 == button)
            .unwrap_or_else(|| panic!("no {button:?} on the {:?} screen", app.screen));
        tap_at(app, r.0 + r.2 / 2, r.1 + r.3 / 2);
    }

    /// Tap the middle of a row (a menu row, a table found, a seat).
    fn tap_row(app: &mut App, row: usize) {
        frame(app);
        let r = *app
            .hits
            .rows
            .iter()
            .find(|r| r.4 == row)
            .unwrap_or_else(|| panic!("no row {row} on the {:?} screen", app.screen));
        tap_at(app, r.0 + r.2 / 2, r.1 + r.3 / 2);
    }

    fn table(app: &App) -> &Table {
        match &app.session {
            Session::Here(t) => t,
            _ => panic!("not playing here"),
        }
    }

    /// Let the table move on without waiting for the computer's pauses.
    fn later(app: &mut App) {
        app.tick(Instant::now() + Duration::from_secs(10));
    }

    /// Two people at one keyboard play a whole game of each kind, with a
    /// computer in between them in the three-player game: a hand is only
    /// ever shown to the person whose turn it is or who was called to the
    /// screen, and every new deal calls someone before any hand is shown.
    #[test]
    fn two_people_take_turns_at_one_keyboard() {
        for (rules, players) in [(0, 2), (1, 3), (2, 2)] {
            let mut app = App::new(7 + rules as u64, rules, false);
            app.settings.players = players;
            app.settings.people = 2;
            app.menu_row = ROW_PLAY;
            app.key(KeyEvent::from(KeyCode::Enter));
            assert!(app.hot);
            assert_eq!(app.screen, Screen::Table);
            assert!(app.curtain.is_some(), "the first deal calls someone");
            let mut rng = Rng::new(3);
            let mut hands = 0;
            for _ in 0..20_000 {
                frame(&mut app);
                let t = table(&app);
                match t.game.phase {
                    Phase::GameOver { .. } => break,
                    Phase::HandOver(_) => {
                        hands += 1;
                        // one tap is ready for both people here
                        tap(&mut app, Button::Next);
                        assert!(
                            matches!(table(&app).game.phase, Phase::Playing),
                            "the next hand is dealt"
                        );
                        assert!(app.curtain.is_some(), "a new deal hides the tiles");
                        continue;
                    }
                    Phase::Playing => {}
                }
                if let Some(seat) = app.curtain {
                    assert!(app.hits.hand.is_empty(), "no tile can be picked");
                    assert_eq!(table(&app).next_here(), Some(seat));
                    // a tap anywhere on the table takes the screen
                    tap_at(&mut app, 50, 10);
                    assert_eq!(app.curtain, None);
                    assert_eq!(app.viewer, seat);
                    continue;
                }
                let view = app.view().unwrap();
                let turn = table(&app).game.turn;
                if table(&app).here().contains(&turn) {
                    // the hand shown is the one whose turn it is
                    assert_eq!(app.viewer, turn, "only the player to move sees a hand");
                    if view.legal() != vec![Action::Pass] {
                        let action = ai::choose(&view, Strength::Normal, &mut rng);
                        app.act(action);
                        continue;
                    }
                }
                later(&mut app);
            }
            assert!(
                matches!(table(&app).game.phase, Phase::GameOver { .. }),
                "the game ended"
            );
            assert!(hands > 0);
            // by name, not "You"
            assert!(app.log.iter().all(|l| !l.starts_with("You ")), "{:?}", app.log);
        }
    }

    /// Every choice on every screen works by tapping alone.
    #[test]
    fn everything_by_tapping() {
        let mut app = App::new(11, 2, false);
        frame(&mut app);
        // the menu: each value changes with one tap, either way
        tap(&mut app, Button::Change(1, 1));
        assert_eq!(app.settings.players, 3);
        tap(&mut app, Button::Change(1, -1));
        assert_eq!(app.settings.players, 2);
        tap(&mut app, Button::Change(0, 1));
        assert_eq!(app.settings.rules, 0);
        tap(&mut app, Button::Change(0, -1));
        assert_eq!(app.settings.rules, 2);
        tap(&mut app, Button::Change(4, 1));
        assert_eq!(app.settings.strength, Strength::Hard);
        tap(&mut app, Button::Change(ROW_PEOPLE, 1));
        assert_eq!(app.settings.people(), 2);
        tap(&mut app, Button::Change(ROW_PEOPLE, 1));
        assert_eq!(app.settings.people(), 1, "round again to one");
        tap(&mut app, Button::Change(1, 1));
        tap(&mut app, Button::Change(1, 1));
        assert_eq!(app.settings.players, 4);
        tap(&mut app, Button::Change(2, 1));
        assert!(app.settings.teams);
        tap(&mut app, Button::Change(2, 1));
        tap(&mut app, Button::Change(1, 1));
        assert_eq!(app.settings.players, 2);

        // the Join screen and back
        tap_row(&mut app, ROW_JOIN);
        assert_eq!(app.screen, Screen::Join);
        tap(&mut app, Button::TypeAddress);
        assert!(app.typing.is_some());
        tap(&mut app, Button::Back);
        assert!(app.typing.is_none());
        tap(&mut app, Button::Back);
        assert_eq!(app.screen, Screen::Menu);

        // hosting: the lobby, moving a seat, dealing
        tap(&mut app, Button::Change(1, 1));
        tap(&mut app, Button::Change(1, 1));
        tap_row(&mut app, ROW_HOST);
        assert_eq!(app.screen, Screen::Lobby);
        tap_row(&mut app, 3);
        assert_eq!(app.lobby_seat, 3);
        tap(&mut app, Button::Move(2, 1));
        assert_eq!(app.lobby_seat, 3, "picked seat 2 and moved it on to 3");
        tap(&mut app, Button::Deal);
        assert_eq!(app.screen, Screen::Table);
        tap(&mut app, Button::Menu);
        assert_eq!(app.screen, Screen::Menu);
        tap(&mut app, Button::Change(1, 1));
        tap(&mut app, Button::Change(1, 1));
        assert_eq!(app.settings.players, 3);
        tap(&mut app, Button::Change(1, 1));
        assert_eq!(app.settings.players, 4);
        tap(&mut app, Button::Change(1, 1));
        assert_eq!(app.settings.players, 2);

        // a game against the computer, played by taps
        tap_row(&mut app, ROW_PLAY);
        assert_eq!(app.screen, Screen::Table);
        tap(&mut app, Button::Help);
        assert!(app.help);
        tap_at(&mut app, 50, 15);
        assert!(!app.help, "a tap closes the help");
        let mut plays = 0;
        let mut draws = 0;
        for _ in 0..5_000 {
            frame(&mut app);
            let view = app.view().unwrap();
            if !view.playing() {
                if matches!(view.phase, Phase::GameOver { .. }) {
                    break;
                }
                tap(&mut app, Button::Next);
                continue;
            }
            if !app.your_turn(&view) || view.legal() == vec![Action::Pass] {
                later(&mut app);
                continue;
            }
            let legal = view.legal();
            let before = view.board.len();
            if legal == vec![Action::Draw] {
                tap(&mut app, Button::Draw);
                draws += 1;
                assert_ne!(app.view().unwrap().boneyard, view.boneyard);
                continue;
            }
            // tap a tile that fits; if it goes in one place only, a second
            // tap plays it, else tap where it goes
            let i = view
                .hand
                .iter()
                .position(|&t| legal.iter().any(|a| matches!(a, Action::Play(p, _) if *p == t)))
                .unwrap();
            let r = app.hits.hand[i];
            // a tile already picked plays on its first tap
            let picked_already = app.cursor == i;
            tap_at(&mut app, r.0 + r.2 / 2, r.1 + r.3 / 2);
            if picked_already && app.view().unwrap().board.len() == before + 1 {
                plays += 1;
                continue;
            }
            assert_eq!(app.cursor, i);
            frame(&mut app);
            if app.hits.ends.len() > 1 {
                let e = app.hits.ends[app.hits.ends.len() - 1];
                tap_at(&mut app, e.0 + e.2 / 2, e.1 + e.3 / 2);
            } else {
                tap_at(&mut app, r.0 + r.2 / 2, r.1 + r.3 / 2);
            }
            assert_eq!(app.view().unwrap().board.len(), before + 1, "the tap played it");
            plays += 1;
        }
        assert!(plays > 10, "{plays} plays");
        assert!(matches!(app.view().unwrap().phase, Phase::GameOver { .. }));
        let _ = draws;
        tap(&mut app, Button::Menu);
        assert_eq!(app.screen, Screen::Menu);
        tap(&mut app, Button::Quit);
        assert!(app.quit);
    }

    /// The smallest window still draws every screen without a tap target
    /// falling off it.
    #[test]
    fn targets_fit_the_smallest_window() {
        let mut app = App::new(5, 2, false);
        app.settings.people = 2;
        for _ in 0..3 {
            frame_at(&mut app, 64, 22);
            for b in &app.hits.buttons {
                assert!(b.0 >= 0 && b.1 >= 0 && b.0 + b.2 <= 64 && b.1 + b.3 <= 22, "{b:?}");
            }
            match app.screen {
                Screen::Menu => {
                    app.menu_row = ROW_PLAY;
                    app.key(KeyEvent::from(KeyCode::Enter));
                }
                Screen::Table if app.curtain.is_some() => app.reveal(),
                _ => {}
            }
        }
    }
}
