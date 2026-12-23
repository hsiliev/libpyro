//! Turning Ctrl-C into a flag, so that a burn can end cleanly: the drive's
//! cache flushed and the tray unlocked.

use std::sync::atomic::{AtomicBool, Ordering};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn set(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

/// From now on the first SIGINT or SIGTERM only sets the returned flag; a
/// second one ends the program as usual.
pub fn catch() -> &'static AtomicBool {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: a zeroed sigaction is valid, and the handler only stores an
        // atomic, which is safe in a signal handler.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = set as extern "C" fn(libc::c_int) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESETHAND | libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
    &INTERRUPTED
}

/// Runs a wait during which there is nothing to end cleanly, such as for an
/// answer from the user: a signal ends the program there, as usual.
pub fn uncaught<R>(wait: impl FnOnce() -> R) -> R {
    let before = [libc::SIGINT, libc::SIGTERM].map(|signal| {
        // SAFETY: zeroed sigactions are valid, SIG_DFL is zero, and `before`
        // is where the current action is stored.
        unsafe {
            let default: libc::sigaction = std::mem::zeroed();
            let mut before: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, &default, &mut before);
            (signal, before)
        }
    });
    let result = wait();
    for (signal, action) in before {
        // SAFETY: the action is the one that was there.
        unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) };
    }
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_signal_sets_the_flag() {
        let flag = super::catch();
        // SAFETY: the handler for SIGTERM was just installed.
        unsafe { libc::raise(libc::SIGTERM) };
        assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn a_signal_ends_a_program_that_is_only_waiting() {
        use std::os::unix::process::ExitStatusExt;
        const CHILD: &str = "PYRO_WAITING_CHILD";
        if std::env::var_os(CHILD).is_some() {
            super::catch();
            // SAFETY: raising a signal at this process is what is tested.
            super::uncaught(|| unsafe { libc::raise(libc::SIGTERM) });
            return;
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "interrupt::tests::a_signal_ends_a_program_that_is_only_waiting",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap()
            .status;
        assert_eq!(status.signal(), Some(libc::SIGTERM), "{status}");
    }

    #[test]
    fn catching_goes_on_after_the_wait() {
        let flag = super::catch();
        super::uncaught(|| {});
        // SAFETY: the handler for SIGINT is installed again.
        unsafe { libc::raise(libc::SIGINT) };
        assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
    }
}
