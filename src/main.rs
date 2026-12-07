#![cfg_attr(all(windows, feature = "gui-subsystem"), windows_subsystem = "windows")]

mod app;
mod appearance;
mod clipboard;
mod config;
mod desktop;
mod distros;
mod editor;
mod geometry;
mod images;
mod input;
mod jumplist;
mod kitty;
mod latency;
mod links;
mod markdown;
mod mdwin;
mod nvim;
mod os_events;
mod pacing;
mod platform;
mod pointer;
mod preview;
mod renderer;
mod reveal;
mod scrollbar;
mod settings;
mod snapshot;
mod synced;
mod ui_img;
mod vsync;
mod wallpaper;
mod window_state;

use anyhow::Result;
use winit::event_loop::{ControlFlow, EventLoop};

use app::UserEvent;

const INITIAL_GRID: (u64, u64) = (100, 30);

fn main() -> Result<()> {
    let child = nvim::take_child_flag();
    let config = config::Config::load(std::env::args().skip(1))?;
    if platform::detach(&config, child)? {
        return Ok(());
    }

    env_logger::Builder::new()
        .parse_filters(&config.log_filter)
        .format_timestamp_millis()
        .init();
    log::info!("config: {config:?}");
    nvim::prefetch_login_env();
    let mut config = config;
    config.nvim.setup =
        appearance::system().map(|theme| appearance::startup_cmd(theme, config.system_background));

    let fonts = std::thread::Builder::new().name("fonts".into()).spawn(|| {
        let start = std::time::Instant::now();
        let system = cosmic_text::FontSystem::new();
        log::info!("system fonts loaded in {:?}", start.elapsed());
        system
    })?;

    let mut builder = EventLoop::<UserEvent>::with_user_event();
    platform::configure_event_loop(&mut builder, &config);
    let event_loop = builder.build()?;
    platform::install(&event_loop);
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
            markdown_hover: config.markdown_hover,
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
