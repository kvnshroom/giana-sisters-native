// Release builds on Windows open no console window next to the game (debug builds keep it for the log)
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use giana_app::authentic::{self, AuthenticRun};
use giana_app::bindings::{config_path, Bindings, Held, PadInput, Source};
use giana_app::c30::{self, C30Run};
use giana_app::cli::{self, Command, Options};
use giana_app::display;
use giana_app::firstrun;
use giana_app::fullscreen;
use giana_app::hints::InputState;
use giana_app::menu::{self, nav_for_button, nav_for_key, nav_for_stick, AuthenticAvail, GameMode, Menu, ModuleInfo, Nav, OptionChange, Outcome, Search};
use giana_app::modules::{self, Store};
use giana_app::menu_draw::{self, DrawCtx};
use giana_app::menu_sound::{cue_for, Cue, MenuSounds};
use giana_app::padicons::{sdl_type_for_index, PadKind};
use giana_app::net::{self, Finder, Host, Joiner, NetError, NetMode, Session};
use giana_app::present::{self, Presenter};
use giana_app::ui::{self, PillTone};
use giana_app::result::{decide, MatchResult, Standing, Winner};
use giana_app::scores::{score_value, scores_path, Entry, Scores};
use giana_app::settings::{settings_path, Presentation, Settings};
use giana_app::suspend;
use giana_audio::mixer::Mixer;
use giana_audio::player::MusicTrack;
use giana_app::split_follow::{follow_split, stop_recording};
use giana_audio::split::SplitDrivers;
use giana_core::state::{ControllerInput, GameScreen, GameState, stage_palettes};
use giana_render::framebuffer::{Framebuffer, BORDER_X, BORDER_Y, HEIGHT, WIDTH};
use giana_render::palette::c64_color;
use giana_render::parallax::render_stage;
use giana_render::vic::{render_vic_between_wide, render_vic_wide, VicSnapshot, VicView};
use giana_render::wide::{Strips, WideCols, WideHistory};
use giana_render::sprites::{render_sprite_hires, render_sprite_multicolor};
use sdl2::audio::{AudioCallback, AudioSpecDesired};
use sdl2::controller::Button;
use sdl2::event::{Event, WindowEvent};
use sdl2::controller::GameController;
use sdl2::keyboard::{Keycode, Mod};
use sdl2::mouse::MouseUtil;
use sdl2::pixels::PixelFormatEnum;
use sdl2::render::Canvas;
use sdl2::surface::Surface;
use sdl2::video::{FullscreenType, Window};
use std::time::{Duration, Instant};

struct SidAudioCallback {
    mixer: Mixer,
}

impl AudioCallback for SidAudioCallback {
    type Channel = i16;

    fn callback(&mut self, out: &mut [i16]) {
        self.mixer.fill(out);
    }
}

/// The volumes of the settings to the mixer (256 is full volume, 0 is silence).
fn apply_gains(mixer: &mut Mixer, settings: &Settings) {
    mixer.gain = settings.gain();
    mixer.music_gain = Settings::part_gain(settings.music_volume);
    mixer.effects_gain = Settings::part_gain(settings.effects_volume);
}

/// A message for a failed start: what went wrong, and what the player can do about it.
fn startup_error(what: &str, e: impl std::fmt::Display, hint: &str) -> String {
    format!("{what}: {e}\n{hint}")
}

/// Shows a fatal error in a message box (also when no console is open) and writes it to `last-error.txt` next to the
/// settings, so that it can be found and sent along with a bug report.
fn report_fatal(text: &str) {
    let mut shown = text.to_string();
    if let Some(dir) = settings_path().as_deref().and_then(std::path::Path::parent) {
        let file = dir.join("last-error.txt");
        if std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&file, format!("{text}\n"))).is_ok() {
            shown.push_str(&format!("\n\nThis message was saved in {}", file.display()));
        }
    }
    let _ = sdl2::messagebox::show_simple_message_box(sdl2::messagebox::MessageBoxFlag::ERROR, "The Great Giana Sisters", &shown, None);
}

const SDL_HINT: &str = "Is the SDL2 library installed? Fedora: sudo dnf install SDL2 - Debian/Ubuntu: sudo apt install libsdl2-2.0-0 - macOS: brew install sdl2";
const DISPLAY_HINT: &str = "Is a display connected, and is a desktop session (X11 or Wayland) running? Without a display the game cannot start.";

/// Fullscreen on or off. With `want_50hz` the fullscreen takes a display mode of 50, 100, 150 or 200 Hz if the display has
/// one (see `giana_app::display` for why; not on Windows, see `giana_app::fullscreen`), otherwise it stays the desktop mode. Returns how many frames of the display one
/// game step takes when the display now runs at such a rate (1 at 50 Hz, 2 at 100 Hz ...), 0 when it does not.
fn apply_fullscreen(canvas: &mut Canvas<Window>, video: &sdl2::VideoSubsystem, mouse: &MouseUtil, on: bool, want_50hz: bool) -> u32 {
    let window = canvas.window_mut();
    let mut locked = false;
    let mut mode = if on { FullscreenType::Desktop } else { FullscreenType::Off };
    if on && want_50hz && fullscreen::EXCLUSIVE {
        let found = (|| {
            let display = window.display_index().ok()?;
            let desktop = video.desktop_display_mode(display).ok()?;
            let count = video.num_display_modes(display).ok()?;
            let modes: Vec<_> = (0..count).filter_map(|i| video.display_mode(display, i).ok()).collect();
            let list: Vec<display::Mode> = modes.iter().map(|m| (m.w, m.h, m.refresh_rate)).collect();
            let (i, _) = display::pick_mode(&list, (desktop.w, desktop.h))?;
            Some(modes[i])
        })();
        if let Some(m) = found {
            // The mode has to be set before the exclusive fullscreen is switched on
            if window.set_display_mode(Some(m)).is_ok() {
                mode = FullscreenType::True;
                locked = true;
                println!("Fullscreen at {} x {}, {} Hz", m.w, m.h, m.refresh_rate);
            }
        }
    }
    if let Err(e) = fullscreen::set(window, mode) {
        eprintln!("giana-app: could not change the fullscreen mode: {e}");
        // an exclusive mode that fails: the desktop mode still works
        if locked {
            locked = false;
            let _ = fullscreen::set(window, FullscreenType::Desktop);
        }
    }
    mouse.show_cursor(!on);
    // Whether the window really runs at such a rate now (the display can refuse the mode)
    if locked {
        window.display_mode().ok().and_then(|m| display::refresh_factor(m.refresh_rate)).unwrap_or(0)
    } else {
        0
    }
}

/// The glyph set of the controller at a device index: SDL's type, then the name.
fn pad_kind(index: u32, name: &str) -> PadKind {
    let kind = PadKind::detect(sdl_type_for_index(index), name);
    println!("Controller type: {} ({})", kind.name(), name);
    kind
}

/// A controller that is connected and not `skip` (the one that was just unplugged), with its glyph set.
fn open_controller(mgr: &sdl2::GameControllerSubsystem, skip: Option<u32>) -> Option<(GameController, PadKind)> {
    (0..mgr.num_joysticks().unwrap_or(0)).filter(|&id| mgr.is_game_controller(id)).find_map(|id| {
        let c = mgr.open(id).map_err(|e| eprintln!("giana-app: could not open controller {id}: {e}")).ok()?;
        (Some(c.instance_id()) != skip).then(|| {
            let kind = pad_kind(id, &c.name());
            (c, kind)
        })
    })
}

/// Write the scores; when it fails the player sees a notice in the menu.
fn save_scores(scores: &Scores, module: &str, open: &mut Option<Menu>) {
    if let Some(path) = scores_path(module) {
        if let Err(e) = scores.save(&path) {
            eprintln!("giana-app: could not save the scores to {}: {}", path.display(), e);
            if let Some(m) = open.as_mut() {
                m.notice = Some("COULD NOT SAVE THE SCORES".to_string());
            }
        }
    }
}

fn save_settings(settings: &Settings, open: &mut Option<Menu>) {
    if let Some(path) = settings_path() {
        if let Err(e) = settings.save(&path) {
            eprintln!("giana-app: could not save the settings to {}: {}", path.display(), e);
            if let Some(m) = open.as_mut() {
                m.notice = Some("COULD NOT SAVE THE SETTINGS".to_string());
            }
        }
    }
}

/// Looks at the slots of the suspended games of `module` (its data must be installed), one player first. A file that does
/// not fit is deleted and the menu says so.
fn look_at_suspended(module: &str, open: &mut Option<Menu>) -> Vec<suspend::Info> {
    let (found, rejected) = suspend::look(module, &suspend::Identity::current(module));
    for why in rejected {
        eprintln!("giana-app: saved game removed: {}", why.notice());
        // a notice that is already there (a module that could not be loaded) is more important
        if let Some(m) = open.as_mut().filter(|m| m.notice.is_none()) {
            m.notice = Some(why.notice().to_string());
        }
    }
    found
}

/// Menu steps that the main loop carries out at its next logic tick.
#[derive(Default)]
struct Pending {
    start: Option<GameMode>,
    /// `CONTINUE`: take the suspended game of that many players
    resume_suspended: Option<u8>,
    host: Option<NetMode>,
    join: Option<String>,
    search: bool,
    cancel_join: bool,
    options: Vec<OptionChange>,
    update: bool,
    stop_network: bool,
    new_score: Option<giana_app::scores::Entry>,
    to_title: bool,
    /// CHECK FOR UPDATES
    check_update: bool,
    /// RESTART STAGE: the next logic step carries the request (`ControllerInput::restart_stage`)
    restart_stage: bool,
    /// RESTART GAME: a new game of the kind that runs
    restart_game: bool,
    quit: bool,
    /// `ADD ROM MODULE...`: ask for a file
    add_module: bool,
    /// `ADD 30A PREVIEW...`: ask for the preview's disk
    add_c30: bool,
    /// play this ROM module (its id, empty for the original game): save the choice and start again
    play_module: Option<String>,
    remove_module: Option<String>,
    /// `F` / `Y` on a module: favorite on or off (module ids)
    favorite_modules: Vec<String>,
    /// the next order of the modules page
    sort_modules: bool,
    /// `PRESENTATION` on the options page asked for the disk image (AUTHENTIC needs a file older data folders lack)
    authentic_data: bool,
}

/// Carry out what a menu step asks for.
fn apply_outcome(outcome: Outcome, open: &mut Option<Menu>, pending: &mut Pending, bindings: &Bindings) {
    match outcome {
        Outcome::None => {}
        Outcome::StartGame(mode) => {
            pending.start = Some(mode);
            *open = None;
        }
        Outcome::Continue(players) => pending.resume_suspended = Some(players),
        Outcome::Resume => *open = None,
        Outcome::RestartStage => {
            pending.restart_stage = true;
            *open = None;
        }
        Outcome::RestartGame => {
            pending.restart_game = true;
            *open = None;
        }
        Outcome::QuitToTitle => {
            pending.to_title = true;
            *open = Some(Menu::main());
        }
        Outcome::QuitApp => pending.quit = true,
        Outcome::Host(mode) => pending.host = Some(mode),
        Outcome::Search => pending.search = true,
        Outcome::Join(addr) => pending.join = Some(addr),
        Outcome::StopNetwork => pending.stop_network = true,
        Outcome::CancelJoin => pending.cancel_join = true,
        Outcome::Option(change) => pending.options.push(change),
        Outcome::Update => pending.update = true,
        Outcome::CheckUpdate => pending.check_update = true,
        Outcome::ModuleAdd => pending.add_module = true,
        Outcome::C30Add => pending.add_c30 = true,
        Outcome::ModulePlay(id) => pending.play_module = Some(id),
        Outcome::ModuleRemove(id) => pending.remove_module = Some(id),
        Outcome::ModuleFavorite(id) => pending.favorite_modules.push(id),
        Outcome::ModuleSort => pending.sort_modules = true,
        Outcome::AuthenticData => pending.authentic_data = true,
        Outcome::AddScore(entry) => pending.new_score = Some(entry),
        Outcome::Changed => {
            if let Some(path) = config_path() {
                if let Err(e) = bindings.save(&path) {
                    eprintln!("giana-app: could not save the controls to {}: {}", path.display(), e);
                    if let Some(m) = open.as_mut() {
                        m.notice = Some("COULD NOT SAVE THE CONTROLS".to_string());
                    }
                }
            }
        }
    }
}

/// A menu step with its sound: a cursor move only sounds when the cursor (or a value) moved, confirm and back always.
fn menu_step(m: &mut Menu, nav: Nav, bindings: &mut Bindings, sound: &mut MenuSounds) -> Outcome {
    let before = (m.page, m.cursor, m.slot, m.name.len(), m.result_hold);
    let outcome = m.step(nav, bindings);
    let after = (m.page, m.cursor, m.slot, m.name.len(), m.result_hold);
    match cue_for(nav) {
        // keys that the result page ignores for a while make no sound either
        Some(_) if m.page == menu::Page::Result && m.result_hold > 0 => {}
        Some(Cue::Move) if before == after && outcome == Outcome::None => {}
        Some(cue) => sound.cue(cue),
        None => {}
    }
    outcome
}

/// Where the sound comes from
#[derive(Clone, Copy, PartialEq, Eq)]
enum SoundSource {
    /// the title tune and the menu sounds
    Title,
    /// the game is paused: only the menu sounds
    Paused,
    /// the sound driver of the running game
    Game,
}

fn player_name(player: u8) -> &'static str {
    if player == 0 {
        "GIANA"
    } else {
        "MARIA"
    }
}

/// What a player reached in a game, for the result.
fn standing(g: &GameState) -> Standing {
    Standing { name: player_name(g.player).to_string(), score: score_value(g.score_bcd), stage: g.stage }
}

/// The result of two players who played at the same time, one game each.
fn same_time_result(rule: Winner, mine: &GameState, other: &GameState) -> MatchResult {
    let mut players = [standing(mine), standing(other)];
    // Giana is always the first
    if mine.player != 0 {
        players.reverse();
    }
    decide(rule, players)
}

/// The result of one game with two players that take turns.
fn turns_result(rule: Winner, game: &GameState) -> MatchResult {
    let mut r = game_results(game).into_iter().map(|(name, score, stage)| Standing { name, score, stage });
    decide(rule, [r.next().unwrap(), r.next().unwrap()])
}

/// What both players reached: who, score, stage. The player whose turn it is has the live values, the other one the saved ones.
fn game_results(game: &GameState) -> Vec<(String, u32, u32)> {
    let p = game.player as usize;
    (0..2)
        .map(|i| {
            let name = player_name(i as u8).to_string();
            if i == p {
                (name, score_value(game.score_bcd), game.stage)
            } else {
                let s = &game.player_save;
                (name, score_value([s[i], s[2 + i], s[4 + i]]), s[8 + i] as u32)
            }
        })
        .collect()
}

/// A digit, dot or colon for the address on the join page.
fn address_char(key: Keycode) -> Option<char> {
    let name = key.name();
    let last = name.strip_prefix("Keypad ").unwrap_or(&name);
    (last.len() == 1).then(|| last.chars().next().unwrap()).filter(|c| c.is_ascii_digit() || *c == '.' || *c == ':')
}

/// The modules for the menu.
fn module_infos(store: Option<&Store>, data_dir: &std::path::Path, settings: &Settings) -> Vec<ModuleInfo> {
    let Some(store) = store else { return Vec::new() };
    let mut list = store.list(Some(data_dir));
    modules::order(&mut list, settings.module_sort, &settings.favorites, &settings.last_played);
    list.iter()
        .map(|i| {
            let info = ModuleInfo::new(&i.id, &i.meta.name, &i.meta.author, &i.meta.version, &i.meta.description, i.code_changes.unwrap_or(0) > 0);
            if i.is_c30() {
                info.as_c30()
            } else {
                info
            }
        })
        .collect()
}

/// Adds a file to the modules. The menu shows the module, or says in plain words why it could not be added.
fn add_module_file(store: Option<&Store>, data_dir: &std::path::Path, file: &std::path::Path, settings: &Settings, open: &mut Option<Menu>, infos: &mut Vec<ModuleInfo>, c30_only: bool) {
    let Some(store) = store else {
        if let Some(m) = open.as_mut() {
            m.module_added(None, Some("there is no folder for the modules".to_string()));
        }
        return;
    };
    let added = if c30_only { store.add_c30(file) } else { store.add(file, data_dir) };
    match added {
        Ok(added) => {
            println!("ROM module added: {} ({})", added.meta.name, added.id);
            *infos = module_infos(Some(store), data_dir, settings);
            if let Some(m) = open.as_mut() {
                let active = m.active_module.clone();
                m.set_modules(infos, &active);
                m.module_added(Some(&added.id), None);
            }
        }
        Err(e) => {
            eprintln!("giana-app: could not add {}: {e}", file.display());
            if let Some(m) = open.as_mut() {
                m.module_added(None, Some(e));
            }
        }
    }
}

/// `--list-modules`
/// `--add-module FILE`: checks the module (or turns a hack's disk image into one) against the game data and stores it.
fn add_module_command(file: &std::path::Path, data: Option<&std::path::Path>) {
    let Some(store) = Store::default_location() else {
        eprintln!("giana-app: there is no folder for the modules.");
        std::process::exit(1);
    };
    let Some(data_dir) = firstrun::locate(data) else {
        eprintln!("giana-app: the game data is not there yet: import your .g64 or .d64 first (giana-app --import FILE).");
        std::process::exit(1);
    };
    match store.add(file, &data_dir) {
        Ok(m) => println!("Added ROM module {} ({})", m.meta.name, m.id),
        Err(e) => {
            eprintln!("giana-app: {}: {e}", file.display());
            std::process::exit(1);
        }
    }
}

fn list_modules(data: Option<&std::path::Path>) {
    let Some(store) = Store::default_location() else {
        eprintln!("giana-app: there is no folder for the modules.");
        std::process::exit(1);
    };
    let data_dir = firstrun::locate(data);
    let list = store.list(data_dir.as_deref());
    println!("ROM modules in {}:", store.dir().display());
    if list.is_empty() {
        println!("  none. Add one with: giana-app FILE.grom");
    }
    for m in list {
        let notes = match m.code_changes {
            Some(n) if n > 0 => "  (changes game code)",
            _ => "",
        };
        let kind = match m.kind_text() {
            k if k.is_empty() => String::new(),
            k => format!("  ({k})"),
        };
        let version = if m.meta.version.is_empty() { String::new() } else { format!("  V{}", m.meta.version) };
        println!("  {}  {}{version}  by {}{notes}{kind}", m.id, m.meta.name, m.meta.author);
    }
}

/// `--make-module`
fn make_module_command(m: cli::MakeModule) {
    let fail = |text: String| -> ! {
        eprintln!("giana-app: {text}");
        std::process::exit(1);
    };
    let Some(data_dir) = firstrun::locate(m.data.as_deref()) else {
        fail("a module is made against your original game data, which was not found. Start the game once to extract it, or give the folder with --data DIR.".into());
    };
    let base = modules::Base::read(&data_dir).unwrap_or_else(|e| fail(e));
    let meta = giana_module::Meta::new(&m.name, &m.author, &m.version, &m.description);
    let (module, applied) = modules::make_module(&base, &m.input, m.title.as_deref(), meta).unwrap_or_else(|e| fail(e));
    let bytes = module.write();
    if let Err(e) = std::fs::write(&m.out, &bytes) {
        fail(format!("cannot write {}: {e}", m.out.display()));
    }
    println!("ROM module '{}' ({}) written to {} ({} bytes)", module.meta.name, applied.id, m.out.display(), bytes.len());
    let uncovered = applied.uncovered_code_changes();
    if applied.engine.is_some() && applied.family != giana_module::Family::Tnw1989 {
        println!(
            "It is a game of the 7A3 construction-set engine, with {} stage, monster and treasure room files from the disk. \
             The port plays it with its native version of that engine.",
            applied.files.len()
        );
    } else if applied.code_changes.is_empty() {
        println!("It changes game data only.");
    } else if uncovered.is_empty() {
        println!("It changes game code the way {} hacks do; the port supports that family, so it plays as intended.", applied.family.name());
    } else {
        let total: usize = uncovered.iter().map(|c| c.1).sum();
        println!("It changes game CODE: {} range(s), {total} bytes. The port runs its own version of the code, so these changes have no effect and the module may not play as intended:", uncovered.len());
        for (start, len) in uncovered.iter().take(12) {
            println!("  ${start:04X}..${:04X} ({len} bytes)", start + len - 1);
        }
        if uncovered.len() > 12 {
            println!("  ... and {} more", uncovered.len() - 12);
        }
    }
    println!("Add it with: giana-app {}", m.out.display());
}

fn main() {
    let command = cli::parse(std::env::args().skip(1)).unwrap_or_else(|message| {
        eprintln!("giana-app: {message}\nTry 'giana-app --help'.");
        std::process::exit(2);
    });
    match command {
        Command::Help => println!("{}", cli::HELP),
        Command::Version => println!("{}", cli::version_text()),
        Command::ListModules(data) => list_modules(data.as_deref()),
        Command::AddModule(file, data) => add_module_command(&file, data.as_deref()),
        Command::MakeModule(m) => make_module_command(m),
        Command::CheckUpdate => {
            let (text, ok) = giana_app::update::check_report();
            println!("{text}");
            std::process::exit(if ok { 0 } else { 1 });
        }
        Command::Import(file, data) => {
            let Some(dest) = firstrun::destination(data.as_deref()) else {
                eprintln!("giana-app: there is no folder for the game data. Give one with --data DIR.");
                std::process::exit(1);
            };
            match firstrun::try_import_file(&file, &dest) {
                Ok(()) => println!("Game data extracted to {}. You can start the game now.", dest.display()),
                Err(e) => {
                    eprintln!("giana-app: {}", e.plain());
                    std::process::exit(1);
                }
            }
        }
        Command::Run(options) => {
            // Started from Finder or the Windows Explorer there is no console: an error must not just close the game
            let default_hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                default_hook(info);
                // macOS shows windows only from the main thread; other threads' panics go to the console only
                if std::thread::current().name() == Some("main") {
                    report_fatal(&format!("The game stopped because of an internal error:\n{info}"));
                }
            }));
            if let Err(e) = run(options) {
                eprintln!("giana-app: {e}");
                report_fatal(&e.to_string());
                std::process::exit(1);
            }
        }
    }
}

/// The first-start page: asks for the disk image until the data is extracted. False when the window was closed first.
fn first_run_page<C>(
    canvas: &mut Canvas<Window>,
    presenter: &mut Presenter<'_, C>,
    events: &mut sdl2::EventPump,
    video: &sdl2::VideoSubsystem,
    settings: &Settings,
    dest: std::path::PathBuf,
    open: Option<std::path::PathBuf>,
) -> Result<bool, Box<dyn std::error::Error>>
where
    Canvas<Window>: Sized,
    C: 'static,
    Window: sdl2::render::RenderTarget<Context = C>,
{
    let mut setup = firstrun::Setup::new(dest);
    // a file given on the command line (Open with, dragged onto the program) is imported right away
    if let Some(file) = open {
        setup.drop_file(&file.display().to_string());
    }
    let text = video.text_input();
    text.start();
    let clipboard = video.clipboard();
    let started = Instant::now();
    let mut fb = Framebuffer::new();
    let mut tick = 0u32;
    let done = 'page: loop {
        let mut choose = false;
        for event in events.poll_iter() {
            match event {
                Event::Quit { .. } => break 'page false,
                Event::RenderDeviceReset { .. } => presenter.reset_textures(),
                Event::DropFile { filename, .. } => setup.drop_file(&filename),
                Event::DropText { filename, .. } => setup.drop_file(&filename),
                Event::TextInput { text, .. } => setup.type_text(&text),
                Event::KeyDown { keycode: Some(k), keymod, .. } => match k {
                    Keycode::Backspace => setup.backspace(),
                    Keycode::Up => setup.move_cursor(false),
                    Keycode::Down | Keycode::Tab => setup.move_cursor(true),
                    Keycode::Return | Keycode::KpEnter => {
                        match setup.activate() {
                            firstrun::Action::Quit => break 'page false,
                            firstrun::Action::ChooseFile => choose = true,
                            firstrun::Action::None => {}
                        }
                    }
                    Keycode::Escape => break 'page false,
                    Keycode::V if keymod.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD | Mod::LGUIMOD | Mod::RGUIMOD) => {
                        if let Ok(t) = clipboard.clipboard_text() {
                            setup.type_text(t.lines().next().unwrap_or(""));
                        }
                    }
                    Keycode::Insert if keymod.intersects(Mod::LSHIFTMOD | Mod::RSHIFTMOD) => {
                        if let Ok(t) = clipboard.clipboard_text() {
                            setup.type_text(t.lines().next().unwrap_or(""));
                        }
                    }
                    Keycode::F11 => {
                        let on = !fullscreen::is_on(canvas.window());
                        let _ = fullscreen::set(canvas.window_mut(), if on { FullscreenType::Desktop } else { FullscreenType::Off });
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        if choose {
            // the dialog must run on this (main) thread; it blocks the window while it is open
            text.stop();
            let file = firstrun::choose_file(firstrun::FileKind::DiskImage);
            text.start();
            setup.picked(file);
            // keys and clicks from while the dialog was open are not meant for this page
            events.pump_events();
            for e in events.poll_iter() {
                if let Event::DropFile { filename, .. } = e {
                    setup.drop_file(&filename);
                }
            }
        }
        if setup.poll() {
            break true;
        }
        firstrun::draw(&mut fb, &setup, tick, (started.elapsed().as_millis() / 400) as usize & 1);
        tick = tick.wrapping_add(1);
        let size = canvas.output_size().unwrap_or((WIDTH as u32, HEIGHT as u32));
        presenter.crt = settings.crt;
        presenter.show(canvas, present::layout(settings.scaling, false, size), |p| p.upload(&fb))?;
        canvas.present();
        std::thread::sleep(Duration::from_millis(8));
    };
    text.stop();
    Ok(done)
}

/// How the AUTHENTIC presentation ended.
enum AuthenticExit {
    Quit,
    /// back to the modern presentation (chosen in the overlay)
    ToModern,
    /// the program could not be started or stopped on something the slice cannot do
    Failed(String),
}

/// `PRESENTATION: AUTHENTIC`: runs the original program (see `giana_app::authentic`) in its own loop until the player leaves
/// it. The picture is whole pixels with the border, 50 Hz; the only thing of this app on top is the settings overlay (F1, F10 or
/// the controller's Back button), which stands over the paused picture.
#[allow(clippy::too_many_arguments)]
fn run_authentic<C>(
    canvas: &mut Canvas<Window>,
    presenter: &mut Presenter<'_, C>,
    event_pump: &mut sdl2::EventPump,
    video: &sdl2::VideoSubsystem,
    mouse: &MouseUtil,
    settings: &mut Settings,
    bindings: &mut Bindings,
    input_state: &mut InputState,
    audio: &mut Option<sdl2::audio::AudioDevice<SidAudioCallback>>,
    lock_factor: &mut u32,
    data_dir: &std::path::Path,
    pad_name: Option<String>,
    started: Instant,
) -> Result<AuthenticExit, Box<dyn std::error::Error>>
where
    Window: sdl2::render::RenderTarget<Context = C>,
    C: 'static,
{
    let mut run = match AuthenticRun::new(data_dir, authentic::scores_path()) {
        Ok(r) => r,
        Err(e) => return Ok(AuthenticExit::Failed(e)),
    };
    let mut held = Held::default();
    let mut fb = Framebuffer::new();
    let no_scores = Scores::default();
    let mut menu_sound = MenuSounds::new();
    menu_sound.set_mode(menu_sound_off());
    // the picture of the machine runs at the PAL rate; a display locked to 50 Hz gets 20 ms steps
    const LOGIC_STEP: Duration = Duration::from_micros(19950);
    const LOCKED_STEP: Duration = Duration::from_micros(20000);
    const LOCKED_SLACK: Duration = Duration::from_micros(2000);
    let mut last = Instant::now();
    let mut accumulator = Duration::ZERO;
    let mut pending = Pending::default();
    println!("AUTHENTIC presentation: the original program runs from its title program");
    loop {
        let frame_start = Instant::now();
        accumulator += frame_start.duration_since(last);
        last = frame_start;
        let (step, slack) = if *lock_factor > 0 { (LOCKED_STEP, LOCKED_SLACK.min(LOCKED_STEP / *lock_factor / 4)) } else { (LOGIC_STEP, Duration::ZERO) };
        accumulator = accumulator.min(Duration::from_millis(100));

        if let Some(m) = run.overlay.as_mut() {
            m.settings = settings.clone();
            m.authentic = AuthenticAvail::Ready;
        }
        for event in event_pump.poll_iter() {
            match event {
                Event::Quit { .. } => return Ok(AuthenticExit::Quit),
                Event::RenderDeviceReset { .. } => presenter.reset_textures(),
                Event::Window { win_event: WindowEvent::FocusLost, .. } => {
                    held.clear();
                    if run.overlay.is_none() {
                        run.overlay = Some(Menu::pause());
                    }
                }
                Event::KeyDown { keycode: Some(k), keymod, repeat: false, .. }
                    if k == Keycode::F11 || (k == Keycode::Return && keymod.intersects(Mod::LALTMOD | Mod::RALTMOD)) =>
                {
                    pending.options.push(OptionChange::Fullscreen);
                }
                Event::KeyDown { keycode: Some(k), repeat, .. } => {
                    input_state.key_used();
                    match run.overlay.as_mut() {
                        Some(m) if m.capturing => {
                            if !repeat {
                                let outcome = if k == Keycode::Escape { m.step(Nav::Back, bindings) } else { m.capture_key(k, bindings) };
                                apply_authentic_outcome(outcome, &mut run, &mut pending, bindings);
                            }
                        }
                        Some(m) => {
                            if let Some(nav) = nav_for_key(k, repeat) {
                                let outcome = menu_step(m, nav, bindings, &mut menu_sound);
                                apply_authentic_outcome(outcome, &mut run, &mut pending, bindings);
                            }
                        }
                        None => {
                            // F1 is the C64 key where the program asks for it ("PRESS F1 TO SAVE HIGHSCORES"); F10 always opens the overlay
                            if (k == Keycode::F1 && !run.f1_is_for_the_program()) || k == Keycode::F10 {
                                if !repeat {
                                    run.overlay = Some(Menu::pause());
                                    held.clear();
                                }
                            } else if !repeat {
                                held.press(Source::Key(k));
                            }
                        }
                    }
                }
                Event::KeyUp { keycode: Some(k), .. } => held.release(Source::Key(k)),
                Event::ControllerButtonDown { button, .. } => {
                    input_state.pad_used();
                    match run.overlay.as_mut() {
                        Some(m) if m.capturing => {
                            let outcome = if button == Button::Start { m.step(Nav::Back, bindings) } else { m.capture_pad(PadInput::Button(button), bindings) };
                            apply_authentic_outcome(outcome, &mut run, &mut pending, bindings);
                        }
                        Some(m) => {
                            if let Some(nav) = nav_for_button(button) {
                                let outcome = menu_step(m, nav, bindings, &mut menu_sound);
                                apply_authentic_outcome(outcome, &mut run, &mut pending, bindings);
                            }
                        }
                        None if button == Button::Back => {
                            run.overlay = Some(Menu::pause());
                            held.clear();
                        }
                        None => held.press(Source::Pad(PadInput::Button(button))),
                    }
                }
                Event::ControllerButtonUp { button, .. } => held.release(Source::Pad(PadInput::Button(button))),
                Event::ControllerAxisMotion { axis, value, .. } => {
                    if value.unsigned_abs() > 16000 {
                        input_state.pad_used();
                    }
                    if let Some(pressed) = held.axis(axis, value) {
                        if let Some(m) = run.overlay.as_mut() {
                            let outcome = if m.capturing {
                                m.capture_pad(pressed, bindings)
                            } else if let Some(nav) = nav_for_stick(pressed) {
                                menu_step(m, nav, bindings, &mut menu_sound)
                            } else {
                                Outcome::None
                            };
                            apply_authentic_outcome(outcome, &mut run, &mut pending, bindings);
                        }
                    }
                }
                _ => {}
            }
        }
        // what the overlay asked for
        for change in std::mem::take(&mut pending.options) {
            match change {
                OptionChange::Fullscreen => {
                    settings.fullscreen = !settings.fullscreen;
                    *lock_factor = apply_fullscreen(canvas, video, mouse, settings.fullscreen, settings.display_50);
                }
                OptionChange::VolumeDown | OptionChange::VolumeUp => settings.change_volume(change == OptionChange::VolumeUp),
                OptionChange::MusicDown | OptionChange::MusicUp => settings.change_music(change == OptionChange::MusicUp),
                OptionChange::EffectsDown | OptionChange::EffectsUp => settings.change_effects(change == OptionChange::EffectsUp),
                OptionChange::MenuSounds(forward) => settings.menu_sounds = settings.menu_sounds.next(forward),
                OptionChange::Scaling(forward) => settings.scaling = settings.scaling.next(forward),
                OptionChange::Widescreen(forward) => settings.widescreen = settings.widescreen.next(forward),
                OptionChange::SmoothMotion => settings.enhancements.toggle_smooth_motion(),
                OptionChange::Winner => settings.winner = settings.winner.other(),
                OptionChange::Display50 => {
                    settings.display_50 = !settings.display_50;
                    if settings.fullscreen {
                        *lock_factor = apply_fullscreen(canvas, video, mouse, true, settings.display_50);
                    }
                }
                OptionChange::UpdateCheck => settings.update_check = !settings.update_check,
                OptionChange::Presentation => settings.presentation = settings.presentation.next(),
                OptionChange::Crt => settings.crt = !settings.crt,
            }
            if let Some(d) = audio.as_mut() {
                apply_gains(&mut d.lock().mixer, settings);
            }
            if let Some(path) = settings_path() {
                let _ = settings.save(&path);
            }
        }
        if settings.presentation == Presentation::Modern {
            return Ok(AuthenticExit::ToModern);
        }
        if std::mem::take(&mut pending.to_title) {
            if let Err(e) = run.restart() {
                return Ok(AuthenticExit::Failed(e));
            }
        }

        // machine steps (paused while the overlay is open)
        let mut steps = 0;
        while run.overlay.is_none() && accumulator + slack >= step && steps < 5 {
            accumulator = accumulator.saturating_sub(step);
            steps += 1;
            if let Err(e) = run.frame(&held, bindings) {
                return Ok(AuthenticExit::Failed(e));
            }
            if let Some(dev) = audio.as_mut() {
                let mut d = dev.lock();
                d.mixer.split = false;
                d.mixer.main.live_regs = Some(run.sid());
                d.mixer.main.queue_timed_writes(run.take_sid_writes());
            }
        }
        if run.overlay.is_some() {
            accumulator = Duration::ZERO;
            if let Some(dev) = audio.as_mut() {
                let mut d = dev.lock();
                d.mixer.split = false;
                d.mixer.main.live_regs = Some([0; 25]);
            }
        }

        run.draw(&mut fb);
        let window_size = canvas.output_size().unwrap_or((WIDTH as u32, HEIGHT as u32));
        let layout = present::layout(giana_app::settings::Scaling::Whole, false, window_size);
        if let Some(m) = &run.overlay {
            let nudge = (started.elapsed().as_millis() / 400) as usize & 1;
            let ctx = DrawCtx { bindings, pad_name: pad_name.as_deref(), scores: &no_scores, input: *input_state, nudge, view: ui::View::new(false) };
            menu_draw::draw_over(&mut fb, m, &ctx);
        }
        presenter.crt = settings.crt;
        presenter.show(canvas, layout, |p| p.upload(&fb))?;
        canvas.present();
        if frame_start.elapsed() < Duration::from_millis(1) && accumulator + slack < step {
            std::thread::sleep(step.saturating_sub(accumulator).min(Duration::from_millis(1)));
        }
    }
}

/// How the 30th Anniversary preview ended.
enum C30Exit {
    Quit,
    /// `QUIT TO TITLE` in the overlay: back to the main menu
    ToMenu,
    /// the game reached a part that has no native port yet (its address)
    NotDone(u16),
    /// the disk could not be read, or the native game stopped on an error
    Failed(String),
}

/// The 30th Anniversary preview (engine family C, see `giana_app::c30`) in its own loop: 50 Hz, the picture with the
/// border, its SID registers to the sound device, the app's overlay (Escape, F1, F10, the controller's Back or Start) as
/// the pause menu over the paused picture. SMOOTH MOTION as in the original game's loop: on a display that is not a
/// multiple of 50 Hz, without the 50 Hz lock and with the overlay closed, the picture between the last two frames.
/// Widescreen and the network are not used by this engine.
#[allow(clippy::too_many_arguments)]
fn run_c30<C>(
    canvas: &mut Canvas<Window>,
    presenter: &mut Presenter<'_, C>,
    event_pump: &mut sdl2::EventPump,
    video: &sdl2::VideoSubsystem,
    mouse: &MouseUtil,
    settings: &mut Settings,
    bindings: &mut Bindings,
    input_state: &mut InputState,
    audio: &mut Option<sdl2::audio::AudioDevice<SidAudioCallback>>,
    lock_factor: &mut u32,
    disk: &std::path::Path,
    pad_name: Option<String>,
    started: Instant,
) -> Result<C30Exit, Box<dyn std::error::Error>>
where
    Window: sdl2::render::RenderTarget<Context = C>,
    C: 'static,
{
    let mut run = match C30Run::from_file(disk, c30::scores_path()) {
        Ok(r) => r,
        Err(e) => return Ok(C30Exit::Failed(e)),
    };
    let mut held = Held::default();
    let mut typed: Vec<u8> = Vec::new();
    let mut fb = Framebuffer::new();
    let no_scores = Scores::default();
    let mut menu_sound = MenuSounds::new();
    menu_sound.set_mode(menu_sound_off());
    const LOGIC_STEP: Duration = Duration::from_micros(19950);
    const LOCKED_STEP: Duration = Duration::from_micros(20000);
    const LOCKED_SLACK: Duration = Duration::from_micros(2000);
    let mut last = Instant::now();
    let mut accumulator = Duration::ZERO;
    let mut pending = Pending::default();
    let mut display_hz = canvas.window().display_mode().map_or(0, |m| m.refresh_rate);
    let mut display_hz_checked = Instant::now();
    println!("30th Anniversary preview: {}", disk.display());
    let open_overlay = |run: &mut C30Run, held: &mut Held| {
        run.overlay = Some(Menu::pause());
        held.clear();
    };
    loop {
        let frame_start = Instant::now();
        accumulator += frame_start.duration_since(last);
        last = frame_start;
        let (step, slack) = if *lock_factor > 0 { (LOCKED_STEP, LOCKED_SLACK.min(LOCKED_STEP / *lock_factor / 4)) } else { (LOGIC_STEP, Duration::ZERO) };
        accumulator = accumulator.min(Duration::from_millis(100));

        if let Some(m) = run.overlay.as_mut() {
            m.settings = settings.clone();
        }
        for event in event_pump.poll_iter() {
            match event {
                Event::Quit { .. } => return Ok(C30Exit::Quit),
                Event::RenderDeviceReset { .. } => presenter.reset_textures(),
                Event::Window { win_event: WindowEvent::FocusLost, .. } => {
                    if run.overlay.is_none() {
                        open_overlay(&mut run, &mut held);
                    }
                }
                Event::KeyDown { keycode: Some(k), keymod, repeat: false, .. }
                    if k == Keycode::F11 || (k == Keycode::Return && keymod.intersects(Mod::LALTMOD | Mod::RALTMOD)) =>
                {
                    pending.options.push(OptionChange::Fullscreen);
                }
                Event::KeyDown { keycode: Some(k), repeat, .. } => {
                    input_state.key_used();
                    match run.overlay.as_mut() {
                        Some(m) if m.capturing => {
                            if !repeat {
                                let outcome = if k == Keycode::Escape { m.step(Nav::Back, bindings) } else { m.capture_key(k, bindings) };
                                apply_c30_outcome(outcome, &mut run, &mut pending, bindings);
                            }
                        }
                        Some(m) => {
                            if let Some(nav) = nav_for_key(k, repeat) {
                                let outcome = menu_step(m, nav, bindings, &mut menu_sound);
                                apply_c30_outcome(outcome, &mut run, &mut pending, bindings);
                            }
                        }
                        None if matches!(k, Keycode::Escape | Keycode::F1 | Keycode::F10) => {
                            if !repeat {
                                open_overlay(&mut run, &mut held);
                            }
                        }
                        None => {
                            // the name entry of the high scores reads typed characters; keys held count as well
                            if let Some(c) = c30::petscii_for(k) {
                                typed.push(c);
                            }
                            if !repeat {
                                held.press(Source::Key(k));
                            }
                        }
                    }
                }
                Event::KeyUp { keycode: Some(k), .. } => held.release(Source::Key(k)),
                Event::ControllerButtonDown { button, .. } => {
                    input_state.pad_used();
                    match run.overlay.as_mut() {
                        Some(m) if m.capturing => {
                            let outcome = if button == Button::Start { m.step(Nav::Back, bindings) } else { m.capture_pad(PadInput::Button(button), bindings) };
                            apply_c30_outcome(outcome, &mut run, &mut pending, bindings);
                        }
                        Some(m) => {
                            if let Some(nav) = nav_for_button(button) {
                                let outcome = menu_step(m, nav, bindings, &mut menu_sound);
                                apply_c30_outcome(outcome, &mut run, &mut pending, bindings);
                            }
                        }
                        None if button == Button::Back || button == Button::Start => open_overlay(&mut run, &mut held),
                        None => held.press(Source::Pad(PadInput::Button(button))),
                    }
                }
                Event::ControllerButtonUp { button, .. } => held.release(Source::Pad(PadInput::Button(button))),
                Event::ControllerAxisMotion { axis, value, .. } => {
                    if value.unsigned_abs() > 16000 {
                        input_state.pad_used();
                    }
                    if let Some(pressed) = held.axis(axis, value) {
                        if let Some(m) = run.overlay.as_mut() {
                            let outcome = if m.capturing {
                                m.capture_pad(pressed, bindings)
                            } else if let Some(nav) = nav_for_stick(pressed) {
                                menu_step(m, nav, bindings, &mut menu_sound)
                            } else {
                                Outcome::None
                            };
                            apply_c30_outcome(outcome, &mut run, &mut pending, bindings);
                        }
                    }
                }
                _ => {}
            }
        }
        // what the overlay asked for: the settings this engine uses (widescreen, style and the
        // two-player rules belong to the original game and are left as they are)
        for change in std::mem::take(&mut pending.options) {
            match change {
                OptionChange::Fullscreen => {
                    settings.fullscreen = !settings.fullscreen;
                    *lock_factor = apply_fullscreen(canvas, video, mouse, settings.fullscreen, settings.display_50);
                }
                OptionChange::VolumeDown | OptionChange::VolumeUp => settings.change_volume(change == OptionChange::VolumeUp),
                OptionChange::MusicDown | OptionChange::MusicUp => settings.change_music(change == OptionChange::MusicUp),
                OptionChange::EffectsDown | OptionChange::EffectsUp => settings.change_effects(change == OptionChange::EffectsUp),
                OptionChange::MenuSounds(forward) => settings.menu_sounds = settings.menu_sounds.next(forward),
                OptionChange::Scaling(forward) => settings.scaling = settings.scaling.next(forward),
                OptionChange::Display50 => {
                    settings.display_50 = !settings.display_50;
                    if settings.fullscreen {
                        *lock_factor = apply_fullscreen(canvas, video, mouse, true, settings.display_50);
                    }
                }
                OptionChange::UpdateCheck => settings.update_check = !settings.update_check,
                OptionChange::Crt => settings.crt = !settings.crt,
                OptionChange::SmoothMotion => settings.enhancements.toggle_smooth_motion(),
                OptionChange::Widescreen(_) | OptionChange::Winner | OptionChange::Presentation => {}
            }
            if let Some(d) = audio.as_mut() {
                apply_gains(&mut d.lock().mixer, settings);
            }
            if let Some(path) = settings_path() {
                let _ = settings.save(&path);
            }
        }
        if std::mem::take(&mut pending.to_title) {
            if let Some(d) = audio.as_mut() {
                d.lock().mixer.main.live_regs = Some([0; 25]);
            }
            return Ok(C30Exit::ToMenu);
        }

        // game frames (paused while the overlay is open)
        let mut steps = 0;
        while run.overlay.is_none() && accumulator + slack >= step && steps < 5 {
            accumulator = accumulator.saturating_sub(step);
            steps += 1;
            let input = c30::input_for(&held, bindings, std::mem::take(&mut typed));
            let result = run.frame(&input);
            if let Some(dev) = audio.as_mut() {
                let mut d = dev.lock();
                d.mixer.split = false;
                d.mixer.main.live_regs = Some(if result.is_ok() { run.sid } else { [0; 25] });
            }
            match result {
                Ok(()) => {}
                Err(c30::Stop::NotPorted(addr)) => return Ok(C30Exit::NotDone(addr)),
                Err(c30::Stop::Failed(e)) => return Ok(C30Exit::Failed(e)),
            }
        }
        if run.overlay.is_some() {
            accumulator = Duration::ZERO;
            typed.clear();
            if let Some(dev) = audio.as_mut() {
                let mut d = dev.lock();
                d.mixer.split = false;
                d.mixer.main.live_regs = Some([0; 25]);
            }
        }

        if display_hz_checked.elapsed() > Duration::from_secs(1) {
            display_hz_checked = Instant::now();
            display_hz = canvas.window().display_mode().map_or(0, |m| m.refresh_rate);
        }
        // SMOOTH MOTION on a display that is not a multiple of 50 Hz: the picture between the last two frames
        let smooth = run.overlay.is_none() && *lock_factor == 0 && display::is_odd_rate(display_hz) && settings.enhancements.smooth_motion();
        if !(smooth && run.render_between(accumulator.as_secs_f64() / step.as_secs_f64(), &mut fb)) {
            fb.pixels.copy_from_slice(&run.fb.pixels);
        }
        let window_size = canvas.output_size().unwrap_or((WIDTH as u32, HEIGHT as u32));
        let layout = present::layout(settings.scaling, false, window_size);
        if let Some(m) = &run.overlay {
            let nudge = (started.elapsed().as_millis() / 400) as usize & 1;
            let ctx = DrawCtx { bindings, pad_name: pad_name.as_deref(), scores: &no_scores, input: *input_state, nudge, view: ui::View::new(layout.crops_overlays()) };
            menu_draw::draw_over(&mut fb, m, &ctx);
        }
        presenter.crt = settings.crt;
        presenter.show(canvas, layout, |p| p.upload(&fb))?;
        canvas.present();
        if frame_start.elapsed() < Duration::from_millis(1) && accumulator + slack < step {
            std::thread::sleep(step.saturating_sub(accumulator).min(Duration::from_millis(1)));
        }
    }
}

/// What a step of the preview's overlay asks for.
fn apply_c30_outcome(outcome: Outcome, run: &mut C30Run, pending: &mut Pending, bindings: &Bindings) {
    match outcome {
        Outcome::Resume => run.overlay = None,
        Outcome::QuitToTitle => {
            pending.to_title = true;
            run.overlay = None;
        }
        Outcome::Option(change) => pending.options.push(change),
        Outcome::Changed => {
            if let Some(path) = config_path() {
                if let Err(e) = bindings.save(&path) {
                    eprintln!("giana-app: could not save the controls to {}: {}", path.display(), e);
                }
            }
        }
        _ => {}
    }
}

fn menu_sound_off() -> giana_app::settings::MenuSoundMode {
    giana_app::settings::MenuSoundMode::Off
}

/// What a step of the overlay asks for.
fn apply_authentic_outcome(outcome: Outcome, run: &mut AuthenticRun, pending: &mut Pending, bindings: &Bindings) {
    match outcome {
        Outcome::Resume => run.overlay = None,
        Outcome::QuitToTitle => {
            // "QUIT TO TITLE": the computer is switched off and on again
            pending.to_title = true;
            run.overlay = None;
        }
        Outcome::Option(change) => pending.options.push(change),
        Outcome::AuthenticData => pending.authentic_data = true,
        Outcome::Changed => {
            if let Some(path) = config_path() {
                if let Err(e) = bindings.save(&path) {
                    eprintln!("giana-app: could not save the controls to {}: {}", path.display(), e);
                }
            }
        }
        _ => {}
    }
}

/// What the main loop does after AUTHENTIC.
enum AuthenticNext {
    Continue,
    Quit,
}

/// Starts AUTHENTIC: asks for the disk image first when the data folder lacks the extra file, then runs the original.
#[allow(clippy::too_many_arguments)]
fn authentic_session<C>(
    canvas: &mut Canvas<Window>,
    presenter: &mut Presenter<'_, C>,
    event_pump: &mut sdl2::EventPump,
    video: &sdl2::VideoSubsystem,
    mouse: &MouseUtil,
    settings: &mut Settings,
    bindings: &mut Bindings,
    input_state: &mut InputState,
    audio: &mut Option<sdl2::audio::AudioDevice<SidAudioCallback>>,
    lock_factor: &mut u32,
    data_dir: &std::path::Path,
    module_active: bool,
    pad_name: Option<String>,
    started: Instant,
    notice: &mut Option<String>,
) -> Result<AuthenticNext, Box<dyn std::error::Error>>
where
    Window: sdl2::render::RenderTarget<Context = C>,
    C: 'static,
{
    let leave = |settings: &mut Settings, text: &str, notice: &mut Option<String>| {
        settings.presentation = Presentation::Modern;
        if let Some(path) = settings_path() {
            let _ = settings.save(&path);
        }
        *notice = Some(text.to_string());
    };
    match authentic::availability(data_dir, module_active) {
        AuthenticAvail::Ready => {}
        AuthenticAvail::ModuleActive => {
            leave(settings, "AUTHENTIC NEEDS THE ORIGINAL GAME", notice);
            return Ok(AuthenticNext::Continue);
        }
        AuthenticAvail::NeedsData => {
            // the data folder was made before AUTHENTIC existed: reading the disk image once more adds the file
            if !first_run_page(canvas, presenter, event_pump, video, settings, data_dir.to_path_buf(), None)? || authentic::availability(data_dir, false) != AuthenticAvail::Ready {
                leave(settings, "AUTHENTIC NEEDS THE DISK IMAGE", notice);
                return Ok(AuthenticNext::Continue);
            }
        }
    }
    match run_authentic(canvas, presenter, event_pump, video, mouse, settings, bindings, input_state, audio, lock_factor, data_dir, pad_name, started)? {
        AuthenticExit::Quit => Ok(AuthenticNext::Quit),
        AuthenticExit::ToModern => Ok(AuthenticNext::Continue),
        AuthenticExit::Failed(e) => {
            eprintln!("giana-app: AUTHENTIC stopped: {e}");
            leave(settings, "AUTHENTIC STOPPED", notice);
            Ok(AuthenticNext::Continue)
        }
    }
}

/// Installs the data of a ROM module (`None` or an empty id: the original game) as the data of this process, with the
/// features of its family, and notes it as played. Used at start-up and for every switch while the game runs. Returns
/// the id that is now active (empty for the original) and a notice for the menu when the module could not be loaded
/// and the original game was loaded instead. `Err` only when not even the original data can be loaded (then nothing
/// has changed).
fn activate_module(store: Option<&Store>, wanted: Option<&str>, data_dir: &std::path::Path, settings: &mut Settings) -> Result<(String, Option<String>), String> {
    let mut notice = None;
    if let (Some(id), Some(store)) = (wanted.filter(|id| !id.is_empty()), store) {
        match store.load_selected(id, data_dir) {
            Ok((data, applied, meta)) => {
                giana_core::data::install(data);
                giana_core::features::set_construction_kit(match applied.family {
                    giana_module::Family::ConstructionKit1989 { variant: giana_module::CkVariant::Basic } => giana_core::features::ConstructionKit::Basic,
                    giana_module::Family::ConstructionKit1989 { variant: giana_module::CkVariant::Full } => giana_core::features::ConstructionKit::Full,
                    _ => giana_core::features::ConstructionKit::Off,
                });
                // family B (the 7A3 construction-set engine): the module's disk files go to engine B, `None` = original engine
                giana_core::features::set_engine_b((applied.engine.as_deref() == Some("b")).then(|| applied.files.clone()));
                // family T (TNW Giana Sisters 2): its stage files (the original stages already restored)
                giana_core::features::set_tnw((applied.engine.as_deref() == Some("t")).then(|| applied.files.clone()));
                println!("ROM module: {} ({id})", meta.name);
                // LAST PLAYED on the modules page
                settings.note_played(id, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
                if let Some(path) = settings_path() {
                    let _ = settings.save(&path);
                }
                return Ok((id.to_string(), None));
            }
            Err(e) => {
                eprintln!("giana-app: could not load the ROM module {id}: {e}");
                notice = Some("ROM MODULE COULD NOT BE LOADED".to_string());
            }
        }
    }
    firstrun::load(data_dir)?;
    // a module of an earlier run may have left its features on
    giana_core::features::set_construction_kit(giana_core::features::ConstructionKit::Off);
    giana_core::features::set_engine_b(None);
    giana_core::features::set_tnw(None);
    Ok((String::new(), notice))
}

fn run(options: Options) -> Result<(), Box<dyn std::error::Error>> {
    println!("The Great Giana Sisters {}", env!("CARGO_PKG_VERSION"));

    let sdl_context = sdl2::init().map_err(|e| startup_error("Could not start SDL", e, SDL_HINT))?;
    let video_subsystem = sdl_context.video().map_err(|e| startup_error("Could not start the video system", e, DISPLAY_HINT))?;
    let game_controller_subsystem = sdl_context.game_controller().ok();
    let audio_subsystem = sdl_context.audio().ok();
    let mouse = sdl_context.mouse();

    let mut settings = settings_path().map_or_else(Settings::default, |p| Settings::load(&p));
    // the leftover of a Windows update goes; a check for a new version runs in the background (at every start)
    giana_app::update::cleanup_old();
    let mut updater = giana_app::update::Updater::start(settings.update_check && !options.no_update_check, &settings.update_seen);

    // Check for connected gamepads
    let mut input_state = InputState::default();
    let mut active_controller = None;
    if let Some((c, kind)) = game_controller_subsystem.as_ref().and_then(|mgr| open_controller(mgr, None)) {
        println!("Connected gamepad: {}", c.name());
        input_state.pad_connected(kind);
        active_controller = Some(c);
    }
    let started = Instant::now();

    let mut window = video_subsystem
        .window("The Great Giana Sisters", fullscreen::WINDOW_SIZE.0, fullscreen::WINDOW_SIZE.1)
        .position_centered()
        .resizable()
        .build()
        .map_err(|e| startup_error("Could not open the window", e, DISPLAY_HINT))?;
    let _ = window.set_minimum_size(WIDTH as u32, HEIGHT as u32);
    // window and taskbar icon (64x64 RGBA, drawn by assets/icon/make_icon.py)
    let mut icon = include_bytes!("../../../assets/icon/window-icon.rgba").to_vec();
    if let Ok(surface) = Surface::from_data(&mut icon, 64, 64, 64 * 4, PixelFormatEnum::RGBA32) {
        window.set_icon(surface);
    }

    // Windows: Direct3D 11 rather than SDL2's first choice Direct3D 9, which loses its device on every switch of the
    // fullscreen mode. SDL falls back to the others when it is missing; SDL_RENDER_DRIVER set by the player still wins.
    #[cfg(windows)]
    if std::env::var_os("SDL_RENDER_DRIVER").is_none() {
        sdl2::hint::set("SDL_RENDER_DRIVER", "direct3d11");
    }
    // No `accelerated()`: SDL takes the best renderer it finds, also the software one on computers without a working GPU driver
    let mut canvas = window
        .into_canvas()
        .present_vsync()
        .build()
        .map_err(|e| startup_error("Could not create the renderer", e, "The graphics driver may be missing or broken. Try updating it, or set SDL_RENDER_DRIVER=software."))?;
    // Where the picture goes in the window is worked out per frame (see `present`): the scaling mode decides
    let mut lock_factor = apply_fullscreen(&mut canvas, &video_subsystem, &mouse, settings.fullscreen, settings.display_50);
    let texture_creator = canvas.texture_creator();
    let mut presenter = Presenter::new(&texture_creator).map_err(|e| startup_error("Could not create the picture buffer", e, DISPLAY_HINT))?;
    // The refresh rate of the display the window is on, for SMOOTH MOTION (0: unknown); looked up now and then
    let mut display_hz = canvas.window().display_mode().map_or(0, |m| m.refresh_rate);
    let mut display_hz_checked = Instant::now();
    // The last two game steps as the video chip drew them, for SMOOTH MOTION; `vic_steps` counts how many are valid
    let mut vic_prev = VicSnapshot::default();
    let mut vic_curr = VicSnapshot::default();
    let mut vic_steps = 0u8;

    let mut event_pump = sdl_context.event_pump().map_err(|e| startup_error("Could not read the keyboard and mouse", e, DISPLAY_HINT))?;

    // The original game data: found in a data folder, or asked for (the first start). The game itself contains none of it.
    let data_dir = match firstrun::locate(options.data.as_deref()) {
        Some(dir) => dir,
        None => {
            let dest = firstrun::destination(options.data.as_deref()).ok_or("There is no folder for the game data. Give one with --data DIR.")?;
            println!("No game data found. Asking for the disk image; the data will go to {}", dest.display());
            if !first_run_page(&mut canvas, &mut presenter, &mut event_pump, &video_subsystem, &settings, dest.clone(), options.open.clone())? {
                return Ok(());
            }
            dest
        }
    };
    // The ROM module to play: from the command line (this run only), else the one chosen in the settings. Any problem
    // plays the original game and says so in the menu.
    let store = Store::default_location();
    let mut module_notice: Option<String> = None;
    let wanted: Option<String> = {
        let mut wanted = None;
        let mut add = |file: &std::path::Path, settings: &mut Settings, remember: bool| match store.as_ref().ok_or_else(|| "there is no folder for the modules".to_string()).and_then(|s| s.add(file, &data_dir)) {
            Ok(added) => {
                println!("ROM module added: {} ({})", added.meta.name, added.id);
                if remember {
                    settings.module = added.id.clone();
                    if let Some(path) = settings_path() {
                        let _ = settings.save(&path);
                    }
                }
                Some(added.id)
            }
            Err(e) => {
                eprintln!("giana-app: could not add {}: {e}", file.display());
                module_notice = Some("ROM MODULE COULD NOT BE LOADED".to_string());
                None
            }
        };
        if let Some(file) = options.open_module.as_deref() {
            // "Open with" and a file dropped on the program: added and chosen for good
            wanted = add(file, &mut settings, true);
        } else if let Some(arg) = options.module.as_deref() {
            let path = std::path::Path::new(arg);
            if path.is_file() {
                wanted = add(path, &mut settings, false);
            } else if arg.is_empty() || arg.eq_ignore_ascii_case("original") {
                // the original game
            } else if let Some(found) = store.as_ref().and_then(|s| s.find(arg)) {
                wanted = Some(found.id);
            } else {
                eprintln!("giana-app: there is no ROM module '{arg}'. See --list-modules.");
                module_notice = Some("ROM MODULE COULD NOT BE LOADED".to_string());
            }
        } else if !settings.module.is_empty() {
            wanted = Some(settings.module.clone());
        }
        wanted
    };
    let (loaded_id, load_notice) = activate_module(store.as_ref(), wanted.as_deref(), &data_dir, &mut settings)
        .map_err(|e| startup_error("Could not load the game data", e, "Delete the data folder and start the game again to extract it anew."))?;
    let mut module_id = loaded_id;
    module_notice = load_notice.or(module_notice);
    println!("Game data: {}", data_dir.display());
    let mut module_list = module_infos(store.as_ref(), &data_dir, &settings);
    let mut authentic_avail = authentic::availability(&data_dir, !module_id.is_empty());

    // Initialize Native Chris Hülsbeck Sound Synthesizer via SDL2 Audio
    let mut audio_device = if let Some(ref audio_sub) = audio_subsystem {
        let desired_spec = AudioSpecDesired {
            freq: Some(44100),
            channels: Some(1), // Mono
            // 512 samples (11.6 ms) per callback: half the delay of 1024, still no underruns on PipeWire
            samples: Some(512),
        };

        match audio_sub.open_playback(None, &desired_spec, |_spec| {
            let mut mixer = Mixer::new();
            apply_gains(&mut mixer, &settings);
            SidAudioCallback { mixer }
        }) {
            Ok(device) => {
                device.resume();
                println!("Sound: 44.1 kHz");
                Some(device)
            }
            Err(e) => {
                eprintln!("giana-app: no sound: {e}");
                None
            }
        }
    } else {
        None
    };

    let audio_ok = audio_device.is_some();

    let mut fb = Framebuffer::new();
    // the extra columns of the widescreen view (put beside the picture when it is presented)
    let mut strips = Strips::new();
    let mut wide_history = WideHistory::default();
    let mut game = GameState::new();
    let mut input = ControllerInput::new();
    let mut bindings = config_path().map_or_else(Bindings::default, |p| Bindings::load(&p));
    let mut held = Held::default();
    let mut open_menu = Some(Menu::main());
    if let Some(m) = open_menu.as_mut() {
        m.notice = module_notice.take();
    }
    let mut pending = Pending::default();
    // the game of this module that was suspended when the program was closed last time, if any
    let mut suspended = look_at_suspended(&module_id, &mut open_menu);
    let mut scores = scores_path(&module_id).map_or_else(Scores::default, |p| Scores::load(&p));
    let mut hosting: Option<Host> = None;
    let mut finder: Option<Finder> = None;
    let mut search_started = Instant::now();
    let mut joining: Option<Joiner> = None;
    let mut join_address = String::new();
    // A short message at the bottom while playing, e.g. when the sound is switched off
    let mut toast: Option<(&'static str, Instant)> = None;
    let mut session: Option<Session> = None;
    // The other player's game when each has their own
    let mut other_game: Option<GameState> = None;
    let mut network_start = false;
    // Before a network game: jump or fire says "ready", but only a press that starts after the game was set up (the
    // button that chose HOST or JOIN may still be held)
    let mut ready_armed = false;
    let mut last_mode = Some(GameMode::OnePlayer);

    // Start on Title screen
    game.screen = GameScreen::Title;
    // `--stage N` skips the menu and starts in that stage
    if let Some(stage) = options.stage {
        game = GameState::new_port_game_at(stage);
        game.set_wide(settings.widescreen.rules().k());
        open_menu = None;
    }
    let mut active_track = MusicTrack::Title;
    // The sounds of the menus, made by a sound driver of their own (it also plays the title tune outside a game)
    let mut menu_sound = MenuSounds::new();
    menu_sound.set_mode(settings.menu_sounds);
    menu_sound.set_split(settings.split_sound(), true);
    menu_sound.start_title();
    let mut sound_source = SoundSource::Title;
    // Music and effects on chips of their own (a slider is down): the drivers that the game's calls are replayed on, and
    // which of the two games (0 yours, 1 the other player's) they follow
    let mut split_game: Option<(SplitDrivers, u8)> = None;

    // Logic tick rate: authentic 50 Hz PAL (19950 µs per frame as in the Oracle: 312 lines * 63 cycles / 985248 Hz)
    const LOGIC_STEP: Duration = Duration::from_micros(19950);
    // On a display locked to exactly 50 Hz every frame is 20000 µs. A step of 19950 µs would then need a second step in the
    // same frame every 400 frames (a visible hiccup), and jitter of the frame time would sometimes skip one. So there one
    // step is one frame: 20000 µs (0.25 % slower than the PAL rate, which nobody can hear or see), and a step is also taken
    // when the frame arrives up to 2 ms early. At 100, 150 or 200 Hz the step is 2, 3 or 4 frames long, and the slack is a
    // quarter of a frame at most (so that a step never starts a frame too early).
    const LOCKED_STEP: Duration = Duration::from_micros(20000);
    const LOCKED_SLACK: Duration = Duration::from_micros(2000);

    let mut last_frame_time = Instant::now();
    let mut accumulator = Duration::ZERO;

    // `PRESENTATION: AUTHENTIC` in the settings: the original from its title program on, until the player leaves it
    if settings.presentation == Presentation::Authentic {
        let pad_name = active_controller.as_ref().map(|c| c.name());
        let mut notice = None;
        let next = authentic_session(&mut canvas, &mut presenter, &mut event_pump, &video_subsystem, &mouse, &mut settings, &mut bindings, &mut input_state, &mut audio_device, &mut lock_factor, &data_dir, !module_id.is_empty(), pad_name, started, &mut notice)?;
        if let AuthenticNext::Quit = next {
            return Ok(());
        }
        if let Some(m) = open_menu.as_mut() {
            m.notice = notice.or(m.notice.take());
        }
        authentic_avail = authentic::availability(&data_dir, !module_id.is_empty());
        last_frame_time = Instant::now();
    }

    'running: loop {
        let frame_start = Instant::now();
        let frame_delta = frame_start.duration_since(last_frame_time);
        last_frame_time = frame_start;
        accumulator += frame_delta;

        let (logic_step, slack) = if lock_factor > 0 { (LOCKED_STEP, LOCKED_SLACK.min(LOCKED_STEP / lock_factor / 4)) } else { (LOGIC_STEP, Duration::ZERO) };
        if display_hz_checked.elapsed() > Duration::from_secs(1) {
            display_hz_checked = Instant::now();
            display_hz = canvas.window().display_mode().map_or(0, |m| m.refresh_rate);
        }

        // Cap accumulator to avoid spiral of death (max 5 logic frames = ~100 ms)
        if accumulator > Duration::from_millis(100) {
            accumulator = Duration::from_millis(100);
        }

        // Reset single-frame action triggers
        input.next_stage = false;
        input.prev_stage = false;
        input.toggle_invulnerable = false;
        input.toggle_lives = false;

        if let Some(m) = open_menu.as_mut() {
            m.settings = settings.clone();
            m.audio_ok = audio_ok;
            m.in_network = session.is_some();
            // RESTART STAGE: the stage runs, and in a network game it is this player's own game or turn
            m.can_restart_stage = m.paused
                && game.can_restart_stage()
                && !game.legacy_model
                && session.as_ref().is_none_or(|s| s.started() && (other_game.is_some() || s.my_turn(&game)));
            m.can_restart_game = m.paused && session.is_none() && last_mode.is_some() && game.screen == GameScreen::InGame && !game.legacy_model;
            m.update = updater.view.clone();
            m.set_modules(&module_list, &module_id);
            m.authentic = authentic_avail;
            m.set_suspend(suspended.clone());
            m.can_suspend = suspend::can_suspend(&game, session.is_some() || other_game.is_some(), options.stage.is_some());
        }
        if let Some(change) = updater.poll() {
            settings.last_update_check = change.last_check.unwrap_or(settings.last_update_check);
            settings.update_seen = change.seen.unwrap_or_default();
            save_settings(&settings, &mut open_menu);
        }
        if std::mem::take(&mut pending.update) {
            updater.install();
        }
        if std::mem::take(&mut pending.check_update) {
            updater.check_now();
        }

        for event in event_pump.poll_iter() {
            match event {
                Event::Quit { .. } => break 'running,

                // A file dropped on the window while the page of the ROM modules is open is added
                Event::DropFile { filename, .. } if open_menu.as_ref().is_some_and(|m| m.page == menu::Page::Modules) => {
                    add_module_file(store.as_ref(), &data_dir, std::path::Path::new(&filename), &settings, &mut open_menu, &mut module_list, false);
                }

                Event::RenderDeviceReset { .. } => presenter.reset_textures(),
                Event::Window { win_event: WindowEvent::FocusLost, .. } => {
                    // Held keys stay down for ever if the release goes to another window
                    held.clear();
                    // A game that runs on its own would go on without the player. A network game cannot wait.
                    if open_menu.is_none() && game.screen == GameScreen::InGame && session.is_none() {
                        open_menu = Some(Menu::pause());
                    }
                }

                // Fullscreen on F11 and on Alt+Enter, wherever the player is
                Event::KeyDown { keycode: Some(k), keymod, repeat: false, .. }
                    if k == Keycode::F11 || (k == Keycode::Return && keymod.intersects(Mod::LALTMOD | Mod::RALTMOD)) =>
                {
                    pending.options.push(OptionChange::Fullscreen);
                }

                // Mute on M, unless M is typed or bound
                Event::KeyDown { keycode: Some(Keycode::M), repeat: false, .. }
                    if open_menu.as_ref().is_none_or(|m| !m.capturing && m.page != menu::Page::EnterName)
                        && !bindings.keys.iter().flatten().any(|&b| b == Some(Keycode::M)) =>
                {
                    settings.muted = !settings.muted;
                    if let Some(d) = audio_device.as_mut() {
                        apply_gains(&mut d.lock().mixer, &settings);
                    }
                    toast =Some((if settings.muted { "SOUND OFF" } else { "SOUND ON" }, Instant::now()));
                    save_settings(&settings, &mut open_menu);
                }

                Event::KeyDown { keycode: Some(k), repeat, .. } => {
                    input_state.key_used();
                    if !repeat {
                        held.press(Source::Key(k));
                    }
                    match open_menu.as_mut() {
                        Some(m) if m.capturing => {
                            if !repeat {
                                let outcome = if k == Keycode::Escape { m.step(Nav::Back, &mut bindings) } else { m.capture_key(k, &mut bindings) };
                                apply_outcome(outcome, &mut open_menu, &mut pending, &bindings);
                            }
                        }
                        Some(m) => {
                            let letter = k.name().chars().next().filter(|c| k.name().len() == 1 && c.is_ascii_alphanumeric());
                            if let Some(c) = address_char(k).filter(|_| m.page == menu::Page::Join) {
                                m.type_char(c);
                            } else if let Some(c) = letter.filter(|_| m.page == menu::Page::EnterName) {
                                m.type_name(c);
                            } else if k == Keycode::Backspace && m.delete_char() {
                                // the character is gone, nothing else to do
                            } else if k == Keycode::U && !repeat && m.request_update() == Outcome::Update {
                                apply_outcome(Outcome::Update, &mut open_menu, &mut pending, &bindings);
                            } else if let Some(nav) = nav_for_key(k, repeat) {
                                let outcome = menu_step(m, nav, &mut bindings, &mut menu_sound);
                                apply_outcome(outcome, &mut open_menu, &mut pending, &bindings);
                            }
                        }
                        None => match k {
                            Keycode::Escape if !repeat => open_menu = Some(Menu::pause()),
                            // The debug keys are for testing: they spoil a normal game
                            Keycode::F1 if options.debug => input.toggle_lives = true,
                            Keycode::F2 if options.debug => input.toggle_invulnerable = true,
                            Keycode::F3 if options.debug => input.prev_stage = true,
                            Keycode::F4 if options.debug => input.next_stage = true,
                            _ => {}
                        },
                    }
                }
                Event::KeyUp { keycode: Some(k), .. } => held.release(Source::Key(k)),

                // Gamepad input
                Event::ControllerButtonDown { button, .. } => {
                    input_state.pad_used();
                    held.press(Source::Pad(PadInput::Button(button)));
                    match open_menu.as_mut() {
                        Some(m) if m.capturing => {
                            let outcome = if button == Button::Start { m.step(Nav::Back, &mut bindings) } else { m.capture_pad(PadInput::Button(button), &mut bindings) };
                            apply_outcome(outcome, &mut open_menu, &mut pending, &bindings);
                        }
                        Some(m) => {
                            if button == Button::X && m.request_update() == Outcome::Update {
                                apply_outcome(Outcome::Update, &mut open_menu, &mut pending, &bindings);
                            } else if let Some(nav) = nav_for_button(button) {
                                let outcome = menu_step(m, nav, &mut bindings, &mut menu_sound);
                                apply_outcome(outcome, &mut open_menu, &mut pending, &bindings);
                            }
                        }
                        None if button == Button::Start => open_menu = Some(Menu::pause()),
                        None => {}
                    }
                }
                Event::ControllerButtonUp { button, .. } => held.release(Source::Pad(PadInput::Button(button))),
                Event::ControllerAxisMotion { axis, value, .. } => {
                    // a stick at rest drifts a little: only a real push counts as using the controller
                    if value.unsigned_abs() > 16000 {
                        input_state.pad_used();
                    }
                    if let (Some(pressed), Some(m)) = (held.axis(axis, value), open_menu.as_mut()) {
                        let outcome = if m.capturing {
                            m.capture_pad(pressed, &mut bindings)
                        } else if let Some(nav) = nav_for_stick(pressed) {
                            menu_step(m, nav, &mut bindings, &mut menu_sound)
                        } else {
                            Outcome::None
                        };
                        apply_outcome(outcome, &mut open_menu, &mut pending, &bindings);
                    }
                }

                // Controllers can come and go while the game runs
                Event::ControllerDeviceAdded { which, .. } if active_controller.is_none() => {
                    if let Some(c) = game_controller_subsystem.as_ref().and_then(|mgr| mgr.open(which).ok()) {
                        println!("Connected gamepad: {}", c.name());
                        input_state.pad_connected(pad_kind(which, &c.name()));
                        active_controller = Some(c);
                    }
                }
                Event::ControllerDeviceRemoved { which, .. }
                    if active_controller.as_ref().is_some_and(|c| c.instance_id() == which) => {
                        drop(active_controller.take());
                        held.clear_pad();
                        input_state.pad_removed();
                        // Another controller that is already connected takes over
                        if let Some((c, kind)) = game_controller_subsystem.as_ref().and_then(|mgr| open_controller(mgr, Some(which))) {
                            println!("Connected gamepad: {}", c.name());
                            input_state.pad_connected(kind);
                            active_controller = Some(c);
                        }
                    }
                _ => {}
            }
        }
        if let Some(entry) = pending.new_score.take() {
            let place = scores.insert(entry);
            if let Some(m) = open_menu.as_mut() {
                m.score_added(place);
            }
            save_scores(&scores, &module_id, &mut open_menu);
        }
        let mut launch_authentic = std::mem::take(&mut pending.authentic_data);
        for change in std::mem::take(&mut pending.options) {
            match change {
                OptionChange::Presentation => {
                    settings.presentation = settings.presentation.next();
                    launch_authentic = settings.presentation == Presentation::Authentic;
                }
                OptionChange::Fullscreen => {
                    settings.fullscreen = !settings.fullscreen;
                    lock_factor = apply_fullscreen(&mut canvas, &video_subsystem, &mouse, settings.fullscreen, settings.display_50);
                    display_hz = canvas.window().display_mode().map_or(0, |m| m.refresh_rate);
                }
                OptionChange::VolumeDown | OptionChange::VolumeUp => settings.change_volume(change == OptionChange::VolumeUp),
                OptionChange::MusicDown | OptionChange::MusicUp => settings.change_music(change == OptionChange::MusicUp),
                OptionChange::EffectsDown | OptionChange::EffectsUp => settings.change_effects(change == OptionChange::EffectsUp),
                OptionChange::MenuSounds(forward) => {
                    settings.menu_sounds = settings.menu_sounds.next(forward);
                    menu_sound.set_mode(settings.menu_sounds);
                }
                OptionChange::Scaling(forward) => settings.scaling = settings.scaling.next(forward),
                OptionChange::Widescreen(forward) => {
                    settings.widescreen = settings.widescreen.next(forward);
                    // the wide picture comes with the wide rules: a game on this computer alone takes them over at once, a
                    // network game keeps the host's rules (and its picture)
                    if session.is_none() {
                        let k = settings.widescreen.rules().k();
                        game.set_wide(k);
                        if let Some(g) = other_game.as_mut() {
                            g.set_wide(k);
                        }
                    }
                    // a game that is waiting for the other player carries the rules of the host to the one who joins
                    if let Some(h) = hosting.as_mut() {
                        h.set_rules(settings.net_rules());
                    }
                }
                OptionChange::Crt => settings.crt = !settings.crt,
                OptionChange::SmoothMotion => {
                    settings.enhancements.toggle_smooth_motion();
                    // A game that is waiting for the other player carries the rules of the host to the one who joins
                    if let Some(h) = hosting.as_mut() {
                        h.set_rules(settings.net_rules());
                    }
                }
                OptionChange::Winner => {
                    settings.winner = settings.winner.other();
                    // A game that is waiting for the other player carries the rule to the one who joins
                    if let Some(h) = hosting.as_mut() {
                        h.set_winner(settings.winner);
                    }
                }
                OptionChange::UpdateCheck => settings.update_check = !settings.update_check,
                OptionChange::Display50 => {
                    settings.display_50 = !settings.display_50;
                    if settings.fullscreen {
                        lock_factor = apply_fullscreen(&mut canvas, &video_subsystem, &mouse, true, settings.display_50);
                        display_hz = canvas.window().display_mode().map_or(0, |m| m.refresh_rate);
                    }
                }
            }
            if let Some(d) = audio_device.as_mut() {
                apply_gains(&mut d.lock().mixer, &settings);
            }
            if let Some(m) = open_menu.as_mut() {
                m.settings = settings.clone();
            }
            save_settings(&settings, &mut open_menu);
        }
        // PRESENTATION: AUTHENTIC was chosen (or its missing data asked for): run the original until the player leaves it
        if launch_authentic {
            held.clear();
            let pad_name = active_controller.as_ref().map(|c| c.name());
            let mut notice = None;
            if authentic_avail == AuthenticAvail::NeedsData && settings.presentation != Presentation::Authentic {
                // the disk image is asked for first; AUTHENTIC starts when it worked
                settings.presentation = Presentation::Authentic;
            }
            let next = authentic_session(&mut canvas, &mut presenter, &mut event_pump, &video_subsystem, &mouse, &mut settings, &mut bindings, &mut input_state, &mut audio_device, &mut lock_factor, &data_dir, !module_id.is_empty(), pad_name, started, &mut notice)?;
            if let AuthenticNext::Quit = next {
                break 'running;
            }
            authentic_avail = authentic::availability(&data_dir, !module_id.is_empty());
            if let Some(m) = open_menu.as_mut() {
                m.settings = settings.clone();
                m.notice = notice;
            }
            save_settings(&settings, &mut open_menu);
            last_frame_time = Instant::now();
            accumulator = Duration::ZERO;
            display_hz = canvas.window().display_mode().map_or(0, |m| m.refresh_rate);
        }
        let add_c30 = std::mem::take(&mut pending.add_c30);
        if std::mem::take(&mut pending.add_module) || add_c30 {
            // the dialog must run on this (main) thread; it blocks the window while it is open. The music is driven by
            // the game's frames, so without new frames the sound device would loop its last notes: it pauses meanwhile.
            if let Some(d) = audio_device.as_mut() {
                d.pause();
            }
            let file = firstrun::choose_file(if add_c30 { firstrun::FileKind::C30Disk } else { firstrun::FileKind::RomModule });
            if let Some(d) = audio_device.as_mut() {
                d.resume();
            }
            // keys and clicks from while the dialog was open are not meant for the game
            held.clear();
            event_pump.pump_events();
            let mut dropped = None;
            for e in event_pump.poll_iter() {
                if let Event::DropFile { filename, .. } = e {
                    dropped = Some(std::path::PathBuf::from(filename));
                }
            }
            if let Some(file) = file.or(dropped) {
                add_module_file(store.as_ref(), &data_dir, &file, &settings, &mut open_menu, &mut module_list, add_c30);
            }
        }
        if let Some(id) = pending.remove_module.take() {
            if let Some(store) = store.as_ref() {
                match store.remove(&id) {
                    Ok(()) => {
                        // its suspended game cannot be continued any more
                        suspend::discard_all(&id);
                        module_list = module_infos(Some(store), &data_dir, &settings);
                        // a module that was chosen but not loaded (it failed) is not chosen any more
                        if settings.module == id {
                            settings.module.clear();
                            save_settings(&settings, &mut open_menu);
                        }
                    }
                    Err(e) => {
                        eprintln!("giana-app: could not remove the ROM module: {e}");
                        if let Some(m) = open_menu.as_mut() {
                            m.module_added(None, Some(e));
                        }
                    }
                }
            }
        }
        let favorites = std::mem::take(&mut pending.favorite_modules);
        let sort = std::mem::take(&mut pending.sort_modules);
        if sort || !favorites.is_empty() {
            for id in &favorites {
                settings.toggle_favorite(id);
            }
            if sort {
                settings.module_sort = settings.module_sort.next();
            }
            module_list = module_infos(store.as_ref(), &data_dir, &settings);
            save_settings(&settings, &mut open_menu);
        }
        if let Some(disk) = pending.play_module.as_deref().filter(|id| *id == c30::store_id()).and_then(|_| store.as_ref()?.c30_disk()) {
            // the 30th Anniversary preview: its own loop on its own engine, local only (a network game ends first)
            pending.play_module = None;
            if let Some(s) = session.as_mut() {
                s.leave();
            }
            session = None;
            other_game = None;
            hosting = None;
            finder = None;
            joining = None;
            held.clear();
            settings.note_played(c30::store_id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
            let pad_name = active_controller.as_ref().map(|c| c.name());
            let exit = run_c30(&mut canvas, &mut presenter, &mut event_pump, &video_subsystem, &mouse, &mut settings, &mut bindings, &mut input_state, &mut audio_device, &mut lock_factor, &disk, pad_name, started)?;
            let notice = match exit {
                C30Exit::Quit => break 'running,
                C30Exit::ToMenu => None,
                C30Exit::Failed(e) => {
                    eprintln!("giana-app: 30th Anniversary preview stopped: {e}");
                    Some("PREVIEW STOPPED".to_string())
                }
                C30Exit::NotDone(addr) => {
                    eprintln!("giana-app: 30th Anniversary preview: the part at ${addr:04X} has no native port yet");
                    Some("PREVIEW STOPPED - NOT DONE YET".to_string())
                }
            };
            module_list = module_infos(store.as_ref(), &data_dir, &settings);
            let mut m = Menu::main();
            m.notice = notice;
            open_menu = Some(m);
            save_settings(&settings, &mut open_menu);
            last_frame_time = Instant::now();
            accumulator = Duration::ZERO;
            display_hz = canvas.window().display_mode().map_or(0, |m| m.refresh_rate);
            continue 'running;
        }
        if let Some(id) = pending.play_module.take() {
            // Another module means another set of data, switched in place: window, sound device and settings stay, the
            // game goes back to the title of the new module (what `run` built from the data is built anew)
            if let Some(s) = session.as_mut() {
                s.leave();
            }
            session = None;
            other_game = None;
            hosting = None;
            finder = None;
            joining = None;
            match activate_module(store.as_ref(), Some(&id), &data_dir, &mut settings) {
                Ok((loaded_id, notice)) => {
                    module_id = loaded_id;
                    settings.module = module_id.clone();
                    scores = scores_path(&module_id).map_or_else(Scores::default, |p| Scores::load(&p));
                    authentic_avail = authentic::availability(&data_dir, !module_id.is_empty());
                    module_list = module_infos(store.as_ref(), &data_dir, &settings);
                    game = GameState::new();
                    game.screen = GameScreen::Title;
                    split_game = None;
                    vic_steps = 0;
                    toast = None;
                    // the menu's sound driver reads the title tune from the data
                    menu_sound = MenuSounds::new();
                    menu_sound.set_mode(settings.menu_sounds);
                    menu_sound.set_split(settings.split_sound(), true);
                    menu_sound.start_title();
                    sound_source = SoundSource::Title;
                    let mut m = Menu::main();
                    m.notice = notice;
                    open_menu = Some(m);
                    // every module has a suspended game of its own
                    suspended = look_at_suspended(&module_id, &mut open_menu);
                }
                Err(e) => {
                    eprintln!("giana-app: could not switch the ROM module: {e}");
                    if let Some(m) = open_menu.as_mut() {
                        m.notice = Some("ROM MODULE COULD NOT BE LOADED".to_string());
                    }
                }
            }
            save_settings(&settings, &mut open_menu);
            continue 'running;
        }
        if let Some(players) = pending.resume_suspended.take().filter(|&n| session.is_none() && suspended.iter().any(|i| i.players == n)) {
            // the game comes back paused, so that the player is not surprised by it running
            match suspend::path(&module_id, players).map(|path| suspend::take(&path, &suspend::Identity::current(&module_id))) {
                Some(Ok((restored, info))) => {
                    game = restored;
                    other_game = None;
                    last_mode = Some(if info.players == 2 { GameMode::TwoPlayers } else { GameMode::OnePlayer });
                    split_game = None;
                    vic_steps = 0;
                    toast = None;
                    held.clear();
                    let mut m = Menu::pause();
                    m.settings = settings.clone();
                    open_menu = Some(m);
                }
                Some(Err(why)) => {
                    eprintln!("giana-app: could not continue the saved game: {}", why.notice());
                    if let Some(m) = open_menu.as_mut() {
                        m.notice = Some(why.notice().to_string());
                    }
                }
                None => {}
            }
            // continued, or not usable: either way this slot is gone; the other one stays
            suspended.retain(|i| i.players != players);
        }
        if pending.quit {
            if let Some(s) = session.as_mut() {
                s.leave();
            }
            break 'running;
        }
        bindings.apply(&held, &mut input);

        // Network: open a game, look for one, connect
        if std::mem::take(&mut pending.stop_network) {
            hosting = None;
            finder = None;
            joining = None;
        }
        if std::mem::take(&mut pending.cancel_join) {
            joining = None;
        }
        if let Some(mode) = pending.host.take() {
            let m = open_menu.as_mut();
            let host = Host::new(mode).map(|mut h| {
                h.set_winner(settings.winner);
                h.set_rules(settings.net_rules());
                h.set_module(&module_id);
                if let Some(s) = store.as_ref() {
                    h.share_module(s);
                }
                h
            });
            match (host, m) {
                (Ok(h), Some(m)) => {
                    m.host_port = h.port();
                    println!("Hosting a network game on port {} (TCP and UDP). Over the internet, the host forwards this port.", h.port());
                    m.host_findable = h.can_be_found();
                    hosting = Some(h);
                    m.page = menu::Page::Hosting;
                    m.my_ip = net::local_ip().map_or("NO NETWORK".to_string(), |ip| ip.to_string());
                }
                (Err(e), Some(m)) => {
                    eprintln!("giana-app: could not open a network game: {}", e);
                    m.notice = Some("COULD NOT OPEN A GAME".to_string());
                }
                _ => {}
            }
        }
        if std::mem::take(&mut pending.search) {
            search_started = Instant::now();
            finder = Finder::new().map_err(|e| eprintln!("giana-app: could not search for games: {e}")).ok();
            if let (None, Some(m)) = (&finder, open_menu.as_mut()) {
                m.search = Search::Unavailable;
            }
        }
        if let Some(f) = finder.as_mut() {
            f.poll();
            if let Some(m) = open_menu.as_mut() {
                m.hosts = f.hosts.clone();
                if f.broken() {
                    m.search = Search::Unavailable;
                } else if f.hosts.is_empty() && search_started.elapsed() > Duration::from_secs(5) && m.search == Search::Looking {
                    m.search = Search::NothingFound;
                }
            }
        }
        let mut connected = None;
        if let Some(addr) = pending.join.take().filter(|_| joining.is_none()) {
            // The connection is made on a thread: a host that does not answer must not freeze the window
            joining = Some(Joiner::start_receiving(&addr, &module_id, store.clone().map(|store| net::ModuleSink { store, data_dir: data_dir.clone() })));
            join_address = addr;
            if let Some(m) = open_menu.as_mut() {
                m.connecting = true;
            }
        }
        if let Some(j) = joining.as_mut() {
            match j.poll() {
                Some(Ok(s)) => {
                    joining = None;
                    settings.last_address = join_address.clone();
                    save_settings(&settings, &mut open_menu);
                    connected = Some(s);
                }
                Some(Err(e)) => {
                    joining = None;
                    eprintln!("giana-app: could not join {}: {}", join_address, e);
                    // a received ROM module is only stored (checked against our own data); the player picks it under
                    // ROM MODULES if they want to - a host must not switch our game or restart it
                    if let Some(m) = open_menu.as_mut() {
                        m.connecting = false;
                        m.notice = Some(e.text().to_string());
                    }
                }
                None => {}
            }
        }
        if let Some(h) = hosting.as_mut() {
            match h.poll() {
                Some(Ok(s)) => connected = Some(s),
                Some(Err(e)) => {
                    eprintln!("giana-app: connection lost: {}", e);
                    match (&e, open_menu.as_mut()) {
                        (NetError::WrongVersion, Some(m)) => m.notice = Some("ANOTHER VERSION TRIED TO JOIN".to_string()),
                        (NetError::OtherModule, Some(m)) => m.notice = Some("ANOTHER ROM MODULE TRIED TO JOIN".to_string()),
                        _ => {}
                    }
                }
                None => {}
            }
        }
        if let Some(s) = connected {
            network_start = true;
            hosting = None;
            finder = None;
            joining = None;
            open_menu = None;
            session = Some(s);
        }

        // Logic tick(s) via time accumulator at exact 50 Hz
        while accumulator + slack >= logic_step {
            accumulator = accumulator.saturating_sub(logic_step);

            let prev_screen = game.screen;
            if let Some(m) = open_menu.as_mut() {
                m.tick();
            }
            // RESTART STAGE goes with the input of one step, so a network game sends it to the other computer as well
            input.restart_stage = std::mem::take(&mut pending.restart_stage) && open_menu.is_none();
            if std::mem::take(&mut pending.restart_game) && session.is_none() {
                pending.start = last_mode;
            }
            if let Some(s) = session.as_mut().filter(|_| network_start) {
                // Both computers start the same game
                network_start = false;
                last_mode = None;
                ready_armed = false;
                (game, other_game) = s.new_games();
            } else if let Some(s) = session.as_mut().filter(|s| !s.started()) {
                // Both players say they are ready before the game runs
                let pressed = (input.jump || input.fire) && open_menu.is_none();
                s.wait_ready(ready_armed && pressed);
                ready_armed |= !pressed;
            } else if let (Some(s), Some(other)) = (session.as_mut(), other_game.as_mut()) {
                s.tick_same_time(&mut game, other, &input, open_menu.is_some());
            } else if let Some(s) = session.as_mut() {
                s.tick(&mut game, &input, open_menu.is_some());
            } else if let Some(mode) = pending.start.take() {
                last_mode = Some(mode);
                // a new game replaces the suspended game with the same number of players, and only that one
                let players = if mode == GameMode::TwoPlayers { 2 } else { 1 };
                if suspended.iter().any(|i| i.players == players) {
                    suspended.retain(|i| i.players != players);
                    if let Some(path) = suspend::path(&module_id, players) {
                        suspend::discard(&path);
                    }
                }
                // The ported game takes over (stage 1 start of the original)
                game = match mode {
                    GameMode::OnePlayer => GameState::new_port_game(),
                    GameMode::TwoPlayers => GameState::new_port_game_two(),
                };
                game.set_wide(settings.widescreen.rules().k());
            } else if open_menu.is_none() {
                game.update(&input);
            }
            // The best stage reached with this module (or the original game) for the modules page. A game started
            // with `--stage` or played with the debug keys says nothing about how far the player got.
            if game.screen == GameScreen::InGame && !options.debug && options.stage.is_none() && settings.note_stage(&module_id, game.stage) {
                save_settings(&settings, &mut open_menu);
            }

            let ended = session.as_ref().and_then(|s| s.ended);
            if pending.to_title {
                if let Some(s) = session.as_mut() {
                    s.leave();
                }
            }
            // Each with a game of their own: the connection ends while this player still plays, then the game goes on alone
            if ended.is_some() && !game.game_over && other_game.is_some() && !pending.to_title {
                session = None;
                other_game = None;
            }
            let ended = ended.filter(|_| session.is_some());
            let both_out = game.game_over && other_game.as_ref().is_none_or(|o| o.game_over || ended.is_some());
            if both_out || pending.to_title || ended.is_some() {
                let early = std::mem::take(&mut pending.to_title);
                // Who played here (the host is Giana), and the rule of the winner: in a network game the host's
                let me = session.as_ref().map(|s| s.me);
                let rule = session.as_ref().map_or(settings.winner, |s| s.winner);
                let was_network = session.take().is_some();
                let other = other_game.take();
                let finished = ended.is_none() && game.game_over && !early;
                let mut m = open_menu.take().unwrap_or_else(Menu::main);
                if let Some(text) = ended {
                    m = Menu::main();
                    m.notice = Some(text.to_string());
                }
                m.select_mode(last_mode);
                // Points that were played for count, also when the game was left early
                if game.screen == GameScreen::InGame {
                    let mut results = game_results(&game);
                    if let Some(me) = me {
                        // Each computer keeps its own player's score, whether the players play at the same time or take turns
                        results.retain(|r| r.0 == player_name(me));
                    }
                    m.finish_game(results, &scores);
                    // The original names no winner; a game of two players ends with a result, which stays for a while
                    if finished {
                        if let Some(o) = &other {
                            m.show_result(same_time_result(rule, &game, o));
                        } else if was_network || last_mode == Some(GameMode::TwoPlayers) {
                            m.show_result(turns_result(rule, &game));
                        }
                    }
                }
                open_menu = Some(m);
                game = GameState::new();
                game.screen = GameScreen::Title;
            }

            // The ported sound driver feeds the SID while the port runs. Outside a game, and while it is paused, the sound
            // driver of the menu does: title tune and menu sounds, or the menu sounds alone.
            let in_game = game.screen == GameScreen::InGame && !game.legacy_model;
            let source = match (in_game, open_menu.is_some()) {
                (true, false) => SoundSource::Game,
                (true, true) => SoundSource::Paused,
                (false, _) => SoundSource::Title,
            };
            if source != sound_source {
                match source {
                    SoundSource::Title => menu_sound.start_title(),
                    SoundSource::Paused => menu_sound.silence(),
                    SoundSource::Game => menu_sound.clear(),
                }
                sound_source = source;
            }
            // MUSIC and EFFECTS: with a slider down, two chips play (see `giana_audio::split`), otherwise the one chip of the original
            let split = settings.split_sound();
            if split != menu_sound.is_split() {
                menu_sound.set_split(split, source == SoundSource::Title);
            }
            if let Some(ref mut dev) = audio_device {
                if source == SoundSource::Game {
                    let which = u8::from(other_game.is_some() && game.game_over);
                    if split {
                        let (music, effects) = follow_split(&mut split_game, &mut game, other_game.as_mut(), which);
                        let mut d = dev.lock();
                        d.mixer.split = true;
                        d.mixer.main.live_regs = Some(music);
                        d.mixer.effects.live_regs = Some(effects);
                    } else {
                        stop_recording(&mut split_game, &mut game, other_game.as_mut());
                        // a saved effect no longer applies once the game plays on one chip
                        game.split_sound = None;
                        let shown = other_game.as_ref().filter(|_| game.game_over).unwrap_or(&game);
                        let mut regs = [0u8; 25];
                        regs.copy_from_slice(&shown.sound.sid[..25]);
                        let mut d = dev.lock();
                        d.mixer.split = false;
                        d.mixer.main.live_regs = Some(regs);
                    }
                } else {
                    stop_recording(&mut split_game, &mut game, other_game.as_mut());
                    let mut d = dev.lock();
                    if game.legacy_model && game.screen == GameScreen::InGame {
                        d.mixer.split = false;
                        d.mixer.main.live_regs = None;
                    } else {
                        let (main, fx) = menu_sound.step();
                        d.mixer.split = fx.is_some();
                        d.mixer.main.live_regs = Some(main);
                        if let Some(fx) = fx {
                            d.mixer.effects.live_regs = Some(fx);
                        }
                    }
                }
            }

            // Music track transition
            if game.screen != prev_screen {
                let next_track = match game.screen {
                    GameScreen::Intro | GameScreen::Title => MusicTrack::Title,
                    GameScreen::InGame | GameScreen::StageClear => MusicTrack::Stage1,
                    GameScreen::GameOver | GameScreen::GameWon => MusicTrack::Title,
                };
                if next_track != active_track {
                    active_track = next_track;
                    if let Some(ref mut dev) = audio_device {
                        dev.lock().mixer.main.load_track(next_track);
                    }
                }
            }

            // WIDESCREEN: the columns that scroll out of the picture are kept for the extra area (the picture is wide while the game
            // shown plays by the wide rules, see the render pass)
            let shown = other_game.as_ref().filter(|_| game.game_over).unwrap_or(&game);
            if shown.wide_k != 0 && game.screen == GameScreen::InGame && !game.legacy_model {
                wide_history.observe(shown);
            } else {
                wide_history.clear();
            }

            // SMOOTH MOTION: keep the picture of this step and the one before it
            if settings.enhancements.smooth_motion() && game.screen == GameScreen::InGame && !game.legacy_model && open_menu.is_none() {
                let shown = other_game.as_ref().filter(|_| game.game_over).unwrap_or(&game);
                std::mem::swap(&mut vic_prev, &mut vic_curr);
                let wide_cols = (shown.wide_k != 0).then(|| WideCols::from_game_with(shown, &wide_history));
                let mut view = VicView::from_game(shown);
                view.wide = wide_cols.as_ref();
                vic_curr.set(&view);
                vic_steps = (vic_steps + 1).min(2);
            } else {
                vic_steps = 0;
            }
        }

        // Render pass (per vsync)
        // WIDESCREEN: the picture of a game that plays by the wide rules (`GameState::set_wide`) gets extra columns of the level
        // beside it; the rules come from the setting when the game starts (in a network game from the host)
        let mut wide_frame = false;
        match game.screen {
            GameScreen::Intro => {
                fb.draw_intro_screen();
            }
            GameScreen::Title => {
                fb.draw_title_screen();
            }
            GameScreen::InGame if !game.legacy_model => {
                let shown = other_game.as_ref().filter(|_| game.game_over).unwrap_or(&game);
                let wide_on = shown.wide_k != 0;
                wide_frame = wide_on;
                // a pause menu dims the game; the pages of the options and the like are on black
                let paused_page = open_menu.as_ref().filter(|m| m.paused).map(|m| m.page);
                strips.menu_dim = paused_page.is_some();
                strips.crop = settings.scaling != giana_app::settings::Scaling::Whole;
                let strips_ref = wide_on.then_some(&mut strips);
                // SMOOTH MOTION on a display that is not a multiple of 50 Hz: the picture between the last two steps
                let smooth = vic_steps >= 2 && open_menu.is_none() && lock_factor == 0 && display::is_odd_rate(display_hz) && settings.enhancements.smooth_motion();
                if smooth {
                    let t = accumulator.as_secs_f64() / logic_step.as_secs_f64();
                    render_vic_between_wide(&mut fb, strips_ref, &vic_prev.view(), &vic_curr.view(), t);
                } else {
                    let wide_cols = wide_on.then(|| WideCols::from_game_with(shown, &wide_history));
                    let mut view = VicView::from_game(shown);
                    view.wide = wide_cols.as_ref();
                    render_vic_wide(&mut fb, strips_ref, &view);
                }
                if wide_on && paused_page.is_some_and(|p| !matches!(p, menu::Page::Root | menu::Page::ConfirmQuit)) {
                    strips.blank();
                }
            }
            GameScreen::InGame | GameScreen::StageClear => {
                let stage_idx = (game.stage.clamp(1, 33) - 1) as usize;
                let bg0 = stage_palettes()[stage_idx * 4];
                let mc1 = stage_palettes()[stage_idx * 4 + 1];
                let mc2 = stage_palettes()[stage_idx * 4 + 2];
                let is_underground = stage_palettes()[stage_idx * 4 + 3] != 0;

                // Clear border and background to stage sky color / black
                fb.clear(c64_color(if is_underground { 0 } else { bg0 }));

                // Render current Stage tiles, HUD and Parallax Clouds
                render_stage(
                    &mut fb,
                    &game.current_map,
                    game.scroll_x,
                    game.cloud_scroll_x,
                    game.score,
                    game.diamonds,
                    game.time,
                    game.stage,
                    bg0,
                    mc1,
                    mc2,
                    is_underground,
                );

                // Base playfield Y offset (Row 0 of map starts after the 5 HUD/sky rows: 40 + 40 = 80)
                let playfield_y = (BORDER_Y + 5 * 8) as isize;

                // Render active enemies
                for enemy in &game.enemies {
                    if enemy.active {
                        let ex = BORDER_X as isize + (enemy.x as i32 - game.scroll_x as i32) as isize;
                        let ey = playfield_y + enemy.y as isize;
                        let (main_col, mc0, mc1) = match enemy.enemy_type {
                            giana_core::entities::EnemyType::Monster => (1, 10, 2),    // Authentic Stage 1 monster (White, Skin, Red)
                            giana_core::entities::EnemyType::RollingEye => (7, 10, 2),  // Yellow rolling eye
                            giana_core::entities::EnemyType::Crab => (7, 10, 2),       // Yellow crab
                            giana_core::entities::EnemyType::Piranha => (5, 10, 2),    // Green plant
                            giana_core::entities::EnemyType::Dragon => (3, 7, 0),      // Cyan dragon boss
                        };
                        render_sprite_multicolor(&mut fb, enemy.sprite_pointer, ex, ey, main_col, mc0, mc1);
                    }
                }

                // Render active projectiles (Giana's Dream Bubbles / Fireballs)
                for proj in &game.projectiles {
                    if proj.active {
                        let px = BORDER_X as isize + (proj.x as i32 - game.scroll_x as i32) as isize;
                        let py = playfield_y + proj.y as isize;
                        render_sprite_multicolor(&mut fb, proj.sprite_pointer, px, py, 1, 10, 2);
                    }
                }

                // Render popping items / diamonds
                for item in &game.items {
                    if item.active {
                        let ix = BORDER_X as isize + (item.x as i32 - game.scroll_x as i32) as isize;
                        let iy = playfield_y + item.y as isize;
                        render_sprite_multicolor(&mut fb, 0xF7, ix, iy, 2, 1, 7);
                    }
                }

                // Render debris particles
                for p in &game.particles {
                    if p.active {
                        let px = BORDER_X as isize + (p.x as i32 - game.scroll_x as i32) as isize;
                        let py = playfield_y + p.y as isize;
                        if px >= 40 && px + 3 < 344 && py >= 40 && py + 3 < 240 {
                            for dy in 0..3 {
                                for dx in 0..3 {
                                    fb.set_pixel((px + dx) as usize, (py + dy) as usize, c64_color(8));
                                }
                            }
                        }
                    }
                }

                // Render Giana multi-part sprite (with invulnerability blinking)
                let should_draw_giana = game.invulnerable_timer == 0 || (game.invulnerable_timer % 4 < 2);
                if should_draw_giana {
                    let sprites = game.get_giana_sprites();
                    let gx = BORDER_X as isize + (game.player_x - game.scroll_x as i32) as isize;
                    let gy = playfield_y + game.player_y as isize;

                    if game.has_punker {
                        // Punker: Sprite 0 = 13 (light green hair), Sprite 1 = 4 (purple dress), Sprite 2 = 1 (white HIRES)
                        render_sprite_multicolor(&mut fb, sprites[0], gx, gy, 13, 10, 2);
                        render_sprite_multicolor(&mut fb, sprites[1], gx, gy, 4, 10, 2);
                        render_sprite_hires(&mut fb, sprites[2], gx, gy, 1);
                    } else {
                        // Authentic C64 Giana:
                        // MC0 = 10 (skin), MC1 = 2 (red ribbon/collar)
                        // Sprite 0 = 7 (yellow hair)
                        // Sprite 1 = 6 (blue dress)
                        // Sprite 2 = 1 (white eye/shoes HIRES)
                        render_sprite_multicolor(&mut fb, sprites[0], gx, gy, 7, 10, 2);
                        render_sprite_multicolor(&mut fb, sprites[1], gx, gy, 6, 10, 2);
                        render_sprite_hires(&mut fb, sprites[2], gx, gy, 1);
                    }
                }

                // Draw outer borders in black (38-column C64 PAL clipping: X=40..343, Y=40..239)
                for y in 0..HEIGHT {
                    for x in 0..WIDTH {
                        if !(40..=343).contains(&x) || !(40..240).contains(&y) {
                            fb.set_pixel(x, y, c64_color(0)); // C64 black border
                        }
                    }
                }
            }
            GameScreen::GameOver | GameScreen::GameWon => {
                fb.clear(c64_color(0));
            }
        }

        // Where the picture goes in the window. While a game is shown the scaling modes can cut the empty border off (see
        // `present`); the messages below that stand in the border then move up into the last rows of the game picture.
        // A pause menu (and the pages behind it) stands over the running game and keeps its view, so the picture does not
        // jump when it opens. The main menu and the pages after a game have no game behind them: the whole frame.
        let playing = game.screen == GameScreen::InGame && !game.legacy_model && open_menu.as_ref().is_none_or(|m| m.paused);
        let window_size = canvas.output_size().unwrap_or((WIDTH as u32, HEIGHT as u32));
        let layout = present::layout_wide(settings.scaling, playing, window_size, wide_frame);
        let cropped = layout.crops_overlays();
        let view = ui::View::new(cropped);
        // Two lanes for the small messages: in the bottom border, or over the last rows of the picture when it is cut
        let (info_y, hint_y) = if cropped { (224, 208) } else { (240, 256) };
        let toast_on = toast.is_some_and(|(_, since)| since.elapsed() < Duration::from_millis(1500));
        // A network game shows no permanent line about the other player: it would cover the last rows of the game when the
        // border is cut. Only a pause of the other player is said, because it holds this game too, and before the start
        // who is ready.
        if let (Some(s), None, false) = (&session, &open_menu, toast_on) {
            if !s.started() {
                let (mine, theirs) = if s.i_am_ready() {
                    ("WAITING FOR THE OTHER PLAYER", None)
                } else {
                    ("PRESS JUMP OR FIRE WHEN READY", s.peer_ready().then_some("THE OTHER PLAYER IS READY"))
                };
                ui::pill_in(&mut fb, view, info_y, mine, PillTone::Notice);
                if let Some(t) = theirs {
                    ui::pill_in(&mut fb, view, hint_y, t, PillTone::Info);
                }
            } else if s.peer_paused() {
                ui::pill_in(&mut fb, view, info_y, "OTHER PLAYER PAUSED", PillTone::Notice);
            }
        }
        if let (Some((text, _)), None, true) = (toast, &open_menu, toast_on) {
            ui::pill_in(&mut fb, view, info_y, text, PillTone::Info);
        }
        if open_menu.is_none() && !game.game_over && game.waiting_for_confirm() {
            // under the banner text of the original, which stands a little left of the middle
            match ui::content_center_x(&fb, 36, info_y.min(hint_y) as usize) {
                Some(cx) => ui::pill_at_in(&mut fb, view, cx, hint_y, "PRESS JUMP OR FIRE", PillTone::Info),
                None => ui::pill_in(&mut fb, view, hint_y, "PRESS JUMP OR FIRE", PillTone::Info),
            }
        }
        if let Some(m) = open_menu.as_mut() {
            m.settings = settings.clone();
        }
        if let Some(m) = &open_menu {
            let pad_name = active_controller.as_ref().map(|c| c.name());
            let nudge = (started.elapsed().as_millis() / 400) as usize & 1;
            let ctx = DrawCtx { bindings: &bindings, pad_name: pad_name.as_deref(), scores: &scores, input: input_state, nudge, view };
            menu_draw::draw(&mut fb, m, &ctx);
        }

        presenter.crt = settings.crt;
        let wide_upload = playing && wide_frame;
        presenter.show(&mut canvas, layout, |p| if wide_upload { p.upload_wide(&fb, &strips) } else { p.upload(&fb) })?;
        canvas.present();

        // If vsync is not present or returned immediately and no logic tick is pending, sleep briefly so CPU does not spin at 100%
        let loop_elapsed = frame_start.elapsed();
        if loop_elapsed < Duration::from_millis(1) && accumulator + slack < logic_step {
            let sleep_needed = logic_step.saturating_sub(accumulator).min(Duration::from_millis(1));
            std::thread::sleep(sleep_needed);
        }
    }

    // The window was closed, or the game quit: a game in progress still counts, and the other player is told
    if let Some(s) = session.as_mut() {
        s.leave();
    }
    // A local game that is still on is kept for next time instead (its points count when it ends)
    let mut kept = false;
    if suspend::can_suspend(&game, session.is_some() || other_game.is_some(), options.stage.is_some()) {
        // an effect that is playing on the effects chip goes on after CONTINUE
        if let Some((drivers, _)) = &split_game {
            drivers.save_into(&mut game);
        }
        match suspend::write(&module_id, &suspend::Identity::current(&module_id), &game) {
            Ok(_) => kept = true,
            Err(e) => eprintln!("giana-app: could not save the game: {e}"),
        }
    }
    let mut results = Vec::new();
    if game.screen == GameScreen::InGame && !kept {
        results = game_results(&game);
        if let Some(s) = &session {
            // Each computer keeps its own player's score
            results.retain(|r| r.0 == player_name(s.me));
        }
    }
    // Scores that were waiting for a name get the name of the player
    results.extend(open_menu.iter().flat_map(|m| m.unnamed.iter().cloned()));
    if !results.is_empty() {
        for (name, score, stage) in results {
            scores.insert(Entry { name, score, stage });
        }
        save_scores(&scores, &module_id, &mut None);
    }

    Ok(())
}
