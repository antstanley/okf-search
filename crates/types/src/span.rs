//! Inclusive display line spans and combined UTF-8 byte/line source spans.

use serde::{Deserialize, Deserializer, Serialize};

use crate::error::TypeError;

/// Inclusive one-based display line interval `[start_line, end_line]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct LineSpan {
    /// First included display line (one-based).
    pub start_line: u32,
    /// Last included display line (one-based, `>= start_line`).
    pub end_line: u32,
}

impl LineSpan {
    /// Constructs a validated `LineSpan`.
    pub fn new(start_line: u32, end_line: u32) -> Result<Self, TypeError> {
        if start_line == 0 {
            return Err(TypeError::InvalidSpan {
                reason: "start_line must be >= 1",
            });
        }
        if end_line < start_line {
            return Err(TypeError::InvalidSpan {
                reason: "end_line must be >= start_line",
            });
        }
        assert!(start_line >= 1);
        assert!(end_line >= start_line);
        Ok(Self {
            start_line,
            end_line,
        })
    }

    /// Returns the number of display lines covered by this inclusive interval.
    #[must_use]
    pub fn line_count(self) -> u32 {
        assert!(self.start_line >= 1);
        assert!(self.end_line >= self.start_line);
        self.end_line
            .saturating_sub(self.start_line)
            .saturating_add(1)
    }
}

impl<'de> Deserialize<'de> for LineSpan {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawLineSpan {
            start_line: u32,
            end_line: u32,
        }
        let raw = RawLineSpan::deserialize(deserializer)?;
        Self::new(raw.start_line, raw.end_line).map_err(serde::de::Error::custom)
    }
}

/// Combined half-open UTF-8 byte range and one-based inclusive line range for one source slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct SourceSpan {
    /// Inclusive UTF-8 start byte offset.
    pub byte_start: u64,
    /// Exclusive UTF-8 end byte offset (`>= byte_start`).
    pub byte_end: u64,
    /// Inclusive one-based starting display line.
    pub start_line: u32,
    /// Inclusive one-based ending display line (`>= start_line`).
    pub end_line: u32,
}

impl SourceSpan {
    /// Constructs a validated `SourceSpan`.
    pub fn new(
        byte_start: u64,
        byte_end: u64,
        start_line: u32,
        end_line: u32,
    ) -> Result<Self, TypeError> {
        if byte_end < byte_start {
            return Err(TypeError::InvalidSpan {
                reason: "byte_end must be >= byte_start",
            });
        }
        let lines = LineSpan::new(start_line, end_line)?;
        assert!(byte_start <= byte_end);
        assert!(lines.start_line >= 1);
        Ok(Self {
            byte_start,
            byte_end,
            start_line: lines.start_line,
            end_line: lines.end_line,
        })
    }

    /// Returns the length of this span in bytes.
    #[must_use]
    pub fn byte_len(self) -> u64 {
        assert!(self.byte_end >= self.byte_start);
        assert!(self.start_line >= 1);
        self.byte_end.saturating_sub(self.byte_start)
    }

    /// Extracts the inclusive line interval for this source span.
    #[must_use]
    pub fn line_span(self) -> LineSpan {
        assert!(self.start_line >= 1);
        assert!(self.end_line >= self.start_line);
        LineSpan {
            start_line: self.start_line,
            end_line: self.end_line,
        }
    }
}

impl<'de> Deserialize<'de> for SourceSpan {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawSourceSpan {
            byte_start: u64,
            byte_end: u64,
            start_line: u32,
            end_line: u32,
        }
        let raw = RawSourceSpan::deserialize(deserializer)?;
        Self::new(raw.byte_start, raw.byte_end, raw.start_line, raw.end_line)
            .map_err(serde::de::Error::custom)
    }
}
