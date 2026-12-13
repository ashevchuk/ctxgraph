//! Starting a process that outlives the hook that starts it.

use std::path::Path;
use std::process::{Command, Stdio};

/// A command for `exe` that runs detached: no standard streams, its own
/// process group, and none of this process's handles.
///
/// The last point matters on Windows, where a child inherits every
/// inheritable handle of its parent, not only the ones given as its
/// standard streams. A hook's stdout is a pipe the host reads to the end;
/// a detached child holding a copy keeps the host waiting until the child
/// exits.
pub fn detached_command(exe: &Path) -> Command {
    let mut command = Command::new(exe);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // A signal to the host's process group does not reach it.
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        windows::keep_standard_handles_private();
    }
    command
}

// The only unsafe code in ctxgraph (design section 8).
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use std::ffi::c_void;

    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    const INVALID_HANDLE_VALUE: isize = -1;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(std_handle: u32) -> *mut c_void;
        fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
    }

    /// Stops this process's standard handles from being inherited by the
    /// children it starts from now on. A failure leaves them inheritable,
    /// which only makes the host wait longer.
    pub(super) fn keep_standard_handles_private() {
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: GetStdHandle takes one of the three constants and
            // returns a handle owned by the process (or null / invalid);
            // SetHandleInformation only changes the inherit flag of a valid
            // handle and is not called otherwise.
            unsafe {
                let handle = GetStdHandle(which);
                if !handle.is_null() && handle as isize != INVALID_HANDLE_VALUE {
                    SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }
    }
}
