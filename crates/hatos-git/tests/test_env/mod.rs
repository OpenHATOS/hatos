//! Preserve coverage output while isolating subprocess environments.
use std::process::Command;

pub trait IsolatedCommand {
    fn isolated_env(&mut self) -> &mut Self;
}

impl IsolatedCommand for Command {
    fn isolated_env(&mut self) -> &mut Self {
        self.env_clear();
        if let Some(path) = std::env::var_os("LLVM_PROFILE_FILE") {
            self.env("LLVM_PROFILE_FILE", path);
        }
        self
    }
}
