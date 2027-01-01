// What only `upload` uses is not worth a mark at every place. Building the workspace turns the feature on and checks.
#![cfg_attr(not(feature = "upload"), allow(dead_code, unused_variables))]
#[doc(hidden)]
pub mod head;
pub mod client;
pub mod conf;
#[cfg(feature = "count")]
pub mod count;
pub mod hash;
pub mod http;
pub mod json;
pub mod log;
pub mod memory;
#[cfg(feature = "process")]
pub mod process;
pub mod rt;
mod sys;
#[cfg(feature = "task")]
pub mod task;
pub mod test;
pub mod topic;
#[cfg(feature = "upload")]
pub mod upload;
#[cfg(test)]
mod fuzz;
