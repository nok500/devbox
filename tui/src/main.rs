mod app;
mod browser;
mod docker;
mod images;
mod prune;
mod remote;
mod ui;
mod workspace;

use app::App;

fn main() {
    // If the app panics mid-draw, restore the terminal before unwinding so
    // the user's shell is not left in raw mode / alternate screen.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::event::DisableMouseCapture
        );
        ratatui::restore();
        default_hook(info);
    }));

    let mut app = App::new();
    app.refresh();
    if let Err(err) = ratatui::run(|terminal| app.run(terminal)) {
        eprintln!("devbox-tui: {err}");
        std::process::exit(1);
    }
}