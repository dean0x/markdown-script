//! The rules for a per-user base folder that an environment variable names, for the
//! response cache of the command line and for the state folder.

use std::ffi::OsString;
use std::path::PathBuf;

/// The absolute path that the variable `name` holds as `value`.
///
/// # Errors
///
/// Why the value is no base: `is unset` (also an empty value), `holds a forbidden
/// character` or `is relative`. The text never holds the value.
pub fn absolute_base(name: &str, value: Option<OsString>) -> Result<PathBuf, &'static str> {
    let path = PathBuf::from(value.filter(|v| !v.is_empty()).ok_or("is unset")?);
    mds::reject_forbidden_path("environment path", &path, name)
        .map_err(|_| "holds a forbidden character")?;
    if !path.is_absolute() {
        return Err("is relative");
    }
    Ok(path)
}
