//! Source discovery, ignore handling, and path safety.

mod local;
mod security;

pub use local::{discover_files, FileStamp, SourceFile};
pub use security::{canonical_source_file, canonical_source_root, canonical_source_root_within};
