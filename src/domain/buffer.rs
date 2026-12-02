use serde::{Deserialize, Serialize};

/// Identity of a source snapshot: equal content yields the same revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceRevision(u64);

impl SourceRevision {
    pub fn of(content: &str) -> Self {
        // FNV-1a keeps the identity stable across processes, unlike `DefaultHasher`.
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for byte in content.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        Self(hash)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceBuffer {
    file_path: String,
    content: String,
}

impl SourceBuffer {
    pub fn new(file_path: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            file_path: file_path.into(),
            content: content.into(),
        }
    }

    pub fn file_path(&self) -> &str {
        &self.file_path
    }

    pub fn content(&self) -> &str {
        &self.content
    }

    pub fn revision(&self) -> SourceRevision {
        SourceRevision::of(&self.content)
    }

    pub fn line_count(&self) -> usize {
        self.content.lines().count().max(1)
    }
}
