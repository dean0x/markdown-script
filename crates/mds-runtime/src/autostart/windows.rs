//! Windows: the folders and the name of the account, and the console window of the
//! program that starts by itself. This file needs `std` and `windows-sys` alone.

#![allow(unsafe_code)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt as _;
use std::path::PathBuf;

use windows_sys::Win32::Security::Authentication::Identity::{GetUserNameExW, NameSamCompatible};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Console::FreeConsole;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath};

/// The most UTF-16 units of a path or a name that is read.
const MAX_UNITS: usize = 32 * 1024;

/// The folder of the system, where `schtasks.exe` is. No variable names it.
pub(super) fn system_directory() -> Option<PathBuf> {
    let mut buffer = vec![0u16; 1024];
    // SAFETY: `buffer` holds as many units as the call is told.
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    let length = length as usize;
    (length > 0 && length < buffer.len())
        .then(|| PathBuf::from(OsString::from_wide(&buffer[..length])))
}

/// The local application data folder of the account, as the system knows it.
pub(super) fn local_app_data() -> Option<PathBuf> {
    let mut path: *mut u16 = std::ptr::null_mut();
    // SAFETY: the identifier lives as long as the program, no token names another user,
    // and `path` is a valid place for the result.
    let code =
        unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, std::ptr::null_mut(), &mut path) };
    let found = (code == 0 && !path.is_null()).then(|| {
        let mut length = 0;
        // SAFETY: on success `path` points to units that end with a zero unit; the look
        // stops there, and after `MAX_UNITS` at the latest.
        while length < MAX_UNITS && unsafe { *path.wrapping_add(length) } != 0 {
            length += 1;
        }
        // SAFETY: the loop above read these units.
        let units = unsafe { std::slice::from_raw_parts(path, length) };
        PathBuf::from(OsString::from_wide(units))
    });
    // SAFETY: the system made `path`, or left it null, which the free takes.
    unsafe { CoTaskMemFree(path.cast()) };
    found
}

/// The account of this process, as `DOMAIN\name`.
pub(super) fn account_name() -> Option<String> {
    let mut buffer = vec![0u16; 1024];
    let mut length = buffer.len() as u32;
    // SAFETY: `buffer` holds `length` units, and `length` is a valid place for the count.
    let done = unsafe { GetUserNameExW(NameSamCompatible, buffer.as_mut_ptr(), &mut length) };
    let length = length as usize;
    if !done || length == 0 || length > buffer.len() {
        return None;
    }
    String::from_utf16(&buffer[..length]).ok()
}

/// Leave the console that the system made for this program, so that no window stays
/// open. A program with no console loses nothing.
pub fn leave_console() {
    // SAFETY: the call takes no argument and touches no memory of this program.
    unsafe { FreeConsole() };
}
