//! Human-like typing planner (§9.3): text + profile → timed chunks.
//!
//! Pure and deterministic for a given seed, so the rhythm can be unit-tested and replayed. The
//! model mimics how a person types rather than a metronome:
//! * output granularity is a character cluster, a word (CJK: 2 ideographs per group) or a
//!   sentence; code-styled lines fall back to per-character output;
//! * the base delay is `1000 / cps` multiplied by the number of characters in the chunk;
//! * `jitter` applies a log-normal variation around that base (σ = 0.1 + 0.6·jitter), so most
//!   beats are close to the average and a few are noticeably slower — the shape of real typing;
//! * punctuation adds a pause (comma +80 ms, full stop +200 ms, paragraph +350 ms), scaled by
//!   `clamp(40 / cps, 0.25, 2.0)` so a faster setting really is fast;
//! * beats shorter than one frame (16 ms) are merged into the next chunk, keeping the write
//!   rate below roughly 60 updates per second.
//!
//! The concatenation of every chunk is always exactly the input text — chunking never adds,
//! drops or reorders a character.

use oa_core::settings::TypingSettings;
use oa_office::{TypingChunk, TypingProfile};

/// One unit written at once, followed by a pause.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    pub text: String,
    /// Pause after writing this chunk, in milliseconds.
    pub delay_ms: u32,
}

/// Build a typing profile from the user's settings (`typing.*`).
///
/// `typing.jitter` is a percentage in settings and a 0..1 fraction in the profile.
pub fn profile_of(s: &TypingSettings) -> TypingProfile {
    // The settings enum and the office enum are deliberately separate (settings are serialized,
    // the office one is a runtime contract), so map explicitly.
    let chunk = match s.chunk {
        oa_core::settings::TypingChunk::Char => TypingChunk::Char,
        oa_core::settings::TypingChunk::Word => TypingChunk::Word,
        oa_core::settings::TypingChunk::Sentence => TypingChunk::Sentence,
    };
    TypingProfile {
        cps: s.cps,
        jitter: f32::from(s.jitter.min(100)) / 100.0,
        chunk,
        instant_threshold: s.instant_threshold as usize,
        pause_on_user_input: s.pause_on_user_input,
        show_status: s.show_status_in_office,
    }
}

// ---------------------------------------------------------------------------
// Deterministic randomness (no external dependency)
// ---------------------------------------------------------------------------

/// Deterministic 64-bit mixer (SplitMix64) — no dependency, same sequence everywhere.
fn mix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Uniform in [0, 1) from the same mixer (top 53 bits, like the classic `random_double`).
#[allow(clippy::cast_precision_loss)] // 53 bits is exactly what an f64 mantissa holds
fn unit(state: &mut u64) -> f64 {
    (mix(state) >> 11) as f64 / (1u64 << 53) as f64
}

/// Standard normal via Box–Muller; `u` is clamped away from 0 so `ln` stays finite.
fn normal(state: &mut u64) -> f64 {
    let u = unit(state).max(f64::MIN_POSITIVE);
    let v = unit(state);
    // Two normals exist; we only need one, so use cos(2πv).
    let radius = f64::sqrt(-2.0 * u.ln());
    radius * (std::f64::consts::TAU * v).cos()
}

// ---------------------------------------------------------------------------
// Character classification
// ---------------------------------------------------------------------------

/// True for characters that end a sentence (both ASCII and CJK punctuation).
fn is_sentence_end(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '。' | '！' | '？' | '…')
}

/// True for characters that deserve the short (80 ms) extra pause.
///
/// `;`/`；` count as full stops per the spec's pause table.
fn is_comma_like(c: char) -> bool {
    matches!(c, ',' | ':' | '，' | '、' | '：')
}

/// True for characters that deserve the full-stop (200 ms) extra pause.
fn is_stop_like(c: char) -> bool {
    is_sentence_end(c) || c == ';' || c == '；'
}

/// CJK ideographs and kana: every character is its own "word".
fn is_cjk(c: char) -> bool {
    matches!(u32::from(c),
        0x2E80..=0x2EFF        // CJK radicals
        | 0x3040..=0x30FF      // kana
        | 0x3130..=0x318F      // hangul compatibility jamo
        | 0x31C0..=0x31EF      // CJK strokes
        | 0x3400..=0x4DBF      // CJK ext A
        | 0x4E00..=0x9FFF      // CJK unified
        | 0xAC00..=0xD7AF      // hangul syllables
        | 0xF900..=0xFAFF      // compatibility ideographs
        | 0x20000..=0x2FA1F) // CJK ext B..F
}

/// True for pictographs and symbols that read as one "word" of their own (emoji, dingbats,
/// regional indicators). Deliberately a range test, not a Unicode property table.
fn is_emoji(c: char) -> bool {
    matches!(u32::from(c),
        0x1F000..=0x1FAFF      // emoji blocks, including the regional indicators used for flags
        | 0x2600..=0x27BF      // misc symbols and dingbats
        | 0x2B00..=0x2BFF) // arrows and geometric symbols used as emoji
}

/// True for combining marks (U+0300–U+036F) that must stay glued to the previous character.
fn is_combining_mark(c: char) -> bool {
    matches!(u32::from(c), 0x0300..=0x036F)
}

/// True for characters that extend the previous cluster: ZWJ, variation selectors, combining
/// marks (the common blocks), emoji skin-tone modifiers, the keycap mark and the tag characters
/// of subdivision flags. They are never allowed to start a chunk.
fn is_joiner(c: char) -> bool {
    matches!(c,
        '\u{200D}'
        | '\u{FE00}'..='\u{FE0F}'
        | '\u{1AB0}'..='\u{1AFF}'   // combining diacritical marks extended
        | '\u{1DC0}'..='\u{1DFF}'   // combining diacritical marks supplement
        | '\u{20D0}'..='\u{20FF}'   // combining marks for symbols (U+20E3 keycap)
        | '\u{FE20}'..='\u{FE2F}'   // combining half marks
        | '\u{1F3FB}'..='\u{1F3FF}' // emoji skin-tone modifiers
        | '\u{E0020}'..='\u{E007F}') // tag characters (subdivision flags)
        || is_combining_mark(c)
}

/// Regional indicator letters: two of them make one flag.
fn is_regional_indicator(c: char) -> bool {
    matches!(c, '\u{1F1E6}'..='\u{1F1FF}')
}

/// True when `c` continues the cluster in `buf`: a joiner, the character a trailing ZWJ waits
/// for, or the second regional indicator of a flag. A lone `\n` never takes anything.
fn continues_cluster(buf: &str, c: char) -> bool {
    if buf.is_empty() || buf == "\n" {
        return false;
    }
    if is_joiner(c) || buf.ends_with('\u{200D}') {
        return true;
    }
    let mut chars = buf.chars();
    is_regional_indicator(c) && chars.next().is_some_and(is_regional_indicator) && chars.next().is_none()
}

/// True for code-style symbols that mark a line as "code" (typed per character).
fn is_code_symbol(c: char) -> bool {
    matches!(c, '{' | '}' | ';' | '=')
}

// ---------------------------------------------------------------------------
// Segmentation
// ---------------------------------------------------------------------------

/// Append `c` to the buffer, starting a new one when the current cluster must not be extended.
///
/// Joiners (ZWJ, variation selectors, combining marks) always merge into the previous cluster —
/// except after a newline, where the newline itself is a hard break (a `\n` chunk must stay a
/// single character so frame alignment can never swallow it and lose the paragraph pause).
fn push_char(buf: &mut String, out: &mut Vec<String>, c: char) {
    if continues_cluster(buf, c) {
        // This character joins the cluster, the cluster ends in a zero-width joiner and is still
        // waiting for the character it joins to (emoji sequences), or it completes a flag.
        buf.push(c);
        return;
    }
    if !buf.is_empty() {
        out.push(std::mem::take(buf));
    }
    buf.push(c);
}

/// Flush the pending buffer into `out`.
fn flush(buf: &mut String, out: &mut Vec<String>) {
    if !buf.is_empty() {
        out.push(std::mem::take(buf));
    }
}

/// Per-character split where every cluster (base + joiners) is one chunk; `\n` stays alone.
fn split_clusters(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    for c in text.chars() {
        push_char(&mut buf, &mut out, c);
    }
    flush(&mut buf, &mut out);
    out
}

/// True when a line looks like code: no CJK characters, and either it ends like a statement or a
/// block (`;` `{` `}`) or it has three or more of `{ } ; =`. A single `;` or `=` inside prose
/// ("ship it; then revisit", "a = b is fine") does not make a line code.
fn line_is_code(line: &str) -> bool {
    let mut symbols = 0usize;
    for c in line.chars() {
        if is_cjk(c) {
            return false;
        }
        if is_code_symbol(c) {
            symbols += 1;
        }
    }
    symbols >= 3 || line.trim_end().ends_with([';', '{', '}'])
}

/// Word-granularity split: latin words keep their trailing whitespace, CJK runs group two
/// ideographs, code-styled lines degrade to per-character, and `\n` is always its own chunk.
fn split_words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // Split per line: a line that looks like code is typed character by character (§9.3).
    // `split_inclusive` keeps the `\n` so the pieces concatenate back to the input exactly.
    for line in text.split_inclusive('\n') {
        if line_is_code(line.trim_end_matches('\n')) {
            out.extend(split_clusters(line));
            continue;
        }
        let mut buf = String::new();
        let mut cjk_run = 0usize;
        // Work on clusters, never on raw characters: an emoji sequence or an accented letter must
        // stay together whatever the word boundaries turn out to be.
        for cluster in split_clusters(line) {
            let c = cluster.chars().next().unwrap_or(' ');
            if c == '\n' {
                flush(&mut buf, &mut out);
                out.push(cluster);
                cjk_run = 0;
                continue;
            }
            if is_emoji(c) {
                // An emoji is a word of its own, like an ideograph, but never paired up.
                flush(&mut buf, &mut out);
                cjk_run = 0;
                out.push(cluster);
                continue;
            }
            if is_cjk(c) {
                // Latin text (if any) ends here; CJK groups two ideographs, punctuation breaks
                // the group (handled by the non-CJK branch below).
                if cjk_run == 0 {
                    flush(&mut buf, &mut out);
                }
                buf.push_str(&cluster);
                cjk_run += 1;
                if cjk_run >= 2 {
                    flush(&mut buf, &mut out);
                    cjk_run = 0;
                }
                continue;
            }
            // A non-CJK cluster closes a pending CJK group.
            if cjk_run > 0 {
                flush(&mut buf, &mut out);
                cjk_run = 0;
            }
            buf.push_str(&cluster);
            // A word ends after whitespace or punctuation; the separator stays with it.
            if c.is_whitespace() || is_stop_like(c) || is_comma_like(c) {
                flush(&mut buf, &mut out);
            }
        }
        flush(&mut buf, &mut out);
    }
    out
}

/// Split `text` into the units the profile asks for, keeping trailing spaces with their word.
///
/// Guarantees `segment(text, kind).concat() == text` for every input.
pub fn segment(text: &str, kind: TypingChunk) -> Vec<String> {
    match kind {
        TypingChunk::Char => split_clusters(text),
        TypingChunk::Word => split_words(text),
        TypingChunk::Sentence => split_sentences(text),
    }
}

/// Sentence-granularity split: break after sentence-final punctuation (plus the whitespace and
/// closing quotes that trail it) and after every newline.
fn split_sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut after_break = false; // true right after 。！？.!?, while trailing blanks/quotes accumulate
    for c in text.chars() {
        if continues_cluster(&buf, c) {
            buf.push(c);
            continue;
        }
        if after_break {
            // Absorb the trailing whitespace / quotes that belong to the finished sentence,
            // but never a newline (it is a hard break of its own).
            // A straight `"` closes a quote only when one is open in this sentence; otherwise it
            // opens the next sentence's quote and must go with it.
            let closes_straight_quote = c == '"' && buf.matches('"').count() % 2 == 1;
            if (c.is_whitespace() && c != '\n')
                || c == '\u{201D}'
                || c == '\u{2019}'
                || closes_straight_quote
                || c == '」'
                || c == '』'
                || c == '”'
            {
                buf.push(c);
                continue;
            }
            out.push(std::mem::take(&mut buf));
            after_break = false;
        }
        buf.push(c);
        if c == '\n' {
            out.push(std::mem::take(&mut buf));
        } else if is_sentence_end(c) {
            after_break = true;
        }
    }
    flush(&mut buf, &mut out);
    out
}

// ---------------------------------------------------------------------------
// Pacing
// ---------------------------------------------------------------------------

/// One frame at 60 fps: beats shorter than this are merged (§9.3 frame alignment).
const FRAME_MS: u32 = 16;
/// Upper bound of a single beat, so a pathological profile cannot stall the writer.
const MAX_DELAY_MS: u32 = 1500;
/// The speed the spec's pause values are calibrated for (40 cps → scale 1.0).
const REFERENCE_CPS: u32 = 40;

/// Effective cps: `0` is treated as `1`, absurd values are capped.
fn effective_cps(cps: u32) -> u32 {
    cps.clamp(1, 10_000)
}

/// Pause scale: `clamp(40 / cps, 0.25, 2.0)` — faster typing, shorter pauses.
fn pause_scale(cps: u32) -> f64 {
    let cps = i64::from(effective_cps(cps));
    let scaled = i64::from(REFERENCE_CPS) * 1000 / cps; // permille, keeps the division exact enough
    let clamped = scaled.clamp(250, 2000);
    f64::from(u32::try_from(clamped).unwrap_or(250)) / 1000.0
}

/// Extra pause (ms) after a chunk, derived from its last meaningful character (§9.3):
/// paragraph +350, full stop +200, comma +80, scaled with speed.
fn punctuation_pause(chunk: &str, scale: f64) -> u32 {
    let spec = if chunk.ends_with('\n') {
        350 // paragraph break
    } else {
        match chunk.trim_end().chars().next_back() {
            Some(c) if is_stop_like(c) => 200,
            Some(c) if is_comma_like(c) => 80,
            _ => return 0,
        }
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let scaled = (f64::from(spec) * scale).round() as u32;
    scaled.max(1)
}

/// Log-normal jitter of `base` (§9.3): σ = 0.1 + 0.6·jitter, mean-preserving via the
/// `exp(−σ²/2)` correction, so the configured speed holds on average.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn jitter_delay(base: u32, jitter: f64, state: &mut u64) -> u32 {
    if jitter <= 0.0 {
        return base.max(1);
    }
    let sigma = 0.1 + 0.6 * jitter;
    let factor = f64::exp(sigma * normal(state) - sigma * sigma / 2.0);
    (f64::from(base) * factor)
        .round()
        .clamp(1.0, f64::from(MAX_DELAY_MS)) as u32
}

/// Normalise `jitter` to a 0..1 fraction, accepting a 0..100 percentage as well.
fn normalise_jitter(jitter: f32) -> f64 {
    let j = f64::from(jitter.max(0.0));
    if j > 1.0 { (j / 100.0).min(1.0) } else { j }
}

/// Split `text` into timed chunks. Deterministic for a given `seed`.
///
/// The sum of the delays is roughly `chars / cps` seconds plus the punctuation pauses; `jitter`
/// only moves time between chunks, it does not change the average speed. Text longer than
/// `instant_threshold` characters is written in one go (`typing.instant_threshold`, §6.11.7) —
/// nobody waits four minutes to watch a 10 000-character report appear.
pub fn plan(text: &str, profile: &TypingProfile, seed: u64) -> Vec<Chunk> {
    if text.is_empty() {
        return Vec::new();
    }
    if text.chars().count() > profile.instant_threshold {
        return vec![Chunk {
            text: text.to_owned(),
            delay_ms: 0,
        }];
    }
    let cps = effective_cps(profile.cps);
    let per_char = 1000u32 / cps;
    let jitter = normalise_jitter(profile.jitter);
    let scale = pause_scale(profile.cps);
    // The seed drives the rhythm; the chunking itself is seed-independent.
    let mut state = seed ^ u64::from(cps);

    let units = segment(text, profile.chunk);
    let mut chunks: Vec<Chunk> = Vec::with_capacity(units.len());
    for unit in units {
        if unit.is_empty() {
            continue;
        }
        let chars = u32::try_from(unit.chars().count()).unwrap_or(1).max(1);
        let base = per_char.saturating_mul(chars).max(1);
        let delay = beat(
            jitter_delay(base, jitter, &mut state),
            punctuation_pause(&unit, scale),
        );
        chunks.push(Chunk {
            text: unit,
            delay_ms: delay,
        });
    }
    align_frames(chunks)
}

/// One chunk's pause: the jittered typing time plus the punctuation pause, capped at
/// [`MAX_DELAY_MS`] — room for the punctuation pause is reserved first, so a slow profile never
/// loses the pause that makes a paragraph break or a full stop audible.
fn beat(typing_ms: u32, pause_ms: u32) -> u32 {
    let pause = pause_ms.min(MAX_DELAY_MS / 2);
    typing_ms.min(MAX_DELAY_MS - pause).saturating_add(pause).max(1)
}

/// Merge adjacent chunks until every beat is at least one frame long (§9.3 frame alignment).
///
/// A chunk that ends in a sentence pause is never merged into (the pause would be lost), and a
/// `\n` chunk is never merged with its neighbours (the paragraph pause must survive). A beat
/// that cannot be merged for those reasons is lengthened to one frame instead, so every beat but
/// the last is at least [`FRAME_MS`] long.
fn align_frames(chunks: Vec<Chunk>) -> Vec<Chunk> {
    let mut out: Vec<Chunk> = Vec::with_capacity(chunks.len());
    for cur in chunks {
        match out.last_mut() {
            // The previous beat is too fast and the merge would not swallow a newline or a
            // sentence pause → glue the current chunk onto it.
            Some(last)
                if last.delay_ms < FRAME_MS
                    && !last.text.ends_with('\n')
                    && !cur.text.ends_with('\n')
                    && !ends_with_pause(&cur.text) =>
            {
                last.text.push_str(&cur.text);
                last.delay_ms = last.delay_ms.saturating_add(cur.delay_ms);
            }
            last => {
                if let Some(last) = last {
                    last.delay_ms = last.delay_ms.max(FRAME_MS);
                }
                out.push(cur);
            }
        }
    }
    out
}

/// True when a chunk ends in punctuation whose pause must not be absorbed by frame merging.
fn ends_with_pause(text: &str) -> bool {
    match text.trim_end().chars().next_back() {
        Some(c) => is_stop_like(c) || is_comma_like(c),
        None => false,
    }
}

/// Estimated total duration (ms) of typing `text` with `profile`: deterministic, jitter-free.
///
/// Used for progress estimates and monotonic speed checks; ignores the (mean-preserving)
/// jitter, so it reflects the configured speed exactly.
pub fn estimate_duration_ms(text: &str, profile: &TypingProfile) -> u64 {
    if text.is_empty() {
        return 0;
    }
    if text.chars().count() > profile.instant_threshold {
        return 0; // written in one go
    }
    let cps = effective_cps(profile.cps);
    let per_char = 1000u32 / cps;
    let scale = pause_scale(profile.cps);
    // The same per-chunk beat as `plan` (without jitter), so slow profiles are not overestimated.
    segment(text, profile.chunk)
        .iter()
        .map(|unit| {
            let chars = u32::try_from(unit.chars().count()).unwrap_or(u32::MAX).max(1);
            u64::from(beat(
                per_char.saturating_mul(chars).max(1),
                punctuation_pause(unit, scale),
            ))
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(chunk: TypingChunk, cps: u32, jitter: f32) -> TypingProfile {
        TypingProfile {
            cps,
            jitter,
            chunk,
            instant_threshold: 100_000,
            pause_on_user_input: true,
            show_status: false,
        }
    }

    fn texts(chunks: &[Chunk]) -> Vec<String> {
        chunks.iter().map(|c| c.text.clone()).collect()
    }

    #[test]
    fn characters_are_one_chunk_each() {
        let p = profile(TypingChunk::Char, 50, 0.0);
        let chunks = plan("abc", &p, 1);
        assert_eq!(texts(&chunks), ["a", "b", "c"]);
        assert_eq!(chunks[0].delay_ms, 20, "1000/50 ms per character");
    }

    #[test]
    fn cjk_groups_two_characters() {
        let p = profile(TypingChunk::Word, 40, 0.0);
        let out = texts(&plan("今天天气很好", &p, 1));
        assert_eq!(out, ["今天", "天气", "很好"]);
        // Punctuation is a chunk of its own and never glued to ideographs.
        assert_eq!(texts(&plan("你好，世界", &p, 1)), ["你好", "，", "世界"]);
    }

    #[test]
    fn english_words_keep_their_trailing_space() {
        let p = profile(TypingChunk::Word, 40, 0.0);
        assert_eq!(
            texts(&plan("hello world now", &p, 1)),
            ["hello ", "world ", "now"]
        );
    }

    #[test]
    fn code_lines_fall_back_to_characters() {
        // Segmentation, not planning: at high speeds frame alignment merges beats again, which is
        // a pacing decision and says nothing about the granularity chosen here.
        let out = segment("let x = {a:1}; b", TypingChunk::Word);
        assert_eq!(out.concat(), "let x = {a:1}; b");
        assert!(
            out.iter().all(|c| c.chars().count() == 1),
            "code is typed per character: {out:?}"
        );
        // A line containing CJK is not treated as code even if it has symbols.
        let cjk = segment("总记录=1;", TypingChunk::Word);
        assert!(cjk.iter().any(|c| c.chars().count() > 1), "{cjk:?}");
    }

    #[test]
    fn skin_tones_flags_keycaps_and_tag_flags_are_one_cluster() {
        for (text, n) in [
            ("👍🏽", 1),
            ("🇨🇳🇯🇵", 2),
            ("1\u{FE0F}\u{20E3}", 1),
            ("🏴\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}", 1),
            ("a\u{1DC4}b", 2),
        ] {
            let parts = segment(text, TypingChunk::Char);
            assert_eq!(parts.len(), n, "{text:?} → {parts:?}");
            assert_eq!(parts.concat(), text);
        }
    }

    #[test]
    fn prose_with_one_semicolon_or_equals_sign_is_not_code() {
        assert!(!line_is_code("TODO: ship it; then revisit"));
        assert!(!line_is_code("a = b is fine"));
        assert!(line_is_code("let x = 1;"));
        assert!(line_is_code("fn main() {"));
        assert!(line_is_code("a=1 b=2 c=3"));
    }

    #[test]
    fn slow_profiles_keep_the_paragraph_pause_and_the_estimate_matches() {
        let p = profile(TypingChunk::Sentence, 1, 0.0);
        let chunks = plan("一二三四五。\n下", &p, 7);
        let sentence = chunks
            .iter()
            .find(|c| c.text.starts_with('一'))
            .map_or(0, |c| c.delay_ms);
        assert_eq!(sentence, MAX_DELAY_MS, "capped, pause included: {chunks:?}");
        assert!(beat(5000, 200) == MAX_DELAY_MS && beat(100, 200) == 300);
        assert!(
            beat(5000, 350) - 350 < MAX_DELAY_MS,
            "room is reserved for the pause"
        );
        let estimate = estimate_duration_ms("一二三", &p);
        assert_eq!(estimate, u64::from(MAX_DELAY_MS), "estimate uses the same cap");
    }

    #[test]
    fn out_of_range_jitter_settings_are_clamped_once() {
        let s = TypingSettings {
            jitter: 255,
            ..TypingSettings::default()
        };
        assert!((profile_of(&s).jitter - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn emoji_zwj_sequences_stay_in_one_chunk() {
        const FAMILY: &str = "👨‍👩‍👧‍👦";
        for kind in [TypingChunk::Char, TypingChunk::Word, TypingChunk::Sentence] {
            let out = segment(&format!("{FAMILY}ok"), kind);
            assert_eq!(out.concat(), format!("{FAMILY}ok"));
            // Whichever granularity is in use, the sequence is written in one go — typing half of
            // it would flash a different emoji in the document.
            assert!(
                out.iter().any(|c| c.contains(FAMILY)),
                "{kind:?} split the family emoji: {out:?}"
            );
        }
        assert_eq!(
            segment(FAMILY, TypingChunk::Char),
            [FAMILY],
            "on its own it is exactly one chunk"
        );
        // Variation selectors and combining marks glue on too.
        assert_eq!(segment("❤️é", TypingChunk::Char), ["❤️", "é"]);
    }

    #[test]
    fn sentences_split_on_terminators() {
        let p = profile(TypingChunk::Sentence, 40, 0.0);
        assert_eq!(
            texts(&plan("第一句。第二句！尾巴", &p, 1)),
            ["第一句。", "第二句！", "尾巴"]
        );
        // Trailing blanks and closing quotes join the finished sentence; an opening quote goes
        // with the sentence it opens.
        assert_eq!(
            segment("hi. \"done\"", TypingChunk::Sentence),
            ["hi. ", "\"done\""]
        );
        assert_eq!(segment("\"hi.\" ok", TypingChunk::Sentence), ["\"hi.\" ", "ok"]);
    }

    #[test]
    fn full_stop_and_newline_pause_longer_than_comma() {
        let p = profile(TypingChunk::Char, 40, 0.0); // 25 ms/char = the reference speed
        let chunks = plan("a,b.c\n", &p, 7);
        let of = |t: &str| {
            chunks
                .iter()
                .find(|c| c.text == t)
                .unwrap_or_else(|| panic!("no chunk {t:?}"))
                .delay_ms
        };
        assert_eq!(of(","), 25 + 80, "comma pause");
        assert_eq!(of("."), 25 + 200, "full stop pauses longer than a comma");
        assert_eq!(of("\n"), 25 + 350, "a paragraph break pauses longest");
    }

    #[test]
    fn pauses_shrink_with_speed() {
        // 80 cps → scale 0.5 → the 200 ms full stop becomes 100 ms.
        let chunks = plan("ab.", &profile(TypingChunk::Sentence, 80, 0.0), 5);
        assert_eq!(chunks[0].delay_ms, 12 * 3 + 100);
        // 200 cps hits the 0.25 floor: 50 ms, and the base is 5 ms/char.
        let fast = plan("ab.", &profile(TypingChunk::Sentence, 200, 0.0), 5);
        assert_eq!(fast[0].delay_ms, 5 * 3 + 50);
    }

    #[test]
    fn same_seed_reproduces_and_other_seed_does_not() {
        let p = profile(TypingChunk::Char, 25, 0.6);
        let text = "the quick brown fox jumps over the lazy dog again and again";
        let a = plan(text, &p, 42);
        assert_eq!(a, plan(text, &p, 42), "same seed, same plan");
        let b = plan(text, &p, 43);
        assert_ne!(a, b, "a different seed changes the rhythm");
        assert_eq!(
            texts(&a).concat(),
            texts(&b).concat(),
            "but the characters are identical"
        );
        assert!(a.iter().all(|c| c.delay_ms >= 1), "no zero-length beat");
    }

    #[test]
    fn jitter_stays_around_the_base() {
        let p = profile(TypingChunk::Char, 25, 0.6);
        let text = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let plan0 = plan(text, &p, 7);
        let base = 1000 / 25;
        assert!(plan0.iter().any(|c| c.delay_ms > base), "some beats slower");
        assert!(plan0.iter().any(|c| c.delay_ms < base), "some beats faster");
        let mean =
            plan0.iter().map(|c| u64::from(c.delay_ms)).sum::<u64>() / u64::try_from(text.len()).unwrap();
        assert!(
            (35..=45).contains(&mean),
            "mean beat {mean} ms drifted from the 40 ms base"
        );
    }

    #[test]
    fn frame_alignment_keeps_every_beat_but_the_last() {
        // 1000 cps → 1 ms per character, far below a frame.
        let p = profile(TypingChunk::Char, 1000, 0.0);
        let chunks = plan("abcdefghij", &p, 1);
        assert_eq!(
            texts(&chunks).concat(),
            "abcdefghij",
            "merging must not lose characters"
        );
        for c in &chunks[..chunks.len() - 1] {
            assert!(
                c.delay_ms >= FRAME_MS,
                "beat {} ms is below one frame",
                c.delay_ms
            );
        }
        // A newline is never swallowed by a merge.
        let with_nl = plan("abcdef\n", &profile(TypingChunk::Char, 1000, 0.0), 1);
        assert!(
            with_nl.iter().any(|c| c.text == "\n"),
            "the paragraph break survives: {:?}",
            texts(&with_nl)
        );
    }

    #[test]
    fn delay_is_capped_at_1500_ms() {
        let p = profile(TypingChunk::Sentence, 1, 0.0);
        let chunks = plan("一二三", &p, 1);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].delay_ms, MAX_DELAY_MS);
    }

    #[test]
    fn zero_cps_is_treated_as_one() {
        let p = profile(TypingChunk::Char, 0, 0.0);
        let chunks = plan("ab", &p, 1);
        assert_eq!(texts(&chunks), ["a", "b"]);
        assert!(
            chunks.iter().all(|c| c.delay_ms == 1000),
            "one character per second: {chunks:?}"
        );
    }

    #[test]
    fn estimate_is_monotonic_in_speed() {
        let text = "the quick brown fox。你好，世界！";
        let slow = estimate_duration_ms(text, &profile(TypingChunk::Word, 20, 0.0));
        let mid = estimate_duration_ms(text, &profile(TypingChunk::Word, 40, 0.0));
        let fast = estimate_duration_ms(text, &profile(TypingChunk::Word, 80, 0.0));
        assert!(slow > mid && mid > fast, "{slow} > {mid} > {fast}");
    }

    #[test]
    fn empty_text_produces_no_chunks() {
        for kind in [TypingChunk::Char, TypingChunk::Word, TypingChunk::Sentence] {
            assert!(plan("", &profile(kind, 40, 0.2), 1).is_empty());
            assert!(segment("", kind).is_empty());
            assert_eq!(estimate_duration_ms("", &profile(kind, 40, 0.2)), 0);
        }
    }

    #[test]
    fn long_text_is_written_in_one_go() {
        let mut p = profile(TypingChunk::Word, 40, 0.2);
        p.instant_threshold = 10;
        let chunks = plan("far more than ten characters", &p, 1);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].delay_ms, 0);
        p.instant_threshold = 10_000;
        assert!(plan("far more than ten characters", &p, 1).len() > 1);
    }

    #[test]
    fn a_percentage_jitter_is_accepted_too() {
        let fraction = plan("hello world", &profile(TypingChunk::Char, 25, 0.3), 9);
        let percent = plan("hello world", &profile(TypingChunk::Char, 25, 30.0), 9);
        assert_eq!(fraction, percent, "0.3 and 30 mean the same thing");
    }

    #[test]
    fn settings_convert_to_a_profile() {
        let s = TypingSettings {
            cps: 55,
            jitter: 40,
            ..TypingSettings::default()
        };
        let p = profile_of(&s);
        assert_eq!(p.cps, 55);
        assert!((p.jitter - 0.4).abs() < 1e-6, "{}", p.jitter);
        assert_eq!(p.instant_threshold, s.instant_threshold as usize);
    }

    mod property {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(512))]

            /// The cardinal invariant: chunking never alters the text.
            #[test]
            // A mix of latin, CJK, punctuation, blanks and an emoji sequence; `\P{Cs}`-style
            // classes are not supported by proptest's regex generator.
            fn segments_concatenate_to_the_input(text in "[a-zA-Z0-9 \\n\\t.,;:!?。，；：！？你好世界é❤️👨‍👩‍👧‍👦{}=]{0,80}") {
                for kind in [TypingChunk::Char, TypingChunk::Word, TypingChunk::Sentence] {
                    let parts = segment(&text, kind);
                    prop_assert_eq!(parts.concat(), text.clone(), "kind: {:?}", kind);
                    prop_assert!(parts.iter().all(|p| !p.is_empty()), "empty chunk for {text:?}");
                }
            }

            /// Planning keeps the text and keeps beats inside the allowed band.
            #[test]
            fn plan_preserves_text_and_bounds(text in "[a-z，。\\n]{0,60}", cps in 1u32..400, seed in any::<u64>()) {
                let p = profile(TypingChunk::Word, cps, 0.5);
                let chunks = plan(&text, &p, seed);
                prop_assert_eq!(chunks.iter().map(|c| c.text.as_str()).collect::<String>(), text.clone());
                let last = chunks.len().saturating_sub(1);
                for (i, c) in chunks.iter().enumerate() {
                    prop_assert!(c.delay_ms <= MAX_DELAY_MS, "delay {} over cap", c.delay_ms);
                    if i != last {
                        // Unmergeable fast beats are lengthened to one frame.
                        prop_assert!(c.delay_ms >= FRAME_MS, "sub-frame beat {:?}", c.text);
                    }
                }
            }

            /// Same seed → byte-identical plan; different seed → same characters.
            #[test]
            fn plan_is_reproducible(text in "[你好 world.]{0,50}", seed in any::<u64>()) {
                let p = profile(TypingChunk::Word, 40, 0.4);
                prop_assert_eq!(plan(&text, &p, seed), plan(&text, &p, seed));
            }
        }
    }
}
