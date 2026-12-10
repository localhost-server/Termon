use flate2::write::{GzDecoder, GzEncoder};
use flate2::Compression;
use std::collections::VecDeque;
use std::io::Write;

/// Result of finalizing a [`CommandOutputBuffer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedOutput {
    /// Captured bytes (stitched `head + truncation marker + tail` when truncated).
    pub raw_bytes: Vec<u8>,
    /// Total number of bytes pushed before truncation.
    pub total_bytes: usize,
    /// `true` when `total_bytes` exceeded the configured cap.
    pub truncated: bool,
}

/// Bounded streaming output capture buffer retaining a verbatim head (25%, 16 KB at 64 KB cap)
/// and a rolling tail (75%, 48 KB at 64 KB cap).
#[derive(Debug, Clone)]
pub struct CommandOutputBuffer {
    cap_bytes: usize,
    head_cap: usize,
    tail_cap: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total_bytes: usize,
}

impl CommandOutputBuffer {
    /// Create a new output buffer bounded to `cap_bytes` of retained payload.
    pub fn new(cap_bytes: usize) -> Self {
        let head_cap = cap_bytes / 4;
        let tail_cap = cap_bytes - head_cap;
        Self {
            cap_bytes,
            head_cap,
            tail_cap,
            head: Vec::new(),
            tail: VecDeque::new(),
            total_bytes: 0,
        }
    }

    /// Append a chunk of command output bytes without exceeding the configured cap in memory.
    pub fn push(&mut self, chunk: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(chunk.len());
        if chunk.is_empty() {
            return;
        }

        let head_rem = self.head_cap.saturating_sub(self.head.len());
        let to_head = head_rem.min(chunk.len());
        if to_head > 0 {
            self.head.extend_from_slice(&chunk[..to_head]);
        }

        let rest = &chunk[to_head..];
        if self.tail_cap > 0 && !rest.is_empty() {
            if rest.len() >= self.tail_cap {
                self.tail.clear();
                self.tail.extend(&rest[rest.len() - self.tail_cap..]);
            } else {
                let new_len = self.tail.len() + rest.len();
                if new_len > self.tail_cap {
                    let drop_count = new_len - self.tail_cap;
                    self.tail.drain(..drop_count);
                }
                self.tail.extend(rest);
            }
        }
    }

    /// Total bytes observed so far, including discarded middle bytes.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Finalize the buffer into a [`CapturedOutput`], stitching a truncation marker if needed.
    pub fn finish(self) -> CapturedOutput {
        let truncated = self.total_bytes > self.cap_bytes;
        if !truncated {
            let mut raw_bytes = Vec::with_capacity(self.head.len() + self.tail.len());
            raw_bytes.extend_from_slice(&self.head);
            let (a, b) = self.tail.as_slices();
            raw_bytes.extend_from_slice(a);
            raw_bytes.extend_from_slice(b);
            return CapturedOutput {
                raw_bytes,
                total_bytes: self.total_bytes,
                truncated: false,
            };
        }

        let omitted = self
            .total_bytes
            .saturating_sub(self.head.len() + self.tail.len());
        let marker = format!("\n[... {omitted} bytes truncated ...]\n");
        let mut raw_bytes = Vec::with_capacity(self.head.len() + marker.len() + self.tail.len());
        raw_bytes.extend_from_slice(&self.head);
        raw_bytes.extend_from_slice(marker.as_bytes());
        let (a, b) = self.tail.as_slices();
        raw_bytes.extend_from_slice(a);
        raw_bytes.extend_from_slice(b);
        CapturedOutput {
            raw_bytes,
            total_bytes: self.total_bytes,
            truncated: true,
        }
    }
}

/// Return `true` when `cmd` begins with a leading space (`HISTCONTROL=ignorespace` convention).
pub fn is_ignored_command(cmd: &str) -> bool {
    cmd.starts_with(' ')
}

/// Compress raw output bytes with gzip.
pub fn compress_bytes(input: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(input)?;
    encoder.finish()
}

/// Decompress gzip-compressed output bytes.
pub fn decompress_bytes(compressed: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut decoder = GzDecoder::new(Vec::new());
    decoder.write_all(compressed)?;
    decoder.finish()
}
