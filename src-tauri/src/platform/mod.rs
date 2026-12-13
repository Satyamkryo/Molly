//! Platform seams. Windows first; every OS-specific call lives here so the
//! rest of the core can stay platform-neutral (Architecture section 1).

pub mod downloads;
pub mod folder;
pub mod memory;
