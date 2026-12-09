use cgrx_core::ByteRange;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ContextWindow {
    lines: usize,
}

impl ContextWindow {
    #[must_use]
    pub const fn lines(lines: usize) -> Self {
        Self { lines }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceSlice {
    pub range: ByteRange,
    pub bytes: Vec<u8>,
}

impl SourceSlice {
    #[must_use]
    pub fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

#[must_use]
pub fn slice_source(source: &[u8], requested: ByteRange, window: ContextWindow) -> SourceSlice {
    let Some(range) = expanded_range(source, requested, window) else {
        let start = clamp_start_to_utf8(source, requested.start.min(source.len()));
        return SourceSlice {
            range: ByteRange::new(start, start),
            bytes: Vec::new(),
        };
    };
    SourceSlice {
        range,
        bytes: source[range.start..range.end].to_vec(),
    }
}

fn expanded_range(source: &[u8], requested: ByteRange, window: ContextWindow) -> Option<ByteRange> {
    let mut start = requested.start.min(source.len());
    let mut end = requested.end.min(source.len()).max(start);
    start = clamp_start_to_utf8(source, start);
    end = clamp_end_to_utf8(source, end);

    if start == end {
        return None;
    }

    start = line_start(source, start);
    end = line_end(source, end);
    for _ in 0..window.lines {
        start = previous_line_start(source, start);
        end = next_line_end(source, end);
    }

    Some(ByteRange::new(start, end))
}

#[must_use]
pub fn merge_slices(
    source: &[u8],
    ranges: &[ByteRange],
    window: ContextWindow,
) -> Vec<SourceSlice> {
    let mut expanded: Vec<ByteRange> = ranges
        .iter()
        .copied()
        .filter_map(|range| expanded_range(source, range, window))
        .collect();
    expanded.sort_unstable_by_key(|range| (range.start, range.end));

    let mut merged_ranges: Vec<ByteRange> = Vec::with_capacity(expanded.len());
    for range in expanded {
        if let Some(previous) = merged_ranges.last_mut()
            && range.start <= previous.end
        {
            previous.end = previous.end.max(range.end);
            continue;
        }
        merged_ranges.push(range);
    }
    merged_ranges
        .into_iter()
        .map(|range| SourceSlice {
            range,
            bytes: source[range.start..range.end].to_vec(),
        })
        .collect()
}

fn clamp_start_to_utf8(source: &[u8], mut position: usize) -> usize {
    while position > 0 && position < source.len() && is_utf8_continuation(source[position]) {
        position -= 1;
    }
    position
}

fn clamp_end_to_utf8(source: &[u8], mut position: usize) -> usize {
    while position < source.len() && is_utf8_continuation(source[position]) {
        position += 1;
    }
    position
}

const fn is_utf8_continuation(byte: u8) -> bool {
    byte & 0b1100_0000 == 0b1000_0000
}

fn line_start(source: &[u8], position: usize) -> usize {
    source[..position]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1)
}

fn line_end(source: &[u8], position: usize) -> usize {
    source[position..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(source.len(), |index| position + index + 1)
}

fn previous_line_start(source: &[u8], current_start: usize) -> usize {
    if current_start == 0 {
        return 0;
    }
    line_start(source, current_start.saturating_sub(1))
}

fn next_line_end(source: &[u8], current_end: usize) -> usize {
    if current_end >= source.len() {
        return source.len();
    }
    line_end(source, current_end)
}
