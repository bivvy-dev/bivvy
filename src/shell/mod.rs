//! Shell command execution and environment management.

pub mod command;
pub mod debug;
pub mod platform;
pub(crate) mod quote;
pub mod refresh;
pub mod resume;

pub use command::{
    execute, execute_check, execute_check_with_path, execute_quiet, execute_streaming,
    CommandOptions, CommandResult, OutputCallback, OutputLine, OutputSink, SpawnHook,
    TerminationReason,
};
pub use platform::{detect_shell, is_ci, is_elevated, ShellInfo, ShellType};
pub use refresh::{PathChangeDetector, PathChangeResult, ShellReloadInfo};
pub use resume::{ReloadChoice, ResumeState};
