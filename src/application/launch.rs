//! Consent before Alpha runs a local program.

pub const DISCLOSURE: &str = "Programs you launch run locally with your operating system permissions. AveLoop Alpha is not a sandbox: it does not limit what the program can read, write, or execute.";

/// Session-scoped: Alpha asks again after a restart.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LaunchConsent {
    granted: bool,
}

impl LaunchConsent {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_granted(&self) -> bool {
        self.granted
    }

    pub fn grant(&mut self) {
        self.granted = true;
    }

    /// Every launch must pass this; `Err` carries the text to show the user.
    pub fn require(&self) -> Result<(), &'static str> {
        if self.granted {
            Ok(())
        } else {
            Err(DISCLOSURE)
        }
    }
}
