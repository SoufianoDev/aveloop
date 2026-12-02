//! Debug Adapter Protocol transport, adapter selection, and session lifecycle.

mod adapter;
mod dap;
mod session;

pub use adapter::Adapter;
pub use dap::{DapError, Incoming, Transport};
pub use session::{Capabilities, LaunchRequest, Session, Stop};
