//! frecov: open-source file recovery.
//!
//! Hard rule: every source (disk, volume, image) is opened read-only. Nothing in this
//! crate writes to a source. Recovered data always goes to a separate output path.

pub mod carve;
pub mod device;
pub mod fs;
pub mod image;
pub mod partition;
pub mod reader;
pub mod repair;
pub mod safety;
pub mod thumbcache;
pub mod util;
