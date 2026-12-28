//! One chronological history for both documents. Offsets refer to UTF-8 bytes.
use super::Comparison;
use egui::{TextBuffer, text::CharIndex};
use std::ops::Range;

pub(super) struct Change {
    pub side: usize,
    pub anchor: Option<[usize; 2]>,
    block: usize,
    patches: Vec<Patch>,
}

pub(super) struct Patch {
    range: Range<usize>,
    previous: String,
}

impl Patch {
    pub fn replace(text: &mut String, range: Range<usize>, replacement: &str) -> Self {
        let previous = text[range.clone()].to_owned();
        let start = range.start;
        text.replace_range(range, replacement);
        Self { range: start..start + replacement.len(), previous }
    }
}

// Capture mutations rather than copying the whole editor on every frame.
// Replacing a selection (delete + insert) is one undo step.
pub(super) struct Buffer<'a> {
    pub text: &'a mut String,
    pub patches: &'a mut Vec<Patch>,
}

impl TextBuffer for Buffer<'_> {
    fn is_mutable(&self) -> bool {
        true
    }
    fn as_str(&self) -> &str {
        self.text
    }
    fn type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Buffer<'static>>()
    }

    fn insert_text(&mut self, text: &str, index: CharIndex) -> usize {
        if text.is_empty() {
            return 0;
        }
        let start = self.byte_index_from_char_index(index).0;
        self.patches.push(Patch::replace(self.text, start..start, text));
        text.chars().count()
    }

    fn delete_char_range(&mut self, range: Range<CharIndex>) {
        if range.is_empty() {
            return;
        }
        let start = self.byte_index_from_char_index(range.start).0;
        let end = self.byte_index_from_char_index(range.end).0;
        self.patches.push(Patch::replace(self.text, start..end, ""));
    }
}

impl Comparison {
    pub(super) fn record(&mut self, side: usize, patches: Vec<Patch>) {
        if patches.is_empty() {
            return;
        }
        self.redo.clear();
        self.undo.push(Change { side, block: self.current, anchor: self.anchor.take(), patches });
    }

    pub(super) fn apply_history(&mut self, redo: bool) {
        let (source, destination) =
            if redo { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
        let Some(mut change) = source.pop() else { return };
        let side = change.side;
        let text = &mut self.files[side].text;
        change.patches.reverse();
        let mut end = 0;
        for patch in &mut change.patches {
            *patch = Patch::replace(text, patch.range.clone(), &patch.previous);
            end = patch.range.end;
        }
        let caret = text[..end].chars().count();
        std::mem::swap(&mut self.current, &mut change.block);
        std::mem::swap(&mut self.anchor, &mut change.anchor);
        destination.push(change);
        self.rebuild();
        self.jump(0);
        let line = self.offsets[side].partition_point(|&offset| offset <= end).saturating_sub(1);
        if let Some(i) = self.rows.iter().position(|row| row.index[side] == Some(line)) {
            self.scroll_to = Some(i);
        }
        if self.editing {
            self.grid.caret = Some((side, caret));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_stores_only_changed_bytes() {
        let mut text = "верх\n1\n2\nцентр\nконец".to_owned();
        let start = "верх\n".len();
        let patch = Patch::replace(&mut text, start..start + 4, "🙂\n");
        assert_eq!(patch.previous, "1\n2\n");
        assert_eq!(&text[patch.range], "🙂\n");
    }
}
