//! dusage: dependency-free disk tooling for Windows, Linux and macOS.

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
compile_error!("dusage supports Windows (NTFS), Linux and macOS only.");

pub mod archive;
pub mod archive_brotli;
pub mod archive_bz2;
pub mod archive_lz4;
pub mod archive_xz;
pub mod archive_zstd;
pub mod bytes;
pub mod cli;
pub mod cmd;
pub mod encoding_tables;
pub mod encodings;
pub mod findexpr;
pub mod glob;
pub mod guard;
pub mod hyperlink;
pub mod ignore;
pub mod model;
pub mod pattern;
pub mod pcre;
pub mod preset;
pub mod prune;
pub mod queue;
pub mod regex;
pub mod report;
pub mod scan;
pub mod search;
pub mod simd;
pub mod unicode;

#[cfg(target_os = "macos")]
pub mod mac;
#[cfg(target_os = "linux")]
pub mod unix;
#[cfg(windows)]
pub mod win;

#[cfg(target_os = "macos")]
pub use mac as native;
#[cfg(target_os = "linux")]
pub use unix as native;
#[cfg(windows)]
pub use win as native;

pub use queue::par_for_each;
