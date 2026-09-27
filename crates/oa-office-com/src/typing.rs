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

/// Write `text` through `write`, chunked and paced according to `mode`, never faster than
/// `max_cps` characters per second (`oa_office::pace`).
pub(crate) fn run(
    text: &str,
    mode: &WriteMode,
    control: &RunControl,
    progress: &ProgressSink,
    max_cps: u32,
    mut write: impl FnMut(&str) -> Result<(), OfficeError>,
) -> Result<Typed, OfficeError> {
    let total = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
    let profile = match mode {
        WriteMode::Typed(p) if (total as usize) <= p.instant_threshold => p,
        _ => return capped(text, total, control, progress, max_cps, write),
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
            return Ok(Typed {
                chars: u64::from(done),
                cancelled: true,
            });
        }
        write(&chunk.text)?;
        done = done.saturating_add(u32::try_from(chunk.text.chars().count()).unwrap_or(0));
        progress(Progress::Typing {
            done_chars: done,
            total_chars: total,
        });
        pumped_sleep(u64::from(chunk.delay_ms));
    }
    Ok(Typed {
        chars: u64::from(done),
        cancelled: false,
    })
}

/// Instant output under the speed limit: slices of `max_cps / 10` characters every 100 ms. Text
/// that fits in one slice goes out at once, without any delay.
fn capped(
    text: &str,
    total: u32,
    control: &RunControl,
    progress: &ProgressSink,
    max_cps: u32,
    mut write: impl FnMut(&str) -> Result<(), OfficeError>,
) -> Result<Typed, OfficeError> {
    let per_tick = oa_office::pace::chars_per_tick(max_cps);
    let chars: Vec<char> = text.chars().collect();
    let mut done = 0u32;
    for (i, slice) in chars.chunks(per_tick).enumerate() {
        if i > 0 {
            pumped_sleep(oa_office::pace::TICK_MS);
            while control.is_paused() {
                pumped_sleep(40);
            }
            if control.is_cancelled() {
                return Ok(Typed {
                    chars: u64::from(done),
                    cancelled: true,
                });
            }
        }
        let piece: String = slice.iter().collect();
        write(&piece)?;
        done = done.saturating_add(u32::try_from(slice.len()).unwrap_or(0));
        progress(Progress::Typing {
            done_chars: done,
            total_chars: total,
        });
    }
    Ok(Typed {
        chars: u64::from(done),
        cancelled: false,
    })
}
