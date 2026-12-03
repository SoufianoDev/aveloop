//! Debug Adapter Protocol transport, adapter selection, session lifecycle, and inspection.

mod adapter;
mod dap;
mod inspect;
mod session;

pub use adapter::Adapter;
pub use dap::{DapError, Incoming, Transport};
pub use inspect::{Breakpoint, BreakpointVerdict, Frame, Scope, Step, Variable};
pub use session::{Capabilities, LaunchRequest, Session, Stop};
