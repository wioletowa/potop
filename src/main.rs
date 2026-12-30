mod gpu;
mod procs;
mod smart;
mod sys;
mod term;
mod theme;
mod ui;
mod util;
mod worker;

use std::sync::atomic::Ordering;
use std::time::Instant;

const HELP: &str = "potop: system monitor for the terminal

Usage: potop [--connect-matugen | --help | --version]

  --connect-matugen  add potop to ~/.config/matugen/config.toml

Keys follow btop: h shows them all, Esc opens settings, p changes the layout,
+ and - change the update interval, q quits.";

fn main() {
    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("--help" | "-h") => return println!("{HELP}"),
        Some("--version" | "-V") => return println!("potop {}", env!("CARGO_PKG_VERSION")),
        Some("--connect-matugen") => match theme::connect_matugen() {
            Ok(s) => return println!("{s}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        },
        Some(a) => {
            eprintln!("potop: unknown option {a}\n\n{HELP}");
            std::process::exit(2);
        }
    }
    let var = |k| std::env::var(k).unwrap_or_default();
    let truecolor = matches!(var("COLORTERM").as_str(), "truecolor" | "24bit")
        || ["kitty", "foot", "direct", "ghostty", "alacritty", "pintty"].iter().any(|t| var("TERM").contains(t));
    let mut app = ui::App::new(theme::Settings::load());
    app.truecolor = truecolor;
    if !term::enter() {
        eprintln!("potop: needs a terminal");
        std::process::exit(1);
    }
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| {
        term::leave();
        hook(i);
    }));
    let (w, h) = term::size();
    let mut screen = term::Screen::new(w, h, truecolor);
    if app.wants_colors() {
        // A short wait for the answer, so that the first frame already has the right colours.
        app.ask_colors = false;
        term::ask_colors();
        let until = Instant::now() + std::time::Duration::from_millis(100);
        // Every terminal answers the last question, so a silent one does not cost the whole wait.
        while app.wants_colors() && !app.answered && Instant::now() < until {
            term::wait(20).into_iter().flatten().for_each(|e| app.event(e));
        }
    }
    while !app.quit && !term::QUIT.load(Ordering::Relaxed) {
        if Instant::now() >= app.next {
            app.tick();
        }
        let (w, h) = term::size();
        if (w, h) != (screen.w, screen.h) {
            screen.resize(w, h);
        }
        if std::mem::take(&mut app.ask_colors) {
            term::ask_colors();
        }
        app.draw(&mut screen);
        term::write_all(&screen.diff());
        // +1: poll counts whole milliseconds, and waking early would spin once.
        let ms = app.next.saturating_duration_since(Instant::now()).as_millis() as i32 + 1;
        let Some(events) = term::wait(ms) else { break };
        for e in events {
            if e == term::Event::Ctrl('l') {
                screen.redraw();
            }
            app.event(e);
        }
        if std::mem::take(&mut app.suspend) {
            term::suspend();
            screen.redraw();
        }
    }
    term::leave();
}
