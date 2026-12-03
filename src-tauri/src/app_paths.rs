//! The app's own folders, set once at startup. Kept in `nexterm_core::paths` so the
//! core modules (the bundled ConPTY lookup) and the remote node share them.

pub use nexterm_core::paths::{data_dir, init, resource, resource_dir};
