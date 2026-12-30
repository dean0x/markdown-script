//! When a burst of file changes is over, and when an empty file is held back: the pure
//! rules that `mds watch` and a live folder share. Nothing here reads a clock or a file;
//! each instant is an argument.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Return `true` for filesystem event kinds that represent **content changes**.
///
/// `EventKind::Access(_)` covers inotify `IN_ACCESS`, `IN_OPEN`, and
/// `IN_CLOSE_NOWRITE` — events emitted when a file is merely *read*, not
/// written.  On Linux the compile step reads `.mds` source files, which causes
/// inotify to emit Access events for those same files.  Without this filter the
/// watcher ingests those events, re-compiles, reads again, emits more Access
/// events, and enters a busy-loop (thousands of recompiles per second).
///
/// macOS FSEvents does not report reads, so this bug was invisible locally and
/// only manifested in CI on `ubuntu-latest`.
///
/// Kept conservative: `Modify`, `Create`, `Remove`, `Any`, `Other` all return
/// `true`.  `Access(Close(AccessMode::Write))` is technically a write-close but
/// those paths also produce a `Modify` event on Linux, so excluding all Access
/// variants is safe and simpler.
pub fn is_content_event(kind: &notify::EventKind) -> bool {
    !matches!(kind, notify::EventKind::Access(_))
}

/// How long, at most, a rebuild is held while a watched file is empty (#380), counted
/// from the rebuild that first found it emptied and never extended.
///
/// An editor that saves by truncating the file and then writing it leaves it empty in
/// between, and a rebuild in that moment would publish an empty output nobody wrote. A
/// file still empty this long after is taken to be empty on purpose, and is compiled as it
/// is. One second is far past any editor's truncate-to-write gap and short enough that a
/// file really emptied is published promptly. It is its own constant, not the debounce
/// cap's floor: the two answer different questions and may change apart.
pub const EMPTY_HOLD_DEADLINE: Duration = Duration::from_secs(1);

/// A rebuild held while a watched file is empty, and the **absolute** deadline at which it
/// runs anyway (#380).
///
/// The deadline is set by the rebuild that first finds a watched file emptied, and never
/// moves: a later event, another truncation of the same file and an idle tick each find
/// the hold running and leave it as it is. A deadline that moved with them would let a
/// stream of events postpone the rebuild forever — the starvation #319 removed from the
/// idle tick. The hold ends at the first rebuild that finds no watched file emptied, the
/// content having been written, or at the deadline, when the files are compiled as they
/// are. Either rebuild takes the baseline again, so a file that stays empty is not
/// emptied any more, and a later truncation starts a hold of its own.
///
/// A file the rebuild's compile read can also be found emptied after the rebuild looked —
/// a truncation that began between the look and the read ([`Self::on_late_empty`]). That
/// rebuild is held as one the look found is, unless the deadline ended the hold in it: a
/// rebuild the deadline runs compiles the files as they are, and nothing found after its
/// look holds it again.
///
/// The hold never reads the clock: every instant is an argument. The rebuild that looks
/// at the files passes the instant it looked — never earlier than the deadline it is run
/// for; the driver of the hold waits for
/// [`Self::deadline`] and wakes there (`mds watch` also under `--poll-interval 0`, where
/// no tick would).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EmptyHold {
    /// No rebuild is held.
    #[default]
    Off,
    /// Rebuilds are held until this instant.
    Until(Instant),
    /// The deadline ended the hold in the rebuild now running, which compiles the files as
    /// they are; no rebuild is held. The next rebuild's look decides afresh.
    Expired,
}

/// What a rebuild does, as [`EmptyHold::on_rebuild`] decides it.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldVerdict {
    /// Compile: no watched file is emptied, or the hold's deadline has come.
    Compile,
    /// Hold the rebuild back: a watched file is emptied and the deadline is still ahead.
    Hold,
}

impl EmptyHold {
    /// A rebuild at `now` found a watched file emptied (`emptied`), or found none.
    pub fn on_rebuild(&mut self, emptied: bool, now: Instant) -> HoldVerdict {
        match (*self, emptied) {
            (_, false) => {
                *self = Self::Off;
                HoldVerdict::Compile
            }
            (Self::Off | Self::Expired, true) => {
                *self = Self::Until(now + EMPTY_HOLD_DEADLINE);
                HoldVerdict::Hold
            }
            (Self::Until(until), true) if now < until => HoldVerdict::Hold,
            (Self::Until(_), true) => {
                *self = Self::Expired;
                HoldVerdict::Compile
            }
        }
    }

    /// A rebuild that compiled found, at `now`, a file its compile read emptied since the
    /// rebuild looked. It is held as [`Self::on_rebuild`] holds one the look found — the
    /// deadline set by the first such finding and never moved — unless the deadline ended
    /// the hold in this rebuild, which compiles the files as they are.
    pub fn on_late_empty(&mut self, now: Instant) -> HoldVerdict {
        match *self {
            Self::Expired => HoldVerdict::Compile,
            Self::Off | Self::Until(_) => self.on_rebuild(true, now),
        }
    }

    /// When the held rebuild runs anyway, if a rebuild is held.
    pub fn deadline(&self) -> Option<Instant> {
        match *self {
            Self::Off | Self::Expired => None,
            Self::Until(until) => Some(until),
        }
    }
}

/// Absolute cap on one debounce window, as a multiple of the window.
pub const DEBOUNCE_CAP_FACTOR: u32 = 10;

/// Floor under the absolute cap.
///
/// Matches the default `--poll-interval` of `mds watch`: while a window is open its loop
/// never reaches the idle tick, so this floor is also the bound on how late the
/// idle-tick backstop can run under a continuous event stream.
pub const DEBOUNCE_CAP_FLOOR: Duration = Duration::from_millis(1_000);

/// Upper bound on the messages one window will drain.
///
/// The cap bounds the window's DURATION; this bounds its work and its memory. A
/// sender faster than the drain would otherwise grow `paths` without limit inside a
/// single window. Messages left in the channel are not lost: the caller's next
/// event opens a new window and drains them.
pub const MAX_DEBOUNCE_MESSAGES: usize = 10_000;

/// Why an open [`DebounceWindow`] closed on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowEnd {
    /// A full window passed with no further content event: the intended exit.
    Quiet,
    /// The absolute cap elapsed while events were still arriving.
    Cap,
    /// `MAX_DEBOUNCE_MESSAGES` messages were drained in this window.
    MessageLimit,
}

/// Absolute bound on one debounce window: `max(10 x window, 1s)`.
///
/// `window * DEBOUNCE_CAP_FACTOR` cannot overflow `Duration`: each caller keeps the
/// window at 60s at most, so the product is at most 600s.
pub fn debounce_cap(window: Duration) -> Duration {
    (window * DEBOUNCE_CAP_FACTOR).max(DEBOUNCE_CAP_FLOOR)
}

/// One open debounce window: a quiet period with an absolute cap and a message limit
/// (`mds watch` says at its driver why each rule exists).
///
/// It never reads the clock: every instant is an argument. The caller reads it and waits
/// on the channel.
pub struct DebounceWindow {
    /// The quiet period every content event restarts.
    window: Duration,
    /// `start + debounce_cap(window)`: no event extends the window past it.
    cap_end: Instant,
    /// When the window closes unless a content event extends it; never past `cap_end`.
    deadline: Instant,
    /// Messages drained so far, of every kind.
    pub messages: usize,
    /// Every path seen in a content event.
    pub paths: BTreeSet<PathBuf>,
    /// Whether an event said events were lost.
    pub rescan: bool,
}

impl DebounceWindow {
    /// A window opened at `start`: it closes one window later unless a content event
    /// extends it, and never after `start + debounce_cap(window)`.
    pub fn open(window: Duration, start: Instant) -> Self {
        Self {
            window,
            cap_end: start + debounce_cap(window),
            deadline: start + window,
            messages: 0,
            paths: BTreeSet::new(),
            rescan: false,
        }
    }

    /// A filesystem event drained at `now`. It counts toward the message limit; a
    /// content event also contributes its paths and whether it says events were lost, and
    /// extends the window ([`Self::on_content`]). An `Access` event does neither (inotify
    /// IN_ACCESS/IN_OPEN/IN_CLOSE_NOWRITE — reads must not trigger recompiles; see
    /// [`is_content_event`]).
    pub fn on_event(&mut self, event: notify::Event, now: Instant) {
        self.messages += 1;
        if !is_content_event(&event.kind) {
            return;
        }
        self.rescan |= event.need_rescan();
        self.paths.extend(event.paths);
        self.on_content(now);
    }

    /// A watch error was drained: it counts toward the message limit and extends
    /// nothing.
    pub fn on_watch_error(&mut self) {
        self.messages += 1;
    }

    /// A content event at `now`: the window now closes one window after it, but never
    /// after the cap end.
    pub fn on_content(&mut self, now: Instant) {
        self.deadline = (now + self.window).min(self.cap_end);
    }

    /// When the window closes unless a content event extends it.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Whether the window has closed by `now`, and why. `None`: it is still open, so
    /// wait for a message until [`Self::deadline`].
    pub fn classify(&self, now: Instant) -> Option<WindowEnd> {
        // The bound, enforced in release too: a window may be extended by further
        // events, never past `start + cap`. Pure arithmetic: a descheduled runner
        // cannot trip it, only a defect can. Asserting on MEASURED elapsed time
        // instead would panic a shipped watcher whenever `recv_timeout` overshoots.
        assert!(
            self.deadline <= self.cap_end,
            "debounce deadline escaped its cap: a file written to continuously would \
             postpone its own rebuild (and the idle-tick backstop behind it) for as \
             long as the writing lasts"
        );
        if self.messages >= MAX_DEBOUNCE_MESSAGES {
            Some(WindowEnd::MessageLimit)
        } else if now < self.deadline {
            None
        } else if self.deadline == self.cap_end {
            Some(WindowEnd::Cap)
        } else {
            Some(WindowEnd::Quiet)
        }
    }
}
