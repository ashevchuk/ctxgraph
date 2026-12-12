//! Fixed-size line chunking.

use ctxgraph_core::output::{Chunk, LineRange};
use ctxgraph_core::traits::Chunker;

/// Splits text into chunks of a fixed number of lines. Registered as `lines`.
#[derive(Debug, Clone)]
pub struct LineChunker {
    lines_per_chunk: usize,
}

impl LineChunker {
    pub const NAME: &'static str = "lines";

    /// # Panics
    ///
    /// If `lines_per_chunk` is zero.
    pub fn new(lines_per_chunk: usize) -> Self {
        assert!(lines_per_chunk > 0, "lines_per_chunk must be positive");
        Self { lines_per_chunk }
    }
}

impl Chunker for LineChunker {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn chunk(&self, text: &str) -> Vec<Chunk> {
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let mut chunks = Vec::with_capacity(lines.len().div_ceil(self.lines_per_chunk));
        let mut byte = 0;
        let mut line = 1u64;
        for (index, group) in (0u32..).zip(lines.chunks(self.lines_per_chunk)) {
            let len: usize = group.iter().map(|l| l.len()).sum();
            let count = group.len() as u64;
            chunks.push(Chunk {
                index,
                lines: LineRange {
                    first: line,
                    last: line + count - 1,
                },
                bytes: byte..byte + len,
            });
            byte += len;
            line += count;
        }
        chunks
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_cover_the_text_with_stable_line_numbers() {
        let text = "a\nb\nc\nd\ne";
        let chunks = LineChunker::new(2).chunk(text);
        let ranges: Vec<_> = chunks
            .iter()
            .map(|c| (c.lines.first, c.lines.last))
            .collect();
        assert_eq!(ranges, vec![(1, 2), (3, 4), (5, 5)]);
        let rebuilt: String = chunks.iter().map(|c| &text[c.bytes.clone()]).collect();
        assert_eq!(rebuilt, text);
    }

    #[test]
    fn empty_text_has_no_chunks() {
        assert_eq!(LineChunker::new(3).chunk(""), Vec::new());
    }

    #[test]
    fn line_count_matches_str_lines() {
        for text in ["x", "x\n", "x\r\ny\r\n", "\n\n", "a\nb"] {
            let chunks = LineChunker::new(1).chunk(text);
            assert_eq!(chunks.len(), text.lines().count(), "{text:?}");
        }
    }
}
