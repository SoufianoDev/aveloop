//! Debug Adapter Protocol transport, adapter selection, session lifecycle, inspection, and
//! observation capture.

mod adapter;
mod dap;
mod inspect;
mod observe;
mod session;

pub use adapter::Adapter;
pub use dap::{DapError, Incoming, Transport};
pub use inspect::{Breakpoint, BreakpointVerdict, Frame, Scope, Step, Variable};
pub use observe::{CLanguageAdapter, MemoryRead, MEMORY_READ_LIMIT};
pub use session::{Capabilities, LaunchRequest, Session, Stop};
