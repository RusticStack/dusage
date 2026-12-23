//! Windows-native layer. Every `unsafe` block and `extern` declaration in the
//! crate lives under this module; callers outside `win` see only safe APIs.

pub mod delete;
pub mod df;
pub mod enumerate;
pub mod mft;
pub mod prefetch;
pub mod sys;
pub mod usn;
pub mod watch;

/// Ceiling for the default worker count of `search` and `find`. Reading file contents
/// gains nothing reliable past eight and is slower at 32.
pub const MAX_WORKERS: usize = 8;

/// Ceiling for a metadata walk. A warm cache plateaus early, but the first scan of a drive
/// is made of small random reads and each worker keeps one in flight: on NVMe a cold
/// 329k-directory tree takes 12.0 s with 8 workers and 5.0 s with 32, and a warm one is no
/// slower.
pub const WALK_WORKERS: usize = 32;

/// Ceiling for deleting. NTFS serialises the metadata updates, so this levels off sooner
/// than a walk: 16 beats 8 by 22-27% and 32 adds nothing.
pub const DELETE_WORKERS: usize = 16;
