// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::cell::Cell;
use std::collections::{HashMap, hash_map::Entry};
use std::mem::size_of_val;

// Explicit style tags keep a bit offset every 64 cells for point reads.
const BLOCK: usize = 64;

struct Template {
    cell: Cell,
    glyph_bits: u32,
}

#[derive(Clone, Copy, Default)]
struct Phase {
    style: u16,
    glyph_bits: u8,
}

struct StyleChange {
    column: u16,
    style: u16,
}

enum StyleIndex {
    // Even and odd columns each have a fixed scalar width and a usual style.
    // A changed style supplies its own base scalar, pen and combining marks.
    Pattern {
        phases: [Phase; 2],
        changes: Box<[StyleChange]>,
    },
    Explicit {
        bits: u32,
        offsets: Box<[usize]>,
    },
}

impl StyleIndex {
    fn bytes(&self) -> usize {
        match self {
            Self::Pattern { changes, .. } => size_of_val(&**changes),
            Self::Explicit { offsets, .. } => size_of_val(&**offsets),
        }
    }
}

pub(super) struct GlyphSpan {
    templates: Box<[Template]>,
    words: Box<[u32]>,
    len: usize,
    index: StyleIndex,
}

// Include a sentinel for a final field that straddles a word boundary.
fn words_for(bits: usize) -> usize {
    bits.div_ceil(32) + 1
}

impl GlyphSpan {
    pub(super) fn pack(cells: &[Cell]) -> Option<Self> {
        // The style includes occupancy, pen and combining marks. Only the base
        // scalar is stored separately.
        let mut by_style = HashMap::new();
        let mut ranges: Vec<(Cell, u32, u32, [usize; 2])> = Vec::new();
        let mut styles = Vec::with_capacity(cells.len());
        for (col, &cell) in cells.iter().enumerate() {
            let glyph = u32::from(cell.glyph());
            let style = cell.with_glyph('\0');
            let index = match by_style.entry(style) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let index = u16::try_from(ranges.len()).ok()?;
                    ranges.push((style, glyph, glyph, [0; 2]));
                    *entry.insert(index)
                }
            };
            let (_, low, high, counts) = &mut ranges[usize::from(index)];
            *low = (*low).min(glyph);
            *high = (*high).max(glyph);
            counts[col % 2] += 1;
            styles.push(index);
        }

        let tag_bits = u32::BITS
            - u32::try_from(ranges.len().checked_sub(1)?)
                .ok()?
                .leading_zeros();
        let mut explicit_bits = cells.len() * tag_bits as usize;
        let mut phases = [Phase::default(); 2];
        let mut most = [0; 2];
        let mut templates = Vec::with_capacity(ranges.len());
        for (style, low, high, counts) in ranges {
            let glyph_bits = u32::BITS - (high - low).leading_zeros();
            explicit_bits += (counts[0] + counts[1]) * glyph_bits as usize;
            for (parity, count) in counts.into_iter().enumerate() {
                let phase = &mut phases[parity];
                if count > 0 {
                    phase.glyph_bits = phase.glyph_bits.max(glyph_bits as u8);
                }
                if count > most[parity] {
                    most[parity] = count;
                    phase.style = u16::try_from(templates.len()).ok()?;
                }
            }
            templates.push(Template {
                cell: style.with_glyph(char::from_u32(low)?),
                glyph_bits,
            });
        }

        let len = cells.len();
        let changed = len - most[0] - most[1];
        let pattern_bits = len.div_ceil(2) * usize::from(phases[0].glyph_bits)
            + (len / 2) * usize::from(phases[1].glyph_bits);
        let pattern_bytes =
            words_for(pattern_bits) * size_of::<u32>() + changed * size_of::<StyleChange>();
        let blocks = len.div_ceil(BLOCK);
        let explicit_bytes =
            words_for(explicit_bits) * size_of::<u32>() + blocks * size_of::<usize>();
        let pattern = u16::try_from(len - 1).is_ok() && pattern_bytes <= explicit_bytes;
        let (payload_bits, payload_bytes) = if pattern {
            (pattern_bits, pattern_bytes)
        } else {
            (explicit_bits, explicit_bytes)
        };
        if size_of::<Self>() + size_of_val(templates.as_slice()) + payload_bytes
            >= size_of_val(cells)
        {
            return None;
        }

        let mut words = vec![0; words_for(payload_bits)];
        let mut offsets = Vec::with_capacity(if pattern { 0 } else { blocks });
        let mut changes = Vec::with_capacity(if pattern { changed } else { 0 });
        let mut pos = 0;
        for (i, (&cell, style)) in cells.iter().zip(styles).enumerate() {
            let template = &templates[usize::from(style)];
            let width = if pattern {
                let phase = phases[i % 2];
                if style != phase.style {
                    changes.push(StyleChange {
                        column: u16::try_from(i).ok()?,
                        style,
                    });
                }
                u32::from(phase.glyph_bits)
            } else {
                if i.is_multiple_of(BLOCK) {
                    offsets.push(pos);
                }
                put(&mut words, &mut pos, u32::from(style), tag_bits);
                template.glyph_bits
            };
            let delta = u32::from(cell.glyph()) - u32::from(template.cell.glyph());
            put(&mut words, &mut pos, delta, width);
        }
        debug_assert_eq!(pos, payload_bits);
        let index = if pattern {
            StyleIndex::Pattern {
                phases,
                changes: changes.into_boxed_slice(),
            }
        } else {
            StyleIndex::Explicit {
                bits: tag_bits,
                offsets: offsets.into_boxed_slice(),
            }
        };
        Some(Self {
            templates: templates.into_boxed_slice(),
            words: words.into_boxed_slice(),
            len,
            index,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn bytes(&self) -> usize {
        size_of::<Self>()
            + size_of_val(&*self.templates)
            + size_of_val(&*self.words)
            + self.index.bytes()
    }

    pub(super) fn get(&self, index: usize) -> Option<Cell> {
        if index >= self.len {
            return None;
        }
        Some(match &self.index {
            StyleIndex::Pattern { phases, changes } => {
                let first = usize::from(phases[0].glyph_bits);
                let pair = first + usize::from(phases[1].glyph_bits);
                let mut pos = (index / 2) * pair + (index % 2) * first;
                let phase = phases[index % 2];
                let style = changes
                    .binary_search_by_key(&index, |change| usize::from(change.column))
                    .map_or(phase.style, |i| changes[i].style);
                self.read_glyph(usize::from(style), u32::from(phase.glyph_bits), &mut pos)
            }
            StyleIndex::Explicit { bits, offsets } => {
                let mut pos = offsets[index / BLOCK];
                for _ in 0..index % BLOCK {
                    let style = take(&self.words, &mut pos, *bits) as usize;
                    pos += self.templates[style].glyph_bits as usize;
                }
                self.next_explicit(*bits, &mut pos)
            }
        })
    }

    pub(super) fn restore(&self, target: &mut [Cell]) {
        let target = &mut target[..self.len];
        let mut pos = 0;
        match &self.index {
            StyleIndex::Pattern { phases, changes } => {
                let mut changes = changes.iter().peekable();
                for (i, cell) in target.iter_mut().enumerate() {
                    let phase = phases[i % 2];
                    let style = changes
                        .next_if(|ch| usize::from(ch.column) == i)
                        .map_or(phase.style, |ch| ch.style);
                    *cell =
                        self.read_glyph(usize::from(style), u32::from(phase.glyph_bits), &mut pos);
                }
            }
            StyleIndex::Explicit { bits, .. } => {
                for cell in target {
                    *cell = self.next_explicit(*bits, &mut pos);
                }
            }
        }
    }

    fn next_explicit(&self, bits: u32, pos: &mut usize) -> Cell {
        let style = take(&self.words, pos, bits) as usize;
        self.read_glyph(style, self.templates[style].glyph_bits, pos)
    }

    fn read_glyph(&self, style: usize, bits: u32, pos: &mut usize) -> Cell {
        let template = &self.templates[style];
        let scalar = u32::from(template.cell.glyph()) + take(&self.words, pos, bits);
        template
            .cell
            .with_glyph(char::from_u32(scalar).expect("stored Unicode scalar"))
    }
}

fn put(words: &mut [u32], pos: &mut usize, value: u32, width: u32) {
    if width != 0 {
        let word = *pos / 32;
        let shifted = u64::from(value) << (*pos % 32);
        words[word] |= shifted as u32;
        words[word + 1] |= (shifted >> 32) as u32;
        *pos += width as usize;
    }
}

fn take(words: &[u32], pos: &mut usize, width: u32) -> u32 {
    if width == 0 {
        return 0;
    }
    let word = *pos / 32;
    let pair = u64::from(words[word]) | (u64::from(words[word + 1]) << 32);
    let value = (pair >> (*pos % 32)) as u32 & ((1 << width) - 1);
    *pos += width as usize;
    value
}
