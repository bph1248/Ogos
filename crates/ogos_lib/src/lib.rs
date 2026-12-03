#![allow(clippy::blocks_in_conditions)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::from_over_into)]
#![allow(clippy::just_underscores_and_digits)]
#![allow(clippy::missing_safety_doc)]
#![allow(clippy::uninlined_format_args)]
#![allow(clippy::unused_io_amount)]
// #![allow(clippy::struct_excessive_bools)]
// #![allow(clippy::too_many_lines)]
// #![allow(clippy::uninlined_format_args)]
// #![allow(clippy::unreadable_literal)]
// #![allow(clippy::wildcard_imports)]

#![warn(clippy::case_sensitive_file_extension_comparisons)]
#![warn(clippy::cast_lossless)]
#![warn(clippy::cast_precision_loss)]
#![warn(clippy::redundant_else)]
#![warn(clippy::semicolon_if_nothing_returned)]
#![warn(clippy::unseparated_literal_suffix)]
#![warn(clippy::unused_self)]
#![warn(clippy::use_self)]
#![warn(clippy::wrong_self_convention)]
// #![warn(clippy::cast_possible_wrap)]
// #![warn(clippy::cast_sign_loss)]
// #![warn(clippy::pedantic)]

pub(crate) mod binds;
pub(crate) mod cli;
pub(crate) mod config_watch;
pub(crate) mod cursor_watch;
pub(crate) mod games;
pub(crate) mod pipe_client;
pub(crate) mod pipe_server;
pub(crate) mod tray;
pub(crate) mod win32;
pub(crate) mod window_foreground;
pub(crate) mod window_shift;
pub(crate) mod window_watch;

use bitflags::*;
use cli::*;
use ogos_audio::*;
use ogos_common::*;
use ogos_config as config;
use config::*;
use ogos_core::*;
use ogos_display::*;
use ogos_err::*;
use ogos_gui as gui;
use ogos_video as video;
use win32::*;
use window_foreground::*;

use clap::CommandFactory;
use crossbeam::channel as mpmc;
use log::*;
use notify_debouncer_full::{
    self as notify_db,
    notify
};
use once_cell::sync::*;
use pipe_client::*;
use std::{
    convert::*,
    env,
    fs::{self, *},
    path::*,
    sync::{
        atomic::*,
        *
    },
    thread::*,
    time::*
};
use sysinfo::*;
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        UI::WindowsAndMessaging::*
    }
};

const ICON_ID: usize = 1;
const OGOS_TRAY_CLASS_NAME: PCWSTR = w!("OgosTray");

static ON_TASKBAR_RECREATE_INFO: OnceCell<OnTaskbarRereateInfo> = OnceCell::new(); // Use sync:: as Windows may call wnd_proc from another thread
static SHUTDOWN_INFO: OnceCell<ShutdownInfo> = OnceCell::new();

bitflags! {
    struct EndSessionFlags: isize {
        const CLOSEAPP = ENDSESSION_CLOSEAPP as isize;
        const CRITICAL = ENDSESSION_CRITICAL as isize;
        const LOGOFF   = ENDSESSION_LOGOFF as isize;
    }
}

#[derive(Debug)]
struct OnTaskbarRereateInfo {
    exe_module: HINSTANCE,
    wm_taskbar_created: u32
}
unsafe impl Send for OnTaskbarRereateInfo {}
unsafe impl Sync for OnTaskbarRereateInfo {}

#[derive(Debug, Default)]
struct ShutdownInfo {
    to_close: Mutex<Vec<LongLivedTask>>,
    initiated: AtomicBool
}

#[derive(Debug)]
pub(crate) enum LongLivedTask {
    ConfigWatch(notify_db::Debouncer<notify::RecommendedWatcher, notify_db::RecommendedCache>),
    PipeServer,
    WindowWatch(Tid)
}
unsafe impl Send for LongLivedTask {}
unsafe impl Sync for LongLivedTask {}

fn error_alert(msg: String) {
    error!("{}", msg);

    _ = gui::begin(gui::GuiKind::Info { msg });
}

fn get_long_lived_channels(cli: &Cli) -> LongLivedChannels {
    let mut long_lived_channels = LongLivedChannels::default();

    if cli.binds || cli.taskbar {
        long_lived_channels.with_window_foreground();
    }

    if cli.window_shift {
        long_lived_channels.with_window_shift();
    }

    long_lived_channels
}

fn get_window_foreground_components(cli: &Cli) -> WindowForegroundComponents {
    let mut window_foreground_comps = WindowForegroundComponents::empty();

    if cli.binds {
        window_foreground_comps |= WindowForegroundComponents::BINDS;
    }
    if cli.taskbar {
        window_foreground_comps |= WindowForegroundComponents::TASKBAR;
    }

    window_foreground_comps
}

type ErrorRx = mpsc::Receiver<String>;
type JoinHandles = Vec<JoinHandle<()>>;
fn init_long_lived_tasks(cli: &Cli) -> Res<(ErrorRx, JoinHandles)> {
    let mut to_close = Vec::new();
    let mut thread_hnds = Vec::new();

    let (ready_sx, ready_rx) = mpsc::channel();
    let (error_sx, error_rx) = mpsc::channel();
    let long_lived_channels = get_long_lived_channels(cli);
    let window_foreground_comps = get_window_foreground_components(cli);

    // Binds / pipe server / window watch
    if window_foreground_comps.contains(WindowForegroundComponents::BINDS) {
        thread_hnds.push(pipe_server::spawn(ready_sx.clone(), long_lived_channels.sxs.window_foreground.clone(), error_sx.clone()));
    }
    thread_hnds.push(window_watch::spawn(window_foreground_comps, long_lived_channels.sxs, ready_sx, error_sx.clone()));

    // Window foreground/shift
    if let Some(hook_mgr_tid) = receive_ready(&mut to_close, ready_rx) {
        bitflags_match!(long_lived_channels.enabled, {
            EnabledChannels::WINDOW_FOREGROUND => {
                thread_hnds.push(window_foreground::spawn(window_foreground_comps, long_lived_channels.rxs.window_foreground.unwrap(), hook_mgr_tid, error_sx.clone()));
            },
            EnabledChannels::WINDOW_SHIFT => {
                thread_hnds.push(window_shift::spawn(long_lived_channels.rxs.window_shift.unwrap(), error_sx.clone()));
            },
            EnabledChannels::all() => {
                thread_hnds.push(window_foreground::spawn(window_foreground_comps, long_lived_channels.rxs.window_foreground.unwrap(), hook_mgr_tid, error_sx.clone()));
                thread_hnds.push(window_shift::spawn(long_lived_channels.rxs.window_shift.unwrap(), error_sx.clone()));
            },
            _ => ()
        });

        // Config watch
        let (sx, rx) = mpmc::unbounded();
        let mut watcher = notify_db::new_debouncer(Duration::from_millis(500), None, sx)?;

        let watch_path = unsafe { CURRENT_EXE_DIR.get_unchecked().join(CONFIG_FILE_NAME) };
        watcher.watch(&watch_path, notify::RecursiveMode::NonRecursive)?;

        to_close.push(LongLivedTask::ConfigWatch(watcher));
        thread_hnds.push(config_watch::spawn(hook_mgr_tid, rx, error_sx.clone()));
    }

    let shutdown_info = ShutdownInfo {
        to_close: Mutex::new(to_close),
        ..default!()
    };
    SHUTDOWN_INFO.set(shutdown_info).unwrap();

    // Tray
    thread_hnds.push(tray::spawn());

    Ok((error_rx, thread_hnds))
}

fn receive_ready(to_close: &mut Vec<LongLivedTask>, rx: mpsc::Receiver<ReadyMsg>) -> Option<Tid> {
    let mut window_watch_tid = None;

    for msg in rx.iter() {
        match msg {
            ReadyMsg::PipeServer => to_close.push(LongLivedTask::PipeServer),
            ReadyMsg::WindowWatch(tid) => {
                to_close.push(LongLivedTask::WindowWatch(tid));
                window_watch_tid = Some(tid);
            }
        }
    }

    window_watch_tid
}

fn begin(cli: Cli, cli_path_kind: CliPathKind) -> Res<()> {
    // Audio
    if let Some(name) = cli.set_endpoint.as_ref() {
        set_endpoint(name.as_str()).unwrap_or_else(|err| {
            let ErrLoc { var, x, .. } = &err;

            match var.inner() {
                ErrVar::UnknownEndpoint => error_alert(format!("{}: {var}: {name}, {x}", module_path!())),
                ErrVar::FailedSpawnCommand { inner, cmd } => error_alert(format!("{}: failed to spawn app for endpoint: {}, cmd: {}: {}", module_path!(), name, cmd, inner)),
                _ => error_alert(format!("{}: failed to set endpoint: {}: {}", module_path!(), name, err))
            }
        });
    }

    if let Some(name) = cli.set_eq.as_ref() {
        set_eq(name).unwrap_or_else(|err| {
            let ErrLoc { var, x, .. } = &err;

            match var.inner() {
                ErrVar::UnknownEqApoConfigName => error_alert(format!("{}: {var}: {name}, {x}", module_path!())),
                _ => error_alert(format!("{}: failed to set eq: {}: {}", module_path!(), name, err))
            }
        });
    }

    // Display
    if let Some(value) = cli.set_display_brightness {
        attempt(|| set_vcp_feature(VCP_FEATURE_BRIGHTNESS, value), 4, Duration::from_millis(250))
            .unwrap_or_else(|err| {
                error_alert(format!("{}: failed to set display brightness: {}", module_path!(), err));
            });
    }

    if cli.toggle_display_mode {
        _ = set_display_mode(SetDisplayModeOp::Toggle).inspect_err(|err| {
            error_alert(format!("{}: failed to toggle display mode: {}", module_path!(), err));
        });
    }

    // Games
    if let Some(name) = cli.launch_game.as_ref() {
        let system = System::new();

        games::launch(name, &cli, system).unwrap_or_else(|err| {
            error_alert(format!("{}: failure launching game: {}: {}", module_path!(), name, err));
        });
    }

    // Media
    if cli.maintain_sample_rate {
        video::create_maintain_sample_rate_guard().unwrap_or_else(|err| {
            error_alert(format!("{}: failed to create maintain-sample-rate guard: {}", module_path!(), err));
        });
    }

    if let Some(path_str) = cli.path.as_ref() &&
        let CliPathKind::Media = cli_path_kind
    {
        (|| -> Res<()> {
            let path = Path::new(path_str).confirm()?;

            if path.is_file() {
                let ext = path.get_file_ext()?;

                match get_file_kind(ext) {
                    FileKind::Vid => video::launch_mpv(path, video::MaintainSampleRate::CheckGuard, false)?,
                    _ => Err(ErrVar::InvalidFileExt)?
                }
            }

            Ok(())
        })()
        .unwrap_or_else(|err| {
            error_alert(format!("{}: failed to handle path: {}: {}", module_path!(), path_str, err));
        });
    }

    if cli.media_browser {
        gui::begin(gui::GuiKind::MediaBrowser).unwrap_or_else(|err| {
            error_alert(format!("{}: failed to launch media browser: {}", module_path!(), err));
        });
    }

    // Long-lived tasks
    if cli.binds || cli.taskbar || cli.window_shift {
        match init_long_lived_tasks(&cli) {
            Ok((error_rx, thread_hnds)) => {
                for msg in error_rx.iter() {
                    error_alert(msg);
                }

                for hnd in thread_hnds {
                    _ = hnd.join();
                }
            }
            Err(err) => error_alert(format!("{}: failure initializing long-lived tasks: {}", module_path!(), err))
        }
    }

    info!("{}: o/", module_path!());

    Ok(())
}

fn init() -> Res<(Cli, CliPathKind)> {
    set_process_priority(Priority::Normal)?;

    let current_exe_path = env::current_exe()?;
    let current_exe_dir = current_exe_path.get_dir()?;
    let current_exe_file_name = current_exe_path.get_file_name()?;
    CURRENT_EXE_DIR.set(current_exe_dir.into()).unwrap();
    CURRENT_EXE_FILE_NAME.set(current_exe_file_name.into()).unwrap();
    env::set_current_dir(current_exe_dir)?; // For relative path lookups

    // Parse Cli
    let (cli, cli_path_kind) = parse_cli()?;

    // Help
    if cli.help {
        Err(ErrVar::Clap(clap::error::Error::new(clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand)))?;
    }

    // Create Log file
    let prefix = if cli.media_browser  {
        "gui"
    } else if cli.binds || cli.taskbar || cli.window_shift {
        "long-lived"
    } else {
        "blip"
    };
    let stamp = chrono::Local::now().format("%d_%m_%Y_%H-%M-%S");

    let log_dir = current_exe_path.with_file_name("logs");
    let log_archives_dir = log_dir.join("archives");
    let log_file_name = format!("{}_{}.log", prefix, stamp);
    let log_file_link_name = format!("{}.log", prefix);
    let log_path = log_archives_dir.join(log_file_name);
    let log_link_path = log_dir.join(log_file_link_name);

    {
        use simplelog::*;

        fs::create_dir_all(&log_dir)?;
        let log_file = File::options()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&log_path)?;

        let logger_config = ConfigBuilder::new()
            .add_filter_ignore_str("eframe")
            .add_filter_ignore_str("egui")
            .add_filter_ignore_str("wgpu")
            .set_thread_mode(ThreadLogMode::IDs)
            .set_thread_level(LevelFilter::Error)
            .set_thread_padding(ThreadPadding::Left(2))
            .set_time_offset_to_local()?
            .build();
        CombinedLogger::init(
            vec![
                #[cfg(feature = "dbg_console")]
                TermLogger::new(LevelFilter::Trace, logger_config.clone(), TerminalMode::Mixed, ColorChoice::Never),
                WriteLogger::new(LevelFilter::Info, logger_config, log_file)
            ]
        )?;
    }

    // Relink current log file
    if log_link_path.try_exists().unwrap_or(false) {
        fs::remove_file(&log_link_path)?;
    }
    fs::hard_link(log_path, log_link_path)?;

    // Delete old log files
    let read_dir = log_archives_dir.read_dir()?;
    std::thread::spawn(move || {
        let mut log_dir_entries = read_dir.filter_map(|dir_entry| {
            dir_entry.map_err(into!()).and_then(|dir_entry| -> Res<_> {
                let path = dir_entry.path();
                let file_name = path.get_file_name()?;
                let ext = path.get_file_ext()?;

                match file_name.starts_with(prefix) && ext.eq_ignore_ascii_case("log") {
                    true => Ok(Some(dir_entry)),
                    false => Ok(None)
                }
            })
            .unwrap_or_else(|err| {
                error!("{}: failed to read log file: {}", module_path!(), err);

                None
            })
        })
        .collect::<Vec<_>>();

        log_dir_entries.sort_by_key(|entry| entry.metadata().and_then(|meta| meta.modified()).unwrap_or(SystemTime::UNIX_EPOCH));

        let delete_count = log_dir_entries.len().saturating_sub(6);
        for old in log_dir_entries.iter().take(delete_count) {
            let path = old.path();

            fs::remove_file(&path).unwrap_or_else(|err| error!("{}: failed to delete log file: {}, {}", module_path!(), path.display(), err));
        }
    });

    // Send panic messages to log
    log_panics::init();

    // Config
    let config = config::load().map_err(|err| err.msg("failed to load config"))?;
    CONFIG.set(RwLock::new(config)).map_err(|_| ErrVar::FailedSetConfig)?;

    Ok((cli, cli_path_kind))
}

pub fn entry() -> Res<()> {
    match init() {
        Ok((cli, cli_path_kind)) => begin(cli, cli_path_kind),
        Err(err) => {
            if let ErrVar::Clap(inner) = err.var() && inner.kind() == clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand {
                let long_help = cli::Cli::command().render_long_help();
                let long_help = long_help.to_string();

                gui::begin(gui::GuiKind::Info { msg: long_help })?;

                return Ok(())
            }

            error_alert(format!("{}: failed to init: {}", module_path!(), err));

            Err(err)
        }
    }
}
