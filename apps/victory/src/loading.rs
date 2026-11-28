//! The loading bar before the title starts (`VICTORY_PRELOAD=1`): the
//! pipelines earlier runs drew with are made first
//! (`victory_hle::preload_pipelines`), and the console shows how far that
//! is and how long it still takes. Enter starts the title at once; the rest
//! are then made while it runs, as without the bar.

use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use victory_hle::preload_pipelines::{self as preload, Progress};

/// Set by Enter in the console.
static STOP: AtomicBool = AtomicBool::new(false);

/// Width of the bar in characters.
const WIDTH: usize = 40;

/// Makes the pipelines and shows the bar, if `VICTORY_PRELOAD=1`.
pub fn run() {
    if !preload::on() {
        return;
    }
    let console = std::io::stdout().is_terminal();
    println!();
    victory_core::say!("Loading the pipelines earlier runs drew with, before the game starts.");
    if console && std::io::stdin().is_terminal() {
        victory_core::say!("Enter: start the game now (the rest are then made while it runs).");
        // (A read of nothing, the end of the input, is no Enter.)
        let _ = std::thread::Builder::new().name("victory-loading-keys".into()).spawn(|| {
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {
                STOP.store(true, Ordering::Relaxed);
            }
        });
    }
    let mut tenth = usize::MAX;
    let mut show = |p: &Progress| {
        if p.total == 0 {
            return;
        }
        // Every tenth into the log as well (on a console, the bar redrawn in
        // place is the console's alone).
        let new_tenth = p.done * 10 / p.total != tenth;
        if new_tenth {
            tenth = p.done * 10 / p.total;
        }
        if console {
            print!("\r{}", bar(p));
            let _ = std::io::stdout().flush();
            if new_tenth {
                victory_core::logging::note_console(&bar(p));
            }
        } else if new_tenth {
            victory_core::say!("{}", bar(p));
        }
    };
    let p = preload::run(&mut show, &STOP);
    if console && p.total > 0 {
        println!();
    }
    victory_core::say!("{}", summary(&p));
    println!();
}

/// `[#####-----]  50%  1470 of 2939  about 1:10 left`
fn bar(p: &Progress) -> String {
    let total = p.total.max(1);
    let filled = (p.done * WIDTH / total).min(WIDTH);
    let left = p.seconds_left().map(|s| format!("  about {} left", clock(s))).unwrap_or_default();
    format!(
        "[{}{}] {:>3}%  {} of {}{left}    ",
        "#".repeat(filled),
        "-".repeat(WIDTH - filled),
        p.done * 100 / total,
        p.done,
        p.total
    )
}

/// The line after the bar.
fn summary(p: &Progress) -> String {
    if p.total == 0 {
        return "No pipelines known from earlier runs yet (or VICTORY_PIPELINE_BOOK is off): this run makes \
                them while it plays, the next one loads them here."
            .into();
    }
    let mut line = format!(
        "{} of {} pipelines ready in {} ({} from the library, {} compiled by the driver",
        p.done,
        p.total,
        clock(p.seconds),
        p.loaded,
        p.compiled
    );
    if p.refused > 0 {
        line += &format!(", {} refused", p.refused);
    }
    line.push(')');
    if p.done < p.total {
        line += &format!("; the other {} are made while the game runs", p.total - p.done);
    }
    line.push('.');
    line
}

/// `m:ss`, or `h:mm:ss` from an hour on.
fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_shows_the_share_made_and_the_time_left() {
        let p = Progress { total: 200, done: 50, seconds: 20.0, ..Default::default() };
        let line = bar(&p);
        assert!(line.starts_with(&format!("[{}{}]", "#".repeat(10), "-".repeat(30))), "{line}");
        assert!(line.contains(" 25%  50 of 200  about 1:00 left"), "{line}");
        let done = Progress { total: 3, done: 3, seconds: 5.0, ..Default::default() };
        assert!(bar(&done).starts_with(&format!("[{}]", "#".repeat(WIDTH))));
        assert!(!bar(&done).contains("left"));
    }

    #[test]
    fn the_summary_says_what_came_from_where() {
        let p = Progress { total: 10, done: 8, refused: 1, loaded: 6, compiled: 2, seconds: 75.0, ..Default::default() };
        assert_eq!(
            summary(&p),
            "8 of 10 pipelines ready in 1:15 (6 from the library, 2 compiled by the driver, 1 refused); \
             the other 2 are made while the game runs."
        );
        assert!(summary(&Progress::default()).starts_with("No pipelines known"));
    }

    #[test]
    fn clocks_read_as_minutes_and_hours() {
        assert_eq!(clock(59.6), "1:00");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(clock(-1.0), "0:00");
    }
}
