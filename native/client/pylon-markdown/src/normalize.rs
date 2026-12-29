//! A single newline around a heading, a quote, a fence or a table is a block boundary in chat. The block
//! grammar wants a blank line there, so one is inserted, never inside a fence.

use crate::js;

/// A line of the normalized text: a line of the source by its index, or an inserted empty one.
pub(crate) type Line = Option<usize>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Heading,
    Quote,
    Table,
}

/// Headings cap at three `#` here, and want a space, the end of the line or another character after them.
fn block_kind(line: &str) -> Option<Kind> {
    let rest = line.trim_start_matches(' ');
    let hashes = js::run_end(rest, 0, b'#');
    if (1..=3).contains(&hashes) {
        return Some(Kind::Heading);
    }
    rest.starts_with('>').then_some(Kind::Quote)
}

/// A table's separator row, such as `| --- | :--: |` or `--- | ---`.
fn is_table_separator(line: &str) -> bool {
    line.contains('-') && line.bytes().all(|b| matches!(b, b' ' | b':' | b'|' | b'-'))
}

fn is_fence(line: &str) -> bool {
    js::trim_start(line).starts_with("```")
}

fn is_blank(line: &str) -> bool {
    js::trim(line).is_empty()
}

pub(crate) fn normalize_lines(lines: &[&str]) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::with_capacity(lines.len());
    let mut in_fence = false;
    // A fence that never closes is not padded, so it stays part of its paragraph.
    let last_fence = lines.iter().rposition(|line| is_fence(line));
    let text = |line: Line| line.map_or("", |i| lines[i]);

    for (i, line) in lines.iter().enumerate() {
        let next = lines.get(i + 1).copied();
        let blank_above = out.last().is_none_or(|&above| is_blank(text(above)));
        if is_fence(line) {
            in_fence = !in_fence;
            if in_fence
                && last_fence.is_some_and(|last| i < last)
                && !out.is_empty()
                && !blank_above
            {
                out.push(None);
            }
            out.push(Some(i));
            if !in_fence && next.is_some_and(|next| !is_blank(next)) {
                out.push(None);
            }
            continue;
        }
        if in_fence {
            out.push(Some(i));
            continue;
        }

        let mut kind = block_kind(line);
        let previous = i.checked_sub(1).and_then(|p| block_kind(lines[p]));
        // A table's first line is its header, known by the separator row beneath it.
        if kind.is_none() && line.contains('|') && next.is_some_and(is_table_separator) {
            kind = Some(Kind::Table);
        }

        match kind {
            Some(Kind::Heading) => {
                if !blank_above {
                    out.push(None);
                }
                out.push(Some(i));
                if next.is_some_and(|next| !is_blank(next)) {
                    out.push(None);
                }
            }
            // Only the boundary before a table needs adding: its rows follow in line.
            Some(Kind::Table) => {
                if !blank_above {
                    out.push(None);
                }
                out.push(Some(i));
            }
            // Only the two ends of a run of quote lines are padded, so it stays one quote.
            Some(Kind::Quote) => {
                if !blank_above && previous != Some(Kind::Quote) {
                    out.push(None);
                }
                out.push(Some(i));
                if next.is_some_and(|next| !is_blank(next) && block_kind(next) != Some(Kind::Quote))
                {
                    out.push(None);
                }
            }
            None => out.push(Some(i)),
        }
    }
    out
}

/// `source` with the empty lines the block grammar needs around headings, quotes, fences and tables.
/// Lines are only added, never changed.
pub fn normalize_blocks(source: &str) -> String {
    let lines: Vec<&str> = source.split('\n').collect();
    let out: Vec<&str> = normalize_lines(&lines)
        .into_iter()
        .map(|line| line.map_or("", |i| lines[i]))
        .collect();
    out.join("\n")
}
