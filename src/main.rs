#![cfg_attr(all(windows, feature = "gui-subsystem"), windows_subsystem = "windows")]

mod app;
mod clipboard;
mod config;
mod distros;
mod editor;
mod input;
mod jumplist;
mod kitty;
mod latency;
mod links;
mod nvim;
mod os_events;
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

fn main() -> Result<()> {
    let config = config::Config::load(std::env::args().skip(1))?;

    env_logger::Builder::new()
        .parse_filters(&config.log_filter)
        .format_timestamp_millis()
        .init();
    log::info!("config: {config:?}");
    nvim::prefetch_login_env();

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
