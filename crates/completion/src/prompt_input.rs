//! Recover a literal, single-line input from the terminal after native readline edits.
//! Anchors are created only after a shell lifecycle Input marker, never by matching '$'.
use std::time::{Duration, Instant};

pub const RECOVERY_DELAY: Duration = Duration::from_millis(80);

/// Single cell on the cursor's screen line, decoupled from terminal rendering types.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptCell {
    pub column: usize,
    pub text: String,
    pub is_wide_char_spacer: bool,
}

/// Read-only snapshot of the cursor's screen line used for readline recovery.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptLineSnapshot {
    pub display_offset: usize,
    pub cursor_line: i32,
    pub cursor_column: usize,
    pub columns: usize,
    pub cells: Vec<PromptCell>,
}

#[derive(Clone)]
struct PromptAnchor {
    line: i32,
    column: usize,
    prefix: String,
    columns: usize,
}

impl PromptAnchor {
    pub fn capture(snapshot: &PromptLineSnapshot) -> Option<Self> {
        if snapshot.cursor_line < 0 || snapshot.display_offset != 0 {
            return None;
        }
        let prefix = row(snapshot, 0, snapshot.cursor_column)?;
        Some(Self {
            line: snapshot.cursor_line,
            column: snapshot.cursor_column,
            prefix,
            columns: snapshot.columns,
        })
    }

    pub fn recover(&self, snapshot: &PromptLineSnapshot) -> Option<(String, usize)> {
        if snapshot.display_offset != 0
            || snapshot.cursor_line != self.line
            || snapshot.cursor_column < self.column
            || snapshot.columns != self.columns
            || row(snapshot, 0, self.column)? != self.prefix
        {
            return None;
        }
        let raw = row(snapshot, self.column, self.columns)?;
        // Combining and wide characters need a shell-provided logical cursor model.
        if !raw.is_ascii() || raw.chars().any(char::is_control) {
            return None;
        }
        let at = snapshot.cursor_column - self.column;
        let length = raw.trim_end_matches(' ').len().max(at);
        Some((raw.get(..length)?.into(), at))
    }
}

/// Recovering always owns its prompt anchor, so it cannot outlive that prompt.
#[derive(Default)]
enum TrackingState {
    #[default]
    Unanchored,
    Anchored(PromptAnchor),
    Recovering {
        anchor: PromptAnchor,
        generation: u64,
        since: Instant,
    },
}

#[derive(Default)]
pub struct InputTracking {
    state: TrackingState,
}

impl InputTracking {
    pub fn reset(&mut self) {
        self.state = TrackingState::Unanchored;
    }

    pub fn has_anchor(&self) -> bool {
        !matches!(self.state, TrackingState::Unanchored)
    }

    pub fn capture(&mut self, snapshot: &PromptLineSnapshot) {
        if !self.has_anchor()
            && let Some(anchor) = PromptAnchor::capture(snapshot)
        {
            self.state = TrackingState::Anchored(anchor);
        }
    }

    pub fn request(&mut self, generation: u64, since: Instant) -> bool {
        self.state = match std::mem::take(&mut self.state) {
            TrackingState::Anchored(anchor) | TrackingState::Recovering { anchor, .. } => {
                TrackingState::Recovering {
                    anchor,
                    generation,
                    since,
                }
            }
            TrackingState::Unanchored => return false,
        };
        true
    }

    pub fn due(&self, now: Instant) -> bool {
        matches!(&self.state, TrackingState::Recovering { since, .. } if now.saturating_duration_since(*since) >= RECOVERY_DELAY)
    }

    pub fn current(&self, snapshot: &PromptLineSnapshot) -> Option<(String, usize)> {
        match &self.state {
            TrackingState::Anchored(anchor) | TrackingState::Recovering { anchor, .. } => {
                anchor.recover(snapshot)
            }
            TrackingState::Unanchored => None,
        }
    }

    pub fn recover(
        &mut self,
        snapshot: &PromptLineSnapshot,
        generation: u64,
        now: Instant,
    ) -> Option<(String, usize)> {
        if !self.due(now) {
            return None;
        }
        let TrackingState::Recovering {
            generation: previous,
            anchor,
            ..
        } = &self.state
        else {
            return None;
        };
        if *previous == generation {
            return None;
        }
        let input = anchor.recover(snapshot)?;
        if let TrackingState::Recovering { anchor, .. } = std::mem::take(&mut self.state) {
            self.state = TrackingState::Anchored(anchor);
        }
        Some(input)
    }
}

fn row(snapshot: &PromptLineSnapshot, start: usize, end: usize) -> Option<String> {
    let mut result = String::new();
    for column in start..end {
        let cell = snapshot.cells.iter().find(|cell| cell.column == column)?;
        if cell.is_wide_char_spacer {
            continue;
        }
        result.push_str(&cell.text);
    }
    Some(result)
}
