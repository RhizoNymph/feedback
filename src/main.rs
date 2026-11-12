mod app;
mod audio;
mod engine;
mod device;
#[cfg(test)]
mod examples;
mod gdtf;
mod graph;
mod julia;
mod library;
mod light_script;
mod lights;
mod link;
mod live_bridge;
mod mapping;
mod model;
mod perform;
mod push2;
mod midi;
mod ndi;
mod notes;
mod modulation;
mod renderer;
mod script;
mod terminal;
mod tweak;
mod settings;
mod shader_export;
mod shaders;
mod segment;
mod video;
mod world;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

/// Ask hybrid-graphics drivers for the discrete GPU (see build.rs).
#[unsafe(no_mangle)]
#[used]
pub static NvOptimusEnablement: u32 = 1;
#[unsafe(no_mangle)]
#[used]
pub static AmdPowerXpressRequestHighPerformance: u32 = 1;

fn main() {
    // Projects live in the directory given on the command line, or the current one.
    let project_dir = std::env::args_os()
        .nth(1)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().expect("current dir"));

    // The asset source supplies the component icons (the panes' maximize and restore buttons).
    gpui_kit::application().with_assets(gpui_kit::assets::Assets::new("")).run(move |cx| {
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);
        app::bind_keys(cx);

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1600.), px(960.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("feedback".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (main, _) = gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| app::FeedbackApp::new(project_dir, window, cx))
        })
        .expect("failed to open window");
        // Output windows can come and go; closing the main window quits.
        let main_id = main.window_id();
        cx.on_window_closed(move |cx, id| {
            if id == main_id {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
