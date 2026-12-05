//! Fast O(log L) UTF-8 byte offset to one-based display line mapper handling LF and CRLF inputs.

use okf_search_types::SourceSpan;

/// Precomputed table of starting byte offsets for each one-based display line.
#[derive(Debug, Clone)]
pub struct LineIndex {
    starts: Vec<usize>,
    total_len: usize,
}

impl LineIndex {
    /// Builds a `LineIndex` over `text` in a single linear pass.
    #[must_use]
    pub fn build(text: &str) -> Self {
        let mut starts = vec![0usize];
        let bytes = text.as_bytes();
        for (idx, &b) in bytes.iter().enumerate() {
            if b == b'\n' && idx.saturating_add(1) < bytes.len() {
                starts.push(idx.saturating_add(1));
            }
        }
        assert_ne!(starts.len(), 0);
        assert_eq!(starts[0], 0);
        Self {
            starts,
            total_len: bytes.len(),
        }
    }

    /// Returns total one-based display line count (`0` for an empty document).
    #[must_use]
    pub fn line_count(&self) -> u32 {
        if self.total_len == 0 {
            return 0;
        }
        let count = u32::try_from(self.starts.len()).unwrap_or(u32::MAX);
        assert!(count >= 1);
        count
    }

    /// Maps a UTF-8 byte offset into its one-based display line number.
    #[must_use]
    pub fn line_of(&self, byte_offset: usize) -> u32 {
        let clamped = byte_offset.min(self.total_len);
        let idx = self.starts.partition_point(|&s| s <= clamped);
        let line = u32::try_from(idx.max(1)).unwrap_or(u32::MAX);
        assert!(line >= 1);
        line
    }

    /// Builds a validated `SourceSpan` from half-open UTF-8 byte offsets `[start, end)`.
    #[must_use]
    pub fn span(&self, byte_start: usize, byte_end: usize) -> SourceSpan {
        let clamped_start = byte_start.min(self.total_len);
        let clamped_end = byte_end.clamp(clamped_start, self.total_len);
        let start_line = self.line_of(clamped_start);
        let end_probe = if clamped_end > clamped_start {
            clamped_end.saturating_sub(1)
        } else {
            clamped_start
        };
        let end_line = self.line_of(end_probe).max(start_line);
        let Ok(sp) = SourceSpan::new(
            u64::try_from(clamped_start).unwrap_or(u64::MAX),
            u64::try_from(clamped_end).unwrap_or(u64::MAX),
            start_line,
            end_line,
        ) else {
            unreachable!("clamped offsets and one-based lines always form a valid SourceSpan");
        };
        assert!(sp.byte_start <= sp.byte_end);
        assert!(sp.start_line <= sp.end_line);
        sp
    }
}
