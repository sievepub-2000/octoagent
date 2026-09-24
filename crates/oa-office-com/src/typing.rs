//! Typed-writing executor (§9): runs an `oa_typing` plan against a "write this chunk" closure on
//! the STA thread, honouring pause / cancel and reporting progress. Adapters supply the closure
//! (Word `Selection.TypeText`, PowerPoint `TextRange.InsertAfter`, Excel progressive `Value2`).

use oa_office::{OfficeError, Progress, ProgressSink, RunControl, WriteMode};

use crate::sta::pumped_sleep;

/// Outcome of a typed write.
pub(crate) struct Typed {
    pub(crate) chars: u64,
    pub(crate) cancelled: bool,
}

/// Write `text` through `write`, chunked and paced according to `mode`.
pub(crate) fn run(
    text: &str,
    mode: &WriteMode,
    control: &RunControl,
    progress: &ProgressSink,
    mut write: impl FnMut(&str) -> Result<(), OfficeError>,
) -> Result<Typed, OfficeError> {
    let total = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
    let profile = match mode {
        WriteMode::Typed(p) if (total as usize) <= p.instant_threshold => p,
        _ => {
            write(text)?;
            progress(Progress::Typing { done_chars: total, total_chars: total });
            return Ok(Typed { chars: u64::from(total), cancelled: false });
        }
    };
    let seed = u64::from(total) ^ 0x9E37_79B9_7F4A_7C15;
    let mut done = 0u32;
    for chunk in oa_typing::plan(text, profile, seed) {
        let mut reported_pause = false;
        while control.is_paused() {
            if !reported_pause {
                progress(Progress::PausedByUser);
                reported_pause = true;
            }
            pumped_sleep(40);
        }
        if control.is_cancelled() {
            return Ok(Typed { chars: u64::from(done), cancelled: true });
        }
        write(&chunk.text)?;
        done = done.saturating_add(u32::try_from(chunk.text.chars().count()).unwrap_or(0));
        progress(Progress::Typing { done_chars: done, total_chars: total });
        pumped_sleep(u64::from(chunk.delay_ms));
    }
    Ok(Typed { chars: u64::from(done), cancelled: false })
}
