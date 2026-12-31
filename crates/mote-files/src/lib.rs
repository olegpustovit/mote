//! Files for mote apps: uploads that appear on disk whole or not at all, HTML forms with files, and downloads.
//! Linux makes a program wait for a disk whatever epoll says, so all of this runs on a few threads that end when idle.
mod dir;
pub mod form;
mod pool;
mod save;
mod send;
pub use dir::Dir;
pub use save::{Save, Saved};
pub use send::{Known, Show, clean_name};
#[cfg(test)]
mod testing;
