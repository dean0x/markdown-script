//! The text of the entry that starts the program after a restart: a launchd agent, a
//! systemd user unit and a task of the Windows Task Scheduler. Each function is pure, so
//! the text of each system is checked on each system.
//!
//! An entry holds two paths, the version and nothing else: no secret, no address and no
//! name of a live folder.

use super::AutostartError;

/// The hidden command that the entry runs. The state folder follows it.
pub const COMMAND: &str = "autostart-run";
/// The label of the launchd agent.
pub const LABEL: &str = "io.github.dean0x.mdscript.autostart";
/// The name of the systemd user unit.
pub const UNIT: &str = "mds-autostart.service";
/// The word before the version of an entry, by which its text is known again.
const MARKER: &str = "mds-autostart ";

/// What an entry names.
#[derive(Clone, Copy, Debug)]
pub struct Named<'a> {
    /// The copy of the program.
    pub program: &'a str,
    /// The state folder that holds the copy.
    pub state: &'a str,
    pub version: &'a str,
}

impl Named<'_> {
    /// No value may hold a line break or another control character: no format can hold
    /// it in one value.
    fn checked(&self) -> Result<(), AutostartError> {
        for value in [self.program, self.state, self.version] {
            if value
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}'))
            {
                return Err(AutostartError::Value(
                    "holds a line break or another control character",
                ));
            }
        }
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-');
        if self.version.is_empty()
            || !self.version.chars().all(plain)
            || self.version.contains("--")
        {
            return Err(AutostartError::Value("has a version in a wrong form"));
        }
        Ok(())
    }
}

/// `value` as the text of an XML element.
fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The launchd agent. launchd reads each argument as it is.
///
/// # Errors
///
/// [`AutostartError::Value`].
pub fn launchd_plist(named: &Named<'_>) -> Result<String, AutostartError> {
    named.checked()?;
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- {MARKER}{version} -->
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{program}</string>
    <string>{COMMAND}</string>
    <string>{state}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>10</integer>
</dict>
</plist>
"#,
        version = named.version,
        program = xml(named.program),
        state = xml(named.state),
    ))
}

/// `value` as one quoted word of a command line of a unit: `%` starts a specifier, and
/// inside double quotes `\` and `"` are escapes. `$` stays as it is, because the `:`
/// before the program switches the variables off.
fn unit_word(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

/// The systemd user unit.
///
/// # Errors
///
/// [`AutostartError::Value`], also for a program path with a quote or a `\`, which
/// systemd refuses.
pub fn systemd_unit(named: &Named<'_>) -> Result<String, AutostartError> {
    named.checked()?;
    if named.program.contains(['"', '\'', '\\']) {
        return Err(AutostartError::Value(
            "holds a quote or a backslash, which a systemd unit refuses in the path of a program",
        ));
    }
    Ok(format!(
        "# {MARKER}{version}\n\
         [Unit]\n\
         Description=Keeps the live pages of MDS current\n\
         \n\
         [Service]\n\
         ExecStart=:{program} {command} {state}\n\
         Restart=always\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        version = named.version,
        program = unit_word(named.program),
        command = unit_word(COMMAND),
        state = unit_word(named.state),
    ))
}

/// `value` as one quoted argument of a Windows command line.
fn windows_argument(value: &str) -> String {
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in value.chars() {
        match c {
            '\\' => backslashes += 1,
            // Each `\` before a quote is doubled, and the quote gets one more.
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes + 1));
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        out.push(c);
    }
    out.extend(std::iter::repeat_n('\\', backslashes));
    out.push('"');
    out
}

/// The mark in the description of the task. The system rewrites the XML of a task, so
/// the task of this state folder is known by this text alone.
#[must_use]
pub fn task_mark(state: &str) -> String {
    format!("{MARKER}{}", mds::sha256_hex(&[state.as_bytes()]))
}

/// The task of the Task Scheduler for the account `user`, as `DOMAIN\name`. It starts
/// when this user signs in. A second trigger each minute starts it again after an end:
/// the running task makes that trigger do nothing.
///
/// # Errors
///
/// [`AutostartError::Value`], also for a path with `%` or `$(`, which the Task Scheduler
/// replaces and has no escape for.
pub fn task_xml(named: &Named<'_>, user: &str) -> Result<String, AutostartError> {
    named.checked()?;
    let replaced = |value: &str| value.contains('%') || value.contains("$(");
    if replaced(named.program) || replaced(named.state) || named.program.contains('"') {
        return Err(AutostartError::Value(
            "holds `%`, `$(` or a quote, which the Task Scheduler does not keep as it is",
        ));
    }
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Keeps the live pages of MDS current. {mark} {version}</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
    <TimeTrigger>
      <Repetition>
        <Interval>PT1M</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
      <StartBoundary>2020-01-01T00:00:00</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>255</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{program}</Command>
      <Arguments>{arguments}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        mark = task_mark(named.state),
        version = named.version,
        user = xml(user),
        program = xml(named.program),
        arguments = xml(&format!("{COMMAND} {}", windows_argument(named.state))),
    ))
}

/// The version that the entry `text` says it was written for.
#[must_use]
pub fn version_of(text: &str) -> Option<&str> {
    let after = text.split_once(MARKER)?.1;
    after
        .split(|c: char| c.is_whitespace())
        .next()
        .filter(|version| !version.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_windows_argument_keeps_its_backslashes_and_quotes() {
        assert_eq!(windows_argument(r"C:\a b"), r#""C:\a b""#);
        assert_eq!(windows_argument("C:\\dir\\"), "\"C:\\dir\\\\\"");
        assert_eq!(windows_argument(r#"a\"b"#), r#""a\\\"b""#);
    }
}
