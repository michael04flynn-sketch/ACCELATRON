//! Insight, frame: the frame's anatomy: which path set each frame's length
//! (the title's own threads, our submitting thread, the card), what the title
//! waited for, and what happened in the frames that took longest (see
//! `super`).
//!
//! Each presented frame's row of [`crate::frames`] (noted with the insight
//! on, with or without the CSV file) comes here as a [`Frame`]; every 5 s one
//! "insight frame:" line gives the window's frames, the share bound by each
//! path ([`Frame::bound`]) with their frame times in [`HIST_MS`] buckets, and
//! the average frame field by field; and one "insight frame spike:" line each
//! the up to [`SPIKES`] slowest frames over [`SPIKE_MS`] with every field of
//! theirs and what most likely made them long ([`Frame::cause`]).
//!
//! Why: on the console the title's frame is its own threads' work and the
//! card's. Here a frame can also wait for work that does not exist there: our
//! submitting thread preparing (copies, texture refreshes), sending and
//! landing the title's submissions, our list threads translating its lists,
//! guard faults and page-mapping copies inside its calls. In the RTX 5060 Ti
//! run of 2026-11-28 (6 fps in cutscenes, about 10 in free play, the card
//! about 43 % busy) the title's threads waited 42 of 87 ms a frame at its
//! presents for our line: these lines say for what.

use std::sync::Mutex;
use std::time::Instant;

/// A frame is the card's when it was busy (work of ours queued) for this
/// share of the frame or more.
pub(crate) const CARD_SHARE: f64 = 0.9;
/// A frame is our submission line's when the title's threads waited for it
/// for this share of the frame or more (and it is not the card's).
pub(crate) const SUBMIT_SHARE: f64 = 0.25;
/// Frames over this long get a line of their own (ms).
pub(crate) const SPIKE_MS: f64 = 100.0;
/// At most this many of them a window, the slowest.
pub(crate) const SPIKES: usize = 5;
/// The upper edges of the frame-time buckets of the "hist_" fields (ms; a
/// last bucket for the longer ones): 30 fps and better, 20, 15, 10, ...
pub(crate) const HIST_MS: [f64; 8] = [34.0, 50.0, 67.0, 100.0, 150.0, 200.0, 300.0, 500.0];
/// The most frames a window keeps (more come only if its lines are late).
const MOST: usize = 4096;

/// One presented frame: since the present before, in ms where not said
/// otherwise; the threads' times are what they spent within it. From the
/// frames' row ([`crate::frames`], whose columns have the same names).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Frame {
    /// The row's number and its time since the first row (s).
    pub(crate) frame: u64,
    pub(crate) t_s: f64,
    pub(crate) frame_ms: f64,
    /// The card had nothing of ours queued.
    pub(crate) card_idle_ms: f64,
    /// Our submitting thread: in the line's work (preparing, sending, after
    /// the sending, presents; its waits for the card inside), standing for a
    /// submission whose lists our list threads were still translating, and
    /// standing at a queue's wait not met. The rest it had nothing to do.
    pub(crate) submit_busy_ms: f64,
    pub(crate) submit_for_lists_ms: f64,
    pub(crate) submit_for_waits_ms: f64,
    /// Of its work: preparing (the frame line's), of that title memory copies
    /// and texture refreshes (ms, MB); waiting for the card in submissions.
    pub(crate) prepare_ms: f64,
    pub(crate) copy_ms: f64,
    pub(crate) copy_mb: f64,
    pub(crate) texture_ms: f64,
    pub(crate) texture_mb: f64,
    pub(crate) card_wait_ms: f64,
    /// The thread that copies back (lands flights): its time, and the bytes.
    pub(crate) back_ms: f64,
    pub(crate) back_mb: f64,
    /// Our list threads, all together: translating the title's lists, and of
    /// that (or of the title's recording threads without them) waiting for
    /// pipelines and the pass that uploads textures picked by index.
    pub(crate) translate_ms: f64,
    pub(crate) pipeline_wait_ms: f64,
    pub(crate) texture_pass_ms: f64,
    /// The title's threads: waiting for our line at presents, for room in it,
    /// in drains (read-backs, fence waits that need what was submitted sent);
    /// sleeping for its frame clock; in page-mapping copies (and the pages);
    /// in guard faults of its writes (and how many).
    pub(crate) present_wait_ms: f64,
    pub(crate) room_wait_ms: f64,
    pub(crate) drain_wait_ms: f64,
    pub(crate) frame_wait_ms: f64,
    pub(crate) page_map_ms: f64,
    pub(crate) page_map_pages: f64,
    pub(crate) guard_faults: f64,
    pub(crate) guard_fault_ms: f64,
    /// DirectStorage requests done (MB delivered, ms of its workers).
    pub(crate) dstorage_mb: f64,
    pub(crate) dstorage_ms: f64,
    /// Draws run and dropped, pipelines not made yet.
    pub(crate) draws: f64,
    pub(crate) dropped: f64,
    pub(crate) pipelines_waiting: f64,
}

/// Which path set a frame's length ([`Frame::bound`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bound {
    Card,
    Submit,
    Title,
}

impl Bound {
    pub(crate) const ALL: [Bound; 3] = [Bound::Card, Bound::Submit, Bound::Title];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Bound::Card => "card",
            Bound::Submit => "submit",
            Bound::Title => "title",
        }
    }
}

impl Frame {
    /// The card was busy: work of ours queued.
    pub(crate) fn card_busy_ms(&self) -> f64 {
        (self.frame_ms - self.card_idle_ms).max(0.0)
    }

    /// Our submitting thread had nothing to do (the line was empty: the
    /// title had not submitted).
    pub(crate) fn submit_idle_ms(&self) -> f64 {
        (self.frame_ms - self.submit_busy_ms - self.submit_for_lists_ms - self.submit_for_waits_ms)
            .max(0.0)
    }

    /// Whether submissions went through the line of our submitting thread
    /// (`crate::queue::behind`): it works every frame, at least to present.
    pub(crate) fn lane(&self) -> bool {
        self.submit_busy_ms > 0.0
    }

    /// What the title's threads waited for our submitting: with the line, at
    /// presents, for room in it, in drains; without it (the title's thread
    /// submits itself), its time in our submissions: preparing, and waiting
    /// for the card.
    pub(crate) fn waited_for_us_ms(&self) -> f64 {
        if self.lane() {
            self.present_wait_ms + self.room_wait_ms + self.drain_wait_ms
        } else {
            self.prepare_ms + self.card_wait_ms
        }
    }

    /// Which path set the frame's length:
    /// - the card's: it was busy (work of ours queued) for [`CARD_SHARE`] of
    ///   the frame or more;
    /// - else our submission line's: the title's threads waited for it
    ///   ([`Frame::waited_for_us_ms`]) for [`SUBMIT_SHARE`] of the frame or
    ///   more: the title had the next frame ready, and our submitting thread
    ///   (or the list threads it stood for) had not sent the one before;
    /// - else the title's own threads': its CPU work, as on the console,
    ///   with what our code does inside its calls (guard faults, page-mapping
    ///   copies), which [`Frame::cause`] names.
    pub(crate) fn bound(&self) -> Bound {
        if self.card_busy_ms() >= CARD_SHARE * self.frame_ms {
            Bound::Card
        } else if self.waited_for_us_ms() >= SUBMIT_SHARE * self.frame_ms {
            Bound::Submit
        } else {
            Bound::Title
        }
    }

    /// The largest part of the path that set the frame's length, as a word
    /// for the log:
    /// - `card`;
    /// - of our line: `lists_pipelines`, `lists_textures`, `lists_translating`
    ///   (our submitting thread stood for list threads that waited for
    ///   pipelines, ran the texture pass, or just translated, whichever took
    ///   most of their time), `waits` (it stood at a queue's wait), `copies`,
    ///   `textures`, `preparing` (the rest of it), `card_wait` (waiting for
    ///   the card in submissions), `sending` (the rest of its work: sending,
    ///   after the sending, presents);
    /// - of the title: `page_map`, `faults`, `frame_wait` (its frame clock),
    ///   `waited` (for our line, under the share that makes a frame ours),
    ///   `title_work` (the rest: the title's own work).
    pub(crate) fn cause(&self) -> &'static str {
        let largest = |parts: &[(&'static str, f64)]| {
            parts
                .iter()
                .copied()
                .fold(("", f64::MIN), |a, b| if b.1 > a.1 { b } else { a })
                .0
        };
        match self.bound() {
            Bound::Card => "card",
            Bound::Submit => {
                let copies = self.copy_ms;
                let textures = self.texture_ms;
                let preparing = (self.prepare_ms - copies - textures).max(0.0);
                let sending = (self.submit_busy_ms - self.prepare_ms - self.card_wait_ms).max(0.0);
                let ours = largest(&[
                    ("lists", self.submit_for_lists_ms),
                    ("waits", self.submit_for_waits_ms),
                    ("copies", copies),
                    ("textures", textures),
                    ("preparing", preparing),
                    ("card_wait", self.card_wait_ms),
                    ("sending", sending),
                ]);
                if ours != "lists" {
                    return ours;
                }
                let translating =
                    (self.translate_ms - self.pipeline_wait_ms - self.texture_pass_ms).max(0.0);
                match largest(&[
                    ("pipelines", self.pipeline_wait_ms),
                    ("textures", self.texture_pass_ms),
                    ("translating", translating),
                ]) {
                    "pipelines" => "lists_pipelines",
                    "textures" => "lists_textures",
                    _ => "lists_translating",
                }
            }
            Bound::Title => {
                let ours = self.page_map_ms
                    + self.guard_fault_ms
                    + self.frame_wait_ms
                    + self.waited_for_us_ms();
                largest(&[
                    ("page_map", self.page_map_ms),
                    ("faults", self.guard_fault_ms),
                    ("frame_wait", self.frame_wait_ms),
                    ("waited", self.waited_for_us_ms()),
                    ("title_work", (self.frame_ms - ours).max(0.0)),
                ])
            }
        }
    }

    /// Every field but the number and the time, with the derived ones, by
    /// name (ms where the name does not say otherwise), as the lines give them.
    pub(crate) fn fields(&self) -> [(&'static str, f64); 34] {
        [
            ("frame_ms", self.frame_ms),
            ("card_busy_ms", self.card_busy_ms()),
            ("card_idle_ms", self.card_idle_ms),
            ("submit_busy_ms", self.submit_busy_ms),
            ("submit_for_lists_ms", self.submit_for_lists_ms),
            ("submit_for_waits_ms", self.submit_for_waits_ms),
            ("submit_idle_ms", self.submit_idle_ms()),
            ("prepare_ms", self.prepare_ms),
            ("copy_ms", self.copy_ms),
            ("copy_mb", self.copy_mb),
            ("texture_ms", self.texture_ms),
            ("texture_mb", self.texture_mb),
            ("card_wait_ms", self.card_wait_ms),
            ("back_ms", self.back_ms),
            ("back_mb", self.back_mb),
            ("translate_ms", self.translate_ms),
            ("pipeline_wait_ms", self.pipeline_wait_ms),
            ("texture_pass_ms", self.texture_pass_ms),
            ("waited_for_us_ms", self.waited_for_us_ms()),
            ("present_wait_ms", self.present_wait_ms),
            ("room_wait_ms", self.room_wait_ms),
            ("drain_wait_ms", self.drain_wait_ms),
            ("frame_wait_ms", self.frame_wait_ms),
            ("page_map_ms", self.page_map_ms),
            ("page_map_pages", self.page_map_pages),
            ("guard_faults", self.guard_faults),
            ("guard_fault_ms", self.guard_fault_ms),
            ("dstorage_mb", self.dstorage_mb),
            ("dstorage_ms", self.dstorage_ms),
            ("draws", self.draws),
            ("dropped", self.dropped),
            ("pipelines_waiting", self.pipelines_waiting),
            ("lane", f64::from(u8::from(self.lane()))),
            (
                "title_ms",
                (self.frame_ms - self.waited_for_us_ms()).max(0.0),
            ),
        ]
    }
}

/// The frames of the window being gathered.
struct Window {
    frames: Vec<Frame>,
    began: Option<Instant>,
    /// Frames past [`MOST`], not kept.
    left_out: u64,
}

static WINDOW_NOW: Mutex<Window> = Mutex::new(Window {
    frames: Vec::new(),
    began: None,
    left_out: 0,
});

/// Whether frames are noted for these lines (the insight's switch).
pub(crate) fn on() -> bool {
    super::on()
}

/// A frame was presented (`crate::frames`, on the presenting thread: a lock
/// no one else holds but the line's thread for a moment every 5 s).
pub(crate) fn note(frame: Frame) {
    if !on() || frame.frame_ms <= 0.0 {
        return;
    }
    let mut window = WINDOW_NOW.lock().unwrap_or_else(|e| e.into_inner());
    if window.frames.len() < MOST {
        window.frames.push(frame);
    } else {
        window.left_out += 1;
    }
}

/// The window's lines (`super::flush`, once a window of 5 s has passed).
pub(crate) fn flush(_frames: f64) {
    let now = Instant::now();
    let (frames, left_out, secs) = {
        let mut window = WINDOW_NOW.lock().unwrap_or_else(|e| e.into_inner());
        let began = *window.began.get_or_insert(now);
        // (`super::flush` calls once a window has passed.)
        window.began = Some(now);
        (
            std::mem::take(&mut window.frames),
            std::mem::take(&mut window.left_out),
            now.duration_since(began).as_secs_f64(),
        )
    };
    for line in lines(&frames, secs, left_out) {
        tracing::info!("{line}");
    }
}

/// The lines of a window of `secs` seconds that presented `frames` (and
/// `left_out` more not kept): none without frames.
fn lines(frames: &[Frame], secs: f64, left_out: u64) -> Vec<String> {
    use std::fmt::Write;
    if frames.is_empty() {
        return Vec::new();
    }
    let n = frames.len() as f64;
    let mut line = format!(
        "insight frame: frames={} secs={secs:.1} fps={:.1} left_out={left_out}",
        frames.len(),
        (frames.len() as u64 + left_out) as f64 / secs.max(1e-3)
    );
    let mut hist = [[0u32; HIST_MS.len() + 1]; 3];
    for f in frames {
        let bound = Bound::ALL.iter().position(|&b| b == f.bound()).unwrap_or(2);
        hist[bound][HIST_MS
            .iter()
            .take_while(|&&edge| f.frame_ms >= edge)
            .count()] += 1;
    }
    for (bound, hist) in Bound::ALL.iter().zip(&hist) {
        let _ = write!(line, " bound_{}={}", bound.name(), hist.iter().sum::<u32>());
    }
    for (bound, hist) in Bound::ALL.iter().zip(&hist) {
        let counts: Vec<String> = hist.iter().map(u32::to_string).collect();
        let _ = write!(line, " hist_{}={}", bound.name(), counts.join("/"));
    }
    // The average frame, field by field.
    let mut sums = Frame::default().fields();
    sums.iter_mut().for_each(|s| s.1 = 0.0);
    for f in frames {
        for (sum, (_, v)) in sums.iter_mut().zip(f.fields()) {
            sum.1 += v;
        }
    }
    for (name, sum) in sums {
        let _ = write!(line, " {name}={}", number(sum / n));
    }
    let mut out = vec![line];
    // The slowest frames over the line, with all they did.
    let mut slow: Vec<&Frame> = frames.iter().filter(|f| f.frame_ms > SPIKE_MS).collect();
    slow.sort_by(|a, b| b.frame_ms.total_cmp(&a.frame_ms));
    for f in slow.into_iter().take(SPIKES) {
        let mut line = format!(
            "insight frame spike: frame={} t_s={:.3} bound={} cause={}",
            f.frame,
            f.t_s,
            f.bound().name(),
            f.cause()
        );
        for (name, v) in f.fields() {
            let _ = write!(line, " {name}={}", number(v));
        }
        out.push(line);
    }
    out
}

/// A value for a line: two decimals under 10, one above, none past 10,000.
fn number(v: f64) -> String {
    if v.abs() >= 10_000.0 {
        format!("{v:.0}")
    } else if v.abs() >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(frame_ms: f64) -> Frame {
        Frame {
            frame_ms,
            // A card busy a fifth of the frame, and our line at work.
            card_idle_ms: frame_ms * 0.8,
            submit_busy_ms: 1.0,
            ..Frame::default()
        }
    }

    /// The rule: the card's at 90 % busy, else our line's when the title
    /// waited for it a quarter of the frame, else the title's; without the
    /// line, the title's thread in our submissions counts as waiting for us.
    #[test]
    fn a_frame_is_bound_by_the_card_our_line_or_the_title() {
        let card = Frame {
            card_idle_ms: 5.0,
            present_wait_ms: 80.0,
            ..frame(100.0)
        };
        assert_eq!(card.bound(), Bound::Card);
        assert_eq!(card.cause(), "card");
        let ours = Frame {
            present_wait_ms: 15.0,
            room_wait_ms: 5.0,
            drain_wait_ms: 5.0,
            ..frame(100.0)
        };
        assert_eq!(ours.bound(), Bound::Submit);
        let title = Frame {
            present_wait_ms: 24.0,
            ..frame(100.0)
        };
        assert_eq!(title.bound(), Bound::Title);
        // Without the line nothing waits at presents; the title's thread
        // prepared and waited for the card itself.
        let alone = Frame {
            submit_busy_ms: 0.0,
            prepare_ms: 20.0,
            card_wait_ms: 10.0,
            ..frame(100.0)
        };
        assert!(!alone.lane());
        assert_eq!(alone.bound(), Bound::Submit);
        assert_eq!(alone.cause(), "preparing");
        assert_eq!(
            Frame {
                prepare_ms: 20.0,
                card_wait_ms: 10.0,
                ..frame(100.0)
            }
            .bound(),
            Bound::Title
        );
    }

    /// The cause is the largest part of the path that set the frame: of our
    /// line, standing for list threads goes down to what they did most.
    #[test]
    fn a_long_frame_is_put_down_to_the_largest_part_of_its_path() {
        let ours = Frame {
            present_wait_ms: 200.0,
            ..frame(300.0)
        };
        let lists = Frame {
            submit_for_lists_ms: 150.0,
            submit_busy_ms: 60.0,
            prepare_ms: 50.0,
            copy_ms: 40.0,
            translate_ms: 400.0,
            pipeline_wait_ms: 250.0,
            texture_pass_ms: 30.0,
            ..ours
        };
        assert_eq!(lists.cause(), "lists_pipelines");
        assert_eq!(
            Frame {
                pipeline_wait_ms: 10.0,
                ..lists
            }
            .cause(),
            "lists_translating"
        );
        assert_eq!(
            Frame {
                submit_for_lists_ms: 10.0,
                ..lists
            }
            .cause(),
            "copies"
        );
        assert_eq!(
            Frame {
                submit_for_lists_ms: 10.0,
                submit_busy_ms: 160.0,
                ..lists
            }
            .cause(),
            "sending"
        );
        let title = Frame {
            page_map_ms: 120.0,
            guard_fault_ms: 30.0,
            ..frame(300.0)
        };
        assert_eq!(title.cause(), "title_work", "150 ms are the title's own");
        assert_eq!(
            Frame {
                page_map_ms: 200.0,
                ..title
            }
            .cause(),
            "page_map"
        );
        assert_eq!(
            Frame {
                guard_fault_ms: 250.0,
                page_map_ms: 0.0,
                ..title
            }
            .cause(),
            "faults"
        );
    }

    /// A window's line counts every frame once by its bound and its time,
    /// averages the fields, and names its slowest frames over the line, at
    /// most five, the slowest first.
    #[test]
    fn a_window_gives_its_shares_its_average_and_its_slowest_frames() {
        let mut frames: Vec<Frame> = (0..20)
            .map(|i| Frame {
                frame: i,
                ..frame(40.0)
            })
            .collect();
        frames[3] = Frame {
            frame: 3,
            card_idle_ms: 0.0,
            ..frame(120.0)
        };
        for (i, ms) in [
            (5, 400.0),
            (6, 150.0),
            (7, 99.0),
            (8, 600.0),
            (9, 101.0),
            (10, 250.0),
            (11, 180.0),
        ] {
            frames[i] = Frame {
                frame: i as u64,
                present_wait_ms: ms / 2.0,
                page_map_ms: 2.0,
                ..frame(ms)
            };
        }
        let lines = lines(&frames, 5.0, 2);
        assert_eq!(lines.len(), 1 + SPIKES, "{lines:#?}");
        let head = &lines[0];
        assert!(head.starts_with("insight frame: frames=20 secs=5.0 fps=4.4 left_out=2 bound_card=1 bound_submit=7 bound_title=12"), "{head}");
        // 12 title frames of 40 ms; the card's one of 120; ours of 99 to 600.
        assert!(head.contains(" hist_title=0/12/0/0/0/0/0/0/0 "), "{head}");
        assert!(head.contains(" hist_card=0/0/0/0/1/0/0/0/0 "), "{head}");
        assert!(head.contains(" hist_submit=0/0/0/1/1/2/1/1/1 "), "{head}");
        assert!(head.contains(" frame_ms=119.0 "), "{head}");
        assert!(head.contains(" page_map_ms=0.70 "), "{head}");
        let order: Vec<&str> = lines[1..]
            .iter()
            .map(|l| l.split(' ').nth(3).unwrap())
            .collect();
        assert_eq!(
            order,
            ["frame=8", "frame=5", "frame=10", "frame=11", "frame=6"]
        );
        assert!(
            lines[1].contains(" bound=submit cause=sending frame_ms=600.0 "),
            "{}",
            lines[1]
        );
        assert!(lines[1].contains(" present_wait_ms=300.0 "), "{}", lines[1]);
        assert!(
            lines[1].ends_with(" lane=1.00 title_ms=300.0"),
            "{}",
            lines[1]
        );
        // Nothing presented: no line.
        assert!(super::lines(&[], 5.0, 0).is_empty());
    }
}
