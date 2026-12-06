#![cfg_attr(all(windows, feature = "gui-subsystem"), windows_subsystem = "windows")]

mod app;
mod appearance;
mod clipboard;
mod config;
mod distros;
mod editor;
mod images;
mod input;
mod jumplist;
mod kitty;
mod latency;
mod links;
mod nvim;
mod os_events;
mod pointer;
#[cfg(target_os = "macos")]
mod macos;
mod preview;
mod renderer;
mod scrollbar;
mod settings;
mod snapshot;
mod ui_img;
mod vsync;
mod wallpaper;
mod window_state;

use anyhow::Result;
use winit::event_loop::{ControlFlow, EventLoop};

use app::UserEvent;

const INITIAL_GRID: (u64, u64) = (100, 30);

// Started from a terminal on macOS, hand over to a copy of this process in the
// background and give the shell back, like `open` and `mvim`. --wait stays.
#[cfg(target_os = "macos")]
fn detach(config: &config::Config) -> Result<bool> {
    use std::io::IsTerminal;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    if config.wait || config.hidden || !std::io::stdin().is_terminal() {
        return Ok(false);
    }
    Command::new(std::env::current_exe()?)
        .args(std::env::args_os().skip(1))
        .env(nvim::CHILD_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    Ok(true)
}

fn main() -> Result<()> {
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    let child = nvim::take_child_flag();
    let config = config::Config::load(std::env::args().skip(1))?;
    #[cfg(target_os = "macos")]
    if !child && detach(&config)? {
        return Ok(());
    }

    env_logger::Builder::new()
        .parse_filters(&config.log_filter)
        .format_timestamp_millis()
        .init();
    log::info!("config: {config:?}");
    nvim::prefetch_login_env();
    let mut config = config;
    config.nvim.setup = appearance::system()
        .map(|theme| appearance::startup_cmd(theme, config.system_background));

    let fonts = std::thread::Builder::new().name("fonts".into()).spawn(|| {
        let start = std::time::Instant::now();
        let system = cosmic_text::FontSystem::new();
        log::info!("system fonts loaded in {:?}", start.elapsed());
        system
    })?;

    let mut builder = EventLoop::<UserEvent>::with_user_event();
    #[cfg(windows)]
    if config.hidden {
        snapshot::install(&mut builder);
    }
    // winit's default menu quits with Cmd+Q right away, unsaved buffers or not.
    // Without it Cmd+Q reaches the window and asks Neovim with `:confirm qa`.
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        builder.with_default_menu(false);
    }
    let event_loop = builder.build()?;
    #[cfg(windows)]
    snapshot::set_proxy(event_loop.create_proxy());
    #[cfg(target_os = "macos")]
    macos::install(event_loop.create_proxy());
    event_loop.set_control_flow(ControlFlow::Wait);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("nvim-rpc")
        .enable_all()
        .build()?;
    let (cols, rows) = INITIAL_GRID;
    let (nvim_tx, nvim_rx) = tokio::sync::mpsc::unbounded_channel();
    runtime.spawn(nvim::run(
        config.nvim.clone(),
        config.multigrid,
        nvim::LuaFeatures {
            ui_img: config.ui_img,
            multicursor: config.multicursor,
        },
        cols,
        rows,
        event_loop.create_proxy(),
        nvim_rx,
    ));

    let mut app = app::App::new(config, fonts, nvim_tx, event_loop.create_proxy());
    event_loop.run_app(&mut app)?;
    runtime.shutdown_timeout(std::time::Duration::from_millis(500));
    app.exit_result()
}
