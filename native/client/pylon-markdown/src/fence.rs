//! Opening and closing lines of fenced code. The parser and the notification preview close a fence
//! differently, so the rule for what may follow the closing characters is passed in.

use crate::js;

/// A run of three or more fence characters that may close a block.
#[derive(Debug, Clone, Copy)]
struct Closer {
    start: usize,
    end: usize,
    /// Where the whole block ends when this run closes it.
    match_end: usize,
}

/// Every place in one text where a fence could close, found once.
#[derive(Debug)]
pub(crate) struct Closers {
    runs: Vec<Closer>,
    /// The longest run from each index on.
    longest: Vec<usize>,
}

/// What follows the spaces after a closing run: the end of the block, if the run may close there.
pub(crate) type Tail = fn(&str, usize) -> Option<usize>;

impl Closers {
    fn find(text: &str, fence: u8, tail: Tail) -> Self {
        let mut runs = Vec::new();
        let mut at = 0;
        while let Some(found) = text.as_bytes()[at..].iter().position(|&b| b == fence) {
            let start = at + found;
            let end = js::run_end(text, start, fence);
            at = end;
            if end - start >= 3
                && let Some(match_end) = tail(text, js::run_end(text, end, b' '))
            {
                runs.push(Closer {
                    start,
                    end,
                    match_end,
                });
            }
        }
        let mut longest = vec![0; runs.len() + 1];
        for (i, run) in runs.iter().enumerate().rev() {
            longest[i] = longest[i + 1].max(run.end - run.start);
        }
        Self { runs, longest }
    }
}

/// The closers of one text, per fence character, built when first asked for.
#[derive(Debug, Default)]
pub(crate) struct FenceCache {
    backtick: Option<Closers>,
    tilde: Option<Closers>,
}

/// A fenced block, as byte offsets into the text.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fence {
    /// Leading spaces before the opening fence.
    pub indent: usize,
    /// Length of the fence.
    pub ticks: usize,
    pub lang: Option<(usize, usize)>,
    pub body: (usize, usize),
    /// Where the closing fence starts.
    pub close: usize,
    /// End of everything the block consumes.
    pub end: usize,
}

/// The fenced block starting at byte `at`, the start of a line.
pub(crate) fn match_fence(
    text: &str,
    at: usize,
    cache: &mut FenceCache,
    tail: Tail,
) -> Option<Fence> {
    let open = js::run_end(text, at, b' ');
    let fence = *text.as_bytes().get(open)?;
    if fence != b'`' && fence != b'~' {
        return None;
    }
    let after = js::run_end(text, open, fence);
    let run = after - open;
    if run < 3 {
        return None;
    }

    // The rest of the opening line: spaces, at most one word (the language), spaces.
    let word_start = js::run_end(text, after, b' ');
    let word_end = text[word_start..]
        .find(js::is_space)
        .map_or(text.len(), |i| word_start + i);
    let line_end = js::run_end(text, word_end, b' ');
    if text.as_bytes().get(line_end) != Some(&b'\n') {
        return None;
    }
    let body_start = line_end + 1;

    let slot = if fence == b'`' {
        &mut cache.backtick
    } else {
        &mut cache.tilde
    };
    let closers = slot.get_or_insert_with(|| Closers::find(text, fence, tail));
    let first = closers.runs.partition_point(|c| c.start < body_start);
    // A run that starts where the body starts must leave the body one character.
    let usable = |c: &Closer| (c.end - c.start).min((c.end - body_start).saturating_sub(1));
    let longest = match closers.runs.get(first) {
        Some(c) => usable(c).max(closers.longest[first + 1]),
        None => 0,
    };

    // The whole run is the fence if something closes it. Otherwise a shorter fence takes the rest of the
    // run as the start of the language word, which only works when nothing separates the two.
    let (ticks, lang) = if longest >= run {
        (run, (word_start, word_end))
    } else {
        let attached = word_start == after || word_start == word_end;
        let ticks = longest.min(run - 1);
        if !attached || ticks < 3 {
            return None;
        }
        let end = if word_start == after { word_end } else { after };
        (ticks, (open + ticks, end))
    };

    let closer = closers.runs[first..].iter().find(|c| usable(c) >= ticks)?;
    let close = closer.end - ticks;
    let newline_before = close > body_start + 1 && text.as_bytes()[close - 1] == b'\n';
    Some(Fence {
        indent: open - at,
        ticks,
        lang: (lang.0 < lang.1).then_some(lang),
        body: (body_start, if newline_before { close - 1 } else { close }),
        close,
        end: closer.match_end,
    })
}
