//! The signals that ask a long run to stop: Ctrl-C, terminate and hang-up.

/// Call `on_stop` for each Ctrl-C, terminate and hang-up. A hang-up that is ignored when
/// this is called stays ignored: `nohup` starts a program in that way, so that it goes on
/// when its terminal closes.
///
/// # Errors
///
/// [`ctrlc::Error`] when the handler can not be set.
pub(crate) fn take_stop_signals(
    on_stop: impl FnMut() + Send + 'static,
) -> Result<(), ctrlc::Error> {
    #[cfg(unix)]
    let ignored = hang_up::is_ignored();
    ctrlc::set_handler(on_stop)?;
    // `ctrlc` takes the three signals together. A hang-up between its call and the next one
    // asks for a stop; this short moment is accepted.
    #[cfg(unix)]
    if ignored {
        hang_up::ignore();
    }
    Ok(())
}

#[cfg(unix)]
mod hang_up {
    /// Whether this process ignores a hang-up now. A failed look counts as no.
    pub(super) fn is_ignored() -> bool {
        // SAFETY: an all-zero `sigaction` is a valid value of this plain record.
        let mut now: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: with no new action, the call only writes the present one to `now`, which
        // is valid for the call.
        let done = unsafe { libc::sigaction(libc::SIGHUP, std::ptr::null(), &mut now) };
        done == 0 && now.sa_sigaction == libc::SIG_IGN
    }

    /// Ignore each hang-up from now on.
    pub(super) fn ignore() {
        // SAFETY: `SIG_IGN` is no function, so no code of this program runs at the signal.
        // The call can not fail for this signal and this action.
        unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
    }
}
