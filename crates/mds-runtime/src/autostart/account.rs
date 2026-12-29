//! The account of this run: its number, its name, and whether the home folder that this
//! run uses is the one of the account.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::AutostartError;

/// The variable that names the folder of the account on this system.
const HOME_NAME: &str = if cfg!(windows) {
    "LOCALAPPDATA"
} else {
    "HOME"
};

/// Why this run may not change the entries of its user: the folder that `var` names is
/// not the folder of the account, as the system knows it.
pub(super) fn home_refusal(var: &mut impl FnMut(&str) -> Option<OsString>) -> Option<String> {
    let named = var(HOME_NAME).map(PathBuf::from);
    let own = account_folder();
    match (named, own) {
        (Some(named), Some(own)) if same_folder(&named, &own) => None,
        _ => Some(format!(
            "{HOME_NAME} is not the folder of your account, so the system would not read the \
             entry there"
        )),
    }
}

/// Whether two paths name one folder that is there.
fn same_folder(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b && a.is_dir(),
        _ => false,
    }
}

/// The home folder of the account of this process, from the user database of the system.
#[cfg(unix)]
#[allow(unsafe_code)]
fn account_folder() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt as _;

    let uid = rustix::process::geteuid().as_raw();
    let mut size = 4096;
    // Bounded: the size is doubled at most up to 1 MiB.
    while size <= 1 << 20 {
        let mut buffer: Vec<libc::c_char> = vec![0; size];
        // SAFETY: an all-zero `passwd` is a valid value of this plain record.
        let mut record: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: each pointer is valid for the call, and `size` is the length of
        // `buffer`. The call keeps none of them.
        let code =
            unsafe { libc::getpwuid_r(uid, &mut record, buffer.as_mut_ptr(), size, &mut found) };
        if code == libc::ERANGE {
            size *= 2;
            continue;
        }
        if code != 0 || found.is_null() || record.pw_dir.is_null() {
            return None;
        }
        // SAFETY: on success `pw_dir` is a string that ends with a zero byte, in
        // `buffer`, which lives until the end of this block.
        let folder = unsafe { std::ffi::CStr::from_ptr(record.pw_dir) };
        return Some(PathBuf::from(std::ffi::OsStr::from_bytes(
            folder.to_bytes(),
        )));
    }
    None
}

#[cfg(windows)]
fn account_folder() -> Option<PathBuf> {
    super::windows::local_app_data()
}

/// The number of the user of this process; 0 where a system has none.
pub(super) fn uid() -> u32 {
    #[cfg(unix)]
    {
        rustix::process::geteuid().as_raw()
    }
    #[cfg(windows)]
    {
        0
    }
}

/// The name of the account for a Windows task; empty on the other systems.
pub(super) fn user_name() -> Result<String, AutostartError> {
    #[cfg(windows)]
    {
        super::windows::account_name()
            .ok_or_else(|| AutostartError::Unavailable("your account has no name".to_owned()))
    }
    #[cfg(unix)]
    {
        Ok(String::new())
    }
}

/// The full path of `schtasks`.
pub(super) fn task_tool() -> Result<PathBuf, AutostartError> {
    #[cfg(windows)]
    let folder = super::windows::system_directory();
    #[cfg(unix)]
    let folder: Option<PathBuf> = None;
    folder
        .map(|folder| folder.join("schtasks.exe"))
        .ok_or_else(|| {
            AutostartError::Unavailable("the folder of the system is not known".to_owned())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn only_the_folder_of_the_account_lets_the_system_change() {
        let own = account_folder().expect("this account has a home folder");
        let refused = |home: Option<&Path>| {
            home_refusal(&mut |name| {
                home.filter(|_| name == "HOME")
                    .map(|home| home.as_os_str().to_owned())
            })
        };
        assert_eq!(refused(Some(&own)), None);
        // Control: another folder, and no folder at all, are refused.
        let scratch = tempfile::tempdir().unwrap();
        let why = refused(Some(scratch.path())).unwrap();
        assert!(
            why.starts_with("HOME is not the folder of your account"),
            "{why}"
        );
        assert!(refused(None).is_some());
    }
}
