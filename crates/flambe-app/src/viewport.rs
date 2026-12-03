//! The timeline's viewport: which stretch of the capture is on screen, and how
//! much time one column is.
//!
//! The model never knows how wide the terminal is: that is layout. So a
//! [`Viewport`] is either a fixed place ([`Viewport::At`]) or a mode that
//! needs the width to be placed, resolved when the timeline is drawn:
//! [`Viewport::Fit`] shows the whole capture, [`Viewport::Follow`] the newest
//! time. What a draw resolves it to is a [`Resolved`], and the timeline works
//! out every zoom or scroll from that, then sends the result as an explicit
//! `At`.
//!
//! # Columns sit on a grid
//!
//! Times here are [`Duration`]s from the start of the capture. Column `k` of a
//! zoom of `w` per column covers `[k·w, (k+1)·w)`, whatever is on screen, and
//! a viewport only ever starts on a column boundary. So scrolling moves whole
//! columns, a column's contents never change under a scroll, and nothing
//! shimmers.
//!
//! # The gutter gives way
//!
//! The timeline labels its rows in a gutter on the left, and the gutter
//! narrows as the view scrolls away from the start of the capture, so a
//! wide label is whole at the start without costing columns everywhere else.
//! The viewport is placed on the track as it is with the gutter at its
//! widest: `start` is the time in that track's first column. Scrolled `p`
//! columns along, the gutter gives up `min(p, ramp)` of its columns, and
//! [`Resolved::lead`] says how many: they show the time just before `start`.
//! So every scroll step moves everything one column, whether it narrows the
//! gutter or moves time, and fitting, following and scrolling are the same
//! whatever the gutter is doing.
//!
//! # Zoom comes in steps
//!
//! One column is always one of [`STEPS`]: 1, 2 or 5 of a power of ten, from
//! 100 ns to 10 s. "One column is 20 ms" stays a round number.

use std::time::Duration;

use flambe_acquisition as acquisition;

/// The zoom a recording starts at.
// TODO: a setting, once Flambé has a configuration (issue #23).
pub const DEFAULT: Duration = Duration::from_millis(10);

/// Every zoom there is, finest first.
pub const STEPS: [Duration; 25] = {
    let mut steps = [Duration::ZERO; 25];
    let mut i = 0;
    let mut decade: u64 = 100;
    while i < 25 {
        let mantissa = [1, 2, 5][i % 3];
        steps[i] = Duration::from_nanos(mantissa * decade);
        if i % 3 == 2 {
            decade *= 10;
        }
        i += 1;
    }
    steps
};

/// What the timeline shows.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
pub enum Viewport {
    /// The finest zoom that shows the whole capture.
    #[default]
    Fit,
    /// The newest time at the right edge, at `per_column`.
    Follow { per_column: Duration },
    /// From `start` after the start of the capture, at `per_column`.
    At {
        start: Duration,
        per_column: Duration,
    },
}

/// A zoom one step finer or coarser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zoom {
    In,
    Out,
}

/// A viewport placed on a width and a capture: where the view starts, how much
/// time a column is, and how many columns there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolved {
    pub start: Duration,
    pub per_column: Duration,
    pub columns: u16,
    /// Columns drawn before `start`, where the gutter has given way (see
    /// [the module docs](self)). Zero until [`Resolved::led`] says otherwise.
    pub lead: u16,
}

fn nanos(d: Duration) -> u128 {
    d.as_nanos()
}

fn from_nanos(n: u128) -> Duration {
    Duration::from_nanos(u64::try_from(n).unwrap_or(u64::MAX))
}

/// The step nearest `per_column`, as a ratio.
///
/// ```
/// use std::time::Duration;
/// use flambe_app::viewport::step;
///
/// assert_eq!(step(Duration::from_millis(10)), Duration::from_millis(10));
/// assert_eq!(step(Duration::from_millis(3)), Duration::from_millis(2));
/// assert_eq!(step(Duration::from_millis(4)), Duration::from_millis(5));
/// ```
pub fn step(per_column: Duration) -> Duration {
    STEPS[index(per_column)]
}

fn index(per_column: Duration) -> usize {
    let n = nanos(per_column);
    match STEPS.iter().position(|&s| nanos(s) >= n) {
        None => STEPS.len() - 1,
        Some(0) => 0,
        Some(i) => {
            let (below, above) = (nanos(STEPS[i - 1]), nanos(STEPS[i]));
            // Nearer by ratio: below if n / below < above / n.
            if n * n < below * above { i - 1 } else { i }
        }
    }
}

impl Viewport {
    /// The same viewport with its zoom on a step and its start on the grid, as
    /// the reducer keeps every viewport.
    ///
    /// ```
    /// use std::time::Duration;
    /// use flambe_app::viewport::Viewport;
    ///
    /// let ms = Duration::from_millis;
    /// let snapped = Viewport::At { start: ms(47), per_column: ms(9) }.snapped();
    /// assert_eq!(snapped, Viewport::At { start: ms(40), per_column: ms(10) });
    /// ```
    pub fn snapped(self) -> Viewport {
        match self {
            Viewport::Fit => Viewport::Fit,
            Viewport::Follow { per_column } => Viewport::Follow {
                per_column: step(per_column),
            },
            Viewport::At { start, per_column } => {
                let w = step(per_column);
                Viewport::At {
                    start: from_nanos(nanos(start) / nanos(w) * nanos(w)),
                    per_column: w,
                }
            }
        }
    }

    /// Place this viewport across `columns`, over a capture `length` long.
    ///
    /// `Fit` is the finest step that shows the whole capture from its start.
    /// `Follow` puts the column holding the capture's last instant at the
    /// right edge, and never starts before the capture does.
    ///
    /// ```
    /// use std::time::Duration;
    /// use flambe_app::viewport::{Resolved, Viewport};
    ///
    /// let ms = Duration::from_millis;
    /// // 1.5 s over 100 columns: 10 ms is too fine, 20 ms fits.
    /// assert_eq!(
    ///     Viewport::Fit.resolve(ms(1_500), 100),
    ///     Resolved { start: ms(0), per_column: ms(20), columns: 100, lead: 0 }
    /// );
    /// // Following at 10 ms: the last instant, at 1.5 s, is in column 150, so
    /// // the view is columns 51 to 150.
    /// let follow = Viewport::Follow { per_column: ms(10) };
    /// assert_eq!(follow.resolve(ms(1_500), 100).start, ms(510));
    /// ```
    pub fn resolve(self, length: Duration, columns: u16) -> Resolved {
        let cols = u128::from(columns.max(1));
        let (start, per_column) = match self.snapped() {
            Viewport::Fit => {
                // NOTE: the capture's span is inclusive, so it covers one
                // nanosecond more than its length.
                let cover = nanos(length) + 1;
                let w = STEPS
                    .iter()
                    .copied()
                    .find(|&s| nanos(s) * cols >= cover)
                    .unwrap_or(STEPS[STEPS.len() - 1]);
                (Duration::ZERO, w)
            }
            Viewport::Follow { per_column } => {
                let w = nanos(per_column);
                let last = nanos(length) / w;
                let first = (last + 1).saturating_sub(cols);
                (from_nanos(first * w), per_column)
            }
            Viewport::At { start, per_column } => (start, per_column),
        };
        Resolved {
            start,
            per_column,
            columns,
            lead: 0,
        }
    }
}

impl Resolved {
    /// The same view with the gutter given way by as many columns as it has
    /// scrolled, up to `ramp`: one column for each column `start` is along.
    ///
    /// ```
    /// use std::time::Duration;
    /// use flambe_app::viewport::Resolved;
    ///
    /// let ms = Duration::from_millis;
    /// let at = |start| Resolved { start, per_column: ms(10), columns: 50, lead: 0 };
    /// assert_eq!(at(ms(0)).led(18).lead, 0, "the start: the gutter at its widest");
    /// assert_eq!(at(ms(70)).led(18).lead, 7, "seven columns along: seven given way");
    /// ```
    pub fn led(self, ramp: u16) -> Resolved {
        let along = nanos(self.start) / nanos(self.per_column);
        Resolved {
            lead: u16::try_from(along).map_or(ramp, |along| along.min(ramp)),
            ..self
        }
    }

    /// The first instant drawn: `start`, less the lead.
    ///
    /// ```
    /// use std::time::Duration;
    /// use flambe_app::viewport::Resolved;
    ///
    /// let ms = Duration::from_millis;
    /// let view = Resolved { start: ms(70), per_column: ms(10), columns: 50, lead: 0 }.led(18);
    /// assert_eq!(view.first(), ms(0), "the capture's start, in the column the gutter gave up");
    /// ```
    pub fn first(&self) -> Duration {
        from_nanos(nanos(self.start) - nanos(self.per_column) * u128::from(self.lead))
    }

    /// The first instant after the view.
    pub fn end(&self) -> Duration {
        from_nanos(nanos(self.start) + nanos(self.per_column) * u128::from(self.columns))
    }

    /// The view as a scale on the capture clock, for a capture that starts at
    /// `origin`, from its [first](Resolved::first) column drawn. Every column
    /// of it is exactly `per_column` long.
    ///
    /// ```
    /// use std::time::Duration;
    /// use flambe_app::viewport::Resolved;
    ///
    /// let view = Resolved {
    ///     start: Duration::from_micros(30),
    ///     per_column: Duration::from_micros(10),
    ///     columns: 4,
    ///     lead: 0,
    /// };
    /// let scale = view.scale(1_000_000).unwrap();
    /// assert_eq!(scale.range(), (1_030_000, 1_069_999));
    /// assert_eq!((scale.start_of(1), scale.end_of(1)), (1_040_000, 1_049_999));
    /// ```
    pub fn scale(&self, origin: acquisition::Nanos) -> Option<acquisition::TimeScale> {
        let from = u128::from(origin) + nanos(self.first());
        let to = u128::from(origin) + nanos(self.end()) - 1;
        acquisition::TimeScale::new(
            (
                u64::try_from(from).ok()?,
                u64::try_from(to).unwrap_or(u64::MAX),
            ),
            self.columns.saturating_add(self.lead),
        )
    }

    /// The view `columns` columns along, never starting before the capture or
    /// after its last column.
    ///
    /// A column covers the same time before and after: scrolling moves whole
    /// columns along a fixed grid.
    ///
    /// ```
    /// use std::time::Duration;
    /// use flambe_app::viewport::{Resolved, Viewport};
    ///
    /// let ms = Duration::from_millis;
    /// let view = Resolved { start: ms(100), per_column: ms(10), columns: 50, lead: 0 };
    /// assert_eq!(
    ///     view.scroll(25, ms(2_000)),
    ///     Viewport::At { start: ms(350), per_column: ms(10) }
    /// );
    /// ```
    pub fn scroll(&self, columns: i32, length: Duration) -> Viewport {
        let w = nanos(self.per_column);
        let here = (nanos(self.start) / w) as i128;
        let last = (nanos(length) / w) as i128;
        let to = (here + i128::from(columns)).clamp(0, last.max(0));
        Viewport::At {
            start: from_nanos(to as u128 * w),
            per_column: self.per_column,
        }
    }

    /// One step finer or coarser, keeping `about` in the column it is in. An
    /// instant outside the view zooms about the middle of what the view shows
    /// of a capture `length` long instead. Like [`scroll`](Resolved::scroll),
    /// the view never starts after the capture's last column.
    ///
    /// An instant in the lead keeps its column too: the view comes out as far
    /// along as puts it there, and so with the gutter as wide as that makes it.
    /// Zoomed far out, a short capture fills only the left of the view: with
    /// no instant to keep, zooming in keeps the middle of the capture, not the
    /// empty middle of the view.
    ///
    /// ```
    /// use std::time::Duration;
    /// use flambe_app::viewport::{Resolved, Viewport, Zoom};
    ///
    /// let ms = Duration::from_millis;
    /// let view = Resolved { start: ms(0), per_column: ms(10), columns: 100, lead: 0 };
    /// // 405 ms is in column 40; at 5 ms per column it is column 81, so the view
    /// // starts 40 columns before that, at column 41.
    /// let zoomed = view.zoom(ms(405), Zoom::In, ms(2_000));
    /// assert_eq!(zoomed, Viewport::At { start: ms(205), per_column: ms(5) });
    /// ```
    pub fn zoom(&self, about: Duration, zoom: Zoom, length: Duration) -> Viewport {
        let about = if about >= self.first() && about < self.end() {
            about
        } else {
            // The middle of the part of the view the capture covers.
            // The middle of the view itself may be empty time past the end,
            // and zooming in about that would show nothing.
            let to = nanos(self.end()).min(nanos(length));
            let from = nanos(self.first()).min(to);
            from_nanos((from + to) / 2)
        };
        // Negative in the lead, before `start`.
        let column = (nanos(about) as i128 - nanos(self.start) as i128)
            .div_euclid(nanos(self.per_column) as i128);
        let i = index(self.per_column);
        let w = match zoom {
            Zoom::In => STEPS[i.saturating_sub(1)],
            Zoom::Out => STEPS[(i + 1).min(STEPS.len() - 1)],
        };
        let last = (nanos(length) / nanos(w)) as i128;
        let first = ((nanos(about) / nanos(w)) as i128 - column).clamp(0, last.max(0)) as u128;
        Viewport::At {
            start: from_nanos(first * nanos(w)),
            per_column: w,
        }
    }

    /// The finest zoom that shows the call from `from` to `to` with room
    /// either side, centred.
    ///
    /// ```
    /// use std::time::Duration;
    /// use flambe_app::viewport::{Resolved, Viewport};
    ///
    /// let us = Duration::from_micros;
    /// let view = Resolved { start: us(0), per_column: us(10_000), columns: 100, lead: 0 };
    /// // 150 µs needs at least 1.9 µs a column to leave a margin: 2 µs, with
    /// // the call's 76 columns centred in 100, 12 either side.
    /// let fit = view.fit((us(1_000), us(1_150)));
    /// assert_eq!(fit, Viewport::At { start: us(976), per_column: us(2) });
    /// ```
    pub fn fit(&self, (from, to): (Duration, Duration)) -> Viewport {
        let cols = u128::from(self.columns.max(1));
        // The call in at most 80% of the columns, so a margin of at
        // least a tenth shows either side.
        let need = (nanos(to.saturating_sub(from)) + 1) * 10;
        let w = STEPS
            .iter()
            .copied()
            .find(|&s| nanos(s) * cols * 8 >= need)
            .unwrap_or(STEPS[STEPS.len() - 1]);
        let wide = (nanos(to.saturating_sub(from)) + 1).div_ceil(nanos(w));
        let margin = cols.saturating_sub(wide) / 2;
        let first = (nanos(from) / nanos(w)).saturating_sub(margin);
        Viewport::At {
            start: from_nanos(first * nanos(w)),
            per_column: w,
        }
    }

    /// Where to scroll to show a call from `from` to `to`, or `None` if the
    /// view already does. It scrolls only as far as it must, never changes the
    /// zoom, and places the call on the widest gutter's track, so the lead can
    /// only show more of it.
    ///
    /// A call that fits is shown whole, with a few columns between it and the
    /// edge where there is room. Of a call wider than the track it shows the
    /// start: a start already in view does not scroll, and one off either edge
    /// comes in with the same few columns between it and that edge.
    ///
    /// The lead counts as in view.
    ///
    /// ```
    /// use std::time::Duration;
    /// use flambe_app::viewport::{Resolved, Viewport};
    ///
    /// let ms = Duration::from_millis;
    /// // Columns 100–199.
    /// let view = Resolved { start: ms(1_000), per_column: ms(10), columns: 100, lead: 0 };
    /// assert_eq!(view.reveal((ms(1_500), ms(1_510))), None, "in view");
    /// // Ahead: its end, column 260, lands four columns short of the right edge.
    /// assert_eq!(
    ///     view.reveal((ms(2_500), ms(2_600))),
    ///     Some(Viewport::At { start: ms(1_650), per_column: ms(10) })
    /// );
    /// ```
    pub fn reveal(&self, (from, to): (Duration, Duration)) -> Option<Viewport> {
        if from >= self.first() && to < self.end() {
            return None;
        }
        let w = nanos(self.per_column);
        let cols = u128::from(self.columns.max(1));
        let here = nanos(self.start) / w;
        // Columns on the grid, both inclusive.
        let (head, tail) = (nanos(from) / w, nanos(to) / w);
        let wide = tail - head + 1;
        let first = if wide <= cols {
            // The margin shrinks to what the call leaves of the track,
            // so a call that fits is always shown whole.
            let margin = 4.min(cols / 4).min((cols - wide) / 2);
            if tail >= here + cols {
                (tail + margin + 1).saturating_sub(cols)
            } else {
                head.saturating_sub(margin)
            }
        } else {
            // NOTE: no scroll shows all of a wide call, so it shows the start,
            // where reading the call begins.
            let margin = 4.min(cols / 4);
            if from < self.first() {
                head.saturating_sub(margin)
            } else if from >= self.end() {
                (head + margin + 1).saturating_sub(cols)
            } else {
                return None;
            }
        };
        Some(Viewport::At {
            start: from_nanos(first * w),
            per_column: self.per_column,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn at(start: Duration, per_column: Duration) -> Viewport {
        Viewport::At { start, per_column }
    }

    fn view(start: Duration, per_column: Duration, columns: u16) -> Resolved {
        Resolved {
            start,
            per_column,
            columns,
            lead: 0,
        }
    }

    #[test]
    fn a_step_past_either_end_is_the_end() {
        assert_eq!(step(Duration::ZERO), Duration::from_nanos(100));
        assert_eq!(step(Duration::from_secs(60)), Duration::from_secs(10));
    }

    #[test]
    fn following_a_capture_shorter_than_the_view_shows_it_from_its_start() {
        let follow = Viewport::Follow { per_column: ms(10) };
        assert_eq!(follow.resolve(ms(300), 100).start, ms(0));
    }

    #[test]
    fn the_lead_grows_no_further_than_the_ramp() {
        let along = |start| view(start, ms(10), 50).led(18).lead;
        assert_eq!(along(ms(0)), 0, "the start: the gutter at its widest");
        assert_eq!(along(ms(180)), 18);
        assert_eq!(along(ms(5_000)), 18);
    }

    #[test]
    fn the_scale_starts_with_the_lead() {
        // Three columns along, with a ramp of two: two columns of lead, drawn
        // before `start`.
        let led = view(Duration::from_micros(30), Duration::from_micros(10), 4).led(2);
        let scale = led.scale(1_000_000).unwrap();
        assert_eq!(scale.range(), (1_010_000, 1_069_999));
        assert_eq!(scale.columns(), 6);
    }

    #[test]
    fn scrolling_stays_within_the_capture() {
        let view = view(ms(100), ms(10), 50);
        assert_eq!(view.scroll(-1_000, ms(2_000)), at(ms(0), ms(10)));
        // No further than the column holding the capture's last instant.
        assert_eq!(view.scroll(1_000, ms(2_000)), at(ms(2_000), ms(10)));
    }

    #[test]
    fn zooming_keeps_the_instant_in_its_column() {
        let view = view(ms(0), ms(10), 100);
        let Viewport::At { start, .. } = view.zoom(ms(405), Zoom::In, ms(2_000)) else {
            unreachable!()
        };
        assert_eq!((ms(405) - start).as_millis() / 5, 40, "still column 40");
    }

    #[test]
    fn zooming_out_does_not_start_before_the_capture() {
        // Out to 20 ms, 405 ms is column 20 of the grid: keeping it 40 columns
        // in would start before the capture, so the view starts with it.
        let view = view(ms(0), ms(10), 100);
        assert_eq!(view.zoom(ms(405), Zoom::Out, ms(2_000)), at(ms(0), ms(20)));
    }

    #[test]
    fn zooming_about_an_instant_in_the_lead_keeps_its_column() {
        // Five columns along, so five of the gutter's columns show 0–50 ms.
        let view = view(ms(50), ms(10), 50).led(18);
        // 25 ms is two columns into the lead, three before `start`; at 5 ms
        // per column that is column 5, so `start` is column 8, at 40 ms.
        assert_eq!(view.zoom(ms(25), Zoom::In, ms(2_000)), at(ms(40), ms(5)));
    }

    #[test]
    fn zooming_about_an_instant_out_of_view_keeps_the_middle_of_the_capture() {
        // 100 columns of 100 ms, over a capture 1 s long: columns 0–9. Its
        // middle, 500 ms, stays in column 5: at 50 ms a column it is column
        // 10, so the view starts at column 5, at 250 ms.
        let view = view(ms(0), ms(100), 100);
        assert_eq!(
            view.zoom(ms(10_000), Zoom::In, ms(1_000)),
            at(ms(250), ms(50))
        );
    }

    #[test]
    fn zooming_a_view_past_the_capture_comes_back_to_its_last_column() {
        let past = view(ms(5_000), ms(100), 100);
        assert_eq!(past.zoom(ms(0), Zoom::In, ms(1_000)), at(ms(1_000), ms(50)));
    }

    #[test]
    fn revealing_a_call_that_fits_scrolls_only_as_far_as_it_must() {
        let reveal = |from, to| view(ms(1_000), ms(10), 100).reveal((ms(from), ms(to)));
        let to = |start| Some(at(ms(start), ms(10)));
        // Columns 100–199.
        assert_eq!(reveal(1_000, 1_999), None, "in view, edge to edge");
        // Running off the right edge: its end, column 260, lands four
        // columns short of the right edge.
        assert_eq!(reveal(1_900, 2_600), to(1_650), "partly in view");
        // Behind, or running off the left edge: its start, column 30, lands
        // four columns from the left edge.
        assert_eq!(reveal(300, 310), to(260));
        assert_eq!(reveal(300, 1_200), to(260), "partly in view");
        // 96 columns leave room for a margin of two either side.
        assert_eq!(reveal(2_000, 2_959), to(1_980));
    }

    #[test]
    fn revealing_a_call_wider_than_the_track_with_its_start_in_view_does_not_scroll() {
        // Columns 100–199.
        let reveal = |from, to| view(ms(1_000), ms(10), 100).reveal((ms(from), ms(to)));
        assert_eq!(reveal(1_000, 5_000), None, "at the left edge");
        assert_eq!(reveal(1_500, 5_000), None);
        assert_eq!(reveal(1_990, 5_000), None, "at the right edge");
    }

    #[test]
    fn revealing_a_call_wider_than_the_track_from_behind_shows_its_start() {
        let reveal = |from, to| view(ms(1_000), ms(10), 100).reveal((ms(from), ms(to)));
        let to = |start| Some(at(ms(start), ms(10)));
        // Its start, column 50, lands four columns from the left edge, even
        // though the call already fills the track.
        assert_eq!(reveal(500, 5_000), to(460));
        assert_eq!(reveal(500, 1_500), to(460), "ending in view");
        // No room for a margin before the capture's start.
        assert_eq!(reveal(0, 1_500), to(0));
    }

    #[test]
    fn revealing_a_call_wider_than_the_track_from_ahead_shows_its_start() {
        let reveal = |from, to| view(ms(1_000), ms(10), 100).reveal((ms(from), ms(to)));
        let to = |start| Some(at(ms(start), ms(10)));
        // Its start, column 300, lands four columns short of the right edge.
        assert_eq!(reveal(3_000, 5_000), to(2_050));
        assert_eq!(reveal(2_000, 5_000), to(1_050), "just off the edge");
    }

    #[test]
    fn revealing_counts_the_lead_as_in_view() {
        // Ten columns along, ten of the gutter's columns show 0–100 ms.
        let along = view(ms(100), ms(10), 100).led(18);
        assert_eq!(along.reveal((ms(30), ms(40))), None, "in the lead");
        assert_eq!(
            along.reveal((ms(30), ms(5_000))),
            None,
            "a wide call starting in the lead"
        );
    }
}
