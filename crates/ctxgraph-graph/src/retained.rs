//! Parse trees kept between extractions of the same file, so that an
//! edited file re-parses only around the edit.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use tree_sitter::{InputEdit, Point, Tree};

struct Entry {
    path: PathBuf,
    source: Vec<u8>,
    tree: Tree,
}

/// The most recently extracted files, oldest first; none until a capacity
/// is set.
#[derive(Default)]
pub(crate) struct RetainedTrees {
    capacity: AtomicUsize,
    entries: Mutex<VecDeque<Entry>>,
}

impl std::fmt::Debug for RetainedTrees {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetainedTrees")
            .field("capacity", &self.capacity.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl RetainedTrees {
    pub(crate) fn set_capacity(&self, files: usize) {
        self.capacity.store(files, Ordering::Relaxed);
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while entries.len() > files {
            entries.pop_front();
        }
    }

    fn enabled(&self) -> bool {
        self.capacity.load(Ordering::Relaxed) > 0
    }

    /// The previous text and tree of `path`, edited to match `source`:
    /// ready to be passed to the parser as the old tree.
    pub(crate) fn take_edited(&self, path: &Path, source: &[u8]) -> Option<Tree> {
        if !self.enabled() {
            return None;
        }
        let entry = {
            let mut entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let index = entries.iter().position(|e| e.path == path)?;
            entries.remove(index)?
        };
        let mut tree = entry.tree;
        tree.edit(&input_edit(&entry.source, source));
        Some(tree)
    }

    /// Keeps `tree` for the next edit of `path`, unless it has syntax
    /// errors: nodes from error recovery, reused, can make a tree without
    /// errors that a full parse of the same text does not give.
    pub(crate) fn put(&self, path: &Path, source: &[u8], tree: Tree) {
        let capacity = self.capacity.load(Ordering::Relaxed);
        if capacity == 0 {
            return;
        }
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.retain(|e| e.path != path);
        if tree.root_node().has_error() {
            return;
        }
        entries.push_back(Entry {
            path: path.to_path_buf(),
            source: source.to_vec(),
            tree,
        });
        while entries.len() > capacity {
            entries.pop_front();
        }
    }
}

/// The single edit turning `old` into `new`: everything between their
/// common prefix and common suffix, widened to whole UTF-8 characters.
pub(crate) fn input_edit(old: &[u8], new: &[u8]) -> InputEdit {
    let mut prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    // The parser reads whole characters: an edit inside one changes it.
    while prefix > 0 && (is_continuation(old.get(prefix)) || is_continuation(new.get(prefix))) {
        prefix -= 1;
    }
    let room = old.len().min(new.len()) - prefix;
    let mut suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    while suffix > 0 && is_continuation(old.get(old.len() - suffix)) {
        suffix -= 1;
    }
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    InputEdit {
        start_byte: prefix,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position: point_at(old, prefix),
        old_end_position: point_at(old, old_end),
        new_end_position: point_at(new, new_end),
    }
}

/// Whether `byte` continues a UTF-8 character rather than starting one.
fn is_continuation(byte: Option<&u8>) -> bool {
    byte.is_some_and(|&b| b & 0b1100_0000 == 0b1000_0000)
}

/// Row and byte column of `byte` in `text`.
// Runs once per edit over at most one file; not worth a SIMD counting
// dependency (`bytecount`).
#[allow(clippy::naive_bytecount)]
fn point_at(text: &[u8], byte: usize) -> Point {
    let before = &text[..byte];
    let row = before.iter().filter(|&&b| b == b'\n').count();
    let column = before
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(byte, |newline| byte - newline - 1);
    Point { row, column }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_edit_covers_whole_characters() {
        // `é` to `è` shares the first byte; `é` to `ĩ` the last.
        let edit = input_edit("aé b".as_bytes(), "aè b".as_bytes());
        assert_eq!(
            (edit.start_byte, edit.old_end_byte, edit.new_end_byte),
            (1, 3, 3)
        );
        let edit = input_edit("aé".as_bytes(), "aĩ".as_bytes());
        assert_eq!(
            (edit.start_byte, edit.old_end_byte, edit.new_end_byte),
            (1, 3, 3)
        );
    }

    #[test]
    fn the_edit_spans_only_what_changed() {
        let edit = input_edit(b"ab\ncd\nef", b"ab\ncXYd\nef");
        assert_eq!(
            (edit.start_byte, edit.old_end_byte, edit.new_end_byte),
            (4, 4, 6)
        );
        assert_eq!(edit.start_position, Point { row: 1, column: 1 });
        assert_eq!(edit.new_end_position, Point { row: 1, column: 3 });

        // Repeated text: prefix and suffix may not overlap.
        let edit = input_edit(b"aaaa", b"aa");
        assert_eq!(
            (edit.start_byte, edit.old_end_byte, edit.new_end_byte),
            (2, 4, 2)
        );
        let same = input_edit(b"xyz", b"xyz");
        assert_eq!(
            (same.start_byte, same.old_end_byte, same.new_end_byte),
            (3, 3, 3)
        );
    }
}
