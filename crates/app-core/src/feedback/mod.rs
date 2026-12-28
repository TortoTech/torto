//! Shared issue-report schema, bounded attachments, durable drafts and transport.
pub mod ebook;
pub mod images;
// 32 MiB ebook, three screenshots and a section ZIP, including base64 and JSON.
pub const MAX_REQUEST_BYTES: usize = 56 * 1024 * 1024;
pub mod model;
pub mod store;
pub mod transport;
